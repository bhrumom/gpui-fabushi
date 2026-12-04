#!/usr/bin/env python3
"""Opaque-box 4-tier E2E runner for OpenCode-Rune Absorption, Paid Subscriptions & Link-Subscription (OC-F01..OC-F36).

Strict exit codes:
  0 - All requested checks/tests passed.
  1 - Test failure, --self-audit failure, --baseline failure, or server unreachable/unhealthy.
  2 - CLI usage error, invalid flags/regex, 0 matched tests, or fail-closed missing server binary/URL.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import sys
import time
import traceback
import unittest
import urllib.parse
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

sys.dont_write_bytecode = True

_REPO_ROOT = Path(__file__).resolve().parent.parent
if str(_REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(_REPO_ROOT))

from tests.e2e_opencode_rune.baseline import run_baseline_checks
from tests.e2e_opencode_rune.config import ALL_FEATURES, SUITE_ROOT, VALID_TIERS
from tests.e2e_opencode_rune.harness import (
    ManagedServerProcess,
    RunContext,
    ServerUnreachableError,
    StdlibHttpClient,
)
from tests.e2e_opencode_rune.registry import OcTestCase, discover_all_tests
from tests.e2e_opencode_rune.self_audit import run_self_audit


class CliUsageError(ValueError):
    """Raised on CLI argument validation failure (maps to exit code 2)."""


class _StrictArgumentParser(argparse.ArgumentParser):
    def error(self, message: str) -> None:
        raise CliUsageError(message)


def _write_json_report(path_str: Optional[str], payload: Dict[str, Any]) -> None:
    if not path_str:
        return
    p = Path(path_str)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def _parse_tiers(raw_list: Optional[Sequence[str]]) -> Tuple[Set[int], bool]:
    if not raw_list:
        return (set(VALID_TIERS), False)
    tiers: Set[int] = set()
    include_t5 = False
    for entry in raw_list:
        parts = [p.strip().lower() for p in entry.split(",")]
        if not parts or any(not p for p in parts):
            raise CliUsageError(f"Empty/invalid --tier specification: {entry!r}")
        for tok in parts:
            if tok == "all":
                tiers.update(VALID_TIERS)
            elif tok == "5":
                include_t5 = True
            elif tok in ("1", "2", "3", "4"):
                tiers.add(int(tok))
            else:
                raise CliUsageError(f"Invalid --tier value {tok!r}; expected 1|2|3|4|5|all")
    return (tiers, include_t5)


def _parse_features(raw_list: Optional[Sequence[str]]) -> Optional[Set[str]]:
    if not raw_list:
        return None
    valid_set = set(ALL_FEATURES)
    selected: Set[str] = set()
    for entry in raw_list:
        parts = [p.strip().upper() for p in entry.split(",")]
        if not parts or any(not p for p in parts):
            raise CliUsageError(f"Empty/invalid --feature specification: {entry!r}")
        for tok in parts:
            if ".." in tok:
                bounds = tok.split("..", 1)
                lo, hi = bounds[0].strip(), bounds[1].strip()
                if lo not in valid_set or hi not in valid_set:
                    raise CliUsageError(f"Invalid --feature range {tok!r}")
                i0 = ALL_FEATURES.index(lo)
                i1 = ALL_FEATURES.index(hi)
                if i0 > i1:
                    raise CliUsageError(f"Reversed --feature range {tok!r}")
                selected.update(ALL_FEATURES[i0 : i1 + 1])
            else:
                if tok not in valid_set:
                    raise CliUsageError(f"Unknown feature ID {tok!r}; expected OC-F01..OC-F36")
                selected.add(tok)
    return selected


def _parse_ids(raw_list: Optional[Sequence[str]]) -> Optional[Set[str]]:
    if not raw_list:
        return None
    out: Set[str] = set()
    for entry in raw_list:
        parts = [p.strip() for p in entry.split(",")]
        if not parts or any(not p for p in parts):
            raise CliUsageError(f"Empty/invalid --id specification: {entry!r}")
        out.update(parts)
    return out


def _validate_server_url(url: str) -> str:
    parsed = urllib.parse.urlparse(url.strip())
    if parsed.scheme.lower() not in ("http", "https") or not parsed.hostname:
        raise CliUsageError(f"Invalid --server-url/--base-url: {url!r}")
    return url.strip().rstrip("/")


def _auto_discover_server_bin() -> Optional[Path]:
    env_bin = os.environ.get("GPUI_TELEGRAM_SERVER_BIN")
    candidates: List[Path] = []
    if env_bin:
        candidates.append(Path(env_bin))
    candidates.extend([
        _REPO_ROOT / "target" / "debug" / "gpui_telegram_server",
        _REPO_ROOT / "target" / "release" / "gpui_telegram_server",
    ])
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    return None


def _select_tests(
    all_tests: List[OcTestCase],
    *,
    tiers: Set[int],
    features: Optional[Set[str]],
    ids: Optional[Set[str]],
    regex: Optional[re.Pattern[str]],
    cli_mode: str,
) -> List[OcTestCase]:
    matched: List[OcTestCase] = []
    for tc in all_tests:
        if tc.tier not in tiers:
            continue
        if cli_mode == "static" and tc.mode != "static":
            continue
        if cli_mode == "live" and tc.mode != "live_server":
            continue
        if features is not None and not (features & set(tc.features)):
            continue
        if ids is not None and tc.test_id not in ids:
            continue
        if regex is not None:
            haystack = " ".join([tc.test_id, " ".join(tc.features), tc.description, tc.module, tc.qualname])
            if not regex.search(haystack):
                continue
        matched.append(tc)
    return matched


def _run_tier5_adversarial(verbose: bool) -> Dict[str, Any]:
    t5_dir = SUITE_ROOT / "tier5_adversarial"
    if not t5_dir.is_dir():
        return {"passed": False, "error": f"Tier 5 directory missing: {t5_dir}", "tests_run": 0}
    loader = unittest.TestLoader()
    suite = loader.discover(str(t5_dir), pattern="test_*.py", top_level_dir=str(_REPO_ROOT))
    runner = unittest.TextTestRunner(verbosity=2 if verbose else 1)
    result = runner.run(suite)
    return {
        "passed": result.wasSuccessful() and result.testsRun > 0,
        "tests_run": result.testsRun,
        "failures": len(result.failures),
        "errors": len(result.errors),
    }


def _build_parser() -> _StrictArgumentParser:
    p = _StrictArgumentParser(prog="run_opencode_rune_e2e.py")
    p.add_argument("--tier", action="append", help="Tier filter: 1|2|3|4|5|all (repeatable/CSV)")
    p.add_argument("--feature", action="append", help="Feature filter: OC-Fxx or OC-F01..OC-F13")
    p.add_argument("--id", action="append", help="Exact test_id filter (repeatable/CSV)")
    p.add_argument("--filter", dest="filter_regex", default=None, help="Case-insensitive regex filter")
    p.add_argument("--mode", choices=("local", "live", "static", "all"), default="local")
    p.add_argument("--server-url", "--base-url", dest="server_url", default=None)
    p.add_argument("--spawn-server", "--server-bin", dest="spawn_server", default=None)
    p.add_argument("--startup-timeout", type=float, default=25.0)
    p.add_argument("--no-cargo", action="store_true", default=False)
    p.add_argument("--list", action="store_true", default=False)
    p.add_argument("--json", action="store_true", default=False)
    p.add_argument("--self-audit", "--self-test", dest="self_audit", action="store_true", default=False)
    p.add_argument("--baseline", action="store_true", default=False)
    p.add_argument("--strict-guardrails", action="store_true", default=False)
    p.add_argument("--strict-dist", action="store_true", default=False)
    p.add_argument("--all", dest="run_all", action="store_true", default=False)
    p.add_argument("--json-out", "--json-report", dest="json_out", default=None)
    p.add_argument("-v", "--verbose", action="store_true", default=False)
    return p


def _summarize_tests(tests: Sequence[OcTestCase]) -> Dict[str, Any]:
    tier_counts: Dict[str, int] = {}
    mode_counts: Dict[str, int] = {}
    feats: Set[str] = set()
    for tc in tests:
        tier_counts[str(tc.tier)] = tier_counts.get(str(tc.tier), 0) + 1
        mode_counts[tc.mode] = mode_counts.get(tc.mode, 0) + 1
        feats.update(tc.features)
    return {
        "total": len(tests),
        "tier_counts": tier_counts,
        "mode_counts": mode_counts,
        "features_covered": sorted(feats),
        "features_count": len(feats),
        "tests": [tc.to_dict() for tc in tests],
    }


def _main_impl(argv: Sequence[str], report: Dict[str, Any]) -> int:
    args = _build_parser().parse_args(list(argv))
    report["cli_args"] = vars(args)

    if not math.isfinite(args.startup_timeout) or args.startup_timeout <= 0.0:
        raise CliUsageError(f"--startup-timeout must be finite and > 0, got {args.startup_timeout!r}")
    if args.server_url and args.spawn_server:
        raise CliUsageError("--server-url/--base-url and --spawn-server/--server-bin are mutually exclusive")

    ext_url: Optional[str] = _validate_server_url(args.server_url) if args.server_url else None
    spawn_bin: Optional[Path] = None
    if args.spawn_server:
        spawn_bin = Path(args.spawn_server)
        if not spawn_bin.is_file() or not os.access(spawn_bin, os.X_OK):
            raise CliUsageError(f"--spawn-server/--server-bin is not an executable file: {spawn_bin}")

    regex_pat: Optional[re.Pattern[str]] = None
    if args.filter_regex is not None:
        if not args.filter_regex.strip():
            raise CliUsageError("--filter regex must not be empty")
        try:
            regex_pat = re.compile(args.filter_regex, re.IGNORECASE)
        except re.error as exc:
            raise CliUsageError(f"Invalid --filter regex {args.filter_regex!r}: {exc}") from exc

    tiers, include_t5 = _parse_tiers(args.tier)
    if args.run_all:
        tiers = set(VALID_TIERS)
    features = _parse_features(args.feature)
    ids = _parse_ids(args.id)

    # 1. --self-audit / --self-test (ZERO Cargo)
    if args.self_audit:
        res = run_self_audit(repo_root=_REPO_ROOT, verbose=args.verbose)
        report["self_audit"] = res
        if args.json:
            print(json.dumps(res, indent=2, sort_keys=True))
        elif not args.verbose:
            print(
                f"OC-E2E --self-audit: {'PASS' if res['passed'] else 'FAIL'} "
                f"(Part A={'PASS' if res['part_a_passed'] else 'FAIL'}, "
                f"Part B={'PASS' if res['part_b_passed'] else 'FAIL'}, "
                f"mutations_escaped={res['part_b']['mutations_escaped']})"
            )
        return 0 if res["passed"] else 1

    # 2. --list (ZERO Cargo)
    if args.list:
        all_tests = discover_all_tests(require_all_modules=False)
        selected = _select_tests(
            all_tests, tiers=tiers, features=features, ids=ids, regex=regex_pat, cli_mode=args.mode
        )
        summary = _summarize_tests(selected)
        report["list"] = summary
        if args.json:
            print(json.dumps(summary, indent=2, sort_keys=True))
        else:
            for tc in selected:
                print(f"{tc.test_id}\tT{tc.tier}\t{tc.mode}\t{','.join(tc.features)}\t{tc.description}")
            print(
                f"Total: {summary['total']} | Tiers: {summary['tier_counts']} | "
                f"Modes: {summary['mode_counts']} | Features: {summary['features_count']}/36"
            )
        if not selected:
            report["error"] = "0 tests matched --list filter criteria"
            return 2
        return 0

    # 3. Standalone --baseline (ZERO Cargo)
    run_baseline = bool(args.baseline or args.run_all)
    only_baseline = bool(
        args.baseline and not args.run_all and not args.tier and not args.feature and not args.id and not args.filter_regex
    )
    if run_baseline:
        b_res = run_baseline_checks(
            strict_guardrails=args.strict_guardrails,
            strict_dist=args.strict_dist,
            verbose=args.verbose,
            repo_root=_REPO_ROOT,
        )
        report["baseline"] = b_res
        if args.json and only_baseline:
            print(json.dumps(b_res, indent=2, sort_keys=True))
        elif not args.verbose:
            print(
                f"OC-E2E --baseline: {'PASS' if b_res['passed'] else 'FAIL'} "
                f"({b_res['passed_count']}/{b_res['total']} checks)"
            )
        if not b_res["passed"]:
            return 1
        if only_baseline:
            return 0

    # 4. Tier 5 standalone or combined
    if include_t5 and not tiers:
        t5 = _run_tier5_adversarial(args.verbose)
        report["tier5"] = t5
        return 0 if t5["passed"] else 1

    # 5. Discover and filter Tiers 1-4 tests
    all_tests = discover_all_tests(require_all_modules=False)
    selected = _select_tests(
        all_tests, tiers=tiers, features=features, ids=ids, regex=regex_pat, cli_mode=args.mode
    )
    if not selected and not include_t5:
        report["error"] = "0 tests matched filter criteria"
        print("ERROR: 0 tests matched filter criteria", file=sys.stderr)
        return 2

    needs_server = any(tc.mode == "live_server" for tc in selected)
    managed: Optional[ManagedServerProcess] = None
    active_url: Optional[str] = ext_url
    if needs_server:
        if active_url is None:
            if spawn_bin is None and args.mode in ("local", "all"):
                spawn_bin = _auto_discover_server_bin()
            if spawn_bin is None:
                raise CliUsageError(
                    "Selected live_server test(s) require --server-url/--base-url or --spawn-server/--server-bin "
                    "(or built target/{debug,release}/gpui_telegram_server)"
                )

    results: List[Dict[str, Any]] = []
    shared_cargo_cache: Dict[Tuple[str, str], Path] = {}
    passed_count = 0
    failed_count = 0
    try:
        if needs_server:
            if active_url is not None:
                probe = StdlibHttpClient(active_url, default_timeout=min(10.0, args.startup_timeout))
                probe.get("/health").assert_status(200, context="external server /health")
            else:
                assert spawn_bin is not None
                managed = ManagedServerProcess(spawn_bin, startup_timeout=args.startup_timeout).start()
                active_url = managed.base_url

        for tc in selected:
            t0 = time.monotonic()
            err_msg: Optional[str] = None
            tb_str: Optional[str] = None
            try:
                with RunContext(
                    server_url=active_url if tc.mode == "live_server" or active_url else None,
                    repo_root=_REPO_ROOT,
                    allow_cargo=(not args.no_cargo),
                    alipay_private_pem=managed.alipay_private_pem if managed else None,
                    alipay_public_pem=managed.alipay_public_pem if managed else None,
                    cargo_bin_cache=shared_cargo_cache,
                ) as ctx:
                    tc.func(ctx)
                passed_count += 1
                status = "PASS"
            except Exception as exc:
                failed_count += 1
                status = "FAIL"
                err_msg = f"{type(exc).__name__}: {exc}"
                tb_str = traceback.format_exc()
            elapsed = round(time.monotonic() - t0, 4)
            rec: Dict[str, Any] = {
                "test_id": tc.test_id,
                "tier": tc.tier,
                "mode": tc.mode,
                "features": list(tc.features),
                "status": status,
                "elapsed_sec": elapsed,
            }
            if err_msg:
                rec["error"] = err_msg
            results.append(rec)
            if args.verbose or status == "FAIL":
                print(f"[{status}] {tc.test_id} (T{tc.tier}/{tc.mode}, {elapsed:.2f}s) {err_msg or ''}")
                if args.verbose and tb_str:
                    print(tb_str)
    finally:
        if managed is not None:
            managed.stop()

    t5_ok = True
    if include_t5:
        t5 = _run_tier5_adversarial(args.verbose)
        report["tier5"] = t5
        t5_ok = bool(t5["passed"])

    report["results"] = results
    report["summary"] = {
        "total": len(selected),
        "passed": passed_count,
        "failed": failed_count,
    }
    print(f"OC-E2E Summary: {passed_count}/{len(selected)} PASS, {failed_count} FAIL")
    return 0 if (failed_count == 0 and t5_ok) else 1


def main(argv: Optional[Sequence[str]] = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    json_out_path: Optional[str] = None
    for idx, tok in enumerate(raw_argv):
        if tok in ("--json-out", "--json-report") and idx + 1 < len(raw_argv):
            json_out_path = raw_argv[idx + 1]
        elif tok.startswith("--json-out=") or tok.startswith("--json-report="):
            json_out_path = tok.split("=", 1)[1]

    report: Dict[str, Any] = {"suite": "opencode_rune_e2e", "exit_code": 1}
    try:
        rc = _main_impl(raw_argv, report)
    except CliUsageError as exc:
        report["error"] = str(exc)
        print(f"CLI usage error: {exc}", file=sys.stderr)
        rc = 2
    except ServerUnreachableError as exc:
        report["error"] = str(exc)
        print(f"Server unreachable: {exc}", file=sys.stderr)
        rc = 1
    except Exception as exc:
        report["error"] = f"{type(exc).__name__}: {exc}"
        traceback.print_exc()
        rc = 1
    report["exit_code"] = rc
    _write_json_report(json_out_path, report)
    return rc


if __name__ == "__main__":
    sys.exit(main())
