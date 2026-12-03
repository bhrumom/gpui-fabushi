#!/usr/bin/env python3
"""Standalone 100% Python stdlib runner for Tier 5 White-Box Adversarial Security Suite.

Exit codes:
  0 = 100% of matched tests passed
  1 = one or more tests failed or server unhealthy
  2 = CLI usage error, missing --spawn-server/--server-url, or 0 matched tests
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import argparse
import datetime
import json
import re
import time
import traceback
import urllib.parse
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

REPO_ROOT = Path(__file__).resolve().parents[3]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from tests.e2e_tdesktop_fusion.harness import (  # noqa: E402
    ManagedServerProcess,
    RunContext,
    ServerUnreachableError,
    StdlibHttpClient,
)
from tests.e2e_tdesktop_fusion.tier5_adversarial.test_t5_backend_security import (  # noqa: E402
    Tier5TestCase,
    discover_tier5_tests,
)


class CliUsageError(Exception):
    """Invalid CLI flags -> exit code 2."""


def _validate_url(url: str) -> str:
    cleaned = url.strip().rstrip("/")
    parsed = urllib.parse.urlparse(cleaned)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise CliUsageError(f"Invalid --server-url {url!r}; expected http(s)://host[:port]")
    return cleaned


def _build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="Tier 5 White-Box Adversarial Security Suite Runner")
    p.add_argument("--spawn-server", dest="spawn_server", help="Path to gpui_telegram_server binary to spawn in RAII temp dir")
    p.add_argument("--server-url", dest="server_url", help="URL of an already-running gpui_telegram_server")
    p.add_argument("--list", action="store_true", help="List matched Tier 5 adversarial tests without running")
    p.add_argument("--json", action="store_true", help="Emit JSON output for --list")
    p.add_argument("--filter", dest="filter_regex", help="Regex filter over test_id, finding_id, or description")
    p.add_argument("--json-out", dest="json_out", help="Write structured JSON test report to path")
    p.add_argument("-v", "--verbose", action="store_true", help="Verbose per-test logging")
    return p


def _filter_cases(cases: Sequence[Tier5TestCase], regex_str: Optional[str]) -> List[Tier5TestCase]:
    if not regex_str:
        return list(cases)
    try:
        rx = re.compile(regex_str, re.IGNORECASE)
    except re.error as exc:
        raise CliUsageError(f"Invalid --filter regex {regex_str!r}: {exc}") from exc
    return [
        tc for tc in cases
        if rx.search(tc.test_id) or rx.search(tc.finding_id) or rx.search(tc.description)
    ]


def _run_suite(
    cases: Sequence[Tier5TestCase],
    *,
    server_url: str,
    turn_secret: Optional[str],
    spawn_bin: Optional[Path],
    verbose: bool,
) -> Dict[str, Any]:
    client = StdlibHttpClient(server_url, default_timeout=5.0)
    try:
        client.get("/health").assert_status(200)
        client.get("/ready").assert_status(200)
    except Exception as exc:
        raise ServerUnreachableError(f"Server at {server_url} failed health/readiness check: {exc}") from exc

    results: List[Dict[str, Any]] = []
    passed = 0
    failed = 0
    suite_t0 = time.monotonic()

    with RunContext(
        repo_root=REPO_ROOT,
        server_url=server_url,
        turn_secret=turn_secret,
        spawn_bin=spawn_bin,
        verbose=verbose,
    ) as ctx:
        for idx, tc in enumerate(cases, 1):
            t0 = time.monotonic()
            err_msg: Optional[str] = None
            status = "PASS"
            try:
                tc.fn(ctx)
                passed += 1
            except Exception as exc:
                status = "FAIL"
                failed += 1
                err_msg = f"{type(exc).__name__}: {exc}\n{traceback.format_exc()}"
            elapsed_ms = round((time.monotonic() - t0) * 1000.0, 1)
            results.append({
                "test_id": tc.test_id,
                "finding_id": tc.finding_id,
                "severity": tc.severity,
                "status": status,
                "elapsed_ms": elapsed_ms,
                "error": err_msg,
            })
            if verbose or status == "FAIL":
                print(f"[{idx:02d}/{len(cases):02d}] {status} {tc.test_id} ({tc.finding_id}/{tc.severity}) [{elapsed_ms}ms] - {tc.description}")
                if err_msg:
                    print(err_msg)

    total_ms = round((time.monotonic() - suite_t0) * 1000.0, 1)
    return {
        "suite": "tier5_adversarial_backend",
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "total": len(cases),
        "passed": passed,
        "failed": failed,
        "elapsed_ms": total_ms,
        "results": results,
    }


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
        all_cases = discover_tier5_tests()
        matched = _filter_cases(all_cases, args.filter_regex)
        if not matched:
            raise CliUsageError("0 Tier 5 tests matched filter criteria")

        if args.list:
            payload = [
                {
                    "test_id": tc.test_id,
                    "finding_id": tc.finding_id,
                    "severity": tc.severity,
                    "description": tc.description,
                }
                for tc in matched
            ]
            if args.json:
                print(json.dumps({"count": len(payload), "tests": payload}, indent=2))
            else:
                for row in payload:
                    print(f"{row['test_id']} [{row['severity']}/{row['finding_id']}] {row['description']}")
            return 0

        if bool(args.spawn_server) == bool(args.server_url):
            raise CliUsageError("Specify exactly one of --spawn-server <path> or --server-url <url>")

        if args.spawn_server:
            bin_path = Path(args.spawn_server).resolve()
            if not bin_path.is_file():
                raise CliUsageError(f"--spawn-server binary not found: {bin_path}")
            with ManagedServerProcess(bin_path) as srv:
                report = _run_suite(
                    matched,
                    server_url=srv.base_url,
                    turn_secret=srv.turn_secret,
                    spawn_bin=bin_path,
                    verbose=args.verbose,
                )
        else:
            url = _validate_url(args.server_url)
            report = _run_suite(
                matched,
                server_url=url,
                turn_secret=None,
                spawn_bin=None,
                verbose=args.verbose,
            )

        if args.json_out:
            out_path = Path(args.json_out)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

        print(
            f"TIER5_ADVERSARIAL SUMMARY: passed={report['passed']}/{report['total']} "
            f"failed={report['failed']} elapsed={report['elapsed_ms']}ms"
        )
        return 0 if report["failed"] == 0 else 1
    except CliUsageError as exc:
        print(f"CLI ERROR: {exc}", file=sys.stderr)
        return 2
    except ServerUnreachableError as exc:
        print(f"SERVER ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
