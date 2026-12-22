"""Shared types, constants, JS extractors, cryptographic .fapp verifiers, and guardrail helpers
for the Fabushi v2.69.0 "刷一刷" 4-Tier Opaque-Box E2E Suite.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import re
import struct
import subprocess
import tempfile
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
E2E_DIR = REPO_ROOT / "tests" / "e2e_swipe_perf"
BENCH_SCRIPT = REPO_ROOT / "scripts" / "bench_swipe_scenes_e2e.py"
BENCH_SERVER_RS = E2E_DIR / "scene_bench_server.rs"
BASELINE_BEFORE_PATH = E2E_DIR / "baseline_before_v2685.json"
BASELINE_BACKUP_PATH = (
    REPO_ROOT / ".agents" / "teamwork" / "sub_orch_swipe_e2e_gen4" / "baseline_before.json"
)
EXPECTED_BEFORE_SHA256 = "b0eb3db6d0a84cb3559145a767c6a1c0f6f8568e29bc4be64b05b912f7e17e46"
PLUGINS_DIR = REPO_ROOT / "assets" / "market_plugins"
CATALOG_PATH = PLUGINS_DIR / "catalog.json"

SCENES_HARNESS_DIR = REPO_ROOT / "crates" / "fabushi_harness" / "src" / "scenes"
SCENES_DESKTOP_DIR = REPO_ROOT / "crates" / "gpui_telegram_desktop" / "src" / "views" / "scenes"
SHELL_SCENES_RS = (
    REPO_ROOT / "crates" / "gpui_telegram_desktop" / "src" / "views" / "app_shell" / "shell_scenes.rs"
)
MACOS_DECK_M = REPO_ROOT / "crates" / "gpui_telegram_desktop" / "native" / "macos_scene_deck.m"
MACOS_WKWEBVIEW_RS = (
    REPO_ROOT / "crates" / "gpui_telegram_desktop" / "src" / "components" / "bots" / "macos_wkwebview.rs"
)
ENGINE_SURFACE_RS = (
    REPO_ROOT / "crates" / "gpui_telegram_desktop" / "src" / "views" / "browser" / "engine_surface.rs"
)

CANONICAL_20_SLUGS: tuple[str, ...] = (
    "world-slices-xl-sonnet",
    "world-slices-xl-gemini",
    "world-slices-xxl",
    "time-slices-xl",
    "galaxy-space-shooter-swarm",
    "prismhold-realms",
    "dark-fantasy-castle",
    "photoreal-ship",
    "ultra-realistic-blockworld-sonnet",
    "snow-globe",
    "spectrum-slices",
    "impossible-house",
    "ultra-realistic-blockworld-opus",
    "lanternfall",
    "first-light",
    "the-pilot",
    "mogged",
    "two-hundred-ms",
    "one-cut",
    "neon-snake",
)

SWITCH_CYCLE_6_SLUGS: tuple[str, ...] = (
    "dark-fantasy-castle",
    "photoreal-ship",
    "snow-globe",
    "spectrum-slices",
    "impossible-house",
    "neon-snake",
)

FEATURES: tuple[tuple[str, str, str], ...] = (
    ("SP-F01", "Universal DPR/Canvas Scaling & Glitch-Free Adaptive DRS", "SP-M1"),
    ("SP-F02", "Hardened GLSL Fragment Loop, Oversized RT & Shadow Governance", "SP-M1"),
    ("SP-F03", "Multi-File External-JS .fapp AOT Profiling", "SP-M1"),
    ("SP-F04", "Real Background AOT Pre-Prepare & Bidirectional Window Wiring", "SP-M1/M2"),
    ("SP-F05", "Fast FirstFrameReady, Mid-Prewarm Promotion & Safe Context Lifecycle", "SP-M1/M2"),
    ("SP-F06", "Single-Hash Cloud Hydration, Fetcher Race Fix & Active-First Bandwidth", "SP-M1/M2"),
    ("SP-F07", "Native Hardware Scroll Physics & Zero-Double-Jump Gestures", "SP-M2"),
    ("SP-F08", "Zero-Main-Thread-Stall, Dirty-Checked MacSceneDeck & Animation-Only Swipe Window", "SP-M2"),
    ("SP-F09", "Shared Loopback WKWebsiteDataStore & Contention-Free 1-Deep Prewarm", "SP-M2"),
    ("SP-F10", "Linux/Windows CEF Tab Recycler Pool & Vsync Swipe Compositor", "SP-M2"),
    ("SP-F11", "ETag Catalog Sync, Coalesced Startup, Cover Deduplication & CodeScene Prefetch", "SP-M2"),
    ("SP-F12", "Fleet-Wide .fapp Bundle Performance Overhaul & Re-Signing", "SP-M3"),
    ("SP-F13", "Untouched BEFORE Baseline + 5-Layer Opaque-Box Benchmark & 4-Tier E2E Suite", "SP-E2E"),
    ("SP-F14", "100% E2E Tiers 1-4 Pass & Before-vs-After Empirical Speedup Proof", "SP-M4"),
    ("SP-F15", "Tier 5 Adversarial Hardening, Guardrails & Whole-Project Audit", "SP-M4"),
    ("SP-F16", "Lockstep v2.69.0 Bump, Commit/Push, Backend Deploy & GitHub Release", "SP-M4"),
)

FEATURE_IDS: tuple[str, ...] = tuple(f[0] for f in FEATURES)

CEF_PATHS: tuple[str, ...] = (
    "apps/browser-engine",
    "crates/browser-policy",
    "crates/bot-browser/src/engine/installer.rs",
)

LEGACY_BRAND_STRINGS: tuple[str, ...] = ("Hermes", "OpenBot", "Orca", "OpenCode", "Magpie")

SIGNING_KEY_ID = "fabushi-official-v1"
CANONICAL_CATEGORIES = {
    "game",
    "tool",
    "productivity",
    "ai",
    "entertainment",
    "education",
    "reference",
    "social",
    "finance",
    "commerce",
    "lifestyle",
    "developer",
}
FORBIDDEN_SCHEMES = ("file://", "chrome://", "tauri://", "electron://", "smb://", "vbscript:")
BIDI_CODEPOINTS = (
    set(range(0x200B, 0x2010))
    | {0xFEFF}
    | set(range(0x202A, 0x202F))
    | set(range(0x2066, 0x206A))
)
RE_HARDCODED_PDB = re.compile(r"preserveDrawingBuffer\s*:\s*(?:true|!0)\b")
MULTIFILE_PROFILER_FN_RE = (
    r"profile_(?:scene|fapp|verified_fapp)_(?:bundle|assets|files|multifile|fapp|package|sources|html_with_assets|chunks)"
    r"|resolve_bundle_perf_profile"
)


class AssertionFailure(AssertionError):
    """Explicit failure raised by an E2E test check."""


@dataclass(frozen=True)
class TestCase:
    test_id: str
    tier: int
    feature: str
    title: str
    fn: Callable[["RunContext"], None]
    requires_cargo: bool = False
    requires_after_json: bool = False


@dataclass
class TestResult:
    test_id: str
    tier: int
    feature: str
    title: str
    status: str  # PASS | FAIL | ERROR | SKIP
    duration_ms: float
    detail: str = ""


@dataclass
class RunContext:
    repo_root: Path = REPO_ROOT
    no_cargo: bool = False
    after_json_path: Path | None = None
    verbose: bool = False
    cache: dict[str, Any] = field(default_factory=dict)

    def read_repo_file(self, rel_path: str) -> str:
        key = f"file:{rel_path}"
        if key not in self.cache:
            full = self.repo_root / rel_path
            if not full.exists():
                raise AssertionFailure(f"Required file does not exist: {rel_path}")
            self.cache[key] = full.read_text(encoding="utf-8")
        return self.cache[key]

    def read_scenes_harness_tree(self) -> dict[str, str]:
        key = "tree:scenes_harness"
        if key not in self.cache:
            d = self.repo_root / "crates" / "fabushi_harness" / "src" / "scenes"
            out: dict[str, str] = {}
            for p in sorted(d.rglob("*.rs")):
                out[p.relative_to(self.repo_root).as_posix()] = p.read_text(encoding="utf-8")
            self.cache[key] = out
        return self.cache[key]

    def read_apps_harness_tree(self, include_tests: bool = False) -> dict[str, str]:
        key = f"tree:apps_harness:{include_tests}"
        if key not in self.cache:
            d = self.repo_root / "crates" / "fabushi_harness" / "src" / "apps"
            out: dict[str, str] = {}
            for p in sorted(d.rglob("*.rs")):
                if not include_tests and (p.name.startswith("tests") or p.name.endswith("_tests.rs")):
                    continue
                text = p.read_text(encoding="utf-8")
                if not include_tests:
                    text = text.split("#[cfg(test)]", 1)[0]
                out[p.relative_to(self.repo_root).as_posix()] = text
            self.cache[key] = out
        return self.cache[key]

    def read_scenes_desktop_tree(self) -> dict[str, str]:
        key = "tree:scenes_desktop"
        if key not in self.cache:
            d = self.repo_root / "crates" / "gpui_telegram_desktop" / "src" / "views" / "scenes"
            out: dict[str, str] = {}
            for p in sorted(d.rglob("*.rs")):
                out[p.relative_to(self.repo_root).as_posix()] = p.read_text(encoding="utf-8")
            self.cache[key] = out
        return self.cache[key]

    def load_after_json(self) -> dict[str, Any]:
        if self.after_json_path is None:
            raise AssertionFailure(
                "Missing --after-json <PATH> (Chrome 158 WebGL2 AFTER benchmark JSON required)"
            )
        if not self.after_json_path.exists():
            raise AssertionFailure(f"--after-json file not found: {self.after_json_path}")
        key = f"after_json:{self.after_json_path}"
        if key not in self.cache:
            self.cache[key] = json.loads(self.after_json_path.read_text(encoding="utf-8"))
        return self.cache[key]

    def load_before_json(self) -> dict[str, Any]:
        key = "before_json"
        if key not in self.cache:
            p = self.repo_root / "tests" / "e2e_swipe_perf" / "baseline_before_v2685.json"
            if not p.exists():
                raise AssertionFailure(f"Missing immutable BEFORE baseline JSON: {p}")
            self.cache[key] = json.loads(p.read_text(encoding="utf-8"))
        return self.cache[key]


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionFailure(msg)


def check_eq(actual: Any, expected: Any, msg: str = "") -> None:
    if actual != expected:
        prefix = f"{msg}: " if msg else ""
        raise AssertionFailure(f"{prefix}expected {expected!r}, got {actual!r}")


def check_in(needle: str, haystack: str, msg: str = "") -> None:
    if needle not in haystack:
        prefix = f"{msg}: " if msg else ""
        raise AssertionFailure(f"{prefix}expected substring {needle!r} not found")


def check_not_in(needle: str, haystack: str, msg: str = "") -> None:
    if needle in haystack:
        prefix = f"{msg}: " if msg else ""
        raise AssertionFailure(f"{prefix}forbidden substring {needle!r} found")


def check_regex(pattern: str, text: str, msg: str = "", flags: int = 0) -> re.Match[str]:
    m = re.search(pattern, text, flags)
    if not m:
        prefix = f"{msg}: " if msg else ""
        raise AssertionFailure(f"{prefix}pattern /{pattern}/ did not match")
    return m


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def read_workspace_version(cargo_toml_text: str) -> str:
    import tomllib

    doc = tomllib.loads(cargo_toml_text)
    return str(doc["workspace"]["package"]["version"])


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def sanitize_scene_slug_py(raw: str) -> str:
    """Exact Python replica of `fabushi_harness::scenes::sanitize_scene_slug`."""
    out: list[str] = []
    prev_dash = False
    for ch in raw.strip().lower():
        if ch.isascii() and (ch.isalnum()):
            out.append(ch)
            prev_dash = False
        elif not prev_dash and out:
            out.append("-")
            prev_dash = True
        if len(out) >= 64:
            break
    s = "".join(out).strip("-")
    return s or "scene"


def extract_rust_raw_strings(rust_src: str) -> list[str]:
    """Extract all Rust raw string literal bodies `r#"..."#` / `r##"..."##` in source order."""
    out: list[str] = []
    i = 0
    n = len(rust_src)
    while i < n:
        if rust_src[i] == "r" and (i == 0 or not (rust_src[i - 1].isalnum() or rust_src[i - 1] == "_")):
            j = i + 1
            while j < n and rust_src[j] == "#":
                j += 1
            hashes = j - (i + 1)
            if hashes >= 1 and j < n and rust_src[j] == '"':
                closing = '"' + ("#" * hashes)
                start = j + 1
                end = rust_src.find(closing, start)
                if end != -1:
                    out.append(rust_src[start:end])
                    i = end + len(closing)
                    continue
        i += 1
    return out


def strip_rust_cfg_tests(src: str) -> str:
    """Strip trailing `#[cfg(test)]` module sections from a Rust source string."""
    return src.split("#[cfg(test)]", 1)[0]


def _skip_string_or_comment(src: str, i: int, lang: str = "rust") -> int | None:
    """If `src[i:]` begins a string/char literal or comment, return index past its end; else `None`.

    Handles nested Rust `/* ... */` block comments, Rust raw strings (`r#"..."#`, `br#"..."#`,
    `cr#"..."#`, `r"..."`), escaped double-quoted strings, and Rust char literals WITHOUT
    misinterpreting Rust lifetimes (`'a`, `'static`, `'_`).
    """
    n = len(src)
    if i >= n:
        return None
    ch = src[i]

    # Line comment `//...`
    if ch == "/" and i + 1 < n and src[i + 1] == "/":
        nl = src.find("\n", i + 2)
        return n if nl == -1 else nl + 1

    # Block comment `/* ... */` (nested for Rust, non-nested for C/ObjC)
    if ch == "/" and i + 1 < n and src[i + 1] == "*":
        if lang == "rust":
            depth = 1
            j = i + 2
            while j < n and depth > 0:
                if src[j] == "/" and j + 1 < n and src[j + 1] == "*":
                    depth += 1
                    j += 2
                elif src[j] == "*" and j + 1 < n and src[j + 1] == "/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            return j
        end = src.find("*/", i + 2)
        return n if end == -1 else end + 2

    # Rust raw strings: `r#"..."#`, `r"..."`, `br#"..."#`, `cr#"..."#`
    if lang == "rust" and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
        prefix_end: int | None = None
        if ch == "r":
            prefix_end = i + 1
        elif ch in ("b", "c") and i + 1 < n and src[i + 1] == "r":
            prefix_end = i + 2
        if prefix_end is not None:
            j = prefix_end
            while j < n and src[j] == "#":
                j += 1
            if j < n and src[j] == '"':
                hashes = j - prefix_end
                closing = '"' + ("#" * hashes)
                end = src.find(closing, j + 1)
                return n if end == -1 else end + len(closing)
        # Rust byte/c strings `b"..."` / `c"..."`
        if ch in ("b", "c") and i + 1 < n and src[i + 1] == '"':
            j = i + 2
            while j < n:
                if src[j] == "\\":
                    j += 2
                elif src[j] == '"':
                    return j + 1
                else:
                    j += 1
            return n
        # Rust byte char literal `b'x'` / `b'\n'`
        if ch == "b" and i + 1 < n and src[i + 1] == "'":
            inner = _skip_string_or_comment(src, i + 1, "rust")
            if inner is not None:
                return inner

    # Standard double-quoted string `"..."` (also covers ObjC `@"..."` once cursor hits `"`)
    if ch == '"':
        j = i + 1
        while j < n:
            if src[j] == "\\":
                j += 2
            elif src[j] == '"':
                return j + 1
            else:
                j += 1
        return n

    # Char literal `'...'` (with Rust lifetime safety!)
    if ch == "'":
        if lang == "rust":
            if i + 1 < n and src[i + 1] == "\\":
                # Escaped char literal: `'\\'`, `'\''`, `'\n'`, `'\x7b'`, `'\u{7b}'`
                limit = min(n, i + 16)
                j = i + 2
                if j < limit and src[j] == "u" and j + 1 < limit and src[j + 1] == "{":
                    close_brace = src.find("}", j + 2, limit)
                    if close_brace != -1 and close_brace + 1 < n and src[close_brace + 1] == "'":
                        return close_brace + 2
                elif j < limit:
                    # Skip the escaped character itself (important for `'\''`)
                    j += 1
                    while j < limit and src[j] != "\n":
                        if src[j] == "'":
                            return j + 1
                        j += 1
                return None
            if i + 2 < n and src[i + 1] not in ("'", "\n", "\\") and src[i + 2] == "'":
                return i + 3
            # Otherwise treat as Rust lifetime (`'a`, `'static`, `'_`), NOT a char literal
            return None
        # C / ObjC char literal
        j = i + 1
        while j < n and src[j] != "\n":
            if src[j] == "\\":
                j += 2
            elif src[j] == "'":
                return j + 1
            else:
                j += 1
        return None

    return None


def strip_rust_comments(src: str) -> str:
    """Remove Rust `//...` and nested `/*...*/` comments while preserving code, newlines, and literals."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        if src[i] == "/" and i + 1 < n and src[i + 1] in ("/", "*"):
            nxt = _skip_string_or_comment(src, i, "rust")
            if nxt is not None:
                out.append("\n" * src[i:nxt].count("\n"))
                i = nxt
                continue
        if src[i] in ('"', "'", "r", "b", "c"):
            nxt = _skip_string_or_comment(src, i, "rust")
            if nxt is not None:
                out.append(src[i:nxt])
                i = nxt
                continue
        out.append(src[i])
        i += 1
    return "".join(out)


def strip_c_comments(src: str) -> str:
    """Remove C/ObjC `//...` and `/*...*/` comments while preserving code, newlines, and literals."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        if src[i] == "/" and i + 1 < n and src[i + 1] in ("/", "*"):
            nxt = _skip_string_or_comment(src, i, "objc")
            if nxt is not None:
                out.append("\n" * src[i:nxt].count("\n"))
                i = nxt
                continue
        if src[i] in ('"', "'"):
            nxt = _skip_string_or_comment(src, i, "objc")
            if nxt is not None:
                out.append(src[i:nxt])
                i = nxt
                continue
        out.append(src[i])
        i += 1
    return "".join(out)


def _mask_non_code(src: str, lang: str = "rust") -> str:
    """Replace comment and string/raw-string/char literal spans with spaces, preserving `\n` and exact 1:1 offsets."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        skipped = _skip_string_or_comment(src, i, lang)
        if skipped is not None:
            span = src[i:skipped]
            if "\n" in span:
                out.append("".join("\n" if c == "\n" else " " for c in span))
            else:
                out.append(" " * len(span))
            i = skipped
            continue
        out.append(src[i])
        i += 1
    return "".join(out)



def _scan_balanced_block(src: str, open_brace: int, lang: str = "rust") -> int | None:
    """Given `src[open_brace] == '{'`, return index immediately after its matching `}`."""
    n = len(src)
    if open_brace >= n or src[open_brace] != "{":
        return None
    depth = 0
    j = open_brace
    while j < n:
        skipped = _skip_string_or_comment(src, j, lang)
        if skipped is not None:
            j = skipped
            continue
        ch = src[j]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return j + 1
        j += 1
    return None


def _extract_fn_body_from_match(src: str, start: int, scan_from: int, lang: str) -> str | None:
    """Scan a function signature from `scan_from` to its balanced `{ ... }` body."""
    n = len(src)
    j = scan_from
    paren_depth = 0
    bracket_depth = 0
    angle_depth = 0
    while j < n:
        skipped = _skip_string_or_comment(src, j, lang)
        if skipped is not None:
            j = skipped
            continue
        ch = src[j]
        if lang == "rust" and ch in ("-", "=") and j + 1 < n and src[j + 1] == ">":
            j += 2
            continue
        if ch == "(":
            paren_depth += 1
        elif ch == ")":
            paren_depth = max(0, paren_depth - 1)
        elif ch == "[":
            bracket_depth += 1
        elif ch == "]":
            bracket_depth = max(0, bracket_depth - 1)
        elif paren_depth == 0 and bracket_depth == 0:
            if lang == "rust" and ch == "<":
                angle_depth += 1
            elif lang == "rust" and ch == ">":
                angle_depth = max(0, angle_depth - 1)
            elif lang == "rust" and ch == "{" and angle_depth > 0:
                end_cg = _scan_balanced_block(src, j, lang)
                if end_cg is None:
                    return None
                j = end_cg
                continue
            elif angle_depth == 0:
                if ch == ";":
                    return None
                if ch == "{":
                    end = _scan_balanced_block(src, j, lang)
                    return src[start:end] if end is not None else None
        j += 1
    return None


def extract_all_fn_bodies(src: str, fn_name: str, lang: str = "rust") -> list[str]:
    """Extract all full balanced-brace definitions of `fn_name` in Rust or C/ObjC source."""
    bodies: list[str] = []
    masked = _mask_non_code(src, lang)
    if lang == "rust":
        hdr = re.compile(
            rf"(?m)^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?"
            rf"(?:unsafe\s+)?(?:extern\s+(?:\"[^\"]*\"\s+)?)?fn\s+{re.escape(fn_name)}\b"
        )
        for m in hdr.finditer(masked):
            body = _extract_fn_body_from_match(src, m.start(), m.end(), "rust")
            if body is not None:
                bodies.append(body)
        return bodies

    # C / ObjC: method `-(ret)fn_name` or C function `... fn_name(`
    hdr = re.compile(
        rf"(?m)^[ \t]*(?:[-+]\s*\([^)]+\)\s*{re.escape(fn_name)}\b|[^\n/\"]*?\b{re.escape(fn_name)}\s*\()"
    )
    ctrl_re = re.compile(r"^[ \t]*(?:if|while|for|switch|else|return|case)\b")
    for m in hdr.finditer(masked):
        line_text = m.group(0)
        stripped = line_text.lstrip()
        if stripped.startswith(("//", "*", "/*")):
            continue
        if not stripped.startswith(("-", "+")):
            prefix = line_text[: line_text.rfind(fn_name)]
            if ctrl_re.match(prefix) or "(" in prefix or "=" in prefix or ";" in prefix:
                continue
            scan_from = m.end() - 1
        else:
            scan_from = m.end()
        body = _extract_fn_body_from_match(src, m.start(), scan_from, lang)
        if body is not None:
            bodies.append(body)
    return bodies


def extract_fn_body(src: str, fn_name: str, lang: str = "rust") -> str | None:
    """Return the first balanced-brace definition of `fn_name`, or `None` if absent."""
    bodies = extract_all_fn_bodies(src, fn_name, lang=lang)
    return bodies[0] if bodies else None


def extract_rust_fns_matching(src: str, fn_name_regex: str) -> list[tuple[str, str]]:
    """Extract `(fn_name, full_balanced_body)` for every Rust `fn` whose name matches `fn_name_regex`."""
    masked = _mask_non_code(src, "rust")
    hdr = re.compile(
        rf"(?m)^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?"
        rf"(?:unsafe\s+)?(?:extern\s+(?:\"[^\"]*\"\s+)?)?fn\s+({fn_name_regex})\b"
    )
    out: list[tuple[str, str]] = []
    for m in hdr.finditer(masked):
        body = _extract_fn_body_from_match(src, m.start(), m.end(), "rust")
        if body is not None:
            out.append((m.group(1), body))
    return out


def extract_rust_enclosing_fns(src: str, needle: str) -> list[str]:
    """Extract every Rust `fn` balanced body in `src` that contains `needle`."""
    return [
        body
        for _, body in extract_rust_fns_matching(src, r"[A-Za-z_][A-Za-z0-9_]*")
        if needle in body
    ]


def extract_rust_let_stmt(src: str, pattern: str) -> str | None:
    """Extract a full balanced Rust `let ...;` statement starting at regex `pattern` (ignoring comments/strings)."""
    masked = _mask_non_code(src, "rust")
    m = re.search(pattern, masked)
    if not m:
        return None
    n = len(src)
    j = m.start()
    brace = paren = bracket = 0
    while j < n:
        skipped = _skip_string_or_comment(src, j, "rust")
        if skipped is not None:
            j = skipped
            continue
        ch = src[j]
        if ch == "{":
            brace += 1
        elif ch == "}":
            brace = max(0, brace - 1)
        elif ch == "(":
            paren += 1
        elif ch == ")":
            paren = max(0, paren - 1)
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            bracket = max(0, bracket - 1)
        elif ch == ";" and brace == 0 and paren == 0 and bracket == 0:
            return src[m.start() : j + 1]
        j += 1
    return None


def strip_script_tags(s: str) -> str:
    return re.sub(r"</?script[^>]*>", "\n", s, flags=re.I).strip()


def _decode_rust_str_literal(lit: str) -> str | None:
    """Decode a Rust raw string (`r#*"..."#*`), double-quoted string (`"..."`), or char (`'...'`)."""
    s = lit.strip()
    if not s:
        return None
    if s.startswith("r"):
        j = 1
        while j < len(s) and s[j] == "#":
            j += 1
        hashes = j - 1
        if j < len(s) and s[j] == '"':
            closing = '"' + ("#" * hashes)
            if s.endswith(closing) and len(s) >= j + 1 + len(closing):
                return s[j + 1 : -len(closing)]
        return None
    if (s.startswith('"') and s.endswith('"')) or (s.startswith("'") and s.endswith("'")):
        inner = s[1:-1]
        out: list[str] = []
        i = 0
        while i < len(inner):
            if inner[i] == "\\" and i + 1 < len(inner):
                nxt = inner[i + 1]
                esc_map = {"n": "\n", "r": "\r", "t": "\t", "\\": "\\", '"': '"', "'": "'", "0": "\0"}
                if nxt in esc_map:
                    out.append(esc_map[nxt])
                    i += 2
                    continue
                if nxt == "u" and i + 2 < len(inner) and inner[i + 2] == "{":
                    end_b = inner.find("}", i + 3)
                    if end_b != -1:
                        try:
                            out.append(chr(int(inner[i + 3 : end_b], 16)))
                            i = end_b + 1
                            continue
                        except ValueError:
                            pass
                if nxt == "x" and i + 3 < len(inner):
                    try:
                        out.append(chr(int(inner[i + 2 : i + 4], 16)))
                        i += 4
                        continue
                    except ValueError:
                        pass
                out.append(nxt)
                i += 2
            else:
                out.append(inner[i])
                i += 1
        return "".join(out)
    return None


def _split_rust_args(arg_str: str) -> list[str]:
    """Split a top-level comma-separated Rust argument list respecting strings/comments/nesting."""
    parts: list[str] = []
    cur_start = 0
    j = 0
    n = len(arg_str)
    paren = bracket = brace = 0
    while j < n:
        skipped = _skip_string_or_comment(arg_str, j, "rust")
        if skipped is not None:
            j = skipped
            continue
        ch = arg_str[j]
        if ch == "(":
            paren += 1
        elif ch == ")":
            paren = max(0, paren - 1)
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            bracket = max(0, bracket - 1)
        elif ch == "{":
            brace += 1
        elif ch == "}":
            brace = max(0, brace - 1)
        elif ch == "," and paren == 0 and bracket == 0 and brace == 0:
            tok = arg_str[cur_start:j].strip()
            if tok:
                parts.append(tok)
            cur_start = j + 1
        j += 1
    tail = arg_str[cur_start:].strip()
    if tail:
        parts.append(tail)
    return parts


def _parse_rust_str_expr(expr: str, file_path: Path) -> tuple[str, Any] | None:
    """Parse a Rust `&str` const RHS (`literal`, `include_str!`, `concat!`, or const ident)."""
    s = expr.strip()
    if not s:
        return None
    # Strip leading comments
    while s.startswith(("//", "/*")):
        nxt = _skip_string_or_comment(s, 0, "rust")
        if nxt is None:
            break
        s = s[nxt:].lstrip()
    if not s:
        return None
    dec = _decode_rust_str_literal(s)
    if dec is not None:
        return ("lit", dec)
    m_inc = re.match(r'^include_str!\s*\(\s*("(?:\\.|[^"\\])*")\s*\)$', s, re.S)
    if m_inc:
        rel = _decode_rust_str_literal(m_inc.group(1))
        if rel is not None:
            target = (file_path.parent / rel).resolve()
            if target.is_file():
                return ("lit", target.read_text(encoding="utf-8"))
        return None
    m_cat = re.match(r"^concat!\s*\(([\s\S]*)\)$", s)
    if m_cat:
        items: list[tuple[str, Any]] = []
        for arg in _split_rust_args(m_cat.group(1)):
            parsed = _parse_rust_str_expr(arg, file_path)
            if parsed is not None:
                items.append(parsed)
        return ("concat", items)
    # Const identifier (possibly module-qualified like `super::webgl_governor_glsl_js::WEBGL_GOVERNOR_GLSL_JS`)
    if re.match(r"^[A-Za-z_][A-Za-z0-9_:]*$", s):
        return ("ident", s.rsplit("::", 1)[-1])
    return None


def _extract_push_sequence(fn_body: str, file_path: Path, exclude_prefixes: tuple[str, ...] = ()) -> list[tuple[str, Any]]:
    """Extract ordered `.push_str(...)` and `.push(...)` fragment tokens from a Rust assembly function."""
    items: list[tuple[str, Any]] = []
    n = len(fn_body)
    j = 0
    while j < n:
        skipped = _skip_string_or_comment(fn_body, j, "rust")
        if skipped is not None:
            j = skipped
            continue
        if fn_body[j] == ".":
            m = re.match(r"\.(push_str|push)\s*\(", fn_body[j:])
            if m:
                arg_start = j + m.end()
                k = arg_start
                depth = 1
                while k < n and depth > 0:
                    sk = _skip_string_or_comment(fn_body, k, "rust")
                    if sk is not None:
                        k = sk
                        continue
                    if fn_body[k] == "(":
                        depth += 1
                    elif fn_body[k] == ")":
                        depth -= 1
                    k += 1
                if depth == 0:
                    arg = fn_body[arg_start : k - 1].strip()
                    parsed = _parse_rust_str_expr(arg, file_path)
                    if parsed is not None:
                        if parsed[0] == "ident" and exclude_prefixes and parsed[1].startswith(exclude_prefixes):
                            pass
                        else:
                            items.append(parsed)
                    j = k
                    continue
        j += 1
    return items


def extract_scenes_js_bundle(repo_root: Path = REPO_ROOT) -> dict[str, str]:
    """Extract real shim, governor, and bridge JS payloads from `crates/fabushi_harness/src/scenes/`.

    Recursively resolves Rust `const ...: &str` (`r#"..."#`, `include_str!`, `concat!`) and
    `OnceLock<String>` `.push_str(...)` assembly functions across nested submodules (H1 <= 800 lines),
    stripping `<script>` tags only after exact-order assembly.
    """
    scenes_dir = repo_root / "crates" / "fabushi_harness" / "src" / "scenes"
    rs_files: list[tuple[Path, str]] = []
    for p in sorted(scenes_dir.rglob("*.rs")):
        if p.name.endswith("_tests.rs") or p.name.startswith("tests"):
            continue
        rs_files.append((p, strip_rust_cfg_tests(p.read_text(encoding="utf-8"))))

    const_defs: dict[str, tuple[str, Any]] = {}
    const_hdr = re.compile(
        r"(?m)^[ \t]*(?:pub(?:\s*\([^)]*\))?\s+)?const\s+([A-Z0-9_]+)\s*:\s*&(?:'static\s+)?str\s*="
    )
    for p, src in rs_files:
        masked_src = _mask_non_code(src, "rust")
        for m in const_hdr.finditer(masked_src):
            name = m.group(1)
            j = m.end()
            n = len(src)
            paren = bracket = brace = 0
            while j < n:
                skipped = _skip_string_or_comment(src, j, "rust")
                if skipped is not None:
                    j = skipped
                    continue
                ch = src[j]
                if ch == "(":
                    paren += 1
                elif ch == ")":
                    paren = max(0, paren - 1)
                elif ch == "[":
                    bracket += 1
                elif ch == "]":
                    bracket = max(0, bracket - 1)
                elif ch == "{":
                    brace += 1
                elif ch == "}":
                    brace = max(0, brace - 1)
                elif ch == ";" and paren == 0 and bracket == 0 and brace == 0:
                    rhs = src[m.end() : j].strip()
                    parsed = _parse_rust_str_expr(rhs, p)
                    if parsed is not None:
                        const_defs[name] = parsed
                    break
                j += 1

    def expand_node(node: tuple[str, Any], seen: set[str]) -> str | None:
        kind, val = node
        if kind == "lit":
            return str(val)
        if kind == "ident":
            if val in seen or val not in const_defs:
                return None
            seen.add(val)
            res = expand_node(const_defs[val], seen)
            seen.remove(val)
            return res
        if kind == "concat":
            pieces: list[str] = []
            for child in val:
                c = expand_node(child, seen)
                if c is not None:
                    pieces.append(c)
            return "".join(pieces) if pieces else None
        return None

    def resolve_from_const(names: tuple[str, ...]) -> str:
        for name in names:
            if name in const_defs:
                expanded = expand_node(const_defs[name], {name})
                if expanded and len(expanded.strip()) >= 80:
                    return strip_script_tags(expanded)
        return ""

    def resolve_from_assembly_fn(
        fn_regex: str,
        exclude_fn_names: tuple[str, ...] = (),
        exclude_const_prefixes: tuple[str, ...] = (),
    ) -> str:
        for p, src in rs_files:
            for fn_name, body in extract_rust_fns_matching(src, fn_regex):
                if fn_name in exclude_fn_names:
                    continue
                seq = _extract_push_sequence(body, p, exclude_prefixes=exclude_const_prefixes)
                if not seq:
                    continue
                pieces: list[str] = []
                resolved_const = False
                for item in seq:
                    if item[0] == "ident":
                        c = expand_node(item, set())
                        if c is not None:
                            pieces.append(c)
                            resolved_const = True
                    else:
                        c = expand_node(item, set())
                        if c is not None:
                            pieces.append(c)
                if resolved_const and pieces:
                    joined = "".join(pieces)
                    if len(joined.strip()) >= 80:
                        return strip_script_tags(joined)
        return ""

    shim = resolve_from_const(("RUNTIME_PRELOAD_SHIM_BODY",)) or resolve_from_assembly_fn(
        r"(?:build_)?runtime_preload_shim(?:_body|_script)?",
        exclude_fn_names=("runtime_preload_shim_with_governor",),
        exclude_const_prefixes=("WEBGL_GOVERNOR",),
    )
    gov = resolve_from_const(("WEBGL_GOVERNOR_SCRIPT_BODY", "WEBGL_GOVERNOR_BODY")) or resolve_from_assembly_fn(
        r"(?:build_)?webgl_governor(?:_script)?(?:_body)?",
    )
    bridge = resolve_from_const(("SCENE_HOST_BRIDGE_BODY",)) or resolve_from_assembly_fn(
        r"(?:build_)?scene_host_bridge(?:_script)?(?:_body)?",
    )

    # Fallback only for any bucket that resolved empty: recursive rglob preferring mod.rs / primary file
    if not shim or not gov or not bridge:
        ordered = sorted(
            rs_files,
            key=lambda item: (
                0 if item[0].name in ("mod.rs", "tour_bridge_shim_js.rs", "webgl_governor_js.rs", "tour_bridge_js.rs") else 1,
                item[0].relative_to(scenes_dir).as_posix(),
            ),
        )
        buckets: dict[str, list[str]] = {"shim": [], "gov": [], "bridge": []}
        for p, src in ordered:
            rel_low = p.relative_to(scenes_dir).as_posix().lower()
            raws = [
                r
                for r in extract_rust_raw_strings(src)
                if len(r) >= 120 and ("function" in r or "const " in r or "window." in r)
            ]
            if not raws:
                continue
            if "gov" in rel_low or "glsl" in rel_low or "webgl" in rel_low or "drs" in rel_low:
                buckets["gov"].extend(raws)
            elif "shim" in rel_low:
                buckets["shim"].extend(raws)
            elif "bridge" in rel_low or "ready" in rel_low:
                buckets["bridge"].extend(raws)
        if not shim and buckets["shim"]:
            shim = strip_script_tags("\n".join(buckets["shim"]))
        if not gov and buckets["gov"]:
            gov = strip_script_tags("\n".join(buckets["gov"]))
        if not bridge and buckets["bridge"]:
            bridge = strip_script_tags("\n".join(buckets["bridge"]))

    return {"shim": shim, "gov": gov, "bridge": bridge}


REQUIRED_GATE6_PASS: tuple[str, ...] = (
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

_ALLOWED_LINUX_LEDGER_VIOLATIONS: tuple[re.Pattern[str], ...] = (
    re.compile(
        r"^Violation:\s+[A-Za-z0-9_-]+:\s+packaged_accepted artifact missing on disk:\s*'dist/GPUI Telegram\.app(?:/[^']*)?'$"
    ),
    re.compile(
        r"^Violation:\s+[A-Za-z0-9_-]+:\s+packaged_accepted=verified requires an existing packaged binary/app artifact$"
    ),
)

_ALLOWED_LINUX_GATE6_FAIL_PREFIXES: tuple[str, ...] = (
    "FAIL [Gate 6.7 - Capability Coverage]:",
    "FAIL [Gate 6]: One or more Gate 6 assertions failed!",
)


def expected_linux_dist_ledger_violations(repo_root: Path = REPO_ROOT) -> int:
    """Count exact Linux-expected `dist/GPUI Telegram.app` Gate 6.7 violations from capability-coverage.json.

    Mirrors `scripts/verify_ledger_closure.py::validate_capability_coverage()`: for each
    capability with `packaged_accepted.status == "verified"` and all prior stages verified,
    counts each missing `dist/GPUI Telegram.app` artifact path plus 1 if no packaged binary/app
    artifact exists on disk (96 on Linux without `dist/GPUI Telegram.app`, 0 when packaged).
    """
    cov_path = repo_root / "docs" / "verification" / "fusion-20261108" / "capability-coverage.json"
    if not cov_path.is_file():
        return 0
    cov = json.loads(cov_path.read_text(encoding="utf-8"))
    count = 0
    for cap in cov.get("capabilities", []):
        if not isinstance(cap, dict):
            continue
        es = cap.get("evidence_stages") or {}
        pa = es.get("packaged_accepted") or {}
        if pa.get("status") != "verified":
            continue
        prior_ok = all(
            (es.get(st) or {}).get("status") == "verified"
            for st in ("file_mapped", "entrypoint_reachable", "behavior_tested", "ui_evidence_captured")
        )
        pa_artifacts = pa.get("artifacts") or []
        if not prior_ok or not pa_artifacts:
            continue
        has_packaged_bin = False
        missing_dist = 0
        for art in pa_artifacts:
            if not isinstance(art, str) or not art.strip():
                continue
            full_art = repo_root / art
            if not full_art.exists():
                if art == "dist/GPUI Telegram.app" or art.startswith("dist/GPUI Telegram.app/"):
                    missing_dist += 1
                continue
            if art.endswith("gpui_telegram_desktop") or art.endswith(".app") or art.startswith("dist/"):
                if (full_art.is_file() and full_art.stat().st_size > 0) or full_art.is_dir():
                    has_packaged_bin = True
        if missing_dist > 0:
            count += missing_dist
            if not has_packaged_bin:
                count += 1
    return count


def parse_ledger_closure_output(
    rc: int,
    out: str,
    err: str,
    *,
    expected_linux_dist_violations: int | None = None,
) -> tuple[bool, str]:
    """Strictly parse `verify_ledger_closure.py --ci-without-upstream --skip-cargo` output.

    On macOS with packaged `dist/GPUI Telegram.app`, `rc == 0` passes immediately.
    On Linux devboxes, `rc != 0` is accepted ONLY when:
    - Zero Gate 1–5 FAIL lines and zero `VETO:` lines appear,
    - All 9 Gate 6.1–6.6 summary lines explicitly report `[PASS]`,
    - Every `FAIL [` line is exclusively the Gate 6.7 / Gate 6 wrapper,
    - Every printed `Violation:` line matches one of the two verbatim Linux `dist/GPUI Telegram.app`
      `packaged_accepted` artifact-absence templates, AND
    - The total reported Gate 6.7 violation count matches `expected_linux_dist_violations` (or
      equals `len(violations)` when `expected_linux_dist_violations is None`), preventing any
      hidden `CAP-01..06` / `TCG-*` / `stage_summary` defect behind `verify_ledger_closure.py`'s
      `[:10]` printout truncation.
    """
    if rc == 0:
        return True, "verify_ledger_closure.py exited 0 (all gates PASS)"

    combined = out + "\n" + err

    gate15_fail = re.search(r"^FAIL \[Gate [1-5]\b.*$", combined, re.M)
    if gate15_fail:
        return False, f"Gate 1-5 failure detected: {gate15_fail.group(0)}"

    veto = re.search(r"^\s*VETO:.*$", combined, re.M)
    if veto:
        return False, f"Ledger VETO detected: {veto.group(0).strip()}"

    missing_pass = [marker for marker in REQUIRED_GATE6_PASS if marker not in combined]
    if missing_pass:
        return False, f"Missing required Gate 6.1-6.6 [PASS] line(s): {missing_pass[:4]}"

    unexpected_fails = [
        ln.strip()
        for ln in combined.splitlines()
        if "FAIL [" in ln
        and not any(ln.strip().startswith(pfx) for pfx in _ALLOWED_LINUX_GATE6_FAIL_PREFIXES)
    ]
    if unexpected_fails:
        return False, f"Unexpected FAIL line(s): {unexpected_fails[:4]}"

    m_hdr = re.search(
        r"^FAIL \[Gate 6\.7 - Capability Coverage\]:\s*(\d+)\s+stage invariant violation\(s\)!$",
        combined,
        re.M,
    )
    if not m_hdr:
        return False, "Missing Gate 6.7 stage invariant violation count header"
    reported_count = int(m_hdr.group(1))

    m_sum = re.search(
        r"^\s*\[FAIL\]\s+Gate 6\.7 \(Capability Coverage\):\s*(\d+)\s+violations\b",
        combined,
        re.M,
    )
    if m_sum and int(m_sum.group(1)) != reported_count:
        return (
            False,
            f"Gate 6.7 violation count mismatch between header ({reported_count}) "
            f"and summary ({int(m_sum.group(1))})",
        )

    violations = [
        ln.strip()
        for ln in combined.splitlines()
        if ln.strip().startswith("Violation:")
    ]
    if not violations:
        return False, "Non-zero exit without recognizable Linux dist/GPUI Telegram.app Gate 6.7 violation lines"
    if not any("dist/GPUI Telegram.app" in v for v in violations):
        return False, f"Non-zero exit lacks dist/GPUI Telegram.app artifact violation: {violations[:3]}"

    disallowed = [
        v for v in violations if not any(pat.match(v) for pat in _ALLOWED_LINUX_LEDGER_VIOLATIONS)
    ]
    if disallowed:
        return False, f"Real Gate 6.7 violation(s) detected: {disallowed[:5]}"

    if expected_linux_dist_violations is not None:
        if expected_linux_dist_violations <= 0:
            return (
                False,
                f"Gate 6.7 reported {reported_count} violation(s) when expected_linux_dist_violations={expected_linux_dist_violations}",
            )
        if reported_count != expected_linux_dist_violations:
            return (
                False,
                f"Gate 6.7 reported {reported_count} violation(s) != expected Linux dist-only "
                f"{expected_linux_dist_violations} (hidden CAP/TCG/stage_summary violation behind [:10] truncation)",
            )
        if len(violations) > reported_count:
            return (
                False,
                f"Gate 6.7 printed {len(violations)} violation lines > reported {reported_count}",
            )
    else:
        if reported_count != len(violations):
            return (
                False,
                f"Gate 6.7 reported {reported_count} violation(s) but only {len(violations)} printed "
                f"(fail-closed against [:10] truncation without expected_linux_dist_violations)",
            )

    return (
        True,
        f"Gates 1-6.6 all [PASS]; {reported_count} Linux-expected dist/GPUI Telegram.app "
        f"packaged_accepted notices only (printed {len(violations)})",
    )


def parse_git_numstat_append_only(numstat_output: str) -> tuple[bool, int, int]:
    """Parse `git diff --numstat` output and verify strictly 0 deletions."""
    total_added = 0
    total_deleted = 0
    for line in numstat_output.splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        a_str, d_str = parts[0], parts[1]
        if a_str == "-" or d_str == "-":
            return False, total_added, -1
        total_added += int(a_str)
        total_deleted += int(d_str)
    return (total_deleted == 0), total_added, total_deleted


def check_git_append_only(
    rel_paths: tuple[str, ...], repo_root: Path = REPO_ROOT, base_ref: str = "origin/main"
) -> tuple[bool, str]:
    proc = subprocess.run(
        ["git", "diff", "--numstat", base_ref, "--", *rel_paths],
        cwd=repo_root,
        capture_output=True,
        text=True,
        timeout=30,
    )
    if proc.returncode != 0:
        return False, f"git diff failed: {proc.stderr.strip()}"
    ok, added, deleted = parse_git_numstat_append_only(proc.stdout)
    if not ok:
        return False, f"append-only violation on {rel_paths}: +{added} / -{deleted} vs {base_ref}"
    return True, f"append-only OK (+{added} / -0 vs {base_ref})"


def check_h1_r1_dir(
    root_dir: Path,
    max_lines: int = 800,
    check_simulate: bool = True,
) -> list[str]:
    """Verify H1 (<= max_lines), R1 (no #![allow(dead_code|unused)]), and H2 (no prod simulate_*)."""
    violations: list[str] = []
    re_allow = re.compile(r"^\s*#!\[allow\s*\([^)]*\b(?:dead_code|unused)\b", re.M)
    re_sim = re.compile(r"\b(?:fn|pub\s+fn|let|const|static)\s+simulate_[A-Za-z0-9_]+\b")
    for p in sorted(root_dir.rglob("*.rs")):
        text = p.read_text(encoding="utf-8")
        line_count = len(text.splitlines())
        if line_count > max_lines:
            violations.append(f"H1 line limit exceeded: {p} has {line_count} lines > {max_lines}")
        if re_allow.search(text):
            violations.append(f"R1 forbidden #![allow(dead_code|unused)] in {p}")
        if check_simulate and not p.name.endswith("_tests.rs") and "/tests/" not in p.as_posix():
            prod_text = text.split("#[cfg(test)]", 1)[0]
            m = re_sim.search(prod_text)
            if m:
                violations.append(f"H2 production simulate_* symbol `{m.group(0)}` in {p}")
    return violations


def check_objc_arc_selectors(objc_src: str) -> list[str]:
    """Audit ObjC source for ARC family selector mistakes and banned MetalFX hard links."""
    issues: list[str] = []
    if "MetalFX" in objc_src or "MTLFX" in objc_src:
        issues.append("Forbidden MetalFX hard link detected in ObjC source")
    # Check custom ObjC instance/class methods starting with alloc/new/copy/mutableCopy returning void/BOOL
    for m in re.finditer(
        r"^[-+]\s*\(\s*(void|BOOL|int|int32_t|uint64_t)\s*\)\s*(alloc|new|copy|mutableCopy)[A-Z]\w*",
        objc_src,
        re.M,
    ):
        issues.append(f"ARC selector family collision: `{m.group(0)}`")
    return issues


def verify_raw_pkzip_non_zip64(raw: bytes, label: str) -> None:
    """Reject ZIP64 and Trojan-Zip headers in .fapp archives."""
    if b"PK\x06\x06" in raw or b"PK\x06\x07" in raw:
        raise ValueError(f"{label}: ZIP64 EOCD signature found")
    eocd = raw.rfind(b"PK\x05\x06")
    if eocd < 0 or eocd + 22 > len(raw):
        raise ValueError(f"{label}: missing PKZIP EOCD")
    _, _, _, _, total_entries, cd_size, cd_off, _ = struct.unpack_from("<IHHHHIIH", raw, eocd)
    if total_entries == 0xFFFF or cd_size == 0xFFFFFFFF or cd_off == 0xFFFFFFFF:
        raise ValueError(f"{label}: ZIP64 sentinel values in EOCD")
    pos = cd_off
    end = cd_off + cd_size
    if end > len(raw):
        raise ValueError(f"{label}: central directory exceeds archive bounds")
    seen = 0
    while pos < end:
        if raw[pos : pos + 4] != b"PK\x01\x02":
            raise ValueError(f"{label}: bad central directory signature at {pos}")
        vals = struct.unpack_from("<IHHHHHHIIIHHHHHII", raw, pos)
        comp_sz, uncomp_sz, name_len, extra_len, comment_len = vals[8], vals[9], vals[10], vals[11], vals[12]
        if comp_sz == 0xFFFFFFFF or uncomp_sz == 0xFFFFFFFF:
            raise ValueError(f"{label}: ZIP64 entry size sentinel")
        pos += 46 + name_len + extra_len + comment_len
        seen += 1
    if seen != total_entries:
        raise ValueError(f"{label}: central directory entry count mismatch ({seen} != {total_entries})")


def verify_single_fapp(
    fapp_path: Path,
    expected_pub_hex: str,
    expected_sha256: str | None = None,
    run_node_check: bool = False,
) -> dict[str, Any]:
    """Cryptographically and structurally verify one `.fapp` archive."""
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    from PIL import Image

    raw = fapp_path.read_bytes()
    actual_sha = sha256_bytes(raw)
    if expected_sha256 is not None and actual_sha != expected_sha256:
        raise ValueError(
            f"{fapp_path.name}: archive SHA-256 mismatch (expected {expected_sha256}, got {actual_sha})"
        )
    if len(raw) > 64 * 1024 * 1024:
        raise ValueError(f"{fapp_path.name}: compressed size > 64 MiB")
    verify_raw_pkzip_non_zip64(raw, fapp_path.name)

    files: dict[str, bytes] = {}
    total_uncomp = 0
    with zipfile.ZipFile(io.BytesIO(raw), "r") as zf:
        for info in zf.infolist():
            name = info.filename
            if name in files:
                raise ValueError(f"{fapp_path.name}: duplicate ZIP entry {name!r}")
            if name.startswith("/") or "\\" in name or ".." in name.split("/") or "\x00" in name:
                raise ValueError(f"{fapp_path.name}: unsafe entry path {name!r}")
            if ((info.external_attr >> 16) & 0o170000) == 0o120000:
                raise ValueError(f"{fapp_path.name}: symlink entry rejected {name!r}")
            data = zf.read(info)
            total_uncomp += len(data)
            if len(data) > 32 * 1024 * 1024 or total_uncomp > 128 * 1024 * 1024:
                raise ValueError(f"{fapp_path.name}: archive size limit exceeded")
            if len(data) > 1024 * 1024:
                ratio = (len(data) + max(1, info.compress_size) - 1) // max(1, info.compress_size)
                if ratio > 100:
                    raise ValueError(f"{fapp_path.name}: zip bomb ratio {ratio}:1 on {name}")
            files[name] = data

    for req in ("manifest.json", "integrity.sha256", "signature.ed25519"):
        if req not in files:
            raise ValueError(f"{fapp_path.name}: missing {req}")

    manifest = json.loads(files["manifest.json"].decode("utf-8"))
    if manifest.get("schema") != "fabushi.app/v1":
        raise ValueError(f"{fapp_path.name}: invalid schema {manifest.get('schema')!r}")
    if manifest.get("category") not in CANONICAL_CATEGORIES:
        raise ValueError(f"{fapp_path.name}: invalid category {manifest.get('category')!r}")
    web_index = (manifest.get("entry") or {}).get("webIndex")
    if not web_index or web_index not in files:
        raise ValueError(f"{fapp_path.name}: missing webIndex {web_index!r}")

    cover_asset = (manifest.get("interactive") or {}).get("coverAsset")
    if not cover_asset or cover_asset not in files:
        raise ValueError(f"{fapp_path.name}: missing coverAsset {cover_asset!r}")
    with Image.open(io.BytesIO(files[cover_asset])) as im:
        im.verify()

    # integrity.sha256 verification
    declared: dict[str, str] = {}
    for line in files["integrity.sha256"].decode("utf-8").splitlines():
        if not line.strip():
            continue
        digest_hex, rel = line.split("  ", 1)
        if rel in declared:
            raise ValueError(f"{fapp_path.name}: duplicate integrity.sha256 entry {rel!r}")
        declared[rel] = digest_hex
    expected_keys = {k for k in files if k not in ("integrity.sha256", "signature.ed25519")}
    if set(declared.keys()) != expected_keys:
        raise ValueError(f"{fapp_path.name}: integrity.sha256 file set mismatch")
    for k, digest_hex in declared.items():
        if sha256_bytes(files[k]) != digest_hex:
            raise ValueError(f"{fapp_path.name}: file SHA-256 mismatch on {k}")

    # Ed25519 signature verification
    sig_env = json.loads(files["signature.ed25519"].decode("utf-8"))
    if (
        sig_env.get("algorithm") != "ed25519"
        or sig_env.get("keyId") != SIGNING_KEY_ID
        or sig_env.get("signedTarget") != "integrity.sha256"
        or sig_env.get("publicKey") != expected_pub_hex
    ):
        raise ValueError(f"{fapp_path.name}: invalid Ed25519 signature envelope")
    vk = Ed25519PublicKey.from_public_bytes(bytes.fromhex(expected_pub_hex))
    vk.verify(bytes.fromhex(sig_env["signature"]), files["integrity.sha256"])

    # Static SAST & fleet perf metrics
    code_texts: dict[str, str] = {}
    for rel, data in files.items():
        if rel.endswith((".html", ".htm", ".js", ".mjs", ".css")):
            txt = data.decode("utf-8")
            low = txt.lower()
            for sc in FORBIDDEN_SCHEMES:
                if sc in low:
                    raise ValueError(f"{fapp_path.name}: forbidden scheme {sc} in {rel}")
            for cp in BIDI_CODEPOINTS:
                if chr(cp) in txt:
                    raise ValueError(f"{fapp_path.name}: BiDi char U+{cp:04X} in {rel}")
            if "cdn.jsdelivr.net" in low or "unpkg.com" in low or "fonts.googleapis.com" in low:
                raise ValueError(f"{fapp_path.name}: external CDN URL in {rel}")
            if RE_HARDCODED_PDB.search(txt):
                raise ValueError(f"{fapp_path.name}: hardcoded preserveDrawingBuffer:true in {rel}")
            if rel.endswith((".html", ".htm", ".js", ".mjs")):
                code_texts[rel] = txt

    combined_code = "\n".join(code_texts.values())
    index_html = code_texts.get(web_index, "")
    has_dpr_ref = "devicePixelRatio" in combined_code
    hardcoded_dpr1 = bool(re.search(r"setPixelRatio\s*\(\s*1\s*\)", combined_code))
    sync_compiles = len(re.findall(r"\.compile\s*\(", combined_code))
    inline_three_bytes = 0
    if "THREE.WebGLRenderer" in index_html or "REVISION='1" in index_html or 'REVISION="1' in index_html:
        if len(index_html) > 600_000 and "/vendor/three@" not in index_html:
            inline_three_bytes = len(index_html)

    if run_node_check:
        _node_check_fapp_scripts(fapp_path.name, code_texts)

    return {
        "file": fapp_path.name,
        "id": manifest.get("id"),
        "sha256": actual_sha,
        "size_bytes": len(raw),
        "file_count": len(files),
        "web_index": web_index,
        "index_bytes": len(index_html.encode("utf-8")),
        "code_bytes": len(combined_code.encode("utf-8")),
        "has_dpr_ref": has_dpr_ref,
        "hardcoded_dpr1": hardcoded_dpr1,
        "sync_compiles": sync_compiles,
        "inline_three_bytes": inline_three_bytes,
        "uses_vendor_three": "/vendor/three@" in combined_code,
        "cover_asset": cover_asset,
        "code_texts": code_texts,
        "manifest": manifest,
    }


def _node_check_fapp_scripts(fapp_name: str, code_texts: dict[str, str]) -> None:
    re_script = re.compile(r"<script([^>]*)>([\s\S]*?)</script>", re.I)
    re_type = re.compile(r'\btype\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s>]+))', re.I)
    re_src = re.compile(r'\bsrc\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s>]+))', re.I)
    units: list[tuple[str, str, str]] = []
    for rel, txt in code_texts.items():
        if rel.endswith((".html", ".htm")):
            for idx, m in enumerate(re_script.finditer(txt)):
                attrs, body = m.group(1), m.group(2)
                tm = re_type.search(attrs)
                st = (tm.group(1) or tm.group(2) or tm.group(3) or "").strip().lower() if tm else ""
                if st in ("importmap", "application/json", "application/ld+json"):
                    json.loads(body)
                    continue
                if st in ("application/octet-stream", "text/plain") or "shader" in st or "glsl" in st:
                    continue
                if re_src.search(attrs) and not body.strip():
                    continue
                if not body.strip():
                    continue
                units.append((f"{fapp_name}:{rel}#{idx}", ".mjs" if st == "module" else ".cjs", body))
        elif rel.endswith(".mjs"):
            units.append((f"{fapp_name}:{rel}", ".mjs", txt))
        elif rel.endswith(".js"):
            is_esm = bool(re.search(r"^\s*(?:import|export)\b", txt, re.M))
            units.append((f"{fapp_name}:{rel}", ".mjs" if is_esm else ".cjs", txt))

    with tempfile.TemporaryDirectory(prefix="sp_e2e_nodecheck_") as td:
        for idx, (label, ext, body) in enumerate(units):
            fp = Path(td) / f"u_{idx}{ext}"
            fp.write_text(body, encoding="utf-8")
            proc = subprocess.run(["node", "--check", str(fp)], capture_output=True, text=True)
            if proc.returncode != 0:
                raise ValueError(f"node --check failed on {label}: {proc.stderr.strip()}")


def get_fleet_summary(ctx: RunContext, verify_node: bool = False) -> dict[str, Any]:
    """Memoized cryptographic & performance audit across all 106 `.fapp` bundles."""
    cache_key = f"fleet_summary:{verify_node}"
    if cache_key in ctx.cache:
        return ctx.cache[cache_key]
    cat = json.loads((ctx.repo_root / "assets" / "market_plugins" / "catalog.json").read_text("utf-8"))
    pub_hex = cat["signingPublicKeyHex"]
    plugins_dir = ctx.repo_root / "assets" / "market_plugins"
    by_slug: dict[str, dict[str, Any]] = {}
    errors: list[str] = []
    for pkg in cat.get("packages", []):
        fn = pkg["file"]
        slug = pkg["slug"]
        fp = plugins_dir / fn
        try:
            info = verify_single_fapp(
                fp,
                expected_pub_hex=pub_hex,
                expected_sha256=pkg["sha256"],
                run_node_check=verify_node,
            )
            if info["size_bytes"] != pkg["sizeBytes"]:
                errors.append(f"{fn}: sizeBytes mismatch ({info['size_bytes']} != {pkg['sizeBytes']})")
            info["slug"] = slug
            info["catalog_entry"] = pkg
            by_slug[slug] = info
        except Exception as exc:
            errors.append(f"{fn}: {exc}")
    res = {
        "catalog": cat,
        "package_count": len(cat.get("packages", [])),
        "by_slug": by_slug,
        "errors": errors,
    }
    ctx.cache[cache_key] = res
    return res


def run_cargo_serialized(
    ctx: RunContext,
    cargo_args: list[str],
    timeout: int = 600,
) -> tuple[int, str, str]:
    """Run Cargo strictly serialized via `/tmp/cargo_build.lock` with `CARGO_BUILD_JOBS=2 --offline`."""
    if ctx.no_cargo:
        raise AssertionFailure("Cargo execution requested while --no-cargo is active")
    cache_key = "cargo:" + " ".join(cargo_args)
    if cache_key in ctx.cache:
        return ctx.cache[cache_key]
    cmd = [
        "flock",
        "/tmp/cargo_build.lock",
        "env",
        "CARGO_BUILD_JOBS=2",
        "cargo",
        *cargo_args,
    ]
    proc = subprocess.run(
        cmd,
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    out = (proc.returncode, proc.stdout, proc.stderr)
    ctx.cache[cache_key] = out
    return out


def run_python_script(
    ctx: RunContext,
    script_rel: str,
    args: list[str] | None = None,
    timeout: int = 300,
) -> tuple[int, str, str]:
    args = args or []
    cache_key = f"py:{script_rel}:{' '.join(args)}"
    if cache_key in ctx.cache:
        return ctx.cache[cache_key]
    proc = subprocess.run(
        ["python3", str(ctx.repo_root / script_rel), *args],
        cwd=ctx.repo_root,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    res = (proc.returncode, proc.stdout, proc.stderr)
    ctx.cache[cache_key] = res
    return res
