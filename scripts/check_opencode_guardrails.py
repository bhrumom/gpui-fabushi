#!/usr/bin/env python3
"""
OpenCode-Rune Architectural Guardrails (`OC-F36`)

Fast (<5s), zero-external-dependency Python 3 gate enforcing 6 invariants:
  1. Zero `#![allow(dead_code)]` / `#![allow(unused)]` across `crates/*/src/**/*.rs`
  2. `#![forbid(unsafe_code)]` on pure-Rust crates (`opencode_core`, and
     `fabushi_subscription` once created in OC-M2)
  3. Zero billing/auth bypass & P0 stability regressions in server & desktop shell
  4. Zero-Telegram runtime purity across `crates/*/src/**/*.rs`
  5. Exported desktop `pub const` layout contracts intact (exact path + value)
  6. File-size ratchet (`<= 800` lines) on `opencode_core` (and
     `fabushi_subscription` once created)

Usage:
  python3 scripts/check_opencode_guardrails.py              # Run live repo checks
  python3 scripts/check_opencode_guardrails.py --self-test  # Run in-memory unit checks
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import re
import sys
import tempfile
import time
from pathlib import Path


# ---------------------------------------------------------------------------
# Rust Lexing, Comment/String Masking & `#[cfg(test)]` Stripping
# ---------------------------------------------------------------------------

_RUST_LEX_RE = re.compile(
    r"""
    (?P<line_comment>//[^\n]*)
    | (?P<block_open>/\*)
    | (?P<raw_str>(?<![A-Za-z0-9_])(?:b|c)?r(?P<raw_hashes>\#*)")
    | (?P<norm_str>(?<![A-Za-z0-9_])(?:b|c)?"(?:\\.|[^"\\])*")
    | (?P<char_lit>(?<![A-Za-z0-9_])b?'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f_]+\}|.)|[^'\\\n])')
    """,
    re.VERBOSE | re.DOTALL,
)
_BLOCK_COMMENT_DELIM_RE = re.compile(r"/\*|\*/")
_CFG_TEST_INNER_RE = re.compile(
    r"#!\s*\[\s*cfg\s*\(\s*(?:test|all\s*\([^)]*\btest\b[^)]*\))\s*\)\s*\]"
)
_CFG_TEST_OUTER_RE = re.compile(
    r"#\s*\[\s*cfg\s*\(\s*(?:test|all\s*\([^)]*\btest\b[^)]*\))\s*\)\s*\]"
)


def _blank_preserve_newlines(segment: str) -> str:
    """Replace every non-newline character with a space, preserving exact line numbers."""
    if "\n" not in segment:
        return " " * len(segment)
    return "\n".join(" " * len(part) for part in segment.split("\n"))


def lex_rust_masks(code: str) -> tuple[str, str]:
    """Return `(no_comments, masked)` with identical length and line numbers as `code`.

    - `no_comments`: `//` line comments and arbitrarily nested `/* */` block comments
      replaced with spaces (newlines preserved); string & char literals preserved.
    - `masked`: comments AND interiors of string/char/raw-string literals replaced with
      spaces (newlines preserved), safe for attribute & brace matching.
    """
    no_comments_parts: list[str] = []
    masked_parts: list[str] = []
    n = len(code)
    pos = 0

    while pos < n:
        m = _RUST_LEX_RE.search(code, pos)
        if m is None:
            tail = code[pos:]
            no_comments_parts.append(tail)
            masked_parts.append(tail)
            break

        if m.start() > pos:
            chunk = code[pos : m.start()]
            no_comments_parts.append(chunk)
            masked_parts.append(chunk)

        kind = m.lastgroup
        if kind == "line_comment":
            blank = " " * (m.end() - m.start())
            no_comments_parts.append(blank)
            masked_parts.append(blank)
            pos = m.end()
        elif kind == "block_open":
            depth = 1
            scan = m.end()
            while depth > 0:
                bm = _BLOCK_COMMENT_DELIM_RE.search(code, scan)
                if bm is None:
                    scan = n
                    break
                if bm.group(0) == "/*":
                    depth += 1
                else:
                    depth -= 1
                scan = bm.end()
            blank = _blank_preserve_newlines(code[m.start() : scan])
            no_comments_parts.append(blank)
            masked_parts.append(blank)
            pos = scan
        elif kind == "raw_str":
            hashes = m.group("raw_hashes")
            closing = '"' + hashes
            end_idx = code.find(closing, m.end())
            if end_idx == -1:
                full = code[m.start() :]
                no_comments_parts.append(full)
                masked_parts.append(
                    code[m.start() : m.end()]
                    + _blank_preserve_newlines(code[m.end() :])
                )
                pos = n
            else:
                end_pos = end_idx + len(closing)
                no_comments_parts.append(code[m.start() : end_pos])
                masked_parts.append(
                    code[m.start() : m.end()]
                    + _blank_preserve_newlines(code[m.end() : end_idx])
                    + code[end_idx:end_pos]
                )
                pos = end_pos
        elif kind == "norm_str":
            full = m.group(0)
            quote_idx = full.index('"')
            no_comments_parts.append(full)
            masked_parts.append(
                full[: quote_idx + 1]
                + _blank_preserve_newlines(full[quote_idx + 1 : -1])
                + '"'
            )
            pos = m.end()
        elif kind == "char_lit":
            full = m.group(0)
            quote_idx = full.index("'")
            no_comments_parts.append(full)
            masked_parts.append(
                full[: quote_idx + 1]
                + _blank_preserve_newlines(full[quote_idx + 1 : -1])
                + "'"
            )
            pos = m.end()
        else:
            no_comments_parts.append(m.group(0))
            masked_parts.append(m.group(0))
            pos = m.end()

    return "".join(no_comments_parts), "".join(masked_parts)


def strip_cfg_test_items(code: str) -> tuple[str, str]:
    """Return `(prod_no_comments, prod_masked)` with comments and `#[cfg(test)]` items blanked."""
    no_comments, masked = lex_rust_masks(code)
    if _CFG_TEST_INNER_RE.search(masked):
        blank = _blank_preserve_newlines(code)
        return blank, blank

    if "cfg" not in masked:
        return no_comments, masked

    nc_parts: list[str] = []
    mk_parts: list[str] = []
    n = len(masked)
    pos = 0

    while pos < n:
        m = _CFG_TEST_OUTER_RE.search(masked, pos)
        if m is None:
            nc_parts.append(no_comments[pos:])
            mk_parts.append(masked[pos:])
            break
        start = m.start()
        if start > pos:
            nc_parts.append(no_comments[pos:start])
            mk_parts.append(masked[pos:start])
        scan = m.end()
        paren_depth = 0
        bracket_depth = 0
        item_end = scan

        # Advance past chained attributes / signature to item `{ ... }` or `;`.
        while scan < n:
            ch = masked[scan]
            if ch == "(":
                paren_depth += 1
            elif ch == ")" and paren_depth > 0:
                paren_depth -= 1
            elif ch == "[":
                bracket_depth += 1
            elif ch == "]" and bracket_depth > 0:
                bracket_depth -= 1
            elif paren_depth == 0 and bracket_depth == 0:
                if ch == ";":
                    item_end = scan + 1
                    break
                if ch == "{":
                    brace_depth = 1
                    scan += 1
                    while scan < n and brace_depth > 0:
                        if masked[scan] == "{":
                            brace_depth += 1
                        elif masked[scan] == "}":
                            brace_depth -= 1
                        scan += 1
                    item_end = scan
                    break
            scan += 1
        else:
            item_end = n

        blank = _blank_preserve_newlines(masked[start:item_end])
        nc_parts.append(blank)
        mk_parts.append(blank)
        pos = item_end

    return "".join(nc_parts), "".join(mk_parts)


def line_number_at(text: str, offset: int) -> int:
    """Return 1-based line number for byte/char offset."""
    return text.count("\n", 0, offset) + 1


def extract_rust_fn(
    no_comments: str, masked: str, fn_name: str
) -> list[tuple[int, str, str]]:
    """Extract all `(line_no, params_text, body_text)` occurrences of `fn <fn_name>`."""
    pattern = re.compile(
        rf"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+{re.escape(fn_name)}\s*(?:<[^>]*>)?\s*\("
    )
    results: list[tuple[int, str, str]] = []
    n = len(masked)

    for m in pattern.finditer(masked):
        params_start = m.end()
        scan = params_start
        pdepth = 1
        while scan < n and pdepth > 0:
            if masked[scan] == "(":
                pdepth += 1
            elif masked[scan] == ")":
                pdepth -= 1
            scan += 1
        if pdepth != 0:
            continue
        params_end = scan - 1

        # Locate function body `{ ... }`
        b_paren = 0
        b_brack = 0
        body_open = -1
        while scan < n:
            ch = masked[scan]
            if ch == "(":
                b_paren += 1
            elif ch == ")" and b_paren > 0:
                b_paren -= 1
            elif ch == "[":
                b_brack += 1
            elif ch == "]" and b_brack > 0:
                b_brack -= 1
            elif b_paren == 0 and b_brack == 0:
                if ch == ";":
                    break
                if ch == "{":
                    body_open = scan
                    break
            scan += 1
        if body_open == -1:
            continue

        bdepth = 1
        scan = body_open + 1
        while scan < n and bdepth > 0:
            if masked[scan] == "{":
                bdepth += 1
            elif masked[scan] == "}":
                bdepth -= 1
            scan += 1
        body_end = scan - 1 if bdepth == 0 else n
        results.append(
            (
                line_number_at(masked, m.start()),
                no_comments[params_start:params_end],
                no_comments[body_open + 1 : body_end],
            )
        )
    return results


# ---------------------------------------------------------------------------
# Rule Constants & Result Model
# ---------------------------------------------------------------------------

_ALLOW_DEAD_CODE_OR_UNUSED_RE = re.compile(
    r"(?m)^\s*#!\[allow\([^]]*\b(?:dead_code|unused)\b[^]]*\)\]"
)
_FORBID_UNSAFE_RE = re.compile(r"(?m)^\s*#!\[forbid\(\s*unsafe_code\s*\)\]")

_TELEGRAM_STRICT_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("api.telegram.org", re.compile(r"api\.telegram\.org", re.IGNORECASE)),
    ("149.154.*", re.compile(r"149\.154\.")),
    ("91.108.*", re.compile(r"91\.108\.")),
    ("2001:b28:*", re.compile(r"2001:b28:", re.IGNORECASE)),
    ("2001:67c:*", re.compile(r"2001:67c:", re.IGNORECASE)),
    ("dns.telegram.org", re.compile(r"dns\.telegram\.org", re.IGNORECASE)),
    (
        "dc*-rtmp.telegram.org",
        re.compile(r"dc[^/\s\"']*-rtmp\.telegram\.org", re.IGNORECASE),
    ),
    (
        "cable.auth.telegram.org",
        re.compile(r"cable\.auth\.telegram\.org", re.IGNORECASE),
    ),
)
_TELEGRAM_CANDIDATE_TOKENS_BYTES: tuple[bytes, ...] = (
    b"telegram.org",
    b"149.154.",
    b"91.108.",
    b"2001:b28:",
    b"2001:67c:",
    b"https://t.me/",
)
_TELEGRAM_CANDIDATE_TOKENS_STR: tuple[str, ...] = (
    "telegram.org",
    "149.154.",
    "91.108.",
    "2001:b28:",
    "2001:67c:",
    "https://t.me/",
)
_HTTPS_TME_RE = re.compile(r"https://t\.me/", re.IGNORECASE)
_ALLOWED_TME_PARSER_CALL_RE = re.compile(
    r"\.\s*(?:starts_with|strip_prefix|trim_start_matches)\s*\(\s*\"https://t\.me/\"\s*\)"
)
_LOCAL_URL_HANDLERS_SUFFIX = "crates/gpui_telegram_core/src/core/local_url_handlers.rs"
_LOCAL_URL_HANDLERS_PREFIX_ELEM_RE = re.compile(r'^\s*"https://t\.me/"\s*,?\s*$')

DESKTOP_LAYOUT_CONTRACTS: tuple[tuple[str, str, str], ...] = (
    ("crates/gpui_telegram_desktop/src/views/nav_rail.rs", "NAV_RAIL_WIDTH", "52.0"),
    ("crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", "DEFAULT_WIDTH", "288.0"),
    ("crates/gpui_telegram_desktop/src/views/chat_sidebar.rs", "ROW_HEIGHT", "62.0"),
    (
        "crates/gpui_telegram_desktop/src/views/context_inspector.rs",
        "DRAWER_WIDTH",
        "320.0",
    ),
    (
        "crates/gpui_telegram_desktop/src/views/stage/history_element.rs",
        "MSG_MIN_WIDTH",
        "160.0",
    ),
    (
        "crates/gpui_telegram_desktop/src/views/stage/history_element.rs",
        "MSG_MAX_WIDTH",
        "430.0",
    ),
    (
        "crates/gpui_telegram_desktop/src/views/stage/cards/text_card.rs",
        "MSG_MIN_WIDTH",
        "160.0",
    ),
    (
        "crates/gpui_telegram_desktop/src/views/stage/cards/text_card.rs",
        "MSG_MAX_WIDTH",
        "430.0",
    ),
    (
        "crates/gpui_telegram_desktop/src/views/apple_sidebar.rs",
        "OPENBOT_PAGE_RAIL_WIDTH",
        "52.0",
    ),
)

MAX_NEW_CRATE_FILE_LINES = 800


@dataclasses.dataclass
class RuleResult:
    rule_id: str
    title: str
    passed: bool
    details: list[str]
    notes: list[str] = dataclasses.field(default_factory=list)
    violations: list[str] = dataclasses.field(default_factory=list)


def iter_workspace_crate_src_rs(repo_root: Path) -> list[Path]:
    """Return sorted list of all `crates/*/src/**/*.rs` files under `repo_root`."""
    crates_dir = repo_root / "crates"
    if not crates_dir.is_dir():
        return []
    files: list[Path] = []
    for entry in sorted(crates_dir.iterdir()):
        src_dir = entry / "src"
        if not src_dir.is_dir():
            continue
        for root, dirs, filenames in os.walk(src_dir):
            dirs.sort()
            for fname in sorted(filenames):
                if fname.endswith(".rs"):
                    files.append(Path(root) / fname)
    return files


# ---------------------------------------------------------------------------
# Rule 1: Zero `#![allow(dead_code)]` / `#![allow(unused)]`
# ---------------------------------------------------------------------------

def check_allow_dead_code_text(rel_path: str, code: str) -> list[str]:
    """Check a single Rust source string for `#![allow(...dead_code|unused...)]`."""
    if "#![" not in code or ("dead_code" not in code and "unused" not in code):
        return []
    _, masked = lex_rust_masks(code)
    violations: list[str] = []
    for m in _ALLOW_DEAD_CODE_OR_UNUSED_RE.finditer(masked):
        lineno = line_number_at(masked, m.start())
        snippet = m.group(0).strip()
        violations.append(f"{rel_path}:{lineno}: forbidden attribute `{snippet}`")
    return violations


def rule_1_no_allow_dead_code(repo_root: Path, src_files: list[Path]) -> RuleResult:
    violations: list[str] = []
    for path in src_files:
        rel = path.relative_to(repo_root).as_posix()
        text = path.read_text(encoding="utf-8", errors="replace")
        violations.extend(check_allow_dead_code_text(rel, text))
    return RuleResult(
        rule_id="R1",
        title="Zero #![allow(dead_code|unused)] in workspace crate sources",
        passed=not violations,
        details=[f"Scanned {len(src_files)} files under crates/*/src/**/*.rs"],
        violations=violations,
    )


# ---------------------------------------------------------------------------
# Rule 2: `#![forbid(unsafe_code)]` on pure-Rust crates
# ---------------------------------------------------------------------------

def check_forbid_unsafe_text(rel_path: str, code: str) -> list[str]:
    """Verify non-comment, non-string `#![forbid(unsafe_code)]` is present."""
    _, masked = lex_rust_masks(code)
    if not _FORBID_UNSAFE_RE.search(masked):
        return [f"{rel_path}: missing required `#![forbid(unsafe_code)]` at crate root"]
    return []


def rule_2_forbid_unsafe_pure_crates(repo_root: Path) -> RuleResult:
    violations: list[str] = []
    details: list[str] = []
    notes: list[str] = []

    required_crates = (
        ("opencode_core", True),
        ("fabushi_subscription", False),
    )
    for crate_name, unconditional in required_crates:
        crate_dir = repo_root / "crates" / crate_name
        lib_rs = crate_dir / "src" / "lib.rs"
        rel = f"crates/{crate_name}/src/lib.rs"
        if not crate_dir.exists():
            if unconditional:
                violations.append(f"crates/{crate_name}/: required crate directory missing")
            else:
                notes.append(f"crates/{crate_name}: SKIP (not yet created)")
            continue
        if not lib_rs.is_file():
            violations.append(f"{rel}: crate root file missing")
            continue
        text = lib_rs.read_text(encoding="utf-8", errors="replace")
        errs = check_forbid_unsafe_text(rel, text)
        if errs:
            violations.extend(errs)
        else:
            details.append(f"{rel}: #![forbid(unsafe_code)] verified")

    return RuleResult(
        rule_id="R2",
        title="#![forbid(unsafe_code)] on pure-Rust crates",
        passed=not violations,
        details=details,
        notes=notes,
        violations=violations,
    )


# ---------------------------------------------------------------------------
# Rule 3: Zero billing/auth bypass & P0 stability regressions
# ---------------------------------------------------------------------------

_SERVER_FORBIDDEN_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    ("sign_mock", re.compile(r"\bsign_mock\b")),
    ('sign == "invalid"', re.compile(r'\bsign\s*==\s*"invalid"')),
    ('sign == "tampered"', re.compile(r'\bsign\s*==\s*"tampered"')),
    (
        '.expect("Failed to initialize user-isolated Orca',
        re.compile(r'\.expect\(\s*"Failed to initialize user-isolated Orca'),
    ),
)
_USER_ID_10001_RE = re.compile(r"\bUserId\s*\(\s*10001\s*\)")
_AUTH_BEARER_RE = re.compile(r"\bAuthBearer\b")
_DTO_IS_PREMIUM_TRUE_RE = re.compile(r"\bdto\s*\.\s*is_premium\s*=\s*true\b")
_EXPECT_ORCA_DESKTOP_RE = re.compile(r'\.expect\(\s*"open OrcaDesktopRuntime"\s*\)')


def check_server_src_security_text(rel_path: str, code: str) -> list[str]:
    """Check one `crates/gpui_telegram_server/src/**` file for P0 regressions."""
    prod_nc, prod_masked = strip_cfg_test_items(code)
    violations: list[str] = []

    for label, pat in _SERVER_FORBIDDEN_PATTERNS:
        for m in pat.finditer(prod_nc):
            lineno = line_number_at(prod_nc, m.start())
            violations.append(f"{rel_path}:{lineno}: forbidden server pattern `{label}`")

    if rel_path.endswith("crates/gpui_telegram_server/src/server.rs"):
        create_fns = extract_rust_fn(prod_nc, prod_masked, "alipay_create_order")
        if not create_fns:
            violations.append(
                f"{rel_path}: required handler `fn alipay_create_order` not found"
            )
        for lineno, params_text, body_text in create_fns:
            if not _AUTH_BEARER_RE.search(params_text):
                violations.append(
                    f"{rel_path}:{lineno}: `fn alipay_create_order` must require `AuthBearer`"
                )
            for um in _USER_ID_10001_RE.finditer(body_text):
                violations.append(
                    f"{rel_path}:{lineno}: `fn alipay_create_order` contains forbidden `UserId(10001)` fallback"
                )
                break

        query_fns = extract_rust_fn(prod_nc, prod_masked, "alipay_query_order")
        if not query_fns:
            violations.append(
                f"{rel_path}: required handler `fn alipay_query_order` not found"
            )
        for lineno, params_text, _ in query_fns:
            if not _AUTH_BEARER_RE.search(params_text):
                violations.append(
                    f"{rel_path}:{lineno}: `fn alipay_query_order` must require `AuthBearer`"
                )

    return violations


def check_desktop_app_shell_security_text(rel_path: str, code: str) -> list[str]:
    """Check desktop `shell_observers.rs` and `shell_orca.rs` for P0 regressions."""
    prod_nc, _ = strip_cfg_test_items(code)
    violations: list[str] = []

    if rel_path.endswith("shell_observers.rs"):
        for m in _DTO_IS_PREMIUM_TRUE_RE.finditer(prod_nc):
            lineno = line_number_at(prod_nc, m.start())
            violations.append(
                f"{rel_path}:{lineno}: forbidden client-side `dto.is_premium = true` mutation"
            )
    if rel_path.endswith("shell_orca.rs"):
        for m in _EXPECT_ORCA_DESKTOP_RE.finditer(prod_nc):
            lineno = line_number_at(prod_nc, m.start())
            violations.append(
                f'{rel_path}:{lineno}: forbidden `.expect("open OrcaDesktopRuntime")` panic'
            )

    return violations


def rule_3_p0_security_stability(repo_root: Path) -> RuleResult:
    violations: list[str] = []
    server_src = repo_root / "crates" / "gpui_telegram_server" / "src"
    server_files: list[Path] = []
    if not server_src.is_dir():
        violations.append("crates/gpui_telegram_server/src: directory missing")
    else:
        for root, dirs, filenames in os.walk(server_src):
            dirs.sort()
            for fname in sorted(filenames):
                if fname.endswith(".rs"):
                    server_files.append(Path(root) / fname)

    server_rs_seen = False
    for path in server_files:
        rel = path.relative_to(repo_root).as_posix()
        if rel == "crates/gpui_telegram_server/src/server.rs":
            server_rs_seen = True
        raw = path.read_bytes()
        if rel != "crates/gpui_telegram_server/src/server.rs" and not any(
            tok in raw
            for tok in (b"sign_mock", b'"invalid"', b'"tampered"', b"user-isolated Orca")
        ):
            continue
        text = raw.decode("utf-8", errors="replace")
        violations.extend(check_server_src_security_text(rel, text))

    if server_src.is_dir() and not server_rs_seen:
        violations.append("crates/gpui_telegram_server/src/server.rs: file missing")

    desktop_checks = (
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_observers.rs",
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_orca.rs",
    )
    for rel in desktop_checks:
        path = repo_root / rel
        if not path.is_file():
            violations.append(f"{rel}: required file missing")
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        violations.extend(check_desktop_app_shell_security_text(rel, text))

    return RuleResult(
        rule_id="R3",
        title="Zero billing/auth bypass & P0 stability regressions",
        passed=not violations,
        details=[
            f"Audited {len(server_files)} server src files + 2 desktop app_shell targets"
        ],
        violations=violations,
    )


# ---------------------------------------------------------------------------
# Rule 4: Zero-Telegram runtime purity
# ---------------------------------------------------------------------------

def check_telegram_purity_text(rel_path: str, code: str) -> list[str]:
    """Check one production Rust file for banned Telegram endpoints or outbound t.me URLs."""
    lower = code.lower()
    if not any(tok in lower for tok in _TELEGRAM_CANDIDATE_TOKENS_STR):
        return []

    prod_nc, _ = strip_cfg_test_items(code)
    violations: list[str] = []

    for label, pat in _TELEGRAM_STRICT_PATTERNS:
        for m in pat.finditer(prod_nc):
            lineno = line_number_at(prod_nc, m.start())
            violations.append(
                f"{rel_path}:{lineno}: forbidden Telegram runtime reference `{label}` ({m.group(0)})"
            )

    allowed_spans = [
        (am.start(), am.end()) for am in _ALLOWED_TME_PARSER_CALL_RE.finditer(prod_nc)
    ]
    for m in _HTTPS_TME_RE.finditer(prod_nc):
        start, end = m.start(), m.end()
        if any(a_start <= start and end <= a_end for a_start, a_end in allowed_spans):
            continue
        line_start = prod_nc.rfind("\n", 0, start) + 1
        line_end = prod_nc.find("\n", end)
        if line_end == -1:
            line_end = len(prod_nc)
        line_text = prod_nc[line_start:line_end]
        if rel_path.endswith(_LOCAL_URL_HANDLERS_SUFFIX) and _LOCAL_URL_HANDLERS_PREFIX_ELEM_RE.match(
            line_text
        ):
            continue
        lineno = line_number_at(prod_nc, start)
        violations.append(
            f"{rel_path}:{lineno}: forbidden outbound/non-parser `https://t.me/` URL: `{line_text.strip()}`"
        )

    return violations


def scan_workspace_src_r1_and_r4(
    repo_root: Path, src_files: list[Path]
) -> tuple[RuleResult, RuleResult]:
    """Single-pass raw-byte scan over `crates/*/src/**/*.rs` for Rules 1 and 4."""
    r1_violations: list[str] = []
    r4_violations: list[str] = []

    for path in src_files:
        raw = path.read_bytes()
        r1_hit = b"#![" in raw and (b"dead_code" in raw or b"unused" in raw)
        low = raw.lower()
        r4_hit = any(tok in low for tok in _TELEGRAM_CANDIDATE_TOKENS_BYTES)
        if not r1_hit and not r4_hit:
            continue
        rel = path.relative_to(repo_root).as_posix()
        text = raw.decode("utf-8", errors="replace")
        if r1_hit:
            r1_violations.extend(check_allow_dead_code_text(rel, text))
        if r4_hit:
            r4_violations.extend(check_telegram_purity_text(rel, text))

    r1 = RuleResult(
        rule_id="R1",
        title="Zero #![allow(dead_code|unused)] in workspace crate sources",
        passed=not r1_violations,
        details=[f"Scanned {len(src_files)} files under crates/*/src/**/*.rs"],
        violations=r1_violations,
    )
    r4 = RuleResult(
        rule_id="R4",
        title="Zero-Telegram runtime purity across workspace crate sources",
        passed=not r4_violations,
        details=[f"Scanned {len(src_files)} files under crates/*/src/**/*.rs"],
        violations=r4_violations,
    )
    return r1, r4


def rule_4_zero_telegram_purity(repo_root: Path, src_files: list[Path]) -> RuleResult:
    _, r4 = scan_workspace_src_r1_and_r4(repo_root, src_files)
    return r4


# ---------------------------------------------------------------------------
# Rule 5: Exported desktop `pub const` layout contracts
# ---------------------------------------------------------------------------

def _check_layout_const_masked(
    rel_path: str, prod_masked: str, const_name: str, expected_val: str
) -> list[str]:
    pat = re.compile(
        rf"(?m)^\s*pub\s+const\s+{re.escape(const_name)}\s*:\s*f32\s*=\s*{re.escape(expected_val)}\s*;"
    )
    if not pat.search(prod_masked):
        return [
            f"{rel_path}: missing or altered layout contract `pub const {const_name}: f32 = {expected_val};`"
        ]
    return []


def check_layout_const_text(rel_path: str, code: str, const_name: str, expected_val: str) -> list[str]:
    """Assert exact `pub const <NAME>: f32 = <VALUE>;` in non-comment, non-test code."""
    _, prod_masked = strip_cfg_test_items(code)
    return _check_layout_const_masked(rel_path, prod_masked, const_name, expected_val)


def rule_5_desktop_layout_contracts(repo_root: Path) -> RuleResult:
    violations: list[str] = []
    cache: dict[str, str | None] = {}
    for rel, const_name, expected_val in DESKTOP_LAYOUT_CONTRACTS:
        if rel not in cache:
            path = repo_root / rel
            if not path.is_file():
                violations.append(f"{rel}: required layout contract file missing")
                cache[rel] = None
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            _, prod_masked = strip_cfg_test_items(text)
            cache[rel] = prod_masked
        cached = cache[rel]
        if cached is not None:
            violations.extend(_check_layout_const_masked(rel, cached, const_name, expected_val))

    return RuleResult(
        rule_id="R5",
        title="Exported desktop pub const layout contracts intact",
        passed=not violations,
        details=[
            f"Verified {len(DESKTOP_LAYOUT_CONTRACTS)} exported layout constants across {len(cache)} files"
        ],
        violations=violations,
    )


# ---------------------------------------------------------------------------
# Rule 6: File-size ratchet (`<= 800` lines) on new crates
# ---------------------------------------------------------------------------

def rule_6_file_size_ratchet(repo_root: Path) -> RuleResult:
    violations: list[str] = []
    details: list[str] = []
    notes: list[str] = []

    ratchet_crates = (
        ("opencode_core", True),
        ("fabushi_subscription", False),
    )
    for crate_name, unconditional in ratchet_crates:
        crate_dir = repo_root / "crates" / crate_name
        src_dir = crate_dir / "src"
        if not crate_dir.exists():
            if unconditional:
                violations.append(f"crates/{crate_name}/: required crate directory missing")
            else:
                notes.append(f"crates/{crate_name}: SKIP (not yet created)")
            continue
        if not src_dir.is_dir():
            violations.append(f"crates/{crate_name}/src: missing src directory")
            continue

        rs_files: list[Path] = []
        for root, dirs, filenames in os.walk(src_dir):
            dirs.sort()
            for fname in sorted(filenames):
                if fname.endswith(".rs"):
                    rs_files.append(Path(root) / fname)

        if not rs_files:
            violations.append(f"crates/{crate_name}/src: contains zero .rs files")
            continue

        max_lines = 0
        max_file = ""
        for path in rs_files:
            rel = path.relative_to(repo_root).as_posix()
            line_count = len(path.read_text(encoding="utf-8", errors="replace").splitlines())
            if line_count > max_lines:
                max_lines = line_count
                max_file = rel
            if line_count > MAX_NEW_CRATE_FILE_LINES:
                violations.append(
                    f"{rel}: {line_count} lines exceeds <= {MAX_NEW_CRATE_FILE_LINES} line ratchet"
                )
        details.append(
            f"crates/{crate_name}/src: {len(rs_files)} files checked (max {max_lines} lines in {max_file})"
        )

    return RuleResult(
        rule_id="R6",
        title=f"File-size ratchet (<= {MAX_NEW_CRATE_FILE_LINES} lines) on new crates",
        passed=not violations,
        details=details,
        notes=notes,
        violations=violations,
    )


def run_all_rules(repo_root: Path) -> list[RuleResult]:
    src_files = iter_workspace_crate_src_rs(repo_root)
    r1, r4 = scan_workspace_src_r1_and_r4(repo_root, src_files)
    return [
        r1,
        rule_2_forbid_unsafe_pure_crates(repo_root),
        rule_3_p0_security_stability(repo_root),
        r4,
        rule_5_desktop_layout_contracts(repo_root),
        rule_6_file_size_ratchet(repo_root),
    ]


# ---------------------------------------------------------------------------
# In-Memory `--self-test` Suite
# ---------------------------------------------------------------------------

def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def _st_lexer_and_cfg_test() -> None:
    sample = (
        'fn prod(c: char) -> &\'static str {\n'
        '    let q = \'"\';\n'
        '    let raw = r#"/* not a comment */ #![allow(dead_code)]"#;\n'
        '    /* outer /* nested */ still comment #![allow(unused)] */\n'
        '    // line comment api.telegram.org\n'
        '    "ok"\n'
        '}\n'
        '#[cfg(test)]\n'
        'mod tests {\n'
        '    fn fake() {\n'
        '        let s = "}";\n'
        '        let bad = "api.telegram.org";\n'
        '    }\n'
        '}\n'
    )
    prod_nc, prod_mk = strip_cfg_test_items(sample)
    _assert(len(prod_nc) == len(sample) and len(prod_mk) == len(sample), "length invariant")
    _assert(prod_nc.count("\n") == sample.count("\n"), "newline invariant")
    _assert("api.telegram.org" not in prod_nc, "comment & cfg(test) stripped from prod_nc")
    _assert("#![allow(" not in prod_mk, "raw string & nested block comment masked in prod_mk")
    _assert("fn prod" in prod_mk, "production fn preserved")
    _assert("mod tests" not in prod_mk, "cfg(test) module stripped")


def _st_rule_1_allow_dead_code() -> None:
    clean = (
        '// #![allow(dead_code)]\n'
        '/* outer /* inner */ #![allow(unused)] */\n'
        'const A: &str = "\n#![allow(dead_code)]\n";\n'
        'const B: &str = r#"\n#![allow(unused)]\n"#;\n'
        '#![allow(unexpected_cfgs)]\n'
    )
    _assert(check_allow_dead_code_text("a.rs", clean) == [], f"clean failed: {clean}")

    for bad in (
        "#![allow(dead_code)]\n",
        "   #![allow(unused)]\n",
        "#![allow(clippy::all, dead_code)]\n",
        "/* leading comment */ #![allow(unused)]\n",
    ):
        errs = check_allow_dead_code_text("bad.rs", bad)
        _assert(len(errs) == 1, f"R1 missed synthetic violation: {bad!r}")


def _st_rule_2_forbid_unsafe() -> None:
    _assert(
        check_forbid_unsafe_text("lib.rs", "// doc\n#![forbid(unsafe_code)]\npub fn ok() {}\n") == [],
        "valid forbid(unsafe_code) rejected",
    )
    for bad in (
        "pub fn ok() {}\n",
        "// #![forbid(unsafe_code)]\npub fn ok() {}\n",
        'const S: &str = "\n#![forbid(unsafe_code)]\n";\n',
    ):
        _assert(len(check_forbid_unsafe_text("lib.rs", bad)) == 1, f"R2 missed: {bad!r}")

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "crates" / "opencode_core" / "src").mkdir(parents=True)
        (root / "crates" / "opencode_core" / "src" / "lib.rs").write_text(
            "#![forbid(unsafe_code)]\n", encoding="utf-8"
        )
        res = rule_2_forbid_unsafe_pure_crates(root)
        _assert(res.passed and any("SKIP" in n for n in res.notes), "R2 skip fabushi failed")

        # Once fabushi_subscription exists without directive, must fail!
        (root / "crates" / "fabushi_subscription" / "src").mkdir(parents=True)
        (root / "crates" / "fabushi_subscription" / "src" / "lib.rs").write_text(
            "pub fn missing_forbid() {}\n", encoding="utf-8"
        )
        res2 = rule_2_forbid_unsafe_pure_crates(root)
        _assert(not res2.passed, "R2 failed to enforce fabushi_subscription once created")

        (root / "crates" / "fabushi_subscription" / "src" / "lib.rs").write_text(
            "#![forbid(unsafe_code)]\n", encoding="utf-8"
        )
        res3 = rule_2_forbid_unsafe_pure_crates(root)
        _assert(res3.passed and not res3.notes, "R2 failed with both crates compliant")


def _st_rule_3_p0_security() -> None:
    clean_server = """
async fn alipay_create_order(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let uid = auth.user_id;
    let _ = uid;
    Response::default()
}
async fn alipay_query_order(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let _ = auth.user_id;
    Response::default()
}
// sign_mock sign == "invalid" .expect("Failed to initialize user-isolated Orca")
#[cfg(test)]
mod tests {
    fn t() {
        let sign_mock = 1;
        let _ = (sign_mock, UserId(10001));
    }
}
"""
    srv_path = "crates/gpui_telegram_server/src/server.rs"
    _assert(
        check_server_src_security_text(srv_path, clean_server) == [],
        f"clean server failed: {check_server_src_security_text(srv_path, clean_server)}",
    )

    bad_server_cases = [
        clean_server + "\nfn x() { let sign_mock = 1; }\n",
        clean_server + '\nfn x(sign: &str) -> bool { sign == "invalid" }\n',
        clean_server + '\nfn x(sign: &str) -> bool { sign == "tampered" }\n',
        clean_server + '\nfn x() { None::<()>.expect("Failed to initialize user-isolated OrcaBotsFacade"); }\n',
        clean_server.replace("auth: AuthBearer,", "", 1),
        clean_server.replace("let uid = auth.user_id;", "let uid = UserId(10001);"),
        clean_server.replace("alipay_query_order(\n    auth: AuthBearer,", "alipay_query_order(").replace(
            "alipay_query_order(auth: AuthBearer,", "alipay_query_order("
        ),
    ]
    for idx, src in enumerate(bad_server_cases):
        errs = check_server_src_security_text(srv_path, src)
        _assert(bool(errs), f"R3 server case #{idx} not caught")

    obs_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_observers.rs"
    orca_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_orca.rs"
    _assert(
        check_desktop_app_shell_security_text(
            obs_path, "// dto.is_premium = true;\n#[cfg(test)] fn t() { dto.is_premium = true; }\n"
        )
        == [],
        "R3 desktop observers false positive",
    )
    _assert(
        len(check_desktop_app_shell_security_text(obs_path, "fn f() { dto.is_premium = true; }\n"))
        == 1,
        "R3 missed dto.is_premium = true",
    )
    _assert(
        check_desktop_app_shell_security_text(
            orca_path, '// .expect("open OrcaDesktopRuntime")\nfn ok() -> Result<(), ()> { Ok(()) }\n'
        )
        == [],
        "R3 desktop orca false positive",
    )
    _assert(
        len(
            check_desktop_app_shell_security_text(
                orca_path, 'fn bad() { None::<()>.expect("open OrcaDesktopRuntime"); }\n'
            )
        )
        == 1,
        'R3 missed .expect("open OrcaDesktopRuntime")',
    )


def _st_rule_4_telegram_purity() -> None:
    clean_parsers = """
// https://t.me/comment_only and api.telegram.org
pub fn parse(raw: &str) -> bool {
    let _ = raw.strip_prefix("https://t.me/");
    let _ = raw.trim_start_matches("https://t.me/");
    raw.starts_with("https://t.me/")
}
#[cfg(test)]
mod tests {
    fn t() {
        let _ = "https://t.me/test_only";
        let _ = "https://api.telegram.org/bot123/getMe";
    }
}
"""
    _assert(check_telegram_purity_text("crates/foo/src/lib.rs", clean_parsers) == [], "R4 clean parser failed")
    _assert(
        check_telegram_purity_text(
            _LOCAL_URL_HANDLERS_SUFFIX,
            'fn f() { let p = [\n    "https://t.me/",\n]; }\n',
        )
        == [],
        "R4 local_url_handlers prefix entry failed",
    )
    _assert(
        len(
            check_telegram_purity_text(
                _LOCAL_URL_HANDLERS_SUFFIX,
                'fn f(u: &str) -> String { format!("https://t.me/{}", u) }\n',
            )
        )
        == 1,
        "R4 missed generated https://t.me/ inside local_url_handlers.rs",
    )

    banned_samples = [
        'const U: &str = "https://api.telegram.org/bot";',
        'const IP: &str = "149.154.167.50:443";',
        'const IP2: &str = "91.108.56.100:443";',
        'const V6A: &str = "2001:b28:f23d::1";',
        'const V6B: &str = "2001:67c:4e8::1";',
        'const DNS: &str = "dns.telegram.org";',
        'const RTMP: &str = "dc4-rtmp.telegram.org";',
        'const RTMP_GLOB: &str = "dc*-rtmp.telegram.org";',
        'const CABLE: &str = "cable.auth.telegram.org";',
        'fn share(u: &str) -> String { format!("https://t.me/{}", u) }',
        'fn mixed(s: &str) -> String { if s.starts_with("https://t.me/") { return "https://t.me/out".into(); } String::new() }',
    ]
    for sample in banned_samples:
        errs = check_telegram_purity_text("crates/foo/src/net.rs", sample)
        _assert(bool(errs), f"R4 missed banned Telegram sample: {sample}")


def _st_rule_5_layout_contracts() -> None:
    good = "pub const NAV_RAIL_WIDTH: f32 = 52.0;\n"
    _assert(check_layout_const_text("nav_rail.rs", good, "NAV_RAIL_WIDTH", "52.0") == [], "R5 good failed")
    for bad in (
        "pub const NAV_RAIL_WIDTH: f32 = 64.0;\n",
        "const NAV_RAIL_WIDTH: f32 = 52.0;\n",
        "// pub const NAV_RAIL_WIDTH: f32 = 52.0;\n",
        'const S: &str = "\npub const NAV_RAIL_WIDTH: f32 = 52.0;\n";\n',
        "#[cfg(test)] mod t { pub const NAV_RAIL_WIDTH: f32 = 52.0; }\n",
    ):
        errs = check_layout_const_text("nav_rail.rs", bad, "NAV_RAIL_WIDTH", "52.0")
        _assert(len(errs) == 1, f"R5 missed layout regression: {bad!r}")


def _st_rule_6_file_size_ratchet() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        oc_src = root / "crates" / "opencode_core" / "src"
        oc_src.mkdir(parents=True)
        (oc_src / "lib.rs").write_text("// ok\n" * 800, encoding="utf-8")
        res_ok = rule_6_file_size_ratchet(root)
        _assert(res_ok.passed and any("SKIP" in n for n in res_ok.notes), "R6 800-line boundary failed")

        (oc_src / "too_big.rs").write_text("// x\n" * 801, encoding="utf-8")
        res_bad = rule_6_file_size_ratchet(root)
        _assert(not res_bad.passed, "R6 missed 801-line file in opencode_core")

        (oc_src / "too_big.rs").unlink()
        fs_src = root / "crates" / "fabushi_subscription" / "src"
        fs_src.mkdir(parents=True)
        (fs_src / "huge.rs").write_text("// x\n" * 801, encoding="utf-8")
        res_bad_fs = rule_6_file_size_ratchet(root)
        _assert(not res_bad_fs.passed, "R6 missed 801-line file in fabushi_subscription")


def run_self_tests() -> int:
    tests = (
        ("ST-0: Rust lexer, nested comments, raw strings & #[cfg(test)] stripping", _st_lexer_and_cfg_test),
        ("ST-1: Rule 1 (#![allow(dead_code|unused)]) catches violations & passes clean", _st_rule_1_allow_dead_code),
        ("ST-2: Rule 2 (#![forbid(unsafe_code)]) enforces opencode_core & optional fabushi_subscription", _st_rule_2_forbid_unsafe),
        ("ST-3: Rule 3 (P0 billing/auth & panic regressions) catches all 9 patterns & passes clean", _st_rule_3_p0_security),
        ("ST-4: Rule 4 (Zero-Telegram purity) catches all banned hosts/IPs/outbound t.me & passes parsers", _st_rule_4_telegram_purity),
        ("ST-5: Rule 5 (Desktop pub const layout contracts) catches drift/removal/commenting", _st_rule_5_layout_contracts),
        ("ST-6: Rule 6 (File-size <= 800 ratchet) enforces boundary on opencode_core & fabushi_subscription", _st_rule_6_file_size_ratchet),
    )
    t0 = time.monotonic()
    failures = 0
    print("[check_opencode_guardrails] Running --self-test suite...")
    for name, fn in tests:
        try:
            fn()
            print(f"  [PASS] {name}")
        except Exception as exc:  # noqa: BLE001
            failures += 1
            print(f"  [FAIL] {name}: {exc}")
    elapsed = time.monotonic() - t0
    passed = len(tests) - failures
    print(f"[check_opencode_guardrails] Self-test summary: {passed}/{len(tests)} PASS in {elapsed:.3f}s")
    return 0 if failures == 0 else 1


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="OpenCode-Rune architectural guardrails (OC-F36)"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run in-memory unit checks proving all 6 rules catch violations & pass clean code",
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Repository root directory (defaults to parent of scripts/)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON summary",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_tests()

    t0 = time.monotonic()
    results = run_all_rules(args.repo_root.resolve())
    elapsed = time.monotonic() - t0
    all_passed = all(r.passed for r in results)

    if args.json:
        payload = {
            "passed": all_passed,
            "elapsed_secs": round(elapsed, 4),
            "rules": [dataclasses.asdict(r) for r in results],
        }
        print(json.dumps(payload, indent=2))
        return 0 if all_passed else 1

    print(f"[check_opencode_guardrails] Repository: {args.repo_root.resolve()}")
    for res in results:
        status = "PASS" if res.passed else "FAIL"
        print(f"  [{status}] {res.rule_id}: {res.title}")
        for d in res.details:
            print(f"         {d}")
        for n in res.notes:
            print(f"         [INFO] {n}")
        for v in res.violations:
            print(f"         [VIOLATION] {v}")

    pass_count = sum(1 for r in results if r.passed)
    print(
        f"[check_opencode_guardrails] Result: {pass_count}/{len(results)} rules PASS in {elapsed:.3f}s"
    )
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
