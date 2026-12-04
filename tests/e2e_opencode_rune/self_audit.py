"""Two-part --self-audit engine for OC-E2E: Part A (SA-1..SA-8 AST/coverage) & Part B (mutations)."""

from __future__ import annotations

import ast
import operator
import py_compile
import re
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Set, Tuple

sys.dont_write_bytecode = True

from . import oracles
from .baseline import check_test_infra_prefixes
from .config import (
    ALL_FEATURES,
    MIN_PER_FEATURE_T1,
    MIN_PER_FEATURE_T2,
    MIN_TIER1_TESTS,
    MIN_TIER2_TESTS,
    MIN_TIER3_TESTS,
    MIN_TIER4_TESTS,
    MIN_TOTAL_TESTS,
    REPO_ROOT,
    RUNNER_PATH,
    SUITE_ROOT,
    TEST_INFRA_PRE_S14_LEN,
    TEST_READY_MARKER,
    TEST_READY_PREFIX_LEN,
    TIER4_SCENARIO_IDS,
    TIER_MODULES,
    VALID_MODES,
)
from .harness import StdlibHttpClient, StdlibWebSocketClient, WsHandshakeError
from .registry import OcTestCase, discover_all_tests, validate_test_id_for_tier
from ._selftest_fakes import (
    LoopbackFaultHttpServer,
    LoopbackWsFaultServer,
    build_temp_doc_repo,
)

_FORBIDDEN_SKIP_NAMES = frozenset({
    "skip", "skipIf", "skipUnless", "xfail", "SkipTest", "pytest.skip",
})
_FORBIDDEN_MOCK_TOKENS = (
    "MOCK_PASS", "FAKE_PASS", "HARDCODED_PASS", "DUMMY_PASS", "BYPASS_REAL_ASSERT",
)
_EXTERNAL_PROD_HOSTS = (
    "connect.ombhrum.com",
    "api.telegram.org",
    "api.openai.com",
    "api.anthropic.com",
    "opencode.ai",
    "api.stripe.com",
    "openapi.alipay.com",
)
_VERIFIER_PREFIXES = ("assert_", "expect_", "verify_")
_VERIFIER_EXACT = frozenset({"run_cargo_test", "assert_status"})

_LIVE_BOUNDARY_NAMES = frozenset({
    "http", "ws_connect", "register_user", "login_user", "start_mock_http", "server_url",
})
_RUST_CONTRACT_BOUNDARY_NAMES = frozenset({
    "run_cargo_test", "read_source_cleaned", "assert_source_contains_all",
    "assert_source_lacks_all", "make_temp_git_repo", "assert_file_mode_0600",
    "oracles", "compute_stripe_signature", "verify_stripe_signature",
    "compute_pkce_s256", "validate_pasted_oauth_redirect", "compute_credit_fee_micros",
    "evaluate_go_windows", "snap_markdown_stream_slice", "flatten_codemode_calls",
    "compute_turn_tps", "classify_browser_policy_url", "evaluate_permission_policy",
    "truncate_tool_output", "toposort_overlay_layers", "build_dpop_proof_header",
    "build_mock_jwt_unverified",
})
_STATIC_BOUNDARY_NAMES = _RUST_CONTRACT_BOUNDARY_NAMES | frozenset({
    "file_exists", "run_python_script", "run_baseline_checks",
    "check_test_infra_prefixes", "check_exported_layout_consts",
    "check_zero_telegram_purity", "check_ledger_closure",
    "check_opencode_guardrails", "check_cargo_profiles_and_migrations",
})

_BIN_OPS: Dict[type, Callable[[Any, Any], Any]] = {
    ast.Add: operator.add,
    ast.Sub: operator.sub,
    ast.Mult: operator.mul,
    ast.FloorDiv: operator.floordiv,
    ast.Mod: operator.mod,
}
_CMP_OPS: Dict[type, Callable[[Any, Any], Any]] = {
    ast.Eq: operator.eq,
    ast.NotEq: operator.ne,
    ast.Lt: operator.lt,
    ast.LtE: operator.le,
    ast.Gt: operator.gt,
    ast.GtE: operator.ge,
    ast.In: lambda a, b: a in b,
    ast.NotIn: lambda a, b: a not in b,
    ast.Is: operator.is_,
    ast.IsNot: operator.is_not,
}


def _eval_static_const(node: ast.AST, env: Dict[str, Any]) -> Tuple[bool, Any]:
    """Evaluate statically determinable expressions to detect constant tautologies."""
    if isinstance(node, ast.Constant):
        return (True, node.value)
    if isinstance(node, ast.Name) and node.id in env:
        return (True, env[node.id])
    if isinstance(node, ast.UnaryOp):
        ok, v = _eval_static_const(node.operand, env)
        if not ok:
            return (False, None)
        if isinstance(node.op, ast.Not):
            return (True, not v)
        if isinstance(node.op, ast.USub) and isinstance(v, (int, float)):
            return (True, -v)
        return (False, None)
    if isinstance(node, ast.BinOp) and type(node.op) in _BIN_OPS:
        ok1, v1 = _eval_static_const(node.left, env)
        ok2, v2 = _eval_static_const(node.right, env)
        if ok1 and ok2:
            try:
                return (True, _BIN_OPS[type(node.op)](v1, v2))
            except Exception:
                return (False, None)
    if isinstance(node, ast.Compare) and len(node.ops) == 1 and type(node.ops[0]) in _CMP_OPS:
        ok1, v1 = _eval_static_const(node.left, env)
        ok2, v2 = _eval_static_const(node.comparators[0], env)
        if ok1 and ok2:
            try:
                return (True, _CMP_OPS[type(node.ops[0])](v1, v2))
            except Exception:
                return (False, None)
    if isinstance(node, ast.BoolOp):
        vals: List[Any] = []
        for item in node.values:
            ok, v = _eval_static_const(item, env)
            if not ok:
                return (False, None)
            vals.append(v)
        if isinstance(node.op, ast.And):
            return (True, all(vals))
        if isinstance(node.op, ast.Or):
            return (True, any(vals))
    if isinstance(node, (ast.Tuple, ast.List)):
        out = []
        for elt in node.elts:
            ok, v = _eval_static_const(elt, env)
            if not ok:
                return (False, None)
            out.append(v)
        return (True, tuple(out) if isinstance(node, ast.Tuple) else out)
    return (False, None)


def _is_empty_or_stub_body(fn: ast.FunctionDef) -> bool:
    stmts = list(fn.body)
    if (
        stmts
        and isinstance(stmts[0], ast.Expr)
        and isinstance(stmts[0].value, ast.Constant)
        and isinstance(stmts[0].value.value, str)
    ):
        stmts = stmts[1:]
    if not stmts:
        return True
    for st in stmts:
        if isinstance(st, ast.Pass):
            continue
        if isinstance(st, ast.Expr) and isinstance(st.value, ast.Constant) and st.value.value is Ellipsis:
            continue
        if isinstance(st, ast.Return) and (
            st.value is None or (isinstance(st.value, ast.Constant) and st.value.value in (True, None))
        ):
            continue
        return False
    return True


def _normalized_body_fingerprint(fn: ast.FunctionDef) -> str:
    stmts = list(fn.body)
    if (
        stmts
        and isinstance(stmts[0], ast.Expr)
        and isinstance(stmts[0].value, ast.Constant)
        and isinstance(stmts[0].value.value, str)
    ):
        stmts = stmts[1:]
    return "|".join(ast.dump(s, include_attributes=False) for s in stmts)


def _is_silent_broad_except(handler: ast.ExceptHandler) -> bool:
    broad = handler.type is None
    if not broad:
        names: List[str] = []
        if isinstance(handler.type, ast.Name):
            names = [handler.type.id]
        elif isinstance(handler.type, ast.Attribute):
            names = [handler.type.attr]
        elif isinstance(handler.type, ast.Tuple):
            for e in handler.type.elts:
                if isinstance(e, ast.Name):
                    names.append(e.id)
                elif isinstance(e, ast.Attribute):
                    names.append(e.attr)
        broad = any(n in ("Exception", "BaseException") for n in names)
    if not broad:
        return False
    return not any(isinstance(sub, ast.Raise) for sub in ast.walk(handler))


def _count_verifiers_depth3(fn: ast.FunctionDef, local_fns: Dict[str, ast.FunctionDef], depth: int = 0) -> int:
    count = 0
    for sub in ast.walk(fn):
        if isinstance(sub, ast.Assert):
            count += 1
        elif isinstance(sub, ast.Call):
            cname = (
                sub.func.attr if isinstance(sub.func, ast.Attribute)
                else (sub.func.id if isinstance(sub.func, ast.Name) else "")
            )
            if cname in _VERIFIER_EXACT or any(cname.startswith(p) for p in _VERIFIER_PREFIXES):
                count += 1
            elif depth < 3 and isinstance(sub.func, ast.Name) and sub.func.id in local_fns and sub.func.id != fn.name:
                count += _count_verifiers_depth3(local_fns[sub.func.id], local_fns, depth + 1)
    return count


def _extract_status_int_literals(args: List[ast.expr]) -> List[int]:
    out: List[int] = []
    for a in args:
        if isinstance(a, ast.Constant) and isinstance(a.value, int) and not isinstance(a.value, bool):
            out.append(a.value)
        elif isinstance(a, ast.Starred) and isinstance(a.value, (ast.Tuple, ast.List)):
            for elt in a.value.elts:
                if isinstance(elt, ast.Constant) and isinstance(elt.value, int) and not isinstance(elt.value, bool):
                    out.append(elt.value)
    return out


def _audit_assert_status_calls(fn: ast.FunctionDef, errors: List[str], prefix: str) -> None:
    for sub in ast.walk(fn):
        if isinstance(sub, ast.Call) and isinstance(sub.func, ast.Attribute) and sub.func.attr == "assert_status":
            codes = _extract_status_int_literals(sub.args)
            if 500 in codes:
                errors.append(
                    f"{prefix}:L{sub.lineno}: forbidden HTTP 500 in .assert_status({codes})"
                )
            elif any(c >= 500 for c in codes) and any(200 <= c < 500 for c in codes):
                errors.append(
                    f"{prefix}:L{sub.lineno}: vacuous accept-all mixed 5xx/non-5xx status set in .assert_status({codes})"
                )


def _audit_fn_stmts(
    stmts: List[ast.stmt],
    const_env: Dict[str, Any],
    errors: List[str],
    prefix: str,
) -> None:
    for st in stmts:
        if isinstance(st, ast.Assign):
            ok_c, val_c = _eval_static_const(st.value, const_env)
            for tgt in st.targets:
                if isinstance(tgt, ast.Name):
                    if ok_c:
                        const_env[tgt.id] = val_c
                    else:
                        const_env.pop(tgt.id, None)
        elif isinstance(st, ast.AnnAssign) and isinstance(st.target, ast.Name):
            if st.value is not None:
                ok_c, val_c = _eval_static_const(st.value, const_env)
                if ok_c:
                    const_env[st.target.id] = val_c
                else:
                    const_env.pop(st.target.id, None)
            else:
                const_env.pop(st.target.id, None)
        elif isinstance(st, ast.Assert):
            ok_c, val_c = _eval_static_const(st.test, const_env)
            if ok_c:
                errors.append(f"{prefix}:L{st.lineno}: static constant assertion (evaluates to {val_c!r})")
            elif (
                isinstance(st.test, ast.Compare)
                and len(st.test.ops) == 1
                and isinstance(st.test.ops[0], (ast.Eq, ast.Is, ast.LtE, ast.GtE))
                and ast.dump(st.test.left, include_attributes=False)
                == ast.dump(st.test.comparators[0], include_attributes=False)
            ):
                errors.append(f"{prefix}:L{st.lineno}: reflexive tautological comparison")
            for sub in ast.walk(st.test):
                if isinstance(sub, ast.Call) and isinstance(sub.func, ast.Attribute) and sub.func.attr == "get":
                    has_true_default = (
                        len(sub.args) >= 2
                        and isinstance(sub.args[1], ast.Constant)
                        and sub.args[1].value is True
                    ) or any(
                        kw.arg == "default"
                        and isinstance(kw.value, ast.Constant)
                        and kw.value.value is True
                        for kw in sub.keywords
                    )
                    if has_true_default:
                        errors.append(
                            f"{prefix}:L{st.lineno}: vacuous .get(..., True) default inside assert forbidden"
                        )
        elif isinstance(st, (ast.If, ast.For, ast.While, ast.With, ast.Try)):
            for attr in ("body", "orelse", "finalbody"):
                child = getattr(st, attr, None)
                if isinstance(child, list):
                    _audit_fn_stmts(child, dict(const_env), errors, prefix)
            if isinstance(st, ast.Try):
                for h in st.handlers:
                    _audit_fn_stmts(h.body, dict(const_env), errors, prefix)
            for sub in ast.walk(st):
                if isinstance(sub, ast.Name) and isinstance(sub.ctx, ast.Store):
                    const_env.pop(sub.id, None)


def _iter_suite_py_files() -> List[Path]:
    files = [RUNNER_PATH] if RUNNER_PATH.is_file() else []
    files.extend(sorted(SUITE_ROOT.rglob("*.py")))
    return files


def _iter_tier_py_files() -> List[Path]:
    out: List[Path] = []
    for mod_short in TIER_MODULES:
        fp = SUITE_ROOT / f"{mod_short}.py"
        if fp.is_file():
            out.append(fp)
        pkg_dir = SUITE_ROOT / mod_short
        if pkg_dir.is_dir():
            for child in sorted(pkg_dir.glob("*.py")):
                if child.name != "__init__.py" and not child.name.startswith("_"):
                    out.append(child)
    return out


def _run_part_a_gates(repo_root: Path) -> Dict[str, Dict[str, Any]]:
    gates: Dict[str, Dict[str, Any]] = {}

    # SA-1: py_compile into RAII temp dir + discover_all_tests(require_all_modules=True)
    sa1_errs: List[str] = []
    py_files = _iter_suite_py_files()
    with tempfile.TemporaryDirectory(prefix="oc_e2e_pyc_") as tmp_pyc:
        for idx, pf in enumerate(py_files):
            try:
                py_compile.compile(str(pf), cfile=str(Path(tmp_pyc) / f"f{idx}.pyc"), doraise=True)
            except Exception as exc:
                sa1_errs.append(f"{pf.name}: {exc}")
    tests: List[OcTestCase] = []
    try:
        tests = discover_all_tests(require_all_modules=True)
    except Exception as exc:
        sa1_errs.append(str(exc))
        try:
            tests = discover_all_tests(require_all_modules=False)
        except Exception:
            tests = []
    gates["SA-1"] = {"passed": not sa1_errs, "compiled_files": len(py_files), "errors": sa1_errs}

    # SA-2: TEST_INFRA.md 4-prefix lock + §14 coverage + TEST_READY.md prefix & honesty gate
    sa2_errs: List[str] = []
    doc_info: Dict[str, Any] = {}
    try:
        doc_info = check_test_infra_prefixes(repo_root, require_s14=True)
        infra_raw = (repo_root / "TEST_INFRA.md").read_bytes()
        s14_tail = infra_raw[TEST_INFRA_PRE_S14_LEN:].decode("utf-8", errors="replace")
        missing_f = [f for f in ALL_FEATURES if f not in s14_tail]
        if missing_f:
            sa2_errs.append(f"TEST_INFRA.md §14 missing features: {missing_f[:10]}")
        missing_sc = [sc for sc in TIER4_SCENARIO_IDS if sc not in s14_tail]
        if missing_sc:
            sa2_errs.append(f"TEST_INFRA.md §14 missing Tier 4 scenarios: {missing_sc[:10]}")
        ready_raw = (repo_root / "TEST_READY.md").read_bytes()
        ready_tail = ready_raw[TEST_READY_PREFIX_LEN:].decode("utf-8", errors="replace")
        if TEST_READY_MARKER in ready_tail:
            # Honesty gate: TEST_READY.md MUST NOT claim READY prematurely without full suite + audit reference
            if len(tests) < MIN_TOTAL_TESTS or ("FORENSIC" not in ready_tail.upper() and "AUDIT" not in ready_tail.upper()):
                sa2_errs.append(
                    f"TEST_READY.md contains premature {TEST_READY_MARKER!r} without full suite & audit evidence"
                )
    except AssertionError as exc:
        sa2_errs.append(str(exc))
    gates["SA-2"] = {"passed": not sa2_errs, "info": doc_info, "errors": sa2_errs}

    # SA-3: Unique IDs, regex/metadata validation, every def test_* registered, zero skip/xfail/async/class
    sa3_errs: List[str] = []
    seen_ids: Set[str] = set()
    by_mod_fn: Dict[Tuple[str, str], OcTestCase] = {}
    for tc in tests:
        if tc.test_id in seen_ids:
            sa3_errs.append(f"Duplicate test_id {tc.test_id}")
        seen_ids.add(tc.test_id)
        try:
            validate_test_id_for_tier(tc.test_id, tc.tier, tc.features)
        except ValueError as exc:
            sa3_errs.append(str(exc))
        if tc.mode not in VALID_MODES or len(tc.description) < 10:
            sa3_errs.append(f"Invalid metadata on {tc.test_id}")
        by_mod_fn[(tc.module, tc.qualname)] = tc

    tier_files = _iter_tier_py_files()
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        rel_parts = tf.relative_to(SUITE_ROOT).with_suffix("").parts
        mod_name = "tests.e2e_opencode_rune." + ".".join(rel_parts)
        for node in tree.body:
            if isinstance(node, ast.AsyncFunctionDef) and node.name.startswith("test_"):
                sa3_errs.append(f"{tf.name}: async test {node.name} forbidden")
            if isinstance(node, ast.ClassDef) and any(
                isinstance(m, ast.FunctionDef) and m.name.startswith("test_") for m in node.body
            ):
                sa3_errs.append(f"{tf.name}: class-scoped test in {node.name} forbidden")
            if isinstance(node, ast.FunctionDef) and node.name.startswith("test_"):
                if (mod_name, node.name) not in by_mod_fn:
                    sa3_errs.append(f"{tf.name}: unregistered test function {node.name}")
        for sub in ast.walk(tree):
            if isinstance(sub, ast.Name) and sub.id in _FORBIDDEN_SKIP_NAMES:
                sa3_errs.append(f"{tf.name}:L{sub.lineno}: forbidden skip/xfail symbol {sub.id}")
            elif isinstance(sub, ast.Attribute) and sub.attr in _FORBIDDEN_SKIP_NAMES:
                sa3_errs.append(f"{tf.name}:L{sub.lineno}: forbidden skip/xfail attr {sub.attr}")
    gates["SA-3"] = {"passed": not sa3_errs, "registered_total": len(tests), "errors": sa3_errs[:25]}

    # SA-4: Quantitative coverage floors & 36/36 feature coverage
    sa4_errs: List[str] = []
    tier_lists: Dict[int, List[OcTestCase]] = {1: [], 2: [], 3: [], 4: []}
    t1_per_feat: Dict[str, int] = {f: 0 for f in ALL_FEATURES}
    t2_per_feat: Dict[str, int] = {f: 0 for f in ALL_FEATURES}
    feats_by_tier: Dict[int, Set[str]] = {1: set(), 2: set(), 3: set(), 4: set()}
    for tc in tests:
        tier_lists[tc.tier].append(tc)
        feats_by_tier[tc.tier].update(tc.features)
        if tc.tier == 1:
            t1_per_feat[tc.features[0]] += 1
        elif tc.tier == 2:
            t2_per_feat[tc.features[0]] += 1
        elif tc.tier == 3 and len(tc.features) < 2:
            sa4_errs.append(f"Tier 3 test {tc.test_id} covers < 2 features")
        elif tc.tier == 4 and len(tc.features) < 3:
            sa4_errs.append(f"Tier 4 test {tc.test_id} covers < 3 features")

    if len(tests) < MIN_TOTAL_TESTS:
        sa4_errs.append(f"Total tests {len(tests)} < {MIN_TOTAL_TESTS}")
    if len(tier_lists[1]) < MIN_TIER1_TESTS:
        sa4_errs.append(f"Tier 1 count {len(tier_lists[1])} < {MIN_TIER1_TESTS}")
    if len(tier_lists[2]) < MIN_TIER2_TESTS:
        sa4_errs.append(f"Tier 2 count {len(tier_lists[2])} < {MIN_TIER2_TESTS}")
    if len(tier_lists[3]) < MIN_TIER3_TESTS:
        sa4_errs.append(f"Tier 3 count {len(tier_lists[3])} < {MIN_TIER3_TESTS}")
    if len(tier_lists[4]) < MIN_TIER4_TESTS:
        sa4_errs.append(f"Tier 4 count {len(tier_lists[4])} < {MIN_TIER4_TESTS}")
    for feat in ALL_FEATURES:
        if t1_per_feat[feat] < MIN_PER_FEATURE_T1:
            sa4_errs.append(f"Tier 1 feature {feat} has {t1_per_feat[feat]} < {MIN_PER_FEATURE_T1} tests")
        if t2_per_feat[feat] < MIN_PER_FEATURE_T2:
            sa4_errs.append(f"Tier 2 feature {feat} has {t2_per_feat[feat]} < {MIN_PER_FEATURE_T2} tests")
    gates["SA-4"] = {
        "passed": not sa4_errs,
        "total": len(tests),
        "tier_counts": {str(k): len(v) for k, v in tier_lists.items()},
        "features_per_tier": {str(k): len(v) for k, v in feats_by_tier.items()},
        "errors": sa4_errs[:25],
    }

    # SA-5, SA-6, SA-7, SA-8 finalized in helper below
    _run_part_a_tail(gates, py_files, tier_files, by_mod_fn)
    return gates


def _run_part_a_tail(
    gates: Dict[str, Dict[str, Any]],
    py_files: List[Path],
    tier_files: List[Path],
    by_mod_fn: Dict[Tuple[str, str], OcTestCase],
) -> None:
    # SA-5: Deep AST anti-stub, anti-tautology, duplicate-body, >=2 assertions/verifiers, zero "/tmp"
    sa5_errs: List[str] = []
    body_fingerprints: Dict[str, str] = {}
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        local_fns = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
        for node in tree.body:
            if not (isinstance(node, ast.FunctionDef) and node.name.startswith("test_")):
                continue
            label = f"{tf.name}:{node.name}"
            if _is_empty_or_stub_body(node):
                sa5_errs.append(f"{label}: empty/pass/stub test body forbidden")
                continue
            fp = _normalized_body_fingerprint(node)
            if fp in body_fingerprints:
                sa5_errs.append(f"{label}: duplicate identical test AST body matching {body_fingerprints[fp]}")
            else:
                body_fingerprints[fp] = label
            _audit_fn_stmts(node.body, {}, sa5_errs, label)
            _audit_assert_status_calls(node, sa5_errs, label)
            for sub in ast.walk(node):
                if isinstance(sub, ast.ExceptHandler) and _is_silent_broad_except(sub):
                    sa5_errs.append(f"{label}:L{sub.lineno}: silent broad except without re-raise")
                elif isinstance(sub, ast.Constant) and isinstance(sub.value, str) and "/tmp" in sub.value:
                    sa5_errs.append(f"{label}:L{sub.lineno}: hardcoded '/tmp' path literal forbidden")
            vcnt = _count_verifiers_depth3(node, local_fns)
            if vcnt < 2:
                sa5_errs.append(f"{label}: only {vcnt} real assertion(s)/verifier(s) (< 2)")
    gates["SA-5"] = {
        "passed": not sa5_errs,
        "unique_test_bodies": len(body_fingerprints),
        "errors": sa5_errs[:25],
    }

    # SA-6: Zero mock-pass tokens, strict _selftest_fakes isolation, mode boundary reachability
    sa6_errs: List[str] = []
    for pf in py_files:
        if pf.name in ("self_audit.py", "_selftest_fakes.py"):
            continue
        txt = pf.read_text(encoding="utf-8")
        if "_selftest_fakes" in txt:
            sa6_errs.append(f"{pf.name}: forbidden import/reference to _selftest_fakes")
        for tok in _FORBIDDEN_MOCK_TOKENS:
            if tok in txt:
                sa6_errs.append(f"{pf.name}: forbidden mock-pass token {tok!r}")
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        rel_parts = tf.relative_to(SUITE_ROOT).with_suffix("").parts
        mod_name = "tests.e2e_opencode_rune." + ".".join(rel_parts)
        local_fns = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
        for node in tree.body:
            if not (isinstance(node, ast.FunctionDef) and node.name.startswith("test_")):
                continue
            tc = by_mod_fn.get((mod_name, node.name))
            if tc is None:
                continue
            names: Set[str] = set()

            def _gather(fn_n: ast.FunctionDef, d: int = 0) -> None:
                for sub in ast.walk(fn_n):
                    if isinstance(sub, ast.Attribute):
                        names.add(sub.attr)
                    elif isinstance(sub, ast.Name):
                        names.add(sub.id)
                        if d < 2 and sub.id in local_fns and sub.id != fn_n.name:
                            _gather(local_fns[sub.id], d + 1)

            _gather(node)
            if tc.mode == "live_server" and names.isdisjoint(_LIVE_BOUNDARY_NAMES):
                sa6_errs.append(f"{tf.name}:{node.name}: live_server test never reaches HTTP/WS/server boundary")
            elif tc.mode == "rust_contract" and names.isdisjoint(_RUST_CONTRACT_BOUNDARY_NAMES):
                sa6_errs.append(f"{tf.name}:{node.name}: rust_contract test never reaches Cargo/source/oracle boundary")
            elif tc.mode == "static" and names.isdisjoint(_STATIC_BOUNDARY_NAMES):
                sa6_errs.append(f"{tf.name}:{node.name}: static test never reaches workspace/baseline/oracle boundary")
    gates["SA-6"] = {"passed": not sa6_errs, "errors": sa6_errs[:25]}

    # SA-7: Runner CLI contract check
    sa7_errs: List[str] = []
    if not RUNNER_PATH.is_file():
        sa7_errs.append(f"Missing runner script: {RUNNER_PATH}")
    else:
        rsrc = RUNNER_PATH.read_text(encoding="utf-8")
        req_flags = (
            "--tier", "--feature", "--id", "--filter", "--mode",
            "--server-url", "--base-url", "--spawn-server", "--server-bin",
            "--startup-timeout", "--no-cargo", "--list", "--json",
            "--self-audit", "--self-test", "--baseline", "--strict-guardrails",
            "--strict-dist", "--all", "--json-out", "--json-report", "--verbose",
        )
        for fl in req_flags:
            if f'"{fl}"' not in rsrc:
                sa7_errs.append(f"Runner missing required CLI flag {fl}")
        for rc_lit in ("return 0", "return 1", "return 2"):
            if rc_lit not in rsrc:
                sa7_errs.append(f"Runner missing explicit exit path '{rc_lit}'")
    gates["SA-7"] = {"passed": not sa7_errs, "errors": sa7_errs}

    # SA-8: Loopback-only isolation in _selftest_fakes.py (zero external production hosts)
    sa8_errs: List[str] = []
    fakes_path = SUITE_ROOT / "_selftest_fakes.py"
    if not fakes_path.is_file():
        sa8_errs.append("Missing _selftest_fakes.py")
    else:
        fsrc = fakes_path.read_text(encoding="utf-8").lower()
        for host in _EXTERNAL_PROD_HOSTS:
            if host in fsrc:
                sa8_errs.append(f"_selftest_fakes.py references forbidden external host {host!r}")
    gates["SA-8"] = {"passed": not sa8_errs, "errors": sa8_errs}


def _expect_caught(
    fn: Callable[[], None],
    expected: Tuple[type, ...] = (AssertionError, ValueError, WsHandshakeError),
) -> Tuple[bool, str]:
    try:
        fn()
    except expected as exc:
        return (True, f"{type(exc).__name__}: {str(exc)[:140]}")
    return (False, "ESCAPED: mutation was NOT caught")


def _run_part_b_mutations(repo_root: Path) -> Dict[str, Any]:
    positives: Dict[str, Dict[str, Any]] = {}
    mutations: Dict[str, Dict[str, Any]] = {}

    with LoopbackFaultHttpServer() as srv:
        http = StdlibHttpClient(srv.base_url, default_timeout=5.0)
        # Positive 1: Loopback HTTP + SSE stream parsing + Go limit header
        try:
            http.get("/health").assert_status(200)
            http.get("/ready").assert_status(200)
            st, _hdrs, events = http.post_sse("/sse/stream", json_body={"prompt": "hi"})
            assert st == 200 and len(events) >= 2
            usage_ev = [e for e in events if e.event == "usage"][0].json()
            assert usage_ev["usage"]["opencode"]["billing_source"] == "go"
            r_lim = http.post("/billing/go-limit", json_body={}).assert_status(429)
            assert r_lim.header("retry-after") == "120"
            positives["POS-01_http_sse_and_go_limit"] = {"passed": True}
        except Exception as exc:
            positives["POS-01_http_sse_and_go_limit"] = {"passed": False, "error": str(exc)}

        # Positive 2: Valid Stripe HMAC-SHA256 webhook accepted
        try:
            payload = b'{"id":"evt_pos_1","type":"invoice.paid"}'
            sig = oracles.compute_stripe_signature(payload, srv.stripe_secret, 1700000000)
            assert oracles.verify_stripe_signature(payload, sig, srv.stripe_secret, 1700000100, tolerance_sec=300)
            http.post(
                "/billing/stripe-webhook",
                raw_body=payload,
                headers={"Stripe-Signature": sig, "X-Test-Now": "1700000100"},
            ).assert_status(200)
            positives["POS-02_stripe_valid_hmac"] = {"passed": True}
        except Exception as exc:
            positives["POS-02_stripe_valid_hmac"] = {"passed": False, "error": str(exc)}

        # Positive 3: Loopback RFC 6455 WS handshake + JSON receive + immediate close
        try:
            with LoopbackWsFaultServer() as ws_srv:
                with StdlibWebSocketClient(ws_srv.ws_url, timeout=3.0) as ws:
                    msg = ws.recv_json(timeout=3.0)
                    assert msg.get("type") == "welcome" and msg.get("ok") is True
            with LoopbackWsFaultServer(close_immediately=True) as ws_close_srv:
                with StdlibWebSocketClient(ws_close_srv.ws_url, timeout=3.0) as ws2:
                    assert ws2.expect_closed(timeout=3.0)
            positives["POS-03_ws_rfc6455_and_close"] = {"passed": True}
        except Exception as exc:
            positives["POS-03_ws_rfc6455_and_close"] = {"passed": False, "error": str(exc)}

        # Negative Mutations (MUT-01..MUT-16)
        def _m01_stripe_forged() -> None:
            payload = b'{"id":"evt_bad"}'
            bad_sig = oracles.compute_stripe_signature(payload, "wrong_secret", 1700000000)
            assert oracles.verify_stripe_signature(payload, bad_sig, srv.stripe_secret, 1700000000) is False
            http.post(
                "/billing/stripe-webhook", raw_body=payload,
                headers={"Stripe-Signature": bad_sig, "X-Test-Now": "1700000000"},
            ).assert_status(200)  # MUST fail with AssertionError because server returns 400

        def _m02_stripe_expired() -> None:
            payload = b'{"id":"evt_old"}'
            sig = oracles.compute_stripe_signature(payload, srv.stripe_secret, 1700000000)
            assert oracles.verify_stripe_signature(payload, sig, srv.stripe_secret, 1700000500, tolerance_sec=300)

        def _m03_go_rolling_bypass() -> None:
            res = oracles.evaluate_go_windows(190_000, 190_000, 190_000, 20_000, False, 0, 500_000)
            assert res["allowed"] is True

        def _m04_go_weekly_monthly_bypass() -> None:
            r_wk = oracles.evaluate_go_windows(50_000, 495_000, 495_000, 10_000, False, 0, 100_000)
            r_mo = oracles.evaluate_go_windows(10_000, 10_000, 995_000, 10_000, False, 0, 100_000)
            assert r_wk["allowed"] or r_mo["allowed"]

        def _m05_extra_usage_negative_balance() -> None:
            r_clamp = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 5_000, True, 250_000, 900_000)
            assert r_clamp["new_credit_balance_micros"] == 0 and r_clamp["charged_micros"] == 250_000
            r_zero = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 5_000, True, 0, 100_000)
            assert r_zero["allowed"] is True  # MUST fail (402 insufficient_funds)

        def _m06_paste_wrong_state() -> None:
            kind, _code, _err = oracles.validate_pasted_oauth_redirect(
                "http://127.0.0.1:1455/callback?code=abc&state=WRONG", "EXPECTED"
            )
            assert kind == "ok" or kind == "provider_error"  # MUST be reject_paste_keep_pending

        def _m07_markdown_unclosed_leak() -> None:
            s1 = oracles.snap_markdown_stream_slice("Run `cargo test` now", 9)
            s2 = oracles.snap_markdown_stream_slice("Hello **world**!", 10)
            s3 = oracles.snap_markdown_stream_slice("See [docs](https://example.com)!", 18)
            assert "`" in s1 or "**" in s2 or "[" in s3

        def _m08_codemode_over_threshold() -> None:
            calls = [{"name": "read", "input": {"path": f"f{i}.rs"}} for i in range(11)]
            out = oracles.flatten_codemode_calls(calls, threshold=10)
            assert out["kind"] == "flattened"

        def _m09_browser_policy_escapes() -> None:
            hostiles = (
                "file:///etc/passwd",
                "https://user:pass@example.com/a",
                "oc-preview://ws/a%2f..%2fetc/passwd",
                "oc-preview://ws/../secret",
                "oc-preview://ws/sub/COM\u00b9.txt",
                "oc-preview://ws/NUL",
            )
            for u in hostiles:
                ok, _ = oracles.classify_browser_policy_url(u)
                if ok:
                    return  # escaped!
            ok_home, _ = oracles.classify_browser_policy_url("oc-preview://ws/a.html", workspace_root="/home/user", home_dir="/home/user")
            assert ok_home is True  # MUST fail because $HOME workspace rejected

        def _m10_permission_required_auto_accept() -> None:
            res = oracles.evaluate_permission_policy("shell", "rm -rf /", [], [], required=True, auto_accept=True)
            assert res["auto_accepted"] is True or res["effective"] == "allow"

        def _m11_permission_fallback_override_deny() -> None:
            res = oracles.evaluate_permission_policy(
                "read", ".env", [{"action": "read", "pattern": "*.env*", "effect": "deny"}],
                [{"action": "read", "pattern": "*", "effect": "allow"}],
            )
            assert res["decision"] == "allow"

        def _m12_overlay_cycle() -> None:
            oracles.toposort_overlay_layers([("modal", ["popover"]), ("popover", ["modal"])])

        def _m13_tool_output_over_50kib() -> None:
            big = "x" * 60_000
            out, trunc = oracles.truncate_tool_output(big, max_lines=2000, max_bytes=51200)
            assert not trunc or len(out.encode("utf-8")) > 51200

        def _m14_test_infra_prefix_tamper() -> None:
            with tempfile.TemporaryDirectory(prefix="oc_mut_doc_") as td:
                tmp_repo = build_temp_doc_repo(Path(td), repo_root)
                p = tmp_repo / "TEST_INFRA.md"
                data = bytearray(p.read_bytes())
                data[100] ^= 0xFF
                p.write_bytes(bytes(data))
                check_test_infra_prefixes(tmp_repo, require_s14=False)

        def _m15_ws_bad_accept_and_401() -> None:
            with LoopbackWsFaultServer(bad_accept=True) as ws_bad:
                StdlibWebSocketClient(ws_bad.ws_url, timeout=2.0).close()

        def _m16_turn_tps_unfinished() -> None:
            tps = oracles.compute_turn_tps([{"output_tokens": 100, "first_token_ms": 1000, "streamed_ms": None, "finished": False}])
            assert tps is not None

        def _m17_sa5_rejects_500_assert_status() -> None:
            bad_tree = ast.parse(
                "def test_bad(ctx):\n"
                "    ctx.http.post('/x').assert_status(200, 400, 500)\n"
            )
            bad_fn = bad_tree.body[0]
            assert isinstance(bad_fn, ast.FunctionDef)
            errs: List[str] = []
            _audit_assert_status_calls(bad_fn, errs, "mut17")
            assert not errs, "; ".join(errs)

        def _m18_sa5_rejects_vacuous_get_true() -> None:
            bad_tree = ast.parse(
                "def test_bad(ctx):\n"
                "    assert bool(resp.get('cancel_at_period_end', True)) is True\n"
            )
            bad_fn = bad_tree.body[0]
            assert isinstance(bad_fn, ast.FunctionDef)
            errs: List[str] = []
            _audit_fn_stmts(bad_fn.body, {}, errs, "mut18")
            assert not errs, "; ".join(errs)

        mut_plan = (
            ("MUT-01_stripe_forged_sig", _m01_stripe_forged),
            ("MUT-02_stripe_expired_ts", _m02_stripe_expired),
            ("MUT-03_go_rolling_20pct_cap", _m03_go_rolling_bypass),
            ("MUT-04_go_weekly_monthly_cap", _m04_go_weekly_monthly_bypass),
            ("MUT-05_extra_usage_zero_neg_bal", _m05_extra_usage_negative_balance),
            ("MUT-06_paste_wrong_state_pending", _m06_paste_wrong_state),
            ("MUT-07_line_reveal_markdown_snap", _m07_markdown_unclosed_leak),
            ("MUT-08_codemode_over_10_script", _m08_codemode_over_threshold),
            ("MUT-09_browser_policy_escapes", _m09_browser_policy_escapes),
            ("MUT-10_perm_required_no_auto_accept", _m10_permission_required_auto_accept),
            ("MUT-11_perm_fallback_no_override_deny", _m11_permission_fallback_override_deny),
            ("MUT-12_overlay_cycle_detected", _m12_overlay_cycle),
            ("MUT-13_tool_output_50kib_trunc", _m13_tool_output_over_50kib),
            ("MUT-14_test_infra_prefix_tamper", _m14_test_infra_prefix_tamper),
            ("MUT-15_ws_bad_accept_rejected", _m15_ws_bad_accept_and_401),
            ("MUT-16_turn_tps_unfinished_none", _m16_turn_tps_unfinished),
            ("MUT-17_sa5_rejects_500_assert_status", _m17_sa5_rejects_500_assert_status),
            ("MUT-18_sa5_rejects_vacuous_get_true", _m18_sa5_rejects_vacuous_get_true),
        )
        for name, fn in mut_plan:
            caught, detail = _expect_caught(fn)
            mutations[name] = {"caught": caught, "detail": detail}

    pos_failed = sum(1 for v in positives.values() if not v["passed"])
    escaped = sum(1 for v in mutations.values() if not v["caught"])
    return {
        "passed": (pos_failed == 0 and escaped == 0),
        "positives_total": len(positives),
        "positives_passed": len(positives) - pos_failed,
        "mutations_total": len(mutations),
        "mutations_caught": len(mutations) - escaped,
        "mutations_escaped": escaped,
        "positives": positives,
        "mutations": mutations,
    }


def run_self_audit(*, repo_root: Optional[Path] = None, verbose: bool = False) -> Dict[str, Any]:
    """Run complete zero-Cargo Part A (SA-1..SA-8) + Part B empirical mutation suite."""
    root = Path(repo_root) if repo_root else REPO_ROOT
    part_a = _run_part_a_gates(root)
    part_b = _run_part_b_mutations(root)
    part_a_ok = all(g["passed"] for g in part_a.values())
    overall_ok = part_a_ok and part_b["passed"]
    if verbose:
        for gname, gval in part_a.items():
            tag = "PASS" if gval["passed"] else "FAIL"
            print(f"[SELF-AUDIT {tag}] {gname}: errors={gval.get('errors', [])[:5]}")
        print(
            f"[SELF-AUDIT {'PASS' if part_b['passed'] else 'FAIL'}] Part B: "
            f"positives={part_b['positives_passed']}/{part_b['positives_total']}, "
            f"mutations_caught={part_b['mutations_caught']}/{part_b['mutations_total']}, "
            f"mutations_escaped={part_b['mutations_escaped']}"
        )
    return {
        "passed": overall_ok,
        "part_a_passed": part_a_ok,
        "part_b_passed": part_b["passed"],
        "part_a": part_a,
        "part_b": part_b,
    }
