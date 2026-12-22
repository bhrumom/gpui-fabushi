#!/usr/bin/env python3
"""Unified 4-Tier Opaque-Box Swipe Performance ("刷一刷") E2E Test Runner for Fabushi v2.69.0.

Supports:
  --list                                    Show full 4-tier test inventory per feature SP-F01..SP-F16
  --self-audit                              Run 20 genuine mutation checks (SA-01..SA-20; zero repo edits, zero Cargo)
  --baseline                                Run parallel-safe environment, baseline sha256, inventory & hygiene checks
  --compare-baseline <BEFORE> <AFTER>       Run empirical Chrome 158 WebGL2 Before-vs-After speedup gate
  --tier 1,2,3,4 | --all                    Execute selected tiers (supports --feature, --after-json, --no-cargo)
  --json-out <PATH>                         Write structured JSON report
  -v / --verbose                            Verbose per-test output
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_swipe_perf import SUITE_VERSION
from tests.e2e_swipe_perf.baseline_compare import load_and_compare, validate_baseline_json
from tests.e2e_swipe_perf.common import (
    BASELINE_BACKUP_PATH,
    BASELINE_BEFORE_PATH,
    BENCH_SCRIPT,
    BENCH_SERVER_RS,
    CATALOG_PATH,
    CEF_PATHS,
    EXPECTED_BEFORE_SHA256,
    FEATURE_IDS,
    FEATURES,
    AssertionFailure,
    RunContext,
    TestCase,
    TestResult,
    check_git_append_only,
    sha256_file,
)
from tests.e2e_swipe_perf.self_audit import run_self_audit, validate_suite_inventory
from tests.e2e_swipe_perf.tier1_features import build_tier1_tests
from tests.e2e_swipe_perf.tier2_boundaries import build_tier2_tests
from tests.e2e_swipe_perf.tier3_interactions import build_tier3_tests
from tests.e2e_swipe_perf.tier4_workloads import build_tier4_tests
from tests.e2e_swipe_perf.vm_probe import run_node_vm_probe


def load_all_tests() -> list[TestCase]:
    return [
        *build_tier1_tests(),
        *build_tier2_tests(),
        *build_tier3_tests(),
        *build_tier4_tests(),
    ]


def cmd_list(all_tests: list[TestCase], verbose: bool) -> int:
    by_tier: dict[int, list[TestCase]] = {1: [], 2: [], 3: [], 4: []}
    for tc in all_tests:
        by_tier[tc.tier].append(tc)

    print(f"Fabushi Swipe Performance E2E Suite ({SUITE_VERSION}) — Total: {len(all_tests)} tests")
    print(
        f"  Tier 1 (Features)    : {len(by_tier[1]):3d}\n"
        f"  Tier 2 (Boundaries)  : {len(by_tier[2]):3d}\n"
        f"  Tier 3 (Interactions): {len(by_tier[3]):3d}\n"
        f"  Tier 4 (Workloads)   : {len(by_tier[4]):3d}"
    )
    print("\nPer-Feature Coverage Matrix (SP-F01..SP-F16):")
    print(f"  {'Feature':<8} {'T1':>4} {'T2':>4} {'T3':>4} {'T4':>4} {'Total':>6}  Description")
    for fid, desc, _ms in FEATURES:
        c1 = sum(1 for t in by_tier[1] if t.feature == fid)
        c2 = sum(1 for t in by_tier[2] if t.feature == fid)
        c3 = sum(1 for t in by_tier[3] if t.feature == fid)
        c4 = sum(1 for t in by_tier[4] if t.feature == fid)
        print(f"  {fid:<8} {c1:>4} {c2:>4} {c3:>4} {c4:>4} {c1+c2+c3+c4:>6}  {desc}")

    inv_errors = validate_suite_inventory(all_tests)
    if inv_errors:
        print("\nINVENTORY VALIDATION ERRORS:")
        for err in inv_errors:
            print(f"  - {err}")
        return 1

    if verbose:
        print("\nRegistered Tests:")
        for tc in all_tests:
            flags = []
            if tc.requires_cargo:
                flags.append("cargo")
            if tc.requires_after_json:
                flags.append("after-json")
            tag = f" [{','.join(flags)}]" if flags else ""
            print(f"  {tc.test_id:<11} T{tc.tier} {tc.feature}  {tc.title}{tag}")

    print("\nINVENTORY CHECK: PASS (0 errors)")
    return 0


def cmd_self_audit(all_tests: list[TestCase], verbose: bool, json_out: str) -> int:
    t0 = time.monotonic()
    results = run_self_audit(all_tests)
    elapsed_ms = (time.monotonic() - t0) * 1000.0
    passed = sum(1 for r in results if r.passed)
    failed = len(results) - passed

    print(f"Swipe Perf E2E --self-audit: {passed}/{len(results)} PASS ({elapsed_ms:.0f} ms)")
    for r in results:
        mark = "PASS" if r.passed else "FAIL"
        if verbose or not r.passed:
            print(f"  [{mark}] {r.audit_id} ({r.duration_ms:.0f}ms) {r.title} -> {r.detail}")

    if json_out:
        out_p = Path(json_out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(
            json.dumps(
                {
                    "mode": "self-audit",
                    "ok": failed == 0,
                    "passed": passed,
                    "failed": failed,
                    "elapsed_ms": round(elapsed_ms, 1),
                    "checks": [r.__dict__ for r in results],
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    return 0 if failed == 0 else 1


def cmd_baseline(all_tests: list[TestCase], verbose: bool, json_out: str) -> int:
    """Parallel-safe environment, BEFORE baseline integrity, inventory, tooling & contract checks.

    ZERO Cargo invocations and ZERO Chrome WebGL2 launches (100% safe in parallel with SP-M1).
    """
    t0 = time.monotonic()
    checks: list[dict[str, Any]] = []

    def run_b(cid: str, title: str, fn: Any) -> None:
        c0 = time.monotonic()
        try:
            detail = fn()
            checks.append({"id": cid, "title": title, "passed": True, "duration_ms": round((time.monotonic() - c0) * 1000.0, 1), "detail": detail})
        except Exception as exc:
            checks.append({"id": cid, "title": title, "passed": False, "duration_ms": round((time.monotonic() - c0) * 1000.0, 1), "detail": str(exc)})

    def b01_tooling() -> str:
        bins = ["python3", "node", "google-chrome", "flock", "git"]
        missing = [b for b in bins if shutil.which(b) is None]
        assert not missing, f"missing host binaries: {missing}"
        import cryptography  # noqa: F401
        import PIL  # noqa: F401
        import playwright  # noqa: F401
        node_v = subprocess.run(["node", "--version"], capture_output=True, text=True, timeout=10).stdout.strip()
        return f"all required binaries & Python packages available (node {node_v})"

    def b02_before_json_and_sha() -> str:
        assert BASELINE_BEFORE_PATH.exists(), f"missing {BASELINE_BEFORE_PATH}"
        assert BASELINE_BACKUP_PATH.exists(), f"missing {BASELINE_BACKUP_PATH}"
        p_sha = sha256_file(BASELINE_BEFORE_PATH)
        b_sha = sha256_file(BASELINE_BACKUP_PATH)
        assert p_sha == EXPECTED_BEFORE_SHA256, f"primary sha256 mismatch: {p_sha}"
        assert b_sha == EXPECTED_BEFORE_SHA256, f"backup sha256 mismatch: {b_sha}"
        data = json.loads(BASELINE_BEFORE_PATH.read_text(encoding="utf-8"))
        errs = validate_baseline_json(data, "baseline_before_v2685")
        assert not errs, f"baseline schema errors: {errs}"
        return f"20/20 slugs valid, DPR=2, byte-identical sha256={p_sha[:16]}..."

    def b03_suite_inventory() -> str:
        errs = validate_suite_inventory(all_tests)
        assert not errs, f"inventory errors: {errs}"
        return f"{len(all_tests)} tests verified (T1>=80, T2>=80, T3>=16, T4>=8, >=5/feature)"

    def b04_node_vm_sanity() -> str:
        r = run_node_vm_probe("sanity", repo_root=REPO_ROOT)
        assert r.get("ok") and r.get("hasWebGL2"), f"node vm sanity failed: {r}"
        return "node:vm sandbox + MockWebGL2RenderingContext operational"

    def b05_bench_hardening() -> str:
        bs = BENCH_SCRIPT.read_text(encoding="utf-8")
        srv = BENCH_SERVER_RS.read_text(encoding="utf-8")
        for m in ("--disable-dev-shm-usage", "killpg", "start_new_session=True", "os.replace", "server.stderr.log"):
            assert m in bs, f"bench script missing `{m}`"
        assert "wait_for_aot_idle" in srv and "worker_threads(2)" in srv, "scene_bench_server.rs missing polish markers"
        return "bench_swipe_scenes_e2e.py OOM/hang markers & scene_bench_server.rs verified"

    def b06_append_only_docs() -> str:
        ok, det = check_git_append_only(("TEST_INFRA.md", "TEST_READY.md"), REPO_ROOT)
        assert ok, det
        return det

    def b07_cef_and_inherited_untouched() -> str:
        p1 = subprocess.run(
            ["git", "diff", "--name-only", "origin/main", "--", *CEF_PATHS, "inherited/"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert p1.returncode == 0, p1.stderr
        assert not p1.stdout.strip(), f"forbidden CEF_PATHS/inherited modified: {p1.stdout.strip()}"
        bp = (REPO_ROOT / "crates" / "browser-policy" / "Cargo.toml").read_text(encoding="utf-8")
        assert "workspace = true" not in bp, "Red Line #6 violated in crates/browser-policy/Cargo.toml"
        return "CEF_PATHS, inherited/, and browser-policy standalone intact"

    def b08_catalog_intact() -> str:
        cat = json.loads(CATALOG_PATH.read_text(encoding="utf-8"))
        assert cat.get("packageCount") == 106 and len(cat.get("packages", [])) == 106, "catalog packageCount != 106"
        return "assets/market_plugins/catalog.json 106 packages intact"

    run_b("BL-01", "Host tooling & Python packages (node/chrome/playwright/cryptography/PIL/flock)", b01_tooling)
    run_b("BL-02", "Immutable BEFORE baseline JSON schema, 20/20 slugs, DPR=2 & sha256 identity", b02_before_json_and_sha)
    run_b("BL-03", "4-Tier opaque-box E2E inventory contract (184 tests, >=5/feature in T1 & T2)", b03_suite_inventory)
    run_b("BL-04", "Node.js vm runtime probe harness sanity", b04_node_vm_sanity)
    run_b("BL-05", "OOM/hang benchmark harness & scene_bench_server.rs markers", b05_bench_hardening)
    run_b("BL-06", "TEST_INFRA.md & TEST_READY.md strictly append-only (0 deletions vs origin/main)", b06_append_only_docs)
    run_b("BL-07", "CEF_PATHS, inherited/ untouched & browser-policy zero workspace inheritance", b07_cef_and_inherited_untouched)
    run_b("BL-08", "106-package .fapp market catalog intact", b08_catalog_intact)

    elapsed_ms = (time.monotonic() - t0) * 1000.0
    passed = sum(1 for c in checks if c["passed"])
    failed = len(checks) - passed

    print(f"Swipe Perf E2E --baseline: {passed}/{len(checks)} PASS ({elapsed_ms:.0f} ms)")
    for c in checks:
        mark = "PASS" if c["passed"] else "FAIL"
        if verbose or not c["passed"]:
            print(f"  [{mark}] {c['id']} ({c['duration_ms']:.0f}ms) {c['title']} -> {c['detail']}")

    if json_out:
        out_p = Path(json_out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(
            json.dumps(
                {
                    "mode": "baseline",
                    "ok": failed == 0,
                    "passed": passed,
                    "failed": failed,
                    "elapsed_ms": round(elapsed_ms, 1),
                    "checks": checks,
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    return 0 if failed == 0 else 1


def cmd_compare_baseline(before_path: Path, after_path: Path, verbose: bool, json_out: str) -> int:
    for p in (before_path, after_path):
        if not p.is_file():
            raise SystemExit(f"Baseline file not found: {p}")
    try:
        rep = load_and_compare(before_path, after_path)
    except (OSError, json.JSONDecodeError) as exc:
        raise SystemExit(f"Failed to read baseline JSON: {exc}")
    except Exception as exc:
        rep = {
            "ok": False,
            "checks": [{"name": "comparator_error", "passed": False, "detail": f"{type(exc).__name__}: {exc}"}],
            "failures": [f"comparator_error: {type(exc).__name__}: {exc}"],
            "metrics": {},
        }
    status = "PASS" if rep["ok"] else "FAIL"
    print(f"Swipe Perf E2E --compare-baseline: {status} ({sum(c['passed'] for c in rep['checks'])}/{len(rep['checks'])} gates)")
    for c in rep["checks"]:
        mark = "PASS" if c["passed"] else "FAIL"
        if verbose or not c["passed"]:
            print(f"  [{mark}] {c['name']}: {c['detail']}")
    if json_out:
        out_p = Path(json_out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(rep, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    return 0 if rep["ok"] else 1


def cmd_run_tiers(
    all_tests: list[TestCase],
    tiers: set[int],
    feature_filter: str | None,
    after_json: Path | None,
    no_cargo: bool,
    verbose: bool,
    json_out: str,
) -> int:
    selected = [
        tc
        for tc in all_tests
        if tc.tier in tiers and (feature_filter is None or tc.feature == feature_filter)
    ]
    if not selected:
        print("No tests matched selection filters.", file=sys.stderr)
        return 2

    ctx = RunContext(
        repo_root=REPO_ROOT,
        no_cargo=no_cargo,
        after_json_path=after_json,
        verbose=verbose,
    )
    t0 = time.monotonic()
    results: list[TestResult] = []
    for tc in selected:
        st = time.monotonic()
        if tc.requires_cargo and no_cargo:
            results.append(TestResult(tc.test_id, tc.tier, tc.feature, tc.title, "SKIP", 0.0, "skipped (--no-cargo)"))
            continue
        try:
            tc.fn(ctx)
            results.append(TestResult(tc.test_id, tc.tier, tc.feature, tc.title, "PASS", (time.monotonic() - st) * 1000.0))
        except AssertionFailure as exc:
            results.append(TestResult(tc.test_id, tc.tier, tc.feature, tc.title, "FAIL", (time.monotonic() - st) * 1000.0, str(exc)))
        except Exception as exc:
            results.append(TestResult(tc.test_id, tc.tier, tc.feature, tc.title, "ERROR", (time.monotonic() - st) * 1000.0, f"{type(exc).__name__}: {exc}"))

    elapsed_ms = (time.monotonic() - t0) * 1000.0
    n_pass = sum(1 for r in results if r.status == "PASS")
    n_fail = sum(1 for r in results if r.status == "FAIL")
    n_err = sum(1 for r in results if r.status == "ERROR")
    n_skip = sum(1 for r in results if r.status == "SKIP")

    print(
        f"Swipe Perf E2E Tiers {sorted(tiers)}: "
        f"{n_pass} PASS, {n_fail} FAIL, {n_err} ERROR, {n_skip} SKIP "
        f"(total {len(results)}, {elapsed_ms:.0f} ms)"
    )
    for r in results:
        if verbose or r.status in ("FAIL", "ERROR"):
            det = f" -> {r.detail}" if r.detail else ""
            print(f"  [{r.status:<5}] {r.test_id:<10} T{r.tier} {r.feature} ({r.duration_ms:.0f}ms) {r.title}{det}")

    if json_out:
        out_p = Path(json_out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(
            json.dumps(
                {
                    "suite_version": SUITE_VERSION,
                    "tiers": sorted(tiers),
                    "feature": feature_filter,
                    "ok": (n_fail == 0 and n_err == 0),
                    "pass": n_pass,
                    "fail": n_fail,
                    "error": n_err,
                    "skip": n_skip,
                    "elapsed_ms": round(elapsed_ms, 1),
                    "results": [r.__dict__ for r in results],
                },
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
    return 0 if (n_fail == 0 and n_err == 0) else 1


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Fabushi v2.69.0 Swipe Performance 4-Tier Opaque-Box E2E Runner"
    )
    parser.add_argument("--tier", default="", help="Comma-separated tiers to run, e.g. 1,2,3,4")
    parser.add_argument("--all", action="store_true", help="Run all 4 tiers (1,2,3,4)")
    parser.add_argument("--feature", default="", help="Optional feature filter (e.g. SP-F01)")
    parser.add_argument("--list", action="store_true", help="List full 4-tier test inventory")
    parser.add_argument("--self-audit", action="store_true", help="Run 20 genuine mutation checks (SA-01..SA-20)")
    parser.add_argument("--baseline", action="store_true", help="Run parallel-safe baseline & hygiene gate")
    parser.add_argument(
        "--compare-baseline",
        nargs=2,
        metavar=("BEFORE_JSON", "AFTER_JSON"),
        help="Run empirical Before-vs-After Chrome 158 WebGL2 speedup gate",
    )
    parser.add_argument(
        "--after-json",
        default="",
        help="Path to AFTER Chrome 158 WebGL2 JSON for Tier 1/3/4 empirical comparison tests",
    )
    parser.add_argument(
        "--no-cargo",
        action="store_true",
        help="Skip live Cargo test invocations (safe during parallel edits)",
    )
    parser.add_argument("--json-out", default="", help="Write structured JSON output to path")
    parser.add_argument("-v", "--verbose", action="store_true", help="Verbose output")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])
    all_tests = load_all_tests()

    if args.list:
        return cmd_list(all_tests, args.verbose)
    if args.self_audit:
        return cmd_self_audit(all_tests, args.verbose, args.json_out)
    if args.baseline:
        return cmd_baseline(all_tests, args.verbose, args.json_out)
    if args.compare_baseline:
        return cmd_compare_baseline(
            Path(args.compare_baseline[0]),
            Path(args.compare_baseline[1]),
            args.verbose,
            args.json_out,
        )

    if args.all:
        tiers = {1, 2, 3, 4}
    elif args.tier:
        tiers = set()
        for tok in args.tier.split(","):
            tok = tok.strip()
            if not tok:
                continue
            try:
                val = int(tok)
            except ValueError:
                raise SystemExit(f"Invalid tier `{tok}`; expected 1..4")
            if val not in (1, 2, 3, 4):
                raise SystemExit(f"Invalid tier `{tok}`; expected 1..4")
            tiers.add(val)
        if not tiers:
            raise SystemExit("Invalid --tier value; expected 1..4")
    else:
        tiers = {1, 2, 3, 4}

    feature_filter = args.feature.strip() or None
    if feature_filter and feature_filter not in FEATURE_IDS:
        raise SystemExit(f"Unknown feature `{feature_filter}`; valid: {', '.join(FEATURE_IDS)}")

    after_json = Path(args.after_json) if args.after_json else None
    return cmd_run_tiers(
        all_tests=all_tests,
        tiers=tiers,
        feature_filter=feature_filter,
        after_json=after_json,
        no_cargo=args.no_cargo,
        verbose=args.verbose,
        json_out=args.json_out,
    )


if __name__ == "__main__":
    raise SystemExit(main())
