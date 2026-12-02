"""Parameterized static preservation, packaging, doc-prefix, and read-only ledger checks."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

from .config import (
    TEST_INFRA_PRE_S13_LEN,
    TEST_INFRA_PREFIXES,
    TEST_INFRA_S13_HEADING_RE,
    TEST_READY_MARKER,
    TEST_READY_PREFIX_LEN,
    TEST_READY_PREFIX_SHA256,
)
from .purity_scanner import (
    CLASS_A_INFRA_RE,
    CLASS_A_SECONDARY_RE,
    CLASS_B_TME_RE,
    _skip_rust_non_code_at,
    strip_comments_preserve_lines,
    strip_rust_cfg_test_blocks,
)

_FN_HEADER_RE = re.compile(
    r"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+[A-Za-z0-9_]+\b[^{;]*\{"
)
_TIMESTAMP_NOOP_BODY_RE = re.compile(
    r"^(?:let\s+_\s*=[^;]+;\s*)*"
    r"self\.[A-Za-z0-9_]+\s*=\s*[^;]*timestamp\(\)\s*;"
    r"(?:\s*(?:return\s+)?(?:true|false|Ok\(\(\)\)|Some\(\(\)\)))?;?$"
)
_ALLOW_DEAD_CODE_RE = re.compile(
    r"(?m)^\s*#!\[allow\([^]]*\b(?:dead_code|unused)\b[^]]*\)\]"
)

REQUIRED_CORE_PASS_MARKERS: Tuple[str, ...] = (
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


def read_source_cleaned(
    repo_root: Path,
    rel_path: str,
    *,
    strip_tests: bool = True,
    prefilter_substrings: Optional[Sequence[str]] = None,
) -> str:
    p = repo_root / rel_path
    if not p.is_file():
        raise AssertionError(f"Expected source file missing: {rel_path}")
    raw = p.read_text(encoding="utf-8")
    if prefilter_substrings is not None and not any(sub in raw for sub in prefilter_substrings):
        return ""
    txt = strip_comments_preserve_lines(raw, p.suffix.lower())
    if strip_tests and p.suffix.lower() == ".rs":
        txt = strip_rust_cfg_test_blocks(txt)
    return txt


def check_preserved_pub_consts(repo_root: Path) -> Dict[str, Any]:
    """Verify all 8 preserved OpenBot 3-zone & proto pub contracts remain intact."""
    specs = (
        ("nav_rail_width", "crates/gpui_telegram_desktop/src/views/nav_rail.rs", r"pub\s+const\s+NAV_RAIL_WIDTH\s*:\s*f32\s*=\s*52\.0\s*;"),
        ("chat_sidebar_default_width", "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub\s+const\s+DEFAULT_WIDTH\s*:\s*f32\s*=\s*288\.0\s*;"),
        ("chat_sidebar_collapsed_width", "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub\s+const\s+COLLAPSED_WIDTH\s*:\s*f32\s*=\s*64\.0\s*;"),
        ("chat_sidebar_row_height", "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", r"pub\s+const\s+ROW_HEIGHT\s*:\s*f32\s*=\s*62\.0\s*;"),
        ("context_inspector_drawer_width", "crates/gpui_telegram_desktop/src/views/context_inspector.rs", r"pub\s+const\s+DRAWER_WIDTH\s*:\s*f32\s*=\s*320\.0\s*;"),
        ("msg_max_width", "crates/gpui_telegram_desktop/src/views/stage/history_element.rs", r"pub\s+const\s+MSG_MAX_WIDTH\s*:\s*f32\s*=\s*430\.0\s*;"),
        ("msg_min_width", "crates/gpui_telegram_desktop/src/views/stage/history_element.rs", r"pub\s+const\s+MSG_MIN_WIDTH\s*:\s*f32\s*=\s*160\.0\s*;"),
        ("default_fabushi_avatar_shape", "crates/gpui_telegram_proto/src/miniapp_contracts.rs", r"pub\s+fn\s+default_fabushi_avatar_shape\s*\("),
    )
    missing: List[str] = []
    matched: Dict[str, bool] = {}
    for name, rel, pat in specs:
        p = repo_root / rel
        if p.is_file():
            cleaned = read_source_cleaned(repo_root, rel)
            ok = bool(re.search(pat, cleaned))
        else:
            ok = False
        matched[name] = ok
        if not ok:
            missing.append(f"{name} ({rel})")
    if missing:
        raise AssertionError(f"Broken preserved backward-compatible symbols: {missing}")

    # Verify ContextInspector remains live-mounted in desktop shell (comment & test stripped)
    shell_rel = "crates/gpui_telegram_desktop/src/views/shell.rs"
    shell_path = repo_root / shell_rel
    inspector_live = False
    if shell_path.is_file():
        inspector_live = "ContextInspector" in read_source_cleaned(repo_root, shell_rel)
    else:
        views_dir = repo_root / "crates/gpui_telegram_desktop/src/views"
        if views_dir.is_dir():
            for rs in views_dir.rglob("*.rs"):
                rel_rs = rs.relative_to(repo_root).as_posix()
                if "ContextInspector" in read_source_cleaned(repo_root, rel_rs):
                    inspector_live = True
                    break
    if not inspector_live:
        raise AssertionError("ContextInspector is no longer live-reachable in desktop views")
    return {"all_preserved": True, "symbols": matched, "context_inspector_live": True}


def check_openbot_plush_assets(repo_root: Path) -> Dict[str, Any]:
    """Verify 73 valid RIFF/WEBP + 1 valid EBML .webm = 74 plush assets under openbot_plush/."""
    asset_dir = repo_root / "crates" / "gpui_telegram_desktop" / "assets" / "openbot_plush"
    if not asset_dir.is_dir():
        fallback = repo_root / "assets" / "openbot_plush"
        asset_dir = fallback if fallback.is_dir() else asset_dir
    if not asset_dir.is_dir():
        raise AssertionError(f"Missing OpenBot plush asset directory: {asset_dir}")
    webp_files = sorted(asset_dir.rglob("*.webp"))
    webm_files = sorted(asset_dir.rglob("*.webm"))
    if len(webp_files) != 73:
        raise AssertionError(f"Expected exactly 73 .webp plush assets, found {len(webp_files)}")
    if len(webm_files) != 1:
        raise AssertionError(f"Expected exactly 1 .webm plush asset, found {len(webm_files)}")
    bad_magic: List[str] = []
    for wf in webp_files:
        head = wf.read_bytes()[:12]
        if len(head) < 12 or head[:4] != b"RIFF" or head[8:12] != b"WEBP":
            bad_magic.append(wf.name)
    for vf in webm_files:
        head = vf.read_bytes()[:4]
        if head != b"\x1a\x45\xdf\xa3":
            bad_magic.append(vf.name)
    if bad_magic:
        raise AssertionError(f"Corrupt plush asset magic headers: {bad_magic[:10]}")
    return {"webp_count": len(webp_files), "webm_count": len(webm_files), "total": 74}


def check_apple_creations_routes(repo_root: Path) -> Dict[str, Any]:
    """Verify all 23 Apple Cloud Creations & Public Catalog route endpoints exist in server.rs."""
    srv = repo_root / "crates/gpui_telegram_server/src/server.rs"
    if not srv.is_file():
        raise AssertionError("Missing crates/gpui_telegram_server/src/server.rs")
    txt = srv.read_text(encoding="utf-8")
    required_paths = (
        "/api/v1/creations",
        "/api/v1/creations/my",
        "/api/v1/creations/sync",
        "/api/v1/creations/review-queue",
        "/api/v1/creations/{id}",
        "/api/v1/creations/{id}/submit-review",
        "/api/v1/creations/{id}/withdraw-review",
        "/api/v1/creations/{id}/unpublish",
        "/api/v1/creations/{id}/audit",
        "/api/v1/creations/{id}/review",
        "/api/v1/catalog",
        "/api/v1/catalog/books",
        "/api/v1/catalog/music",
        "/api/v1/catalog/games",
        "/api/v1/catalog/appstore",
        "/api/v1/catalog/recommend",
        "/api/v1/catalog/my-states",
        "/api/v1/catalog/{id}/state",
        "/api/v1/catalog/{id}/reviews",
        "/api/v1/catalog/{id}/scores",
        "/api/v1/catalog/{id}/leaderboard",
    )
    missing = [p for p in required_paths if f'"{p}"' not in txt]
    if missing:
        raise AssertionError(f"Missing preserved Apple Creations/Catalog routes in server.rs: {missing}")
    handler_refs = len(re.findall(r"creations::[a-z0-9_]+", txt))
    if handler_refs < 23:
        raise AssertionError(f"Expected >= 23 creations:: handler bindings in server.rs, found {handler_refs}")
    return {"routes_verified": len(required_paths), "handler_bindings": handler_refs}


def check_cargo_lean_profiles(repo_root: Path) -> Dict[str, Any]:
    """Verify lean Cargo.toml profiles (debug=0, strip='debuginfo', incremental=false) & zero .cargo-target-*."""
    cargo_toml = repo_root / "Cargo.toml"
    if not cargo_toml.is_file():
        raise AssertionError(f"Missing Cargo.toml at {cargo_toml}")
    txt = cargo_toml.read_text(encoding="utf-8")
    checks = {
        "debug_0": bool(re.search(r"(?m)^\s*debug\s*=\s*(?:0|false)\b", txt)),
        "strip_debuginfo": bool(re.search(r'(?m)^\s*strip\s*=\s*"debuginfo"', txt)),
        "incremental_false": bool(re.search(r"(?m)^\s*incremental\s*=\s*false\b", txt)),
    }
    failed = [k for k, v in checks.items() if not v]
    if failed:
        raise AssertionError(f"Cargo.toml missing lean profile settings: {failed}")
    bad_targets = sorted(p.name for p in repo_root.glob(".cargo-target*"))
    if bad_targets:
        raise AssertionError(f"Forbidden extra Cargo target directories found: {bad_targets}")
    return {"lean_profiles": checks, "extra_target_dirs": 0}


def has_timestamp_noop_stub(code: str) -> bool:
    """Detect timestamp-only no-op method bodies matching verify_ledger_closure.py."""
    cleaned = strip_comments_preserve_lines(code, ".rs")
    for m in _FN_HEADER_RE.finditer(cleaned):
        i = m.end()
        depth = 1
        n = len(cleaned)
        while i < n and depth > 0:
            skipped = _skip_rust_non_code_at(cleaned, i)
            if skipped is not None:
                i = skipped
                continue
            c = cleaned[i]
            if c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
            i += 1
        body = " ".join(
            ln.strip()
            for ln in cleaned[m.end() : max(m.end(), i - 1)].splitlines()
            if ln.strip()
        )
        if body and _TIMESTAMP_NOOP_BODY_RE.fullmatch(body):
            return True
    return False


def check_no_allow_dead_code_and_stubs(repo_root: Path) -> Dict[str, Any]:
    """Verify zero #![allow(dead_code/unused)] in desktop src and fixed payments_checkout_process.rs."""
    src_root = repo_root / "crates" / "gpui_telegram_desktop" / "src"
    if not src_root.is_dir():
        raise AssertionError(f"Missing desktop src directory: {src_root}")
    offenders: List[str] = []
    scanned = 0
    for rs in sorted(src_root.rglob("*.rs")):
        scanned += 1
        txt = strip_comments_preserve_lines(rs.read_text(encoding="utf-8"), ".rs")
        if _ALLOW_DEAD_CODE_RE.search(txt):
            offenders.append(rs.relative_to(repo_root).as_posix())
    if offenders:
        raise AssertionError(f"Forbidden #![allow(dead_code/unused)] found in: {offenders[:10]}")

    pay_file = repo_root / "crates/gpui_telegram_proto/src/payments/payments_checkout_process.rs"
    if not pay_file.is_file():
        raise AssertionError(f"Missing payments_checkout_process.rs: {pay_file}")
    pay_code = pay_file.read_text(encoding="utf-8")
    if has_timestamp_noop_stub(pay_code):
        raise AssertionError(
            "payments_checkout_process.rs still contains timestamp_noop forensic stub"
        )
    return {"desktop_rs_scanned": scanned, "allow_offenders": 0, "payments_stub_fixed": True}


def check_doc_prefixes(
    repo_root: Path,
    *,
    require_s13: bool = True,
    require_test_ready_marker: bool = False,
) -> Dict[str, Any]:
    """Verify byte-exact append-only prefixes of TEST_INFRA.md and TEST_READY.md."""
    infra_path = repo_root / "TEST_INFRA.md"
    if not infra_path.is_file():
        raise AssertionError(f"Missing TEST_INFRA.md at {infra_path}")
    infra_raw = infra_path.read_bytes()
    for prefix_len, expected_sha in TEST_INFRA_PREFIXES:
        if len(infra_raw) < prefix_len:
            raise AssertionError(
                f"TEST_INFRA.md truncated: len={len(infra_raw)} < required prefix {prefix_len}"
            )
        actual = hashlib.sha256(infra_raw[:prefix_len]).hexdigest()
        if actual != expected_sha:
            raise AssertionError(
                f"TEST_INFRA.md[:{prefix_len}] SHA-256 mismatch: got {actual}, expected {expected_sha}"
            )
    s13_present = False
    if len(infra_raw) > TEST_INFRA_PRE_S13_LEN:
        tail = infra_raw[TEST_INFRA_PRE_S13_LEN:].decode("utf-8", errors="replace")
        s13_present = bool(re.search(TEST_INFRA_S13_HEADING_RE, tail, re.MULTILINE))
    if require_s13 and not s13_present:
        raise AssertionError("TEST_INFRA.md missing appended '## 13. Full tdesktop Fusion' section")

    ready_path = repo_root / "TEST_READY.md"
    if not ready_path.is_file():
        raise AssertionError(f"Missing TEST_READY.md at {ready_path}")
    ready_raw = ready_path.read_bytes()
    if len(ready_raw) < TEST_READY_PREFIX_LEN:
        raise AssertionError(
            f"TEST_READY.md truncated: len={len(ready_raw)} < {TEST_READY_PREFIX_LEN}"
        )
    ready_sha = hashlib.sha256(ready_raw[:TEST_READY_PREFIX_LEN]).hexdigest()
    if ready_sha != TEST_READY_PREFIX_SHA256:
        raise AssertionError(
            f"TEST_READY.md[:{TEST_READY_PREFIX_LEN}] SHA-256 mismatch: {ready_sha} != {TEST_READY_PREFIX_SHA256}"
        )
    ready_tail = ready_raw[TEST_READY_PREFIX_LEN:].decode("utf-8", errors="replace")
    marker_present = TEST_READY_MARKER in ready_tail
    if require_test_ready_marker and not marker_present:
        raise AssertionError(f"TEST_READY.md missing appended {TEST_READY_MARKER!r}")
    return {
        "test_infra_bytes": len(infra_raw),
        "test_infra_s13_present": s13_present,
        "test_ready_bytes": len(ready_raw),
        "test_ready_marker_present": marker_present,
    }


def check_packaging_artifacts(repo_root: Path) -> Dict[str, Any]:
    """Verify self-hosted production packaging (Dockerfile, docker-compose, backup script, deploy doc)."""
    required = {
        "dockerfile": repo_root / "Dockerfile",
        "compose": repo_root / "docker-compose.yml",
        "backup": repo_root / "scripts" / "backup_sqlite.sh",
        "deploy_doc": repo_root / "docs" / "DEPLOY_SELF_HOSTED.md",
    }
    missing = [k for k, p in required.items() if not p.is_file()]
    if missing:
        raise AssertionError(f"Missing self-hosted packaging artifacts: {missing}")

    df_txt = required["dockerfile"].read_text(encoding="utf-8")
    if "FROM " not in df_txt or "gpui_telegram_server" not in df_txt:
        raise AssertionError("Dockerfile missing FROM stage or gpui_telegram_server binary build/run")

    comp_txt = required["compose"].read_text(encoding="utf-8")
    comp_low = comp_txt.lower()
    for svc in ("coturn", "caddy"):
        if svc not in comp_low:
            raise AssertionError(f"docker-compose.yml missing required self-hosted service {svc!r}")

    bk_txt = required["backup"].read_text(encoding="utf-8")
    if not bk_txt.startswith("#!") or "sqlite" not in bk_txt.lower():
        raise AssertionError("scripts/backup_sqlite.sh missing shebang or sqlite backup command")

    packaging_scans = (
        ("Dockerfile", df_txt, ""),
        ("docker-compose.yml", comp_txt, ".yml"),
        ("scripts/backup_sqlite.sh", bk_txt, ".sh"),
    )
    for rel_name, raw_txt, ext in packaging_scans:
        cleaned = strip_comments_preserve_lines(raw_txt, ext)
        for line_no, line in enumerate(cleaned.splitlines(), start=1):
            if not line.strip():
                continue
            for pat in (CLASS_A_INFRA_RE, CLASS_A_SECONDARY_RE, CLASS_B_TME_RE):
                m = pat.search(line)
                if m:
                    raise AssertionError(
                        f"Packaging artifact {rel_name}:{line_no} contains forbidden external endpoint {m.group(0)!r}"
                    )

    doc_txt = required["deploy_doc"].read_text(encoding="utf-8")
    if len(doc_txt.strip()) < 200:
        raise AssertionError("docs/DEPLOY_SELF_HOSTED.md is too short (< 200 chars)")
    return {
        "dockerfile_bytes": len(df_txt),
        "compose_bytes": len(comp_txt),
        "backup_bytes": len(bk_txt),
        "deploy_doc_bytes": len(doc_txt),
    }


def check_capability_coverage_json(repo_root: Path) -> Dict[str, Any]:
    cap_path = repo_root / "docs" / "verification" / "fusion-20261108" / "capability-coverage.json"
    if not cap_path.is_file():
        raise AssertionError(f"Missing capability-coverage.json: {cap_path}")
    doc = json.loads(cap_path.read_text(encoding="utf-8"))
    caps = doc.get("capabilities")
    if not isinstance(caps, list) or not caps:
        raise AssertionError("capability-coverage.json missing non-empty capabilities list")
    accepted = [
        c for c in caps
        if isinstance(c, dict)
        and (
            ((c.get("evidence_stages") or {}).get("packaged_accepted") or {}).get("status") == "verified"
            or c.get("packaged_accepted") == "verified"
        )
    ]
    return {"total_capabilities": len(caps), "accepted_capabilities_count": len(accepted)}


def run_ledger_closure_readonly(repo_root: Path, *, strict_dist: bool = False) -> Dict[str, Any]:
    """Run verify_ledger_closure.py --ci-without-upstream --skip-cargo safely (memoized, 0 Cargo)."""
    cache_key = (str(repo_root.resolve()), bool(strict_dist))
    if cache_key in _LEDGER_CACHE:
        return dict(_LEDGER_CACHE[cache_key])
    script = repo_root / "scripts" / "verify_ledger_closure.py"
    if not script.is_file():
        raise AssertionError(f"Missing scripts/verify_ledger_closure.py at {script}")
    dist_bin = repo_root / "dist" / "GPUI Telegram.app" / "Contents" / "MacOS" / "gpui_telegram_desktop"
    dist_staged = dist_bin.is_file()
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    proc = subprocess.run(
        [sys.executable, "-B", str(script), "--ci-without-upstream", "--skip-cargo"],
        cwd=str(repo_root),
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    out = proc.stdout + "\n" + proc.stderr
    if "Traceback (most recent call last):" in out or proc.returncode not in (0, 1):
        raise AssertionError(f"verify_ledger_closure.py crashed (rc={proc.returncode}): {out[-600:]}")
    missing = [m for m in REQUIRED_CORE_PASS_MARKERS if m not in out]
    if missing:
        raise AssertionError(f"verify_ledger_closure.py missing required PASS markers: {missing}")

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
            raise AssertionError(f"Ledger closure strict/full pass check failed (rc={proc.returncode})")
        res = {"passed": True, "returncode": 0, "dist_binary_staged": dist_staged, "non_dist_violations": 0}
        _LEDGER_CACHE[cache_key] = res
        return dict(res)

    m_g67 = re.search(
        r"FAIL \[Gate 6\.7 - Capability Coverage\]:\s*(\d+)\s+stage invariant violation",
        out,
    )
    if m_g67 is None:
        raise AssertionError("verify_ledger_closure.py exited 1 without parseable Gate 6.7 count")
    reported = int(m_g67.group(1))
    vlines = [ln.strip() for ln in out.splitlines() if ln.strip().startswith("Violation:")]
    non_dist = [
        ln for ln in vlines
        if "dist/GPUI Telegram.app/Contents/MacOS/gpui_telegram_desktop" not in ln
        and "packaged_accepted=verified requires an existing packaged binary/app artifact" not in ln
    ]
    if non_dist:
        raise AssertionError(f"Non-dist Gate 6.7 violations: {non_dist[:8]}")
    cap_info = check_capability_coverage_json(repo_root)
    expected_dist = 2 * cap_info["accepted_capabilities_count"]
    if reported != expected_dist:
        raise AssertionError(f"Gate 6.7 reported {reported} violations, expected {expected_dist}")
    res = {
        "passed": True,
        "returncode": 1,
        "dist_binary_staged": False,
        "unstaged_dist_violations": reported,
        "non_dist_violations": 0,
    }
    _LEDGER_CACHE[cache_key] = res
    return dict(res)
