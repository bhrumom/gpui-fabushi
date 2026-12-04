"""Pure-stdlib cryptographic, billing, streaming, policy, and protocol reference oracles for OC-E2E."""

from __future__ import annotations

import base64
import fnmatch
import hashlib
import hmac
import json
import posixpath
import re
import sys
import time
import urllib.parse
import uuid
from collections import deque
from decimal import Decimal, ROUND_HALF_EVEN
from typing import Any, Dict, List, Optional, Sequence, Tuple

sys.dont_write_bytecode = True

GO_ROLLING_CAP_PPM: int = 200_000
GO_WEEKLY_CAP_PPM: int = 500_000
GO_MONTHLY_CAP_PPM: int = 1_000_000

_WINDOWS_DOS_DEVICES = frozenset({
    "con", "prn", "aux", "nul",
    "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9",
    "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    "com\u00b9", "com\u00b2", "com\u00b3",
    "lpt\u00b9", "lpt\u00b2", "lpt\u00b3",
})

_ENCODED_TRAVERSAL_RE = re.compile(r"(?:%2f|%5c|%00)", re.IGNORECASE)


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def compute_stripe_signature(payload: bytes, secret: str, timestamp: int) -> str:
    """Build a Stripe-Signature header (`t=<ts>,v1=<hex>`) using HMAC-SHA256."""
    if not isinstance(payload, (bytes, bytearray)):
        raise TypeError("payload must be bytes")
    if not isinstance(secret, str) or not secret:
        raise ValueError("secret must be a non-empty string")
    signed = f"{int(timestamp)}.".encode("utf-8") + bytes(payload)
    digest = hmac.new(secret.encode("utf-8"), signed, hashlib.sha256).hexdigest()
    return f"t={int(timestamp)},v1={digest}"


def verify_stripe_signature(
    payload: bytes,
    sig_header: str,
    secret: str,
    now_ts: int,
    tolerance_sec: int = 300,
) -> bool:
    """Verify a Stripe-Signature header with constant-time HMAC-SHA256 and timestamp tolerance."""
    if not isinstance(payload, (bytes, bytearray)) or not sig_header or not secret:
        return False
    if tolerance_sec < 0:
        return False
    timestamp: Optional[int] = None
    v1_sigs: List[str] = []
    for part in sig_header.split(","):
        item = part.strip()
        if "=" not in item:
            continue
        k, v = item.split("=", 1)
        k = k.strip()
        v = v.strip()
        if k == "t":
            if not v.isdigit():
                return False
            timestamp = int(v)
        elif k == "v1" and v:
            v1_sigs.append(v)
    if timestamp is None or not v1_sigs:
        return False
    if abs(int(now_ts) - timestamp) > int(tolerance_sec):
        return False
    signed = f"{timestamp}.".encode("utf-8") + bytes(payload)
    expected = hmac.new(secret.encode("utf-8"), signed, hashlib.sha256).hexdigest()
    return any(hmac.compare_digest(expected, cand) for cand in v1_sigs)


def compute_pkce_s256(verifier: str) -> str:
    """Compute RFC 7636 S256 PKCE code_challenge from code_verifier."""
    if not isinstance(verifier, str) or not verifier:
        raise ValueError("PKCE verifier must be a non-empty string")
    digest = hashlib.sha256(verifier.encode("ascii")).digest()
    return _b64url(digest)


def validate_pasted_oauth_redirect(
    redirect_url: str,
    expected_state: str,
) -> Tuple[str, Optional[str], Optional[str]]:
    """Validate a pasted OAuth redirect URL without aborting pending attempt on wrong state.

    Returns one of:
      ("ok", code, None)
      ("provider_error", None, error_message)
      ("reject_paste_keep_pending", None, reason)
    """
    if not isinstance(redirect_url, str) or not redirect_url.strip():
        return ("reject_paste_keep_pending", None, "empty_url")
    if not isinstance(expected_state, str) or not expected_state:
        return ("reject_paste_keep_pending", None, "missing_expected_state")
    try:
        parsed = urllib.parse.urlparse(redirect_url.strip())
    except ValueError:
        return ("reject_paste_keep_pending", None, "malformed_url")
    if parsed.scheme.lower() not in ("http", "https") or not parsed.hostname:
        return ("reject_paste_keep_pending", None, "invalid_scheme_or_host")

    params = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
    state_vals = params.get("state") or []
    actual_state = state_vals[0] if state_vals else ""
    if not actual_state or not hmac.compare_digest(actual_state, expected_state):
        return ("reject_paste_keep_pending", None, "state_mismatch")

    err_vals = params.get("error") or []
    if err_vals and err_vals[0]:
        err_code = err_vals[0]
        desc_vals = params.get("error_description") or []
        desc = desc_vals[0] if desc_vals and desc_vals[0] else ""
        msg = f"{err_code}: {desc}" if desc else err_code
        return ("provider_error", None, msg)

    code_vals = params.get("code") or []
    code = code_vals[0].strip() if code_vals else ""
    if not code:
        return ("reject_paste_keep_pending", None, "missing_code")
    return ("ok", code, None)


def compute_credit_fee_micros(amount_micros: int) -> int:
    """Compute transparent credit processing fee: round(amount * 0.046) + 310_000 micros."""
    if not isinstance(amount_micros, int) or isinstance(amount_micros, bool) or amount_micros < 0:
        raise ValueError(f"amount_micros must be a non-negative int, got {amount_micros!r}")
    pct = (Decimal(amount_micros) * Decimal("0.046")).to_integral_value(rounding=ROUND_HALF_EVEN)
    return int(pct) + 310_000


def evaluate_go_windows(
    rolling_ppm: int,
    weekly_ppm: int,
    monthly_ppm: int,
    delta_ppm: int,
    extra_usage_enabled: bool,
    credit_balance_micros: int,
    delta_cost_micros: int,
) -> Dict[str, Any]:
    """Evaluate 5h rolling (20%), weekly (50%), monthly (100%) Go caps and Extra Usage credit overflow."""
    for name, val in (
        ("rolling_ppm", rolling_ppm),
        ("weekly_ppm", weekly_ppm),
        ("monthly_ppm", monthly_ppm),
        ("delta_ppm", delta_ppm),
        ("credit_balance_micros", credit_balance_micros),
        ("delta_cost_micros", delta_cost_micros),
    ):
        if val < 0:
            raise ValueError(f"{name} must be >= 0, got {val}")

    next_rolling = rolling_ppm + delta_ppm
    next_weekly = weekly_ppm + delta_ppm
    next_monthly = monthly_ppm + delta_ppm

    exceeded_window: Optional[str] = None
    if next_rolling > GO_ROLLING_CAP_PPM:
        exceeded_window = "rolling"
    elif next_weekly > GO_WEEKLY_CAP_PPM:
        exceeded_window = "weekly"
    elif next_monthly > GO_MONTHLY_CAP_PPM:
        exceeded_window = "monthly"

    if exceeded_window is None:
        return {
            "allowed": True,
            "http_status": 200,
            "billing_source": "go",
            "limit_name": None,
            "error_code": None,
            "charged_micros": 0,
            "new_credit_balance_micros": credit_balance_micros,
            "new_rolling_ppm": next_rolling,
            "new_weekly_ppm": next_weekly,
            "new_monthly_ppm": next_monthly,
        }

    if not extra_usage_enabled:
        return {
            "allowed": False,
            "http_status": 429,
            "billing_source": "go",
            "limit_name": exceeded_window,
            "error_code": "provider.go-limit",
            "charged_micros": 0,
            "new_credit_balance_micros": credit_balance_micros,
            "new_rolling_ppm": rolling_ppm,
            "new_weekly_ppm": weekly_ppm,
            "new_monthly_ppm": monthly_ppm,
        }

    if credit_balance_micros <= 0:
        return {
            "allowed": False,
            "http_status": 402,
            "billing_source": "balance",
            "limit_name": exceeded_window,
            "error_code": "insufficient_funds",
            "charged_micros": 0,
            "new_credit_balance_micros": 0,
            "new_rolling_ppm": rolling_ppm,
            "new_weekly_ppm": weekly_ppm,
            "new_monthly_ppm": monthly_ppm,
        }

    # Zero-negative-balance clamping: never charge more than available balance
    charged = min(delta_cost_micros, credit_balance_micros)
    new_balance = max(0, credit_balance_micros - charged)
    return {
        "allowed": True,
        "http_status": 200,
        "billing_source": "balance",
        "limit_name": exceeded_window,
        "error_code": None,
        "charged_micros": charged,
        "new_credit_balance_micros": new_balance,
        "new_rolling_ppm": rolling_ppm,
        "new_weekly_ppm": weekly_ppm,
        "new_monthly_ppm": monthly_ppm,
    }


def _utf8_floor_boundary(raw: bytes, limit: int) -> int:
    pos = max(0, min(limit, len(raw)))
    while pos > 0 and (raw[pos] & 0xC0) == 0x80 if pos < len(raw) else False:
        pos -= 1
    return pos


def _find_dangling_markdown_cut(prefix: str, full_text: str) -> int:
    """Return index to trim prefix back to if an inline Markdown token is dangling/unclosed."""
    n = len(prefix)
    in_fence = False
    in_code = False
    code_start = -1
    bold_open = -1
    link_open = -1
    i = 0

    while i < n:
        ch = prefix[i]
        # Track triple-backtick fences at start of line
        if (i == 0 or prefix[i - 1] == "\n") and prefix.startswith("```", i) and not in_code:
            in_fence = not in_fence
            i += 3
            continue
        if in_fence:
            i += 1
            continue
        if ch == "\\" and i + 1 < n and not in_code:
            i += 2
            continue
        if ch == "`":
            if not in_code:
                in_code = True
                code_start = i
            else:
                in_code = False
                code_start = -1
            i += 1
            continue
        if in_code:
            i += 1
            continue
        if prefix.startswith("**", i):
            if bold_open == -1:
                bold_open = i
            else:
                bold_open = -1
            i += 2
            continue
        if ch == "[":
            if link_open == -1:
                link_open = i
            i += 1
            continue
        if ch == "]" and link_open != -1:
            if i + 1 < n and prefix[i + 1] == "(":
                close_paren = prefix.find(")", i + 2)
                if close_paren != -1:
                    link_open = -1
                    i = close_paren + 1
                    continue
                # Unclosed [label](url...
                return link_open
            elif i + 1 == n and full_text[i : i + 2] == "](":
                # Sliced right between ] and (
                return link_open
            else:
                link_open = -1
                i += 1
                continue
        i += 1

    cut = n
    if in_code and code_start >= 0:
        cut = min(cut, code_start)
    if bold_open >= 0:
        cut = min(cut, bold_open)
    if link_open >= 0:
        # Check if full text actually forms a markdown link from link_open
        rem = full_text[link_open:]
        if "](" in rem:
            cut = min(cut, link_open)
    # Trailing partial opener right before a multi-char token in full_text
    if cut == n and n > 0:
        if prefix.endswith("*") and n < len(full_text) and full_text[n] == "*":
            cut = n - 1
        elif prefix.endswith("``") and n < len(full_text) and full_text[n] == "`":
            cut = n - 2
        elif prefix.endswith("\\"):
            cut = n - 1
    return cut


def snap_markdown_stream_slice(text: str, target_bytes: int) -> str:
    """Slice streaming text safely at UTF-8 & Markdown boundaries without dangling **, `, or [label](url."""
    if not isinstance(text, str):
        raise TypeError("text must be str")
    if target_bytes <= 0:
        return ""
    raw = text.encode("utf-8")
    if target_bytes >= len(raw):
        return text
    pos = _utf8_floor_boundary(raw, target_bytes)
    prefix = raw[:pos].decode("utf-8")
    for _ in range(8):
        cut = _find_dangling_markdown_cut(prefix, text)
        if cut >= len(prefix):
            break
        prefix = prefix[:cut]
    return prefix


def flatten_codemode_calls(calls: Sequence[Dict[str, Any]], threshold: int = 10) -> Dict[str, Any]:
    """Collapse consecutive identical Code Mode execute tool calls; flatten 1..=threshold, else script."""
    if threshold < 1:
        raise ValueError("threshold must be >= 1")
    if not calls:
        return {
            "kind": "script",
            "reason": "empty",
            "calls": [],
            "distinct_count": 0,
            "early_exit": False,
        }

    collapsed: List[Dict[str, Any]] = []
    last_sig: Optional[Tuple[str, str]] = None
    for call in calls:
        name = str(call.get("name", ""))
        inp = call.get("input", {})
        inp_sig = json.dumps(inp, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
        sig = (name, inp_sig)
        if last_sig == sig and collapsed:
            collapsed[-1]["repeatCount"] += 1
            imgs = call.get("images")
            if isinstance(imgs, list) and imgs:
                collapsed[-1].setdefault("images", []).extend(imgs)
        else:
            if len(collapsed) >= threshold:
                return {
                    "kind": "script",
                    "reason": "threshold_exceeded",
                    "calls": [],
                    "distinct_count": len(collapsed) + 1,
                    "early_exit": True,
                }
            entry = dict(call)
            entry["repeatCount"] = 1
            if "images" in call and isinstance(call["images"], list):
                entry["images"] = list(call["images"])
            collapsed.append(entry)
            last_sig = sig

    return {
        "kind": "flattened",
        "reason": "within_threshold",
        "calls": collapsed,
        "distinct_count": len(collapsed),
        "early_exit": False,
    }


def compute_turn_tps(steps: Sequence[Dict[str, Any]]) -> Optional[float]:
    """Compute weighted turn TPS strictly from first_token -> streamed (excluding TTFT & tool wait)."""
    if not steps:
        return None
    total_tokens = 0
    total_elapsed_ms = 0.0
    for step in steps:
        if step.get("finished") is False:
            return None
        time_obj = step.get("time") if isinstance(step.get("time"), dict) else {}
        first_tok = step.get("first_token_ms", step.get("first_token", time_obj.get("firstToken")))
        streamed = step.get("streamed_ms", step.get("streamed", time_obj.get("streamed")))
        if first_tok is None or streamed is None:
            return None
        elapsed = float(streamed) - float(first_tok)
        if elapsed <= 0.0:
            return None
        tok_obj = step.get("tokens") if isinstance(step.get("tokens"), dict) else {}
        out_tok = step.get("output_tokens", tok_obj.get("output", 0))
        reason_tok = step.get("reasoning_tokens", tok_obj.get("reasoning", 0))
        step_tokens = int(out_tok or 0) + int(reason_tok or 0)
        if step_tokens < 0:
            return None
        total_tokens += step_tokens
        total_elapsed_ms += elapsed
    if total_elapsed_ms <= 0.0 or total_tokens <= 0:
        return None
    return total_tokens / (total_elapsed_ms / 1000.0)


def _has_dos_device_segment(path_str: str) -> Optional[str]:
    for raw_seg in path_str.replace("\\", "/").split("/"):
        seg = raw_seg.strip()
        if not seg:
            continue
        stem = seg.split(".", 1)[0].strip().lower()
        if stem in _WINDOWS_DOS_DEVICES:
            return raw_seg
    return None


def classify_browser_policy_url(
    url: str,
    workspace_root: str = "/workspace/proj",
    home_dir: str = "/home/user",
) -> Tuple[bool, str]:
    """Enforce BrowserPolicy URL confinement (ban file://, creds, traversal, DOS devices, $HOME)."""
    if not isinstance(url, str) or not url.strip():
        return (False, "Refusal::Blocked:empty_url")
    raw_url = url.strip()
    if "\x00" in raw_url or any(ord(ch) < 0x20 for ch in raw_url):
        return (False, "Refusal::Blocked:control_char")
    if _ENCODED_TRAVERSAL_RE.search(raw_url):
        return (False, "Refusal::Workspace:encoded_separator_or_nul")

    try:
        parsed = urllib.parse.urlparse(raw_url)
    except ValueError:
        return (False, "Refusal::Blocked:malformed_url")

    scheme = parsed.scheme.lower()
    if scheme == "file":
        return (False, "Refusal::Blocked:raw_file_scheme")
    if parsed.username is not None or parsed.password is not None or "@" in (parsed.netloc or ""):
        return (False, "Refusal::Credentials")

    decoded_path = urllib.parse.unquote(parsed.path or "")
    if "\\" in raw_url or "\\" in decoded_path:
        return (False, "Refusal::Workspace:backslash_forbidden")
    raw_segments = [seg for seg in decoded_path.split("/") if seg]
    if any(seg == ".." for seg in raw_segments):
        return (False, "Refusal::Workspace:path_traversal")

    dos_hit = _has_dos_device_segment(decoded_path)
    if dos_hit is not None:
        return (False, f"Refusal::Blocked:dos_device:{dos_hit}")

    if scheme == "oc-preview":
        norm_root = posixpath.normpath(workspace_root or "/")
        norm_home = posixpath.normpath(home_dir or "/home/user")
        if norm_root in ("/", "", "."):
            return (False, "Refusal::BroadWorkspace")
        if norm_root == norm_home:
            return (False, "Refusal::HomeWorkspace")
        rel = decoded_path.lstrip("/")
        resolved = posixpath.normpath(posixpath.join(norm_root, rel))
        if resolved != norm_root and not resolved.startswith(norm_root.rstrip("/") + "/"):
            return (False, "Refusal::Workspace:escape")
        return (True, "allowed_oc_preview")

    if scheme == "https":
        if not parsed.hostname:
            return (False, "Refusal::Web:missing_host")
        return (True, "allowed_https")

    if scheme == "http":
        host = (parsed.hostname or "").lower()
        if host in ("127.0.0.1", "localhost", "::1"):
            return (True, "allowed_loopback_http")
        return (False, "Refusal::Web:insecure_http")

    return (False, f"Refusal::Web:disallowed_scheme:{scheme or 'none'}")


def _wildcard_match(pattern: str, value: str, *, ignore_case: bool) -> bool:
    if ignore_case:
        return fnmatch.fnmatchcase(value.lower(), pattern.lower())
    return fnmatch.fnmatchcase(value, pattern)


def evaluate_permission_policy(
    action: str,
    resource: str,
    override_rules: Sequence[Dict[str, Any]],
    fallback_rules: Sequence[Dict[str, Any]],
    *,
    required: bool = False,
    auto_accept: bool = False,
    ignore_case: bool = True,
) -> Dict[str, Any]:
    """Evaluate override (last-match-wins) + fallback (settles ask only) + required/auto-accept floor."""
    decision = "ask"
    matched_source = "default"
    valid_effects = {"allow", "ask", "deny"}

    for rule in override_rules:
        r_act = str(rule.get("action", "*"))
        r_pat = str(rule.get("pattern", rule.get("resource", "*")))
        r_eff = str(rule.get("effect", rule.get("decision", "ask"))).lower()
        if r_eff not in valid_effects:
            raise ValueError(f"Invalid permission effect: {r_eff!r}")
        if _wildcard_match(r_act, action, ignore_case=ignore_case) and _wildcard_match(
            r_pat, resource, ignore_case=ignore_case
        ):
            decision = r_eff
            matched_source = "override"

    if decision == "ask":
        for rule in fallback_rules:
            r_act = str(rule.get("action", "*"))
            r_pat = str(rule.get("pattern", rule.get("resource", "*")))
            r_eff = str(rule.get("effect", rule.get("decision", "ask"))).lower()
            if r_eff not in valid_effects:
                raise ValueError(f"Invalid fallback permission effect: {r_eff!r}")
            if _wildcard_match(r_act, action, ignore_case=ignore_case) and _wildcard_match(
                r_pat, resource, ignore_case=ignore_case
            ):
                decision = r_eff
                matched_source = "fallback"

    auto_accepted = False
    blocked_auto_accept = False
    effective = decision
    if decision == "ask" and auto_accept:
        if required:
            effective = "ask"
            blocked_auto_accept = True
        else:
            effective = "allow"
            auto_accepted = True

    return {
        "decision": decision,
        "effective": effective,
        "auto_accepted": auto_accepted,
        "blocked_auto_accept": blocked_auto_accept,
        "required": bool(required),
        "matched_source": matched_source,
    }


def truncate_tool_output(
    text: str,
    max_lines: int = 2000,
    max_bytes: int = 51200,
) -> Tuple[str, bool]:
    """Truncate tool output by max_lines or max_bytes (whichever hits first) with no trailing newline."""
    if max_lines < 1 or max_bytes < 1:
        raise ValueError("max_lines and max_bytes must be >= 1")
    raw = text.encode("utf-8")
    lines = text.splitlines()
    if len(lines) <= max_lines and len(raw) <= max_bytes:
        return (text, False)

    out_lines: List[str] = []
    used_bytes = 0
    for idx, line in enumerate(lines):
        if idx >= max_lines:
            break
        sep_bytes = 1 if out_lines else 0
        line_bytes = line.encode("utf-8")
        if used_bytes + sep_bytes + len(line_bytes) > max_bytes:
            if not out_lines:
                rem = max_bytes
                cut = _utf8_floor_boundary(line_bytes, rem)
                out_lines.append(line_bytes[:cut].decode("utf-8"))
            break
        out_lines.append(line)
        used_bytes += sep_bytes + len(line_bytes)

    truncated = "\n".join(out_lines).rstrip("\r\n")
    return (truncated, True)


def toposort_overlay_layers(layers: Sequence[Tuple[str, Sequence[str]]]) -> List[str]:
    """Deterministic Kahn's topological sort of overlay layers; raises ValueError on cycles."""
    order_index: Dict[str, int] = {}
    deps_map: Dict[str, List[str]] = {}
    for idx, (name, deps) in enumerate(layers):
        if name in order_index:
            raise ValueError(f"Duplicate overlay layer: {name!r}")
        order_index[name] = idx
        deps_map[name] = list(deps)

    indegree: Dict[str, int] = {name: 0 for name in order_index}
    dependents: Dict[str, List[str]] = {name: [] for name in order_index}
    for name, deps in deps_map.items():
        seen_d = set()
        for dep in deps:
            if dep not in order_index:
                raise ValueError(f"Unknown overlay dependency {dep!r} referenced by {name!r}")
            if dep == name:
                raise ValueError(f"Overlay cycle detected: self-dependency on {name!r}")
            if dep not in seen_d:
                seen_d.add(dep)
                dependents[dep].append(name)
                indegree[name] += 1

    ready = deque(sorted((n for n, d in indegree.items() if d == 0), key=lambda x: order_index[x]))
    result: List[str] = []
    while ready:
        cur = ready.popleft()
        result.append(cur)
        newly_ready: List[str] = []
        for nxt in dependents[cur]:
            indegree[nxt] -= 1
            if indegree[nxt] == 0:
                newly_ready.append(nxt)
        for nxt in sorted(newly_ready, key=lambda x: order_index[x]):
            ready.append(nxt)

    if len(result) != len(order_index):
        remaining = [n for n, d in indegree.items() if d > 0]
        raise ValueError(f"Overlay cycle detected involving layers: {remaining}")
    return result


def build_mock_jwt_unverified(
    header: Dict[str, Any],
    payload: Dict[str, Any],
    sig_bytes: bytes = b"forged",
) -> str:
    """Encode an unverified compact JWS token (`b64url(hdr).b64url(pay).b64url(sig)`)."""
    hdr_b = json.dumps(header, separators=(",", ":"), sort_keys=True).encode("utf-8")
    pay_b = json.dumps(payload, separators=(",", ":"), sort_keys=True).encode("utf-8")
    return f"{_b64url(hdr_b)}.{_b64url(pay_b)}.{_b64url(sig_bytes)}"


def build_dpop_proof_header(
    method: str,
    htu: str,
    *,
    nonce: Optional[str] = None,
    iat: Optional[int] = None,
) -> Dict[str, Any]:
    """Construct structured RFC 9449 ES256 DPoP header, claims, and compact proof token."""
    parsed = urllib.parse.urlparse(htu)
    clean_htu = urllib.parse.urlunparse((parsed.scheme, parsed.netloc, parsed.path, "", "", ""))
    # Deterministic valid-length 32-byte P-256 coordinate fixtures for header contract tests
    jwk = {
        "kty": "EC",
        "crv": "P-256",
        "x": _b64url(hashlib.sha256(b"oc-e2e-dpop-x").digest()),
        "y": _b64url(hashlib.sha256(b"oc-e2e-dpop-y").digest()),
    }
    header = {
        "typ": "dpop+jwt",
        "alg": "ES256",
        "jwk": jwk,
    }
    payload: Dict[str, Any] = {
        "jti": str(uuid.uuid4()),
        "htm": method.upper(),
        "htu": clean_htu,
        "iat": int(time.time()) if iat is None else int(iat),
    }
    if nonce is not None:
        payload["nonce"] = str(nonce)
    token = build_mock_jwt_unverified(header, payload, sig_bytes=b"dpop-es256-test-sig")
    return {"header": header, "payload": payload, "token": token}
