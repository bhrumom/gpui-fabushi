#!/usr/bin/env python3
"""Opaque-box 4-tier E2E test runner for full tdesktop Fusion & First-Class Human+Bot IM (`TD-F01`..`TD-F73`).

100% Python 3.10+ standard library (zero external packages, zero Cargo builds).
Exit codes:
  0 = all requested checks/tests passed
  1 = test failure, --self-test failure, --baseline failure, or live server unreachable/unhealthy
  2 = CLI usage error, invalid/empty flags, missing server for live mode, or 0 matched tests
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import datetime
import json
import math
import os
import re
import time
import traceback
import urllib.parse
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_tdesktop_fusion.harness import (  # noqa: E402
    ALL_FEATURES,
    ManagedServerProcess,
    RunContext,
    ServerUnreachableError,
    StdlibHttpClient,
    TdfTestCase,
    discover_all_tests,
)
from tests.e2e_tdesktop_fusion.harness.preserved_checks import (  # noqa: E402
    check_apple_creations_routes,
    check_cargo_lean_profiles,
    check_doc_prefixes,
    check_no_allow_dead_code_and_stubs,
    check_openbot_plush_assets,
    check_preserved_pub_consts,
    run_ledger_closure_readonly,
)


class CliUsageError(Exception):
    """Raised on invalid CLI arguments -> exit code 2."""


def _parse_tiers(raw_values: Optional[Sequence[str]]) -> Set[int]:
    if not raw_values:
        return {1, 2, 3, 4}
    out: Set[int] = set()
    for raw in raw_values:
        if raw is None or not raw.strip():
            raise CliUsageError("--tier value cannot be empty")
        parts = raw.split(",")
        for part in parts:
            tok = part.strip().lower()
            if not tok:
                raise CliUsageError(f"Empty token in --tier value {raw!r}")
            if tok == "all":
                out.update({1, 2, 3, 4})
            elif tok in ("1", "2", "3", "4"):
                out.add(int(tok))
            else:
                raise CliUsageError(f"Invalid --tier value {tok!r}; expected 1|2|3|4|all")
    return out


def _parse_features(raw_values: Optional[Sequence[str]]) -> Optional[Set[str]]:
    if not raw_values:
        return None
    valid = set(ALL_FEATURES)
    out: Set[str] = set()
    for raw in raw_values:
        if raw is None or not raw.strip():
            raise CliUsageError("--feature value cannot be empty")
        for part in raw.split(","):
            tok = part.strip().upper()
            if not tok:
                raise CliUsageError(f"Empty token in --feature value {raw!r}")
            if ".." in tok:
                m = re.fullmatch(r"TD-F(\d{2})\.\.TD-F(\d{2})", tok)
                if not m:
                    raise CliUsageError(f"Invalid --feature range {tok!r}; expected TD-F01..TD-F08")
                lo, hi = int(m.group(1)), int(m.group(2))
                if lo > hi or lo < 1 or hi > 73:
                    raise CliUsageError(f"Out-of-bounds --feature range {tok!r}")
                for i in range(lo, hi + 1):
                    out.add(f"TD-F{i:02d}")
            else:
                if tok not in valid:
                    raise CliUsageError(f"Unknown --feature ID {tok!r}; expected TD-F01..TD-F73")
                out.add(tok)
    return out


def _validate_server_url(url: str) -> str:
    cleaned = url.strip().rstrip("/")
    parsed = urllib.parse.urlparse(cleaned)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise CliUsageError(f"Invalid --server-url {url!r}; expected http(s)://host[:port]")
    return cleaned


def _filter_tests(
    all_tests: Sequence[TdfTestCase],
    *,
    tiers: Set[int],
    mode: str,
    features: Optional[Set[str]],
    regex_str: Optional[str],
) -> List[TdfTestCase]:
    pattern: Optional[re.Pattern[str]] = None
    if regex_str is not None:
        if not regex_str.strip():
            raise CliUsageError("--filter regex cannot be empty")
        try:
            pattern = re.compile(regex_str, re.IGNORECASE)
        except re.error as exc:
            raise CliUsageError(f"Invalid --filter regex {regex_str!r}: {exc}") from exc

    selected: List[TdfTestCase] = []
    for tc in all_tests:
        if tc.tier not in tiers:
            continue
        if mode != "all" and tc.mode != mode:
            continue
        if features is not None and not any(f in features for f in tc.features):
            continue
        if pattern is not None:
            haystack = " ".join([
                tc.test_id,
                " ".join(tc.features),
                tc.cluster or "",
                tc.edge_case or "",
                tc.flow_tag or "",
                tc.description,
                tc.qualname,
            ])
            if not pattern.search(haystack):
                continue
        selected.append(tc)
    return selected


def _write_json_report(path_str: Optional[str], report: Dict[str, Any]) -> None:
    if not path_str:
        return
    p = Path(path_str)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(report, indent=2, sort_keys=False) + "\n", encoding="utf-8")


def _build_list_payload(tests: Sequence[TdfTestCase]) -> Dict[str, Any]:
    tier_counts: Dict[str, int] = {"1": 0, "2": 0, "3": 0, "4": 0}
    mode_counts: Dict[str, int] = {"static": 0, "live": 0}
    features_set: Set[str] = set()
    for tc in tests:
        tier_counts[str(tc.tier)] = tier_counts.get(str(tc.tier), 0) + 1
        mode_counts[tc.mode] = mode_counts.get(tc.mode, 0) + 1
        features_set.update(tc.features)
    return {
        "total": len(tests),
        "tier_counts": tier_counts,
        "mode_counts": mode_counts,
        "features_covered": sorted(features_set),
        "tests": [tc.to_dict() for tc in tests],
    }


def _run_baseline_checks(*, strict_dist: bool = False, verbose: bool = False) -> Dict[str, Any]:
    checks: Dict[str, Dict[str, Any]] = {}
    all_ok = True
    plan = (
        ("doc_prefixes", lambda: check_doc_prefixes(REPO_ROOT, require_s13=True, require_test_ready_marker=False)),
        ("cargo_lean_profiles", lambda: check_cargo_lean_profiles(REPO_ROOT)),
        ("preserved_pub_consts", lambda: check_preserved_pub_consts(REPO_ROOT)),
        ("openbot_plush_assets", lambda: check_openbot_plush_assets(REPO_ROOT)),
        ("apple_creations_routes", lambda: check_apple_creations_routes(REPO_ROOT)),
        ("no_allow_dead_code_and_stubs", lambda: check_no_allow_dead_code_and_stubs(REPO_ROOT)),
        ("ledger_closure_readonly", lambda: run_ledger_closure_readonly(REPO_ROOT, strict_dist=strict_dist)),
    )
    for name, fn in plan:
        try:
            detail = fn()
            checks[name] = {"passed": True, "detail": detail}
            if verbose:
                print(f"  [PASS] baseline.{name}")
        except Exception as exc:
            all_ok = False
            checks[name] = {"passed": False, "error": f"{type(exc).__name__}: {exc}"}
            if verbose:
                print(f"  [FAIL] baseline.{name}: {exc}")
    return {"passed": all_ok, "checks": checks}


def _execute_tests(
    selected: Sequence[TdfTestCase],
    *,
    server_url: Optional[str],
    turn_secret: Optional[str],
    spawn_bin: Optional[Path] = None,
    startup_timeout: float = 20.0,
    verbose: bool,
) -> Dict[str, Any]:
    t0 = time.monotonic()
    results: List[Dict[str, Any]] = []
    passed = 0
    failed = 0
    for tc in selected:
        ts = time.monotonic()
        eff_url = server_url if tc.mode == "live" else None
        eff_bin = spawn_bin if tc.mode == "live" else None
        try:
            with RunContext(
                repo_root=REPO_ROOT,
                server_url=eff_url,
                turn_secret=turn_secret,
                spawn_bin=eff_bin,
                startup_timeout=startup_timeout,
                verbose=verbose,
            ) as ctx:
                tc.fn(ctx)
            dur = round(time.monotonic() - ts, 3)
            passed += 1
            results.append({"id": tc.test_id, "tier": tc.tier, "mode": tc.mode, "status": "pass", "duration_sec": dur})
            if verbose:
                print(f"[PASS] {tc.test_id} ({tc.mode}, T{tc.tier}, {dur:.3f}s)")
        except Exception as exc:
            dur = round(time.monotonic() - ts, 3)
            failed += 1
            err_msg = f"{type(exc).__name__}: {exc}"
            tb = traceback.format_exc()
            results.append({
                "id": tc.test_id,
                "tier": tc.tier,
                "mode": tc.mode,
                "status": "fail",
                "duration_sec": dur,
                "error": err_msg,
            })
            print(f"[FAIL] {tc.test_id} ({tc.mode}, T{tc.tier}, {dur:.3f}s): {err_msg}")
            if verbose:
                print(tb)
    return {
        "total": len(selected),
        "passed": passed,
        "failed": failed,
        "duration_sec": round(time.monotonic() - t0, 3),
        "results": results,
    }


def _build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="run_tdesktop_fusion_e2e.py",
        description="Opaque-box 4-tier E2E test suite runner for full tdesktop Fusion & First-Class Human+Bot IM (TD-F01..TD-F73).",
    )
    p.add_argument("--tier", action="append", default=None, help="Tier(s) to select: 1|2|3|4|all (CSV or repeatable)")
    p.add_argument("--mode", choices=("static", "live", "all"), default="all", help="Execution mode (default: all)")
    p.add_argument("--server-url", default=None, help="Live server base URL http(s)://host[:port]")
    p.add_argument("--spawn-server", default=None, help="Path to gpui_telegram_server binary to spawn in isolation")
    p.add_argument("--startup-timeout", type=float, default=20.0, help="Spawned server readiness timeout in seconds")
    p.add_argument("--list", action="store_true", help="List matched registered tests without executing")
    p.add_argument("--json", action="store_true", help="Emit JSON output when used with --list")
    p.add_argument("--self-test", action="store_true", help="Run Part A (SA-1..SA-8) + Part B empirical mutation audit")
    p.add_argument("--feature", action="append", default=None, help="Filter by TD-Fxx feature ID (CSV, repeatable, or TD-F01..TD-F08)")
    p.add_argument("--filter", default=None, help="Case-insensitive regex filter over test ID/features/cluster/description")
    p.add_argument("--baseline", action="store_true", help="Run read-only workspace/doc/preserved/ledger baseline checks (0 Cargo)")
    p.add_argument("--strict-dist", action="store_true", help="Require Gate 6.7 packaged binary during --baseline")
    p.add_argument("--json-out", "--json-report", dest="json_out", default=None, help="Write structured JSON report to path")
    p.add_argument("-v", "--verbose", action="store_true", help="Verbose per-test / per-gate output")
    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        return int(exc.code) if isinstance(exc.code, int) else 2

    report: Dict[str, Any] = {
        "ok": False,
        "suite": "tdesktop_fusion_e2e",
        "timestamp": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "mode": args.mode,
        "tiers": None,
        "server_url": args.server_url,
        "self_test": None,
        "list": None,
        "baseline": None,
        "e2e_execution": None,
        "usage_error": None,
    }

    try:
        if not math.isfinite(args.startup_timeout) or args.startup_timeout <= 0:
            raise CliUsageError(f"--startup-timeout must be > 0, got {args.startup_timeout!r}")
        if args.server_url and args.spawn_server:
            raise CliUsageError("--server-url and --spawn-server are mutually exclusive")
        validated_url = _validate_server_url(args.server_url) if args.server_url else None
        spawn_bin: Optional[Path] = None
        if args.spawn_server:
            sp = Path(args.spawn_server)
            if not sp.is_file() or not os.access(sp, os.X_OK):
                raise CliUsageError(f"--spawn-server binary missing or not executable: {args.spawn_server}")
            spawn_bin = sp

        tiers = _parse_tiers(args.tier)
        features = _parse_features(args.feature)
        report["tiers"] = sorted(tiers)
        all_tests = discover_all_tests()

        # Pure --list mode
        if args.list:
            matched = _filter_tests(all_tests, tiers=tiers, mode=args.mode, features=features, regex_str=args.filter)
            if not matched and (args.tier or args.feature or args.filter or args.mode != "all"):
                raise CliUsageError("0 tests matched the supplied --list filter criteria")
            payload = _build_list_payload(matched)
            report["list"] = payload
            report["ok"] = True
            _write_json_report(args.json_out, report)
            if args.json:
                print(json.dumps(payload, indent=2))
            else:
                for tc in matched:
                    tag = tc.cluster or tc.edge_case or tc.flow_tag or "-"
                    print(f"{tc.test_id} | T{tc.tier} | {tc.mode:6s} | {tag:30s} | {','.join(tc.features)} | {tc.description}")
                print(f"Total: {payload['total']} | Tiers: {payload['tier_counts']} | Modes: {payload['mode_counts']} | Features: {len(payload['features_covered'])}/73")
            return 0

        # --self-test mode
        if args.self_test:
            from tests.e2e_tdesktop_fusion.self_test import run_self_test  # noqa: E402
            st_res = run_self_test(repo_root=REPO_ROOT, verbose=args.verbose)
            report["self_test"] = st_res
            report["ok"] = bool(st_res["ok"])
            _write_json_report(args.json_out, report)
            if not args.verbose:
                sa_pass = sum(1 for g in st_res["part_a_gates"].values() if g["passed"])
                pb = st_res["part_b"]
                print(
                    f"SELF-TEST {'PASS' if st_res['ok'] else 'FAIL'} | "
                    f"SA={sa_pass}/{len(st_res['part_a_gates'])} | "
                    f"positives={pb['positives_passed']}/{pb['positives_total']} | "
                    f"mutations_caught={pb['mutations_caught']}/{pb['mutations_total']} | "
                    f"mutations_escaped={pb['mutations_escaped']}"
                )
            return 0 if st_res["ok"] else 1

        # --baseline mode (only when no test execution explicitly requested, or combined)
        wants_tests = bool(args.tier is not None or args.feature is not None or args.filter is not None or args.server_url or args.spawn_server or args.mode != "all")
        if args.baseline and not wants_tests:
            b_res = _run_baseline_checks(strict_dist=args.strict_dist, verbose=args.verbose)
            report["baseline"] = b_res
            report["ok"] = bool(b_res["passed"])
            _write_json_report(args.json_out, report)
            print(f"BASELINE {'PASS' if b_res['passed'] else 'FAIL'}")
            return 0 if b_res["passed"] else 1

        if not wants_tests:
            parser.print_help(sys.stderr)
            raise CliUsageError("No action specified (use --tier, --mode, --list, --self-test, or --baseline)")

        selected = _filter_tests(all_tests, tiers=tiers, mode=args.mode, features=features, regex_str=args.filter)
        if not selected:
            raise CliUsageError("0 tests matched the requested selection")

        has_live = any(tc.mode == "live" for tc in selected)
        if has_live and not validated_url and not args.spawn_server:
            raise CliUsageError(
                f"{sum(1 for t in selected if t.mode == 'live')} live test(s) selected but neither "
                "--server-url nor --spawn-server was provided (fail-closed, zero mock-pass)"
            )

        baseline_ok = True
        if args.baseline:
            b_res = _run_baseline_checks(strict_dist=args.strict_dist, verbose=args.verbose)
            report["baseline"] = b_res
            baseline_ok = bool(b_res["passed"])

        spawned: Optional[ManagedServerProcess] = None
        turn_secret: Optional[str] = os.environ.get("TURN_SECRET")
        try:
            if has_live and args.spawn_server:
                spawned = ManagedServerProcess(Path(args.spawn_server), startup_timeout=args.startup_timeout).start()
                validated_url = spawned.base_url
                turn_secret = spawned.turn_secret
                report["server_url"] = validated_url
            elif has_live and validated_url:
                probe = StdlibHttpClient(validated_url, default_timeout=5.0)
                r_health = probe.get("/health", timeout=5.0)
                if r_health.status != 200:
                    raise ServerUnreachableError(f"Live server /health returned HTTP {r_health.status}")

            exec_res = _execute_tests(
                selected,
                server_url=validated_url,
                turn_secret=turn_secret,
                spawn_bin=spawn_bin,
                startup_timeout=args.startup_timeout,
                verbose=args.verbose,
            )
            report["e2e_execution"] = exec_res
            report["ok"] = baseline_ok and exec_res["failed"] == 0
            _write_json_report(args.json_out, report)
            print(
                f"E2E {'PASS' if report['ok'] else 'FAIL'} | "
                f"passed={exec_res['passed']}/{exec_res['total']} | "
                f"failed={exec_res['failed']} | duration={exec_res['duration_sec']}s"
            )
            return 0 if report["ok"] else 1
        except ServerUnreachableError as exc:
            report["usage_error"] = None
            report["server_error"] = str(exc)
            report["ok"] = False
            _write_json_report(args.json_out, report)
            print(f"SERVER UNREACHABLE: {exc}", file=sys.stderr)
            return 1
        finally:
            if spawned is not None:
                spawned.stop()
    except CliUsageError as exc:
        report["usage_error"] = str(exc)
        report["ok"] = False
        _write_json_report(args.json_out, report)
        print(f"CLI USAGE ERROR: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
