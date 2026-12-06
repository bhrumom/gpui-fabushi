#!/usr/bin/env python3
"""Unified Fabushi End-to-End Python Test Runner.

Single cohesive black-box E2E entry point for Fabushi Harness, Billing, Community/ATProto, and IM smoke suites.
"""

from __future__ import annotations

import argparse
import json
import os
import py_compile
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
E2E_DIR = REPO_ROOT / "tests" / "e2e"

SUITES: dict[str, list[str]] = {
    "harness": ["test_fabushi_harness_and_compat"],
    "billing": ["test_fabushi_billing_and_subscriptions"],
    "community": ["test_fabushi_community_and_atproto"],
    "im": ["test_fabushi_im_and_browser_smoke"],
}


def compile_check_all_e2e_python() -> list[Path]:
    checked: list[Path] = []
    with tempfile.TemporaryDirectory(prefix="fabushi_e2e_pycompile_") as tmp_dir:
        tmp_root = Path(tmp_dir)
        for idx, path in enumerate(sorted(E2E_DIR.glob("*.py"))):
            py_compile.compile(
                str(path),
                cfile=str(tmp_root / f"{idx}_{path.stem}.pyc"),
                doraise=True,
            )
            checked.append(path)
        runner = Path(__file__).resolve()
        py_compile.compile(
            str(runner),
            cfile=str(tmp_root / f"runner_{runner.stem}.pyc"),
            doraise=True,
        )
        checked.append(runner)
    return checked


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Unified Fabushi E2E Python test runner")
    parser.add_argument(
        "--suite",
        choices=["all", *SUITES.keys()],
        default="all",
        help="Suite subset to run (default: all)",
    )
    parser.add_argument(
        "--base-url",
        default="",
        help="Live Fabushi server base URL (sets FABUSHI_E2E_BASE_URL; otherwise spawns local server)",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List available unified E2E suites and exit",
    )
    parser.add_argument(
        "--compile-only",
        action="store_true",
        help="Syntax-check all tests/e2e/*.py and runner without starting a server",
    )
    parser.add_argument(
        "--json-out",
        default="",
        help="Optional path to write structured JSON test summary",
    )
    parser.add_argument("-v", "--verbose", action="store_true", help="Verbose unittest output")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv if argv is not None else sys.argv[1:])

    if args.list:
        for name, mods in SUITES.items():
            print(f"{name:12s} -> {', '.join(mods)}")
        return 0

    if args.compile_only:
        checked = compile_check_all_e2e_python()
        print(f"PASS: py_compile verified {len(checked)} Fabushi E2E Python files.")
        return 0

    if args.base_url:
        os.environ["FABUSHI_E2E_BASE_URL"] = args.base_url.rstrip("/")

    if str(E2E_DIR) not in sys.path:
        sys.path.insert(0, str(E2E_DIR))

    modules = (
        [m for mods in SUITES.values() for m in mods]
        if args.suite == "all"
        else list(SUITES[args.suite])
    )
    loader = unittest.TestLoader()
    suite = unittest.TestSuite()
    for mod in modules:
        suite.addTests(loader.loadTestsFromName(mod))

    started = time.monotonic()
    runner = unittest.TextTestRunner(verbosity=2 if args.verbose else 1)
    result = runner.run(suite)
    elapsed_ms = int((time.monotonic() - started) * 1000)

    summary = {
        "brand": "Fabushi",
        "suite": args.suite,
        "tests_run": result.testsRun,
        "failures": len(result.failures),
        "errors": len(result.errors),
        "skipped": len(result.skipped),
        "ok": result.wasSuccessful(),
        "elapsed_ms": elapsed_ms,
    }
    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")

    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    raise SystemExit(main())
