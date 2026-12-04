"""Pure-stdlib opaque-box HTTP/SSE/WS clients, ephemeral servers, and RAII RunContext for OC-E2E."""

from __future__ import annotations

import base64
import collections
import dataclasses
import fcntl
import hashlib
import http.client
import http.server
import json
import os
import queue
import re
import shutil
import signal
import socket
import ssl
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
from pathlib import Path
from typing import Any, Callable, Deque, Dict, List, Optional, Sequence, Tuple, Union

sys.dont_write_bytecode = True

from .config import REPO_ROOT

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
_RUST_CRASH_RCS = frozenset({101, 132, 134, 135, 136, 139, -4, -6, -7, -8, -11})
_DEFAULT_STRIPE_SECRET = "whsec_oc_e2e_deterministic_test_secret_2026"
_DEFAULT_WECHAT_APIV3_KEY = "oc_e2e_wechat_apiv3_key_32bytes!"

_PROXY_ENV_KEYS = (
    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
    "http_proxy", "https_proxy", "all_proxy", "no_proxy",
)


class ServerUnreachableError(RuntimeError):
    """Raised when a configured live server cannot be reached or fails health/readiness."""


class WsHandshakeError(RuntimeError):
    """Raised when a WebSocket HTTP upgrade does not return 101 Switching Protocols."""

    def __init__(self, status: int, headers: Dict[str, str], body: bytes) -> None:
        super().__init__(f"WebSocket handshake failed with HTTP {status}")
        self.status = status
        self.headers = headers
        self.body = body


@dataclasses.dataclass
class HttpResponse:
    """Immutable-like HTTP response container with chainable assertions."""

    status: int
    headers: Dict[str, str]
    body: bytes

    @property
    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def header(self, name: str, default: Optional[str] = None) -> Optional[str]:
        return self.headers.get(name.lower(), default)

    def json(self) -> Any:
        try:
            return json.loads(self.body.decode("utf-8"))
        except Exception as exc:
            raise AssertionError(
                f"Expected JSON response (HTTP {self.status}), got: {self.text[:300]!r}"
            ) from exc

    def assert_status(self, *allowed: int, context: str = "") -> "HttpResponse":
        if self.status not in allowed:
            ctx = f" [{context}]" if context else ""
            raise AssertionError(
                f"Unexpected HTTP status {self.status}{ctx}, expected {allowed}; body={self.text[:400]!r}"
            )
        return self


@dataclasses.dataclass(frozen=True)
class SseEvent:
    """Parsed Server-Sent Event frame."""

    event: str
    data: str
    event_id: Optional[str] = None
    retry: Optional[int] = None

    def json(self) -> Any:
        return json.loads(self.data)


@dataclasses.dataclass(frozen=True)
class WsFrame:
    """Decoded RFC 6455 WebSocket frame."""

    opcode: int
    payload: bytes
    fin: bool = True
    close_code: Optional[int] = None

    @property
    def text(self) -> str:
        return self.payload.decode("utf-8", errors="replace")

    def json(self) -> Any:
        return json.loads(self.payload.decode("utf-8"))


@dataclasses.dataclass(frozen=True)
class UserSession:
    """Authenticated live-server user session."""

    user_id: int
    username: str
    token: str
    session_id: str
    password: str
    raw: Dict[str, Any]


@dataclasses.dataclass(frozen=True)
class CargoTestResult:
    """Parsed libtest execution outcome."""

    package: str
    target: str
    passed_tests: List[str]
    failed_tests: List[str]
    ignored_tests: List[str]
    total_passed: int
    stdout: str


def _parse_sse_stream(raw: bytes) -> List[SseEvent]:
    text = raw.decode("utf-8", errors="replace").replace("\r\n", "\n").replace("\r", "\n")
    events: List[SseEvent] = []
    ev_type = "message"
    data_lines: List[str] = []
    ev_id: Optional[str] = None
    ev_retry: Optional[int] = None

    def _flush() -> None:
        nonlocal ev_type, data_lines, ev_id, ev_retry
        if data_lines or ev_type != "message" or ev_id is not None:
            events.append(
                SseEvent(event=ev_type, data="\n".join(data_lines), event_id=ev_id, retry=ev_retry)
            )
        ev_type = "message"
        data_lines = []
        ev_id = None
        ev_retry = None

    for line in text.split("\n"):
        if line == "":
            _flush()
            continue
        if line.startswith(":"):
            continue
        if ":" in line:
            field, value = line.split(":", 1)
            if value.startswith(" "):
                value = value[1:]
        else:
            field, value = line, ""
        if field == "event":
            ev_type = value
        elif field == "data":
            data_lines.append(value)
        elif field == "id":
            ev_id = value
        elif field == "retry" and value.isdigit():
            ev_retry = int(value)
    _flush()
    return events


class StdlibHttpClient:
    """Fail-closed pure-stdlib HTTP/HTTPS + SSE client."""

    def __init__(self, base_url: Optional[str], *, default_timeout: float = 15.0) -> None:
        self.base_url: Optional[str] = base_url.rstrip("/") if base_url else None
        self.default_timeout = float(default_timeout)

    def _require_base_url(self) -> str:
        if not self.base_url:
            raise AssertionError(
                "Live HTTP call attempted without a configured server_url (fail-closed)"
            )
        return self.base_url

    def _open_conn(self, target_url: str, timeout: float) -> Tuple[http.client.HTTPConnection, str]:
        parsed = urllib.parse.urlparse(target_url)
        scheme = parsed.scheme.lower()
        if scheme not in ("http", "https") or not parsed.hostname:
            raise AssertionError(f"Invalid HTTP URL: {target_url!r}")
        port = parsed.port or (443 if scheme == "https" else 80)
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"
        if scheme == "https":
            conn: http.client.HTTPConnection = http.client.HTTPSConnection(
                parsed.hostname, port, timeout=timeout, context=ssl.create_default_context()
            )
        else:
            conn = http.client.HTTPConnection(parsed.hostname, port, timeout=timeout)
        return (conn, path)

    def _build_url(self, path: str, query: Optional[Dict[str, Any]]) -> str:
        if path.startswith("http://") or path.startswith("https://"):
            url = path
        else:
            base = self._require_base_url()
            rel = path if path.startswith("/") else f"/{path}"
            url = f"{base}{rel}"
        if query:
            qs = urllib.parse.urlencode(
                [(k, str(v)) for k, v in query.items() if v is not None], doseq=True
            )
            if qs:
                sep = "&" if "?" in url else "?"
                url = f"{url}{sep}{qs}"
        return url

    def _prepare_headers_body(
        self,
        *,
        headers: Optional[Dict[str, str]],
        json_body: Any,
        raw_body: Optional[bytes],
        form_body: Optional[Dict[str, Any]],
        bearer_token: Optional[str],
        api_key: Optional[str],
    ) -> Tuple[Dict[str, str], Optional[bytes]]:
        hdrs: Dict[str, str] = {"Connection": "close"}
        if headers:
            hdrs.update(headers)
        lower_keys = {k.lower() for k in hdrs}
        if bearer_token and "authorization" not in lower_keys:
            hdrs["Authorization"] = f"Bearer {bearer_token}"
        elif api_key and "authorization" not in lower_keys:
            hdrs["Authorization"] = f"Bearer {api_key}"

        body: Optional[bytes] = None
        if json_body is not None:
            body = json.dumps(json_body, separators=(",", ":")).encode("utf-8")
            if "content-type" not in lower_keys:
                hdrs["Content-Type"] = "application/json"
        elif form_body is not None:
            body = urllib.parse.urlencode(form_body).encode("utf-8")
            if "content-type" not in lower_keys:
                hdrs["Content-Type"] = "application/x-www-form-urlencoded"
        elif raw_body is not None:
            body = bytes(raw_body)
        if body is not None and "content-length" not in lower_keys:
            hdrs["Content-Length"] = str(len(body))
        return (hdrs, body)

    def request(
        self,
        method: str,
        path: str,
        *,
        query: Optional[Dict[str, Any]] = None,
        headers: Optional[Dict[str, str]] = None,
        json_body: Any = None,
        raw_body: Optional[bytes] = None,
        form_body: Optional[Dict[str, Any]] = None,
        bearer_token: Optional[str] = None,
        api_key: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> HttpResponse:
        url = self._build_url(path, query)
        hdrs, body = self._prepare_headers_body(
            headers=headers,
            json_body=json_body,
            raw_body=raw_body,
            form_body=form_body,
            bearer_token=bearer_token,
            api_key=api_key,
        )
        eff_timeout = self.default_timeout if timeout is None else float(timeout)
        conn, req_path = self._open_conn(url, eff_timeout)
        try:
            conn.request(method.upper(), req_path, body=body, headers=hdrs)
            resp = conn.getresponse()
            resp_body = resp.read()
            resp_hdrs = {k.lower(): v for k, v in resp.getheaders()}
            return HttpResponse(status=int(resp.status), headers=resp_hdrs, body=resp_body)
        except (OSError, http.client.HTTPException) as exc:
            raise ServerUnreachableError(f"HTTP {method.upper()} {url} failed: {exc}") from exc
        finally:
            try:
                conn.close()
            except Exception:
                pass

    def get(self, path: str, **kwargs: Any) -> HttpResponse:
        return self.request("GET", path, **kwargs)

    def post(self, path: str, **kwargs: Any) -> HttpResponse:
        return self.request("POST", path, **kwargs)

    def put(self, path: str, **kwargs: Any) -> HttpResponse:
        return self.request("PUT", path, **kwargs)

    def patch(self, path: str, **kwargs: Any) -> HttpResponse:
        return self.request("PATCH", path, **kwargs)

    def delete(self, path: str, **kwargs: Any) -> HttpResponse:
        return self.request("DELETE", path, **kwargs)

    def post_sse(
        self,
        path: str,
        *,
        query: Optional[Dict[str, Any]] = None,
        headers: Optional[Dict[str, str]] = None,
        json_body: Any = None,
        raw_body: Optional[bytes] = None,
        bearer_token: Optional[str] = None,
        api_key: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> Tuple[int, Dict[str, str], List[SseEvent]]:
        merged_headers = dict(headers or {})
        merged_headers.setdefault("Accept", "text/event-stream")
        resp = self.request(
            "POST",
            path,
            query=query,
            headers=merged_headers,
            json_body=json_body,
            raw_body=raw_body,
            bearer_token=bearer_token,
            api_key=api_key,
            timeout=timeout,
        )
        return (resp.status, resp.headers, _parse_sse_stream(resp.body))


class StdlibWebSocketClient:
    """Pure-stdlib RFC 6455 WebSocket client over TCP/TLS sockets."""

    def __init__(
        self,
        url: str,
        *,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 10.0,
        auto_pong: bool = True,
    ) -> None:
        self.url = url
        self.timeout = float(timeout)
        self.auto_pong = bool(auto_pong)
        self._buf = bytearray()
        self._closed = False
        self._close_sent = False
        self.last_pong: Optional[bytes] = None
        self.handshake_headers: Dict[str, str] = {}
        self._sock = self._handshake(url, headers or {}, self.timeout)

    @classmethod
    def connect(
        cls,
        url: str,
        *,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 10.0,
        auto_pong: bool = True,
    ) -> "StdlibWebSocketClient":
        return cls(url, headers=headers, timeout=timeout, auto_pong=auto_pong)

    def _handshake(self, url: str, extra: Dict[str, str], timeout: float) -> socket.socket:
        parsed = urllib.parse.urlparse(url)
        scheme = parsed.scheme.lower()
        if scheme not in ("ws", "wss", "http", "https") or not parsed.hostname:
            raise AssertionError(f"Invalid WebSocket URL: {url!r}")
        use_tls = scheme in ("wss", "https")
        port = parsed.port or (443 if use_tls else 80)
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"
        try:
            raw_sock = socket.create_connection((parsed.hostname, port), timeout=timeout)
            sock: socket.socket = (
                ssl.create_default_context().wrap_socket(raw_sock, server_hostname=parsed.hostname)
                if use_tls
                else raw_sock
            )
            sock.settimeout(timeout)
        except OSError as exc:
            raise ServerUnreachableError(f"WebSocket connect to {url} failed: {exc}") from exc

        ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
        lines = [
            f"GET {path} HTTP/1.1",
            f"Host: {parsed.netloc}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {ws_key}",
            "Sec-WebSocket-Version: 13",
        ]
        for k, v in extra.items():
            lines.append(f"{k}: {v}")
        sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode("utf-8"))

        raw_resp = bytearray()
        while b"\r\n\r\n" not in raw_resp:
            chunk = sock.recv(4096)
            if not chunk:
                sock.close()
                raise WsHandshakeError(0, {}, bytes(raw_resp))
            raw_resp.extend(chunk)
            if len(raw_resp) > 65536:
                sock.close()
                raise AssertionError("WebSocket handshake headers exceeded 64 KiB")

        sep = raw_resp.index(b"\r\n\r\n")
        head = bytes(raw_resp[:sep]).decode("latin-1").split("\r\n")
        rem = bytes(raw_resp[sep + 4 :])
        parts = head[0].split(" ", 2)
        status = int(parts[1]) if len(parts) >= 2 and parts[1].isdigit() else 0
        hdrs: Dict[str, str] = {}
        for ln in head[1:]:
            if ":" in ln:
                k, v = ln.split(":", 1)
                hdrs[k.strip().lower()] = v.strip()
        if status != 101:
            sock.close()
            raise WsHandshakeError(status, hdrs, rem)
        expected_accept = base64.b64encode(
            hashlib.sha1((ws_key + WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        if hdrs.get("sec-websocket-accept", "") != expected_accept:
            sock.close()
            raise AssertionError("Invalid Sec-WebSocket-Accept header in WS handshake")
        self.handshake_headers = hdrs
        self._buf.extend(rem)
        return sock

    def _recv_exact(self, n: int, deadline: float) -> bytes:
        while len(self._buf) < n:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"Timed out waiting for {n} WS bytes")
            self._sock.settimeout(rem)
            try:
                chunk = self._sock.recv(max(4096, n - len(self._buf)))
            except socket.timeout as exc:
                raise TimeoutError("Timed out reading WS frame") from exc
            if not chunk:
                self._closed = True
                raise ConnectionError("WebSocket closed by remote peer")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_frame(self, opcode: int, payload: bytes = b"", *, fin: bool = True) -> None:
        if self._closed:
            raise ConnectionError("Cannot send on closed WebSocket")
        hdr = bytearray([(0x80 if fin else 0x00) | (opcode & 0x0F)])
        ln = len(payload)
        if ln < 126:
            hdr.append(0x80 | ln)
        elif ln < 65536:
            hdr.append(0x80 | 126)
            hdr.extend(struct.pack("!H", ln))
        else:
            hdr.append(0x80 | 127)
            hdr.extend(struct.pack("!Q", ln))
        mask = os.urandom(4)
        hdr.extend(mask)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        self._sock.sendall(bytes(hdr) + masked)

    def send_json(self, obj: Any) -> None:
        self.send_frame(0x1, json.dumps(obj).encode("utf-8"))

    def send_ping(self, payload: bytes = b"") -> None:
        self.send_frame(0x9, payload)

    def recv_frame(self, timeout: float = 5.0, *, return_pong: bool = False) -> WsFrame:
        deadline = time.monotonic() + timeout
        frag_op: Optional[int] = None
        chunks: List[bytes] = []
        while True:
            b0, b1 = self._recv_exact(2, deadline)
            fin = bool(b0 & 0x80)
            op = b0 & 0x0F
            masked = bool(b1 & 0x80)
            ln = b1 & 0x7F
            if ln == 126:
                ln = struct.unpack("!H", self._recv_exact(2, deadline))[0]
            elif ln == 127:
                ln = struct.unpack("!Q", self._recv_exact(8, deadline))[0]
            mkey = self._recv_exact(4, deadline) if masked else b""
            data = self._recv_exact(ln, deadline) if ln else b""
            if masked:
                data = bytes(b ^ mkey[i & 3] for i, b in enumerate(data))
            if op == 0x9:
                if self.auto_pong and not self._closed:
                    self.send_frame(0xA, data)
                continue
            if op == 0xA:
                self.last_pong = data
                if return_pong:
                    return WsFrame(opcode=0xA, payload=data, fin=True)
                continue
            if op == 0x8:
                code = struct.unpack("!H", data[:2])[0] if len(data) >= 2 else None
                self._closed = True
                return WsFrame(opcode=0x8, payload=data[2:], fin=True, close_code=code)
            if op in (0x1, 0x2):
                if fin:
                    return WsFrame(opcode=op, payload=data, fin=True)
                frag_op, chunks = op, [data]
            elif op == 0x0 and frag_op is not None:
                chunks.append(data)
                if fin:
                    return WsFrame(opcode=frag_op, payload=b"".join(chunks), fin=True)
            else:
                raise AssertionError(f"Unsupported/unexpected WS opcode 0x{op:x}")

    def recv_json(self, timeout: float = 5.0) -> Any:
        frame = self.recv_frame(timeout=timeout)
        if frame.opcode == 0x8:
            raise ConnectionError(f"WS closed by server (code={frame.close_code})")
        return frame.json()

    def recv_json_until(
        self, predicate: Callable[[Any], bool], timeout: float = 6.0
    ) -> Tuple[Any, List[Any]]:
        deadline = time.monotonic() + timeout
        seen: List[Any] = []
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise AssertionError(f"Timed out waiting for WS JSON frame; saw={seen[-5:]!r}")
            msg = self.recv_json(timeout=rem)
            seen.append(msg)
            if predicate(msg):
                return (msg, seen)

    def expect_closed(self, timeout: float = 4.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            try:
                frame = self.recv_frame(timeout=max(0.05, deadline - time.monotonic()))
                if frame.opcode == 0x8:
                    return True
            except (ConnectionError, OSError):
                self._closed = True
                return True
            except TimeoutError:
                break
        return False

    def close(self, code: int = 1000, reason: str = "") -> None:
        if not self._closed and not self._close_sent:
            try:
                self.send_frame(0x8, struct.pack("!H", code) + reason.encode("utf-8"))
                self._close_sent = True
            except OSError:
                pass
        self._closed = True
        try:
            self._sock.close()
        except OSError:
            pass

    def __enter__(self) -> "StdlibWebSocketClient":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()


class EphemeralHttpMockServer:
    """Thread-safe 127.0.0.1:0 HTTP server recording requests and dispatching custom handlers."""

    def __init__(
        self,
        handler: Optional[Callable[[Dict[str, Any]], Any]] = None,
    ) -> None:
        self._handler = handler
        self._lock = threading.Lock()
        self.requests: List[Dict[str, Any]] = []
        self.request_queue: "queue.Queue[Dict[str, Any]]" = queue.Queue()
        self._server: Optional[http.server.ThreadingHTTPServer] = None
        self._thread: Optional[threading.Thread] = None
        self.port: int = 0

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def recorded_requests(self) -> List[Dict[str, Any]]:
        with self._lock:
            return list(self.requests)

    def start(self) -> "EphemeralHttpMockServer":
        parent = self

        class _ReqHandler(http.server.BaseHTTPRequestHandler):
            def _dispatch(self, method: str) -> None:
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length) if length > 0 else b""
                hdrs = {k.lower(): v for k, v in self.headers.items()}
                parsed_json = None
                try:
                    if raw:
                        parsed_json = json.loads(raw.decode("utf-8"))
                except Exception:
                    parsed_json = None
                parsed_url = urllib.parse.urlparse(self.path)
                req_rec: Dict[str, Any] = {
                    "method": method,
                    "path": parsed_url.path,
                    "raw_path": self.path,
                    "query": urllib.parse.parse_qs(parsed_url.query, keep_blank_values=True),
                    "headers": hdrs,
                    "body": raw,
                    "text": raw.decode("utf-8", errors="replace"),
                    "json": parsed_json,
                }
                with parent._lock:
                    parent.requests.append(req_rec)
                parent.request_queue.put(req_rec)

                status = 200
                resp_hdrs: Dict[str, str] = {}
                resp_body: Any = {"ok": True}
                if parent._handler is not None:
                    out = parent._handler(req_rec)
                    if isinstance(out, tuple) and len(out) == 3:
                        status, resp_hdrs, resp_body = int(out[0]), dict(out[1] or {}), out[2]
                    elif isinstance(out, tuple) and len(out) == 2:
                        status, resp_body = int(out[0]), out[1]
                    elif isinstance(out, dict):
                        resp_body = out
                    elif isinstance(out, (bytes, str)):
                        resp_body = out

                if isinstance(resp_body, (dict, list)):
                    body_bytes = json.dumps(resp_body).encode("utf-8")
                    resp_hdrs.setdefault("Content-Type", "application/json")
                elif isinstance(resp_body, str):
                    body_bytes = resp_body.encode("utf-8")
                    resp_hdrs.setdefault("Content-Type", "text/plain; charset=utf-8")
                elif resp_body is None:
                    body_bytes = b""
                else:
                    body_bytes = bytes(resp_body)

                self.send_response(status)
                for hk, hv in resp_hdrs.items():
                    self.send_header(hk, str(hv))
                self.send_header("Content-Length", str(len(body_bytes)))
                self.end_headers()
                if body_bytes:
                    self.wfile.write(body_bytes)

            def do_GET(self) -> None:
                self._dispatch("GET")

            def do_POST(self) -> None:
                self._dispatch("POST")

            def do_PUT(self) -> None:
                self._dispatch("PUT")

            def do_PATCH(self) -> None:
                self._dispatch("PATCH")

            def do_DELETE(self) -> None:
                self._dispatch("DELETE")

            def do_OPTIONS(self) -> None:
                self._dispatch("OPTIONS")

            def log_message(self, _fmt: str, *_args: Any) -> None:
                return

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _ReqHandler)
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

    def __enter__(self) -> "EphemeralHttpMockServer":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# Rust / Source Comment & #[cfg(test)] Cleaner
# ---------------------------------------------------------------------------

_CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
_HEX_CHARS = frozenset("0123456789abcdefABCDEF")


def _match_rust_raw_str(code: str, start: int) -> Optional[int]:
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


def _match_rust_char_lit(code: str, start: int) -> Optional[int]:
    n = len(code)
    if start + 2 >= n or code[start] != "'":
        return None
    nxt = code[start + 1]
    if nxt in ("\n", "\r", "'"):
        return None
    if nxt == "\\":
        esc = code[start + 2]
        if esc in ("n", "r", "t", "\\", "0", "'", '"'):
            return start + 4 if (start + 3 < n and code[start + 3] == "'") else None
        if esc == "x" and start + 5 < n and code[start + 5] == "'":
            return start + 6
        if esc == "u" and start + 3 < n and code[start + 3] == "{":
            j = start + 4
            while j < n and (code[j] in _HEX_CHARS or code[j] == "_"):
                j += 1
            if j + 1 < n and code[j] == "}" and code[j + 1] == "'":
                return j + 2
        return None
    return start + 3 if code[start + 2] == "'" else None


def strip_rust_comments_preserve_lines(code: str) -> str:
    """Strip // and nested /* */ comments from Rust/C-like code while preserving line numbers."""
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
            raw_end = _match_rust_raw_str(code, i)
            if raw_end is not None:
                out.append(code[i:raw_end])
                i = raw_end
                continue
        if ch == "'":
            ch_end = _match_rust_char_lit(code, i)
            if ch_end is not None:
                out.append(code[i:ch_end])
                i = ch_end
                continue
        if ch == '"':
            s0 = i
            i += 1
            while i < n:
                if code[i] == "\\" and i + 1 < n:
                    i += 2
                    continue
                if code[i] == '"':
                    i += 1
                    break
                i += 1
            out.append(code[s0:i])
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_rust_cfg_test_blocks(code: str) -> str:
    """Remove #[cfg(test)] items/modules with balanced brace scanning while preserving line numbers."""
    out: List[str] = []
    pos = 0
    n = len(code)
    for m in _CFG_TEST_RE.finditer(code):
        if m.start() < pos:
            continue
        out.append(code[pos : m.start()])
        i = m.end()
        # Advance across attributes/whitespace to first '{' or ';'
        while i < n and code[i] not in ("{", ";"):
            if code[i] == '"':
                i += 1
                while i < n:
                    if code[i] == "\\" and i + 1 < n:
                        i += 2
                        continue
                    if code[i] == '"':
                        i += 1
                        break
                    i += 1
                continue
            i += 1
        if i >= n:
            out.append("\n" * code[m.start() : n].count("\n"))
            pos = n
            break
        if code[i] == ";":
            i += 1
            out.append("\n" * code[m.start() : i].count("\n"))
            pos = i
            continue
        # Balanced brace block
        depth = 1
        i += 1
        while i < n and depth > 0:
            ch = code[i]
            if ch in ("r", "b", "c"):
                raw_end = _match_rust_raw_str(code, i)
                if raw_end is not None:
                    i = raw_end
                    continue
            if ch == "'":
                ch_end = _match_rust_char_lit(code, i)
                if ch_end is not None:
                    i = ch_end
                    continue
            if ch == '"':
                i += 1
                while i < n:
                    if code[i] == "\\" and i + 1 < n:
                        i += 2
                        continue
                    if code[i] == '"':
                        i += 1
                        break
                    i += 1
                continue
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
            i += 1
        out.append("\n" * code[m.start() : i].count("\n"))
        pos = i
    out.append(code[pos:])
    return "".join(out)


def clean_source_code(raw: str, suffix: str, *, strip_tests: bool = True) -> str:
    """Strip comments (and #[cfg(test)] blocks for .rs) while preserving line numbers."""
    ext = suffix.lower()
    if ext in (".rs", ".ts", ".js", ".mjs", ".c", ".cpp", ".h", ".hpp"):
        txt = strip_rust_comments_preserve_lines(raw)
        if strip_tests and ext == ".rs":
            txt = strip_rust_cfg_test_blocks(txt)
        return txt
    if ext in (".toml", ".yaml", ".yml", ".sh", ".py"):
        return "\n".join(
            "" if ln.lstrip().startswith("#") else ln for ln in raw.splitlines()
        )
    return raw


def allocate_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def generate_ephemeral_rsa2_keys(dest_dir: Path) -> Optional[Tuple[str, str]]:
    """Generate ephemeral PKCS#8 RSA-2048 private + public PEM keys via openssl if available."""
    openssl_bin = shutil.which("openssl")
    if not openssl_bin:
        return None
    priv_path = dest_dir / "alipay_e2e_rsa2_private.pem"
    pub_path = dest_dir / "alipay_e2e_rsa2_public.pem"
    try:
        p1 = subprocess.run(
            [openssl_bin, "genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", str(priv_path)],
            capture_output=True, text=True, timeout=15, check=False,
        )
        if p1.returncode != 0 or not priv_path.is_file():
            return None
        p2 = subprocess.run(
            [openssl_bin, "pkey", "-in", str(priv_path), "-pubout", "-out", str(pub_path)],
            capture_output=True, text=True, timeout=15, check=False,
        )
        if p2.returncode != 0 or not pub_path.is_file():
            return None
        os.chmod(priv_path, 0o600)
        return (priv_path.read_text(encoding="utf-8"), pub_path.read_text(encoding="utf-8"))
    except Exception:
        return None


class ManagedServerProcess:
    """RAII ephemeral gpui_telegram_server manager with isolated SQLite/media & zero-Telegram guards."""

    def __init__(
        self,
        server_bin: Union[str, Path],
        *,
        startup_timeout: float = 25.0,
        stripe_webhook_secret: str = _DEFAULT_STRIPE_SECRET,
        wechat_apiv3_key: str = _DEFAULT_WECHAT_APIV3_KEY,
        extra_env: Optional[Dict[str, str]] = None,
    ) -> None:
        self.server_bin = Path(server_bin)
        self.startup_timeout = float(startup_timeout)
        self.stripe_webhook_secret = stripe_webhook_secret
        self.wechat_apiv3_key = wechat_apiv3_key
        self.extra_env = dict(extra_env or {})
        self._tmp: Optional[tempfile.TemporaryDirectory[str]] = None
        self._proc: Optional[subprocess.Popen[str]] = None
        self._stdout_tail: Deque[str] = collections.deque(maxlen=150)
        self._stderr_tail: Deque[str] = collections.deque(maxlen=150)
        self.port: int = 0
        self.base_url: str = ""
        self.alipay_private_pem: Optional[str] = None
        self.alipay_public_pem: Optional[str] = None

    def _drain_stream(self, stream: Any, buf: Deque[str]) -> None:
        try:
            for line in stream:
                buf.append(line.rstrip("\n"))
        except Exception:
            pass

    def start(self) -> "ManagedServerProcess":
        if not self.server_bin.is_file() or not os.access(self.server_bin, os.X_OK):
            raise ServerUnreachableError(f"Server binary not executable: {self.server_bin}")
        self._tmp = tempfile.TemporaryDirectory(prefix="oc_e2e_srv_")
        tmp_root = Path(self._tmp.name)
        media_dir = tmp_root / "media"
        media_dir.mkdir(parents=True, exist_ok=True)
        db_path = tmp_root / "gpui_telegram.db"
        self.port = allocate_free_loopback_port()
        self.base_url = f"http://127.0.0.1:{self.port}"

        env = {k: v for k, v in os.environ.items() if k not in _PROXY_ENV_KEYS}
        env.update({
            "HOST": "127.0.0.1",
            "PORT": str(self.port),
            "PUBLIC_BASE_URL": self.base_url,
            "DATABASE_URL": f"sqlite://{db_path}",
            "MEDIA_STORAGE_PATH": str(media_dir),
            "TURN_SECRET": "oc-e2e-turn-secret-2026",
            "GPUI_OFFLINE_TEST": "1",
            "GPUI_EXPOSE_DEBUG_OTP": "false",
            "GPUI_HIDE_DEBUG_CODE": "1",
            "SSRF_ALLOW_PRIVATE_NETS": "false",
            "STRIPE_WEBHOOK_SECRET": self.stripe_webhook_secret,
            "WECHAT_APIV3_KEY": self.wechat_apiv3_key,
            "NO_COLOR": "1",
            "RUST_BACKTRACE": "1",
        })
        keys = generate_ephemeral_rsa2_keys(tmp_root)
        if keys is not None:
            self.alipay_private_pem, self.alipay_public_pem = keys
            env["ALIPAY_PRIVATE_KEY"] = self.alipay_private_pem
            env["ALIPAY_PUBLIC_KEY"] = self.alipay_public_pem
        env.update(self.extra_env)

        self._proc = subprocess.Popen(
            [str(self.server_bin)],
            cwd=str(tmp_root),
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        threading.Thread(target=self._drain_stream, args=(self._proc.stdout, self._stdout_tail), daemon=True).start()
        threading.Thread(target=self._drain_stream, args=(self._proc.stderr, self._stderr_tail), daemon=True).start()

        client = StdlibHttpClient(self.base_url, default_timeout=2.0)
        deadline = time.monotonic() + self.startup_timeout
        while time.monotonic() < deadline:
            rc = self._proc.poll()
            if rc is not None:
                logs = "\n".join(list(self._stderr_tail)[-25:])
                self.stop()
                kind = "panicked/crashed" if rc in _RUST_CRASH_RCS else "exited early"
                raise ServerUnreachableError(f"Managed server {kind} (rc={rc}): {logs}")
            try:
                r_health = client.get("/health", timeout=1.5)
                r_ready = client.get("/ready", timeout=1.5)
                if r_health.status == 200 and r_ready.status == 200:
                    return self
            except ServerUnreachableError:
                pass
            time.sleep(0.2)

        logs = "\n".join(list(self._stderr_tail)[-25:])
        self.stop()
        raise ServerUnreachableError(
            f"Managed server failed /health+/ready within {self.startup_timeout}s: {logs}"
        )

    def stop(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is not None:
            try:
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGTERM)
                    try:
                        proc.wait(timeout=5.0)
                    except subprocess.TimeoutExpired:
                        os.killpg(proc.pid, signal.SIGKILL)
                        proc.wait(timeout=3.0)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
        if self._tmp is not None:
            try:
                self._tmp.cleanup()
            except Exception:
                pass
            self._tmp = None

    def __enter__(self) -> "ManagedServerProcess":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.stop()


# ---------------------------------------------------------------------------
# Cargo Build Hygiene Helpers & RAII RunContext
# ---------------------------------------------------------------------------

_LIBTEST_LINE_RE = re.compile(r"^test\s+(.+?)\s+\.\.\.\s+(ok|FAILED|ignored)\b", re.MULTILINE)
_LIBTEST_SUMMARY_RE = re.compile(
    r"test result:\s+(?:ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;"
)


def _prepare_cargo_env(extra: Optional[Dict[str, str]] = None) -> Dict[str, str]:
    env = dict(os.environ)
    env["CARGO_BUILD_JOBS"] = "2"
    env["NO_COLOR"] = "1"
    env["RUST_BACKTRACE"] = "1"
    if shutil.which("mold") is None:
        env["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"] = ""
    if extra:
        env.update(extra)
    return env


def _parse_libtest_output(stdout: str, stderr: str) -> Tuple[List[str], List[str], List[str], int, int, int]:
    combined = stdout + "\n" + stderr
    passed: List[str] = []
    failed: List[str] = []
    ignored: List[str] = []
    for m in _LIBTEST_LINE_RE.finditer(combined):
        name, status = m.group(1).strip(), m.group(2)
        if status == "ok":
            passed.append(name)
        elif status == "FAILED":
            failed.append(name)
        elif status == "ignored":
            ignored.append(name)
    tot_p, tot_f, tot_i = 0, 0, 0
    found_summary = False
    for m in _LIBTEST_SUMMARY_RE.finditer(combined):
        found_summary = True
        tot_p += int(m.group(1))
        tot_f += int(m.group(2))
        tot_i += int(m.group(3))
    if not found_summary:
        tot_p, tot_f, tot_i = len(passed), len(failed), len(ignored)
    return (passed, failed, ignored, tot_p, tot_f, tot_i)


def _with_cargo_lock(fn: Callable[[Dict[str, str]], Any], extra_env: Optional[Dict[str, str]] = None) -> Any:
    lock_path = Path("/tmp") / "cargo_build.lock"
    if os.environ.get("OC_E2E_CARGO_LOCK_HELD") == "1":
        return fn(_prepare_cargo_env(extra_env))
    with open(lock_path, "a+", encoding="utf-8") as lf:
        try:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            acquired = True
        except BlockingIOError:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
            acquired = True
        try:
            merged = dict(extra_env or {})
            merged["OC_E2E_CARGO_LOCK_HELD"] = "1"
            return fn(_prepare_cargo_env(merged))
        finally:
            if acquired:
                fcntl.flock(lf.fileno(), fcntl.LOCK_UN)


class RunContext:
    """Per-test RAII execution context providing isolated temp dir, HTTP/WS/mock/git/source/Cargo helpers."""

    def __init__(
        self,
        *,
        server_url: Optional[str] = None,
        repo_root: Optional[Path] = None,
        allow_cargo: bool = True,
        stripe_webhook_secret: str = _DEFAULT_STRIPE_SECRET,
        wechat_apiv3_key: str = _DEFAULT_WECHAT_APIV3_KEY,
        alipay_private_pem: Optional[str] = None,
        alipay_public_pem: Optional[str] = None,
        cargo_bin_cache: Optional[Dict[Tuple[str, str], Path]] = None,
    ) -> None:
        self.repo_root: Path = Path(repo_root) if repo_root else REPO_ROOT
        self.server_url: Optional[str] = server_url.rstrip("/") if server_url else None
        self.http: StdlibHttpClient = StdlibHttpClient(self.server_url)
        self.allow_cargo: bool = bool(allow_cargo)
        self.stripe_webhook_secret: str = stripe_webhook_secret
        self.wechat_apiv3_key: str = wechat_apiv3_key
        self._alipay_private_pem: Optional[str] = alipay_private_pem
        self._alipay_public_pem: Optional[str] = alipay_public_pem
        self._tmp_obj: tempfile.TemporaryDirectory[str] = tempfile.TemporaryDirectory(prefix="oc_e2e_ctx_")
        self.temp_dir: Path = Path(self._tmp_obj.name)
        self._ws_clients: List[StdlibWebSocketClient] = []
        self._mock_servers: List[EphemeralHttpMockServer] = []
        self._cargo_bin_cache: Dict[Tuple[str, str], Path] = (
            cargo_bin_cache if cargo_bin_cache is not None else {}
        )
        self._cargo_ran: bool = False
        self._closed: bool = False

    def alipay_keys(self) -> Tuple[str, str]:
        """Return (private_pem, public_pem) PKCS#8 RSA2 test keys, generating lazily via openssl."""
        if self._alipay_private_pem and self._alipay_public_pem:
            return (self._alipay_private_pem, self._alipay_public_pem)
        keys = generate_ephemeral_rsa2_keys(self.temp_dir)
        if keys is None:
            raise AssertionError("Unable to generate ephemeral RSA2 keys (openssl unavailable)")
        self._alipay_private_pem, self._alipay_public_pem = keys
        return keys

    def register_user(
        self,
        prefix: str = "ocuser",
        password: str = "OcE2ePassword!2026",
    ) -> UserSession:
        uname = f"{prefix}_{uuid.uuid4().hex[:10]}"
        resp = self.http.post(
            "/api/v1/auth/register",
            json_body={
                "username": uname,
                "password": password,
                "first_name": prefix.capitalize(),
                "device_name": "oc-e2e-client",
                "auto_welcome": False,
            },
        ).assert_status(200, 201, context=f"register_user({uname})")
        data = resp.json()
        token = str(data.get("token") or "")
        if not token:
            raise AssertionError(f"register_user returned empty token: {data!r}")
        return UserSession(
            user_id=int(data["user_id"]),
            username=str(data.get("username") or uname),
            token=token,
            session_id=str(data.get("session_id") or ""),
            password=password,
            raw=data,
        )

    def login_user(self, username: str, password: str) -> UserSession:
        resp = self.http.post(
            "/api/v1/auth/login",
            json_body={
                "username": username,
                "password": password,
                "device_name": "oc-e2e-client",
            },
        ).assert_status(200, context=f"login_user({username})")
        data = resp.json()
        token = str(data.get("token") or "")
        if not token:
            raise AssertionError(f"login_user returned empty token: {data!r}")
        return UserSession(
            user_id=int(data["user_id"]),
            username=str(data.get("username") or username),
            token=token,
            session_id=str(data.get("session_id") or ""),
            password=password,
            raw=data,
        )

    def ws_connect(
        self,
        token: str,
        *,
        path: str = "/api/v1/ws",
        timeout: float = 10.0,
    ) -> StdlibWebSocketClient:
        if not self.server_url:
            raise AssertionError("ws_connect requires a configured server_url")
        ws_base = re.sub(r"^http", "ws", self.server_url, count=1)
        rel = path if path.startswith("/") else f"/{path}"
        sep = "&" if "?" in rel else "?"
        ws_url = f"{ws_base}{rel}{sep}token={urllib.parse.quote(token)}"
        client = StdlibWebSocketClient(
            ws_url,
            headers={"Authorization": f"Bearer {token}"},
            timeout=timeout,
        )
        self._ws_clients.append(client)
        return client

    def start_mock_http(
        self,
        handler: Optional[Callable[[Dict[str, Any]], Any]] = None,
    ) -> EphemeralHttpMockServer:
        srv = EphemeralHttpMockServer(handler=handler).start()
        self._mock_servers.append(srv)
        return srv


    def make_temp_git_repo(
        self,
        files: Dict[str, str],
        *,
        commit: bool = True,
    ) -> Path:
        repo_dir = self.temp_dir / f"gitrepo_{uuid.uuid4().hex[:8]}"
        repo_dir.mkdir(parents=True, exist_ok=True)
        for rel, content in files.items():
            fp = repo_dir / rel
            fp.parent.mkdir(parents=True, exist_ok=True)
            fp.write_text(content, encoding="utf-8")
        git_env = dict(os.environ)
        git_env.setdefault("GIT_AUTHOR_NAME", "OC E2E")
        git_env.setdefault("GIT_AUTHOR_EMAIL", "oce2e@example.local")
        git_env.setdefault("GIT_COMMITTER_NAME", "OC E2E")
        git_env.setdefault("GIT_COMMITTER_EMAIL", "oce2e@example.local")
        for cmd in (
            ["git", "init", "-q"],
            ["git", "config", "user.name", "OC E2E"],
            ["git", "config", "user.email", "oce2e@example.local"],
        ):
            p = subprocess.run(cmd, cwd=str(repo_dir), env=git_env, capture_output=True, text=True, check=False)
            if p.returncode != 0:
                raise AssertionError(f"git setup failed ({cmd}): {p.stderr}")
        if commit and files:
            p_add = subprocess.run(["git", "add", "-A"], cwd=str(repo_dir), env=git_env, capture_output=True, text=True, check=False)
            if p_add.returncode != 0:
                raise AssertionError(f"git add failed: {p_add.stderr}")
            p_ci = subprocess.run(
                ["git", "commit", "-q", "-m", "initial e2e fixture"],
                cwd=str(repo_dir), env=git_env, capture_output=True, text=True, check=False,
            )
            if p_ci.returncode != 0:
                raise AssertionError(f"git commit failed: {p_ci.stderr}")
        return repo_dir

    def file_exists(self, rel_path: str) -> bool:
        return (self.repo_root / rel_path).is_file()

    def read_source_cleaned(self, rel_path: str, *, strip_tests: bool = True) -> str:
        fp = self.repo_root / rel_path
        if not fp.is_file():
            raise AssertionError(f"Required source file missing: {rel_path}")
        raw = fp.read_text(encoding="utf-8")
        return clean_source_code(raw, fp.suffix, strip_tests=strip_tests)

    def assert_source_contains_all(
        self,
        rel_path: str,
        tokens: Sequence[str],
        *,
        context: str = "",
    ) -> str:
        cleaned = self.read_source_cleaned(rel_path, strip_tests=True)
        missing = [tok for tok in tokens if tok not in cleaned]
        if missing:
            ctx = f" ({context})" if context else ""
            raise AssertionError(f"{rel_path}{ctx} missing required tokens: {missing}")
        return cleaned

    def assert_source_lacks_all(
        self,
        rel_path: str,
        forbidden: Sequence[str],
        *,
        context: str = "",
    ) -> str:
        cleaned = self.read_source_cleaned(rel_path, strip_tests=True)
        present = [tok for tok in forbidden if tok in cleaned]
        if present:
            ctx = f" ({context})" if context else ""
            raise AssertionError(f"{rel_path}{ctx} contains forbidden tokens: {present}")
        return cleaned

    def assert_file_mode_0600(self, path: Path) -> None:
        if not path.exists():
            raise AssertionError(f"Expected file for 0600 mode check does not exist: {path}")
        mode = stat.S_IMODE(path.stat().st_mode)
        if mode != 0o600:
            raise AssertionError(f"Expected POSIX 0600 permissions on {path}, got {oct(mode)}")

    def _compile_cargo_test_binary(
        self,
        package: str,
        *,
        test_target: Optional[str],
        lib: bool,
        timeout: float,
    ) -> Path:
        target_key = test_target if test_target else ("--lib" if lib else "--lib")
        cache_key = (package, target_key)
        cached = self._cargo_bin_cache.get(cache_key)
        if cached is not None and cached.is_file():
            return cached
        crate_toml = self.repo_root / "crates" / package / "Cargo.toml"
        if not crate_toml.is_file():
            raise AssertionError(f"Crate manifest missing: crates/{package}/Cargo.toml")
        cmd = ["cargo", "test", "--no-run", "-p", package]
        if test_target:
            cmd.extend(["--test", test_target])
        else:
            cmd.append("--lib")
        cmd.append("--message-format=json")

        def _build(run_env: Dict[str, str]) -> Path:
            self._cargo_ran = True
            proc = subprocess.run(
                cmd, cwd=str(self.repo_root), env=run_env,
                capture_output=True, text=True, timeout=timeout, check=False,
            )
            if proc.returncode != 0:
                raise AssertionError(
                    f"cargo test --no-run failed for {package}:{target_key} (rc={proc.returncode}): "
                    f"{(proc.stderr or proc.stdout)[-600:]}"
                )
            exe_path: Optional[Path] = None
            for ln in proc.stdout.splitlines():
                if not ln.startswith("{"):
                    continue
                try:
                    msg = json.loads(ln)
                except json.JSONDecodeError:
                    continue
                if msg.get("reason") != "compiler-artifact" or not msg.get("executable"):
                    continue
                tinfo = msg.get("target") or {}
                kinds = tinfo.get("kind") or []
                if test_target:
                    if tinfo.get("name") == test_target:
                        exe_path = Path(msg["executable"])
                elif "lib" in kinds and (msg.get("profile") or {}).get("test"):
                    exe_path = Path(msg["executable"])
            if exe_path is None or not exe_path.is_file():
                raise AssertionError(f"Compiled test binary not found for {package}:{target_key}")
            return exe_path

        exe = _with_cargo_lock(_build)
        self._cargo_bin_cache[cache_key] = exe
        return exe

    def run_cargo_test(
        self,
        package: str,
        *,
        test_target: Optional[str] = None,
        lib: bool = False,
        test_filter: str = "",
        min_passed: int = 1,
        timeout: float = 300.0,
        env_extra: Optional[Dict[str, str]] = None,
    ) -> CargoTestResult:
        """Anti-vacuously compile (cached) & run a Rust crate lib/integration test binary."""
        if min_passed < 1:
            raise ValueError("min_passed must be >= 1 to prevent vacuous Rust contract passes")
        if not self.allow_cargo:
            raise AssertionError(
                f"Cargo test {package} ({test_target or 'lib'}) blocked because --no-cargo was set"
            )
        exe = self._compile_cargo_test_binary(
            package, test_target=test_target, lib=lib or (test_target is None), timeout=timeout
        )
        cmd = [str(exe)]
        if test_filter:
            cmd.append(test_filter)
        cmd.extend(["--nocapture", "--test-threads=2"])
        extra = dict(env_extra or {})
        if self.server_url and "OC_E2E_SERVER_URL" not in extra:
            extra["OC_E2E_SERVER_URL"] = self.server_url
        proc = subprocess.run(
            cmd, cwd=str(self.repo_root), env=_prepare_cargo_env(extra),
            capture_output=True, text=True, timeout=timeout, check=False,
        )
        combined = proc.stdout + "\n" + proc.stderr
        if proc.returncode in _RUST_CRASH_RCS or "panicked at" in combined:
            raise AssertionError(
                f"Rust panic/crash in {package}:{test_target or 'lib'} (rc={proc.returncode}): {combined[-600:]}"
            )
        passed, failed, ignored, tot_p, tot_f, tot_i = _parse_libtest_output(proc.stdout, proc.stderr)
        if proc.returncode != 0 or tot_f > 0 or tot_i > 0:
            raise AssertionError(
                f"Rust test {package}:{test_target or 'lib'} ({test_filter!r}) failed "
                f"(rc={proc.returncode}, passed={tot_p}, failed={tot_f}, ignored={tot_i}): {combined[-600:]}"
            )
        if tot_p < min_passed:
            raise AssertionError(
                f"Vacuous Rust test filter {test_filter!r} in {package}:{test_target or 'lib'}: "
                f"passed={tot_p} < min_passed={min_passed}"
            )
        return CargoTestResult(
            package=package,
            target=test_target or "lib",
            passed_tests=passed,
            failed_tests=failed,
            ignored_tests=ignored,
            total_passed=tot_p,
            stdout=proc.stdout,
        )

    def run_python_script(
        self,
        rel_script: str,
        args: Sequence[str] = (),
        *,
        timeout: float = 120.0,
    ) -> subprocess.CompletedProcess[str]:
        script_path = self.repo_root / rel_script
        if not script_path.is_file():
            raise AssertionError(f"Python script missing: {rel_script}")
        env = dict(os.environ)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        return subprocess.run(
            [sys.executable, "-B", str(script_path), *list(args)],
            cwd=str(self.repo_root),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        for ws in self._ws_clients:
            try:
                ws.close()
            except Exception:
                pass
        self._ws_clients.clear()
        for srv in self._mock_servers:
            try:
                srv.stop()
            except Exception:
                pass
        self._mock_servers.clear()
        if self._cargo_ran:
            cleaner = self.repo_root / "scripts" / "clean_build_garbage.py"
            if cleaner.is_file():
                try:
                    subprocess.run(
                        [sys.executable, "-B", str(cleaner)],
                        cwd=str(self.repo_root), capture_output=True, text=True, timeout=60, check=False,
                    )
                except Exception:
                    pass
        try:
            self._tmp_obj.cleanup()
        except Exception:
            pass

    def __enter__(self) -> "RunContext":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()
