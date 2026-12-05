#!/usr/bin/env python3
"""
Fabushi Harness Architectural Guardrails (`M6`)

Fast (<2s), zero-external-dependency Python 3 gate enforcing 7 invariants:
  H1. `crates/fabushi_harness/src/**/*.rs` file-size ratchet (`<= 800` lines/file)
  H2. Zero `#![allow(dead_code|unused)]` & zero `simulate_*` production switches
      in `crates/fabushi_harness/src/**` (comments, strings & `#[cfg(test)]` stripped)
  H3. Zero ephemeral `InMemoryKeyringProvider::generate_available()` production fallback
      in `crates/orca_ide/src/facade.rs` and `crates/fabushi_harness/src/vault.rs`
  H4. Zero hardcoded `default_app_ax_nodes` in `crates/orca_ide/src/system_services.rs`
      and zero `synthesize_turn_answer` in `crates/fabushi_harness/src/**`
  H5. CLI dependency isolation: `crates/gpui_telegram_cli/Cargo.toml` must not depend
      on `gpui_telegram_desktop` (supports `--allow-pending-m4` transitional reporting)
  H6. Repository governance doc `AGENTS.md` completeness (`>= 1,000` bytes + anchors)
  H7. `crates/fabushi_harness/Cargo.toml` genuinely depends on `opencode_core`,
      `browser-policy`, and `bot-browser` in production `[dependencies]`

Usage:
  python3 scripts/check_fabushi_harness_guardrails.py                    # Full strict check
  python3 scripts/check_fabushi_harness_guardrails.py --allow-pending-m4 # Allow H5 pending M4 merge
  python3 scripts/check_fabushi_harness_guardrails.py --only H1,H2,H6    # Layered subset check
  python3 scripts/check_fabushi_harness_guardrails.py --self-test        # In-memory unit tests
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

try:
    import tomllib  # Python 3.11+ stdlib
except ImportError:  # pragma: no cover
    tomllib = None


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
      spaces (newlines preserved), safe for attribute, identifier & brace matching.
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
                    # Consume trailing `;` for items like `#[cfg(test)] use foo::{a, b};`
                    tail = scan
                    while tail < n and masked[tail] in " \t":
                        tail += 1
                    if tail < n and masked[tail] == ";":
                        scan = tail + 1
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
    """Return 1-based line number for character offset."""
    return text.count("\n", 0, offset) + 1


# ---------------------------------------------------------------------------
# Cargo.toml Dependency Extraction (Zero External Dependencies)
# ---------------------------------------------------------------------------

_TOML_SECTION_RE = re.compile(r"^\s*\[\s*([^\]]+?)\s*\]\s*$")
_TOML_KEY_RE = re.compile(r'^\s*(?:"([^"]+)"|\'([^\']+)\'|([A-Za-z0-9_-]+))\s*=')
_TOML_INLINE_PACKAGE_RE = re.compile(r'\bpackage\s*=\s*(?:"([^"]+)"|\'([^\']+)\')')


def _strip_toml_line_comment(line: str) -> str:
    """Strip `# ...` comment outside single/double quoted TOML strings."""
    in_double = False
    in_single = False
    escaped = False
    for idx, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if in_double:
            if ch == "\\":
                escaped = True
            elif ch == '"':
                in_double = False
        elif in_single:
            if ch == "'":
                in_single = False
        else:
            if ch == '"':
                in_double = True
            elif ch == "'":
                in_single = True
            elif ch == "#":
                return line[:idx]
    return line


def _find_toml_dep_lines(toml_text: str, dep_name: str) -> list[int]:
    """Return 1-based line numbers where `dep_name` appears outside TOML comments."""
    pat = re.compile(rf"(?<![A-Za-z0-9_-]){re.escape(dep_name)}(?![A-Za-z0-9_-])")
    lines: list[int] = []
    for lineno, raw_line in enumerate(toml_text.splitlines(), start=1):
        clean = _strip_toml_line_comment(raw_line)
        if pat.search(clean):
            lines.append(lineno)
    return lines


def _extract_dep_packages_from_table(table: dict[str, object]) -> set[str]:
    """Extract canonical Cargo package names from a parsed `[dependencies]` dict."""
    pkgs: set[str] = set()
    for dep_key, spec in table.items():
        if isinstance(spec, dict) and isinstance(spec.get("package"), str):
            pkgs.add(spec["package"])
        else:
            pkgs.add(dep_key)
    return pkgs


def extract_cargo_dependencies(
    toml_text: str, *, include_dev: bool = False, include_build: bool = False
) -> set[str]:
    """Extract Cargo dependency package names from a `Cargo.toml` document.

    Collects `[dependencies]` and `[target.*.dependencies]` unconditionally, plus
    `[dev-dependencies]` / `[build-dependencies]` (and target-scoped equivalents)
    when explicitly requested.
    """
    if tomllib is not None:
        try:
            parsed = tomllib.loads(toml_text)
        except Exception:  # noqa: BLE001
            parsed = None
        if isinstance(parsed, dict):
            pkgs: set[str] = set()
            sections = ["dependencies"]
            if include_dev:
                sections.append("dev-dependencies")
            if include_build:
                sections.append("build-dependencies")
            for sec in sections:
                tbl = parsed.get(sec)
                if isinstance(tbl, dict):
                    pkgs.update(_extract_dep_packages_from_table(tbl))
            target_tbl = parsed.get("target")
            if isinstance(target_tbl, dict):
                for target_spec in target_tbl.values():
                    if not isinstance(target_spec, dict):
                        continue
                    for sec in sections:
                        tbl = target_spec.get(sec)
                        if isinstance(tbl, dict):
                            pkgs.update(_extract_dep_packages_from_table(tbl))
            return pkgs

    # Fallback pure-stdlib parser for Python < 3.11 or malformed TOML edge cases.
    allowed_kinds = {"dependencies"}
    if include_dev:
        allowed_kinds.add("dev-dependencies")
    if include_build:
        allowed_kinds.add("build-dependencies")

    pkgs = set()
    active_dep_section = False
    active_subtable_dep: str | None = None

    for raw_line in toml_text.splitlines():
        line = _strip_toml_line_comment(raw_line).strip()
        if not line:
            continue
        sec_m = _TOML_SECTION_RE.match(line)
        if sec_m:
            header = sec_m.group(1).strip()
            active_dep_section = False
            active_subtable_dep = None
            for kind in allowed_kinds:
                if header == kind or header.endswith(f".{kind}"):
                    active_dep_section = True
                    break
                marker = f"{kind}."
                if header.startswith(marker):
                    dep_key = header[len(marker) :].strip().strip('"').strip("'")
                    active_subtable_dep = dep_key
                    pkgs.add(dep_key)
                    break
                dot_marker = f".{kind}."
                if dot_marker in header:
                    dep_key = header.split(dot_marker, 1)[1].strip().strip('"').strip("'")
                    active_subtable_dep = dep_key
                    pkgs.add(dep_key)
                    break
            continue

        if active_subtable_dep is not None:
            pm = _TOML_INLINE_PACKAGE_RE.match(line)
            if pm:
                pkg = pm.group(1) or pm.group(2)
                if pkg:
                    pkgs.discard(active_subtable_dep)
                    pkgs.add(pkg)
            continue

        if active_dep_section:
            km = _TOML_KEY_RE.match(line)
            if km:
                key = km.group(1) or km.group(2) or km.group(3)
                pm = _TOML_INLINE_PACKAGE_RE.search(line[km.end() :])
                if pm:
                    pkg = pm.group(1) or pm.group(2)
                    if pkg:
                        pkgs.add(pkg)
                        continue
                if key:
                    pkgs.add(key)

    return pkgs


# ---------------------------------------------------------------------------
# Rule Constants & Result Model
# ---------------------------------------------------------------------------

MAX_HARNESS_FILE_LINES = 800
MIN_AGENTS_MD_BYTES = 1_000

AGENTS_MD_REQUIRED_ANCHORS: tuple[str, ...] = (
    "fabushi_harness",
    "verify_ledger_closure.py",
    "check_opencode_guardrails.py",
    "clean_build_garbage.py",
)

HARNESS_REQUIRED_PROD_DEPS: tuple[str, ...] = (
    "opencode_core",
    "browser-policy",
    "bot-browser",
)

_ALLOW_DEAD_CODE_OR_UNUSED_RE = re.compile(
    r"#!\s*\[\s*allow\s*\([^]]*\b(?:dead_code|unused)\b[^]]*\)\s*\]"
)
_SIMULATE_SWITCH_RE = re.compile(r"\bsimulate_[A-Za-z0-9_]+\b")
_IN_MEMORY_KEYRING_GEN_RE = re.compile(
    r"\bInMemoryKeyringProvider\s*::\s*generate_available\b"
)
_DEFAULT_APP_AX_NODES_RE = re.compile(r"\bdefault_app_ax_nodes\b")
_SYNTHESIZE_TURN_ANSWER_RE = re.compile(r"\bsynthesize_turn_answer\b")

ALL_RULE_IDS: tuple[str, ...] = ("H1", "H2", "H3", "H4", "H5", "H6", "H7")


@dataclasses.dataclass
class RuleResult:
    rule_id: str
    title: str
    passed: bool
    status: str  # "PASS" | "FAIL" | "PENDING_M4"
    details: list[str]
    notes: list[str] = dataclasses.field(default_factory=list)
    violations: list[str] = dataclasses.field(default_factory=list)


def iter_rs_files(src_dir: Path) -> list[Path]:
    """Return sorted list of all `*.rs` files recursively under `src_dir`."""
    if not src_dir.is_dir():
        return []
    files: list[Path] = []
    for root, dirs, filenames in os.walk(src_dir):
        dirs.sort()
        for fname in sorted(filenames):
            if fname.endswith(".rs"):
                files.append(Path(root) / fname)
    return files


# ---------------------------------------------------------------------------
# H1: `crates/fabushi_harness/src/**/*.rs` file-size ratchet (`<= 800` lines)
# ---------------------------------------------------------------------------

def rule_h1_file_size_ratchet(repo_root: Path) -> RuleResult:
    src_dir = repo_root / "crates" / "fabushi_harness" / "src"
    violations: list[str] = []
    details: list[str] = []

    if not src_dir.is_dir():
        violations.append("crates/fabushi_harness/src: required directory missing")
    else:
        rs_files = iter_rs_files(src_dir)
        if not rs_files:
            violations.append("crates/fabushi_harness/src: contains zero .rs files")
        else:
            max_lines = 0
            max_file = ""
            for path in rs_files:
                rel = path.relative_to(repo_root).as_posix()
                line_count = len(
                    path.read_text(encoding="utf-8", errors="replace").splitlines()
                )
                if line_count > max_lines:
                    max_lines = line_count
                    max_file = rel
                if line_count > MAX_HARNESS_FILE_LINES:
                    violations.append(
                        f"{rel}: {line_count} lines exceeds <= {MAX_HARNESS_FILE_LINES} line ratchet"
                    )
            details.append(
                f"Scanned {len(rs_files)} files under crates/fabushi_harness/src (max {max_lines} lines in {max_file})"
            )

    passed = not violations
    return RuleResult(
        rule_id="H1",
        title=f"fabushi_harness single-file size ratchet (<= {MAX_HARNESS_FILE_LINES} lines)",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=details,
        violations=violations,
    )


# ---------------------------------------------------------------------------
# H2: Zero `#![allow(dead_code|unused)]` & zero `simulate_*` in production
# ---------------------------------------------------------------------------

def check_h2_prod_hygiene_text(rel_path: str, code: str) -> list[str]:
    """Verify one `fabushi_harness` source file has no prod allow(dead_code|unused) or `simulate_*`."""
    _, prod_masked = strip_cfg_test_items(code)
    violations: list[str] = []

    for m in _ALLOW_DEAD_CODE_OR_UNUSED_RE.finditer(prod_masked):
        lineno = line_number_at(prod_masked, m.start())
        snippet = " ".join(m.group(0).split())
        violations.append(
            f"{rel_path}:{lineno}: forbidden crate/module attribute `{snippet}` in production code"
        )

    for m in _SIMULATE_SWITCH_RE.finditer(prod_masked):
        lineno = line_number_at(prod_masked, m.start())
        violations.append(
            f"{rel_path}:{lineno}: forbidden production test-switch identifier `{m.group(0)}`"
        )

    return violations


def rule_h2_prod_hygiene(repo_root: Path) -> RuleResult:
    src_dir = repo_root / "crates" / "fabushi_harness" / "src"
    violations: list[str] = []
    details: list[str] = []

    if not src_dir.is_dir():
        violations.append("crates/fabushi_harness/src: required directory missing")
    else:
        rs_files = iter_rs_files(src_dir)
        for path in rs_files:
            rel = path.relative_to(repo_root).as_posix()
            text = path.read_text(encoding="utf-8", errors="replace")
            violations.extend(check_h2_prod_hygiene_text(rel, text))
        details.append(
            f"Audited {len(rs_files)} production files under crates/fabushi_harness/src (#[cfg(test)] stripped)"
        )

    passed = not violations
    return RuleResult(
        rule_id="H2",
        title="Zero production #![allow(dead_code|unused)] and zero simulate_* switches in fabushi_harness",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=details,
        violations=violations,
    )


# ---------------------------------------------------------------------------
# H3: Zero `InMemoryKeyringProvider::generate_available()` in production
# ---------------------------------------------------------------------------

def check_h3_no_ephemeral_keyring_text(rel_path: str, code: str) -> list[str]:
    """Check one production Rust file for `InMemoryKeyringProvider::generate_available()`."""
    _, prod_masked = strip_cfg_test_items(code)
    violations: list[str] = []
    for m in _IN_MEMORY_KEYRING_GEN_RE.finditer(prod_masked):
        lineno = line_number_at(prod_masked, m.start())
        violations.append(
            f"{rel_path}:{lineno}: forbidden ephemeral production fallback `InMemoryKeyringProvider::generate_available`"
        )
    return violations


def rule_h3_no_ephemeral_keyring(repo_root: Path) -> RuleResult:
    targets = (
        "crates/orca_ide/src/facade.rs",
        "crates/fabushi_harness/src/vault.rs",
    )
    violations: list[str] = []
    checked = 0

    for rel in targets:
        path = repo_root / rel
        if not path.is_file():
            violations.append(f"{rel}: required keyring target file missing")
            continue
        checked += 1
        text = path.read_text(encoding="utf-8", errors="replace")
        violations.extend(check_h3_no_ephemeral_keyring_text(rel, text))

    passed = not violations
    return RuleResult(
        rule_id="H3",
        title="Zero ephemeral InMemoryKeyringProvider::generate_available() in production keyring paths",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=[f"Audited {checked}/{len(targets)} keyring production targets (#[cfg(test)] stripped)"],
        violations=violations,
    )


# ---------------------------------------------------------------------------
# H4: Zero hardcoded `default_app_ax_nodes` & zero `synthesize_turn_answer`
# ---------------------------------------------------------------------------

def check_h4_no_fake_ax_text(rel_path: str, code: str) -> list[str]:
    """Check `orca_ide/src/system_services.rs` production code for `default_app_ax_nodes`."""
    _, prod_masked = strip_cfg_test_items(code)
    violations: list[str] = []
    for m in _DEFAULT_APP_AX_NODES_RE.finditer(prod_masked):
        lineno = line_number_at(prod_masked, m.start())
        violations.append(
            f"{rel_path}:{lineno}: forbidden hardcoded fake AX tree helper `default_app_ax_nodes`"
        )
    return violations


def check_h4_no_fake_llm_text(rel_path: str, code: str) -> list[str]:
    """Check `fabushi_harness/src/**` production code for `synthesize_turn_answer`."""
    _, prod_masked = strip_cfg_test_items(code)
    violations: list[str] = []
    for m in _SYNTHESIZE_TURN_ANSWER_RE.finditer(prod_masked):
        lineno = line_number_at(prod_masked, m.start())
        violations.append(
            f"{rel_path}:{lineno}: forbidden silent fake LLM synthesis `synthesize_turn_answer`"
        )
    return violations


def rule_h4_no_fake_ax_or_llm(repo_root: Path) -> RuleResult:
    violations: list[str] = []
    details: list[str] = []

    ax_rel = "crates/orca_ide/src/system_services.rs"
    ax_path = repo_root / ax_rel
    if not ax_path.is_file():
        violations.append(f"{ax_rel}: required system_services file missing")
    else:
        ax_text = ax_path.read_text(encoding="utf-8", errors="replace")
        violations.extend(check_h4_no_fake_ax_text(ax_rel, ax_text))
        details.append(f"Audited {ax_rel} for zero production default_app_ax_nodes")

    harness_src = repo_root / "crates" / "fabushi_harness" / "src"
    if not harness_src.is_dir():
        violations.append("crates/fabushi_harness/src: required directory missing")
    else:
        rs_files = iter_rs_files(harness_src)
        for path in rs_files:
            rel = path.relative_to(repo_root).as_posix()
            text = path.read_text(encoding="utf-8", errors="replace")
            violations.extend(check_h4_no_fake_llm_text(rel, text))
        details.append(
            f"Audited {len(rs_files)} files under crates/fabushi_harness/src for zero synthesize_turn_answer"
        )

    passed = not violations
    return RuleResult(
        rule_id="H4",
        title="Zero hardcoded default_app_ax_nodes and zero synthesize_turn_answer fake LLM synthesis",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=details,
        violations=violations,
    )


# ---------------------------------------------------------------------------
# H5: CLI Dependency Isolation (`gpui_telegram_cli` must not depend on Desktop)
# ---------------------------------------------------------------------------

def check_h5_cli_cargo_toml(
    rel_path: str, toml_text: str, *, allow_pending_m4: bool = False
) -> RuleResult:
    """Validate that `gpui_telegram_cli/Cargo.toml` does not depend on `gpui_telegram_desktop`."""
    all_deps = extract_cargo_dependencies(
        toml_text, include_dev=True, include_build=True
    )
    has_desktop_dep = "gpui_telegram_desktop" in all_deps

    if not has_desktop_dep:
        return RuleResult(
            rule_id="H5",
            title="CLI dependency isolation (gpui_telegram_cli free of gpui_telegram_desktop)",
            passed=True,
            status="PASS",
            details=[
                f"{rel_path}: verified zero `gpui_telegram_desktop` dependency across all Cargo dependency sections"
            ],
        )

    hit_lines = _find_toml_dep_lines(toml_text, "gpui_telegram_desktop")
    line_suffix = (
        f" (line {', '.join(str(n) for n in hit_lines)})" if hit_lines else ""
    )
    msg = (
        f"{rel_path}{line_suffix}: forbidden reverse dependency on `gpui_telegram_desktop` "
        "(must extract pure evaluators to `fabushi_ui_specs` and remove Desktop from CLI)"
    )

    if allow_pending_m4:
        return RuleResult(
            rule_id="H5",
            title="CLI dependency isolation (gpui_telegram_cli free of gpui_telegram_desktop)",
            passed=True,
            status="PENDING_M4",
            details=[f"Inspected {rel_path} with --allow-pending-m4 transitional flag"],
            notes=[
                f"PENDING_M4 (non-blocking until m4-cli-decouple merges): {msg}"
            ],
        )

    return RuleResult(
        rule_id="H5",
        title="CLI dependency isolation (gpui_telegram_cli free of gpui_telegram_desktop)",
        passed=False,
        status="FAIL",
        details=[f"Inspected {rel_path} (strict mode)"],
        notes=[
            "If `m4-cli-decouple` has not yet merged to this branch, rerun with `--allow-pending-m4` for transitional pre-checks."
        ],
        violations=[msg],
    )


def rule_h5_cli_dep_isolation(
    repo_root: Path, *, allow_pending_m4: bool = False
) -> RuleResult:
    rel = "crates/gpui_telegram_cli/Cargo.toml"
    path = repo_root / rel
    if not path.is_file():
        return RuleResult(
            rule_id="H5",
            title="CLI dependency isolation (gpui_telegram_cli free of gpui_telegram_desktop)",
            passed=False,
            status="FAIL",
            details=[],
            violations=[f"{rel}: required Cargo.toml missing"],
        )
    text = path.read_text(encoding="utf-8", errors="replace")
    return check_h5_cli_cargo_toml(rel, text, allow_pending_m4=allow_pending_m4)


# ---------------------------------------------------------------------------
# H6: Repository Governance `AGENTS.md` Completeness
# ---------------------------------------------------------------------------

def check_h6_agents_md_content(raw_bytes: bytes) -> RuleResult:
    size = len(raw_bytes)
    text = raw_bytes.decode("utf-8", errors="replace")
    violations: list[str] = []

    if size < MIN_AGENTS_MD_BYTES:
        violations.append(
            f"AGENTS.md: size {size} bytes is below required >= {MIN_AGENTS_MD_BYTES} bytes"
        )

    missing_anchors = [a for a in AGENTS_MD_REQUIRED_ANCHORS if a not in text]
    for anchor in missing_anchors:
        violations.append(f"AGENTS.md: missing required governance anchor `{anchor}`")

    passed = not violations
    return RuleResult(
        rule_id="H6",
        title=f"Root AGENTS.md governance doc complete (>= {MIN_AGENTS_MD_BYTES} bytes + 4 anchors)",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=[
            f"AGENTS.md: {size} bytes, {len(AGENTS_MD_REQUIRED_ANCHORS) - len(missing_anchors)}/{len(AGENTS_MD_REQUIRED_ANCHORS)} required anchors present"
        ],
        violations=violations,
    )


def rule_h6_agents_md_complete(repo_root: Path) -> RuleResult:
    path = repo_root / "AGENTS.md"
    if not path.is_file():
        return RuleResult(
            rule_id="H6",
            title=f"Root AGENTS.md governance doc complete (>= {MIN_AGENTS_MD_BYTES} bytes + 4 anchors)",
            passed=False,
            status="FAIL",
            details=[],
            violations=["AGENTS.md: required root governance document missing"],
        )
    return check_h6_agents_md_content(path.read_bytes())


# ---------------------------------------------------------------------------
# H7: `opencode_core`, `browser-policy`, `bot-browser` Genuinely Wired
# ---------------------------------------------------------------------------

def check_h7_harness_cargo_toml(rel_path: str, toml_text: str) -> RuleResult:
    prod_deps = extract_cargo_dependencies(
        toml_text, include_dev=False, include_build=False
    )
    violations: list[str] = []
    present: list[str] = []

    for req_dep in HARNESS_REQUIRED_PROD_DEPS:
        if req_dep in prod_deps:
            present.append(req_dep)
        else:
            violations.append(
                f"{rel_path}: missing required production dependency `{req_dep}` in [dependencies]"
            )

    passed = not violations
    return RuleResult(
        rule_id="H7",
        title="fabushi_harness genuinely depends on opencode_core, browser-policy, and bot-browser",
        passed=passed,
        status="PASS" if passed else "FAIL",
        details=[
            f"{rel_path}: verified {len(present)}/{len(HARNESS_REQUIRED_PROD_DEPS)} required production dependencies ({', '.join(present) if present else 'none'})"
        ],
        violations=violations,
    )


def rule_h7_core_deps_wired(repo_root: Path) -> RuleResult:
    rel = "crates/fabushi_harness/Cargo.toml"
    path = repo_root / rel
    if not path.is_file():
        return RuleResult(
            rule_id="H7",
            title="fabushi_harness genuinely depends on opencode_core, browser-policy, and bot-browser",
            passed=False,
            status="FAIL",
            details=[],
            violations=[f"{rel}: required Cargo.toml missing"],
        )
    text = path.read_text(encoding="utf-8", errors="replace")
    return check_h7_harness_cargo_toml(rel, text)


def run_rules(
    repo_root: Path,
    *,
    allow_pending_m4: bool = False,
    selected_rules: set[str] | None = None,
) -> list[RuleResult]:
    dispatch = (
        ("H1", lambda: rule_h1_file_size_ratchet(repo_root)),
        ("H2", lambda: rule_h2_prod_hygiene(repo_root)),
        ("H3", lambda: rule_h3_no_ephemeral_keyring(repo_root)),
        ("H4", lambda: rule_h4_no_fake_ax_or_llm(repo_root)),
        ("H5", lambda: rule_h5_cli_dep_isolation(repo_root, allow_pending_m4=allow_pending_m4)),
        ("H6", lambda: rule_h6_agents_md_complete(repo_root)),
        ("H7", lambda: rule_h7_core_deps_wired(repo_root)),
    )
    results: list[RuleResult] = []
    for rid, fn in dispatch:
        if selected_rules is not None and rid not in selected_rules:
            continue
        results.append(fn())
    return results


# ---------------------------------------------------------------------------
# In-Memory `--self-test` Suite
# ---------------------------------------------------------------------------

def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def _st_0_lexer_and_cfg_test() -> None:
    sample = (
        "fn prod() -> &'static str {\n"
        '    let raw = r#"/* fake */ #![allow(dead_code)] simulate_fault InMemoryKeyringProvider::generate_available()"#;\n'
        "    /* outer /* nested */ simulate_nested default_app_ax_nodes */\n"
        "    // line comment synthesize_turn_answer\n"
        '    "ok"\n'
        "}\n"
        "#[cfg(test)]\n"
        "#[allow(dead_code)]\n"
        "mod tests {\n"
        "    fn simulate_restart() {\n"
        '        let s = "}";\n'
        "        let _ = InMemoryKeyringProvider::generate_available();\n"
        "        let _ = default_app_ax_nodes();\n"
        "        let _ = synthesize_turn_answer();\n"
        "    }\n"
        "}\n"
        "#[cfg(all(test, unix))]\n"
        "fn simulate_unix_only() {}\n"
    )
    prod_nc, prod_mk = strip_cfg_test_items(sample)
    _assert(len(prod_nc) == len(sample) and len(prod_mk) == len(sample), "length invariant broken")
    _assert(prod_nc.count("\n") == sample.count("\n"), "newline invariant broken")
    for token in (
        "simulate_fault",
        "simulate_nested",
        "simulate_restart",
        "simulate_unix_only",
        "InMemoryKeyringProvider",
        "default_app_ax_nodes",
        "synthesize_turn_answer",
        "#![allow(dead_code)]",
    ):
        _assert(token not in prod_mk, f"token leaked into prod_mk: {token}")
    _assert("fn prod()" in prod_mk, "production fn stripped unexpectedly")

    # Inner `#![cfg(test)]` blanks entire file.
    whole_test = "#![cfg(test)]\nfn simulate_all() {}\n"
    _, mk_all = strip_cfg_test_items(whole_test)
    _assert("simulate_all" not in mk_all, "inner #![cfg(test)] not respected")


def _st_1_h1_file_size_ratchet() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / "crates" / "fabushi_harness" / "src"
        src.mkdir(parents=True)
        (src / "lib.rs").write_text("// ok\n" * 800, encoding="utf-8")
        res_ok = rule_h1_file_size_ratchet(root)
        _assert(res_ok.passed and res_ok.status == "PASS", "H1 rejected exact 800-line boundary")

        (src / "too_big.rs").write_text("// x\n" * 801, encoding="utf-8")
        res_bad = rule_h1_file_size_ratchet(root)
        _assert(not res_bad.passed and res_bad.status == "FAIL", "H1 missed 801-line file")
        _assert(any("too_big.rs: 801 lines" in v for v in res_bad.violations), "H1 diagnostic mismatch")


def _st_2_h2_prod_hygiene() -> None:
    clean = (
        "// #![allow(dead_code)] simulate_timeout\n"
        "/* nested /* comment */ #![allow(unused)] simulate_crash */\n"
        'const DOC: &str = "never use simulate_error or #![allow(dead_code)]";\n'
        'const RAW: &str = r#"#![allow(unused)] simulate_raw"#;\n'
        "#![allow(unexpected_cfgs)]\n"
        "pub fn healthy() {}\n"
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    fn simulate_network_partition() {}\n"
        "}\n"
    )
    _assert(check_h2_prod_hygiene_text("crates/fabushi_harness/src/a.rs", clean) == [], "H2 false positive on clean")

    bad_cases = (
        "#![allow(dead_code)]\npub fn f() {}\n",
        "#![allow(clippy::all, unused)]\npub fn f() {}\n",
        "pub struct Config { pub simulate_failure: bool }\n",
        "pub fn simulate_latency_ms() -> u64 { 0 }\n",
    )
    for bad in bad_cases:
        errs = check_h2_prod_hygiene_text("crates/fabushi_harness/src/bad.rs", bad)
        _assert(len(errs) == 1, f"H2 missed synthetic violation: {bad!r} -> {errs}")


def _st_3_h3_no_ephemeral_keyring() -> None:
    clean = (
        "// Never call InMemoryKeyringProvider::generate_available()\n"
        'const ERR: &str = "InMemoryKeyringProvider::generate_available() disabled";\n'
        "pub fn open_vault() {}\n"
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    fn t() { let _ = InMemoryKeyringProvider::generate_available(); }\n"
        "}\n"
    )
    _assert(check_h3_no_ephemeral_keyring_text("crates/orca_ide/src/facade.rs", clean) == [], "H3 false positive")

    bad = "pub fn open() { let _k = InMemoryKeyringProvider::generate_available(); }\n"
    errs = check_h3_no_ephemeral_keyring_text("crates/fabushi_harness/src/vault.rs", bad)
    _assert(len(errs) == 1 and ":1:" in errs[0], f"H3 missed violation: {errs}")


def _st_4_h4_no_fake_ax_or_llm() -> None:
    clean_ax = (
        "// Removed default_app_ax_nodes\n"
        'const MSG: &str = "default_app_ax_nodes removed";\n'
        "#[cfg(test)]\n"
        "fn default_app_ax_nodes() -> Vec<()> { vec![] }\n"
    )
    _assert(check_h4_no_fake_ax_text("crates/orca_ide/src/system_services.rs", clean_ax) == [], "H4 AX false positive")
    _assert(
        len(
            check_h4_no_fake_ax_text(
                "crates/orca_ide/src/system_services.rs",
                "fn default_app_ax_nodes() -> Vec<()> { vec![] }\n",
            )
        )
        == 1,
        "H4 missed default_app_ax_nodes",
    )

    clean_llm = (
        "// Never fall back to synthesize_turn_answer\n"
        'const NOTE: &str = "synthesize_turn_answer is banned";\n'
        "#[cfg(test)]\n"
        "mod tests { fn synthesize_turn_answer() {} }\n"
    )
    _assert(
        check_h4_no_fake_llm_text("crates/fabushi_harness/src/engine/runner.rs", clean_llm) == [],
        "H4 LLM false positive",
    )
    _assert(
        len(
            check_h4_no_fake_llm_text(
                "crates/fabushi_harness/src/engine/runner.rs",
                "pub fn run() { let _ = synthesize_turn_answer(); }\n",
            )
        )
        == 1,
        "H4 missed synthesize_turn_answer",
    )


def _st_5_h5_cli_dep_isolation() -> None:
    clean_toml = (
        "[package]\nname = \"gpui_telegram_cli\"\n\n"
        "[dependencies]\n"
        "# gpui_telegram_desktop = { workspace = true }\n"
        "fabushi_ui_specs = { workspace = true }\n"
    )
    res_clean = check_h5_cli_cargo_toml("crates/gpui_telegram_cli/Cargo.toml", clean_toml)
    _assert(res_clean.passed and res_clean.status == "PASS", "H5 rejected clean CLI Cargo.toml")

    coupled_cases = (
        "[dependencies]\ngpui_telegram_desktop = { workspace = true }\n",
        "[dependencies]\ndesktop_alias = { package = \"gpui_telegram_desktop\", path = \"../gpui_telegram_desktop\" }\n",
        "[dependencies.gpui_telegram_desktop]\nworkspace = true\n",
        "[dev-dependencies]\ngpui_telegram_desktop = { workspace = true }\n",
    )
    for idx, bad_toml in enumerate(coupled_cases):
        res_strict = check_h5_cli_cargo_toml(
            "crates/gpui_telegram_cli/Cargo.toml", bad_toml, allow_pending_m4=False
        )
        _assert(not res_strict.passed and res_strict.status == "FAIL", f"H5 strict missed case #{idx}")

        res_pending = check_h5_cli_cargo_toml(
            "crates/gpui_telegram_cli/Cargo.toml", bad_toml, allow_pending_m4=True
        )
        _assert(
            res_pending.passed and res_pending.status == "PENDING_M4",
            f"H5 --allow-pending-m4 wrong status on case #{idx}",
        )


def _st_6_h6_agents_md_complete() -> None:
    empty = check_h6_agents_md_content(b"")
    _assert(not empty.passed and len(empty.violations) == 5, "H6 empty check wrong")

    short_with_anchors = (
        "fabushi_harness verify_ledger_closure.py check_opencode_guardrails.py clean_build_garbage.py"
    ).encode("utf-8")
    res_short = check_h6_agents_md_content(short_with_anchors)
    _assert(not res_short.passed and len(res_short.violations) == 1, "H6 missed < 1000 bytes")

    long_missing_anchor = ("x" * 1200 + " fabushi_harness verify_ledger_closure.py").encode("utf-8")
    res_missing = check_h6_agents_md_content(long_missing_anchor)
    _assert(not res_missing.passed and len(res_missing.violations) == 2, "H6 missed missing anchors")

    good = (
        "Fabushi governance:\n"
        + "fabushi_harness verify_ledger_closure.py check_opencode_guardrails.py clean_build_garbage.py\n"
        + ("governance rule line\n" * 60)
    ).encode("utf-8")
    res_good = check_h6_agents_md_content(good)
    _assert(res_good.passed and res_good.status == "PASS", "H6 rejected valid AGENTS.md")


def _st_7_h7_core_deps_wired() -> None:
    good_toml = (
        "[package]\nname = \"fabushi_harness\"\n\n"
        "[dependencies]\n"
        "opencode_core = { workspace = true }\n"
        "browser-policy = { workspace = true }\n"
        "bot-browser = { workspace = true }\n"
    )
    res_good = check_h7_harness_cargo_toml("crates/fabushi_harness/Cargo.toml", good_toml)
    _assert(res_good.passed and res_good.status == "PASS", "H7 rejected valid dependencies")

    # Commented-out or dev-dependencies-only must NOT pass H7.
    fake_toml = (
        "[dependencies]\n"
        "# opencode_core = { workspace = true }\n"
        "browser-policy = { workspace = true }\n\n"
        "[dev-dependencies]\n"
        "opencode_core = { workspace = true }\n"
        "bot-browser = { workspace = true }\n"
    )
    res_fake = check_h7_harness_cargo_toml("crates/fabushi_harness/Cargo.toml", fake_toml)
    _assert(not res_fake.passed and len(res_fake.violations) == 2, f"H7 accepted fake/dev deps: {res_fake}")


def run_self_tests() -> int:
    tests = (
        ("ST-0: Rust lexer, nested comments, raw strings & #[cfg(test)] stripping", _st_0_lexer_and_cfg_test),
        ("ST-1: H1 (fabushi_harness <= 800 lines ratchet)", _st_1_h1_file_size_ratchet),
        ("ST-2: H2 (Zero prod #![allow(dead_code|unused)] & simulate_* switches)", _st_2_h2_prod_hygiene),
        ("ST-3: H3 (Zero prod InMemoryKeyringProvider::generate_available())", _st_3_h3_no_ephemeral_keyring),
        ("ST-4: H4 (Zero prod default_app_ax_nodes & synthesize_turn_answer)", _st_4_h4_no_fake_ax_or_llm),
        ("ST-5: H5 (CLI isolation & --allow-pending-m4 transitional mode)", _st_5_h5_cli_dep_isolation),
        ("ST-6: H6 (Root AGENTS.md >= 1,000 bytes & 4 governance anchors)", _st_6_h6_agents_md_complete),
        ("ST-7: H7 (fabushi_harness prod deps on opencode_core/browser-policy/bot-browser)", _st_7_h7_core_deps_wired),
    )
    t0 = time.monotonic()
    failures = 0
    print("[check_fabushi_harness_guardrails] Running --self-test suite...")
    for name, fn in tests:
        try:
            fn()
            print(f"  [PASS] {name}")
        except Exception as exc:  # noqa: BLE001
            failures += 1
            print(f"  [FAIL] {name}: {exc}")
    elapsed = time.monotonic() - t0
    passed = len(tests) - failures
    print(
        f"[check_fabushi_harness_guardrails] Self-test summary: {passed}/{len(tests)} PASS in {elapsed:.3f}s"
    )
    return 0 if failures == 0 else 1


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def _parse_only_rules(raw: str | None) -> set[str] | None:
    if not raw:
        return None
    selected = {part.strip().upper() for part in raw.split(",") if part.strip()}
    unknown = sorted(selected - set(ALL_RULE_IDS))
    if unknown:
        raise argparse.ArgumentTypeError(
            f"Unknown rule ID(s): {', '.join(unknown)}. Valid IDs: {', '.join(ALL_RULE_IDS)}"
        )
    return selected


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Fabushi Harness architectural guardrails (H1-H7)"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run in-memory unit checks proving all 7 rules catch violations & pass clean code",
    )
    parser.add_argument(
        "--allow-pending-m4",
        action="store_true",
        help="Report H5 (CLI -> Desktop decoupling) as non-blocking PENDING_M4 before m4-cli-decouple merges",
    )
    parser.add_argument(
        "--only",
        type=str,
        default=None,
        help="Comma-separated subset of rules to run (e.g. H1,H2,H6,H7)",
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

    try:
        selected = _parse_only_rules(args.only)
    except argparse.ArgumentTypeError as exc:
        parser.error(str(exc))
        return 2

    t0 = time.monotonic()
    repo_root = args.repo_root.resolve()
    results = run_rules(
        repo_root,
        allow_pending_m4=args.allow_pending_m4,
        selected_rules=selected,
    )
    elapsed = time.monotonic() - t0
    all_passed = all(r.passed for r in results)

    if args.json:
        payload = {
            "passed": all_passed,
            "allow_pending_m4": args.allow_pending_m4,
            "elapsed_secs": round(elapsed, 4),
            "rules": [dataclasses.asdict(r) for r in results],
        }
        print(json.dumps(payload, indent=2))
        return 0 if all_passed else 1

    mode_label = "transitional (--allow-pending-m4)" if args.allow_pending_m4 else "strict"
    print(f"[check_fabushi_harness_guardrails] Repository: {repo_root} (mode: {mode_label})")
    for res in results:
        print(f"  [{res.status}] {res.rule_id}: {res.title}")
        for d in res.details:
            print(f"         {d}")
        for n in res.notes:
            print(f"         [INFO] {n}")
        for v in res.violations:
            print(f"         [VIOLATION] {v}")

    strict_pass_count = sum(1 for r in results if r.status == "PASS")
    pending_count = sum(1 for r in results if r.status == "PENDING_M4")
    summary_suffix = f" (+ {pending_count} PENDING_M4)" if pending_count else ""
    print(
        f"[check_fabushi_harness_guardrails] Result: {strict_pass_count}/{len(results)} PASS{summary_suffix} in {elapsed:.3f}s"
    )
    return 0 if all_passed else 1


if __name__ == "__main__":
    sys.exit(main())
