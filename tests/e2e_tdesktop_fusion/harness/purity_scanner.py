"""Exact 2-Class Zero-Telegram Static Purity Scanner (0 FP / 0 FN)."""

from __future__ import annotations

import dataclasses
import re
from pathlib import Path
from typing import Any, Dict, List, Sequence, Tuple

SCAN_ROOTS: Tuple[str, ...] = ("crates", "apps", "infra", "inherited")
SCAN_EXTENSIONS = frozenset({".rs", ".ts", ".js", ".mjs", ".toml", ".yaml", ".yml", ".sh"})
EXCLUDED_DIR_PARTS = frozenset({"tests", "fixtures", "target", "node_modules", ".git"})

# Class A1: Hard zero-tolerance Telegram DC / API / RTMP / Auth infrastructure
CLASS_A_INFRA_RE = re.compile(
    r"(?:"
    r"149\.154\.\d+\.\d+"
    r"|91\.108\.\d+\.\d+"
    r"|2001:b28:[0-9a-fA-F:]+"
    r"|2001:67c:[0-9a-fA-F:]+"
    r"|api\.telegram\.org"
    r"|dns\.telegram\.org"
    r"|dc[0-9a-zA-Z\{\}\-_]*-rtmp\.telegram\.org"
    r"|rtmp\.telegram\.org"
    r"|cable\.auth\.telegram\.org"
    r"|core\.telegram\.org"
    r"|ads\.telegram\.org"
    r")",
    re.IGNORECASE,
)

# Class A2: Secondary hard zero-tolerance runtime leaks (non-loopback HTTP default, Google STUN, official IDs)
CLASS_A_SECONDARY_RE = re.compile(
    r"(?:"
    r"org\.telegram\.GPUI"
    r"|telegram_official_bot"
    r'|DEFAULT_SERVER_URL\s*(?::\s*&str\s*)?=\s*"http://(?!127\.0\.0\.1|localhost)'
    r"|stun:stun\.l\.google\.com"
    r")",
    re.IGNORECASE,
)

# Class B: Generated t.me / telegram.org links
CLASS_B_TME_RE = re.compile(
    r"(?:https?://t\.me/|(?<![a-zA-Z0-9_])t\.me/|telegram\.org)",
    re.IGNORECASE,
)

# Exact 13-file line-level incoming-parser allowlist (NEVER allowlists generator lines in mixed files!)
INCOMING_PARSER_ALLOWLIST = frozenset({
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

# Line patterns allowed ONLY inside INCOMING_PARSER_ALLOWLIST
_PARSER_LINE_RE = re.compile(
    r"(?:"
    r"\.(?:strip_prefix|trim_start_matches|starts_with|contains)\s*\("
    r'|^\s*"(?:https?://)?(?:www\.)?(?:t\.me/|telegram\.org|telegram\.me|telegram\.dog)'
    r")",
    re.IGNORECASE,
)

# Generator / outbound sink indicators that ALWAYS disqualify allowlisting even in mixed files
_GENERATOR_SINK_RE = re.compile(
    r"(?:"
    r"format!\s*\("
    r"|action_url|relying_party_id|api_url|appeal_url|boost_link"
    r"|\blink\s*:|\burl\s*:|\blet\s+link\b|\blet\s+link_url\b|\blet\s+endpoint_url\b"
    r")",
    re.IGNORECASE,
)

_CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")


@dataclasses.dataclass(frozen=True)
class PurityHit:
    rel_path: str
    line_no: int
    hit_class: str
    match: str
    line_preview: str


def strip_comments_preserve_lines(code: str, ext: str) -> str:
    """Strip single-line and block comments while preserving exact 1-based line numbers."""
    if ext in (".toml", ".yaml", ".yml", ".sh"):
        out_lines: List[str] = []
        for ln in code.splitlines():
            in_sq = False
            in_dq = False
            cut = len(ln)
            for idx, ch in enumerate(ln):
                if ch == "'" and not in_dq:
                    in_sq = not in_sq
                elif ch == '"' and not in_sq:
                    in_dq = not in_dq
                elif ch == "#" and not in_sq and not in_dq:
                    cut = idx
                    break
            out_lines.append(ln[:cut])
        return "\n".join(out_lines)

    out: List[str] = []
    i = 0
    n = len(code)
    in_str = False
    block_depth = 0
    while i < n:
        ch = code[i]
        nxt = code[i + 1] if i + 1 < n else ""
        if block_depth > 0:
            if ch == "/" and nxt == "*":
                block_depth += 1
                i += 2
            elif ch == "*" and nxt == "/":
                block_depth -= 1
                i += 2
            else:
                if ch == "\n":
                    out.append("\n")
                i += 1
            continue
        if in_str:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(code[i + 1])
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
            out.append(ch)
            i += 1
        elif ch == "/" and nxt == "/":
            while i < n and code[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            block_depth = 1
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def strip_rust_cfg_test_blocks(code: str) -> str:
    """Replace balanced-brace #[cfg(test)] items with newlines to preserve line numbering."""
    chars = list(code)
    n = len(chars)
    for m in _CFG_TEST_RE.finditer(code):
        pos = m.end()
        # Find opening '{' or ';' for the annotated item
        while pos < n and chars[pos] not in ("{", ";"):
            pos += 1
        if pos >= n or chars[pos] == ";":
            continue
        depth = 0
        in_str = False
        idx = pos
        while idx < n:
            c = chars[idx]
            if in_str:
                if c == "\\" and idx + 1 < n:
                    idx += 2
                    continue
                if c == '"':
                    in_str = False
            else:
                if c == '"':
                    in_str = True
                elif c == "{":
                    depth += 1
                elif c == "}":
                    depth -= 1
                    if depth == 0:
                        for k in range(m.start(), idx + 1):
                            if chars[k] != "\n":
                                chars[k] = " "
                        break
            idx += 1
    return "".join(chars)


def _iter_production_files(repo_root: Path, roots: Sequence[str] = SCAN_ROOTS) -> List[Path]:
    files: List[Path] = []
    for root_name in roots:
        base = repo_root / root_name
        if not base.is_dir():
            continue
        for p in sorted(base.rglob("*")):
            if not p.is_file() or p.suffix.lower() not in SCAN_EXTENSIONS:
                continue
            rel_parts = p.relative_to(repo_root).parts
            if any(part in EXCLUDED_DIR_PARTS for part in rel_parts):
                continue
            fname = p.name
            if fname.endswith("_tests.rs") or fname.endswith("_test.rs") or fname.startswith("test_"):
                continue
            files.append(p)
    return files


def _is_allowlisted_class_b_line(rel_path: str, line: str) -> bool:
    if rel_path not in INCOMING_PARSER_ALLOWLIST:
        return False
    if _GENERATOR_SINK_RE.search(line):
        return False
    if rel_path.endswith("sidebar_state_ops.rs"):
        return bool(re.search(r'\.contains\s*\(\s*"t\.me/"\s*\)', line))
    return bool(_PARSER_LINE_RE.search(line))


def scan_zero_telegram_purity(
    repo_root: Path,
    *,
    include_class_a: bool = True,
    include_secondary: bool = True,
    include_class_b: bool = True,
) -> Dict[str, Any]:
    """Scan non-test workspace source files for Telegram infrastructure or generated t.me leaks."""
    class_a_hits: List[PurityHit] = []
    secondary_hits: List[PurityHit] = []
    class_b_hits: List[PurityHit] = []
    files = _iter_production_files(repo_root)

    for path in files:
        rel = path.relative_to(repo_root).as_posix()
        try:
            raw = path.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        low = raw.lower()
        has_candidate = (
            (include_class_a and (
                "149.154." in low or "91.108." in low or "2001:b28:" in low
                or "2001:67c:" in low or "telegram.org" in low
            ))
            or (include_secondary and (
                "org.telegram.gpui" in low or "telegram_official_bot" in low
                or "default_server_url" in low or "stun.l.google.com" in low
            ))
            or (include_class_b and ("t.me/" in low or "telegram.org" in low))
        )
        if not has_candidate:
            continue
        cleaned = strip_comments_preserve_lines(raw, path.suffix.lower())
        if path.suffix.lower() == ".rs":
            cleaned = strip_rust_cfg_test_blocks(cleaned)
        for line_no, line in enumerate(cleaned.splitlines(), start=1):
            if not line.strip():
                continue
            if include_class_a:
                m_a = CLASS_A_INFRA_RE.search(line)
                if m_a:
                    class_a_hits.append(PurityHit(rel, line_no, "CLASS_A_INFRA", m_a.group(0), line.strip()[:160]))
            if include_secondary:
                m_s = CLASS_A_SECONDARY_RE.search(line)
                if m_s:
                    secondary_hits.append(PurityHit(rel, line_no, "CLASS_A_SECONDARY", m_s.group(0), line.strip()[:160]))
            if include_class_b:
                m_b = CLASS_B_TME_RE.search(line)
                if m_b and not _is_allowlisted_class_b_line(rel, line):
                    class_b_hits.append(PurityHit(rel, line_no, "CLASS_B_GENERATED_LINK", m_b.group(0), line.strip()[:160]))

    return {
        "scanned_files": len(files),
        "class_a_infra": class_a_hits,
        "class_a_secondary": secondary_hits,
        "class_b_generated": class_b_hits,
        "total_violations": len(class_a_hits) + len(secondary_hits) + len(class_b_hits),
    }
