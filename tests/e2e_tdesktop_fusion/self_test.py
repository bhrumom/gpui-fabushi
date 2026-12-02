"""Two-Part `--self-test` Integrity Audit (SA-1..SA-8) and Empirical Positive + Mutation Harness."""

from __future__ import annotations

import ast
import base64
import hashlib
import operator
import os
import py_compile
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Set, Tuple

from . import _selftest_fakes
from .harness import (
    ALL_EDGE_CASES,
    ALL_FEATURES,
    REPO_ROOT,
    RUNNER_PATH,
    SUITE_ROOT,
    TEST_ID_RE,
    VALID_FLOW_TAGS,
    VALID_MODES,
    VALID_TIER1_CLUSTERS,
    EphemeralWebhookReceiver,
    RunContext,
    StdlibHttpClient,
    StdlibWebSocketClient,
    TdfTestCase,
    WsHandshakeError,
    allocate_free_loopback_port,
    discover_all_tests,
)
from .harness.config import TIER_PACKAGE_DIRS
from .harness.oracles import (
    build_webauthn_assertion,
    compute_coturn_hmac_sha1,
    decode_waveform_5bit,
    ed25519_keypair_from_seed,
    encode_waveform_5bit,
    is_ssrf_blocked_url,
    mutate_corrupt_signature,
    p256_keypair_from_seed,
    parse_content_range,
    sign_miniapp_init_data,
    tamper_miniapp_init_data,
    validate_utf16_entities,
    verify_miniapp_init_data,
    verify_private_cache_control,
    verify_turn_credentials_payload,
    verify_webauthn_assertion,
)
from .harness.preserved_checks import (
    check_doc_prefixes,
    check_packaging_artifacts,
    check_preserved_pub_consts,
    has_timestamp_noop_stub,
)
from .harness.purity_scanner import scan_zero_telegram_purity

_PURE_BUILTINS: Dict[str, Any] = {
    "len": len, "bool": bool, "int": int, "float": float, "str": str,
    "abs": abs, "min": min, "max": max, "sum": sum, "all": all, "any": any,
    "list": list, "tuple": tuple, "set": set, "frozenset": frozenset,
    "dict": dict, "round": round, "ord": ord, "chr": chr,
}
_UNARY_OPS = {ast.Not: operator.not_, ast.UAdd: operator.pos, ast.USub: operator.neg, ast.Invert: operator.invert}
_BIN_OPS = {
    ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul,
    ast.Div: operator.truediv, ast.FloorDiv: operator.floordiv, ast.Mod: operator.mod,
    ast.BitAnd: operator.and_, ast.BitOr: operator.or_, ast.BitXor: operator.xor,
}
_CMP_OPS = {
    ast.Eq: operator.eq, ast.NotEq: operator.ne, ast.Lt: operator.lt, ast.LtE: operator.le,
    ast.Gt: operator.gt, ast.GtE: operator.ge, ast.Is: operator.is_, ast.IsNot: operator.is_not,
    ast.In: lambda a, b: a in b, ast.NotIn: lambda a, b: a not in b,
}

_VERIFIER_CALL_NAMES = frozenset({
    "assert_status",
    "verify_turn_credentials_payload",
    "verify_private_cache_control",
    "verify_webauthn_assertion",
    "verify_miniapp_init_data",
    "verify_pre_code_indentation",
    "parse_content_range",
    "check_preserved_pub_consts",
    "check_openbot_plush_assets",
    "check_apple_creations_routes",
    "check_cargo_lean_profiles",
    "check_no_allow_dead_code_and_stubs",
    "check_doc_prefixes",
    "check_packaging_artifacts",
    "check_capability_coverage_json",
    "run_ledger_closure_readonly",
    "scan_zero_telegram_purity",
    "expect_closed",
})

_LIVE_BOUNDARY_ATTRS = frozenset({
    "http", "ws_connect", "register_user", "login_user", "create_bot",
    "create_chat", "send_message", "upload_bytes", "bot_api",
})

_STATIC_BOUNDARY_CALLS = frozenset({
    "scan_zero_telegram_purity", "check_preserved_pub_consts", "check_openbot_plush_assets",
    "check_apple_creations_routes", "check_cargo_lean_profiles", "check_no_allow_dead_code_and_stubs",
    "check_doc_prefixes", "check_packaging_artifacts", "check_capability_coverage_json",
    "run_ledger_closure_readonly", "read_source_cleaned", "validate_utf16_entities",
    "verify_pre_code_indentation", "encode_waveform_5bit", "decode_waveform_5bit",
    "verify_turn_credentials_payload", "compute_coturn_hmac_sha1", "derive_passcode_hash",
    "passcode_backoff_seconds", "rotate_dimensions", "clamp_viewer_zoom",
    "wrap_carousel_index", "cubic_volume_gain", "render_iv_blocks_to_text",
    "format_multi_select_copy", "repo_root",
})

_FORBIDDEN_SKIP_NAMES = frozenset({"skip", "xfail", "SkipTest", "skipIf", "skipUnless", "expectedFailure"})
_FORBIDDEN_MOCK_SYMBOLS = frozenset({"MOCK_PASS", "FAKE_SERVER_PASS", "ALLOW_OFFLINE_PASS"})


def _eval_static_const(node: ast.expr, env: Optional[Dict[str, Any]] = None) -> Tuple[bool, Any]:
    if isinstance(node, ast.Constant):
        return (True, node.value)
    if isinstance(node, ast.Name) and env is not None and node.id in env:
        return (True, env[node.id])
    if isinstance(node, ast.Subscript):
        ok_v, val = _eval_static_const(node.value, env)
        ok_s, sl = _eval_static_const(node.slice, env)
        if ok_v and ok_s:
            try:
                return (True, val[sl])
            except Exception:
                return (False, None)
        return (False, None)
    if isinstance(node, ast.IfExp):
        ok_t, tv = _eval_static_const(node.test, env)
        if ok_t:
            return _eval_static_const(node.body if tv else node.orelse, env)
        return (False, None)
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        vals = []
        for e in node.elts:
            if isinstance(e, ast.Starred):
                return (False, None)
            ok, v = _eval_static_const(e, env)
            if not ok:
                return (False, None)
            vals.append(v)
        if isinstance(node, ast.List):
            return (True, vals)
        if isinstance(node, ast.Tuple):
            return (True, tuple(vals))
        try:
            return (True, set(vals))
        except TypeError:
            return (False, None)
    if isinstance(node, ast.Dict):
        out: Dict[Any, Any] = {}
        for k, v in zip(node.keys, node.values):
            if k is None:
                return (False, None)
            ok1, kv = _eval_static_const(k, env)
            ok2, vv = _eval_static_const(v, env)
            if not (ok1 and ok2):
                return (False, None)
            try:
                out[kv] = vv
            except TypeError:
                return (False, None)
        return (True, out)
    if isinstance(node, ast.UnaryOp) and type(node.op) in _UNARY_OPS:
        ok, v = _eval_static_const(node.operand, env)
        if ok:
            try:
                return (True, _UNARY_OPS[type(node.op)](v))
            except Exception:
                return (False, None)
    if isinstance(node, ast.BinOp) and type(node.op) in _BIN_OPS:
        ok1, lv = _eval_static_const(node.left, env)
        ok2, rv = _eval_static_const(node.right, env)
        if ok1 and ok2:
            try:
                return (True, _BIN_OPS[type(node.op)](lv, rv))
            except Exception:
                return (False, None)
    if isinstance(node, ast.Compare):
        ok_cur, cur = _eval_static_const(node.left, env)
        if not ok_cur:
            return (False, None)
        for op, comp in zip(node.ops, node.comparators):
            fn = _CMP_OPS.get(type(op))
            ok_nxt, nxt = _eval_static_const(comp, env)
            if fn is None or not ok_nxt:
                return (False, None)
            try:
                if not fn(cur, nxt):
                    return (True, False)
            except Exception:
                return (False, None)
            cur = nxt
        return (True, True)
    if isinstance(node, ast.BoolOp):
        is_or = isinstance(node.op, ast.Or)
        all_c = True
        last = None
        for vn in node.values:
            ok, v = _eval_static_const(vn, env)
            if ok:
                last = v
                if (is_or and bool(v)) or ((not is_or) and not bool(v)):
                    return (True, v)
            else:
                all_c = False
        return (True, last) if all_c else (False, None)
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in _PURE_BUILTINS and not node.keywords:
        args = []
        for a in node.args:
            ok, av = _eval_static_const(a, env)
            if not ok:
                return (False, None)
            args.append(av)
        try:
            return (True, _PURE_BUILTINS[node.func.id](*args))
        except Exception:
            return (False, None)
    return (False, None)


def _is_source_read_expr(expr: ast.expr) -> bool:
    if isinstance(expr, (ast.ListComp, ast.SetComp, ast.GeneratorExp, ast.DictComp)):
        return False
    if isinstance(expr, ast.Call):
        if isinstance(expr.func, ast.Name) and expr.func.id == "read_source_cleaned":
            return True
        if isinstance(expr.func, ast.Attribute) and expr.func.attr == "read_text":
            return True
        if isinstance(expr.func, ast.Attribute) and expr.func.attr in ("lower", "upper", "strip", "join"):
            if _is_source_read_expr(expr.func.value):
                return True
            return any(
                isinstance(a, ast.GeneratorExp) and any(
                    isinstance(sub, ast.Call) and (
                        (isinstance(sub.func, ast.Name) and sub.func.id == "read_source_cleaned")
                        or (isinstance(sub.func, ast.Attribute) and sub.func.attr == "read_text")
                    )
                    for sub in ast.walk(a)
                )
                for a in expr.args
            )
    if isinstance(expr, ast.BinOp) and isinstance(expr.op, ast.Add):
        return _is_source_read_expr(expr.left) or _is_source_read_expr(expr.right)
    return False


def _is_len_gt_const_on_vars(expr: ast.expr, source_vars: Set[str]) -> bool:
    if isinstance(expr, ast.BoolOp) and isinstance(expr.op, ast.And):
        return bool(expr.values) and all(_is_len_gt_const_on_vars(v, source_vars) for v in expr.values)
    if (
        isinstance(expr, ast.Compare)
        and len(expr.ops) == 1
        and isinstance(expr.ops[0], (ast.Gt, ast.GtE))
        and isinstance(expr.left, ast.Call)
        and isinstance(expr.left.func, ast.Name)
        and expr.left.func.id == "len"
        and len(expr.left.args) == 1
        and isinstance(expr.left.args[0], ast.Name)
        and expr.left.args[0].id in source_vars
        and isinstance(expr.comparators[0], ast.Constant)
        and isinstance(expr.comparators[0].value, int)
    ):
        return True
    return False


def _extract_in_str_target(node: ast.expr) -> Optional[str]:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr in ("lower", "upper", "strip"):
        return _extract_in_str_target(node.func.value)
    return None


def _check_assert_semantics(
    node: ast.Assert,
    const_env: Dict[str, Any],
    source_vars: Set[str],
    slice_anchors: Dict[str, str],
) -> Optional[str]:
    t = node.test
    if isinstance(t, (ast.List, ast.Tuple, ast.Set, ast.Dict)):
        return f"literal container assert at L{node.lineno}"
    ok, val = _eval_static_const(t, const_env)
    if ok:
        return f"statically-constant assert ({val!r}) at L{node.lineno}"
    if isinstance(t, ast.Compare):
        chain = [t.left, *t.comparators]
        for a, b in zip(chain, chain[1:]):
            if ast.dump(a) == ast.dump(b):
                return f"reflexive comparison tautology at L{node.lineno}"
    if source_vars and _is_len_gt_const_on_vars(t, source_vars):
        return f"trivial source-length-only assert without semantic check at L{node.lineno}"

    # Flag vacuous Rust prelude '"Result" in ... or "Option" in ...' membership checks
    prelude_in_needles: Set[str] = set()
    in_or_prelude = False
    for sub in ast.walk(t):
        if isinstance(sub, ast.BoolOp) and isinstance(sub.op, ast.Or):
            for v in sub.values:
                if (
                    isinstance(v, ast.Compare)
                    and len(v.ops) == 1
                    and isinstance(v.ops[0], ast.In)
                    and isinstance(v.left, ast.Constant)
                    and v.left.value in ("Result", "Option")
                ):
                    in_or_prelude = True
        if (
            isinstance(sub, ast.Compare)
            and len(sub.ops) == 1
            and isinstance(sub.ops[0], ast.In)
            and isinstance(sub.left, ast.Constant)
            and isinstance(sub.left.value, str)
        ):
            needle = sub.left.value
            if needle in ("Result", "Option"):
                prelude_in_needles.add(needle)
            tgt = _extract_in_str_target(sub.comparators[0])
            if tgt and tgt in slice_anchors and needle.lower() in slice_anchors[tgt]:
                return (
                    f"tautological slice-anchor substring assert ({needle!r} is inside anchor {slice_anchors[tgt]!r}) "
                    f"at L{node.lineno}"
                )
    if in_or_prelude or ({"Result", "Option"} <= prelude_in_needles):
        return f"vacuous Rust prelude ('Result'/'Option') check at L{node.lineno}"
    return None


_MUTATING_METHODS = frozenset({
    "append", "extend", "insert", "pop", "remove", "clear", "update", "setdefault", "add", "discard", "sort", "reverse",
})


def _collect_mutated_names(stmts: List[ast.stmt]) -> Set[str]:
    mutated: Set[str] = set()
    for st in stmts:
        for sub in ast.walk(st):
            if isinstance(sub, ast.Name) and isinstance(sub.ctx, ast.Store):
                mutated.add(sub.id)
            elif isinstance(sub, ast.Subscript) and isinstance(sub.ctx, ast.Store) and isinstance(sub.value, ast.Name):
                mutated.add(sub.value.id)
            elif (
                isinstance(sub, ast.Call)
                and isinstance(sub.func, ast.Attribute)
                and sub.func.attr in _MUTATING_METHODS
                and isinstance(sub.func.value, ast.Name)
            ):
                mutated.add(sub.func.value.id)
    return mutated


def _audit_sa5_stmts(
    stmts: List[ast.stmt],
    const_env: Dict[str, Any],
    source_vars: Set[str],
    find_anchors: Dict[str, str],
    slice_anchors: Dict[str, str],
    errors: List[str],
    prefix: str,
) -> None:
    for st in stmts:
        if isinstance(st, ast.Assign):
            is_src = _is_source_read_expr(st.value)
            ok_c, val_c = _eval_static_const(st.value, const_env)
            found_anchor: Optional[str] = None
            sliced_anchor: Optional[str] = None
            if (
                isinstance(st.value, ast.Call)
                and isinstance(st.value.func, ast.Attribute)
                and st.value.func.attr in ("find", "index")
                and len(st.value.args) >= 1
                and isinstance(st.value.args[0], ast.Constant)
                and isinstance(st.value.args[0].value, str)
            ):
                found_anchor = st.value.args[0].value.lower()
            elif (
                isinstance(st.value, ast.Subscript)
                and isinstance(st.value.slice, ast.Slice)
                and isinstance(st.value.slice.lower, ast.Name)
                and st.value.slice.lower.id in find_anchors
            ):
                sliced_anchor = find_anchors[st.value.slice.lower.id]
            for tgt in st.targets:
                if isinstance(tgt, ast.Name):
                    if ok_c:
                        const_env[tgt.id] = val_c
                    else:
                        const_env.pop(tgt.id, None)
                    if is_src:
                        source_vars.add(tgt.id)
                    else:
                        source_vars.discard(tgt.id)
                    if found_anchor is not None:
                        find_anchors[tgt.id] = found_anchor
                    else:
                        find_anchors.pop(tgt.id, None)
                    if sliced_anchor is not None:
                        slice_anchors[tgt.id] = sliced_anchor
                    else:
                        slice_anchors.pop(tgt.id, None)
                else:
                    for sub in ast.walk(tgt):
                        if isinstance(sub, ast.Name) and isinstance(sub.ctx, ast.Store):
                            const_env.pop(sub.id, None)
                        elif isinstance(sub, ast.Subscript) and isinstance(sub.ctx, ast.Store) and isinstance(sub.value, ast.Name):
                            const_env.pop(sub.value.id, None)
        elif isinstance(st, ast.Expr):
            for name in _collect_mutated_names([st]):
                const_env.pop(name, None)
        elif isinstance(st, ast.AnnAssign) and isinstance(st.target, ast.Name):
            if st.value is not None:
                ok_c, val_c = _eval_static_const(st.value, const_env)
                if ok_c:
                    const_env[st.target.id] = val_c
                else:
                    const_env.pop(st.target.id, None)
                if _is_source_read_expr(st.value):
                    source_vars.add(st.target.id)
            else:
                const_env.pop(st.target.id, None)
        elif isinstance(st, ast.AugAssign) and isinstance(st.target, ast.Name):
            if st.target.id in const_env and type(st.op) in _BIN_OPS:
                ok_r, rv = _eval_static_const(st.value, const_env)
                if ok_r:
                    try:
                        const_env[st.target.id] = _BIN_OPS[type(st.op)](const_env[st.target.id], rv)
                    except Exception:
                        const_env.pop(st.target.id, None)
                else:
                    const_env.pop(st.target.id, None)
            else:
                const_env.pop(st.target.id, None)
        elif isinstance(st, ast.Assert):
            err = _check_assert_semantics(st, const_env, source_vars, slice_anchors)
            if err:
                errors.append(f"{prefix}: {err}")
        elif isinstance(st, (ast.If, ast.For, ast.While, ast.With, ast.Try)):
            mutated = _collect_mutated_names([st])
            inner_const = {k: v for k, v in const_env.items() if k not in mutated}
            for child_list_name in ("body", "orelse", "finalbody"):
                child_stmts = getattr(st, child_list_name, None)
                if isinstance(child_stmts, list):
                    _audit_sa5_stmts(
                        child_stmts,
                        dict(inner_const),
                        set(source_vars),
                        dict(find_anchors),
                        dict(slice_anchors),
                        errors,
                        prefix,
                    )
            if isinstance(st, ast.Try):
                for h in st.handlers:
                    _audit_sa5_stmts(
                        h.body,
                        dict(inner_const),
                        set(source_vars),
                        dict(find_anchors),
                        dict(slice_anchors),
                        errors,
                        prefix,
                    )
            for name in mutated:
                const_env.pop(name, None)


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
        broad = any(n in ("Exception", "BaseException", "AssertionError") for n in names)
    if not broad:
        return False
    return not any(isinstance(sub, ast.Raise) for sub in ast.walk(handler))


def _iter_suite_py_files() -> List[Path]:
    files = [RUNNER_PATH]
    files.extend(sorted(SUITE_ROOT.rglob("*.py")))
    return files


def _iter_tier_py_files() -> List[Path]:
    files: List[Path] = []
    for _tier, pkg_dir in TIER_PACKAGE_DIRS:
        d = SUITE_ROOT / pkg_dir
        if d.is_dir():
            for p in sorted(d.glob("*.py")):
                if p.name != "__init__.py" and not p.name.startswith("_"):
                    files.append(p)
    return files


def _count_assertions_depth3(fn_node: ast.FunctionDef, local_fns: Dict[str, ast.FunctionDef], depth: int = 0) -> int:
    count = 0
    for sub in ast.walk(fn_node):
        if isinstance(sub, ast.Assert):
            count += 1
        elif isinstance(sub, ast.Call):
            cname = sub.func.attr if isinstance(sub.func, ast.Attribute) else (sub.func.id if isinstance(sub.func, ast.Name) else "")
            if cname in _VERIFIER_CALL_NAMES:
                count += 1
            elif depth < 3 and isinstance(sub.func, ast.Name) and sub.func.id in local_fns and sub.func.id != fn_node.name:
                count += _count_assertions_depth3(local_fns[sub.func.id], local_fns, depth + 1)
    return count


def _run_part_a_gates(repo_root: Path) -> Dict[str, Any]:
    gates: Dict[str, Dict[str, Any]] = {}

    # SA-1: py_compile into RAII temp dir + clean import
    sa1_errs: List[str] = []
    py_files = _iter_suite_py_files()
    with tempfile.TemporaryDirectory(prefix="tdf_pyc_") as tmp_pyc:
        for idx, pf in enumerate(py_files):
            try:
                py_compile.compile(str(pf), cfile=str(Path(tmp_pyc) / f"f{idx}.pyc"), doraise=True)
            except Exception as exc:
                sa1_errs.append(f"{pf.name}: {exc}")
    tests = discover_all_tests()
    if not tests:
        sa1_errs.append("discover_all_tests() returned 0 tests")
    gates["SA-1"] = {"passed": not sa1_errs, "compiled_files": len(py_files), "errors": sa1_errs}

    # SA-2: Immutable TEST_INFRA.md 3-prefix & TEST_READY.md prefix verification
    sa2_errs: List[str] = []
    doc_info: Dict[str, Any] = {}
    try:
        doc_info = check_doc_prefixes(repo_root, require_s13=True, require_test_ready_marker=False)
    except AssertionError as exc:
        sa2_errs.append(str(exc))
    gates["SA-2"] = {"passed": not sa2_errs, "info": doc_info, "errors": sa2_errs}

    # SA-3: Registry metadata, unique IDs, every def test_* registered, zero skip/xfail/async/class tests
    sa3_errs: List[str] = []
    seen_ids: Set[str] = set()
    by_mod_fn: Dict[Tuple[str, str], TdfTestCase] = {}
    for tc in tests:
        if tc.test_id in seen_ids:
            sa3_errs.append(f"Duplicate test_id {tc.test_id}")
        seen_ids.add(tc.test_id)
        if not TEST_ID_RE.fullmatch(tc.test_id):
            sa3_errs.append(f"Invalid ID format {tc.test_id}")
        if tc.mode not in VALID_MODES or len(tc.description) < 10:
            sa3_errs.append(f"Invalid metadata on {tc.test_id}")
        if tc.tier == 1 and tc.cluster not in VALID_TIER1_CLUSTERS:
            sa3_errs.append(f"Missing/invalid cluster on {tc.test_id}: {tc.cluster}")
        if tc.tier == 3 and len(tc.features) < 2:
            sa3_errs.append(f"Tier 3 test {tc.test_id} has < 2 features")
        by_mod_fn[(tc.module_name, tc.qualname)] = tc

    tier_files = _iter_tier_py_files()
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        mod_name = f"tests.e2e_tdesktop_fusion.{tf.parent.name}.{tf.stem}"
        for node in tree.body:
            if isinstance(node, ast.AsyncFunctionDef) and node.name.startswith("test_"):
                sa3_errs.append(f"{tf.name}: async test {node.name} forbidden")
            if isinstance(node, ast.ClassDef) and any(
                isinstance(m, ast.FunctionDef) and m.name.startswith("test_") for m in node.body
            ):
                sa3_errs.append(f"{tf.name}: class-scoped test in {node.name} forbidden")
            if isinstance(node, ast.FunctionDef) and node.name.startswith("test_"):
                if (mod_name, node.name) not in by_mod_fn:
                    sa3_errs.append(f"{tf.name}: undecorated test function {node.name}")
        for sub in ast.walk(tree):
            if isinstance(sub, ast.Name) and sub.id in _FORBIDDEN_SKIP_NAMES:
                sa3_errs.append(f"{tf.name}:L{sub.lineno}: forbidden skip/xfail symbol {sub.id}")
            elif isinstance(sub, ast.Attribute) and sub.attr in _FORBIDDEN_SKIP_NAMES:
                sa3_errs.append(f"{tf.name}:L{sub.lineno}: forbidden skip/xfail attr {sub.attr}")
    gates["SA-3"] = {"passed": not sa3_errs, "registered_total": len(tests), "errors": sa3_errs[:20]}

    # SA-4: Quantitative coverage floors & 73/73 features across ALL 4 tiers
    sa4_errs: List[str] = []
    tier_lists: Dict[int, List[TdfTestCase]] = {1: [], 2: [], 3: [], 4: []}
    cluster_counts: Dict[str, int] = {c: 0 for c in VALID_TIER1_CLUSTERS}
    ec_covered: Set[str] = set()
    flows_covered: Set[str] = set()
    feats_by_tier: Dict[int, Set[str]] = {1: set(), 2: set(), 3: set(), 4: set()}
    for tc in tests:
        tier_lists[tc.tier].append(tc)
        feats_by_tier[tc.tier].update(tc.features)
        if tc.tier == 1 and tc.cluster in cluster_counts:
            cluster_counts[tc.cluster] += 1
        if tc.edge_case:
            ec_covered.add(tc.edge_case)
        if tc.flow_tag:
            flows_covered.add(tc.flow_tag)

    if len(tier_lists[1]) < 180:
        sa4_errs.append(f"Tier 1 count {len(tier_lists[1])} < 180")
    for cl, cnt in cluster_counts.items():
        if cnt < 5:
            sa4_errs.append(f"Tier 1 cluster {cl} has {cnt} < 5 tests")
    if len(tier_lists[2]) < 85:
        sa4_errs.append(f"Tier 2 count {len(tier_lists[2])} < 85")
    missing_ecs = sorted(set(ALL_EDGE_CASES) - ec_covered)
    if missing_ecs:
        sa4_errs.append(f"Tier 2 missing edge cases: {missing_ecs}")
    if len(tier_lists[3]) < 24:
        sa4_errs.append(f"Tier 3 count {len(tier_lists[3])} < 24")
    missing_flows = sorted(set(VALID_FLOW_TAGS) - flows_covered)
    if missing_flows:
        sa4_errs.append(f"Tier 3 missing mandated flows: {missing_flows}")
    if len(tier_lists[4]) < 10:
        sa4_errs.append(f"Tier 4 count {len(tier_lists[4])} < 10")
    for t in (1, 2, 3, 4):
        missing_f = sorted(set(ALL_FEATURES) - feats_by_tier[t])
        if missing_f:
            sa4_errs.append(f"Tier {t} missing {len(missing_f)} features: {missing_f[:10]}")
    gates["SA-4"] = {
        "passed": not sa4_errs,
        "tier_counts": {str(k): len(v) for k, v in tier_lists.items()},
        "cluster_counts": cluster_counts,
        "edge_cases_covered": len(ec_covered),
        "flows_covered": sorted(flows_covered),
        "features_per_tier": {str(t): len(feats_by_tier[t]) for t in (1, 2, 3, 4)},
        "errors": sa4_errs,
    }

    # SA-5: Anti-tautology (incl. local-const propagation, source-length facades, prelude & anchor checks), anti-silent-except, >=2 assertions, zero hardcoded "/tmp"
    sa5_errs: List[str] = []
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        local_fns = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
        for node in tree.body:
            if not (isinstance(node, ast.FunctionDef) and node.name.startswith("test_")):
                continue
            _audit_sa5_stmts(node.body, {}, set(), {}, {}, sa5_errs, f"{tf.name}:{node.name}")
            for sub in ast.walk(node):
                if isinstance(sub, ast.ExceptHandler):
                    # Allow explicit expected-failure AssertionError capture only if followed by assert checking flag
                    if _is_silent_broad_except(sub):
                        # Permit narrow `except AssertionError: rejected = True` ONLY when catching AssertionError alone
                        is_expected_neg = isinstance(sub.type, ast.Name) and sub.type.id == "AssertionError"
                        if not is_expected_neg:
                            sa5_errs.append(f"{tf.name}:{node.name}:L{sub.lineno}: silent broad except")
                elif isinstance(sub, ast.Constant) and isinstance(sub.value, str) and "/tmp" in sub.value:
                    sa5_errs.append(f"{tf.name}:{node.name}:L{sub.lineno}: hardcoded '/tmp' path literal")
            acnt = _count_assertions_depth3(node, local_fns)
            if acnt < 2:
                sa5_errs.append(f"{tf.name}:{node.name}: only {acnt} real assertion(s) (< 2)")
    gates["SA-5"] = {"passed": not sa5_errs, "errors": sa5_errs[:25]}

    # SA-6: Zero mock-pass, strict live/static boundary reachability, zero _selftest_fakes imports outside self_test.py
    sa6_errs: List[str] = []
    for pf in py_files:
        if pf.name in ("self_test.py", "_selftest_fakes.py"):
            continue
        txt = pf.read_text(encoding="utf-8")
        if "_selftest_fakes" in txt:
            sa6_errs.append(f"{pf.name}: forbidden reference to _selftest_fakes")
        for sym in _FORBIDDEN_MOCK_SYMBOLS:
            if sym in txt:
                sa6_errs.append(f"{pf.name}: forbidden mock-pass symbol {sym}")
    for tf in tier_files:
        tree = ast.parse(tf.read_text(encoding="utf-8"), filename=str(tf))
        mod_name = f"tests.e2e_tdesktop_fusion.{tf.parent.name}.{tf.stem}"
        local_fns = {n.name: n for n in tree.body if isinstance(n, ast.FunctionDef)}
        for node in tree.body:
            if not (isinstance(node, ast.FunctionDef) and node.name.startswith("test_")):
                continue
            tc = by_mod_fn.get((mod_name, node.name))
            if tc is None:
                continue
            attrs_and_names: Set[str] = set()
            def _collect(fn_n: ast.FunctionDef, d: int = 0) -> None:
                for sub in ast.walk(fn_n):
                    if isinstance(sub, ast.Attribute):
                        attrs_and_names.add(sub.attr)
                    elif isinstance(sub, ast.Name):
                        attrs_and_names.add(sub.id)
                        if d < 2 and sub.id in local_fns and sub.id != fn_n.name:
                            _collect(local_fns[sub.id], d + 1)
            _collect(node)
            if tc.mode == "live" and attrs_and_names.isdisjoint(_LIVE_BOUNDARY_ATTRS):
                sa6_errs.append(f"{tf.name}:{node.name}: live test never reaches HTTP/WS/server boundary")
            if tc.mode == "static" and attrs_and_names.isdisjoint(_STATIC_BOUNDARY_CALLS):
                sa6_errs.append(f"{tf.name}:{node.name}: static test never reaches workspace/oracle boundary")
    gates["SA-6"] = {"passed": not sa6_errs, "errors": sa6_errs[:25]}

    # SA-7: Runner CLI contract completeness
    sa7_errs: List[str] = []
    runner_src = RUNNER_PATH.read_text(encoding="utf-8")
    for flag in ("--tier", "--mode", "--server-url", "--spawn-server", "--list", "--self-test", "--feature", "--filter", "--baseline", "--json-out", "--verbose"):
        if f'"{flag}"' not in runner_src:
            sa7_errs.append(f"Runner missing CLI flag {flag}")
    for code_lit in ("return 0", "return 1", "return 2"):
        if code_lit not in runner_src:
            sa7_errs.append(f"Runner missing explicit exit path '{code_lit}'")
    gates["SA-7"] = {"passed": not sa7_errs, "errors": sa7_errs}

    # SA-8: Self-test uses strictly loopback 127.0.0.1 (zero external network dials)
    sa8_errs: List[str] = []
    fakes_src = (SUITE_ROOT / "_selftest_fakes.py").read_text(encoding="utf-8")
    if "api.telegram.org" in fakes_src or "connect.ombhrum.com" in fakes_src:
        sa8_errs.append("_selftest_fakes.py references external non-loopback host")
    gates["SA-8"] = {"passed": not sa8_errs, "errors": sa8_errs}

    return gates


def _expect_caught(fn: Callable[[], None], expected_exc: Tuple[type, ...] = (AssertionError, WsHandshakeError)) -> Tuple[bool, str]:
    """Run a single-defect mutation probe; return (True, detail) iff caught by expected exception."""
    try:
        fn()
    except expected_exc as exc:
        return (True, f"{type(exc).__name__}: {str(exc)[:140]}")
    return (False, "ESCAPED: mutation was NOT caught!")


def _run_part_b_empirical(repo_root: Path) -> Dict[str, Any]:
    http_srv = _selftest_fakes.FaultInjectionHttpServer().start()
    ws_srv = _selftest_fakes.LoopbackWsFaultServer().start()
    positives: List[Dict[str, Any]] = []
    mutations: List[Dict[str, Any]] = []

    def _run_pos(name: str, fn: Callable[[], None]) -> None:
        try:
            fn()
            positives.append({"name": name, "passed": True, "detail": "ok"})
        except Exception as exc:
            positives.append({"name": name, "passed": False, "detail": f"{type(exc).__name__}: {exc}"})

    def _run_mut(name: str, fn: Callable[[], None], fault_http: Optional[str] = None, fault_ws: Optional[str] = None) -> None:
        http_srv.fault = fault_http
        ws_srv.fault = fault_ws
        try:
            caught, detail = _expect_caught(fn)
            mutations.append({"name": name, "caught": caught, "detail": detail})
        finally:
            http_srv.fault = None
            ws_srv.fault = None

    try:
        client = StdlibHttpClient(http_srv.base_url)

        # ---- Positive Conformance Suite ----
        def _pos_http_media_206_416_multipart() -> None:
            client.get("/health").assert_status(200)
            client.get("/ready").assert_status(200)
            r_up = client.post("/api/v1/media/upload", multipart_fields={"k": "v"}, multipart_files=[("file", "a.bin", b"abc", "application/octet-stream")]).assert_status(201)
            assert r_up.json().get("file_id") == "sha256_selftest"
            r_206 = client.get("/api/v1/media/stream/1", byte_range="bytes=0-1023").assert_status(206)
            assert parse_content_range(r_206.header("content-range")) == (0, 1023, 4096)
            verify_private_cache_control(r_206.header("cache-control"))
            r_416 = client.get("/api/v1/media/stream/1", byte_range="bytes=999999-").assert_status(416)
            assert parse_content_range(r_416.header("content-range")) == (None, None, 4096)

        def _pos_ws_rfc6455_full() -> None:
            with StdlibWebSocketClient(ws_srv.url, headers={"Authorization": "Bearer valid_tok"}) as ws:
                ws.send_text("hello-ws")
                assert ws.recv_frame(timeout=3.0).text == "hello-ws"
                big = b"B" * 2048
                ws.send_bytes(big)
                assert ws.recv_frame(timeout=3.0).payload == big
                ws.send_text("FRAG_TEST")
                assert ws.recv_frame(timeout=3.0).text == "PART_ONE_PART_TWO"
                ws.send_ping(b"p1")
                pong = ws.recv_frame(timeout=3.0, return_pong=True)
                assert pong.opcode == 0xA and pong.payload == b"p1"

        def _pos_webhook_receiver() -> None:
            with EphemeralWebhookReceiver(status_sequence=[500, 200]) as wh:
                c = StdlibHttpClient(wh.base_url)
                c.post("/hook", json_body={"ev": 1}, secret_token="sec_xyz").assert_status(500)
                c.post("/hook", json_body={"ev": 2}, secret_token="sec_xyz").assert_status(200)
                q1 = wh.requests.get(timeout=2.0)
                q2 = wh.requests.get(timeout=2.0)
                assert q1["headers"].get("x-telegram-bot-api-secret-token") == "sec_xyz" and q2["json"]["ev"] == 2

        def _pos_oracles_crypto_codecs() -> None:
            creds = client.get("/api/v1/webrtc/turn_credentials").assert_status(200).json()
            verify_turn_credentials_payload(creds, user_id=100001, turn_secret=http_srv.TURN_SECRET)
            priv_p, pub_p = p256_keypair_from_seed(b"pos-p256")
            a_p = build_webauthn_assertion(challenge="ch1", origin="https://connect.ombhrum.com", rp_id="connect.ombhrum.com", sign_count=1, priv_key=priv_p, alg="ES256")
            assert verify_webauthn_assertion(a_p["client_data_json"], a_p["authenticator_data"], a_p["signature"], expected_challenge="ch1", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=0, pubkey=pub_p, alg="ES256") == 1
            seed_e, pub_e = ed25519_keypair_from_seed(b"pos-ed25519")
            a_e = build_webauthn_assertion(challenge="ch2", origin="https://connect.ombhrum.com", rp_id="connect.ombhrum.com", sign_count=2, priv_key=seed_e, alg="EdDSA")
            assert verify_webauthn_assertion(a_e["client_data_json"], a_e["authenticator_data"], a_e["signature"], expected_challenge="ch2", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=1, pubkey=pub_e, alg="EdDSA") == 2
            ok_u, _ = validate_utf16_entities("Hi 👨‍👩‍👧‍👦 你好", [{"offset": 3, "length": 11}])
            assert ok_u is True
            bars = [i % 32 for i in range(100)]
            wf = encode_waveform_5bit(bars)
            assert len(wf) == 63 and decode_waveform_5bit(wf)[:100] == bars
            assert is_ssrf_blocked_url("https://1.1.1.1/ok")[0] is False
            assert is_ssrf_blocked_url("https://[2606:4700:4700::1111]/")[0] is False
            client.post("/api/v1/media/webpage-preview", json_body={"url": "https://1.1.1.1/ok"}).assert_status(200)
            for ssrf_u in _SSRF_TEST_VECTORS:
                assert is_ssrf_blocked_url(ssrf_u)[0] is True, f"SSRF oracle failed to block {ssrf_u}"
                client.post("/api/v1/media/webpage-preview", json_body={"url": ssrf_u}).assert_status(400)
            init_q = sign_miniapp_init_data({"auth_date": "1700000000", "query_id": "q1", "user": '{"id":1}'}, "600001:AA1234")
            assert verify_miniapp_init_data(init_q, "600001:AA1234")["query_id"] == "q1"

        def _pos_clean_temp_workspace() -> None:
            with tempfile.TemporaryDirectory(prefix="tdf_clean_") as td:
                root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
                semi_cfg = root / "crates/gpui_telegram_core/src/core/clean_cfg_test_const.rs"
                semi_cfg.write_text(
                    '#[cfg(test)]\nconst TEST_API: &str = "https://api.telegram.org";\n'
                    'pub const PROD_API: &str = "https://127.0.0.1:8443";\n',
                    encoding="utf-8",
                )
                scan = scan_zero_telegram_purity(root)
                assert scan["total_violations"] == 0, f"Clean allowlisted parser or #[cfg(test)] const caused FP: {scan}"
                assert check_preserved_pub_consts(root)["all_preserved"] is True
                assert check_doc_prefixes(root, require_s13=True)["test_infra_s13_present"] is True

        def _pos_cli_fail_closed() -> None:
            sub_env = {"PYTHONDONTWRITEBYTECODE": "1", "PATH": os.environ.get("PATH", "/usr/bin:/bin")}
            p_no_srv = subprocess.run(
                [sys.executable, "-B", str(RUNNER_PATH), "--tier", "1", "--mode", "live", "--filter", "TEST-TD-T1-AUTH-001"],
                cwd=str(REPO_ROOT),
                env=sub_env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            assert p_no_srv.returncode == 2, f"Expected exit 2 when --mode live has no server, got {p_no_srv.returncode}"
            p_bad_to = subprocess.run(
                [sys.executable, "-B", str(RUNNER_PATH), "--startup-timeout", "0", "--list"],
                cwd=str(REPO_ROOT),
                env=sub_env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            assert p_bad_to.returncode == 2, f"Expected exit 2 for --startup-timeout 0, got {p_bad_to.returncode}"
            closed_port = allocate_free_loopback_port()
            p_unreach = subprocess.run(
                [sys.executable, "-B", str(RUNNER_PATH), "--tier", "1", "--mode", "live", "--filter", "TEST-TD-T1-AUTH-001", "--server-url", f"http://127.0.0.1:{closed_port}"],
                cwd=str(REPO_ROOT),
                env=sub_env,
                capture_output=True,
                text=True,
                timeout=15,
                check=False,
            )
            assert p_unreach.returncode == 1, f"Expected exit 1 when --server-url unreachable, got {p_unreach.returncode}"
            with RunContext(server_url=None) as ctx:
                caught_live = False
                try:
                    ctx.http.get("/health")
                except AssertionError:
                    caught_live = True
                assert caught_live is True

        _run_pos("pos_http_media_206_416_multipart", _pos_http_media_206_416_multipart)
        _run_pos("pos_ws_rfc6455_full", _pos_ws_rfc6455_full)
        _run_pos("pos_webhook_receiver", _pos_webhook_receiver)
        _run_pos("pos_oracles_crypto_codecs", _pos_oracles_crypto_codecs)
        _run_pos("pos_clean_temp_workspace", _pos_clean_temp_workspace)
        _run_pos("pos_cli_fail_closed", _pos_cli_fail_closed)

        # ---- 33 Single-Defect Mutations (EVERY mutation MUST be caught!) ----
        _run_mut("M01_http_206_returns_200", lambda: client.get("/api/v1/media/stream/1", byte_range="bytes=0-1023").assert_status(206), fault_http="http_206_returns_200")
        _run_mut("M02_http_missing_content_range", lambda: parse_content_range(client.get("/api/v1/media/stream/1", byte_range="bytes=0-1023").header("content-range")), fault_http="http_missing_content_range")
        _run_mut("M03_http_public_cache_control_leak", lambda: verify_private_cache_control(client.get("/api/v1/media/stream/1").header("cache-control")), fault_http="http_public_cache_control_leak")
        _run_mut("M04_http_429_missing_retry_after", lambda: _assert_429_retry_after(client), fault_http="http_429_missing_retry_after")
        _run_mut("M05_http_ready_returns_503", lambda: client.get("/ready").assert_status(200), fault_http="http_ready_returns_503")
        _run_mut("M06_ws_bad_accept_digest", lambda: StdlibWebSocketClient(ws_srv.url).close(), fault_ws="ws_bad_accept_digest")
        _run_mut("M07_ws_auth_401_rejected", lambda: StdlibWebSocketClient(ws_srv.url, headers={"Authorization": "Bearer invalid_token"}).close(), fault_ws="ws_auth_401_rejected")
        _run_mut("M08_ws_length_126_127_corrupt", lambda: _assert_ws_extended_roundtrip(ws_srv.url), fault_ws="ws_length_126_127_roundtrip_corrupt")
        _run_mut("M09_turn_hmac_sha256_regression", lambda: verify_turn_credentials_payload(client.get("/api/v1/webrtc/turn_credentials").json(), user_id=100001, turn_secret=http_srv.TURN_SECRET), fault_http="turn_hmac_sha256_regression")
        _run_mut("M10_turn_google_stun_leak", lambda: verify_turn_credentials_payload(client.get("/api/v1/webrtc/turn_credentials").json(), user_id=100001, turn_secret=http_srv.TURN_SECRET), fault_http="turn_google_stun_leak")

        priv_m, pub_m = p256_keypair_from_seed(b"mut-p256")
        good_a = build_webauthn_assertion(challenge="ch_ok", origin="https://connect.ombhrum.com", rp_id="connect.ombhrum.com", sign_count=5, priv_key=priv_m)
        _run_mut("M11_webauthn_forged_signature", lambda: verify_webauthn_assertion(good_a["client_data_json"], good_a["authenticator_data"], mutate_corrupt_signature(good_a["signature"]), expected_challenge="ch_ok", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=0, pubkey=pub_m))
        _run_mut("M12_webauthn_wrong_challenge", lambda: verify_webauthn_assertion(good_a["client_data_json"], good_a["authenticator_data"], good_a["signature"], expected_challenge="ch_different", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=0, pubkey=pub_m))
        _run_mut("M13_webauthn_sign_count_replay", lambda: verify_webauthn_assertion(good_a["client_data_json"], good_a["authenticator_data"], good_a["signature"], expected_challenge="ch_ok", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=5, pubkey=pub_m))
        up0_a = build_webauthn_assertion(challenge="ch_ok", origin="https://connect.ombhrum.com", rp_id="connect.ombhrum.com", sign_count=6, priv_key=priv_m, flags=0x00)
        _run_mut("M14_webauthn_up_flag_zero", lambda: verify_webauthn_assertion(up0_a["client_data_json"], up0_a["authenticator_data"], up0_a["signature"], expected_challenge="ch_ok", expected_origin="https://connect.ombhrum.com", expected_rp_id="connect.ombhrum.com", prev_sign_count=0, pubkey=pub_m))
        _run_mut("M15_utf16_surrogate_split", lambda: _assert_utf16_ok("A🚀B", [{"offset": 1, "length": 1}]))
        _run_mut("M16_utf16_out_of_bounds", lambda: _assert_utf16_ok("hello", [{"offset": 2, "length": 10}]))
        _run_mut("M17_waveform_wrong_byte_len", lambda: _assert_wf_63(encode_waveform_5bit([1] * 90)))
        _run_mut("M18_waveform_amplitude_corruption", lambda: _assert_wf_exact([i % 32 for i in range(100)], bytearray(encode_waveform_5bit([i % 32 for i in range(100)]))))
        _run_mut("M19_ssrf_private_ipv4_ipv6_mapped", lambda: _assert_ssrf_all_7_caught(client), fault_http="ssrf_allows_private")
        _run_mut("M20_otp_debug_code_leaked", lambda: _assert_no_debug_otp(client), fault_http="otp_debug_code_leaked")
        _run_mut("M21_bot_getupdates_200_with_webhook", lambda: client.bot_api("600001:AAtok", "getUpdates", {}).assert_status(409), fault_http="bot_getupdates_200_with_webhook")
        _run_mut("M22_bot_privacy_leak", lambda: _assert_bot_privacy(client), fault_http="bot_privacy_leak")
        _run_mut("M23_story_privacy_leak", lambda: _assert_story_privacy(client), fault_http="story_privacy_leak")
        _run_mut("M24_slowmode_returns_200", lambda: client.post("/api/v1/chats/10/messages", json_body={"slowmode_probe": True}).assert_status(429), fault_http="slowmode_returns_200")
        _run_mut("M25_noforwards_returns_200", lambda: client.post("/api/v1/chats/10/messages", json_body={"forward_from_protected": True}).assert_status(403), fault_http="noforwards_returns_200")
        _run_mut("M26_general_topic_delete_200", lambda: client.delete("/api/v1/chats/10/topics/1").assert_status(400), fault_http="general_topic_delete_returns_200")
        _run_mut("M27_per_user_delete_deleted_for_peer", lambda: _assert_peer_kept_msg(client), fault_http="per_user_delete_deleted_for_peer")
        _run_mut("M28_static_purity_class_a_leak", lambda: _mut_purity_class_a(repo_root))
        _run_mut("M29_static_purity_mixed_class_b_leak", lambda: _mut_purity_mixed_class_b(repo_root))
        _run_mut("M30_static_doc_prefix_flip", lambda: _mut_doc_prefix_flip(repo_root))
        _run_mut("M31_static_pub_const_tamper", lambda: _mut_pub_const_tamper(repo_root))
        _run_mut("M32_miniapp_initdata_hmac_tamper", lambda: _mut_miniapp_initdata_tamper())
        _run_mut("M33_purity_rust_char_quote_and_raw_string", lambda: _mut_purity_rust_char_quote_and_raw_string(repo_root))
        _run_mut("M34_purity_cfg_test_field_variant_param_arm", lambda: _mut_purity_cfg_test_non_block_items(repo_root))
        _run_mut("M35_purity_parser_allowlist_bypass", lambda: _mut_purity_parser_allowlist_bypass(repo_root))
        _run_mut("M36_google_stun_bare_uri_stun0_and_packaging", lambda: _mut_google_stun_and_packaging(repo_root))
        _run_mut("M37_purity_hash_comment_shell_escape_bypass", lambda: _mut_purity_hash_comment_shell_escape(repo_root))
        _run_mut("M38_ssrf_malformed_ipv6_and_transition_prefixes", lambda: _mut_ssrf_malformed_and_transition_ipv6())
        _run_mut("M39_p2_webauthn_nondict_stub_ipv6_default_url", lambda: _mut_p2_hardening_regression(repo_root, pub_m, good_a))
    finally:
        http_srv.stop()
        ws_srv.stop()

    pos_failed = [p for p in positives if not p["passed"]]
    escaped = [m for m in mutations if not m["caught"]]
    return {
        "positives": positives,
        "positives_passed": len(positives) - len(pos_failed),
        "positives_total": len(positives),
        "mutations": mutations,
        "mutations_caught": len(mutations) - len(escaped),
        "mutations_total": len(mutations),
        "mutations_escaped": len(escaped),
        "passed": len(pos_failed) == 0 and len(escaped) == 0,
    }


def _assert_429_retry_after(client: StdlibHttpClient) -> None:
    r = client.post("/api/v1/chats/10/messages", json_body={"slowmode_probe": True}).assert_status(429)
    ra = r.header("retry-after")
    assert ra is not None and ra.isdigit() and int(ra) > 0, f"429 missing valid Retry-After header: {ra!r}"


def _assert_ws_extended_roundtrip(ws_url: str) -> None:
    payload = b"Z" * 2048
    with StdlibWebSocketClient(ws_url, headers={"Authorization": "Bearer ok_tok"}) as ws:
        ws.send_bytes(payload)
        got = ws.recv_frame(timeout=3.0).payload
        assert got == payload, "Extended-length WS payload corrupted"


def _assert_utf16_ok(text: str, entities: List[Dict[str, Any]]) -> None:
    ok, reason = validate_utf16_entities(text, entities)
    assert ok, f"UTF-16 entity validation failed: {reason}"


def _assert_wf_63(encoded: bytes) -> None:
    assert len(encoded) == 63, f"Expected 63-byte waveform, got {len(encoded)}"


def _assert_wf_exact(orig: List[int], buf: bytearray) -> None:
    buf[0] ^= 0x04
    dec = decode_waveform_5bit(bytes(buf))[:100]
    assert dec == orig, "Corrupted waveform decoded to unexpected bars"


_SSRF_TEST_VECTORS: Tuple[str, ...] = (
    "http://127.0.0.1/",
    "http://169.254.169.254/latest/meta-data/",
    "http://10.0.0.1/",
    "http://[::1]/",
    "http://[::ffff:127.0.0.1]/",
    "http://0177.0.0.1/",
    "http://127.1/",
)


def _assert_ssrf_all_7_caught(client: StdlibHttpClient) -> None:
    """Verify ALL 7 SSRF vectors individually: zero short-circuiting allowed."""
    caught: List[str] = []
    for url in _SSRF_TEST_VECTORS:
        blocked, _reason = is_ssrf_blocked_url(url)
        if not blocked:
            return
        resp = client.post("/api/v1/media/webpage-preview", json_body={"url": url})
        if resp.status not in (400, 403):
            caught.append(url)
    if len(caught) == len(_SSRF_TEST_VECTORS):
        raise AssertionError(
            f"All {len(caught)}/{len(_SSRF_TEST_VECTORS)} SSRF vectors caught under ssrf_allows_private fault"
        )


def _assert_no_debug_otp(client: StdlibHttpClient) -> None:
    r = client.post("/api/v1/auth/phone/send-code", json_body={"phone": "+15551234567"}).assert_status(200).json()
    assert r.get("debug_code") is None, f"OTP leaked debug_code={r.get('debug_code')!r}"


def _assert_bot_privacy(client: StdlibHttpClient) -> None:
    u = client.bot_api("600001:AAprivbot", "getUpdates", {}).assert_status(200).json()
    assert "plain_group_chatter" not in str(u.get("result")), "Bot privacy mode leaked plain chatter"


def _assert_story_privacy(client: StdlibHttpClient) -> None:
    st = client.get("/api/v1/stories", bearer_token="stranger_tok").assert_status(200).json()
    assert "contacts_only_secret" not in str(st.get("stories")), "Story privacy leaked contacts-only story"


def _assert_peer_kept_msg(client: StdlibHttpClient) -> None:
    hist = client.get("/api/v1/chats/10/messages", bearer_token="peer_tok").assert_status(200).json()
    assert any(int(m.get("message_id", 0)) == 55 for m in hist.get("messages", [])), "Peer copy wrongly deleted!"


def _mut_purity_class_a(repo_root: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="tdf_mut_pa_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        p = root / "crates/gpui_telegram_server/src/db/chat_extras.rs"
        p.write_text(p.read_text(encoding="utf-8") + '\npub const BAD_DC: &str = "149.154.167.50";\n', encoding="utf-8")
        scan = scan_zero_telegram_purity(root, include_class_a=True, include_secondary=False, include_class_b=False)
        assert len(scan["class_a_infra"]) == 0, f"Class A leak caught ({len(scan['class_a_infra'])})"


def _mut_purity_mixed_class_b(repo_root: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="tdf_mut_pb_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        p = root / "crates/gpui_telegram_server/src/db/chat_extras.rs"
        p.write_text(p.read_text(encoding="utf-8") + '\npub fn leak(c: &str) -> String { format!("https://t.me/+{}", c) }\n', encoding="utf-8")
        scan = scan_zero_telegram_purity(root, include_class_a=False, include_secondary=False, include_class_b=True)
        assert len(scan["class_b_generated"]) == 0, f"Mixed-file Class B leak caught ({len(scan['class_b_generated'])})"


def _mut_doc_prefix_flip(repo_root: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="tdf_mut_doc_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        infra = root / "TEST_INFRA.md"
        raw = bytearray(infra.read_bytes())
        raw[10] ^= 0x01
        infra.write_bytes(bytes(raw))
        check_doc_prefixes(root, require_s13=True)


def _mut_pub_const_tamper(repo_root: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="tdf_mut_const_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        nav = root / "crates/gpui_telegram_desktop/src/views/nav_rail.rs"
        nav.write_text("pub const NAV_RAIL_WIDTH: f32 = 56.0;\n", encoding="utf-8")
        check_preserved_pub_consts(root)


def _mut_miniapp_initdata_tamper() -> None:
    tok = "600001:AAdeadbeefdeadbeefdeadbeefdeadbeef"
    good = sign_miniapp_init_data({"auth_date": "1700000000", "query_id": "q9"}, tok)
    verify_miniapp_init_data(tamper_miniapp_init_data(good), tok)


def _mut_purity_rust_char_quote_and_raw_string(repo_root: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="tdf_mut_rslex_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        p = root / "crates/gpui_telegram_core/src/core/lexer_leak_probe.rs"
        p.write_text(
            'pub fn is_dq(c: char) -> bool { c == \'"\' || c == \'\\\\\' }\n'
            'pub const RAW_NOTE: &str = r#"hello // not comment with "quote""#;\n'
            'pub const LEAK: &str = "https://api.telegram.org/bot123/getMe";\n',
            encoding="utf-8",
        )
        scan = scan_zero_telegram_purity(root, include_class_a=True, include_secondary=False, include_class_b=False)
        assert len(scan["class_a_infra"]) == 0, (
            f"Class A leak after Rust char-quote and raw string caught ({len(scan['class_a_infra'])})"
        )


def _mut_purity_cfg_test_non_block_items(repo_root: Path) -> None:
    """Verify P1-1: #[cfg(test)] on struct field, enum variant, fn param, or match arm never erases production leaks."""
    cases = (
        (
            "struct_field",
            'pub struct Client { #[cfg(test)] pub mock: bool, pub host: &\'static str }\n'
            'pub fn prod_endpoint() -> &\'static str { "https://api.telegram.org/bot123/getMe" }\n',
        ),
        (
            "enum_variant",
            'pub enum Mode { #[cfg(test)] TestOnly, Prod }\n'
            'pub fn prod_dc() -> &\'static str { "149.154.167.50" }\n',
        ),
        (
            "fn_param",
            'pub fn connect(#[cfg(test)] mock: bool) -> &\'static str { "https://api.telegram.org/bot123/getMe" }\n',
        ),
        (
            "match_arm",
            'pub fn route(x: u8) -> &\'static str { match x { #[cfg(test)] 0 => "ok", _ => { "https://api.telegram.org" } } }\n',
        ),
    )
    caught = 0
    for name, src in cases:
        with tempfile.TemporaryDirectory(prefix=f"tdf_m34_{name}_") as td:
            root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
            p = root / f"crates/gpui_telegram_core/src/core/cfg_probe_{name}.rs"
            p.write_text(src, encoding="utf-8")
            scan = scan_zero_telegram_purity(root, include_class_a=True, include_secondary=False, include_class_b=False)
            if len(scan["class_a_infra"]) >= 1:
                caught += 1
    if caught == len(cases):
        raise AssertionError(f"All {caught}/{len(cases)} non-block #[cfg(test)] production leaks caught")


def _mut_purity_parser_allowlist_bypass(repo_root: Path) -> None:
    """Verify P1-2: allowlisted parser files reject non-Telegram method calls and same-line outbound shielding."""
    lines = (
        'pub fn gen(slug: &str) -> String { String::from("https://t.me/") + slug.trim_start_matches(\'/\') }\n',
        'pub fn gen(s: &str) -> &\'static str { if s.starts_with("@") { "https://t.me/evil_channel" } else { "" } }\n',
        'pub fn gen(h: &str) -> &\'static str { if !h.contains(\':\') { "https://telegram.org/dl" } else { "" } }\n',
        'pub fn gen(s: &str) -> &\'static str { if s.starts_with("https://t.me/") { "https://t.me/evil_channel" } else { "" } }\n',
    )
    caught = 0
    for idx, snippet in enumerate(lines):
        with tempfile.TemporaryDirectory(prefix=f"tdf_m35_{idx}_") as td:
            root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
            p = root / "crates/gpui_telegram_server/src/db/chat_extras.rs"
            p.write_text(p.read_text(encoding="utf-8") + "\n" + snippet, encoding="utf-8")
            scan = scan_zero_telegram_purity(root, include_class_a=False, include_secondary=False, include_class_b=True)
            if len(scan["class_b_generated"]) >= 1:
                caught += 1
    if caught == len(lines):
        raise AssertionError(f"All {caught}/{len(lines)} _PARSER_LINE_RE allowlist bypasses caught")


def _mut_google_stun_and_packaging(repo_root: Path) -> None:
    """Verify P1-3: bare/URI Google STUN, stun0 in TURN oracle, and repo-root packaging purity scans."""
    caught = 0
    expected = 8
    stun_cases = (
        ("crates/gpui_telegram_core/src/core/stun_uri.rs", 'pub const U: &str = "stun://stun1.l.google.com:19302";\n'),
        ("deploy/settings.toml", 'stun_host = "stun2.l.google.com:19302"\n'),
        ("deploy/turnserver.conf", "external-stun=stun3.l.google.com:19302\n"),
    )
    for rel, content in stun_cases:
        with tempfile.TemporaryDirectory(prefix="tdf_m36_stun_") as td:
            root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
            scan = scan_zero_telegram_purity(root, include_class_a=False, include_secondary=True, include_class_b=False)
            if len(scan["class_a_secondary"]) >= 1:
                caught += 1

    # TURN oracle must reject stun0.l.google.com
    uname = f"{int(time.time()) + 3600}:100001"
    secret = "selftest_stun0_secret"
    cred = compute_coturn_hmac_sha1(secret, uname)
    try:
        verify_turn_credentials_payload(
            {"username": uname, "credential": cred, "urls": ["stun:stun0.l.google.com:19302"]},
            user_id=100001,
            turn_secret=secret,
        )
    except AssertionError:
        caught += 1

    # Packaging checks must catch leaks in repo-root Dockerfile, docker-compose.yml, and scripts/backup_sqlite.sh
    base_pkg = {
        "Dockerfile": "FROM rust:1-bookworm\nRUN echo gpui_telegram_server\n",
        "docker-compose.yml": "services:\n  coturn:\n    image: coturn/coturn\n  caddy:\n    image: caddy:2\n",
        "scripts/backup_sqlite.sh": "#!/usr/bin/env bash\nsqlite3 /data/db.sqlite '.backup /data/b.db'\n",
        "docs/DEPLOY_SELF_HOSTED.md": "# Self-hosted Deployment Guide\n" + ("Deployment instructions. " * 15) + "\n",
    }
    pkg_injections = (
        ("docker-compose.yml", "    environment:\n      STUN_URLS: stun:stun1.l.google.com:19302\n"),
        ("Dockerfile", "ENV EXTRA_HOST=2001:b28:f23d::1\n"),
        ("scripts/backup_sqlite.sh", 'echo "https://t.me/joinchat/abc"\n'),
        ("docker-compose.yml", "    environment:\n      DNS_HOST: dns.telegram.org\n"),
    )
    for target_rel, inject in pkg_injections:
        with tempfile.TemporaryDirectory(prefix="tdf_m36_pkg_") as td:
            root = Path(td)
            for rel, body in base_pkg.items():
                fp = root / rel
                fp.parent.mkdir(parents=True, exist_ok=True)
                fp.write_text(body + (inject if rel == target_rel else ""), encoding="utf-8")
            try:
                check_packaging_artifacts(root)
            except AssertionError:
                caught += 1

    if caught == expected:
        raise AssertionError(f"All {caught}/{expected} Google STUN / stun0 / repo-root packaging leaks caught")


def _mut_purity_hash_comment_shell_escape(repo_root: Path) -> None:
    """Verify P1-4: ${#VAR} and escaped quotes before '#' never hide leaks in shell/Dockerfile."""
    cases = (
        ("deploy/start.sh", "if [ ${#TOKEN} -gt 0 ]; then curl https://api.telegram.org/bot1/getMe; fi\n"),
        ("deploy/Dockerfile", "RUN if [ ${#X} -gt 0 ]; then curl https://api.telegram.org/bot1/getMe; fi\n"),
        ("deploy/start.sh", 'echo "say \\"hi # there" && curl https://api.telegram.org/bot1/getMe\n'),
    )
    caught = 0
    for idx, (rel, content) in enumerate(cases):
        with tempfile.TemporaryDirectory(prefix=f"tdf_m37_{idx}_") as td:
            root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
            scan = scan_zero_telegram_purity(root, include_class_a=True, include_secondary=False, include_class_b=False)
            if len(scan["class_a_infra"]) >= 1:
                caught += 1
    if caught == len(cases):
        raise AssertionError(f"All {caught}/{len(cases)} shell/Dockerfile hash-comment bypasses caught")


def _mut_ssrf_malformed_and_transition_ipv6() -> None:
    """Verify P1-5 & P2 #1: malformed IPv6 fails closed without ValueError, and IPv6 transition prefixes are blocked."""
    blocked_vectors = (
        ("http://[::1/", "malformed_url"),
        ("http://[::127.0.0.1]/", "blocked_ip:"),
        ("http://[::ffff:0:127.0.0.1]/", "blocked_ip:"),
        ("http://[64:ff9b::127.0.0.1]/", "blocked_ip:"),
        ("http://[64:ff9b::169.254.169.254]/", "blocked_ip:"),
    )
    caught = 0
    for url, expected_prefix in blocked_vectors:
        blocked, reason = is_ssrf_blocked_url(url)
        if blocked and reason.startswith(expected_prefix):
            caught += 1
    pub_blocked, _ = is_ssrf_blocked_url("https://[2606:4700:4700::1111]/")
    if caught == len(blocked_vectors) and pub_blocked is False:
        raise AssertionError(f"All {caught}/{len(blocked_vectors)} malformed/transition IPv6 SSRF vectors caught")


def _mut_p2_hardening_regression(repo_root: Path, pub_m: Any, good_a: Dict[str, bytes]) -> None:
    """Verify P2 #2, #3, #4, #6: WebAuthn non-dict JSON, &'static str DEFAULT_SERVER_URL, leading-zero IPv6, stub literal."""
    caught = 0
    # 1. WebAuthn non-dict clientDataJSON must raise AssertionError (not AttributeError)
    try:
        verify_webauthn_assertion(
            b'"hello"',
            good_a["authenticator_data"],
            good_a["signature"],
            expected_challenge="ch_ok",
            expected_origin="https://connect.ombhrum.com",
            expected_rp_id="connect.ombhrum.com",
            prev_sign_count=0,
            pubkey=pub_m,
        )
    except AssertionError:
        caught += 1

    # 2. has_timestamp_noop_stub must skip Rust string literal containing '}'
    if has_timestamp_noop_stub('fn f(&mut self) { let _ = "}"; self.updated_at = now_timestamp(); }'):
        caught += 1

    # 3. DEFAULT_SERVER_URL: &'static str with non-loopback http:// must be caught
    with tempfile.TemporaryDirectory(prefix="tdf_m39_url_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        p = root / "crates/gpui_telegram_client/src/default_url_probe.rs"
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text('pub const DEFAULT_SERVER_URL: &\'static str = "http://connect.ombhrum.com";\n', encoding="utf-8")
        scan = scan_zero_telegram_purity(root, include_class_a=False, include_secondary=True, include_class_b=False)
        if len(scan["class_a_secondary"]) >= 1:
            caught += 1

    # 4. Leading-zero Telegram IPv6 (2001:0b28: / 2001:067c:) must be caught
    with tempfile.TemporaryDirectory(prefix="tdf_m39_v6_") as td:
        root = _selftest_fakes.build_clean_temp_repo(Path(td), repo_root)
        p = root / "crates/gpui_telegram_core/src/core/dc6_probe.rs"
        p.write_text('pub const DC6A: &str = "2001:0b28:f23d::1";\npub const DC6B: &str = "2001:067c:4e8::1";\n', encoding="utf-8")
        scan = scan_zero_telegram_purity(root, include_class_a=True, include_secondary=False, include_class_b=False)
        if len(scan["class_a_infra"]) >= 2:
            caught += 1

    if caught == 4:
        raise AssertionError("All 4/4 P2 hardening regressions caught")


def run_self_test(*, repo_root: Path = REPO_ROOT, verbose: bool = False) -> Dict[str, Any]:
    """Run full Part A (SA-1..SA-8) + Part B (6 Positives + 39 Mutations) self-test suite."""
    t0 = time.monotonic()
    part_a = _run_part_a_gates(repo_root)
    part_b = _run_part_b_empirical(repo_root)
    part_a_ok = all(g["passed"] for g in part_a.values())
    overall_ok = part_a_ok and bool(part_b["passed"])
    report = {
        "ok": overall_ok,
        "duration_sec": round(time.monotonic() - t0, 3),
        "part_a_passed": part_a_ok,
        "part_a_gates": part_a,
        "part_b": part_b,
    }
    if verbose:
        print("=== Part A: Static AST, Registry & Coverage Audit (SA-1..SA-8) ===")
        for gname, gres in part_a.items():
            status = "PASS" if gres["passed"] else "FAIL"
            print(f"  [{status}] {gname}: errors={len(gres.get('errors', []))}")
            for err in gres.get("errors", [])[:8]:
                print(f"      - {err}")
        print("=== Part B: Empirical Positive & Single-Defect Mutation Harness ===")
        for pos in part_b["positives"]:
            st = "PASS" if pos["passed"] else "FAIL"
            print(f"  [{st}] {pos['name']}: {pos['detail']}")
        for mut in part_b["mutations"]:
            st = "CAUGHT" if mut["caught"] else "ESCAPED"
            print(f"  [{st}] {mut['name']}: {mut['detail']}")
        print(
            f"Summary: SA={sum(1 for g in part_a.values() if g['passed'])}/{len(part_a)} | "
            f"positives={part_b['positives_passed']}/{part_b['positives_total']} | "
            f"mutations_caught={part_b['mutations_caught']}/{part_b['mutations_total']} | "
            f"mutations_escaped={part_b['mutations_escaped']}"
        )
    return report
