"""Pure Python 3.12 stdlib ATProto / Bluesky wire codec & cryptographic oracle.

ZERO external pip packages. Independently verifies:
  - Section A: LEB128 uvarint, CIDv1 (0x71 dag-cbor / 0x55 raw, SHA-256),
               Base58btc, Multikey (zQ3sh k256 / zDn p256), low-S ECDSA.
  - Section B: Canonical float-forbidding DRISL-CBOR (RFC 8949 + Tag 42)
               and ATProto $link / $bytes JSON data model bridge.
  - Section C: CARv1 reader/writer, Commit v3 verifier, MST depth & walker.
  - Section D: Minimal RFC 6455 WebSocket client (ws:// & wss://),
               2-item CBOR firehose frames, RFC 8878 ZSTD header (+ ctypes).
  - Section E: JWT verifier, RFC-9651 labeler header parser, Ozone signed
               label canonicalizer, syntax regexes & CJK+ZWJ UTF-8 corpus.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import base64
import ctypes
import ctypes.util
import hashlib
import hmac
import json
import os
import re
import socket
import ssl
import struct
import threading
import time
import urllib.parse
from dataclasses import dataclass
from typing import Any, Dict, List, Optional, Sequence, Tuple, Union

# ============================================================================
# Section A: Uvarint, CIDv1, Base58btc, Multikey & Pure-Python ECDSA (k256/p256)
# ============================================================================

CID_VERSION_1 = 0x01
CODEC_RAW = 0x55
CODEC_DAG_CBOR = 0x71
HASH_SHA2_256 = 0x12
SHA256_LEN = 0x20

EMPTY_MST_CBOR_HEX = "a2616580616cf6"
EMPTY_MST_ROOT_CID = "bafyreie5737gdxlw5i64vzichcalba3z2v5n6icifvx5xytvske7mr3hpm"
EMPTY_RAW_BLOB_CID = "bafkreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku"

MST_DEPTH_VECTORS: Tuple[Tuple[str, int], ...] = (
    ("2653ae71", 0),
    ("blue", 1),
    ("app.bsky.feed.post/454397e440ec", 4),
    ("app.bsky.feed.post/9adeb165882c", 8),
)

MULTIKEY_K256_PREFIX = b"\xe7\x01"
MULTIKEY_P256_PREFIX = b"\x80\x24"

_BASE58_ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
_BASE58_MAP = {ch: idx for idx, ch in enumerate(_BASE58_ALPHABET)}
_BASE32_LOWER_RE = re.compile(r"^[a-z2-7]+$")

# 1x1 transparent PNG (valid binary fixture for blob/media tests)
MINIMAL_PNG_1X1 = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)


def encode_uvarint(n: int) -> bytes:
    """Encode a non-negative 64-bit integer as canonical unsigned LEB128."""
    if not isinstance(n, int) or isinstance(n, bool) or n < 0 or n >= (1 << 64):
        raise ValueError(f"uvarint out of u64 range: {n!r}")
    out = bytearray()
    while True:
        byte = n & 0x7F
        n >>= 7
        if n:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            break
    return bytes(out)


def read_uvarint(buf: bytes, offset: int = 0) -> Tuple[int, int]:
    """Decode unsigned LEB128 rejecting truncation, >10 bytes, and overlong non-minimal forms."""
    result = 0
    shift = 0
    pos = offset
    buf_len = len(buf)
    for count in range(10):
        if pos >= buf_len:
            raise ValueError(f"Truncated uvarint at offset {offset}")
        b = buf[pos]
        pos += 1
        if count == 9 and b > 1:
            raise ValueError(f"uvarint overflow (> u64) at offset {offset}")
        if b < 0x80:
            if count > 0 and b == 0:
                raise ValueError(f"Non-minimal overlong uvarint at offset {offset}")
            result |= b << shift
            return result, pos
        result |= (b & 0x7F) << shift
        shift += 7
    raise ValueError(f"uvarint exceeded 10 bytes at offset {offset}")


@dataclass(frozen=True)
class CidV1:
    """ATProto blessed CIDv1 (version=1, codec=0x71|0x55, multihash=sha2-256/32B)."""

    raw_bytes: bytes

    @property
    def version(self) -> int:
        val, _ = read_uvarint(self.raw_bytes, 0)
        return val

    @property
    def codec(self) -> int:
        _, p = read_uvarint(self.raw_bytes, 0)
        val, _ = read_uvarint(self.raw_bytes, p)
        return val

    @property
    def hash_code(self) -> int:
        _, p = read_uvarint(self.raw_bytes, 0)
        _, p = read_uvarint(self.raw_bytes, p)
        val, _ = read_uvarint(self.raw_bytes, p)
        return val

    @property
    def hash_len(self) -> int:
        _, p = read_uvarint(self.raw_bytes, 0)
        _, p = read_uvarint(self.raw_bytes, p)
        _, p = read_uvarint(self.raw_bytes, p)
        val, _ = read_uvarint(self.raw_bytes, p)
        return val

    @property
    def digest(self) -> bytes:
        _, p = read_uvarint(self.raw_bytes, 0)
        _, p = read_uvarint(self.raw_bytes, p)
        _, p = read_uvarint(self.raw_bytes, p)
        hlen, p = read_uvarint(self.raw_bytes, p)
        return self.raw_bytes[p : p + hlen]

    @classmethod
    def from_dag_cbor(cls, cbor_bytes: bytes) -> "CidV1":
        digest = hashlib.sha256(cbor_bytes).digest()
        return cls(bytes([CID_VERSION_1, CODEC_DAG_CBOR, HASH_SHA2_256, SHA256_LEN]) + digest)

    @classmethod
    def from_raw(cls, raw_data: bytes) -> "CidV1":
        digest = hashlib.sha256(raw_data).digest()
        return cls(bytes([CID_VERSION_1, CODEC_RAW, HASH_SHA2_256, SHA256_LEN]) + digest)

    @classmethod
    def from_bytes_prefix(
        cls,
        buf: bytes,
        offset: int = 0,
        *,
        strict_blessed: bool = True,
    ) -> Tuple["CidV1", int]:
        ver, p = read_uvarint(buf, offset)
        if ver != CID_VERSION_1:
            raise ValueError(f"Unsupported CID version {ver} (expected CIDv1)")
        codec, p = read_uvarint(buf, p)
        hash_code, p = read_uvarint(buf, p)
        hash_len, p = read_uvarint(buf, p)
        end = p + hash_len
        if end > len(buf):
            raise ValueError("Truncated CIDv1 multihash digest")
        if strict_blessed:
            if codec not in (CODEC_DAG_CBOR, CODEC_RAW):
                raise ValueError(f"Non-blessed CIDv1 codec 0x{codec:x}")
            if hash_code != HASH_SHA2_256 or hash_len != SHA256_LEN:
                raise ValueError(
                    f"Non-blessed CIDv1 multihash (code=0x{hash_code:x}, len={hash_len})"
                )
        return cls(buf[offset:end]), end

    @classmethod
    def from_bytes(cls, raw: bytes, *, strict_blessed: bool = True) -> "CidV1":
        cid, end = cls.from_bytes_prefix(raw, 0, strict_blessed=strict_blessed)
        if end != len(raw):
            raise ValueError(f"Trailing {len(raw) - end} bytes in CIDv1")
        return cid

    @classmethod
    def from_str(cls, s: str, *, strict_blessed: bool = True) -> "CidV1":
        if not isinstance(s, str) or len(s) < 2 or not s.startswith("b"):
            raise ValueError(f"Invalid ATProto CIDv1 string (must start with 'b'): {s!r}")
        body = s[1:]
        if not _BASE32_LOWER_RE.fullmatch(body):
            raise ValueError(f"Non-canonical base32lower CIDv1 string: {s!r}")
        pad = "=" * ((-len(body)) % 8)
        raw = base64.b32decode((body + pad).upper(), casefold=False)
        cid = cls.from_bytes(raw, strict_blessed=strict_blessed)
        if cid.to_str() != s:
            raise ValueError(f"Non-canonical base32 padding bits in CIDv1: {s!r}")
        return cid

    def to_str(self) -> str:
        b32 = base64.b32encode(self.raw_bytes).decode("ascii").rstrip("=").lower()
        return "b" + b32

    def to_tag42_payload(self) -> bytes:
        return b"\x00" + self.raw_bytes

    def to_json_link(self) -> Dict[str, str]:
        return {"$link": self.to_str()}

    def verify_bytes(self, data: bytes) -> bool:
        if self.hash_code != HASH_SHA2_256 or self.hash_len != SHA256_LEN:
            return False
        return hashlib.sha256(data).digest() == self.digest


def base58btc_encode(data: bytes) -> str:
    """Encode raw bytes using Bitcoin base58btc alphabet."""
    leading_zeros = 0
    for b in data:
        if b == 0:
            leading_zeros += 1
        else:
            break
    num = int.from_bytes(data, "big")
    chars: List[str] = []
    while num > 0:
        num, rem = divmod(num, 58)
        chars.append(_BASE58_ALPHABET[rem])
    return ("1" * leading_zeros) + "".join(reversed(chars))


def base58btc_decode(s: str) -> bytes:
    """Decode Bitcoin base58btc string preserving leading zero bytes."""
    if not isinstance(s, str) or not s:
        raise ValueError("Empty base58btc string")
    leading_zeros = 0
    for ch in s:
        if ch == "1":
            leading_zeros += 1
        else:
            break
    num = 0
    for ch in s:
        val = _BASE58_MAP.get(ch)
        if val is None:
            raise ValueError(f"Invalid base58btc character {ch!r}")
        num = num * 58 + val
    raw = num.to_bytes((num.bit_length() + 7) // 8, "big") if num else b""
    return (b"\x00" * leading_zeros) + raw


def parse_multikey(multikey: str) -> Tuple[str, bytes]:
    """Parse ATProto Multikey ('zQ3sh...' k256 or 'zDn...' p256) into (curve, compressed_33b)."""
    if not isinstance(multikey, str) or not multikey.startswith("z"):
        raise ValueError(f"Multikey must start with multibase 'z': {multikey!r}")
    raw = base58btc_decode(multikey[1:])
    if len(raw) != 35:
        raise ValueError(f"Expected 35-byte Multikey (2B prefix + 33B SEC1), got {len(raw)}B")
    prefix, pub = raw[:2], raw[2:]
    if pub[0] not in (0x02, 0x03):
        raise ValueError(f"Public key in Multikey must be compressed SEC1 (0x02/0x03), got 0x{pub[0]:02x}")
    if prefix == MULTIKEY_K256_PREFIX:
        curve = "k256"
    elif prefix == MULTIKEY_P256_PREFIX:
        curve = "p256"
    else:
        raise ValueError(f"Unknown Multikey codec prefix: {prefix.hex()}")
    _decompress_point(pub, curve)
    return curve, pub


def format_multikey(curve: str, compressed_pub: bytes) -> str:
    """Format a 33-byte compressed SEC1 public key into ATProto 'z...' Multikey."""
    if len(compressed_pub) != 33 or compressed_pub[0] not in (0x02, 0x03):
        raise ValueError("Expected 33-byte compressed SEC1 public key")
    if curve == "k256":
        prefix = MULTIKEY_K256_PREFIX
    elif curve == "p256":
        prefix = MULTIKEY_P256_PREFIX
    else:
        raise ValueError(f"Unsupported curve: {curve!r}")
    return "z" + base58btc_encode(prefix + compressed_pub)


# Pure-Python short-Weierstrass EC arithmetic for secp256k1 (k256) & NIST P-256 (p256)
_CURVES: Dict[str, Dict[str, int]] = {
    "k256": {
        "p": 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F,
        "a": 0,
        "b": 7,
        "n": 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141,
        "gx": 0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
        "gy": 0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
    },
    "p256": {
        "p": 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFF,
        "a": 0xFFFFFFFF00000001000000000000000000000000FFFFFFFFFFFFFFFFFFFFFFFC,
        "b": 0x5AC635D8AA3A93E7B3EBBD55769886BC651D06B0CC53B0F63BCE3C3E27D2604B,
        "n": 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551,
        "gx": 0x6B17D1F2E12C4247F8BCE6E563A440F277037D812DEB33A0F4A13945D898C296,
        "gy": 0x4FE342E2FE1A7F9B8EE7EB4A7C0F9E162BCE33576B315ECECBB6406837BF51F5,
    },
}

_Point = Optional[Tuple[int, int]]


def _ec_add(p1: _Point, p2: _Point, curve: str) -> _Point:
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    c = _CURVES[curve]
    p, a = c["p"], c["a"]
    x1, y1 = p1
    x2, y2 = p2
    if x1 == x2:
        if (y1 + y2) % p == 0:
            return None
        lam = ((3 * x1 * x1 + a) * pow(2 * y1, -1, p)) % p
    else:
        lam = ((y2 - y1) * pow((x2 - x1) % p, -1, p)) % p
    x3 = (lam * lam - x1 - x2) % p
    y3 = (lam * (x1 - x3) - y1) % p
    return (x3, y3)


def _ec_mul(k: int, point: _Point, curve: str) -> _Point:
    c = _CURVES[curve]
    k %= c["n"]
    if k == 0 or point is None:
        return None
    result: _Point = None
    addend: _Point = point
    while k:
        if k & 1:
            result = _ec_add(result, addend, curve)
        addend = _ec_add(addend, addend, curve)
        k >>= 1
    return result


def _decompress_point(compressed: bytes, curve: str) -> Tuple[int, int]:
    if len(compressed) != 33 or compressed[0] not in (0x02, 0x03):
        raise ValueError("Invalid compressed SEC1 point")
    c = _CURVES[curve]
    p, a, b = c["p"], c["a"], c["b"]
    x = int.from_bytes(compressed[1:], "big")
    if x >= p:
        raise ValueError("SEC1 x coordinate >= field prime")
    rhs = (pow(x, 3, p) + a * x + b) % p
    y = pow(rhs, (p + 1) // 4, p)
    if (y * y) % p != rhs:
        raise ValueError(f"Point is not on curve {curve}")
    want_odd = compressed[0] == 0x03
    if (y & 1) != (1 if want_odd else 0):
        y = p - y
    return (x, y)


def _compress_point(pt: Tuple[int, int]) -> bytes:
    x, y = pt
    prefix = 0x03 if (y & 1) else 0x02
    return bytes([prefix]) + x.to_bytes(32, "big")


def is_low_s(sig: bytes, curve: str) -> bool:
    """Return True iff sig is 64-byte compact ECDSA with 1 <= r < n and 1 <= s <= n/2."""
    if not isinstance(sig, (bytes, bytearray)) or len(sig) != 64:
        return False
    c = _CURVES.get(curve)
    if c is None:
        return False
    n = c["n"]
    r = int.from_bytes(sig[:32], "big")
    s = int.from_bytes(sig[32:], "big")
    return (1 <= r < n) and (1 <= s <= (n >> 1))


def verify_ecdsa_sha256(
    message: bytes,
    sig: bytes,
    multikey: str,
    *,
    require_low_s: bool = True,
) -> bool:
    """Verify a 64-byte compact ECDSA-SHA256 signature against an ATProto Multikey."""
    if not isinstance(sig, (bytes, bytearray)) or len(sig) != 64:
        return False
    try:
        curve, comp_pub = parse_multikey(multikey)
        pub_pt = _decompress_point(comp_pub, curve)
    except ValueError:
        return False
    c = _CURVES[curve]
    n = c["n"]
    r = int.from_bytes(sig[:32], "big")
    s = int.from_bytes(sig[32:], "big")
    if not (1 <= r < n and 1 <= s < n):
        return False
    if require_low_s and s > (n >> 1):
        return False
    z = int.from_bytes(hashlib.sha256(message).digest(), "big")
    w = pow(s, -1, n)
    u1 = (z * w) % n
    u2 = (r * w) % n
    g_pt = (c["gx"], c["gy"])
    pt = _ec_add(_ec_mul(u1, g_pt, curve), _ec_mul(u2, pub_pt, curve), curve)
    if pt is None:
        return False
    return (pt[0] % n) == r


def ecdsa_sign_test_only(
    message: bytes,
    privkey_int: int,
    curve: str,
    *,
    force_high_s: bool = False,
) -> Tuple[bytes, str]:
    """Deterministic test-fixture signer returning (64-byte sig, multikey)."""
    c = _CURVES[curve]
    n = c["n"]
    if not (1 <= privkey_int < n):
        raise ValueError("Private key out of curve order range")
    g_pt = (c["gx"], c["gy"])
    pub_pt = _ec_mul(privkey_int, g_pt, curve)
    if pub_pt is None:
        raise ValueError("Invalid private key")
    multikey = format_multikey(curve, _compress_point(pub_pt))
    digest = hashlib.sha256(message).digest()
    z = int.from_bytes(digest, "big")
    priv_bytes = privkey_int.to_bytes(32, "big")
    counter = 0
    while True:
        k_bytes = hmac.new(
            priv_bytes, digest + counter.to_bytes(4, "big"), hashlib.sha256
        ).digest()
        counter += 1
        k = int.from_bytes(k_bytes, "big") % n
        if k == 0:
            continue
        r_pt = _ec_mul(k, g_pt, curve)
        if r_pt is None:
            continue
        r = r_pt[0] % n
        if r == 0:
            continue
        s = (pow(k, -1, n) * (z + r * privkey_int)) % n
        if s == 0:
            continue
        half_n = n >> 1
        if force_high_s:
            if s <= half_n:
                s = n - s
        else:
            if s > half_n:
                s = n - s
        return r.to_bytes(32, "big") + s.to_bytes(32, "big"), multikey


# ============================================================================
# Section B: Canonical DRISL-CBOR Codec & ATProto $link/$bytes JSON Bridge
# ============================================================================


class DrislCborError(ValueError):
    """Structured DRISL-CBOR validation/decoding error."""

    def __init__(self, code: str, message: str = "") -> None:
        self.code = code
        super().__init__(f"{code}: {message}" if message else code)


def _encode_cbor_uint(major: int, val: int) -> bytes:
    mt = major << 5
    if val < 24:
        return bytes([mt | val])
    if val <= 0xFF:
        return struct.pack(">BB", mt | 24, val)
    if val <= 0xFFFF:
        return struct.pack(">BH", mt | 25, val)
    if val <= 0xFFFFFFFF:
        return struct.pack(">BI", mt | 26, val)
    if val <= 0xFFFFFFFFFFFFFFFF:
        return struct.pack(">BQ", mt | 27, val)
    raise DrislCborError("int_out_of_range", f"Integer too large: {val}")


def encode_drisl(value: Any) -> bytes:
    """Encode Python value to strict canonical DRISL-CBOR (float-forbidding, RFC 8949)."""
    if isinstance(value, float):
        raise DrislCborError("float_forbidden", f"DRISL forbids float: {value!r}")
    if value is None:
        return b"\xf6"
    if isinstance(value, bool):
        return b"\xf5" if value else b"\xf4"
    if isinstance(value, int):
        if value >= 0:
            if value > (1 << 63) - 1:
                raise DrislCborError("int_out_of_range", f"Signed i64 overflow: {value}")
            return _encode_cbor_uint(0, value)
        if value < -(1 << 63):
            raise DrislCborError("int_out_of_range", f"Signed i64 underflow: {value}")
        return _encode_cbor_uint(1, -1 - value)
    if isinstance(value, (bytes, bytearray)):
        raw = bytes(value)
        return _encode_cbor_uint(2, len(raw)) + raw
    if isinstance(value, str):
        utf8 = value.encode("utf-8")
        return _encode_cbor_uint(3, len(utf8)) + utf8
    if isinstance(value, CidV1):
        payload = value.to_tag42_payload()
        return b"\xd8\x2a" + _encode_cbor_uint(2, len(payload)) + payload
    if isinstance(value, (list, tuple)):
        parts = [_encode_cbor_uint(4, len(value))]
        for item in value:
            parts.append(encode_drisl(item))
        return b"".join(parts)
    if isinstance(value, dict):
        encoded_items: List[Tuple[bytes, bytes, bytes]] = []
        for k, v in value.items():
            if not isinstance(k, str):
                raise DrislCborError(
                    "invalid_map_key_type", f"Map key must be str, got {type(k).__name__}"
                )
            k_utf8 = k.encode("utf-8")
            k_cbor = _encode_cbor_uint(3, len(k_utf8)) + k_utf8
            v_cbor = encode_drisl(v)
            encoded_items.append((k_utf8, k_cbor, v_cbor))
        # RFC 8949 §4.2.1 canonical key ordering: shortest encoded length, then bytewise
        encoded_items.sort(key=lambda item: (len(item[0]), item[0]))
        parts = [_encode_cbor_uint(5, len(encoded_items))]
        for _, k_cbor, v_cbor in encoded_items:
            parts.append(k_cbor)
            parts.append(v_cbor)
        return b"".join(parts)
    raise DrislCborError("unsupported_type", f"Cannot DRISL-encode {type(value).__name__}")


def _read_cbor_arg(buf: bytes, offset: int, ai: int, strict: bool) -> Tuple[int, int]:
    if ai < 24:
        return ai, offset
    if ai == 24:
        if offset + 1 > len(buf):
            raise DrislCborError("truncated", "Truncated 1-byte CBOR arg")
        val = buf[offset]
        if strict and val < 24:
            raise DrislCborError("non_canonical_int", f"Non-minimal 1-byte arg {val}")
        return val, offset + 1
    if ai == 25:
        if offset + 2 > len(buf):
            raise DrislCborError("truncated", "Truncated 2-byte CBOR arg")
        val = struct.unpack_from(">H", buf, offset)[0]
        if strict and val < 256:
            raise DrislCborError("non_canonical_int", f"Non-minimal 2-byte arg {val}")
        return val, offset + 2
    if ai == 26:
        if offset + 4 > len(buf):
            raise DrislCborError("truncated", "Truncated 4-byte CBOR arg")
        val = struct.unpack_from(">I", buf, offset)[0]
        if strict and val < 65536:
            raise DrislCborError("non_canonical_int", f"Non-minimal 4-byte arg {val}")
        return val, offset + 4
    if ai == 27:
        if offset + 8 > len(buf):
            raise DrislCborError("truncated", "Truncated 8-byte CBOR arg")
        val = struct.unpack_from(">Q", buf, offset)[0]
        if strict and val < 4294967296:
            raise DrislCborError("non_canonical_int", f"Non-minimal 8-byte arg {val}")
        return val, offset + 8
    if ai == 31:
        raise DrislCborError("indefinite_length", "Indefinite-length CBOR forbidden in DRISL")
    raise DrislCborError("invalid_additional_info", f"Reserved CBOR additional info {ai}")


def _decode_drisl_one(buf: bytes, offset: int, strict: bool) -> Tuple[Any, int]:
    if offset >= len(buf):
        raise DrislCborError("truncated", f"Unexpected EOF at offset {offset}")
    initial = buf[offset]
    major = initial >> 5
    ai = initial & 0x1F
    pos = offset + 1

    if major == 0:
        val, pos = _read_cbor_arg(buf, pos, ai, strict)
        return val, pos
    if major == 1:
        val, pos = _read_cbor_arg(buf, pos, ai, strict)
        return -1 - val, pos
    if major == 2:
        length, pos = _read_cbor_arg(buf, pos, ai, strict)
        if pos + length > len(buf):
            raise DrislCborError("truncated", "Truncated byte string")
        return buf[pos : pos + length], pos + length
    if major == 3:
        length, pos = _read_cbor_arg(buf, pos, ai, strict)
        if pos + length > len(buf):
            raise DrislCborError("truncated", "Truncated text string")
        try:
            s = buf[pos : pos + length].decode("utf-8")
        except UnicodeDecodeError as exc:
            raise DrislCborError("invalid_utf8", str(exc)) from exc
        return s, pos + length
    if major == 4:
        count, pos = _read_cbor_arg(buf, pos, ai, strict)
        items: List[Any] = []
        for _ in range(count):
            val, pos = _decode_drisl_one(buf, pos, strict)
            items.append(val)
        return items, pos
    if major == 5:
        count, pos = _read_cbor_arg(buf, pos, ai, strict)
        out: Dict[str, Any] = {}
        prev_key_sort: Optional[Tuple[int, bytes]] = None
        for _ in range(count):
            if pos >= len(buf):
                raise DrislCborError("truncated", "Truncated map key")
            if (buf[pos] >> 5) != 3:
                raise DrislCborError("invalid_map_key_type", "CBOR map key must be text string")
            k, pos = _decode_drisl_one(buf, pos, strict)
            k_utf8 = k.encode("utf-8")
            cur_sort = (len(k_utf8), k_utf8)
            if k in out:
                raise DrislCborError("duplicate_key", f"Duplicate map key {k!r}")
            if strict and prev_key_sort is not None and cur_sort <= prev_key_sort:
                raise DrislCborError(
                    "non_canonical_key_order",
                    f"Map key {k!r} out of RFC 8949 canonical order",
                )
            prev_key_sort = cur_sort
            v, pos = _decode_drisl_one(buf, pos, strict)
            out[k] = v
        return out, pos
    if major == 6:
        tag_num, pos = _read_cbor_arg(buf, pos, ai, strict)
        if tag_num != 42:
            raise DrislCborError("invalid_tag", f"CBOR tag {tag_num} forbidden (only Tag 42 allowed)")
        if pos >= len(buf) or (buf[pos] >> 5) != 2:
            raise DrislCborError("invalid_tag42_cid", "Tag 42 payload must be byte string")
        payload, pos = _decode_drisl_one(buf, pos, strict)
        if not isinstance(payload, bytes) or len(payload) < 2 or payload[0] != 0x00:
            raise DrislCborError("invalid_tag42_cid", "Tag 42 byte string must begin with 0x00")
        try:
            cid = CidV1.from_bytes(payload[1:], strict_blessed=strict)
        except ValueError as exc:
            raise DrislCborError("invalid_tag42_cid", str(exc)) from exc
        return cid, pos
    if major == 7:
        if ai in (25, 26, 27):
            raise DrislCborError("float_forbidden", f"CBOR float (ai={ai}) forbidden in DRISL")
        if ai == 20:
            return False, pos
        if ai == 21:
            return True, pos
        if ai == 22:
            return None, pos
        if ai == 31:
            raise DrislCborError("indefinite_length", "Break stop code forbidden in DRISL")
        raise DrislCborError("invalid_simple", f"Disallowed CBOR simple value ai={ai}")
    raise DrislCborError("invalid_major", f"Unknown CBOR major type {major}")


def decode_drisl(buf: bytes, *, strict: bool = True) -> Any:
    """Decode exactly one canonical DRISL-CBOR item, rejecting trailing bytes."""
    val, end = _decode_drisl_one(buf, 0, strict)
    if end != len(buf):
        raise DrislCborError(
            "trailing_bytes", f"Found {len(buf) - end} trailing bytes after CBOR item"
        )
    return val


def decode_drisl_items(
    buf: bytes,
    *,
    expected_count: Optional[int] = None,
    strict: bool = True,
) -> List[Any]:
    """Decode concatenated DRISL-CBOR items (e.g. exact 2-item firehose frames)."""
    items: List[Any] = []
    pos = 0
    while pos < len(buf):
        val, pos = _decode_drisl_one(buf, pos, strict)
        items.append(val)
    if expected_count is not None and len(items) != expected_count:
        raise DrislCborError(
            "unexpected_item_count",
            f"Expected {expected_count} CBOR items, decoded {len(items)}",
        )
    return items


def drisl_to_atproto_json(val: Any) -> Any:
    """Convert DRISL Python tree to ATProto JSON data model ($link / $bytes)."""
    if isinstance(val, float):
        raise DrislCborError("float_forbidden", f"Float forbidden in ATProto data model: {val!r}")
    if isinstance(val, CidV1):
        return {"$link": val.to_str()}
    if isinstance(val, (bytes, bytearray)):
        return {"$bytes": base64.b64encode(bytes(val)).decode("ascii").rstrip("=")}
    if isinstance(val, list):
        return [drisl_to_atproto_json(item) for item in val]
    if isinstance(val, dict):
        return {k: drisl_to_atproto_json(v) for k, v in val.items()}
    return val


def atproto_json_to_drisl(val: Any) -> Any:
    """Convert ATProto JSON data model ($link / $bytes) into DRISL Python tree."""
    if isinstance(val, float):
        raise DrislCborError("float_forbidden", f"Float forbidden in ATProto JSON: {val!r}")
    if isinstance(val, list):
        return [atproto_json_to_drisl(item) for item in val]
    if isinstance(val, dict):
        if len(val) == 1 and "$link" in val:
            if not isinstance(val["$link"], str):
                raise DrislCborError("invalid_link", "$link value must be str")
            return CidV1.from_str(val["$link"])
        if len(val) == 1 and "$bytes" in val:
            b64 = val["$bytes"]
            if not isinstance(b64, str):
                raise DrislCborError("invalid_bytes", "$bytes value must be str")
            padded = b64 + ("=" * ((-len(b64)) % 4))
            return base64.b64decode(padded, validate=True)
        return {k: atproto_json_to_drisl(v) for k, v in val.items()}
    return val


# ============================================================================
# Section C: CARv1 Reader/Writer, Commit v3 & Deterministic MST Verifier
# ============================================================================


@dataclass
class CarV1:
    """Parsed IPLD CARv1 archive."""

    roots: List[CidV1]
    blocks: Dict[str, bytes]
    entries: List[Tuple[CidV1, bytes]]


def parse_car_v1(
    data: bytes,
    *,
    verify_cids: bool = True,
    strict_cbor: bool = True,
) -> CarV1:
    """Parse and cryptographically verify a CARv1 byte stream."""
    if not data:
        raise ValueError("Empty CARv1 byte stream")
    hdr_len, pos = read_uvarint(data, 0)
    if hdr_len == 0 or pos + hdr_len > len(data):
        raise ValueError(f"Invalid CARv1 header length {hdr_len}")
    hdr = decode_drisl(data[pos : pos + hdr_len], strict=strict_cbor)
    pos += hdr_len
    if not isinstance(hdr, dict) or hdr.get("version") != 1:
        raise ValueError(f"CARv1 header must have version == 1, got {hdr!r}")
    roots = hdr.get("roots")
    if not isinstance(roots, list) or not roots or not all(isinstance(r, CidV1) for r in roots):
        raise ValueError(f"CARv1 header must have non-empty CidV1 roots list, got {roots!r}")

    blocks: Dict[str, bytes] = {}
    entries: List[Tuple[CidV1, bytes]] = []
    while pos < len(data):
        sec_len, pos = read_uvarint(data, pos)
        if sec_len == 0 or pos + sec_len > len(data):
            raise ValueError(f"Truncated CARv1 block section (len={sec_len})")
        sec = data[pos : pos + sec_len]
        pos += sec_len
        cid, cid_end = CidV1.from_bytes_prefix(sec, 0, strict_blessed=True)
        blk = sec[cid_end:]
        if verify_cids and not cid.verify_bytes(blk):
            raise ValueError(f"CARv1 block SHA-256 mismatch for {cid.to_str()}")
        blocks[cid.to_str()] = blk
        entries.append((cid, blk))
    return CarV1(roots=roots, blocks=blocks, entries=entries)


def encode_car_v1(
    roots: Sequence[CidV1],
    blocks: Sequence[Tuple[CidV1, bytes]],
) -> bytes:
    """Encode roots and (CidV1, block_bytes) pairs into canonical CARv1."""
    hdr = encode_drisl({"roots": list(roots), "version": 1})
    out = [encode_uvarint(len(hdr)), hdr]
    for cid, blk in blocks:
        sec = cid.raw_bytes + blk
        out.append(encode_uvarint(len(sec)))
        out.append(sec)
    return b"".join(out)


def mst_key_depth(key: Union[str, bytes]) -> int:
    """Compute ATProto fanout-4 MST layer depth (leading zero bit-pairs of SHA-256(key))."""
    raw = key.encode("utf-8") if isinstance(key, str) else key
    digest = hashlib.sha256(raw).digest()
    zeros = 0
    for byte in digest:
        if byte == 0:
            zeros += 4
            continue
        if byte < 4:
            zeros += 3
        elif byte < 16:
            zeros += 2
        elif byte < 64:
            zeros += 1
        break
    return zeros


def verify_commit_v3(
    commit: Any,
    *,
    expected_did: Optional[str] = None,
    multikey: Optional[str] = None,
) -> Dict[str, Any]:
    """Validate ATProto Commit v3 structure and optional low-S ECDSA signature."""
    if not isinstance(commit, dict):
        raise ValueError("Commit v3 must be a CBOR map")
    if commit.get("version") != 3:
        raise ValueError(f"Expected Commit version 3, got {commit.get('version')!r}")
    if "prev" not in commit:
        raise ValueError("Commit v3 MUST explicitly include 'prev' key (even when None)")
    if commit["prev"] is not None and not isinstance(commit["prev"], CidV1):
        raise ValueError(f"Commit v3 'prev' must be None or CidV1, got {commit['prev']!r}")
    did = commit.get("did")
    if not isinstance(did, str) or not DID_RE.fullmatch(did):
        raise ValueError(f"Invalid Commit v3 did: {did!r}")
    if expected_did is not None and did != expected_did:
        raise ValueError(f"Commit DID mismatch: expected {expected_did}, got {did}")
    rev = commit.get("rev")
    if not isinstance(rev, str) or not TID_RE.fullmatch(rev):
        raise ValueError(f"Invalid Commit v3 rev TID: {rev!r}")
    data_cid = commit.get("data")
    if not isinstance(data_cid, CidV1) or data_cid.codec != CODEC_DAG_CBOR:
        raise ValueError(f"Commit v3 'data' must be dag-cbor CIDv1, got {data_cid!r}")
    sig = commit.get("sig")
    if not isinstance(sig, bytes) or len(sig) != 64:
        raise ValueError("Commit v3 'sig' must be 64-byte compact ECDSA bytes")
    if multikey is not None:
        unsigned = {k: v for k, v in commit.items() if k != "sig"}
        unsigned_cbor = encode_drisl(unsigned)
        if not verify_ecdsa_sha256(unsigned_cbor, sig, multikey, require_low_s=True):
            raise ValueError(f"Commit v3 low-S ECDSA verification failed for {did}")
    return commit


def walk_car_mst(car: CarV1, root_cid: CidV1) -> Dict[str, CidV1]:
    """Walk an MST rooted at root_cid inside car, validating ATProto MST invariants."""
    root_key = root_cid.to_str()
    if root_key not in car.blocks:
        raise ValueError(f"MST root block {root_key} missing from CARv1")
    root_node = decode_drisl(car.blocks[root_key], strict=True)
    if not isinstance(root_node, dict) or set(root_node.keys()) != {"e", "l"}:
        raise ValueError(f"Invalid MST node keys at root: {root_node!r}")
    if root_node["l"] is None and root_node["e"] == []:
        if root_key != EMPTY_MST_ROOT_CID:
            raise ValueError(f"Empty MST root CID mismatch: {root_key} != {EMPTY_MST_ROOT_CID}")
        return {}

    records: Dict[str, CidV1] = {}
    last_key_bytes: Optional[bytes] = None

    def _visit(cid: CidV1, expected_layer: Optional[int], is_root: bool) -> int:
        nonlocal last_key_bytes
        ck = cid.to_str()
        if ck not in car.blocks:
            raise ValueError(f"Missing MST node block {ck}")
        node = decode_drisl(car.blocks[ck], strict=True)
        if not isinstance(node, dict) or set(node.keys()) != {"e", "l"}:
            raise ValueError(f"Invalid MST node schema in {ck}")
        left = node["l"]
        entries = node["e"]
        if left is not None and not isinstance(left, CidV1):
            raise ValueError(f"MST node 'l' must be None or CidV1 in {ck}")
        if not isinstance(entries, list):
            raise ValueError(f"MST node 'e' must be list in {ck}")
        if not entries and left is None:
            raise ValueError(f"Forbidden empty non-root MST node {ck}")
        if is_root and not entries and left is not None:
            raise ValueError("Forbidden empty top MST node with single left pointer")

        layer: Optional[int] = expected_layer
        prev_full = b""
        if left is not None:
            child_expected = (layer - 1) if layer is not None else None
            child_layer = _visit(left, child_expected, False)
            if layer is None:
                layer = child_layer + 1

        for idx, ent in enumerate(entries):
            if not isinstance(ent, dict) or set(ent.keys()) != {"k", "p", "t", "v"}:
                raise ValueError(f"Invalid MST entry schema in {ck}: {ent!r}")
            p_len = ent["p"]
            k_suffix = ent["k"]
            val_cid = ent["v"]
            right_t = ent["t"]
            if not isinstance(p_len, int) or p_len < 0 or p_len > len(prev_full):
                raise ValueError(f"Invalid MST prefix length p={p_len} in {ck}")
            if idx == 0 and p_len != 0:
                raise ValueError(f"First MST entry must have p == 0, got {p_len}")
            if not isinstance(k_suffix, bytes):
                raise ValueError("MST entry 'k' must be bytes")
            if not isinstance(val_cid, CidV1):
                raise ValueError("MST entry 'v' must be CidV1")
            if right_t is not None and not isinstance(right_t, CidV1):
                raise ValueError("MST entry 't' must be None or CidV1")
            full_bytes = prev_full[:p_len] + k_suffix
            prev_full = full_bytes
            if last_key_bytes is not None and full_bytes <= last_key_bytes:
                raise ValueError("MST keys are not strictly ascending bytewise")
            last_key_bytes = full_bytes
            key_str = full_bytes.decode("utf-8")
            depth = mst_key_depth(full_bytes)
            if layer is None:
                layer = depth
            elif depth != layer:
                raise ValueError(f"MST key {key_str!r} depth {depth} != node layer {layer}")
            records[key_str] = val_cid
            if right_t is not None:
                _visit(right_t, layer - 1, False)

        if layer is None:
            raise ValueError(f"Unable to determine MST layer for {ck}")
        return layer

    _visit(root_cid, None, True)
    return records


# ============================================================================
# Section D: Minimal RFC 6455 WebSocket Client & RFC 8878 ZSTD Header Parser
# ============================================================================

_WS_MAGIC_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
ZSTD_MAGIC = b"\x28\xb5\x2f\xfd"


class WsError(RuntimeError):
    """Base WebSocket client error."""


class WsHandshakeError(WsError):
    """Non-101 HTTP response during RFC 6455 WebSocket upgrade."""

    def __init__(
        self,
        status_code: int,
        reason: str,
        headers: Dict[str, str],
        body: bytes,
    ) -> None:
        self.status_code = status_code
        self.reason = reason
        self.headers = headers
        self.body = body
        preview = body[:240].decode("utf-8", errors="replace")
        super().__init__(f"WebSocket handshake failed: HTTP {status_code} {reason}: {preview}")


class WsTimeoutError(WsError):
    """Timed out waiting for WebSocket bytes or frame."""


class WsCloseError(WsError):
    """Peer closed the WebSocket connection."""

    def __init__(self, code: int, reason: str = "") -> None:
        self.code = code
        self.reason = reason
        super().__init__(f"WebSocket closed (code={code}, reason={reason!r})")


@dataclass
class WsFrame:
    """Decoded RFC 6455 WebSocket message/control frame."""

    opcode: int
    payload: bytes
    close_code: Optional[int] = None
    close_reason: str = ""


class WsClient:
    """Minimal pure-stdlib RFC 6455 WebSocket client supporting ws:// and wss://."""

    def __init__(self, sock: socket.socket, rx_buf: bytes = b"") -> None:
        self._sock = sock
        self._rx_buf = bytearray(rx_buf)
        self._closed = False

    @classmethod
    def connect(
        cls,
        url: str,
        *,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 5.0,
        ssl_verify: bool = True,
    ) -> "WsClient":
        parsed = urllib.parse.urlsplit(url)
        scheme = parsed.scheme.lower()
        if scheme not in ("ws", "wss"):
            raise WsError(f"Unsupported WebSocket URL scheme: {url!r}")
        host = parsed.hostname
        if not host:
            raise WsError(f"Missing host in WebSocket URL: {url!r}")
        port = parsed.port or (443 if scheme == "wss" else 80)
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"

        raw_sock = socket.create_connection((host, port), timeout=timeout)
        sock: socket.socket = raw_sock
        if scheme == "wss":
            ctx = (
                ssl.create_default_context()
                if ssl_verify
                else ssl._create_unverified_context()
            )
            try:
                sock = ctx.wrap_socket(raw_sock, server_hostname=host)
            except Exception:
                raw_sock.close()
                raise

        try:
            sock.settimeout(timeout)
            ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
            host_hdr = host if parsed.port is None else f"{host}:{port}"
            req_headers = {
                "Host": host_hdr,
                "Upgrade": "websocket",
                "Connection": "Upgrade",
                "Sec-WebSocket-Key": ws_key,
                "Sec-WebSocket-Version": "13",
            }
            if headers:
                for k, v in headers.items():
                    req_headers[k] = v
            lines = [f"GET {path} HTTP/1.1"]
            for k, v in req_headers.items():
                lines.append(f"{k}: {v}")
            lines.append("")
            lines.append("")
            sock.sendall("\r\n".join(lines).encode("utf-8"))

            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                chunk = sock.recv(4096)
                if not chunk:
                    raise WsError("EOF during WebSocket HTTP upgrade handshake")
                buf.extend(chunk)
                if len(buf) > 65536:
                    raise WsError("WebSocket HTTP upgrade response header too large")

            split_idx = buf.index(b"\r\n\r\n")
            hdr_bytes = bytes(buf[:split_idx])
            leftover = bytes(buf[split_idx + 4 :])
            hdr_lines = hdr_bytes.decode("iso-8859-1").split("\r\n")
            status_parts = hdr_lines[0].split(" ", 2)
            if len(status_parts) < 2 or not status_parts[1].isdigit():
                raise WsError(f"Malformed HTTP status line: {hdr_lines[0]!r}")
            status_code = int(status_parts[1])
            reason = status_parts[2] if len(status_parts) > 2 else ""
            resp_headers: Dict[str, str] = {}
            for line in hdr_lines[1:]:
                if ":" in line:
                    hk, hv = line.split(":", 1)
                    resp_headers[hk.strip().lower()] = hv.strip()

            if status_code != 101:
                body = bytearray(leftover)
                cl_str = resp_headers.get("content-length")
                if cl_str and cl_str.isdigit():
                    want = int(cl_str)
                    sock.settimeout(min(timeout, 1.5))
                    while len(body) < want:
                        try:
                            part = sock.recv(min(4096, want - len(body)))
                        except OSError:
                            break
                        if not part:
                            break
                        body.extend(part)
                sock.close()
                raise WsHandshakeError(status_code, reason, resp_headers, bytes(body))

            expected_accept = base64.b64encode(
                hashlib.sha1((ws_key + _WS_MAGIC_GUID).encode("ascii")).digest()
            ).decode("ascii")
            got_accept = resp_headers.get("sec-websocket-accept", "")
            if got_accept != expected_accept:
                sock.close()
                raise WsError(
                    f"Invalid Sec-WebSocket-Accept: expected {expected_accept!r}, got {got_accept!r}"
                )
            return cls(sock, rx_buf=leftover)
        except Exception:
            try:
                sock.close()
            except OSError:
                pass
            raise

    def _read_exact(self, n: int, deadline: float) -> bytes:
        while len(self._rx_buf) < n:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise WsTimeoutError(f"Timed out waiting for {n} bytes on WebSocket")
            self._sock.settimeout(remaining)
            try:
                chunk = self._sock.recv(max(4096, n - len(self._rx_buf)))
            except socket.timeout as exc:
                raise WsTimeoutError("Timed out reading from WebSocket") from exc
            if not chunk:
                raise WsCloseError(1006, "unexpected EOF")
            self._rx_buf.extend(chunk)
        out = bytes(self._rx_buf[:n])
        del self._rx_buf[:n]
        return out

    def send_frame(self, opcode: int, payload: bytes) -> None:
        if self._closed:
            raise WsError("Cannot send on closed WebSocket")
        mask_key = os.urandom(4)
        length = len(payload)
        hdr = bytearray([0x80 | (opcode & 0x0F)])
        if length < 126:
            hdr.append(0x80 | length)
        elif length <= 0xFFFF:
            hdr.append(0x80 | 126)
            hdr.extend(struct.pack(">H", length))
        else:
            hdr.append(0x80 | 127)
            hdr.extend(struct.pack(">Q", length))
        hdr.extend(mask_key)
        masked = bytes(b ^ mask_key[i & 3] for i, b in enumerate(payload))
        self._sock.sendall(bytes(hdr) + masked)

    def send_text(self, text: str) -> None:
        self.send_frame(0x1, text.encode("utf-8"))

    def send_binary(self, data: bytes) -> None:
        self.send_frame(0x2, data)

    def send_ping(self, data: bytes = b"") -> None:
        self.send_frame(0x9, data)

    def send_pong(self, data: bytes = b"") -> None:
        self.send_frame(0xA, data)

    def recv_frame(self, *, timeout: float = 5.0, auto_pong: bool = True) -> WsFrame:
        deadline = time.monotonic() + timeout
        frag_opcode: Optional[int] = None
        frag_buf = bytearray()

        while True:
            b0, b1 = self._read_exact(2, deadline)
            fin = bool(b0 & 0x80)
            opcode = b0 & 0x0F
            masked = bool(b1 & 0x80)
            length = b1 & 0x7F
            if length == 126:
                length = struct.unpack(">H", self._read_exact(2, deadline))[0]
            elif length == 127:
                length = struct.unpack(">Q", self._read_exact(8, deadline))[0]
            mask_key = self._read_exact(4, deadline) if masked else None
            payload = self._read_exact(length, deadline) if length else b""
            if mask_key is not None:
                payload = bytes(b ^ mask_key[i & 3] for i, b in enumerate(payload))

            if opcode == 0x9:  # PING
                if auto_pong:
                    self.send_pong(payload)
                    continue
                return WsFrame(opcode=0x9, payload=payload)
            if opcode == 0xA:  # PONG
                if auto_pong and frag_opcode is not None:
                    continue
                return WsFrame(opcode=0xA, payload=payload)
            if opcode == 0x8:  # CLOSE
                code = 1005
                reason = ""
                if len(payload) >= 2:
                    code = struct.unpack(">H", payload[:2])[0]
                    reason = payload[2:].decode("utf-8", errors="replace")
                return WsFrame(opcode=0x8, payload=payload, close_code=code, close_reason=reason)

            if opcode in (0x1, 0x2):
                if fin and frag_opcode is None:
                    return WsFrame(opcode=opcode, payload=payload)
                frag_opcode = opcode
                frag_buf = bytearray(payload)
            elif opcode == 0x0:
                if frag_opcode is None:
                    raise WsError("Unexpected continuation WebSocket frame")
                frag_buf.extend(payload)
                if fin:
                    return WsFrame(opcode=frag_opcode, payload=bytes(frag_buf))
            else:
                raise WsError(f"Unsupported WebSocket opcode 0x{opcode:x}")

    def close(self, code: int = 1000, reason: str = "") -> None:
        if self._closed:
            return
        try:
            payload = struct.pack(">H", code) + reason.encode("utf-8")[:123]
            self.send_frame(0x8, payload)
        except OSError:
            pass
        finally:
            self._closed = True
            try:
                self._sock.close()
            except OSError:
                pass

    def __enter__(self) -> "WsClient":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()


def recv_cbor_firehose_frame(
    ws: WsClient,
    *,
    timeout: float = 5.0,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Receive one ATProto binary firehose frame and decode exact 2 DRISL-CBOR items."""
    frame = ws.recv_frame(timeout=timeout, auto_pong=True)
    if frame.opcode == 0x8:
        raise WsCloseError(frame.close_code or 1000, frame.close_reason)
    if frame.opcode != 0x2:
        raise WsError(f"Expected binary CBOR firehose frame (0x2), got opcode 0x{frame.opcode:x}")
    header, payload = decode_drisl_items(frame.payload, expected_count=2, strict=True)
    if not isinstance(header, dict) or not isinstance(payload, dict):
        raise DrislCborError(
            "invalid_firehose_frame", "Firehose frame items must both be CBOR maps"
        )
    return header, payload


def parse_zstd_frame_header(data: bytes) -> Dict[str, Any]:
    """Pure-Python RFC 8878 Zstandard frame header validator."""
    if len(data) < 6 or data[:4] != ZSTD_MAGIC:
        raise ValueError(f"Invalid ZSTD frame magic: {data[:4].hex()!r}")
    fhd = data[4]
    fcs_flag = (fhd >> 6) & 0x3
    single_segment = bool((fhd >> 5) & 0x1)
    content_checksum = bool((fhd >> 2) & 0x1)
    dict_id_flag = fhd & 0x3
    pos = 5
    window_desc = None
    if not single_segment:
        window_desc = data[pos]
        pos += 1
    dict_id_sizes = (0, 1, 2, 4)
    did_len = dict_id_sizes[dict_id_flag]
    if pos + did_len > len(data):
        raise ValueError("Truncated ZSTD Dictionary_ID field")
    dict_id = int.from_bytes(data[pos : pos + did_len], "little") if did_len else 0
    return {
        "magic_ok": True,
        "fcs_flag": fcs_flag,
        "single_segment": single_segment,
        "content_checksum": content_checksum,
        "window_descriptor": window_desc,
        "dict_id_flag": dict_id_flag,
        "dict_id": dict_id,
        "frame_len": len(data),
    }


def decompress_zstd_if_available(
    data: bytes,
    *,
    max_output: int = 4 * 1024 * 1024,
) -> Optional[bytes]:
    """Optional stdlib ctypes libzstd.so.1 decompression helper (returns None if libzstd absent)."""
    lib_name = ctypes.util.find_library("zstd")
    if not lib_name:
        return None
    try:
        lib = ctypes.CDLL(lib_name)
        lib.ZSTD_decompress.argtypes = [
            ctypes.c_void_p,
            ctypes.c_size_t,
            ctypes.c_void_p,
            ctypes.c_size_t,
        ]
        lib.ZSTD_decompress.restype = ctypes.c_size_t
        lib.ZSTD_isError.argtypes = [ctypes.c_size_t]
        lib.ZSTD_isError.restype = ctypes.c_uint
    except (OSError, AttributeError):
        return None
    out_buf = ctypes.create_string_buffer(max_output)
    res = lib.ZSTD_decompress(out_buf, max_output, data, len(data))
    if lib.ZSTD_isError(res):
        return None
    return out_buf.raw[:res]


# ============================================================================
# Section E: JWT, RFC-9651 Labelers, Ozone Labels, Syntax Regexes & UTF-8 Corpus
# ============================================================================

DID_RE = re.compile(r"^did:[a-z]+:[a-zA-Z0-9._:%-]*[a-zA-Z0-9._-]$")
HANDLE_RE = re.compile(
    r"^([a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?\.)+[a-zA-Z]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$"
)
NSID_RE = re.compile(
    r"^[a-zA-Z]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+(\.[a-zA-Z]([a-zA-Z0-9]{0,62})?)$"
)
TID_RE = re.compile(r"^[234567abcdefghij][234567abcdefghijklmnopqrstuvwxyz]{12}$")
RKEY_RE = re.compile(r"^[a-zA-Z0-9.\-_~]{1,512}$")
AT_URI_RE = re.compile(
    r"^at://(did:[a-z]+:[a-zA-Z0-9._:%-]*[a-zA-Z0-9._-]|[a-zA-Z0-9.-]+)(/[a-zA-Z0-9.-]+(/[a-zA-Z0-9.\-_~]+)?)?$"
)
APP_PASSWORD_RE = re.compile(r"^[a-z0-9]{4}(-[a-z0-9]{4}){3}$")

# UTF-8 / UAX #29 Grapheme Test Corpus
# "你好👨‍👩‍👧‍👦 @alice.bsky.social #rust":
#   "你好" = 6B, "👨‍👩‍👧‍👦" = 25B, " " = 1B => offset 32
#   "@alice.bsky.social" = 18B => (32, 50)
#   " " = 1B => offset 51, "#rust" = 5B => (51, 56)
UTF8_CJK_EMOJI_POST = "你好👨‍👩‍👧‍👦 @alice.bsky.social #rust"
UTF8_EXACT_300_GRAPHEMES = ("👨‍👩‍👧‍👦" * 10) + ("a" * 290)  # 300 graphemes, 540 UTF-8 bytes
UTF8_301_GRAPHEMES = ("👨‍👩‍👧‍👦" * 10) + ("a" * 291)  # 301 graphemes, 541 UTF-8 bytes
UTF8_OVER_3000_BYTES_UNDER_300_GRAPHEMES = "👨‍👩‍👧‍👦" * 121  # 121 graphemes, 3025 UTF-8 bytes


def facet_byte_slice(text: str, needle: str) -> Dict[str, int]:
    """Compute exact UTF-8 byte offsets {'byteStart': s, 'byteEnd': e} for needle in text."""
    raw = text.encode("utf-8")
    target = needle.encode("utf-8")
    idx = raw.find(target)
    if idx < 0:
        raise ValueError(f"Needle {needle!r} not found in text")
    return {"byteStart": idx, "byteEnd": idx + len(target)}


def _b64url_decode(seg: str) -> bytes:
    if not isinstance(seg, str) or not seg:
        raise ValueError("Empty base64url segment")
    padded = seg + ("=" * ((-len(seg)) % 4))
    return base64.urlsafe_b64decode(padded.encode("ascii"))


def decode_jwt_unverified(token: str) -> Tuple[Dict[str, Any], Dict[str, Any], bytes, bytes]:
    """Decode a 3-segment JWS token into (header_dict, payload_dict, signing_input, sig_bytes)."""
    if not isinstance(token, str):
        raise ValueError(f"JWT must be str, got {type(token).__name__}")
    parts = token.split(".")
    if len(parts) != 3:
        raise ValueError(f"Expected 3 dot-separated JWT segments, got {len(parts)}")
    hdr = json.loads(_b64url_decode(parts[0]).decode("utf-8"))
    payload = json.loads(_b64url_decode(parts[1]).decode("utf-8"))
    signing_input = f"{parts[0]}.{parts[1]}".encode("ascii")
    sig_bytes = _b64url_decode(parts[2])
    if not isinstance(hdr, dict) or not isinstance(payload, dict):
        raise ValueError("JWT header and payload must be JSON objects")
    return hdr, payload, signing_input, sig_bytes


def verify_jwt_claims(
    token: str,
    *,
    expected_typ: Optional[str] = None,
    expected_alg: Optional[Union[str, Sequence[str]]] = None,
    expected_sub: Optional[str] = None,
    expected_iss: Optional[str] = None,
    expected_aud: Optional[str] = None,
    expected_lxm: Optional[str] = None,
    max_ttl_secs: Optional[int] = None,
    multikey: Optional[str] = None,
) -> Tuple[Dict[str, Any], Dict[str, Any]]:
    """Validate JWT header, standard ATProto claims, and optional ES256K/ES256 signature."""
    hdr, payload, signing_input, sig_bytes = decode_jwt_unverified(token)
    if expected_typ is not None and hdr.get("typ") != expected_typ:
        raise ValueError(f"JWT typ mismatch: expected {expected_typ!r}, got {hdr.get('typ')!r}")
    if expected_alg is not None:
        allowed = (expected_alg,) if isinstance(expected_alg, str) else tuple(expected_alg)
        if hdr.get("alg") not in allowed:
            raise ValueError(f"JWT alg {hdr.get('alg')!r} not in {allowed!r}")
    if expected_sub is not None and payload.get("sub") != expected_sub:
        raise ValueError(f"JWT sub mismatch: expected {expected_sub!r}, got {payload.get('sub')!r}")
    if expected_iss is not None and payload.get("iss") != expected_iss:
        raise ValueError(f"JWT iss mismatch: expected {expected_iss!r}, got {payload.get('iss')!r}")
    if expected_aud is not None and payload.get("aud") != expected_aud:
        raise ValueError(f"JWT aud mismatch: expected {expected_aud!r}, got {payload.get('aud')!r}")
    if expected_lxm is not None and payload.get("lxm") != expected_lxm:
        raise ValueError(f"JWT lxm mismatch: expected {expected_lxm!r}, got {payload.get('lxm')!r}")
    if max_ttl_secs is not None:
        exp = payload.get("exp")
        iat = payload.get("iat", int(time.time()))
        if not isinstance(exp, int):
            raise ValueError(f"JWT missing integer exp: {exp!r}")
        if exp - iat > max_ttl_secs + 5:
            raise ValueError(f"JWT TTL {exp - iat}s exceeds max {max_ttl_secs}s")
    if multikey is not None:
        # ATProto spec: service-auth JWTs are exempt from low-S normalization
        if not verify_ecdsa_sha256(signing_input, sig_bytes, multikey, require_low_s=False):
            raise ValueError("JWT cryptographic ECDSA signature verification failed")
    return hdr, payload


def format_accept_labelers(entries: Sequence[Tuple[str, bool]]) -> str:
    """Format [(did, redact_bool), ...] into RFC-9651 atproto-accept-labelers header value."""
    parts: List[str] = []
    for did, redact in entries:
        if not DID_RE.fullmatch(did):
            raise ValueError(f"Invalid labeler DID: {did!r}")
        parts.append(f"{did};redact" if redact else did)
    return ", ".join(parts)


def parse_rfc9651_labelers(raw: str) -> List[Tuple[str, bool]]:
    """Parse RFC-9651 atproto-accept-labelers / atproto-content-labelers header."""
    if not isinstance(raw, str):
        raise ValueError("Labelers header must be str")
    stripped = raw.strip()
    if not stripped:
        return []
    merged: Dict[str, bool] = {}
    order: List[str] = []
    for item in stripped.split(","):
        tok = item.strip()
        if not tok:
            raise ValueError(f"Empty list item in RFC-9651 labelers header: {raw!r}")
        segs = [s.strip() for s in tok.split(";")]
        did = segs[0]
        if not DID_RE.fullmatch(did):
            raise ValueError(f"Invalid DID in RFC-9651 labelers header: {did!r}")
        redact = False
        for param in segs[1:]:
            if not param:
                raise ValueError(f"Empty parameter in RFC-9651 item: {tok!r}")
            if param == "redact" or param == "redact=?1":
                redact = True
            elif param == "redact=?0":
                redact = False
            elif "=" in param:
                pk, pv = param.split("=", 1)
                if not re.fullmatch(r"[a-z_][a-z0-9_.*-]*", pk):
                    raise ValueError(f"Invalid RFC-9651 param key {pk!r}")
                if not pv:
                    raise ValueError(f"Empty RFC-9651 param value in {tok!r}")
            else:
                if not re.fullmatch(r"[a-z_][a-z0-9_.*-]*", param):
                    raise ValueError(f"Invalid RFC-9651 param token {param!r}")
        if did not in merged:
            order.append(did)
            merged[did] = redact
        else:
            merged[did] = merged[did] or redact
    return [(d, merged[d]) for d in order]


parse_accept_labelers = parse_rfc9651_labelers
parse_content_labelers = parse_rfc9651_labelers


def canonical_label_bytes(label: Dict[str, Any]) -> bytes:
    """Serialize unsigned ATProto v1 Label to canonical DRISL-CBOR per Ozone spec.

    Strips $type, sig, neg=False, and absent/None optional fields (cid, exp).
    """
    if not isinstance(label, dict):
        raise ValueError("Label must be a dict")
    ver = label.get("ver", 1)
    if ver != 1:
        raise ValueError(f"Unsupported label version: {ver!r}")
    unsigned: Dict[str, Any] = {
        "ver": 1,
        "src": label["src"],
        "uri": label["uri"],
        "val": label["val"],
        "cts": label["cts"],
    }
    if label.get("cid"):
        unsigned["cid"] = label["cid"]
    if label.get("exp"):
        unsigned["exp"] = label["exp"]
    if label.get("neg") is True:
        unsigned["neg"] = True
    return encode_drisl(unsigned)


def _extract_label_sig_bytes(label: Dict[str, Any]) -> bytes:
    sig = label.get("sig")
    if isinstance(sig, (bytes, bytearray)):
        return bytes(sig)
    if isinstance(sig, dict) and "$bytes" in sig and isinstance(sig["$bytes"], str):
        b64 = sig["$bytes"]
        return base64.b64decode(b64 + ("=" * ((-len(b64)) % 4)), validate=True)
    raise ValueError(f"Missing or malformed label sig field: {sig!r}")


def verify_signed_label(label: Dict[str, Any], labeler_multikey: str) -> bool:
    """Cryptographically verify a signed Ozone/ATProto v1 label (requires low-S ECDSA)."""
    try:
        sig_bytes = _extract_label_sig_bytes(label)
        payload = canonical_label_bytes(label)
    except (KeyError, ValueError, DrislCborError):
        return False
    return verify_ecdsa_sha256(payload, sig_bytes, labeler_multikey, require_low_s=True)


def self_test_wire_codecs() -> Dict[str, Any]:
    """Run comprehensive positive & negative self-tests for all pure-Python codecs."""
    checks: Dict[str, bool] = {}

    # 1. Uvarint positive + overlong negative
    for n in (0, 1, 127, 128, 300, 16384, (1 << 63) - 1):
        enc = encode_uvarint(n)
        dec, end = read_uvarint(enc, 0)
        assert dec == n and end == len(enc), f"uvarint roundtrip failed for {n}"
    overlong_rejected = False
    try:
        read_uvarint(b"\x80\x00", 0)
    except ValueError:
        overlong_rejected = True
    assert overlong_rejected, "Overlong non-minimal uvarint must be rejected"
    checks["uvarint"] = True

    # 2. CIDv1 canonical constants + base32 round-trip + invalid negative
    empty_mst = encode_drisl({"l": None, "e": []})
    assert empty_mst.hex() == EMPTY_MST_CBOR_HEX
    assert CidV1.from_dag_cbor(empty_mst).to_str() == EMPTY_MST_ROOT_CID
    assert CidV1.from_raw(b"").to_str() == EMPTY_RAW_BLOB_CID
    assert CidV1.from_str(EMPTY_MST_ROOT_CID).verify_bytes(empty_mst)
    bad_cid_rejected = False
    try:
        CidV1.from_str("QmInvalidV0Cid1234567890")
    except ValueError:
        bad_cid_rejected = True
    assert bad_cid_rejected, "CIDv0 must be rejected"
    checks["cid_v1"] = True

    # 3. MST depth official 4 vectors
    for key, expected_depth in MST_DEPTH_VECTORS:
        got = mst_key_depth(key)
        assert got == expected_depth, f"mst_key_depth({key!r})={got} != {expected_depth}"
    checks["mst_depth"] = True

    # 4. DRISL-CBOR canonical sort + Tag 42 + float/non-canonical/duplicate rejections
    c1 = CidV1.from_str(EMPTY_MST_ROOT_CID)
    sample = {"bb": 2, "a": 1, "link": c1, "raw": b"\x01\x02", "nil": None, "flag": True}
    raw_cbor = encode_drisl(sample)
    decoded = decode_drisl(raw_cbor, strict=True)
    assert decoded == sample and decoded["link"] == c1
    as_json = drisl_to_atproto_json(sample)
    assert as_json["link"] == {"$link": EMPTY_MST_ROOT_CID}
    assert atproto_json_to_drisl(as_json) == sample

    float_rejected = False
    try:
        encode_drisl({"x": 1.5})
    except DrislCborError as exc:
        float_rejected = exc.code == "float_forbidden"
    assert float_rejected

    unsorted_rejected = False
    try:
        # Map {"bb": 1, "a": 2} out of RFC 8949 key order
        decode_drisl(b"\xa2\x62bb\x01\x61a\x02", strict=True)
    except DrislCborError as exc:
        unsorted_rejected = exc.code == "non_canonical_key_order"
    assert unsorted_rejected

    indef_rejected = False
    try:
        decode_drisl(b"\xbf\xff", strict=True)
    except DrislCborError as exc:
        indef_rejected = exc.code == "indefinite_length"
    assert indef_rejected
    checks["drisl_cbor"] = True

    # 5. k256 & p256 ECDSA low-S verify + high-S rejection
    msg = b"atproto-commit-v3-selftest"
    for curve, priv in (("k256", 0x123456789ABCDEF0123456789ABCDEF), ("p256", 0xABCDEF0123456789ABCDEF0123456789)):
        sig_lo, mk = ecdsa_sign_test_only(msg, priv, curve, force_high_s=False)
        sig_hi, mk2 = ecdsa_sign_test_only(msg, priv, curve, force_high_s=True)
        assert mk == mk2 and parse_multikey(mk)[0] == curve
        assert is_low_s(sig_lo, curve) and not is_low_s(sig_hi, curve)
        assert verify_ecdsa_sha256(msg, sig_lo, mk, require_low_s=True)
        assert not verify_ecdsa_sha256(msg, sig_hi, mk, require_low_s=True)
        assert verify_ecdsa_sha256(msg, sig_hi, mk, require_low_s=False)
    checks["ecdsa_k256_p256"] = True

    # 6. CARv1 + Commit v3 + walk_car_mst roundtrip + tamper rejection
    rec_bytes = encode_drisl({"$type": "app.bsky.feed.post", "text": "hello", "createdAt": "2026-12-01T00:00:00Z"})
    rec_cid = CidV1.from_dag_cbor(rec_bytes)
    mst_bytes = encode_drisl({"l": None, "e": [{"p": 0, "k": b"2653ae71", "v": rec_cid, "t": None}]})
    mst_cid = CidV1.from_dag_cbor(mst_bytes)
    unsigned_commit = {
        "did": "did:plc:ewvi7nxzyoun6zhxrhs64oiz",
        "version": 3,
        "data": mst_cid,
        "rev": "3jzfcijpj2z2a",
        "prev": None,
    }
    commit_sig, commit_mk = ecdsa_sign_test_only(encode_drisl(unsigned_commit), 0x424242, "k256")
    signed_commit = dict(unsigned_commit, sig=commit_sig)
    commit_bytes = encode_drisl(signed_commit)
    commit_cid = CidV1.from_dag_cbor(commit_bytes)
    car_bytes = encode_car_v1(
        [commit_cid],
        [(commit_cid, commit_bytes), (mst_cid, mst_bytes), (rec_cid, rec_bytes)],
    )
    car = parse_car_v1(car_bytes, verify_cids=True, strict_cbor=True)
    parsed_commit = decode_drisl(car.blocks[car.roots[0].to_str()], strict=True)
    verify_commit_v3(parsed_commit, expected_did=unsigned_commit["did"], multikey=commit_mk)
    walked = walk_car_mst(car, parsed_commit["data"])
    assert walked == {"2653ae71": rec_cid}
    checks["car_commit_mst"] = True

    # 7. Ozone signed label verification (positive + negation)
    lbl = {
        "ver": 1,
        "src": "did:plc:ar7c4by46qjdydhdevvrndac",
        "uri": "at://did:plc:ewvi7nxzyoun6zhxrhs64oiz/app.bsky.feed.post/3jzfcijpj2z2a",
        "val": "bot",
        "cts": "2026-12-01T00:00:00.000Z",
    }
    lbl_sig, lbl_mk = ecdsa_sign_test_only(canonical_label_bytes(lbl), 0x777777, "k256")
    lbl_signed = dict(lbl, sig={"$bytes": base64.b64encode(lbl_sig).decode("ascii").rstrip("=")})
    assert verify_signed_label(lbl_signed, lbl_mk)
    checks["ozone_label"] = True

    # 7b. Service-Auth ES256K JWT decode & cryptographic verification
    jwt_hdr = base64.urlsafe_b64encode(
        json.dumps({"alg": "ES256K", "typ": "JWT"}, separators=(",", ":")).encode("utf-8")
    ).decode("ascii").rstrip("=")
    now_ts = int(time.time())
    jwt_pay = base64.urlsafe_b64encode(
        json.dumps(
            {
                "iss": "did:plc:ewvi7nxzyoun6zhxrhs64oiz",
                "aud": "did:web:feed.example.com#bsky_fg",
                "lxm": "app.bsky.feed.getFeedSkeleton",
                "iat": now_ts,
                "exp": now_ts + 120,
            },
            separators=(",", ":"),
        ).encode("utf-8")
    ).decode("ascii").rstrip("=")
    jwt_sig, jwt_mk = ecdsa_sign_test_only(f"{jwt_hdr}.{jwt_pay}".encode("ascii"), 0x999999, "k256")
    jwt_tok = f"{jwt_hdr}.{jwt_pay}." + base64.urlsafe_b64encode(jwt_sig).decode("ascii").rstrip("=")
    vhdr, vpay = verify_jwt_claims(
        jwt_tok,
        expected_typ="JWT",
        expected_alg=("ES256K", "ES256"),
        expected_iss="did:plc:ewvi7nxzyoun6zhxrhs64oiz",
        expected_aud="did:web:feed.example.com#bsky_fg",
        expected_lxm="app.bsky.feed.getFeedSkeleton",
        max_ttl_secs=300,
        multikey=jwt_mk,
    )
    assert vhdr["alg"] == "ES256K" and vpay["lxm"] == "app.bsky.feed.getFeedSkeleton"
    checks["jwt_es256k"] = True

    # 8. RFC-9651 labelers, UTF-8 byte slices & ZSTD header
    parsed_hdr = parse_accept_labelers(
        "did:plc:ar7c4by46qjdydhdevvrndac, did:plc:ar7c4by46qjdydhdevvrndac;redact"
    )
    assert parsed_hdr == [("did:plc:ar7c4by46qjdydhdevvrndac", True)]
    assert facet_byte_slice(UTF8_CJK_EMOJI_POST, "@alice.bsky.social") == {"byteStart": 32, "byteEnd": 50}
    assert facet_byte_slice(UTF8_CJK_EMOJI_POST, "#rust") == {"byteStart": 51, "byteEnd": 56}
    assert len(UTF8_EXACT_300_GRAPHEMES.encode("utf-8")) == 540
    assert len(UTF8_OVER_3000_BYTES_UNDER_300_GRAPHEMES.encode("utf-8")) == 3025
    z_hdr = parse_zstd_frame_header(ZSTD_MAGIC + b"\x20\x00\x01\x00\x00")
    assert z_hdr["magic_ok"] and z_hdr["single_segment"]
    checks["rfc9651_utf8_zstd"] = True

    # 9. Minimal loopback RFC 6455 WebSocket roundtrip (text, binary 2-item CBOR, handshake 400)
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    ws_port = srv.getsockname()[1]
    srv.listen(4)

    def _ws_echo_server() -> None:
        try:
            for _ in range(2):
                conn, _ = srv.accept()
                try:
                    req = b""
                    while b"\r\n\r\n" not in req:
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        req += chunk
                    req_txt = req.decode("iso-8859-1")
                    if "reject=1" in req_txt.splitlines()[0]:
                        conn.sendall(
                            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 7\r\n\r\nbadglob"
                        )
                        continue
                    key_m = re.search(r"Sec-WebSocket-Key:\s*([^\r\n]+)", req_txt, re.I)
                    assert key_m is not None
                    acc = base64.b64encode(
                        hashlib.sha1((key_m.group(1).strip() + _WS_MAGIC_GUID).encode("ascii")).digest()
                    ).decode("ascii")
                    cbor_payload = encode_drisl({"op": 1, "t": "#commit"}) + encode_drisl({"seq": 7})
                    # Send 101 + binary firehose frame in the SAME TCP write to test _rx_buf retention
                    ws_bin = bytes([0x82, len(cbor_payload)]) + cbor_payload
                    resp = (
                        "HTTP/1.1 101 Switching Protocols\r\n"
                        "Upgrade: websocket\r\n"
                        "Connection: Upgrade\r\n"
                        f"Sec-WebSocket-Accept: {acc}\r\n\r\n"
                    ).encode("ascii") + ws_bin
                    conn.sendall(resp)
                    time.sleep(0.05)
                finally:
                    conn.close()
        finally:
            srv.close()

    t = threading.Thread(target=_ws_echo_server, daemon=True)
    t.start()
    try:
        with WsClient.connect(f"ws://127.0.0.1:{ws_port}/xrpc/com.atproto.sync.subscribeRepos") as ws:
            fh_hdr, fh_body = recv_cbor_firehose_frame(ws, timeout=3.0)
            assert fh_hdr == {"op": 1, "t": "#commit"} and fh_body == {"seq": 7}
        hs_err = False
        try:
            WsClient.connect(f"ws://127.0.0.1:{ws_port}/subscribe?reject=1", timeout=3.0)
        except WsHandshakeError as exc:
            hs_err = exc.status_code == 400 and exc.body == b"badglob"
        assert hs_err, "Expected WsHandshakeError(400) on rejected handshake"
    finally:
        t.join(timeout=3.0)
    checks["rfc6455_ws"] = True

    return {"ok": all(checks.values()), "checks": checks}


if __name__ == "__main__":
    print(json.dumps(self_test_wire_codecs(), indent=2))
