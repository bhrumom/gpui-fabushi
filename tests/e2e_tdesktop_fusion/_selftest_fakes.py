"""Ephemeral loopback conformance & fault-injection server + RAII temp repo fixtures.

STRICT ISOLATION RULE: This module MUST ONLY be imported inside `self_test.py`.
Any import from `harness/*` or `tier*` modules is a hard failure under AST gate SA-6.
"""

from __future__ import annotations

import base64
import hashlib
import hmac
import http.server
import json
import os
import socket
import struct
import threading
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

from .harness.config import TEST_INFRA_PRE_S13_LEN, TEST_INFRA_PREFIXES, TEST_READY_PREFIX_LEN
from .harness.http_ws import WS_GUID
from .harness.oracles import compute_coturn_hmac_sha1, is_ssrf_blocked_url


class LoopbackWsFaultServer:
    """Minimal raw-socket RFC 6455 loopback server for positive + fault-injection WS verification."""

    def __init__(self) -> None:
        self.fault: Optional[str] = None
        self.port: int = 0
        self._sock: Optional[socket.socket] = None
        self._stop = threading.Event()
        self._thread: Optional[threading.Thread] = None

    @property
    def url(self) -> str:
        return f"ws://127.0.0.1:{self.port}/api/v1/ws"

    def start(self) -> "LoopbackWsFaultServer":
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("127.0.0.1", 0))
        srv.listen(8)
        srv.settimeout(0.2)
        self.port = int(srv.getsockname()[1])
        self._sock = srv
        self._thread = threading.Thread(target=self._serve, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        if self._sock is not None:
            try:
                self._sock.close()
            except OSError:
                pass
            self._sock = None

    def _serve(self) -> None:
        assert self._sock is not None
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._handle_conn, args=(conn,), daemon=True).start()

    @staticmethod
    def _send_unmasked(conn: socket.socket, opcode: int, payload: bytes, fin: bool = True) -> None:
        b0 = (0x80 if fin else 0x00) | (opcode & 0x0F)
        n = len(payload)
        hdr = bytearray([b0])
        if n < 126:
            hdr.append(n)
        elif n < 65536:
            hdr.append(126)
            hdr.extend(struct.pack("!H", n))
        else:
            hdr.append(127)
            hdr.extend(struct.pack("!Q", n))
        conn.sendall(bytes(hdr) + payload)

    @staticmethod
    def _recv_exact(conn: socket.socket, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = conn.recv(n - len(buf))
            if not chunk:
                raise EOFError("Client closed")
            buf.extend(chunk)
        return bytes(buf)

    def _handle_conn(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(3.0)
            req = bytearray()
            while b"\r\n\r\n" not in req:
                c = conn.recv(4096)
                if not c:
                    return
                req.extend(c)
            lines = bytes(req).decode("latin-1").split("\r\n")
            hdrs: Dict[str, str] = {}
            for ln in lines[1:]:
                if ":" in ln:
                    k, v = ln.split(":", 1)
                    hdrs[k.strip().lower()] = v.strip()
            auth = hdrs.get("authorization", "")
            if self.fault == "ws_auth_401_rejected" or "invalid_token" in auth or "invalid_token" in lines[0]:
                body = b'{"error":"invalid_token"}'
                conn.sendall(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n"
                    + f"Content-Length: {len(body)}\r\nConnection: close\r\n\r\n".encode("ascii")
                    + body
                )
                return

            ws_key = hdrs.get("sec-websocket-key", "")
            accept = base64.b64encode(hashlib.sha1((ws_key + WS_GUID).encode("ascii")).digest()).decode("ascii")
            if self.fault == "ws_bad_accept_digest":
                accept = base64.b64encode(b"01234567890123456789").decode("ascii")
            conn.sendall(
                (
                    "HTTP/1.1 101 Switching Protocols\r\n"
                    "Upgrade: websocket\r\n"
                    "Connection: Upgrade\r\n"
                    f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                ).encode("ascii")
            )

            while not self._stop.is_set():
                b0, b1 = self._recv_exact(conn, 2)
                opcode = b0 & 0x0F
                masked = bool(b1 & 0x80)
                length = b1 & 0x7F
                if length == 126:
                    length = struct.unpack("!H", self._recv_exact(conn, 2))[0]
                elif length == 127:
                    length = struct.unpack("!Q", self._recv_exact(conn, 8))[0]
                mkey = self._recv_exact(conn, 4) if masked else b""
                payload = self._recv_exact(conn, length) if length else b""
                if masked:
                    payload = bytes(b ^ mkey[i & 3] for i, b in enumerate(payload))

                if opcode == 0x8:
                    self._send_unmasked(conn, 0x8, payload[:2])
                    return
                if opcode == 0x9:
                    self._send_unmasked(conn, 0xA, payload)
                    continue
                if opcode == 0xA:
                    continue
                if opcode == 0x1 and payload == b"FRAG_TEST":
                    self._send_unmasked(conn, 0x1, b"PART_ONE_", fin=False)
                    self._send_unmasked(conn, 0x9, b"ping-mid")
                    self._send_unmasked(conn, 0x0, b"PART_TWO", fin=True)
                    continue
                if self.fault == "ws_length_126_127_roundtrip_corrupt" and len(payload) >= 126:
                    corrupted = b"X" * len(payload)
                    self._send_unmasked(conn, opcode, corrupted, fin=True)
                else:
                    self._send_unmasked(conn, opcode, payload, fin=True)
        except Exception:
            return
        finally:
            try:
                conn.close()
            except OSError:
                pass


class FaultInjectionHttpServer:
    """Ephemeral 127.0.0.1 HTTP server with programmable single-defect fault profiles."""

    MEDIA_BLOB = bytes((i * 17) % 256 for i in range(4096))
    TURN_SECRET = "selftest_turn_secret_key"

    def __init__(self) -> None:
        self.fault: Optional[str] = None
        self.port: int = 0
        self._srv: Optional[http.server.ThreadingHTTPServer] = None
        self._thread: Optional[threading.Thread] = None

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self) -> "FaultInjectionHttpServer":
        parent = self

        class _H(http.server.BaseHTTPRequestHandler):
            def _send_json(self, code: int, obj: Any, extra_hdrs: Optional[Dict[str, str]] = None) -> None:
                data = json.dumps(obj).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                for k, v in (extra_hdrs or {}).items():
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(data)

            def _read_json(self) -> Dict[str, Any]:
                n = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(n) if n > 0 else b""
                if not raw:
                    return {}
                try:
                    return json.loads(raw.decode("utf-8"))
                except Exception:
                    return {}

            def do_GET(self) -> None:
                f = parent.fault
                path = self.path.split("?", 1)[0]
                if path == "/health":
                    self.send_response(200)
                    self.send_header("Content-Length", "2")
                    self.end_headers()
                    self.wfile.write(b"OK")
                    return
                if path == "/ready":
                    self._send_json(503 if f == "http_ready_returns_503" else 200, {"ready": f != "http_ready_returns_503"})
                    return
                if path == "/api/v1/webrtc/turn_credentials":
                    uname = f"{int(time.time()) + 3600}:100001"
                    if f == "turn_hmac_sha256_regression":
                        cred = base64.b64encode(hmac.new(parent.TURN_SECRET.encode(), uname.encode(), hashlib.sha256).digest()).decode("ascii")
                    else:
                        cred = compute_coturn_hmac_sha1(parent.TURN_SECRET, uname)
                    urls = ["stun:stun.l.google.com:19302"] if f == "turn_google_stun_leak" else ["turn:127.0.0.1:3478?transport=udp"]
                    self._send_json(200, {"username": uname, "credential": cred, "urls": urls, "uris": urls, "ttl_seconds": 3600})
                    return
                if path.startswith("/api/v1/media/stream/"):
                    cc = "public, max-age=31536000" if f == "http_public_cache_control_leak" else "private, max-age=300"
                    rng = self.headers.get("Range")
                    blob = parent.MEDIA_BLOB
                    if rng:
                        if "999999" in rng:
                            self.send_response(416)
                            self.send_header("Content-Range", f"bytes */{len(blob)}")
                            self.send_header("Cache-Control", cc)
                            self.send_header("Content-Length", "0")
                            self.end_headers()
                            return
                        part = blob[:1024]
                        status = 200 if f == "http_206_returns_200" else 206
                        self.send_response(status)
                        self.send_header("Accept-Ranges", "bytes")
                        self.send_header("Cache-Control", cc)
                        if f != "http_missing_content_range":
                            self.send_header("Content-Range", f"bytes 0-1023/{len(blob)}")
                        self.send_header("Content-Length", str(len(part)))
                        self.end_headers()
                        self.wfile.write(part)
                        return
                    self.send_response(200)
                    self.send_header("Cache-Control", cc)
                    self.send_header("Content-Length", str(len(blob)))
                    self.end_headers()
                    self.wfile.write(blob)
                    return
                if path == "/api/v1/stories":
                    auth = self.headers.get("Authorization", "")
                    if "stranger" in auth:
                        stories = [{"story_id": 1, "caption": "contacts_only_secret"}] if f == "story_privacy_leak" else []
                    else:
                        stories = [{"story_id": 1, "caption": "contacts_only_secret"}]
                    self._send_json(200, {"stories": stories})
                    return
                if path.endswith("/getUpdates"):
                    if f == "bot_getupdates_200_with_webhook":
                        self._send_json(200, {"ok": True, "result": []})
                    elif f == "bot_privacy_leak":
                        self._send_json(200, {"ok": True, "result": [{"update_id": 1, "message": {"text": "plain_group_chatter"}}]})
                    elif "privbot" in path:
                        self._send_json(200, {"ok": True, "result": [{"update_id": 1, "message": {"text": "@privbot hi"}}]})
                    else:
                        self._send_json(409, {"ok": False, "error_code": 409, "description": "Conflict: webhook active"})
                    return
                if path == "/api/v1/chats/10/messages":
                    auth = self.headers.get("Authorization", "")
                    if "peer" in auth:
                        msgs = [] if f == "per_user_delete_deleted_for_peer" else [{"message_id": 55, "text": "peer keeps this"}]
                    else:
                        msgs = []
                    self._send_json(200, {"chat_id": 10, "messages": msgs})
                    return
                self._send_json(404, {"error": "not_found"})

            def do_POST(self) -> None:
                f = parent.fault
                path = self.path.split("?", 1)[0]
                body = self._read_json()
                if path == "/api/v1/auth/phone/send-code":
                    res: Dict[str, Any] = {"ok": True, "phone_code_hash": "h_abc", "expires_at_ms": int(time.time() * 1000) + 60000}
                    if f == "otp_debug_code_leaked":
                        res["debug_code"] = "123456"
                    self._send_json(200, res)
                    return
                if path == "/api/v1/media/upload":
                    self._send_json(201, {"file_id": "sha256_selftest", "size_bytes": int(self.headers.get("Content-Length", "0") or "0")})
                    return
                if path == "/api/v1/chats/10/messages":
                    if body.get("slowmode_probe"):
                        if f == "slowmode_returns_200":
                            self._send_json(201, {"message_id": 99})
                        elif f == "http_429_missing_retry_after":
                            self._send_json(429, {"error": "slowmode"})
                        else:
                            self._send_json(429, {"error": "slowmode", "retry_after": 15}, {"Retry-After": "15"})
                        return
                    if body.get("forward_from_protected"):
                        self._send_json(200 if f == "noforwards_returns_200" else 403, {"error": "forwards_protected"})
                        return
                    self._send_json(201, {"message_id": 55, "pts": 1})
                    return
                if path.endswith("/setWebhook") or path == "/api/v1/media/webpage-preview":
                    url = str(body.get("url", ""))
                    blocked, _ = is_ssrf_blocked_url(url)
                    if blocked and f != "ssrf_allows_private":
                        self._send_json(400, {"ok": False, "error_code": 400, "description": "SSRF blocked"})
                    else:
                        self._send_json(200, {"ok": True, "result": True})
                    return
                if path.endswith("/getUpdates"):
                    self.do_GET()
                    return
                self._send_json(200, {"ok": True})

            def do_DELETE(self) -> None:
                f = parent.fault
                path = self.path.split("?", 1)[0]
                if path == "/api/v1/chats/10/topics/1":
                    self._send_json(200 if f == "general_topic_delete_returns_200" else 400, {"error": "cannot_delete_general_topic"})
                    return
                self._send_json(200, {"ok": True})

            def log_message(self, _fmt: str, *_args: Any) -> None:
                return

        self._srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _H)
        self.port = int(self._srv.server_address[1])
        self._thread = threading.Thread(target=self._srv.serve_forever, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._srv is not None:
            try:
                self._srv.shutdown()
                self._srv.server_close()
            except Exception:
                pass
            self._srv = None


def build_clean_temp_repo(tmp_root: Path, real_repo_root: Path) -> Path:
    """Create a minimal clean synthetic workspace inside an RAII temp dir for purity/doc/const mutation tests."""
    # Clean allowlisted incoming deep-link parser + clean runtime files
    files = {
        "crates/gpui_telegram_server/src/db/chat_extras.rs": (
            'pub fn parse_invite(raw: &str) -> &str {\n'
            '    raw.trim_start_matches("https://t.me/+")\n'
            '}\n'
            'pub fn build_invite(base: &str, code: &str) -> String {\n'
            '    format!("{}/+{}", base, code)\n'
            '}\n'
        ),
        "crates/gpui_telegram_desktop/src/views/nav_rail.rs": "pub const NAV_RAIL_WIDTH: f32 = 52.0;\n",
        "crates/gpui_telegram_desktop/src/views/chat_sidebar.rs": (
            "pub const DEFAULT_WIDTH: f32 = 288.0;\n"
            "pub const COLLAPSED_WIDTH: f32 = 64.0;\n"
            "pub const ROW_HEIGHT: f32 = 62.0;\n"
        ),
        "crates/gpui_telegram_desktop/src/views/context_inspector.rs": "pub const DRAWER_WIDTH: f32 = 320.0;\n",
        "crates/gpui_telegram_desktop/src/views/stage/history_element.rs": (
            "pub const MSG_MAX_WIDTH: f32 = 430.0;\n"
            "pub const MSG_MIN_WIDTH: f32 = 160.0;\n"
        ),
        "crates/gpui_telegram_desktop/src/views/shell.rs": "pub struct Shell { inspector: ContextInspector }\n",
        "crates/gpui_telegram_proto/src/miniapp_contracts.rs": (
            "pub fn default_fabushi_avatar_shape() -> String { String::from(\"circle\") }\n"
        ),
        "crates/gpui_telegram_core/src/core/clean_rust_lexer_probe.rs": (
            'pub fn is_quote(c: char) -> bool { c == \'"\' || c == \'\\\\\' }\n'
            'pub const CLEAN_RAW: &str = r#"// not a comment: https://127.0.0.1:8443/"#;\n'
            '#[cfg(test)]\n'
            'mod tests {\n'
            '    fn ignored_test_chars() {\n'
            '        let _open = \'{\';\n'
            '        let _close = \'}\';\n'
            '        let _ignored = "149.154.167.50";\n'
            '    }\n'
            '}\n'
        ),
    }
    for rel, content in files.items():
        p = tmp_root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")

    # Copy exact real TEST_INFRA.md and TEST_READY.md into temp repo for prefix-flip mutation tests
    infra_src = real_repo_root / "TEST_INFRA.md"
    ready_src = real_repo_root / "TEST_READY.md"
    if infra_src.is_file():
        (tmp_root / "TEST_INFRA.md").write_bytes(infra_src.read_bytes())
    if ready_src.is_file():
        (tmp_root / "TEST_READY.md").write_bytes(ready_src.read_bytes())
    return tmp_root
