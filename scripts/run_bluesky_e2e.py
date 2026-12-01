#!/usr/bin/env python3
"""Bluesky (AT Protocol) Rust Rewrite & First-Class AI Bot E2E Runner & 7-Gate AST Self-Auditor.

100% Python 3.12 standard library. Zero external pip packages.
Always sets sys.dont_write_bytecode = True to keep the repo free of __pycache__/.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import ast
import datetime
import hashlib
import importlib
import json
import operator
import os
import py_compile
import re
import subprocess
import tempfile
import time
import traceback
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_bluesky.harness import (  # noqa: E402
    DEFAULT_LIVE_URL,
    BlueskyConfigError,
    BlueskyE2EEnv,
)
from tests.e2e_bluesky.registry import (  # noqa: E402
    ALL_FEATURES,
    SUITE_NAME,
    SUITE_SCHEMA_VERSION,
    TEST_ID_RE,
    TEST_INFRA_PREFIX_152875_LEN,
    TEST_INFRA_PREFIX_152875_SHA256,
    TEST_INFRA_PREFIX_224319_LEN,
    TEST_INFRA_PREFIX_224319_SHA256,
    TEST_INFRA_PREFIX_254968_LEN,
    TEST_INFRA_PREFIX_254968_SHA256,
    TEST_READY_PREFIX_43891_LEN,
    TEST_READY_PREFIX_43891_SHA256,
    TEST_REGISTRY,
    VALID_MODES_SET,
    BlueskyE2ETestCase,
)

ALL_BOUNDARY_CALL_NAMES: Set[str] = {
    "xrpc_get",
    "xrpc_post",
    "http_request",
    "rest_request",
    "bot_api_call",
    "ws_connect",
    "run_cargo_test",
    "probe_ui_full",
    "probe_ui_section",
    "probe_ui_scenario",
    "run_script",
    "check_artifact",
    "create_pds_account",
    "register_legacy_user",
    "create_bot_actor",
    "create_human_and_bot",
    "get_server_did_doc",
    "get_service_did_and_multikey",
    "make_unique_handle",
    "verify_car_v1",
    "verify_drisl_cbor",
    "verify_jwt",
    "verify_signed_label",
}

ASSERT_VERIFIER_NAMES: Set[str] = {
    "verify_car_v1",
    "verify_drisl_cbor",
    "verify_jwt",
    "verify_jwt_claims",
    "verify_commit_v3",
    "verify_signed_label",
    "verify_ecdsa_sha256",
    "walk_car_mst",
    "parse_car_v1",
    "parse_multikey",
    "parse_zstd_frame_header",
    "parse_accept_labelers",
    "parse_content_labelers",
    "parse_rfc9651_labelers",
    "require_json",
    "check_artifact",
}

SKIP_NAMES: Set[str] = {"skip", "xfail", "SkipTest", "skipIf", "skipUnless"}

# Dynamically constructed so SA-5 scan never triggers on its own blocklist
FORBIDDEN_MOCK_TOKENS: Tuple[str, ...] = (
    "BLUESKY_MOCK_" + "PASS",
    "FAKE_XRPC_" + "PASS",
    "MOCK_PDS_" + "PASS",
    "STUB_PASS_" + "FIXTURE",
    "DEFAULT_PASSING_" + "PROBE",
)

REQUIRED_CLI_FLAGS: Tuple[str, ...] = (
    "--self-audit",
    "--self-audit-features",
    "--self-audit-tiers",
    "--tier",
    "--mode",
    "--base-url",
    "--live-url",
    "--server-bin",
    "--probe-bin",
    "--probe-json",
    "--feature",
    "--filter",
    "--baseline",
    "--with-cargo",
    "--strict-dist",
    "--all",
    "--json-out",
    "--json-report",
    "--verbose",
)


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_feature_spec(
    specs: Optional[Sequence[str]],
    flag_name: str = "--feature",
) -> List[str]:
    if specs is None:
        return []
    result: List[str] = []
    for raw in specs:
        if not raw.strip():
            raise ValueError(f"Empty {flag_name} value; expected BSKY-F01..BSKY-F31")
        for token in raw.split(","):
            tok = token.strip().upper()
            if not tok:
                raise ValueError(
                    f"Empty token in {flag_name} {raw!r}; expected BSKY-F01..BSKY-F31"
                )
            m_range = re.fullmatch(r"BSKY-F(\d{1,2})\.\.BSKY-F(\d{1,2})", tok)
            if m_range:
                lo, hi = int(m_range.group(1)), int(m_range.group(2))
                if lo > hi or lo < 1 or hi > 31:
                    raise ValueError(f"Invalid feature range: {tok}")
                for idx in range(lo, hi + 1):
                    fid = f"BSKY-F{idx:02d}"
                    if fid not in result:
                        result.append(fid)
            else:
                if tok not in ALL_FEATURES:
                    raise ValueError(f"Unknown feature ID: {tok}")
                if tok not in result:
                    result.append(tok)
    return result


def parse_tiers(
    raw_tiers: Optional[Sequence[str]],
    run_all: bool,
    *,
    allow_tier5: bool = True,
    flag_name: str = "--tier",
) -> Tuple[List[int], bool]:
    tiers: List[int] = []
    want_tier5 = False
    if raw_tiers is not None:
        for item in raw_tiers:
            if not item.strip():
                raise ValueError(f"Empty {flag_name} value; expected 1, 2, 3, 4, or all")
            for part in item.split(","):
                p = part.strip().lower()
                if not p:
                    raise ValueError(f"Empty token in {flag_name} {item!r}")
                if p == "all":
                    for t in (1, 2, 3, 4):
                        if t not in tiers:
                            tiers.append(t)
                    continue
                if not p.isdigit():
                    raise ValueError(f"Invalid {flag_name} value {p!r}; expected 1..4 or all")
                val = int(p)
                if val == 5 and allow_tier5:
                    want_tier5 = True
                    continue
                if val not in (1, 2, 3, 4):
                    raise ValueError(f"Invalid tier {val}; expected 1, 2, 3, or 4")
                if val not in tiers:
                    tiers.append(val)
    if run_all:
        return [1, 2, 3, 4], want_tier5
    return sorted(tiers), want_tier5


def discover_test_module_files() -> List[Path]:
    pkg_dir = REPO_ROOT / "tests" / "e2e_bluesky"
    found: List[Path] = []
    for pattern in ("area*.py", "tier3_*.py", "tier4_*.py"):
        for p in sorted(pkg_dir.glob(pattern)):
            if p not in found:
                found.append(p)
    return sorted(found, key=lambda p: p.name)


def discover_and_import_test_modules() -> List[Path]:
    mod_files = discover_test_module_files()
    for mod_file in mod_files:
        mod_name = f"tests.e2e_bluesky.{mod_file.stem}"
        if mod_name not in sys.modules:
            importlib.import_module(mod_name)
    return mod_files


def _call_name(node: ast.Call) -> Optional[str]:
    if isinstance(node.func, ast.Name):
        return node.func.id
    if isinstance(node.func, ast.Attribute):
        return node.func.attr
    return None


def _decorator_name(dec: ast.expr) -> str:
    if isinstance(dec, ast.Call):
        return _decorator_name(dec.func)
    if isinstance(dec, ast.Name):
        return dec.id
    if isinstance(dec, ast.Attribute):
        return dec.attr
    return ""


_PURE_EVAL_BUILTINS: Dict[str, Any] = {
    "len": len,
    "bool": bool,
    "int": int,
    "float": float,
    "str": str,
    "abs": abs,
    "min": min,
    "max": max,
    "sum": sum,
    "all": all,
    "any": any,
    "list": list,
    "tuple": tuple,
    "set": set,
    "frozenset": frozenset,
    "dict": dict,
    "round": round,
    "ord": ord,
    "chr": chr,
}

_UNARY_OPS = {
    ast.Not: operator.not_,
    ast.UAdd: operator.pos,
    ast.USub: operator.neg,
    ast.Invert: operator.invert,
}

_BIN_OPS = {
    ast.Add: operator.add,
    ast.Sub: operator.sub,
    ast.Mult: operator.mul,
    ast.Div: operator.truediv,
    ast.FloorDiv: operator.floordiv,
    ast.Mod: operator.mod,
    ast.BitAnd: operator.and_,
    ast.BitOr: operator.or_,
    ast.BitXor: operator.xor,
}

_CMP_OPS = {
    ast.Eq: operator.eq,
    ast.NotEq: operator.ne,
    ast.Lt: operator.lt,
    ast.LtE: operator.le,
    ast.Gt: operator.gt,
    ast.GtE: operator.ge,
    ast.Is: operator.is_,
    ast.IsNot: operator.is_not,
    ast.In: lambda a, b: a in b,
    ast.NotIn: lambda a, b: a not in b,
}


def _is_nonempty_literal_container(node: ast.expr) -> bool:
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        return bool(node.elts) and not any(isinstance(e, ast.Starred) for e in node.elts)
    if isinstance(node, ast.Dict):
        return bool(node.keys) and not any(k is None for k in node.keys)
    return False


def _eval_static_const(node: ast.expr) -> Tuple[bool, Any]:
    """Pure AST evaluator for statically-constant expressions (anti-cheat SA-4)."""
    if isinstance(node, ast.Constant):
        return (True, node.value)
    if isinstance(node, (ast.List, ast.Tuple, ast.Set)):
        vals: List[Any] = []
        for elt in node.elts:
            if isinstance(elt, ast.Starred):
                return (False, None)
            ok, v = _eval_static_const(elt)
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
        out_d: Dict[Any, Any] = {}
        for k_node, v_node in zip(node.keys, node.values):
            if k_node is None:
                return (False, None)
            ok_k, kv = _eval_static_const(k_node)
            ok_v, vv = _eval_static_const(v_node)
            if not (ok_k and ok_v):
                return (False, None)
            try:
                out_d[kv] = vv
            except TypeError:
                return (False, None)
        return (True, out_d)
    if isinstance(node, ast.UnaryOp):
        op_fn = _UNARY_OPS.get(type(node.op))
        if op_fn is None:
            return (False, None)
        ok, v = _eval_static_const(node.operand)
        if not ok:
            return (False, None)
        try:
            return (True, op_fn(v))
        except Exception:
            return (False, None)
    if isinstance(node, ast.BinOp):
        ok_l, lv = _eval_static_const(node.left)
        ok_r, rv = _eval_static_const(node.right)
        if not (ok_l and ok_r):
            return (False, None)
        try:
            if isinstance(node.op, ast.Pow):
                if isinstance(rv, (int, float)) and abs(rv) <= 64:
                    return (True, operator.pow(lv, rv))
                return (False, None)
            if isinstance(node.op, ast.LShift):
                if isinstance(rv, int) and 0 <= rv <= 64:
                    return (True, operator.lshift(lv, rv))
                return (False, None)
            if isinstance(node.op, ast.RShift):
                if isinstance(rv, int) and 0 <= rv <= 64:
                    return (True, operator.rshift(lv, rv))
                return (False, None)
            op_fn = _BIN_OPS.get(type(node.op))
            if op_fn is None:
                return (False, None)
            return (True, op_fn(lv, rv))
        except Exception:
            return (False, None)
    if isinstance(node, ast.Compare):
        ok_cur, cur = _eval_static_const(node.left)
        if not ok_cur:
            return (False, None)
        for op, comp in zip(node.ops, node.comparators):
            cmp_fn = _CMP_OPS.get(type(op))
            if cmp_fn is None:
                return (False, None)
            ok_nxt, nxt = _eval_static_const(comp)
            if not ok_nxt:
                return (False, None)
            try:
                if not cmp_fn(cur, nxt):
                    return (True, False)
            except Exception:
                return (False, None)
            cur = nxt
        return (True, True)
    if isinstance(node, ast.BoolOp):
        is_or = isinstance(node.op, ast.Or)
        all_const = True
        last_val: Any = None
        for val_node in node.values:
            if is_or and _is_nonempty_literal_container(val_node):
                return (True, True)
            ok, v = _eval_static_const(val_node)
            if ok:
                last_val = v
                if is_or and bool(v):
                    return (True, v)
                if not is_or and not bool(v):
                    return (True, v)
            else:
                all_const = False
        if all_const:
            return (True, last_val)
        return (False, None)
    if isinstance(node, ast.IfExp):
        ok_t, tv = _eval_static_const(node.test)
        if ok_t:
            return _eval_static_const(node.body if tv else node.orelse)
        ok_b, bv = _eval_static_const(node.body)
        ok_e, ev = _eval_static_const(node.orelse)
        if ok_b and ok_e and bool(bv) == bool(ev):
            return (True, bool(bv))
        return (False, None)
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in _PURE_EVAL_BUILTINS
        and not node.keywords
    ):
        arg_vals: List[Any] = []
        for a in node.args:
            if isinstance(a, ast.Starred):
                return (False, None)
            ok_a, av = _eval_static_const(a)
            if not ok_a:
                return (False, None)
            arg_vals.append(av)
        try:
            return (True, _PURE_EVAL_BUILTINS[node.func.id](*arg_vals))
        except Exception:
            return (False, None)
    return (False, None)


def _is_trivial_assert(node: ast.Assert) -> Optional[str]:
    t = node.test
    if isinstance(t, (ast.List, ast.Tuple, ast.Set, ast.Dict)):
        return f"literal container assert at L{node.lineno}"
    ok_const, val = _eval_static_const(t)
    if ok_const:
        return f"statically-constant assert ({val!r}) at L{node.lineno}"
    if isinstance(t, ast.Compare):
        chain = [t.left, *t.comparators]
        for left_n, right_n in zip(chain, chain[1:]):
            if ast.dump(left_n) == ast.dump(right_n):
                return f"reflexive comparison tautology at L{node.lineno}"
    return None


def _except_type_name(node: ast.expr) -> Optional[str]:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def _expr_tail_name(node: ast.expr) -> Optional[str]:
    if isinstance(node, ast.Call):
        return _expr_tail_name(node.func)
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def _is_silent_broad_except(handler: ast.ExceptHandler) -> bool:
    broad_names = ("Exception", "BaseException", "AssertionError")
    broad = False
    if handler.type is None:
        broad = True
    elif _except_type_name(handler.type) in broad_names:
        broad = True
    elif isinstance(handler.type, ast.Tuple):
        for elt in handler.type.elts:
            if _except_type_name(elt) in broad_names:
                broad = True
    if not broad:
        return False
    return not any(isinstance(sub, ast.Raise) for sub in ast.walk(handler))


def _analyze_module_ast(
    mod_file: Path,
    tc_by_qualname: Dict[str, BlueskyE2ETestCase],
) -> Tuple[List[Tuple[str, str]], int]:
    """Run AST checks for SA-3, SA-4, and SA-5 on a single Bluesky E2E test module."""
    violations: List[Tuple[str, str]] = []
    source = mod_file.read_text(encoding="utf-8")
    rel = mod_file.relative_to(REPO_ROOT).as_posix()
    try:
        tree = ast.parse(source, filename=str(mod_file))
    except SyntaxError as exc:
        return ([("SA-1", f"AST parse failed for {rel}: {exc}")], 0)
    mod_name = f"tests.e2e_bluesky.{mod_file.stem}"

    for node in ast.walk(tree):
        if isinstance(node, ast.Call):
            cname = _call_name(node)
            if cname in SKIP_NAMES:
                violations.append(("SA-3", f"{rel}:L{node.lineno} forbidden skip/xfail call {cname!r}"))
        elif isinstance(node, ast.Raise) and node.exc is not None and not isinstance(node.exc, ast.Call):
            rname = _expr_tail_name(node.exc)
            if rname in SKIP_NAMES:
                violations.append(("SA-3", f"{rel}:L{node.lineno} forbidden skip raise {rname!r}"))
        elif isinstance(node, ast.AsyncFunctionDef):
            violations.append(("SA-3", f"{rel}:L{node.lineno} async def {node.name!r} unsupported"))
        elif isinstance(node, ast.ExceptHandler):
            if _is_silent_broad_except(node):
                violations.append(("SA-4", f"{rel}:L{node.lineno} broad except without re-raise"))
        elif isinstance(node, ast.ClassDef):
            for d in node.decorator_list:
                dname = _decorator_name(d)
                if dname in SKIP_NAMES:
                    violations.append(("SA-3", f"{rel}:L{node.lineno} forbidden class decorator @{dname}"))
            for cstmt in node.body:
                if isinstance(cstmt, ast.FunctionDef):
                    cdec_names = [_decorator_name(d) for d in cstmt.decorator_list]
                    for dname in cdec_names:
                        if dname in SKIP_NAMES:
                            violations.append(("SA-3", f"{rel}:L{cstmt.lineno} forbidden decorator @{dname}"))
                    if cstmt.name.startswith("test_") or "bluesky_e2e_test" in cdec_names:
                        violations.append(
                            ("SA-3", f"{rel}:L{cstmt.lineno} class-scoped test {node.name}.{cstmt.name!r} unsupported")
                        )

    funcs: Dict[str, ast.FunctionDef] = {}
    decorated_tests: List[ast.FunctionDef] = []
    for stmt in tree.body:
        if isinstance(stmt, ast.FunctionDef):
            funcs[stmt.name] = stmt
            dec_names = [_decorator_name(d) for d in stmt.decorator_list]
            for dname in dec_names:
                if dname in SKIP_NAMES:
                    violations.append(("SA-3", f"{rel}:L{stmt.lineno} forbidden decorator @{dname}"))
            has_reg = "bluesky_e2e_test" in dec_names
            if stmt.name.startswith("test_") and not has_reg:
                violations.append(("SA-3", f"{rel}:L{stmt.lineno} unregistered test function {stmt.name!r}"))
            if has_reg:
                decorated_tests.append(stmt)

    local_stats: Dict[str, Dict[str, Any]] = {}
    for fn_name, fn_node in funcs.items():
        non_doc = [
            s
            for s in fn_node.body
            if not (
                isinstance(s, ast.Expr)
                and isinstance(s.value, ast.Constant)
                and isinstance(s.value.value, str)
            )
            and not isinstance(s, ast.Pass)
        ]
        direct_asserts = 0
        calls: Set[str] = set()
        for sub in ast.walk(fn_node):
            if isinstance(sub, ast.Assert):
                triv = _is_trivial_assert(sub)
                if triv:
                    violations.append(("SA-4", f"{rel}:{fn_name} {triv}"))
                else:
                    direct_asserts += 1
            elif isinstance(sub, ast.Call):
                cname = _call_name(sub)
                if cname:
                    calls.add(cname)
                    if cname in ASSERT_VERIFIER_NAMES:
                        direct_asserts += 1
        local_stats[fn_name] = {
            "non_empty": len(non_doc) > 0,
            "direct_asserts": direct_asserts,
            "calls": calls,
            "lineno": fn_node.lineno,
        }

    for t_fn in decorated_tests:
        name = t_fn.name
        st = local_stats[name]
        if not st["non_empty"]:
            violations.append(("SA-4", f"{rel}:L{st['lineno']} {name!r} has empty/pass body"))
        visited: Set[str] = {name}
        frontier: List[Tuple[str, int]] = [(name, 0)]
        total_asserts = 0
        reached_calls: Set[str] = set()
        while frontier:
            cur, depth = frontier.pop(0)
            cst = local_stats.get(cur)
            if not cst:
                continue
            total_asserts += cst["direct_asserts"]
            reached_calls |= cst["calls"]
            if depth < 3:
                for callee in cst["calls"]:
                    if callee in local_stats and callee not in visited:
                        visited.add(callee)
                        frontier.append((callee, depth + 1))
        if total_asserts < 2:
            violations.append(
                ("SA-4", f"{rel}:{name} has only {total_asserts} real asserts/verifiers (need >= 2)")
            )
        if not (reached_calls & ALL_BOUNDARY_CALL_NAMES):
            violations.append(
                ("SA-5", f"{rel}:{name} does not reach any real opaque-box BlueskyE2EEnv boundary API")
            )
        qual = f"{mod_name}.{name}"
        if qual not in tc_by_qualname:
            violations.append(("SA-3", f"{rel}:{name} decorated with @bluesky_e2e_test but missing from registry"))

    return violations, len(decorated_tests)


def run_self_audit(
    feature_subset: Optional[Sequence[str]] = None,
    tier_subset: Optional[Sequence[int]] = None,
) -> Dict[str, Any]:
    """Execute all 7 strict AST/prefix/threshold/honesty gates SA-1..SA-7."""
    gate_errors: Dict[str, List[str]] = {f"SA-{i}": [] for i in range(1, 8)}
    pkg_dir = REPO_ROOT / "tests" / "e2e_bluesky"
    runner_path = Path(__file__).resolve()
    py_files = [runner_path] + sorted(pkg_dir.glob("*.py"))

    # SA-1: py_compile into RAII temp dir + dynamic imports + TEST_INFRA.md 3-prefix lock
    with tempfile.TemporaryDirectory(prefix="bluesky_sa1_compile_") as tmp_dir:
        for idx, pf in enumerate(py_files):
            try:
                py_compile.compile(str(pf), cfile=str(Path(tmp_dir) / f"m{idx}.pyc"), doraise=True)
            except py_compile.PyCompileError as exc:
                gate_errors["SA-1"].append(f"py_compile failed for {pf.name}: {exc}")

    mod_files = discover_test_module_files()
    if not mod_files:
        gate_errors["SA-1"].append("No area*/tier3_*/tier4_* test modules discovered under tests/e2e_bluesky/")
    for mod_file in mod_files:
        mod_name = f"tests.e2e_bluesky.{mod_file.stem}"
        if mod_name not in sys.modules:
            try:
                importlib.import_module(mod_name)
            except ValueError as exc:
                gate_errors["SA-3"].append(f"Registration/ID error in {mod_file.name}: {exc}")
            except Exception as exc:
                gate_errors["SA-1"].append(
                    f"Import failed for {mod_file.name}: {type(exc).__name__}: {exc}"
                )

    infra_path = REPO_ROOT / "TEST_INFRA.md"
    if not infra_path.is_file():
        gate_errors["SA-1"].append(f"Missing required TEST_INFRA.md at {infra_path}")
    else:
        infra_bytes = infra_path.read_bytes()
        if len(infra_bytes) <= TEST_INFRA_PREFIX_254968_LEN:
            gate_errors["SA-1"].append(
                f"TEST_INFRA.md size {len(infra_bytes)} <= {TEST_INFRA_PREFIX_254968_LEN}"
            )
        else:
            if hashlib.sha256(infra_bytes[:TEST_INFRA_PREFIX_152875_LEN]).hexdigest() != TEST_INFRA_PREFIX_152875_SHA256:
                gate_errors["SA-1"].append("TEST_INFRA.md[:152875] SHA-256 prefix corrupted!")
            if hashlib.sha256(infra_bytes[:TEST_INFRA_PREFIX_224319_LEN]).hexdigest() != TEST_INFRA_PREFIX_224319_SHA256:
                gate_errors["SA-1"].append("TEST_INFRA.md[:224319] SHA-256 prefix corrupted!")
            if hashlib.sha256(infra_bytes[:TEST_INFRA_PREFIX_254968_LEN]).hexdigest() != TEST_INFRA_PREFIX_254968_SHA256:
                gate_errors["SA-1"].append("TEST_INFRA.md[:254968] SHA-256 prefix corrupted!")
            tail = infra_bytes[TEST_INFRA_PREFIX_254968_LEN:].decode("utf-8", errors="replace")
            if not re.search(r"^## 13\.\s+Bluesky", tail, re.MULTILINE):
                gate_errors["SA-1"].append(
                    "TEST_INFRA.md missing appended '^## 13. Bluesky' heading after byte 254968"
                )

    # SA-3 metadata + ID checks
    seen_ids: Set[str] = set()
    tc_by_qualname: Dict[str, BlueskyE2ETestCase] = {}
    for tc in TEST_REGISTRY:
        tc_by_qualname[tc.qualname] = tc
        m = TEST_ID_RE.fullmatch(tc.id)
        if not m or int(m.group(1)) != tc.tier:
            gate_errors["SA-3"].append(f"Invalid ID or tier mismatch: {tc.id!r} (tier={tc.tier})")
        if tc.id in seen_ids:
            gate_errors["SA-3"].append(f"Duplicate ID {tc.id!r}")
        seen_ids.add(tc.id)
        if tc.tier not in (1, 2, 3, 4) or not tc.features or any(f not in ALL_FEATURES for f in tc.features):
            gate_errors["SA-3"].append(f"Invalid feature metadata on {tc.id}")
        if not tc.modes or any(md not in VALID_MODES_SET for md in tc.modes):
            gate_errors["SA-3"].append(f"Invalid modes {tc.modes!r} on {tc.id}")
        if len(tc.description.strip()) < 12:
            gate_errors["SA-3"].append(f"Short description on {tc.id}")
        if tc.tier == 3 and len(set(tc.features)) < 2:
            gate_errors["SA-2"].append(f"Tier 3 test {tc.id} tags < 2 distinct features")

    # SA-3 / SA-4 / SA-5 AST checks over discovered test modules + mock/tmp scan
    ast_audited = 0
    for mf in mod_files:
        viols, n_fn = _analyze_module_ast(mf, tc_by_qualname)
        ast_audited += n_fn
        for gate_id, msg in viols:
            gate_errors[gate_id].append(msg)

    for pf in py_files:
        txt = pf.read_text(encoding="utf-8")
        rel = pf.relative_to(REPO_ROOT).as_posix()
        for bad_tok in FORBIDDEN_MOCK_TOKENS:
            if bad_tok in txt:
                gate_errors["SA-5"].append(f"{rel} contains forbidden mock-pass symbol {bad_tok!r}")
        if pf.name not in ("harness.py", runner_path.name):
            try:
                pf_tree = ast.parse(txt, filename=str(pf))
            except SyntaxError:
                continue
            for node in ast.walk(pf_tree):
                if isinstance(node, ast.Constant) and isinstance(node.value, str):
                    s = node.value.strip()
                    if s == "/tmp" or s.startswith("/tmp/"):
                        gate_errors["SA-5"].append(
                            f"{rel}:L{getattr(node, 'lineno', 0)} hardcoded /tmp literal"
                        )

    # SA-2 & SA-6 quantitative thresholds & cross-tier representation matrix
    target_features = list(feature_subset) if feature_subset else list(ALL_FEATURES)
    target_tiers = sorted(set(tier_subset)) if tier_subset else [1, 2, 3, 4]
    is_full = (not feature_subset) and (not tier_subset)

    tier_totals = {1: 0, 2: 0, 3: 0, 4: 0}
    per_feat: Dict[str, Dict[str, int]] = {
        f: {"tier1": 0, "tier2": 0, "tier3": 0, "tier4": 0, "local": 0}
        for f in ALL_FEATURES
    }
    for tc in TEST_REGISTRY:
        tier_totals[tc.tier] += 1
        tk = f"tier{tc.tier}"
        for f in set(tc.features):
            per_feat[f][tk] += 1
            if "local" in tc.modes:
                per_feat[f]["local"] += 1

    if is_full:
        if tier_totals[1] < 155:
            gate_errors["SA-2"].append(f"Tier 1 count {tier_totals[1]} < 155")
        if tier_totals[2] < 155:
            gate_errors["SA-2"].append(f"Tier 2 count {tier_totals[2]} < 155")
        if tier_totals[3] < 31:
            gate_errors["SA-2"].append(f"Tier 3 count {tier_totals[3]} < 31")
        if tier_totals[4] < 16:
            gate_errors["SA-2"].append(f"Tier 4 count {tier_totals[4]} < 16")
        if len(TEST_REGISTRY) < 357:
            gate_errors["SA-2"].append(f"Total registered {len(TEST_REGISTRY)} < 357")

    for f in target_features:
        c = per_feat[f]
        if 1 in target_tiers and c["tier1"] < 5:
            gate_errors["SA-2"].append(f"{f} tier1={c['tier1']} < 5")
        if 2 in target_tiers and c["tier2"] < 5:
            gate_errors["SA-2"].append(f"{f} tier2={c['tier2']} < 5")
        if 3 in target_tiers and c["tier3"] < 2:
            gate_errors["SA-2"].append(f"{f} tier3={c['tier3']} < 2")
        if 4 in target_tiers and c["tier4"] < 1:
            gate_errors["SA-2"].append(f"{f} tier4={c['tier4']} < 1")

        # SA-6 cross-tier + local-mode representation
        missing_matrix = (
            (1 in target_tiers and c["tier1"] < 5)
            or (2 in target_tiers and c["tier2"] < 5)
            or (3 in target_tiers and c["tier3"] < 2)
            or (4 in target_tiers and c["tier4"] < 1)
            or c["local"] < 1
        )
        if missing_matrix:
            gate_errors["SA-6"].append(
                f"{f} incomplete representation across tiers {target_tiers} / local mode: {c}"
            )

    # SA-7: Runner CLI contract & TEST_READY.md prefix + honesty gate
    runner_src = runner_path.read_text(encoding="utf-8")
    runner_tree = ast.parse(runner_src, filename=str(runner_path))
    str_literals = {
        n.value
        for n in ast.walk(runner_tree)
        if isinstance(n, ast.Constant) and isinstance(n.value, str)
    }
    int_returns = {
        n.value.value
        for n in ast.walk(runner_tree)
        if (
            isinstance(n, ast.Return)
            and isinstance(n.value, ast.Constant)
            and isinstance(n.value.value, int)
            and not isinstance(n.value.value, bool)
        )
    }
    for flag in REQUIRED_CLI_FLAGS:
        if flag not in str_literals:
            gate_errors["SA-7"].append(f"Runner CLI missing required flag {flag!r}")
    for code in (0, 1, 2):
        if code not in int_returns:
            gate_errors["SA-7"].append(f"Runner CLI missing return exit code {code}")

    ready_md = REPO_ROOT / "TEST_READY.md"
    if not ready_md.is_file():
        gate_errors["SA-7"].append(f"Missing TEST_READY.md at {ready_md}")
    else:
        ready_bytes = ready_md.read_bytes()
        if len(ready_bytes) < TEST_READY_PREFIX_43891_LEN:
            gate_errors["SA-7"].append(
                f"TEST_READY.md truncated: {len(ready_bytes)} < {TEST_READY_PREFIX_43891_LEN}"
            )
        elif hashlib.sha256(ready_bytes[:TEST_READY_PREFIX_43891_LEN]).hexdigest() != TEST_READY_PREFIX_43891_SHA256:
            gate_errors["SA-7"].append("TEST_READY.md[:43891] SHA-256 prefix corrupted!")
        ready_txt = ready_bytes.decode("utf-8", errors="replace")
        full_suite_complete = (
            tier_totals[1] >= 155
            and tier_totals[2] >= 155
            and tier_totals[3] >= 31
            and tier_totals[4] >= 16
            and len(TEST_REGISTRY) >= 357
            and all(
                per_feat[f]["tier1"] >= 5
                and per_feat[f]["tier2"] >= 5
                and per_feat[f]["tier3"] >= 2
                and per_feat[f]["tier4"] >= 1
                for f in ALL_FEATURES
            )
        )
        if (not full_suite_complete) and re.search(
            r"BLUESKY_RUST_COMMUNITY_E2E\s*[:=]\s*READY", ready_txt, re.IGNORECASE
        ):
            gate_errors["SA-7"].append(
                "Honesty Violation: TEST_READY.md claims BLUESKY_RUST_COMMUNITY_E2E READY before full 31-feature 4-tier suite is complete"
            )

    gates_ok = {g: (len(errs) == 0) for g, errs in gate_errors.items()}
    flat_errors = [f"[{g}] {m}" for g, errs in gate_errors.items() for m in errs]
    return {
        "passed": all(gates_ok.values()),
        "scoped": not is_full,
        "scoped_features": target_features if feature_subset else None,
        "scoped_tiers": target_tiers if tier_subset else None,
        "gates": gates_ok,
        "total_registered": len(TEST_REGISTRY),
        "tier_totals": {str(k): v for k, v in tier_totals.items()},
        "per_feature_counts": per_feat,
        "ast_audited_functions": ast_audited,
        "errors": flat_errors,
    }


def _check_cargo_toml_lean_profiles() -> Dict[str, Any]:
    cargo_toml = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    for profile in ("[profile.dev]", "[profile.test]", "[profile.release]"):
        if profile not in cargo_toml:
            raise AssertionError(f"Root Cargo.toml missing {profile}")
    for key in ("debug = 0", 'strip = "debuginfo"', "incremental = false"):
        if key not in cargo_toml:
            raise AssertionError(f"Root Cargo.toml missing lean profile setting: {key}")
    return {"lean_profiles_ok": True}


def _check_governance_prefixes() -> Dict[str, Any]:
    infra = (REPO_ROOT / "TEST_INFRA.md").read_bytes()
    ready = (REPO_ROOT / "TEST_READY.md").read_bytes()
    assert len(infra) > TEST_INFRA_PREFIX_254968_LEN
    assert hashlib.sha256(infra[:TEST_INFRA_PREFIX_152875_LEN]).hexdigest() == TEST_INFRA_PREFIX_152875_SHA256
    assert hashlib.sha256(infra[:TEST_INFRA_PREFIX_224319_LEN]).hexdigest() == TEST_INFRA_PREFIX_224319_SHA256
    assert hashlib.sha256(infra[:TEST_INFRA_PREFIX_254968_LEN]).hexdigest() == TEST_INFRA_PREFIX_254968_SHA256
    assert len(ready) >= TEST_READY_PREFIX_43891_LEN
    assert hashlib.sha256(ready[:TEST_READY_PREFIX_43891_LEN]).hexdigest() == TEST_READY_PREFIX_43891_SHA256
    return {"test_infra_bytes": len(infra), "test_ready_bytes": len(ready)}


def _check_prior_openbot_self_audits() -> Dict[str, Any]:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    for script in ("scripts/run_openbot_uiux_e2e.py", "scripts/run_openbot_e2e_suite.py"):
        proc = subprocess.run(
            [sys.executable, "-B", str(REPO_ROOT / script), "--self-audit"],
            cwd=str(REPO_ROOT),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"Prior self-audit failed for {script} (rc={proc.returncode}): "
                f"{(proc.stderr or proc.stdout)[-400:]}"
            )
    return {"openbot_uiux": "pass", "openbot_suite": "pass"}


_REQUIRED_LEDGER_MARKERS: Tuple[str, ...] = (
    "PASS [Gate 1]:",
    "PASS [Gate 2]:",
    "PASS [Gate 3]:",
    "PASS [Gate 4]:",
    "PASS [Gate 5]:",
    "[PASS] Gate 6.1 (Inherited Paths):",
    "[PASS] Gate 6.1 (Target Files):",
    "[PASS] Gate 6.2 (Target Symbols):",
    "[PASS] Gate 6.2 (Boilerplate Burndown):",
    "[PASS] Gate 6.2 (Forensic Claim Closure):",
    "[PASS] Gate 6.3 (Workspace Compilation):",
    "[PASS] Gate 6.4 (Cargo Dependencies):",
    "[PASS] Gate 6.5 (Authentic Imports):",
    "[PASS] Gate 6.6 (Module Source Coverage):",
)


def _check_ledger_closure(strict_dist: bool = False) -> Dict[str, Any]:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    proc = subprocess.run(
        [
            sys.executable,
            "-B",
            str(REPO_ROOT / "scripts" / "verify_ledger_closure.py"),
            "--ci-without-upstream",
            "--skip-cargo",
        ],
        cwd=str(REPO_ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    out = proc.stdout + "\n" + proc.stderr
    if "Traceback (most recent call last):" in out or proc.returncode not in (0, 1):
        raise AssertionError(
            f"verify_ledger_closure.py crashed (rc={proc.returncode}): {out[-600:]}"
        )
    missing = [m for m in _REQUIRED_LEDGER_MARKERS if m not in out]
    if missing:
        raise AssertionError(f"verify_ledger_closure.py missing core PASS markers: {missing}")
    dist_staged = "[PASS] Gate 6.7" in out
    if strict_dist and (proc.returncode != 0 or not dist_staged):
        raise AssertionError(f"strict-dist required Gate 6.7 PASS (rc={proc.returncode})")
    return {"returncode": proc.returncode, "dist_binary_staged": dist_staged}


def run_baseline(
    *,
    strict_dist: bool = False,
    with_cargo: bool = False,
    verbose: bool = False,
) -> Dict[str, Any]:
    """Execute read-only workspace baseline non-regression checks."""
    steps_spec: List[Tuple[str, Any]] = [
        ("cargo_toml_lean_profiles", _check_cargo_toml_lean_profiles),
        ("governance_file_prefixes", _check_governance_prefixes),
        ("prior_openbot_self_audits", _check_prior_openbot_self_audits),
        ("ledger_closure_gate", lambda: _check_ledger_closure(strict_dist=strict_dist)),
    ]
    step_results: List[Dict[str, Any]] = []
    all_passed = True
    for step_name, fn in steps_spec:
        t0 = time.monotonic()
        try:
            detail = fn()
            ok = True
        except Exception as exc:
            detail = f"{type(exc).__name__}: {exc}"
            ok = False
            all_passed = False
        dt = round(time.monotonic() - t0, 4)
        step_results.append(
            {"step": step_name, "passed": ok, "duration_sec": dt, "detail": detail}
        )
        if verbose or not ok:
            print(f"[BASELINE {'PASS' if ok else 'FAIL'}] {step_name} ({dt:.3f}s)")
            if not ok:
                print(f"  -> {detail}")

    if with_cargo:
        t0 = time.monotonic()
        with BlueskyE2EEnv(mode="local", verbose=verbose) as env:
            try:
                res = env.run_cargo_test(
                    "gpui_telegram_desktop",
                    "openbot_uiux_refactor_e2e",
                    "ui_f18_",
                    min_passed=1,
                )
                ok = True
                detail = {"passed": res.total_passed, "target": res.target}
            except Exception as exc:
                ok = False
                all_passed = False
                detail = f"{type(exc).__name__}: {exc}"
        dt = round(time.monotonic() - t0, 4)
        step_results.append(
            {"step": "cargo_openbot_compat", "passed": ok, "duration_sec": dt, "detail": detail}
        )

    return {"passed": all_passed, "strict_dist": strict_dist, "steps": step_results}


def select_tests(
    tiers: Sequence[int],
    features: Sequence[str],
    mode: str,
    filter_regex: Optional[re.Pattern[str]],
) -> List[BlueskyE2ETestCase]:
    tier_set = set(tiers)
    feat_set = set(features)
    selected: List[BlueskyE2ETestCase] = []
    for tc in sorted(TEST_REGISTRY, key=lambda item: (item.tier, item.id)):
        if tier_set and tc.tier not in tier_set:
            continue
        if feat_set and not (set(tc.features) & feat_set):
            continue
        if mode in ("local", "live") and mode not in tc.modes:
            continue
        if filter_regex is not None:
            haystack = f"{tc.id} {' '.join(tc.features)} {tc.description} {tc.qualname}"
            if not (filter_regex.search(tc.id) or filter_regex.search(haystack)):
                continue
        selected.append(tc)
    return selected


def run_selected_tests(
    selected: Sequence[BlueskyE2ETestCase],
    *,
    mode: str,
    base_url: Optional[str],
    live_url: str,
    server_bin: Optional[str],
    probe_bin: Optional[str],
    probe_json: Optional[str],
    verbose: bool = False,
) -> Dict[str, Any]:
    passed = 0
    failed = 0
    results: List[Dict[str, Any]] = []

    local_env: Optional[BlueskyE2EEnv] = None
    live_env: Optional[BlueskyE2EEnv] = None
    try:
        if mode in ("local", "all"):
            local_env = BlueskyE2EEnv(
                mode="local",
                base_url=base_url if mode == "local" else None,
                live_url=live_url,
                server_bin=server_bin,
                probe_bin=probe_bin,
                probe_json=probe_json,
                verbose=verbose,
            )
        if mode in ("live", "all"):
            live_env = BlueskyE2EEnv(
                mode="live",
                base_url=base_url if mode == "live" else live_url,
                live_url=live_url,
                server_bin=server_bin,
                probe_bin=probe_bin,
                probe_json=probe_json,
                verbose=verbose,
            )

        for tc in selected:
            if mode == "local":
                env = local_env
            elif mode == "live":
                env = live_env
            else:
                env = local_env if "local" in tc.modes else live_env
            assert env is not None

            t0 = time.monotonic()
            err_msg: Optional[str] = None
            try:
                tc.fn(env)
                status = "passed"
                passed += 1
            except Exception as exc:
                status = "failed"
                failed += 1
                err_msg = f"{type(exc).__name__}: {exc}"
                if verbose:
                    traceback.print_exc()
            dt = round(time.monotonic() - t0, 4)
            entry: Dict[str, Any] = {
                "id": tc.id,
                "tier": tc.tier,
                "features": list(tc.features),
                "modes": list(tc.modes),
                "status": status,
                "duration_sec": dt,
            }
            if err_msg is not None:
                entry["error"] = err_msg
            results.append(entry)
            if verbose:
                print(f"[{'PASS' if status == 'passed' else 'FAIL'}] {tc.id} ({dt:.3f}s)")
                if err_msg:
                    print(f"  -> {err_msg}")
    finally:
        if local_env is not None:
            local_env.close()
        if live_env is not None:
            live_env.close()

    return {
        "selected": len(selected),
        "passed": passed,
        "failed": failed,
        "results": results,
    }


def run_tier5_adversarial(*, base_url: Optional[str], live_url: str, verbose: bool) -> Dict[str, Any]:
    adv_dir = REPO_ROOT / "tests" / "e2e_bluesky" / "tier5_adversarial"
    if not adv_dir.is_dir():
        return {
            "passed": False,
            "error": "Tier 5 adversarial directory tests/e2e_bluesky/tier5_adversarial/ does not exist yet (owned by M7)",
        }
    py_tests = sorted(adv_dir.glob("test_*.py"))
    if not py_tests:
        return {
            "passed": False,
            "error": "No test_*.py modules found under tests/e2e_bluesky/tier5_adversarial/",
        }
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    if base_url:
        env["BLUESKY_E2E_BASE_URL"] = base_url
    env["BLUESKY_E2E_LIVE_URL"] = live_url
    proc = subprocess.run(
        [sys.executable, "-B", "-m", "unittest", "discover", "-s", str(adv_dir), "-p", "test_*.py"],
        cwd=str(REPO_ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    if verbose or proc.returncode != 0:
        print(proc.stdout)
        print(proc.stderr, file=sys.stderr)
    return {
        "passed": proc.returncode == 0,
        "returncode": proc.returncode,
        "modules": [p.name for p in py_tests],
        "output_tail": (proc.stdout + "\n" + proc.stderr)[-800:],
    }


def _write_json_report(path: Optional[str], payload: Dict[str, Any]) -> None:
    if not path:
        return
    out = Path(path)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="Bluesky (AT Protocol) Rust Rewrite & First-Class AI Bot E2E Runner & Self-Auditor"
    )
    p.add_argument("--self-audit", action="store_true", help="Run 7-gate AST, prefix & honesty self-audit")
    p.add_argument("--self-audit-features", action="append", help="Optional feature subset for --self-audit")
    p.add_argument("--self-audit-tiers", action="append", help="Optional tier subset (e.g. 1,2) for --self-audit")
    p.add_argument("--tier", action="append", help="Tier(s) to run: 1,2,3,4,5,all (repeatable or CSV)")
    p.add_argument("--mode", choices=("local", "live", "all"), default="local", help="Execution mode (default: local)")
    p.add_argument("--base-url", help="Override target server URL (disables local auto-spawn in local mode)")
    p.add_argument("--live-url", default=DEFAULT_LIVE_URL, help=f"Live production URL (default: {DEFAULT_LIVE_URL})")
    p.add_argument("--server-bin", help="Explicit path to gpui_telegram_server binary")
    p.add_argument("--probe-bin", help="Explicit path to compiled bluesky_desktop_ui_e2e binary")
    p.add_argument("--probe-json", help="Explicit path to bluesky-desktop-ui-v1 JSON snapshot")
    p.add_argument("--feature", action="append", help="Feature ID(s) or range, e.g. BSKY-F01..BSKY-F19")
    p.add_argument("--filter", dest="filter_expr", help="Case-insensitive regex over test ID/features/description")
    p.add_argument("--baseline", action="store_true", help="Run workspace baseline non-regression gate")
    p.add_argument("--with-cargo", action="store_true", help="Include Cargo compat check inside --baseline")
    p.add_argument("--strict-dist", action="store_true", help="Require dist/ binary staged in --baseline")
    p.add_argument("--all", action="store_true", help="Run Tiers 1..4 plus --baseline")
    p.add_argument("--json-out", "--json-report", dest="json_out", help="Write structured JSON report to path")
    p.add_argument("-v", "--verbose", action="store_true", help="Verbose per-test output & tracebacks")
    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        return int(exc.code) if isinstance(exc.code, int) else 2

    eff_base = args.base_url or (args.live_url if args.mode == "live" else "auto-local")
    report: Dict[str, Any] = {
        "ok": False,
        "suite": SUITE_NAME,
        "schema_version": SUITE_SCHEMA_VERSION,
        "mode": args.mode,
        "base_url": eff_base,
        "live_url": args.live_url,
        "timestamp": _utc_now(),
    }

    want_tests = bool(
        args.all
        or args.tier is not None
        or args.feature is not None
        or args.filter_expr is not None
    )
    if not (args.self_audit or args.baseline or want_tests):
        report["usage_error"] = (
            "Specify at least one action: --self-audit, --baseline, --tier, --feature, --filter, or --all"
        )
        print(f"ERROR: {report['usage_error']}", file=sys.stderr)
        _write_json_report(args.json_out, report)
        return 2

    try:
        tiers, want_tier5 = parse_tiers(args.tier, args.all, allow_tier5=True, flag_name="--tier")
        features = parse_feature_spec(args.feature, flag_name="--feature")
        audit_features = parse_feature_spec(args.self_audit_features, flag_name="--self-audit-features")
        audit_tiers, _ = parse_tiers(
            args.self_audit_tiers, False, allow_tier5=False, flag_name="--self-audit-tiers"
        )
        if args.filter_expr is not None and args.filter_expr == "":
            raise ValueError("Empty --filter regex is not allowed")
        for flag_name, flag_val in (
            ("--base-url", args.base_url),
            ("--live-url", args.live_url),
            ("--server-bin", args.server_bin),
            ("--probe-bin", args.probe_bin),
            ("--probe-json", args.probe_json),
        ):
            if flag_val is not None and not flag_val.strip():
                raise ValueError(f"Empty {flag_name} value is not allowed")
        filter_re = re.compile(args.filter_expr, re.IGNORECASE) if args.filter_expr is not None else None
    except (ValueError, re.error) as exc:
        report["usage_error"] = str(exc)
        print(f"ERROR: {exc}", file=sys.stderr)
        _write_json_report(args.json_out, report)
        return 2

    overall_ok = True

    if args.self_audit:
        sa = run_self_audit(
            feature_subset=audit_features or None,
            tier_subset=audit_tiers or None,
        )
        report["self_audit"] = sa
        passed_gates = sum(1 for v in sa["gates"].values() if v)
        scope_tag = "SCOPED" if sa["scoped"] else "FULL"
        print(
            f"[SELF-AUDIT {scope_tag} {'PASS' if sa['passed'] else 'FAIL'}] "
            f"{passed_gates}/7 gates | registered={sa['total_registered']} "
            f"(T1={sa['tier_totals']['1']}, T2={sa['tier_totals']['2']}, "
            f"T3={sa['tier_totals']['3']}, T4={sa['tier_totals']['4']})"
        )
        if args.verbose or not sa["passed"]:
            for g, ok_g in sa["gates"].items():
                print(f"  {g}: {'PASS' if ok_g else 'FAIL'}")
            for err in sa["errors"]:
                print(f"  ERROR: {err}")
        if not sa["passed"]:
            overall_ok = False

    if want_tests and (tiers or not want_tier5):
        try:
            discover_and_import_test_modules()
        except Exception as exc:
            report["import_error"] = f"{type(exc).__name__}: {exc}"
            print(f"ERROR: Failed to import Bluesky test modules: {report['import_error']}", file=sys.stderr)
            _write_json_report(args.json_out, report)
            return 1
        selected = select_tests(tiers, features, args.mode, filter_re)
        if not selected:
            report["usage_error"] = (
                f"0 tests matched --mode={args.mode} --tier={tiers} --feature={features}"
            )
            print(f"ERROR: {report['usage_error']}", file=sys.stderr)
            _write_json_report(args.json_out, report)
            return 2
        try:
            exec_res = run_selected_tests(
                selected,
                mode=args.mode,
                base_url=args.base_url,
                live_url=args.live_url,
                server_bin=args.server_bin,
                probe_bin=args.probe_bin,
                probe_json=args.probe_json,
                verbose=args.verbose,
            )
        except BlueskyConfigError as exc:
            report["usage_error"] = str(exc)
            print(f"ERROR: {exc}", file=sys.stderr)
            _write_json_report(args.json_out, report)
            return 2
        report["e2e_execution"] = exec_res
        print(
            f"[E2E {'PASS' if exec_res['failed'] == 0 else 'FAIL'}] "
            f"mode={args.mode} passed={exec_res['passed']}/{exec_res['selected']} failed={exec_res['failed']}"
        )
        if exec_res["failed"] > 0:
            overall_ok = False

    if want_tier5:
        t5_res = run_tier5_adversarial(
            base_url=args.base_url,
            live_url=args.live_url,
            verbose=args.verbose,
        )
        report["tier5_adversarial"] = t5_res
        print(f"[TIER5 {'PASS' if t5_res['passed'] else 'FAIL'}]")
        if not t5_res["passed"]:
            overall_ok = False

    if args.baseline or args.all:
        base_res = run_baseline(
            strict_dist=args.strict_dist,
            with_cargo=args.with_cargo,
            verbose=args.verbose,
        )
        report["baseline"] = base_res
        print(
            f"[BASELINE {'PASS' if base_res['passed'] else 'FAIL'}] "
            f"steps={len(base_res['steps'])}"
        )
        if not base_res["passed"]:
            overall_ok = False

    report["ok"] = overall_ok
    _write_json_report(args.json_out, report)
    if overall_ok:
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
