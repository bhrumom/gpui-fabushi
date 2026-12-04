"""Strictly isolated loopback-only fault servers and fixtures for OC-E2E --self-audit Part B.

NEVER imported by any tier test module or production harness (enforced by SA-6).
Zero external non-loopback hosts (enforced by SA-8).
"""

from __future__ import annotations

import base64
import hashlib
import http.server
import json
import socket
import struct
import sys
import threading
from pathlib import Path
from typing import Any, Dict, Optional

sys.dont_write_bytecode = True

from .harness import WS_GUID
from .oracles import verify_stripe_signature


class LoopbackFaultHttpServer:
    """Loopback 127.0.0.1:0 HTTP + SSE fault-injection server for Part B self-audit."""

    def __init__(self, *, stripe_secret: str = "whsec_selftest_loopback_secret") -> None:
        self.stripe_secret = stripe_secret
        self.faults: Dict[str, Any] = {
            "health_status": 200,
            "ready_status": 200,
            "stripe_bypass_sig": False,
            "sse_drop_usage": False,
        }
        self._server: Optional[http.server.ThreadingHTTPServer] = None
        self._thread: Optional[threading.Thread] = None
        self.port: int = 0

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self) -> "LoopbackFaultHttpServer":
        parent = self

        class _Handler(http.server.BaseHTTPRequestHandler):
            def _send(self, code: int, body: bytes, ctype: str = "application/json", extra: Optional[Dict[str, str]] = None) -> None:
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                for k, v in (extra or {}).items():
                    self.send_header(k, v)
                self.end_headers()
                if body:
                    self.wfile.write(body)

            def do_GET(self) -> None:
                if self.path == "/health":
                    st = int(parent.faults["health_status"])
                    self._send(st, json.dumps({"ok": st == 200}).encode("utf-8"))
                elif self.path == "/ready":
                    st = int(parent.faults["ready_status"])
                    self._send(st, json.dumps({"ready": st == 200}).encode("utf-8"))
                else:
                    self._send(404, b'{"error":"not_found"}')

            def do_POST(self) -> None:
                ln = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(ln) if ln > 0 else b""
                if self.path == "/sse/stream":
                    if parent.faults["sse_drop_usage"]:
                        payload = b"event: delta\ndata: {\"text\":\"hi\"}\n\ndata: [DONE]\n\n"
                    else:
                        payload = (
                            b"event: delta\ndata: {\"text\":\"hello\"}\n\n"
                            b"event: usage\ndata: {\"usage\":{\"cost\":0,\"opencode\":{\"billing_source\":\"go\"}}}\n\n"
                            b"data: [DONE]\n\n"
                        )
                    self._send(200, payload, ctype="text/event-stream")
                elif self.path == "/billing/go-limit":
                    self._send(
                        429,
                        json.dumps({"error": "provider.go-limit", "limitName": "rolling"}).encode("utf-8"),
                        extra={"Retry-After": "120"},
                    )
                elif self.path == "/billing/stripe-webhook":
                    sig = self.headers.get("Stripe-Signature", "")
                    ts_hdr = int(self.headers.get("X-Test-Now", "1700000000"))
                    ok = True if parent.faults["stripe_bypass_sig"] else verify_stripe_signature(
                        raw, sig, parent.stripe_secret, now_ts=ts_hdr, tolerance_sec=300
                    )
                    if not ok:
                        self._send(400, b'{"error":"invalid_stripe_signature"}')
                    else:
                        self._send(200, b'{"received":true}')
                else:
                    self._send(200, json.dumps({"echo": raw.decode("utf-8", errors="replace")}).encode("utf-8"))

            def log_message(self, _fmt: str, *_args: Any) -> None:
                return

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.port = int(self._server.server_address[1])
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._server is not None:
            try:
                self._server.shutdown()
                self._server.server_close()
            except Exception:
                pass
            self._server = None

    def __enter__(self) -> "LoopbackFaultHttpServer":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.stop()


class LoopbackWsFaultServer:
    """Loopback 127.0.0.1:0 RFC 6455 WebSocket fault server for Part B self-audit."""

    def __init__(
        self,
        *,
        bad_accept: bool = False,
        reject_status: Optional[int] = None,
        close_immediately: bool = False,
    ) -> None:
        self.bad_accept = bad_accept
        self.reject_status = reject_status
        self.close_immediately = close_immediately
        self._sock: Optional[socket.socket] = None
        self._stop = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self.port: int = 0

    @property
    def ws_url(self) -> str:
        return f"ws://127.0.0.1:{self.port}/ws"

    def _send_server_frame(self, conn: socket.socket, opcode: int, payload: bytes) -> None:
        hdr = bytearray([0x80 | (opcode & 0x0F)])
        ln = len(payload)
        if ln < 126:
            hdr.append(ln)
        elif ln < 65536:
            hdr.append(126)
            hdr.extend(struct.pack("!H", ln))
        else:
            hdr.append(127)
            hdr.extend(struct.pack("!Q", ln))
        conn.sendall(bytes(hdr) + payload)

    def _handle_client(self, conn: socket.socket) -> None:
        try:
            conn.settimeout(3.0)
            req = bytearray()
            while b"\r\n\r\n" not in req:
                chunk = conn.recv(4096)
                if not chunk:
                    return
                req.extend(chunk)
            if self.reject_status is not None:
                resp = f"HTTP/1.1 {self.reject_status} Rejected\r\nContent-Length: 0\r\n\r\n"
                conn.sendall(resp.encode("ascii"))
                return
            ws_key = ""
            for ln in req.decode("latin-1").split("\r\n"):
                if ln.lower().startswith("sec-websocket-key:"):
                    ws_key = ln.split(":", 1)[1].strip()
                    break
            accept = (
                "INVALID_ACCEPT_DIGEST="
                if self.bad_accept
                else base64.b64encode(hashlib.sha1((ws_key + WS_GUID).encode("ascii")).digest()).decode("ascii")
            )
            conn.sendall(
                (
                    "HTTP/1.1 101 Switching Protocols\r\n"
                    "Upgrade: websocket\r\n"
                    "Connection: Upgrade\r\n"
                    f"Sec-WebSocket-Accept: {accept}\r\n\r\n"
                ).encode("ascii")
            )
            if self.close_immediately:
                self._send_server_frame(conn, 0x8, struct.pack("!H", 1008))
                return
            self._send_server_frame(conn, 0x1, json.dumps({"type": "welcome", "ok": True}).encode("utf-8"))
        except Exception:
            pass
        finally:
            try:
                conn.close()
            except Exception:
                pass

    def start(self) -> "LoopbackWsFaultServer":
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("127.0.0.1", 0))
        srv.listen(8)
        srv.settimeout(0.2)
        self._sock = srv
        self.port = int(srv.getsockname()[1])

        def _loop() -> None:
            while not self._stop.is_set():
                try:
                    conn, _ = srv.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                threading.Thread(target=self._handle_client, args=(conn,), daemon=True).start()

        self._thread = threading.Thread(target=_loop, daemon=True)
        self._thread.start()
        return self

    def stop(self) -> None:
        self._stop.set()
        if self._sock is not None:
            try:
                self._sock.close()
            except Exception:
                pass
            self._sock = None

    def __enter__(self) -> "LoopbackWsFaultServer":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.stop()


def build_temp_doc_repo(dest_dir: Path, real_repo: Path) -> Path:
    """Create an isolated temp repo copy of TEST_INFRA.md and TEST_READY.md for prefix-tamper mutation."""
    dest_dir.mkdir(parents=True, exist_ok=True)
    for name in ("TEST_INFRA.md", "TEST_READY.md"):
        src = real_repo / name
        if src.is_file():
            (dest_dir / name).write_bytes(src.read_bytes())
    return dest_dir
