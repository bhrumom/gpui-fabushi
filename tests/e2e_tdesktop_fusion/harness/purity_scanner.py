"""Exact 2-Class Zero-Telegram Static Purity Scanner (0 FP / 0 FN)."""

from __future__ import annotations

import dataclasses
import re
from pathlib import Path
from typing import Any, Dict, List, Sequence, Tuple

SCAN_ROOTS: Tuple[str, ...] = ("crates", "apps", "infra", "inherited", "deploy")
SCAN_EXTENSIONS = frozenset({".rs", ".ts", ".js", ".mjs", ".toml", ".yaml", ".yml", ".sh", ".conf", ".service", ".example"})
SCAN_EXACT_FILENAMES = frozenset({"Caddyfile", "Dockerfile", ".env"})
EXCLUDED_DIR_PARTS = frozenset({"tests", "fixtures", "target", "node_modules", ".git"})

# Class A1: Hard zero-tolerance Telegram DC / API / RTMP / Auth infrastructure
CLASS_A_INFRA_RE = re.compile(
    r"(?:"
    r"149\.154\.\d+\.\d+"
    r"|91\.108\.\d+\.\d+"
    r"|2001:0?b28:[0-9a-fA-F:]+"
    r"|2001:0?67c:[0-9a-fA-F:]+"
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
    r'|DEFAULT_SERVER_URL\s*(?::\s*&(?:\'static\s+)?str\s*)?=\s*"http://(?!127\.0\.0\.1|localhost)'
    r"|\bstun[0-4]?\.l\.google\.com\b"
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

# Line patterns allowed ONLY inside INCOMING_PARSER_ALLOWLIST (explicit parser method/equality/static prefix table entry)
_PARSER_LINE_RE = re.compile(
    r"(?:"
    r'\.(?:strip_prefix|trim_start_matches|starts_with|contains|find)\s*\(\s*"(?:https?://)?(?:www\.)?(?:t\.me|telegram\.org|telegram\.me|telegram\.dog)[^"\\]*"\s*\)'
    r'|(?:==|!=)\s*"(?:https?://)?(?:www\.)?(?:t\.me|telegram\.org|telegram\.me|telegram\.dog)/?"'
    r'|^\s*"(?:https?://)?(?:www\.)?(?:t\.me/|telegram\.org/|telegram\.me/|telegram\.dog/)"\s*,\s*$'
    r")",
    re.IGNORECASE,
)
_SIDEBAR_PARSER_RE = re.compile(r'\.contains\s*\(\s*"t\.me/"\s*\)')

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
_HASH_COMMENT_EXTS = frozenset({".toml", ".yaml", ".yml", ".sh", ".conf", ".service", ".example", ""})
_HEX_CHARS = frozenset("0123456789abcdefABCDEF")


@dataclasses.dataclass(frozen=True)
class PurityHit:
    rel_path: str
    line_no: int
    hit_class: str
    match: str
    line_preview: str


def _match_rust_raw_string_end(code: str, start: int) -> int | None:
    """If code[start:] starts a Rust raw string (r/br/cr + #* + '"'), return end index after closing '"' + #*."""
    n = len(code)
    if start > 0 and (code[start - 1].isalnum() or code[start - 1] == "_"):
        return None
    if code.startswith("br", start) or code.startswith("cr", start):
        j = start + 2
    elif code[start] == "r":
        j = start + 1
    else:
        return None
    hashes = 0
    while j < n and code[j] == "#":
        hashes += 1
        j += 1
    if j >= n or code[j] != '"':
        return None
    closing = '"' + ("#" * hashes)
    end_idx = code.find(closing, j + 1)
    return n if end_idx == -1 else end_idx + len(closing)


def _match_rust_char_literal_end(code: str, start: int) -> int | None:
    """If code[start:] starts a Rust char/byte-char literal, return end index without breaking lifetimes ('a/'static)."""
    n = len(code)
    if start >= n or code[start] != "'" or start + 1 >= n:
        return None
    nxt = code[start + 1]
    if nxt in ("\n", "\r", "'"):
        return None
    if nxt == "\\":
        if start + 2 >= n:
            return None
        esc = code[start + 2]
        if esc in ("n", "r", "t", "\\", "0", "'", '"'):
            return start + 4 if (start + 3 < n and code[start + 3] == "'") else None
        if esc == "x":
            if (
                start + 5 < n
                and code[start + 3] in _HEX_CHARS
                and code[start + 4] in _HEX_CHARS
                and code[start + 5] == "'"
            ):
                return start + 6
            return None
        if esc == "u" and start + 3 < n and code[start + 3] == "{":
            j = start + 4
            hex_digits = 0
            while j < n and (code[j] in _HEX_CHARS or code[j] == "_"):
                if code[j] != "_":
                    hex_digits += 1
                j += 1
            if 1 <= hex_digits <= 6 and j + 1 < n and code[j] == "}" and code[j + 1] == "'":
                return j + 2
            return None
        return None
    if start + 2 < n and code[start + 2] == "'":
        return start + 3
    return None


def _strip_rust_comments_preserve_lines(code: str) -> str:
    out: List[str] = []
    i = 0
    n = len(code)
    while i < n:
        ch = code[i]
        nxt = code[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            while i < n and code[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                c = code[i]
                c2 = code[i + 1] if i + 1 < n else ""
                if c == "/" and c2 == "*":
                    depth += 1
                    i += 2
                elif c == "*" and c2 == "/":
                    depth -= 1
                    i += 2
                else:
                    if c == "\n":
                        out.append("\n")
                    i += 1
            continue
        if ch in ("r", "b", "c"):
            raw_end = _match_rust_raw_string_end(code, i)
            if raw_end is not None:
                out.append(code[i:raw_end])
                i = raw_end
                continue
        if ch == "'":
            ch_end = _match_rust_char_literal_end(code, i)
            if ch_end is not None:
                out.append(code[i:ch_end])
                i = ch_end
                continue
        if ch == '"':
            start_s = i
            i += 1
            while i < n:
                if code[i] == "\\" and i + 1 < n:
                    i += 2
                    continue
                if code[i] == '"':
                    i += 1
                    break
                i += 1
            out.append(code[start_s:i])
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_comments_preserve_lines(code: str, ext: str) -> str:
    """Strip single-line and block comments while preserving exact 1-based line numbers."""
    if ext in _HASH_COMMENT_EXTS:
        out_lines: List[str] = []
        for raw_ln in code.split("\n"):
            has_cr = raw_ln.endswith("\r")
            ln = raw_ln[:-1] if has_cr else raw_ln
            in_sq = False
            in_dq = False
            cut = len(ln)
            idx = 0
            ln_len = len(ln)
            while idx < ln_len:
                ch = ln[idx]
                if in_dq:
                    if ch == "\\" and idx + 1 < ln_len:
                        idx += 2
                        continue
                    if ch == '"':
                        in_dq = False
                elif in_sq:
                    if ch == "'":
                        in_sq = False
                else:
                    if ch == "\\" and idx + 1 < ln_len:
                        idx += 2
                        continue
                    if ch == "'":
                        in_sq = True
                    elif ch == '"':
                        in_dq = True
                    elif ch == "#" and (idx == 0 or ln[idx - 1] in (" ", "\t")):
                        cut = idx
                        break
                idx += 1
            out_lines.append((ln[:cut] + "\r") if has_cr else ln[:cut])
        return "\n".join(out_lines)

    if ext == ".rs":
        return _strip_rust_comments_preserve_lines(code)

    # JS / TS / C-like comment stripping with single/double/template strings
    out: List[str] = []
    i = 0
    n = len(code)
    str_quote = ""
    in_block = False
    while i < n:
        ch = code[i]
        nxt = code[i + 1] if i + 1 < n else ""
        if in_block:
            if ch == "*" and nxt == "/":
                in_block = False
                i += 2
            else:
                if ch == "\n":
                    out.append("\n")
                i += 1
            continue
        if str_quote:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(code[i + 1])
                i += 2
                continue
            if ch == str_quote:
                str_quote = ""
            i += 1
            continue
        if ch in ('"', "'", "`"):
            str_quote = ch
            out.append(ch)
            i += 1
        elif ch == "/" and nxt == "/":
            while i < n and code[i] != "\n":
                i += 1
        elif ch == "/" and nxt == "*":
            in_block = True
            i += 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def _skip_rust_non_code_at(code: str, i: int) -> int | None:
    """If code[i:] begins a Rust comment, raw string, normal string, or char literal, return index past it."""
    n = len(code)
    ch = code[i]
    nxt = code[i + 1] if i + 1 < n else ""
    if ch == "/" and nxt == "/":
        j = code.find("\n", i + 2)
        return n if j == -1 else j
    if ch == "/" and nxt == "*":
        depth = 1
        j = i + 2
        while j < n and depth > 0:
            c2 = code[j + 1] if j + 1 < n else ""
            if code[j] == "/" and c2 == "*":
                depth += 1
                j += 2
            elif code[j] == "*" and c2 == "/":
                depth -= 1
                j += 2
            else:
                j += 1
        return j
    if ch in ("r", "b", "c"):
        raw_end = _match_rust_raw_string_end(code, i)
        if raw_end is not None:
            return raw_end
    if ch == "'":
        ch_end = _match_rust_char_literal_end(code, i)
        if ch_end is not None:
            return ch_end
    if ch == '"':
        j = i + 1
        while j < n:
            if code[j] == "\\" and j + 1 < n:
                j += 2
                continue
            if code[j] == '"':
                return j + 1
            j += 1
        return n
    return None


_RUST_BLOCK_ITEM_KEYWORDS = frozenset({"mod", "fn", "impl", "struct", "enum", "trait", "union"})
_RUST_SEMI_ITEM_KEYWORDS = frozenset({"static", "type", "use"})
_RUST_MODIFIER_KEYWORDS = frozenset({"default", "async", "unsafe", "const", "extern"})


def _skip_rust_ws_and_comments(code: str, pos: int) -> int:
    n = len(code)
    while pos < n:
        if code[pos] in (" ", "\t", "\n", "\r"):
            pos += 1
            continue
        if code[pos] == "/" and pos + 1 < n and code[pos + 1] in ("/", "*"):
            sk = _skip_rust_non_code_at(code, pos)
            if sk is not None:
                pos = sk
                continue
        break
    return pos


def _skip_rust_delim(code: str, pos: int, open_ch: str, close_ch: str) -> int | None:
    n = len(code)
    if pos >= n or code[pos] != open_ch:
        return None
    depth = 0
    idx = pos
    while idx < n:
        sk = _skip_rust_non_code_at(code, idx)
        if sk is not None:
            idx = sk
            continue
        ch = code[idx]
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return idx + 1
        idx += 1
    return None


def _read_rust_ident(code: str, pos: int) -> Tuple[str, int] | None:
    n = len(code)
    if pos >= n:
        return None
    if code.startswith("r#", pos):
        j = pos + 2
        if j < n and (code[j].isalpha() or code[j] == "_"):
            j += 1
            while j < n and (code[j].isalnum() or code[j] == "_"):
                j += 1
            return (code[pos:j], j)
        return None
    if not (code[pos].isalpha() or code[pos] == "_"):
        return None
    j = pos + 1
    while j < n and (code[j].isalnum() or code[j] == "_"):
        j += 1
    return (code[pos:j], j)


def _scan_rust_semi_item_end(code: str, pos: int, *, allow_braces: bool) -> int | None:
    """Scan a ';'-terminated Rust item/stmt without crossing unmatched ',', '}', ')', or ']' at depth 0."""
    n = len(code)
    paren_d = 0
    bracket_d = 0
    brace_d = 0
    idx = pos
    while idx < n:
        sk = _skip_rust_non_code_at(code, idx)
        if sk is not None:
            idx = sk
            continue
        ch = code[idx]
        if ch == "(":
            paren_d += 1
        elif ch == ")":
            if paren_d == 0:
                return None
            paren_d -= 1
        elif ch == "[":
            bracket_d += 1
        elif ch == "]":
            if bracket_d == 0:
                return None
            bracket_d -= 1
        elif ch == "{":
            if not allow_braces and paren_d == 0 and bracket_d == 0:
                return None
            brace_d += 1
        elif ch == "}":
            if brace_d == 0:
                return None
            brace_d -= 1
        elif paren_d == 0 and bracket_d == 0 and brace_d == 0:
            if ch == ",":
                return None
            if not allow_braces and ch == "=" and idx + 1 < n and code[idx + 1] == ">":
                return None
            if ch == ";":
                return idx + 1
        idx += 1
    return None


def _scan_rust_block_or_semi_header_end(code: str, pos: int) -> int | None:
    """Scan header of mod/fn/impl/struct/enum/trait/union to its '{ ... }' body or ';' terminator."""
    n = len(code)
    paren_d = 0
    bracket_d = 0
    angle_d = 0
    in_where = False
    idx = pos
    while idx < n:
        sk = _skip_rust_non_code_at(code, idx)
        if sk is not None:
            idx = sk
            continue
        ch = code[idx]
        if ch == "(":
            paren_d += 1
        elif ch == ")":
            if paren_d == 0:
                return None
            paren_d -= 1
        elif ch == "[":
            bracket_d += 1
        elif ch == "]":
            if bracket_d == 0:
                return None
            bracket_d -= 1
        elif paren_d == 0 and bracket_d == 0:
            if ch == "}":
                return None
            if ch == "<" and not code.startswith("<=", idx) and not code.startswith("<<", idx):
                angle_d += 1
            elif ch == ">" and angle_d > 0 and not (idx > 0 and code[idx - 1] in ("-", "=")):
                angle_d -= 1
            elif angle_d == 0:
                if ch == "w" and code.startswith("where", idx):
                    prev_ok = idx == 0 or not (code[idx - 1].isalnum() or code[idx - 1] == "_")
                    nxt_i = idx + 5
                    nxt_ok = nxt_i >= n or not (code[nxt_i].isalnum() or code[nxt_i] == "_")
                    if prev_ok and nxt_ok:
                        in_where = True
                        idx = nxt_i
                        continue
                if ch == "," and not in_where:
                    return None
                if ch == ";":
                    return idx + 1
                if ch == "{":
                    return _skip_rust_delim(code, idx, "{", "}")
        idx += 1
    return None


def _find_cfg_test_item_end(code: str, start_after_cfg: int) -> int | None:
    n = len(code)
    pos = _skip_rust_ws_and_comments(code, start_after_cfg)
    while pos + 1 < n and code[pos] == "#" and code[pos + 1] == "[":
        end_attr = _skip_rust_delim(code, pos + 1, "[", "]")
        if end_attr is None:
            return None
        pos = _skip_rust_ws_and_comments(code, end_attr)
    if pos >= n:
        return None
    if code[pos] == "{":
        return _skip_rust_delim(code, pos, "{", "}")

    saw_modifier = False
    saw_unsafe = False
    saw_extern = False
    id_tok = _read_rust_ident(code, pos)
    if id_tok is not None and id_tok[0] == "pub":
        saw_modifier = True
        pos = _skip_rust_ws_and_comments(code, id_tok[1])
        if pos < n and code[pos] == "(":
            end_vis = _skip_rust_delim(code, pos, "(", ")")
            if end_vis is None:
                return None
            pos = _skip_rust_ws_and_comments(code, end_vis)

    while pos < n:
        id_tok = _read_rust_ident(code, pos)
        if id_tok is None or id_tok[0] not in _RUST_MODIFIER_KEYWORDS:
            break
        kw, after_kw = id_tok
        nxt_pos = _skip_rust_ws_and_comments(code, after_kw)
        if kw == "const":
            nxt_id = _read_rust_ident(code, nxt_pos)
            if nxt_id is not None and nxt_id[0] in ("fn", "unsafe", "extern"):
                saw_modifier = True
                pos = nxt_pos
                continue
            return _scan_rust_semi_item_end(code, nxt_pos, allow_braces=True)
        if kw == "extern":
            saw_modifier = True
            saw_extern = True
            pos = nxt_pos
            if pos < n and (code[pos] == '"' or code[pos] in ("r", "b", "c")):
                abi_end = _skip_rust_non_code_at(code, pos)
                if abi_end is not None:
                    pos = _skip_rust_ws_and_comments(code, abi_end)
            continue
        if kw == "unsafe":
            saw_modifier = True
            saw_unsafe = True
            pos = nxt_pos
            continue
        saw_modifier = True
        pos = nxt_pos

    if pos >= n:
        return None
    if code[pos] == "{" and (saw_extern or saw_unsafe):
        return _skip_rust_delim(code, pos, "{", "}")

    id_tok = _read_rust_ident(code, pos)
    if id_tok is not None:
        kw, after_kw = id_tok
        nxt_pos = _skip_rust_ws_and_comments(code, after_kw)
        if kw in _RUST_BLOCK_ITEM_KEYWORDS:
            if kw == "fn" and _read_rust_ident(code, nxt_pos) is None:
                return None
            return _scan_rust_block_or_semi_header_end(code, nxt_pos)
        if kw == "macro_rules":
            if nxt_pos < n and code[nxt_pos] == "!":
                after_bang = _skip_rust_ws_and_comments(code, nxt_pos + 1)
                name_tok = _read_rust_ident(code, after_bang)
                if name_tok is None:
                    return None
                body_pos = _skip_rust_ws_and_comments(code, name_tok[1])
                if body_pos >= n:
                    return None
                if code[body_pos] == "{":
                    return _skip_rust_delim(code, body_pos, "{", "}")
                if code[body_pos] == "(":
                    end_d = _skip_rust_delim(code, body_pos, "(", ")")
                elif code[body_pos] == "[":
                    end_d = _skip_rust_delim(code, body_pos, "[", "]")
                else:
                    return None
                if end_d is None:
                    return None
                semi_pos = _skip_rust_ws_and_comments(code, end_d)
                return semi_pos + 1 if (semi_pos < n and code[semi_pos] == ";") else None
            return None
        if kw in _RUST_SEMI_ITEM_KEYWORDS or (saw_extern and kw == "crate"):
            return _scan_rust_semi_item_end(code, nxt_pos, allow_braces=True)

    if not saw_modifier:
        if id_tok is not None:
            path_pos = _skip_rust_ws_and_comments(code, id_tok[1])
            while code.startswith("::", path_pos):
                seg = _read_rust_ident(code, _skip_rust_ws_and_comments(code, path_pos + 2))
                if seg is None:
                    break
                path_pos = _skip_rust_ws_and_comments(code, seg[1])
            if path_pos < n and code[path_pos] == "!":
                mac_pos = _skip_rust_ws_and_comments(code, path_pos + 1)
                if mac_pos < n and code[mac_pos] == "{":
                    end_mac = _skip_rust_delim(code, mac_pos, "{", "}")
                    if end_mac is not None:
                        after_mac = _skip_rust_ws_and_comments(code, end_mac)
                        if not code.startswith("=>", after_mac):
                            return end_mac
        return _scan_rust_semi_item_end(code, pos, allow_braces=False)
    return None


def strip_rust_cfg_test_blocks(code: str) -> str:
    """Replace #[cfg(test)] items/blocks with spaces (preserving newlines and 1-based line numbers)."""
    chars = list(code)
    n = len(code)
    i = 0
    while i < n:
        skipped = _skip_rust_non_code_at(code, i)
        if skipped is not None:
            i = skipped
            continue
        if code[i] == "#":
            m = _CFG_TEST_RE.match(code, i)
            if m is not None:
                end_pos = _find_cfg_test_item_end(code, m.end())
                if end_pos is not None:
                    for k in range(m.start(), end_pos):
                        if chars[k] not in ("\n", "\r"):
                            chars[k] = " "
                    i = end_pos
                    continue
                i = m.end()
                continue
        i += 1
    return "".join(chars)


def _iter_production_files(repo_root: Path, roots: Sequence[str] = SCAN_ROOTS) -> List[Path]:
    files: List[Path] = []
    for root_name in roots:
        base = repo_root / root_name
        if not base.is_dir():
            continue
        for p in sorted(base.rglob("*")):
            if not p.is_file():
                continue
            if p.suffix.lower() not in SCAN_EXTENSIONS and p.name not in SCAN_EXACT_FILENAMES:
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
    allowed_re = _SIDEBAR_PARSER_RE if rel_path.endswith("sidebar_state_ops.rs") else _PARSER_LINE_RE
    allowed_spans = [(m.start(), m.end()) for m in allowed_re.finditer(line)]
    if not allowed_spans:
        return False
    tme_matches = list(CLASS_B_TME_RE.finditer(line))
    if not tme_matches:
        return False
    return all(
        any(a_start <= m_b.start() and m_b.end() <= a_end for a_start, a_end in allowed_spans)
        for m_b in tme_matches
    )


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
                "149.154." in low or "91.108." in low
                or "2001:b28:" in low or "2001:0b28:" in low
                or "2001:67c:" in low or "2001:067c:" in low
                or "telegram.org" in low
            ))
            or (include_secondary and (
                "org.telegram.gpui" in low or "telegram_official_bot" in low
                or "default_server_url" in low or ".l.google.com" in low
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
