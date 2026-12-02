"""Pure-stdlib cryptographic, protocol, media, UTF-16, SSRF, and WebAuthn oracles."""

from __future__ import annotations

import base64
import hashlib
import hmac
import ipaddress
import json
import math
import re
import struct
import time
import urllib.parse
from typing import Any, Dict, List, Optional, Sequence, Tuple

# ---------------------------------------------------------------------------
# 1. RFC 5389 / coturn TURN HMAC-SHA1 Oracle (TD-F53, TD-F54, TD-F72)
# ---------------------------------------------------------------------------

FORBIDDEN_STUN_HOSTS: Tuple[str, ...] = (
    "stun.l.google.com",
    "stun0.l.google.com",
    "stun1.l.google.com",
    "stun2.l.google.com",
    "stun3.l.google.com",
    "stun4.l.google.com",
    "telegram.org",
    "149.154.",
    "91.108.",
    "2001:b28:",
    "2001:0b28:",
    "2001:67c:",
    "2001:067c:",
)


def compute_coturn_hmac_sha1(turn_secret: str, username: str) -> str:
    """Compute standard RFC 5389 / coturn REST API base64(HMAC-SHA1(secret, username))."""
    digest = hmac.new(
        turn_secret.encode("utf-8"),
        username.encode("utf-8"),
        hashlib.sha1,
    ).digest()
    return base64.b64encode(digest).decode("ascii")


def verify_turn_credentials_payload(
    payload: Dict[str, Any],
    *,
    user_id: int,
    turn_secret: Optional[str] = None,
    now_unix: Optional[int] = None,
) -> Dict[str, Any]:
    """Strictly verify self-hosted RFC 5389 TURN HMAC-SHA1 credentials payload."""
    if not isinstance(payload, dict):
        raise AssertionError(f"TURN credentials payload must be dict, got {type(payload).__name__}")
    username = str(payload.get("username", ""))
    m = re.fullmatch(r"(\d+):(\d+)", username)
    if not m:
        raise AssertionError(f"TURN username {username!r} does not match '<unix_expiry>:<user_id>'")
    exp_ts = int(m.group(1))
    uid = int(m.group(2))
    now_val = int(time.time()) if now_unix is None else int(now_unix)
    if uid != int(user_id):
        raise AssertionError(f"TURN username user_id={uid} != expected {user_id}")
    if exp_ts <= now_val:
        raise AssertionError(f"TURN credential already expired: exp={exp_ts} <= now={now_val}")

    credential = str(payload.get("credential", ""))
    if not credential:
        raise AssertionError("TURN credential is empty")
    try:
        raw_mac = base64.b64decode(credential, validate=True)
    except Exception as exc:
        raise AssertionError(f"TURN credential is not valid base64: {exc}") from exc
    if len(raw_mac) != 20:
        raise AssertionError(
            f"TURN credential decoded length is {len(raw_mac)} bytes; expected 20 bytes "
            f"(RFC 5389 coturn HMAC-SHA1, NOT 32-byte HMAC-SHA256!)"
        )
    if turn_secret is not None:
        expected = compute_coturn_hmac_sha1(turn_secret, username)
        if not hmac.compare_digest(credential, expected):
            raise AssertionError(
                f"TURN HMAC-SHA1 mismatch: got {credential!r}, expected {expected!r}"
            )

    urls_raw = payload.get("urls") or payload.get("uris") or []
    if not isinstance(urls_raw, list) or not urls_raw:
        raise AssertionError(f"TURN urls/uris must be a non-empty list, got {urls_raw!r}")
    for u in urls_raw:
        u_str = str(u).lower()
        for bad in FORBIDDEN_STUN_HOSTS:
            if bad in u_str:
                raise AssertionError(f"Forbidden external STUN/Telegram URI in TURN payload: {u!r}")
    return {"exp_ts": exp_ts, "user_id": uid, "mac_bytes": len(raw_mac), "urls": list(urls_raw)}


# ---------------------------------------------------------------------------
# 2. SHA-256 CAS, RFC 7233 Content-Range & Cache-Control Oracles
# ---------------------------------------------------------------------------

def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_content_range(header_val: Optional[str]) -> Tuple[Optional[int], Optional[int], int]:
    """Parse RFC 7233 Content-Range ('bytes start-end/total' or 'bytes */total')."""
    if not header_val or not isinstance(header_val, str):
        raise AssertionError(f"Missing or empty Content-Range header: {header_val!r}")
    s = header_val.strip()
    m_sat = re.fullmatch(r"bytes\s+(\d+)-(\d+)/(\d+)", s, re.IGNORECASE)
    if m_sat:
        start, end, total = int(m_sat.group(1)), int(m_sat.group(2)), int(m_sat.group(3))
        if start > end or end >= total:
            raise AssertionError(f"Invalid Content-Range bounds: {s!r}")
        return (start, end, total)
    m_unsat = re.fullmatch(r"bytes\s+\*/(\d+)", s, re.IGNORECASE)
    if m_unsat:
        return (None, None, int(m_unsat.group(1)))
    raise AssertionError(f"Malformed Content-Range header: {s!r}")


def verify_private_cache_control(header_val: Optional[str]) -> None:
    """Assert chat media Cache-Control is strictly private and never public."""
    if not header_val or not isinstance(header_val, str):
        raise AssertionError("Missing Cache-Control header on chat media response")
    tokens = [t.strip().lower() for t in header_val.split(",") if t.strip()]
    if "public" in tokens:
        raise AssertionError(f"Private chat media leaked 'public' Cache-Control: {header_val!r}")
    if "private" not in tokens:
        raise AssertionError(
            f"Private chat media missing 'private' directive in Cache-Control: {header_val!r}"
        )


# ---------------------------------------------------------------------------
# 3. UTF-16 Entity, Pre Indentation, IV Blank-Line & Multi-Select Oracles
# ---------------------------------------------------------------------------

ALL_24_ENTITY_TYPES: Tuple[str, ...] = (
    "Bold",
    "Italic",
    "Underline",
    "Strikethrough",
    "Spoiler",
    "Code",
    "Pre",
    "Url",
    "TextUrl",
    "Mention",
    "Hashtag",
    "BotCommand",
    "CustomEmoji",
    "Blockquote",
    "ExpandableBlockquote",
    "MentionName",
    "Email",
    "Phone",
    "Cashtag",
    "BankCard",
    "FormattedDate",
    "DiffInsert",
    "DiffDelete",
    "DiffReplace",
)


def utf16_len(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def validate_utf16_entities(text: str, entities: Sequence[Dict[str, Any]]) -> Tuple[bool, str]:
    """Validate UTF-16 code-unit bounds and reject mid-surrogate splits (EC-01)."""
    raw = text.encode("utf-16-le")
    n = len(raw) // 2
    units = struct.unpack(f"<{n}H", raw) if n else ()
    for idx, ent in enumerate(entities):
        offset = ent.get("offset")
        length = ent.get("length")
        if (
            isinstance(offset, bool)
            or isinstance(length, bool)
            or not isinstance(offset, int)
            or not isinstance(length, int)
        ):
            return (False, f"entity[{idx}] non-integer offset/length")
        if offset < 0 or length <= 0:
            return (False, f"entity[{idx}] negative offset or non-positive length")
        end = offset + length
        if end > n:
            return (False, f"entity[{idx}] out_of_bounds: {offset}+{length} > {n}")
        if offset < n and 0xDC00 <= units[offset] <= 0xDFFF:
            return (False, f"entity[{idx}] splits_surrogate_start at {offset}")
        if end < n and 0xDC00 <= units[end] <= 0xDFFF:
            return (False, f"entity[{idx}] splits_surrogate_end at {end}")
    return (True, "ok")


def extract_utf16_slice(text: str, offset: int, length: int) -> str:
    raw = text.encode("utf-16-le")
    n = len(raw) // 2
    if offset < 0 or length < 0 or offset + length > n:
        raise ValueError(f"UTF-16 slice [{offset}:{offset + length}] out of bounds ({n})")
    return raw[offset * 2 : (offset + length) * 2].decode("utf-16-le")


def verify_pre_code_indentation(text: str, entity: Dict[str, Any], expected_prefix: str) -> str:
    """Verify Pre entity preserves exact line-1 leading whitespace (EC-17)."""
    ok, reason = validate_utf16_entities(text, [entity])
    if not ok:
        raise AssertionError(f"Invalid Pre entity: {reason}")
    sliced = extract_utf16_slice(text, int(entity["offset"]), int(entity["length"]))
    if not sliced.startswith(expected_prefix):
        raise AssertionError(
            f"Pre code block lost line-1 indentation: got {sliced!r}, expected prefix {expected_prefix!r}"
        )
    return sliced


def render_iv_blocks_to_text(blocks: Sequence[Dict[str, Any]]) -> str:
    """Convert structured Instant View blocks to plain text preserving blank paragraph lines (EC-18)."""
    parts: List[str] = []
    for blk in blocks:
        kind = str(blk.get("type", "paragraph")).lower()
        body = str(blk.get("text", ""))
        if not body and kind != "divider":
            continue
        if kind == "divider":
            parts.append("---")
        else:
            parts.append(body)
    return "\n\n".join(parts)


def format_multi_select_copy(messages: Sequence[Dict[str, Any]]) -> str:
    """Format multi-selected messages into clipboard text preserving blank lines."""
    chunks: List[str] = []
    for msg in messages:
        sender = str(msg.get("sender_name", "")).strip()
        text = str(msg.get("text", ""))
        if sender:
            chunks.append(f"{sender}:\n{text}")
        else:
            chunks.append(text)
    return "\n\n".join(chunks)


# ---------------------------------------------------------------------------
# 4. Bit-Exact 5-Bit 63-Byte 100-Sample Voice Waveform Codec (TD-F37, EC-02)
# ---------------------------------------------------------------------------

TELEGRAM_WAVEFORM_BARS = 100
TELEGRAM_WAVEFORM_BYTES = 63
WAVEFORM_MAX_VALUE = 31
PEAK_AVERAGE_RATIO = 1.8
MINIMAL_PEAK_FLOOR = 2500


def resample_waveform_bars(bars: Sequence[int], target_len: int = TELEGRAM_WAVEFORM_BARS) -> List[int]:
    """Resample arbitrary-length peak series to exact `target_len` bars clamped to 0..=31."""
    if target_len <= 0:
        return []
    if not bars:
        return [0] * target_len
    src_len = len(bars)
    out: List[int] = []
    for i in range(target_len):
        start = (i * src_len) // target_len
        end = max(start + 1, ((i + 1) * src_len) // target_len)
        window = bars[start:min(end, src_len)]
        peak = max(window) if window else bars[min(start, src_len - 1)]
        out.append(max(0, min(WAVEFORM_MAX_VALUE, int(peak))))
    return out


def encode_waveform_5bit(bars: Sequence[int], *, enforce_100: bool = False) -> bytes:
    """Pack 5-bit waveform samples into Telegram little-endian bitfield (100 bars -> 63 bytes)."""
    seq = resample_waveform_bars(bars, TELEGRAM_WAVEFORM_BARS) if enforce_100 else [
        max(0, min(WAVEFORM_MAX_VALUE, int(v))) for v in bars[:TELEGRAM_WAVEFORM_BARS]
    ]
    count = len(seq)
    if count == 0:
        return b""
    bits_count = count * 5
    bytes_count = (bits_count + 7) // 8
    buf = bytearray(bytes_count + 2)
    for i, val in enumerate(seq):
        v5 = max(0, min(WAVEFORM_MAX_VALUE, int(val))) & 0x1F
        byte_idx = (i * 5) // 8
        bit_shift = (i * 5) % 8
        word = buf[byte_idx] | (buf[byte_idx + 1] << 8)
        word |= v5 << bit_shift
        buf[byte_idx] = word & 0xFF
        buf[byte_idx + 1] = (word >> 8) & 0xFF
    return bytes(buf[:bytes_count])


def decode_waveform_5bit(encoded: bytes) -> List[int]:
    """Unpack Telegram 5-bit little-endian waveform bytes back into 0..=31 integer bars."""
    if not encoded:
        return []
    count = (len(encoded) * 8) // 5
    padded = encoded + b"\x00\x00"
    out: List[int] = []
    for i in range(count):
        byte_idx = (i * 5) // 8
        bit_shift = (i * 5) % 8
        word = padded[byte_idx] | (padded[byte_idx + 1] << 8)
        out.append((word >> bit_shift) & 0x1F)
    return out


def normalize_pcm_peaks(peaks: Sequence[int]) -> List[int]:
    """Normalize raw PCM peak amplitudes into 0..=31 using tdesktop 1.8x mean ceiling."""
    if not peaks:
        return []
    sel = [max(0, int(p)) for p in peaks[:TELEGRAM_WAVEFORM_BARS]]
    dynamic_ceiling = max(int(round(sum(sel) * PEAK_AVERAGE_RATIO / len(sel))), MINIMAL_PEAK_FLOOR)
    return [min(WAVEFORM_MAX_VALUE, (min(p, dynamic_ceiling) * WAVEFORM_MAX_VALUE) // dynamic_ceiling) for p in sel]


# ---------------------------------------------------------------------------
# 5. SSRF CIDR & URL Classifier (TD-F42, TD-F66, EC-15)
# ---------------------------------------------------------------------------

_BLOCKED_IPV4_NETS = tuple(
    ipaddress.ip_network(cidr)
    for cidr in (
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.0.2.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "224.0.0.0/4",
        "240.0.0.0/4",
    )
)

_BLOCKED_IPV6_NETS = tuple(
    ipaddress.ip_network(cidr)
    for cidr in (
        "::/96",
        "::ffff:0:0:0/96",
        "64:ff9b::/96",
        "64:ff9b:1::/48",
        "fc00::/7",
        "fe80::/10",
        "ff00::/8",
    )
)


def _parse_inet_aton_part(part: str) -> Optional[int]:
    """Parse a single BSD inet_aton numeric segment (0x hex, leading-0 octal, or decimal)."""
    if re.fullmatch(r"0x[0-9a-f]+", part):
        return int(part, 16)
    if re.fullmatch(r"0[0-7]+", part):
        return int(part, 8)
    if re.fullmatch(r"(?:0|[1-9]\d*)", part):
        return int(part, 10)
    return None


def _try_parse_nonstandard_ipv4(host: str) -> Optional[ipaddress.IPv4Address]:
    """Detect BSD inet_aton 1..4-part decimal, hex (0x7f000001), octal (0177.0.0.1), or shorthand (127.1) IPv4."""
    h = host.strip().lower()
    parts = h.split(".")
    if not (1 <= len(parts) <= 4):
        return None
    nums: List[int] = []
    for p in parts:
        val = _parse_inet_aton_part(p)
        if val is None:
            return None
        nums.append(val)
    if len(nums) == 1:
        if 0 <= nums[0] <= 0xFFFFFFFF:
            return ipaddress.IPv4Address(nums[0])
        return None
    if len(nums) == 2:
        a, b = nums
        if 0 <= a <= 0xFF and 0 <= b <= 0xFFFFFF:
            return ipaddress.IPv4Address((a << 24) | b)
        return None
    if len(nums) == 3:
        a, b, c = nums
        if 0 <= a <= 0xFF and 0 <= b <= 0xFF and 0 <= c <= 0xFFFF:
            return ipaddress.IPv4Address((a << 24) | (b << 16) | c)
        return None
    a, b, c, d = nums
    if all(0 <= x <= 0xFF for x in nums):
        return ipaddress.IPv4Address((a << 24) | (b << 16) | (c << 8) | d)
    return None


def _is_blocked_ip(ip_obj: ipaddress.IPv4Address | ipaddress.IPv6Address) -> bool:
    if isinstance(ip_obj, ipaddress.IPv6Address):
        if ip_obj.ipv4_mapped is not None:
            return _is_blocked_ip(ip_obj.ipv4_mapped)
        if ip_obj.sixtofour is not None and _is_blocked_ip(ip_obj.sixtofour):
            return True
        if ip_obj.teredo is not None and (
            _is_blocked_ip(ip_obj.teredo[0]) or _is_blocked_ip(ip_obj.teredo[1])
        ):
            return True
        return any(ip_obj in net for net in _BLOCKED_IPV6_NETS) or not ip_obj.is_global
    return any(ip_obj in net for net in _BLOCKED_IPV4_NETS) or not ip_obj.is_global


def is_ssrf_blocked_url(url: str) -> Tuple[bool, str]:
    """Classify whether a URL MUST be blocked by SSRF protection."""
    try:
        parsed = urllib.parse.urlparse(url.strip())
        scheme = parsed.scheme.lower()
        if scheme not in ("http", "https"):
            return (True, f"disallowed_scheme:{scheme}")
        if parsed.username is not None or parsed.password is not None:
            return (True, "embedded_credentials")
        _ = parsed.port
        host = (parsed.hostname or "").strip().lower().rstrip(".")
    except ValueError:
        return (True, "malformed_url")
    if not host:
        return (True, "empty_host")
    if host in ("localhost", "metadata.google.internal", "metadata") or host.endswith(".localhost"):
        return (True, f"blocked_hostname:{host}")
    try:
        ip_obj = ipaddress.ip_address(host)
        if _is_blocked_ip(ip_obj):
            return (True, f"blocked_ip:{ip_obj}")
        return (False, "allowed_public_ip")
    except ValueError:
        pass
    alt_v4 = _try_parse_nonstandard_ipv4(host)
    if alt_v4 is not None:
        if _is_blocked_ip(alt_v4):
            return (True, f"blocked_encoded_ipv4:{alt_v4}")
        return (False, "allowed_encoded_ipv4")
    return (False, "allowed_public_host")


# ---------------------------------------------------------------------------
# 6A. Pure-Stdlib ECDSA P-256 (FIPS 186-4 / RFC 6979 deterministic nonce)
# ---------------------------------------------------------------------------

_P256_P = 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF
_P256_A = (_P256_P - 3) % _P256_P
_P256_N = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
_P256_GX = 0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296
_P256_GY = 0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5
_P256_G = (_P256_GX, _P256_GY)


def _p256_add(p1: Optional[Tuple[int, int]], p2: Optional[Tuple[int, int]]) -> Optional[Tuple[int, int]]:
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2:
        if (y1 + y2) % _P256_P == 0:
            return None
        lam = ((3 * x1 * x1 + _P256_A) * pow(2 * y1, -1, _P256_P)) % _P256_P
    else:
        lam = ((y2 - y1) * pow(x2 - x1, -1, _P256_P)) % _P256_P
    x3 = (lam * lam - x1 - x2) % _P256_P
    y3 = (lam * (x1 - x3) - y1) % _P256_P
    return (x3, y3)


def _p256_mul(k: int, point: Optional[Tuple[int, int]]) -> Optional[Tuple[int, int]]:
    k %= _P256_N
    res: Optional[Tuple[int, int]] = None
    addend = point
    while k > 0:
        if k & 1:
            res = _p256_add(res, addend)
        addend = _p256_add(addend, addend)
        k >>= 1
    return res


def p256_keypair_from_seed(seed: bytes) -> Tuple[int, Tuple[int, int]]:
    """Derive deterministic P-256 (private_scalar, (pub_x, pub_y)) from seed."""
    d = (int.from_bytes(hashlib.sha256(seed).digest(), "big") % (_P256_N - 1)) + 1
    pub = _p256_mul(d, _P256_G)
    assert pub is not None
    return (d, pub)


def _encode_der_int(val: int) -> bytes:
    b = val.to_bytes((val.bit_length() + 7) // 8 or 1, "big")
    if b[0] & 0x80:
        b = b"\x00" + b
    return b"\x02" + bytes([len(b)]) + b


def _decode_der_sig(der: bytes) -> Tuple[int, int]:
    if len(der) < 8 or der[0] != 0x30:
        raise ValueError("Invalid DER sequence header")
    seq_len = der[1]
    if seq_len + 2 != len(der):
        raise ValueError("Invalid DER sequence length")
    idx = 2
    if der[idx] != 0x02:
        raise ValueError("Missing DER integer R")
    r_len = der[idx + 1]
    r = int.from_bytes(der[idx + 2 : idx + 2 + r_len], "big")
    idx += 2 + r_len
    if idx + 2 > len(der) or der[idx] != 0x02:
        raise ValueError("Missing DER integer S")
    s_len = der[idx + 1]
    s = int.from_bytes(der[idx + 2 : idx + 2 + s_len], "big")
    if idx + 2 + s_len != len(der):
        raise ValueError("Trailing bytes in DER signature")
    return (r, s)


def p256_sign_der(priv_d: int, message: bytes) -> bytes:
    """Sign message with ECDSA P-256 SHA-256 using deterministic low-S DER."""
    z = int.from_bytes(hashlib.sha256(message).digest(), "big")
    nonce_seed = priv_d.to_bytes(32, "big") + hashlib.sha256(message).digest()
    counter = 0
    while True:
        k_bytes = hmac.new(
            nonce_seed,
            b"p256-nonce-v1" + struct.pack(">I", counter),
            hashlib.sha256,
        ).digest()
        k = (int.from_bytes(k_bytes, "big") % (_P256_N - 1)) + 1
        counter += 1
        pt = _p256_mul(k, _P256_G)
        if pt is None:
            continue
        r = pt[0] % _P256_N
        if r == 0:
            continue
        s = (pow(k, -1, _P256_N) * (z + r * priv_d)) % _P256_N
        if s == 0:
            continue
        if s > _P256_N // 2:
            s = _P256_N - s
        body = _encode_der_int(r) + _encode_der_int(s)
        return b"\x30" + bytes([len(body)]) + body


def p256_verify_der(pub: Tuple[int, int], message: bytes, der_sig: bytes) -> bool:
    """Verify ECDSA P-256 SHA-256 DER (or raw 64-byte) signature."""
    try:
        if len(der_sig) == 64 and der_sig[0] != 0x30:
            r = int.from_bytes(der_sig[:32], "big")
            s = int.from_bytes(der_sig[32:], "big")
        else:
            r, s = _decode_der_sig(der_sig)
    except Exception:
        return False
    if not (1 <= r < _P256_N and 1 <= s < _P256_N):
        return False
    z = int.from_bytes(hashlib.sha256(message).digest(), "big")
    w = pow(s, -1, _P256_N)
    u1 = (z * w) % _P256_N
    u2 = (r * w) % _P256_N
    pt = _p256_add(_p256_mul(u1, _P256_G), _p256_mul(u2, pub))
    return pt is not None and (pt[0] % _P256_N) == r


# ---------------------------------------------------------------------------
# 6B. Pure-Stdlib RFC 8032 Ed25519 Sign & Verify (for Passkeys + E2EE SPKs)
# ---------------------------------------------------------------------------

_ED_P = (1 << 255) - 19
_ED_L = (1 << 252) + 27742317777372353535851937790883648493
_ED_D = (-121665 * pow(121666, -1, _ED_P)) % _ED_P
_ED_I = pow(2, (_ED_P - 1) // 4, _ED_P)


def _ed_xrecover(y: int) -> int:
    xx = (y * y - 1) * pow(_ED_D * y * y + 1, -1, _ED_P) % _ED_P
    x = pow(xx, (_ED_P + 3) // 8, _ED_P)
    if (x * x - xx) % _ED_P != 0:
        x = (x * _ED_I) % _ED_P
    if x % 2 != 0:
        x = _ED_P - x
    return x


_ED_BY = (4 * pow(5, -1, _ED_P)) % _ED_P
_ED_BX = _ed_xrecover(_ED_BY)
_ED_B = (_ED_BX % _ED_P, _ED_BY % _ED_P, 1, (_ED_BX * _ED_BY) % _ED_P)


def _ed_add(p: Tuple[int, int, int, int], q: Tuple[int, int, int, int]) -> Tuple[int, int, int, int]:
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q
    a = ((y1 - x1) * (y2 - x2)) % _ED_P
    b = ((y1 + x1) * (y2 + x2)) % _ED_P
    c = (2 * t1 * t2 * _ED_D) % _ED_P
    d = (2 * z1 * z2) % _ED_P
    e = (b - a) % _ED_P
    f = (d - c) % _ED_P
    g = (d + c) % _ED_P
    h = (b + a) % _ED_P
    return ((e * f) % _ED_P, (g * h) % _ED_P, (f * g) % _ED_P, (e * h) % _ED_P)


def _ed_mul(s: int, pt: Tuple[int, int, int, int]) -> Tuple[int, int, int, int]:
    res = (0, 1, 1, 0)
    cur = pt
    while s > 0:
        if s & 1:
            res = _ed_add(res, cur)
        cur = _ed_add(cur, cur)
        s >>= 1
    return res


def _ed_encode_point(pt: Tuple[int, int, int, int]) -> bytes:
    x, y, z, _ = pt
    zi = pow(z, -1, _ED_P)
    x = (x * zi) % _ED_P
    y = (y * zi) % _ED_P
    b = bytearray(y.to_bytes(32, "little"))
    if x & 1:
        b[31] |= 0x80
    return bytes(b)


def _ed_decode_point(enc: bytes) -> Optional[Tuple[int, int, int, int]]:
    if len(enc) != 32:
        return None
    y = int.from_bytes(enc, "little") & ((1 << 255) - 1)
    if y >= _ED_P:
        return None
    sign = (enc[31] >> 7) & 1
    xx = ((y * y - 1) * pow(_ED_D * y * y + 1, -1, _ED_P)) % _ED_P
    x = pow(xx, (_ED_P + 3) // 8, _ED_P)
    if (x * x - xx) % _ED_P != 0:
        x = (x * _ED_I) % _ED_P
    if (x * x - xx) % _ED_P != 0:
        return None
    if x == 0 and sign == 1:
        return None
    if (x & 1) != sign:
        x = (_ED_P - x) % _ED_P
    return (x, y, 1, (x * y) % _ED_P)


def ed25519_keypair_from_seed(seed_32b: bytes) -> Tuple[bytes, bytes]:
    """Return (seed_32b, public_key_32b) per RFC 8032."""
    seed = hashlib.sha256(seed_32b).digest() if len(seed_32b) != 32 else seed_32b
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    pub = _ed_encode_point(_ed_mul(a, _ED_B))
    return (seed, pub)


def ed25519_sign(seed_32b: bytes, message: bytes) -> bytes:
    """Compute exact 64-byte RFC 8032 Ed25519 signature."""
    seed, pub = ed25519_keypair_from_seed(seed_32b)
    h = hashlib.sha512(seed).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    prefix = h[32:]
    r = int.from_bytes(hashlib.sha512(prefix + message).digest(), "little") % _ED_L
    r_enc = _ed_encode_point(_ed_mul(r, _ED_B))
    k = int.from_bytes(hashlib.sha512(r_enc + pub + message).digest(), "little") % _ED_L
    s = (r + k * a) % _ED_L
    return r_enc + s.to_bytes(32, "little")


def ed25519_verify(pub_32b: bytes, message: bytes, sig_64b: bytes) -> bool:
    """Verify exact 64-byte RFC 8032 Ed25519 signature."""
    if len(pub_32b) != 32 or len(sig_64b) != 64:
        return False
    a_pt = _ed_decode_point(pub_32b)
    r_pt = _ed_decode_point(sig_64b[:32])
    s = int.from_bytes(sig_64b[32:], "little")
    if a_pt is None or r_pt is None or s >= _ED_L:
        return False
    k = int.from_bytes(hashlib.sha512(sig_64b[:32] + pub_32b + message).digest(), "little") % _ED_L
    lhs = _ed_encode_point(_ed_mul(s, _ED_B))
    rhs = _ed_encode_point(_ed_add(r_pt, _ed_mul(k, a_pt)))
    return hmac.compare_digest(lhs, rhs)


# ---------------------------------------------------------------------------
# 6C. WebAuthn FIDO2 Builder, Verifier & Mutation Helpers (TD-F04)
# ---------------------------------------------------------------------------

def b64url_encode(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def b64url_decode(val: str) -> bytes:
    pad = "=" * ((4 - len(val) % 4) % 4)
    return base64.urlsafe_b64decode(val + pad)


def _cbor_uint(major: int, n: int) -> bytes:
    prefix = major << 5
    if n < 24:
        return bytes([prefix | n])
    if n < 256:
        return bytes([prefix | 24, n])
    return bytes([prefix | 25]) + struct.pack(">H", n)


def _cbor_int(v: int) -> bytes:
    return _cbor_uint(0, v) if v >= 0 else _cbor_uint(1, -1 - v)


def _cbor_bytes(b: bytes) -> bytes:
    return _cbor_uint(2, len(b)) + b


def encode_cose_p256_key(pub: Tuple[int, int]) -> bytes:
    """Encode P-256 public key as COSE_Key CBOR map {1:2, 3:-7, -1:1, -2:x, -3:y}."""
    x_b = pub[0].to_bytes(32, "big")
    y_b = pub[1].to_bytes(32, "big")
    return (
        _cbor_uint(5, 5)
        + _cbor_int(1) + _cbor_int(2)
        + _cbor_int(3) + _cbor_int(-7)
        + _cbor_int(-1) + _cbor_int(1)
        + _cbor_int(-2) + _cbor_bytes(x_b)
        + _cbor_int(-3) + _cbor_bytes(y_b)
    )


def encode_cose_ed25519_key(pub_32b: bytes) -> bytes:
    """Encode Ed25519 public key as COSE_Key CBOR map {1:1, 3:-8, -1:6, -2:x}."""
    if len(pub_32b) != 32:
        raise ValueError("Ed25519 public key must be 32 bytes")
    return (
        _cbor_uint(5, 4)
        + _cbor_int(1) + _cbor_int(1)
        + _cbor_int(3) + _cbor_int(-8)
        + _cbor_int(-1) + _cbor_int(6)
        + _cbor_int(-2) + _cbor_bytes(pub_32b)
    )


def build_client_data_json(
    challenge: str,
    origin: str,
    ceremony_type: str = "webauthn.get",
) -> bytes:
    payload = {
        "type": ceremony_type,
        "challenge": challenge,
        "origin": origin,
        "crossOrigin": False,
    }
    return json.dumps(payload, separators=(",", ":")).encode("utf-8")


def build_authenticator_data(rp_id: str, sign_count: int, *, flags: int = 0x05) -> bytes:
    """Build exact 37-byte WebAuthn authenticatorData: SHA256(rp_id) || flags || signCount."""
    rp_hash = hashlib.sha256(rp_id.encode("utf-8")).digest()
    return rp_hash + bytes([flags & 0xFF]) + struct.pack(">I", sign_count)


def build_webauthn_assertion(
    *,
    challenge: str,
    origin: str,
    rp_id: str,
    sign_count: int,
    priv_key: Any,
    alg: str = "ES256",
    flags: int = 0x05,
) -> Dict[str, bytes]:
    """Create a genuine cryptographically signed WebAuthn assertion payload."""
    client_data = build_client_data_json(challenge, origin, "webauthn.get")
    auth_data = build_authenticator_data(rp_id, sign_count, flags=flags)
    signed_bytes = auth_data + hashlib.sha256(client_data).digest()
    if alg == "ES256":
        signature = p256_sign_der(priv_key, signed_bytes)
    elif alg == "EdDSA":
        signature = ed25519_sign(priv_key, signed_bytes)
    else:
        raise ValueError(f"Unsupported WebAuthn alg: {alg!r}")
    return {
        "client_data_json": client_data,
        "authenticator_data": auth_data,
        "signature": signature,
    }


def verify_webauthn_assertion(
    client_data_bytes: bytes,
    auth_data_bytes: bytes,
    sig_bytes: bytes,
    *,
    expected_challenge: str,
    expected_origin: str,
    expected_rp_id: str,
    prev_sign_count: int,
    pubkey: Any,
    alg: str = "ES256",
) -> int:
    """Verify full FIDO2 WebAuthn assertion (type, challenge, origin, rpIdHash, UP, signCount, crypto)."""
    try:
        cd = json.loads(client_data_bytes.decode("utf-8"))
    except Exception as exc:
        raise AssertionError(f"Invalid clientDataJSON: {exc}") from exc
    if not isinstance(cd, dict):
        raise AssertionError(f"clientDataJSON must be a JSON object, got {type(cd).__name__}")
    if cd.get("type") != "webauthn.get":
        raise AssertionError(f"Unexpected WebAuthn ceremony type: {cd.get('type')!r}")
    if cd.get("challenge") != expected_challenge:
        raise AssertionError(
            f"WebAuthn challenge mismatch: {cd.get('challenge')!r} != {expected_challenge!r}"
        )
    if cd.get("origin") != expected_origin:
        raise AssertionError(
            f"WebAuthn origin mismatch: {cd.get('origin')!r} != {expected_origin!r}"
        )
    if len(auth_data_bytes) < 37:
        raise AssertionError(f"authenticatorData too short: {len(auth_data_bytes)} < 37")
    expected_rp_hash = hashlib.sha256(expected_rp_id.encode("utf-8")).digest()
    if not hmac.compare_digest(auth_data_bytes[:32], expected_rp_hash):
        raise AssertionError("WebAuthn rpIdHash mismatch")
    flags = auth_data_bytes[32]
    if (flags & 0x01) == 0:
        raise AssertionError(f"WebAuthn User Present (UP) flag is 0 (flags=0x{flags:02x})")
    sign_count = struct.unpack(">I", auth_data_bytes[33:37])[0]
    if (prev_sign_count > 0 or sign_count > 0) and sign_count <= prev_sign_count:
        raise AssertionError(
            f"WebAuthn signCount replay detected: {sign_count} <= prev {prev_sign_count}"
        )
    signed_bytes = auth_data_bytes + hashlib.sha256(client_data_bytes).digest()
    if alg == "ES256":
        ok = p256_verify_der(pubkey, signed_bytes, sig_bytes)
    elif alg == "EdDSA":
        ok = ed25519_verify(pubkey, signed_bytes, sig_bytes)
    else:
        raise AssertionError(f"Unsupported WebAuthn alg: {alg!r}")
    if not ok:
        raise AssertionError(f"WebAuthn cryptographic signature verification failed ({alg})")
    return sign_count


def mutate_corrupt_signature(sig: bytes) -> bytes:
    if not sig:
        return b"\x00"
    ba = bytearray(sig)
    ba[-1] ^= 0x01
    return bytes(ba)


# ---------------------------------------------------------------------------
# 7. E2EE SPK Signer, Safety-Number Emojis & MiniApp initData HMAC-SHA256
# ---------------------------------------------------------------------------

def sign_e2ee_signed_prekey(signing_seed_32b: bytes, spk_pub_32b: bytes) -> bytes:
    """Sign b'gpui-e2ee-spk-v1' || spk_pub_32b using Ed25519 (matches routes/e2ee.rs:19)."""
    if len(spk_pub_32b) != 32:
        raise ValueError("SPK public key must be 32 bytes")
    return ed25519_sign(signing_seed_32b, b"gpui-e2ee-spk-v1" + spk_pub_32b)


def compute_safety_number_emojis(key_a: bytes, key_b: bytes) -> Tuple[str, ...]:
    """Deterministic symmetric 4-emoji fingerprint over two peers' identity keys."""
    palette = (
        "🦊", "🐙", "🦉", "🐢", "🐬", "🦁", "🐼", "🦄",
        "🐝", "🦋", "🍀", "🌵", "🌙", "⭐", "🔥", "💎",
    )
    lo, hi = (key_a, key_b) if key_a <= key_b else (key_b, key_a)
    digest = hashlib.sha256(b"gpui-e2ee-safety-v1" + lo + hi).digest()
    return tuple(palette[digest[i] % len(palette)] for i in range(4))


def sign_miniapp_init_data(params: Dict[str, str], bot_token: str) -> str:
    """Compute Telegram WebAppData HMAC-SHA256 initData query string."""
    filtered = {k: str(v) for k, v in params.items() if k != "hash"}
    data_check_string = "\n".join(f"{k}={filtered[k]}" for k in sorted(filtered))
    secret = hmac.new(b"WebAppData", bot_token.encode("utf-8"), hashlib.sha256).digest()
    sig_hex = hmac.new(secret, data_check_string.encode("utf-8"), hashlib.sha256).hexdigest()
    pairs = list(sorted(filtered.items())) + [("hash", sig_hex)]
    return urllib.parse.urlencode(pairs)


def verify_miniapp_init_data(raw_query: str, bot_token: str) -> Dict[str, str]:
    """Verify Telegram WebAppData HMAC-SHA256 initData query string."""
    parsed = dict(urllib.parse.parse_qsl(raw_query, keep_blank_values=True))
    received_hash = parsed.pop("hash", "")
    if not received_hash:
        raise AssertionError("MiniApp initData missing hash parameter")
    data_check_string = "\n".join(f"{k}={parsed[k]}" for k in sorted(parsed))
    secret = hmac.new(b"WebAppData", bot_token.encode("utf-8"), hashlib.sha256).digest()
    expected_hash = hmac.new(secret, data_check_string.encode("utf-8"), hashlib.sha256).hexdigest()
    if not hmac.compare_digest(received_hash.lower(), expected_hash.lower()):
        raise AssertionError("MiniApp initData HMAC-SHA256 verification failed")
    return parsed


def tamper_miniapp_init_data(raw_query: str) -> str:
    """Flip the last hex character of hash= inside initData query string."""
    pairs = urllib.parse.parse_qsl(raw_query, keep_blank_values=True)
    out: List[Tuple[str, str]] = []
    for k, v in pairs:
        if k == "hash" and v:
            flipped = "0" if v[-1].lower() != "0" else "1"
            v = v[:-1] + flipped
        out.append((k, v))
    return urllib.parse.urlencode(out)


# ---------------------------------------------------------------------------
# 8. Desktop / Media Pure Math Oracles (Passcode, Editor, Viewer, Audio)
# ---------------------------------------------------------------------------

def derive_passcode_hash(passcode: str, salt: bytes, iterations: int = 100_000) -> bytes:
    return hashlib.pbkdf2_hmac("sha256", passcode.encode("utf-8"), salt, iterations, dklen=32)


def passcode_backoff_seconds(failed_attempts: int) -> int:
    if failed_attempts <= 0:
        return 0
    if failed_attempts <= 2:
        return 0
    return min(300, 5 * (2 ** (failed_attempts - 3)))


def rotate_dimensions(width: int, height: int, degrees: int) -> Tuple[int, int]:
    norm = degrees % 360
    if norm in (90, 270):
        return (height, width)
    if norm in (0, 180):
        return (width, height)
    raise ValueError(f"Unsupported rotation angle: {degrees}")


def clamp_viewer_zoom(zoom_pct: float) -> float:
    return max(25.0, min(400.0, float(zoom_pct)))


def wrap_carousel_index(current: int, delta: int, total: int) -> int:
    if total <= 0:
        raise ValueError("Carousel total must be > 0")
    return (current + delta) % total


def cubic_volume_gain(slider: float) -> float:
    clamped = max(0.0, min(1.0, float(slider)))
    return math.pow(clamped, 3.0)
