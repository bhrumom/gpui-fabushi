"""Zero-Cargo non-regression baseline checks for OC-E2E."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

sys.dont_write_bytecode = True

from .config import (
    REPO_ROOT,
    TEST_INFRA_PRE_S14_LEN,
    TEST_INFRA_PREFIXES,
    TEST_INFRA_S14_HEADING_RE,
    TEST_READY_PREFIX_LEN,
    TEST_READY_PREFIX_SHA256,
)
from .harness import clean_source_code

_TELEGRAM_INFRA_RE = re.compile(
    r"(?:"
    r"api\.telegram\.org"
    r"|149\.154\.\d+\.\d+"
    r"|91\.108\.\d+\.\d+"
    r"|dns\.telegram\.org"
    r"|dc[0-9a-zA-Z\{\}\-_]*-rtmp\.telegram\.org"
    r"|cable\.auth\.telegram\.org"
    r")",
    re.IGNORECASE,
)
_TME_GEN_RE = re.compile(r"https?://t\.me/", re.IGNORECASE)
_INCOMING_TME_PARSER_FILES = frozenset({
    "crates/gpui_telegram_core/src/core/local_url_handlers.rs",
    "crates/gpui_telegram_core/src/core/click_handler_types.rs",
    "crates/gpui_telegram_proto/src/api/api_single_message_search.rs",
    "crates/gpui_telegram_proto/src/miniapp_contracts.rs",
    "crates/gpui_telegram_server/src/db/chat_extras.rs",
    "crates/gpui_telegram_desktop/src/views/app_shell/window_session_controller_link_info.rs",
    "crates/gpui_telegram_desktop/src/views/app_shell/shell_miniapps_bots.rs",
    "crates/gpui_telegram_desktop/src/platform/platform_launcher.rs",
    "crates/gpui_telegram_desktop/src/views/iv/iv_instance.rs",
    "crates/gpui_telegram_desktop/src/views/iv/sharing/iv_url_handler.rs",
    "crates/gpui_telegram_desktop/src/views/iv/markdown/iv_markdown_prepare_links.rs",
    "crates/gpui_telegram_desktop/src/views/stage/view/controls/history_view_webpage_processor.rs",
    "crates/gpui_telegram_desktop/src/views/sidebar/sidebar_state_ops.rs",
})
_TME_PARSER_LINE_RE = re.compile(
    r'\.(?:strip_prefix|trim_start_matches|starts_with|contains|find)\s*\(\s*"https?://(?:www\.)?t\.me[^"\\]*"\s*\)'
    r'|^\s*"https?://(?:www\.)?t\.me/"\s*,\s*$',
    re.IGNORECASE,
)
_TME_GENERATOR_SINK_RE = re.compile(
    r"format!\s*\(|action_url|boost_link|\blink\s*:|\burl\s*:|\blet\s+link\b|\blet\s+link_url\b",
    re.IGNORECASE,
)
_ALLOW_DEAD_UNUSED_RE = re.compile(
    r"(?m)^\s*#!\[allow\([^]]*\b(?:dead_code|unused)\b[^]]*\)\]"
)
_LEDGER_CORE_PASS_MARKERS: Tuple[str, ...] = (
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

_LEDGER_CACHE: Dict[Tuple[str, bool], Dict[str, Any]] = {}


def check_test_infra_prefixes(
    repo_root: Path,
    *,
    require_s14: bool = False,
) -> Dict[str, Any]:
    """Verify all 4 immutable SHA-256 byte-prefix locks on TEST_INFRA.md and TEST_READY.md lock."""
    infra_path = repo_root / "TEST_INFRA.md"
    if not infra_path.is_file():
        raise AssertionError(f"Missing TEST_INFRA.md at {infra_path}")
    raw = infra_path.read_bytes()
    verified: List[Dict[str, Any]] = []
    for prefix_len, expected_sha in TEST_INFRA_PREFIXES:
        if len(raw) < prefix_len:
            raise AssertionError(
                f"TEST_INFRA.md truncated: {len(raw)} bytes < locked prefix {prefix_len}"
            )
        actual = hashlib.sha256(raw[:prefix_len]).hexdigest()
        if actual != expected_sha:
            raise AssertionError(
                f"TEST_INFRA.md[:{prefix_len}] SHA-256 mismatch: {actual} != {expected_sha}"
            )
        verified.append({"prefix_len": prefix_len, "sha256": actual})

    s14_present = False
    if len(raw) > TEST_INFRA_PRE_S14_LEN:
        tail = raw[TEST_INFRA_PRE_S14_LEN:].decode("utf-8", errors="replace")
        s14_present = bool(re.search(TEST_INFRA_S14_HEADING_RE, tail, re.MULTILINE))
    if require_s14 and not s14_present:
        raise AssertionError("TEST_INFRA.md missing appended '## 14. OpenCode-Rune Absorption' section")

    ready_path = repo_root / "TEST_READY.md"
    if not ready_path.is_file():
        raise AssertionError(f"Missing TEST_READY.md at {ready_path}")
    ready_raw = ready_path.read_bytes()
    if len(ready_raw) < TEST_READY_PREFIX_LEN:
        raise AssertionError(
            f"TEST_READY.md truncated: {len(ready_raw)} < locked prefix {TEST_READY_PREFIX_LEN}"
        )
    ready_sha = hashlib.sha256(ready_raw[:TEST_READY_PREFIX_LEN]).hexdigest()
    if ready_sha != TEST_READY_PREFIX_SHA256:
        raise AssertionError(
            f"TEST_READY.md[:{TEST_READY_PREFIX_LEN}] SHA-256 mismatch: {ready_sha} != {TEST_READY_PREFIX_SHA256}"
        )
    return {
        "test_infra_bytes": len(raw),
        "prefixes_verified": len(verified),
        "s14_present": s14_present,
        "test_ready_bytes": len(ready_raw),
        "test_ready_prefix_ok": True,
    }


def check_exported_layout_consts(repo_root: Path) -> Dict[str, Any]:
    """Verify all 7 preserved pub const desktop layout contracts remain intact."""
    specs = (
        ("NAV_RAIL_WIDTH", "crates/gpui_telegram_desktop/src/views/nav_rail.rs", r"pub\s+const\s+NAV_RAIL_WIDTH\s*:\s*f32\s*=\s*52\.0\s*;"),
        ("DEFAULT_WIDTH", "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub\s+const\s+DEFAULT_WIDTH\s*:\s*f32\s*=\s*288\.0\s*;"),
        ("ROW_HEIGHT", "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub\s+const\s+ROW_HEIGHT\s*:\s*f32\s*=\s*62\.0\s*;"),
        ("DRAWER_WIDTH", "crates/gpui_telegram_desktop/src/views/context_inspector.rs", r"pub\s+const\s+DRAWER_WIDTH\s*:\s*f32\s*=\s*320\.0\s*;"),
        ("MSG_MIN_WIDTH", "crates/gpui_telegram_desktop/src/views/stage/history_element.rs", r"pub\s+const\s+MSG_MIN_WIDTH\s*:\s*f32\s*=\s*160\.0\s*;"),
        ("MSG_MAX_WIDTH", "crates/gpui_telegram_desktop/src/views/stage/history_element.rs", r"pub\s+const\s+MSG_MAX_WIDTH\s*:\s*f32\s*=\s*430\.0\s*;"),
        ("OPENBOT_PAGE_RAIL_WIDTH", "crates/gpui_telegram_desktop/src/views/apple_sidebar.rs", r"pub\s+const\s+OPENBOT_PAGE_RAIL_WIDTH\s*:\s*f32\s*=\s*52\.0\s*;"),
    )
    missing: List[str] = []
    matched: Dict[str, bool] = {}
    for sym, rel, pat in specs:
        fp = repo_root / rel
        if fp.is_file():
            cleaned = clean_source_code(fp.read_text(encoding="utf-8"), fp.suffix, strip_tests=True)
            ok = bool(re.search(pat, cleaned))
        else:
            ok = False
        matched[sym] = ok
        if not ok:
            missing.append(f"{sym} ({rel})")
    if missing:
        raise AssertionError(f"Broken preserved layout pub const contracts: {missing}")
    return {"verified_count": len(specs), "symbols": matched}


def check_zero_telegram_purity(repo_root: Path) -> Dict[str, Any]:
    """Scan crates/ non-test Rust code for forbidden Telegram infrastructure or generated t.me URLs."""
    crates_dir = repo_root / "crates"
    if not crates_dir.is_dir():
        raise AssertionError(f"Missing crates/ directory at {crates_dir}")
    hits: List[str] = []
    scanned = 0
    for rs in sorted(crates_dir.rglob("*.rs")):
        rel = rs.relative_to(repo_root).as_posix()
        parts = set(rs.relative_to(crates_dir).parts)
        if parts & {"tests", "fixtures", "target", ".git"}:
            continue
        scanned += 1
        raw_txt = rs.read_text(encoding="utf-8", errors="replace")
        raw_low = raw_txt.lower()
        if not any(tok in raw_low for tok in ("telegram.org", "149.154.", "91.108.", "t.me/")):
            continue
        cleaned = clean_source_code(raw_txt, ".rs", strip_tests=True)
        for lineno, line in enumerate(cleaned.splitlines(), start=1):
            if not line.strip():
                continue
            m_infra = _TELEGRAM_INFRA_RE.search(line)
            if m_infra:
                hits.append(f"{rel}:{lineno}: forbidden Telegram infra {m_infra.group(0)!r}")
                continue
            m_tme = _TME_GEN_RE.search(line)
            if m_tme:
                if (
                    rel in _INCOMING_TME_PARSER_FILES
                    and _TME_PARSER_LINE_RE.search(line)
                    and not _TME_GENERATOR_SINK_RE.search(line)
                ):
                    continue
                hits.append(f"{rel}:{lineno}: forbidden generated t.me URL {m_tme.group(0)!r}")
    if hits:
        raise AssertionError(f"Zero-Telegram purity violations ({len(hits)}): {hits[:10]}")
    return {"files_scanned": scanned, "violations": 0}


def check_ledger_closure(repo_root: Path, *, strict_dist: bool = False) -> Dict[str, Any]:
    """Run verify_ledger_closure.py --ci-without-upstream --skip-cargo safely (memoized, 0 Cargo)."""
    key = (str(repo_root.resolve()), bool(strict_dist))
    if key in _LEDGER_CACHE:
        return dict(_LEDGER_CACHE[key])
    script = repo_root / "scripts" / "verify_ledger_closure.py"
    if not script.is_file():
        raise AssertionError(f"Missing scripts/verify_ledger_closure.py at {script}")
    dist_bin = repo_root / "dist" / "GPUI Telegram.app" / "Contents" / "MacOS" / "gpui_telegram_desktop"
    dist_staged = dist_bin.is_file()
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    proc = subprocess.run(
        [sys.executable, "-B", str(script), "--ci-without-upstream", "--skip-cargo"],
        cwd=str(repo_root), env=env, capture_output=True, text=True, timeout=300, check=False,
    )
    out = proc.stdout + "\n" + proc.stderr
    if "Traceback (most recent call last):" in out or proc.returncode not in (0, 1):
        raise AssertionError(f"verify_ledger_closure.py crashed (rc={proc.returncode}): {out[-600:]}")
    missing = [m for m in _LEDGER_CORE_PASS_MARKERS if m not in out]
    if missing:
        raise AssertionError(f"verify_ledger_closure.py missing PASS markers: {missing}")

    allow_unstaged_g67 = (not strict_dist) and (not dist_staged)
    unexpected_fails: List[str] = []
    for raw_ln in out.splitlines():
        s = raw_ln.strip()
        if "FAIL [Gate " in s or "[FAIL] Gate 6." in s:
            ok_g67 = allow_unstaged_g67 and (
                s.startswith("FAIL [Gate 6.7 - Capability Coverage]:")
                or s.startswith("FAIL [Gate 6]:")
                or s.startswith("[FAIL] Gate 6.7 (Capability Coverage):")
            )
            if not ok_g67:
                unexpected_fails.append(s)
    if unexpected_fails:
        raise AssertionError(f"Ledger closure core gates failed: {unexpected_fails}")

    if strict_dist or dist_staged or proc.returncode == 0:
        if proc.returncode != 0 or "[PASS] Gate 6.7 (Capability Coverage):" not in out:
            raise AssertionError(f"Ledger closure strict Gate 6.7 check failed (rc={proc.returncode})")
        res = {"passed": True, "returncode": 0, "dist_staged": dist_staged}
        _LEDGER_CACHE[key] = res
        return dict(res)

    vlines = [ln.strip() for ln in out.splitlines() if ln.strip().startswith("Violation:")]
    non_dist = [
        ln for ln in vlines
        if "dist/GPUI Telegram.app/Contents/MacOS/gpui_telegram_desktop" not in ln
        and "packaged_accepted=verified requires an existing packaged binary/app artifact" not in ln
    ]
    if non_dist:
        raise AssertionError(f"Non-dist Gate 6.7 violations: {non_dist[:8]}")
    res = {
        "passed": True,
        "returncode": 1,
        "dist_staged": False,
        "unstaged_dist_violations": len(vlines),
    }
    _LEDGER_CACHE[key] = res
    return dict(res)


def check_opencode_guardrails(repo_root: Path, *, strict_guardrails: bool = False) -> Dict[str, Any]:
    """Run scripts/check_opencode_guardrails.py if present; pending_m1 allowed unless strict."""
    script = repo_root / "scripts" / "check_opencode_guardrails.py"
    if not script.is_file():
        if strict_guardrails:
            raise AssertionError(
                "Missing scripts/check_opencode_guardrails.py (required under --strict-guardrails)"
            )
        return {"status": "pending_m1", "present": False}
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    proc = subprocess.run(
        [sys.executable, "-B", str(script)],
        cwd=str(repo_root), env=env, capture_output=True, text=True, timeout=120, check=False,
    )
    if proc.returncode != 0:
        out = (proc.stdout + "\n" + proc.stderr).strip()
        raise AssertionError(f"check_opencode_guardrails.py failed (rc={proc.returncode}): {out[-600:]}")
    return {"status": "passed", "present": True, "returncode": 0}


def check_cargo_profiles_and_migrations(repo_root: Path) -> Dict[str, Any]:
    """Verify lean Cargo profiles, V1-V50 migration continuity, and no #![allow(dead_code|unused)] in new crates."""
    cargo_toml = repo_root / "Cargo.toml"
    if not cargo_toml.is_file():
        raise AssertionError(f"Missing Cargo.toml at {cargo_toml}")
    txt = cargo_toml.read_text(encoding="utf-8")
    profile_checks = {
        "debug_0": bool(re.search(r"(?m)^\s*debug\s*=\s*(?:0|false)\b", txt)),
        "strip_debuginfo": bool(re.search(r'(?m)^\s*strip\s*=\s*"debuginfo"', txt)),
        "incremental_false": bool(re.search(r"(?m)^\s*incremental\s*=\s*false\b", txt)),
    }
    bad_prof = [k for k, v in profile_checks.items() if not v]
    if bad_prof:
        raise AssertionError(f"Cargo.toml missing lean profile settings: {bad_prof}")

    schema_rs = repo_root / "crates/gpui_telegram_server/src/db/schema.rs"
    mig_rs = repo_root / "crates/gpui_telegram_server/src/db/migrations.rs"
    if not schema_rs.is_file() or not mig_rs.is_file():
        raise AssertionError("Missing server db schema.rs or migrations.rs")
    schema_txt = schema_rs.read_text(encoding="utf-8")
    mig_txt = mig_rs.read_text(encoding="utf-8")
    if "ALL_MIGRATIONS" not in schema_txt or "MIGRATION_V50_EFFECTS_AND_CHANNEL_VIEWS" not in mig_txt:
        raise AssertionError("V1-V50 migration continuity broken (missing ALL_MIGRATIONS or V50)")
    preserved_migs = (
        "MIGRATION_V39_MCP_OAUTH",
        "MIGRATION_V40_REMOTE_ASSIST",
        "MIGRATION_V41_AUTOMATION_APPS",
        "MIGRATION_V42_COMMUNITY_SQL",
        "MIGRATION_V43_CREATIONS_AND_CATALOG",
        "MIGRATION_V44_MARKETPLACE_CONNECTORS",
        "MIGRATION_V45_ACCOUNT_ISOLATION_OWNERSHIP",
        "MIGRATION_V46_M2_IM_CORE",
        "MIGRATION_V47_BOT_API_PARITY",
        "MIGRATION_V47_BLUESKY_ATPROTO_BRIDGE",
        "MIGRATION_V49_CHAT_FOLDER_LINKS",
        "MIGRATION_V50_EFFECTS_AND_CHANNEL_VIEWS",
    )
    missing_migs = [m for m in preserved_migs if m not in mig_txt]
    if missing_migs:
        raise AssertionError(f"Missing preserved V39-V50 migrations in migrations.rs: {missing_migs}")

    new_crates_checked: List[str] = []
    allow_offenders: List[str] = []
    for crate_name in ("opencode_core", "fabushi_subscription"):
        src_dir = repo_root / "crates" / crate_name / "src"
        if not src_dir.is_dir():
            continue
        new_crates_checked.append(crate_name)
        for rs in sorted(src_dir.rglob("*.rs")):
            cleaned = clean_source_code(rs.read_text(encoding="utf-8"), ".rs", strip_tests=False)
            if _ALLOW_DEAD_UNUSED_RE.search(cleaned):
                allow_offenders.append(rs.relative_to(repo_root).as_posix())
    if allow_offenders:
        raise AssertionError(
            f"Forbidden #![allow(dead_code|unused)] in new crates: {allow_offenders}"
        )
    return {
        "lean_profiles": profile_checks,
        "v1_v50_intact": True,
        "new_crates_checked": new_crates_checked,
        "allow_offenders": 0,
    }


def run_baseline_checks(
    *,
    strict_guardrails: bool = False,
    strict_dist: bool = False,
    verbose: bool = False,
    repo_root: Optional[Path] = None,
) -> Dict[str, Any]:
    """Execute all 6 zero-Cargo non-regression baseline checks."""
    root = Path(repo_root) if repo_root else REPO_ROOT
    check_plan = (
        ("doc_prefixes", lambda: check_test_infra_prefixes(root, require_s14=False)),
        ("exported_layout_consts", lambda: check_exported_layout_consts(root)),
        ("zero_telegram_purity", lambda: check_zero_telegram_purity(root)),
        ("ledger_closure", lambda: check_ledger_closure(root, strict_dist=strict_dist)),
        ("opencode_guardrails", lambda: check_opencode_guardrails(root, strict_guardrails=strict_guardrails)),
        ("cargo_profiles_migrations_crates", lambda: check_cargo_profiles_and_migrations(root)),
    )
    results: Dict[str, Dict[str, Any]] = {}
    errors: List[str] = []
    for name, fn in check_plan:
        try:
            info = fn()
            results[name] = {"passed": True, "info": info}
            if verbose:
                print(f"[BASELINE PASS] {name}: {json.dumps(info, sort_keys=True)}", flush=True)
        except Exception as exc:
            msg = str(exc)
            results[name] = {"passed": False, "error": msg}
            errors.append(f"{name}: {msg}")
            if verbose:
                print(f"[BASELINE FAIL] {name}: {msg}", flush=True)
    return {
        "passed": not errors,
        "total": len(check_plan),
        "passed_count": sum(1 for v in results.values() if v["passed"]),
        "checks": results,
        "errors": errors,
    }
