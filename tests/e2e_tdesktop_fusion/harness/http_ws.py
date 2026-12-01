"""Pure-stdlib HTTP/REST, Bot API, Multipart, RFC 6455 WebSocket, and Webhook receiver."""

from __future__ import annotations

import base64
import dataclasses
import hashlib
import http.client
import http.server
import json
import os
import queue
import socket
import ssl
import struct
import threading
import time
import urllib.parse
import uuid
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class ServerUnreachableError(RuntimeError):
    """Raised when the live target server cannot be contacted over TCP/TLS."""


class WsHandshakeError(AssertionError):
    """Raised when a WebSocket upgrade returns a non-101 HTTP status."""

    def __init__(self, status: int, headers: Dict[str, str], body: bytes) -> None:
        self.status = status
        self.headers = headers
        self.body = body
        preview = body.decode("utf-8", errors="replace")[:300]
        super().__init__(f"WebSocket handshake failed with HTTP {status}: {preview!r}")


@dataclasses.dataclass
class HttpResponse:
    """Rich HTTP response wrapper preserving raw bytes, headers, and status."""

    status: int
    reason: str
    headers: Dict[str, str]
    raw_headers: List[Tuple[str, str]]
    body: bytes
    duration_sec: float
    method: str
    url: str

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
                f"{self.method} {self.url} returned non-JSON (HTTP {self.status}): {self.text[:300]!r}"
            ) from exc

    def assert_status(self, *allowed: int, context: str = "") -> "HttpResponse":
        if self.status not in allowed:
            prefix = f"[{context}] " if context else ""
            raise AssertionError(
                f"{prefix}{self.method} {self.url} returned HTTP {self.status} "
                f"(expected {allowed}): {self.text[:400]!r}"
            )
        return self


def encode_multipart_form_data(
    fields: Optional[Dict[str, Any]] = None,
    files: Optional[Sequence[Tuple[str, str, bytes, str]]] = None,
) -> Tuple[bytes, str]:
    """Encode multipart/form-data payload; files = [(field_name, filename, data, content_type)]."""
    boundary = f"----TdfE2E{uuid.uuid4().hex}"
    parts: List[bytes] = []
    for k, v in (fields or {}).items():
        val_str = json.dumps(v) if isinstance(v, (dict, list)) else str(v)
        parts.append(
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{k}"\r\n\r\n'
            f"{val_str}\r\n".encode("utf-8")
        )
    for field_name, filename, content, mime in (files or ()):
        parts.append(
            (
                f"--{boundary}\r\n"
                f'Content-Disposition: form-data; name="{field_name}"; filename="{filename}"\r\n'
                f"Content-Type: {mime}\r\n\r\n"
            ).encode("utf-8")
            + content
            + b"\r\n"
        )
    parts.append(f"--{boundary}--\r\n".encode("utf-8"))
    return (b"".join(parts), f"multipart/form-data; boundary={boundary}")


class StdlibHttpClient:
    """Fail-closed pure-stdlib HTTP/1.1 + HTTPS client built directly on http.client."""

    def __init__(self, base_url: Optional[str], *, default_timeout: float = 15.0) -> None:
        self.base_url = base_url.rstrip("/") if base_url else None
        self.default_timeout = default_timeout

    def _require_base_url(self) -> urllib.parse.ParseResult:
        if not self.base_url:
            raise AssertionError(
                "Live HTTP call attempted with no server configured "
                "(pass --server-url or --spawn-server; live tests never mock-pass)"
            )
        parsed = urllib.parse.urlparse(self.base_url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname:
            raise AssertionError(f"Invalid server_url: {self.base_url!r}")
        return parsed

    def request(
        self,
        method: str,
        path: str,
        *,
        query: Optional[Dict[str, Any]] = None,
        headers: Optional[Dict[str, str]] = None,
        json_body: Any = None,
        raw_body: Optional[bytes] = None,
        multipart_fields: Optional[Dict[str, Any]] = None,
        multipart_files: Optional[Sequence[Tuple[str, str, bytes, str]]] = None,
        bearer_token: Optional[str] = None,
        bot_token: Optional[str] = None,
        secret_token: Optional[str] = None,
        byte_range: Optional[str] = None,
        timeout: Optional[float] = None,
    ) -> HttpResponse:
        parsed = self._require_base_url()
        req_path = path if path.startswith("/") else f"/{path}"
        base_prefix = parsed.path.rstrip("/")
        full_path = f"{base_prefix}{req_path}" if base_prefix else req_path
        if query:
            q_pairs = [(k, str(v)) for k, v in query.items() if v is not None]
            if q_pairs:
                sep = "&" if "?" in full_path else "?"
                full_path = f"{full_path}{sep}{urllib.parse.urlencode(q_pairs)}"

        req_headers: Dict[str, str] = {"Connection": "close", "Accept": "*/*"}
        if headers:
            req_headers.update(headers)
        if bearer_token is not None:
            req_headers["Authorization"] = f"Bearer {bearer_token}"
        elif bot_token is not None:
            req_headers["Authorization"] = f"Bot {bot_token}"
        if secret_token is not None:
            req_headers["X-Telegram-Bot-Api-Secret-Token"] = secret_token
        if byte_range is not None:
            req_headers["Range"] = byte_range if byte_range.startswith("bytes=") else f"bytes={byte_range}"

        body_bytes: Optional[bytes] = raw_body
        if multipart_fields is not None or multipart_files is not None:
            body_bytes, content_type = encode_multipart_form_data(multipart_fields, multipart_files)
            req_headers["Content-Type"] = content_type
        elif json_body is not None:
            body_bytes = json.dumps(json_body).encode("utf-8")
            req_headers.setdefault("Content-Type", "application/json")

        eff_timeout = self.default_timeout if timeout is None else timeout
        port = parsed.port or (443 if parsed.scheme == "https" else 80)
        full_url = f"{parsed.scheme}://{parsed.netloc}{full_path}"
        t0 = time.monotonic()
        conn: Optional[http.client.HTTPConnection] = None
        try:
            if parsed.scheme == "https":
                ctx = ssl.create_default_context()
                conn = http.client.HTTPSConnection(parsed.hostname, port, timeout=eff_timeout, context=ctx)
            else:
                conn = http.client.HTTPConnection(parsed.hostname, port, timeout=eff_timeout)
            conn.request(method.upper(), full_path, body=body_bytes, headers=req_headers)
            resp = conn.getresponse()
            raw_data = resp.read()
            raw_hdrs = list(resp.getheaders())
            hdr_map: Dict[str, str] = {}
            for k, v in raw_hdrs:
                lk = k.lower()
                hdr_map[lk] = f"{hdr_map[lk]}, {v}" if lk in hdr_map else v
            return HttpResponse(
                status=resp.status,
                reason=resp.reason,
                headers=hdr_map,
                raw_headers=raw_hdrs,
                body=raw_data,
                duration_sec=time.monotonic() - t0,
                method=method.upper(),
                url=full_url,
            )
        except (OSError, socket.timeout, http.client.HTTPException) as exc:
            raise ServerUnreachableError(f"{method.upper()} {full_url} failed: {exc}") from exc
        finally:
            if conn is not None:
                try:
                    conn.close()
                except Exception:
                    pass

    def get(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("GET", path, **kw)

    def post(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("POST", path, **kw)

    def put(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("PUT", path, **kw)

    def patch(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("PATCH", path, **kw)

    def delete(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("DELETE", path, **kw)

    def head(self, path: str, **kw: Any) -> HttpResponse:
        return self.request("HEAD", path, **kw)

    def bot_api(
        self,
        token: str,
        method: str,
        params: Optional[Dict[str, Any]] = None,
        *,
        files: Optional[Sequence[Tuple[str, str, bytes, str]]] = None,
        style: str = "split",
        http_method: str = "POST",
        timeout: Optional[float] = None,
    ) -> HttpResponse:
        """Dispatch a Telegram Bot API call via split/compact/header auth style."""
        kw: Dict[str, Any] = {"timeout": timeout}
        if style == "split":
            path = f"/bot/{token}/{method}"
        elif style == "compact":
            path = f"/bot{token}/{method}"
        elif style == "header":
            path = f"/bot/{method}"
            kw["bot_token"] = token
        else:
            raise ValueError(f"Unknown Bot API dispatch style: {style!r}")

        if http_method.upper() == "GET":
            kw["query"] = params
        elif files is not None:
            kw["multipart_fields"] = params or {}
            kw["multipart_files"] = files
        elif params is not None:
            kw["json_body"] = params
        return self.request(http_method, path, **kw)


# ---------------------------------------------------------------------------
# Pure-Stdlib RFC 6455 WebSocket Client
# ---------------------------------------------------------------------------

@dataclasses.dataclass
class WsFrame:
    opcode: int
    payload: bytes
    fin: bool = True
    close_code: Optional[int] = None

    @property
    def text(self) -> str:
        return self.payload.decode("utf-8", errors="replace")

    def json(self) -> Any:
        return json.loads(self.payload.decode("utf-8"))


class StdlibWebSocketClient:
    """RFC 6455 WebSocket client over raw TCP/TLS sockets (zero external packages)."""

    def __init__(
        self,
        url: str,
        *,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 10.0,
        auto_pong: bool = True,
    ) -> None:
        self.url = url
        self.timeout = timeout
        self.auto_pong = auto_pong
        self._buf = bytearray()
        self._closed = False
        self._close_sent = False
        self.last_pong: Optional[bytes] = None
        self.handshake_headers: Dict[str, str] = {}
        self._sock: socket.socket = self._handshake(url, headers or {}, timeout)

    def _handshake(self, url: str, extra_headers: Dict[str, str], timeout: float) -> socket.socket:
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
            if use_tls:
                ctx = ssl.create_default_context()
                sock: socket.socket = ctx.wrap_socket(raw_sock, server_hostname=parsed.hostname)
            else:
                sock = raw_sock
            sock.settimeout(timeout)
        except OSError as exc:
            raise ServerUnreachableError(f"WebSocket TCP/TLS connect to {url} failed: {exc}") from exc

        ws_key = base64.b64encode(os.urandom(16)).decode("ascii")
        host_hdr = parsed.netloc
        req_lines = [
            f"GET {path} HTTP/1.1",
            f"Host: {host_hdr}",
            "Upgrade: websocket",
            "Connection: Upgrade",
            f"Sec-WebSocket-Key: {ws_key}",
            "Sec-WebSocket-Version: 13",
        ]
        for k, v in extra_headers.items():
            req_lines.append(f"{k}: {v}")
        req_bytes = ("\r\n".join(req_lines) + "\r\n\r\n").encode("utf-8")
        sock.sendall(req_bytes)

        raw_resp = bytearray()
        while b"\r\n\r\n" not in raw_resp:
            chunk = sock.recv(4096)
            if not chunk:
                sock.close()
                raise WsHandshakeError(0, {}, bytes(raw_resp))
            raw_resp.extend(chunk)
            if len(raw_resp) > 65536:
                sock.close()
                raise AssertionError("WebSocket handshake header exceeded 64 KiB")

        sep_idx = raw_resp.index(b"\r\n\r\n")
        head_bytes = bytes(raw_resp[:sep_idx])
        remainder = bytes(raw_resp[sep_idx + 4 :])

        lines = head_bytes.decode("latin-1").split("\r\n")
        status_parts = lines[0].split(" ", 2)
        status_code = int(status_parts[1]) if len(status_parts) >= 2 and status_parts[1].isdigit() else 0
        hdrs: Dict[str, str] = {}
        for ln in lines[1:]:
            if ":" in ln:
                k, v = ln.split(":", 1)
                hdrs[k.strip().lower()] = v.strip()

        if status_code != 101:
            body_tail = bytearray(remainder)
            content_len = int(hdrs.get("content-length", "0")) if hdrs.get("content-length", "").isdigit() else 0
            while len(body_tail) < content_len:
                try:
                    more = sock.recv(4096)
                    if not more:
                        break
                    body_tail.extend(more)
                except OSError:
                    break
            sock.close()
            raise WsHandshakeError(status_code, hdrs, bytes(body_tail))

        if hdrs.get("upgrade", "").lower() != "websocket":
            sock.close()
            raise AssertionError(f"Missing Upgrade: websocket header: {hdrs!r}")
        if "upgrade" not in hdrs.get("connection", "").lower():
            sock.close()
            raise AssertionError(f"Missing Connection: Upgrade header: {hdrs!r}")
        expected_accept = base64.b64encode(
            hashlib.sha1((ws_key + WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        actual_accept = hdrs.get("sec-websocket-accept", "")
        if actual_accept != expected_accept:
            sock.close()
            raise AssertionError(
                f"Invalid Sec-WebSocket-Accept: got {actual_accept!r}, expected {expected_accept!r}"
            )

        self.handshake_headers = hdrs
        self._buf.extend(remainder)
        return sock

    def _recv_exact(self, n: int, deadline: float) -> bytes:
        while len(self._buf) < n:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise TimeoutError(f"Timed out waiting for {n} WebSocket bytes (have {len(self._buf)})")
            self._sock.settimeout(rem)
            try:
                chunk = self._sock.recv(max(4096, n - len(self._buf)))
            except socket.timeout as exc:
                raise TimeoutError("Timed out reading WebSocket frame") from exc
            if not chunk:
                self._closed = True
                raise ConnectionError("WebSocket closed by remote peer")
            self._buf.extend(chunk)
        out = bytes(self._buf[:n])
        del self._buf[:n]
        return out

    def send_frame(self, opcode: int, payload: bytes = b"", *, fin: bool = True) -> None:
        if self._closed:
            raise ConnectionError("Cannot send frame on closed WebSocket")
        first_byte = (0x80 if fin else 0x00) | (opcode & 0x0F)
        length = len(payload)
        header = bytearray([first_byte])
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", length))
        mask = os.urandom(4)
        header.extend(mask)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        self._sock.sendall(bytes(header) + masked)

    def send_text(self, text: str) -> None:
        self.send_frame(0x1, text.encode("utf-8"))

    def send_bytes(self, data: bytes) -> None:
        self.send_frame(0x2, data)

    def send_json(self, obj: Any) -> None:
        self.send_text(json.dumps(obj))

    def send_ping(self, payload: bytes = b"") -> None:
        self.send_frame(0x9, payload)

    def send_pong(self, payload: bytes = b"") -> None:
        self.send_frame(0xA, payload)

    def recv_frame(self, timeout: float = 5.0, *, return_pong: bool = False) -> WsFrame:
        deadline = time.monotonic() + timeout
        frag_opcode: Optional[int] = None
        frag_chunks: List[bytes] = []

        while True:
            b0, b1 = self._recv_exact(2, deadline)
            fin = bool(b0 & 0x80)
            rsv = b0 & 0x70
            if rsv != 0:
                raise AssertionError(f"Unexpected non-zero WebSocket RSV bits: 0x{rsv:02x}")
            opcode = b0 & 0x0F
            masked = bool(b1 & 0x80)
            length = b1 & 0x7F
            if length == 126:
                length = struct.unpack("!H", self._recv_exact(2, deadline))[0]
            elif length == 127:
                length = struct.unpack("!Q", self._recv_exact(8, deadline))[0]
            mask_key = self._recv_exact(4, deadline) if masked else b""
            payload = self._recv_exact(length, deadline) if length else b""
            if masked:
                payload = bytes(b ^ mask_key[i & 3] for i, b in enumerate(payload))

            if opcode == 0x9:  # Ping
                if self.auto_pong and not self._closed:
                    self.send_pong(payload)
                continue
            if opcode == 0xA:  # Pong
                self.last_pong = payload
                if return_pong:
                    return WsFrame(opcode=0xA, payload=payload, fin=True)
                continue
            if opcode == 0x8:  # Close
                code = struct.unpack("!H", payload[:2])[0] if len(payload) >= 2 else None
                reason_bytes = payload[2:] if len(payload) >= 2 else b""
                if not self._close_sent and not self._closed:
                    try:
                        self.send_frame(0x8, payload[:2])
                        self._close_sent = True
                    except OSError:
                        pass
                self._closed = True
                return WsFrame(opcode=0x8, payload=reason_bytes, fin=True, close_code=code)

            if opcode in (0x1, 0x2):
                if fin:
                    return WsFrame(opcode=opcode, payload=payload, fin=True)
                frag_opcode = opcode
                frag_chunks = [payload]
            elif opcode == 0x0:
                if frag_opcode is None:
                    raise AssertionError("Received continuation frame without initial fragment")
                frag_chunks.append(payload)
                if fin:
                    return WsFrame(opcode=frag_opcode, payload=b"".join(frag_chunks), fin=True)
            else:
                raise AssertionError(f"Unsupported WebSocket opcode: 0x{opcode:x}")

    def recv_json(self, timeout: float = 5.0) -> Any:
        frame = self.recv_frame(timeout=timeout)
        if frame.opcode == 0x8:
            raise ConnectionError(f"WebSocket closed by server (code={frame.close_code})")
        if frame.opcode != 0x1:
            raise AssertionError(f"Expected text WS frame (0x1), got opcode 0x{frame.opcode:x}")
        return frame.json()

    def recv_json_until(
        self,
        predicate: Callable[[Any], bool],
        timeout: float = 6.0,
    ) -> Tuple[Any, List[Any]]:
        deadline = time.monotonic() + timeout
        seen: List[Any] = []
        while True:
            rem = deadline - time.monotonic()
            if rem <= 0:
                raise AssertionError(
                    f"Timed out waiting for matching WS JSON frame after {timeout}s; saw {len(seen)} frames: {seen[-5:]!r}"
                )
            msg = self.recv_json(timeout=rem)
            seen.append(msg)
            if predicate(msg):
                return (msg, seen)

    def expect_closed(self, timeout: float = 4.0) -> bool:
        """Assert server terminates the WebSocket (Close frame or EOF) within timeout."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            rem = max(0.05, deadline - time.monotonic())
            try:
                frame = self.recv_frame(timeout=rem)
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


# ---------------------------------------------------------------------------
# Ephemeral Loopback Webhook / Mock HTTP Receiver
# ---------------------------------------------------------------------------

class EphemeralWebhookReceiver:
    """Thread-safe ephemeral 127.0.0.1 HTTP server for capturing webhooks and serving test pages."""

    def __init__(
        self,
        *,
        status_sequence: Optional[Sequence[int]] = None,
        html_body: Optional[str] = None,
    ) -> None:
        self._statuses: List[int] = list(status_sequence) if status_sequence else []
        self._html_body = html_body
        self.requests: "queue.Queue[Dict[str, Any]]" = queue.Queue()
        self._server: Optional[http.server.ThreadingHTTPServer] = None
        self._thread: Optional[threading.Thread] = None
        self.port: int = 0

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def start(self) -> "EphemeralWebhookReceiver":
        parent = self

        class _Handler(http.server.BaseHTTPRequestHandler):
            def _handle_all(self, method: str) -> None:
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length) if length > 0 else b""
                hdrs = {k.lower(): v for k, v in self.headers.items()}
                parsed_json = None
                try:
                    if raw:
                        parsed_json = json.loads(raw.decode("utf-8"))
                except Exception:
                    parsed_json = None
                parent.requests.put({
                    "method": method,
                    "path": self.path,
                    "headers": hdrs,
                    "body": raw,
                    "json": parsed_json,
                })
                code = parent._statuses.pop(0) if parent._statuses else 200
                if method == "GET" and parent._html_body is not None:
                    resp_bytes = parent._html_body.encode("utf-8")
                    self.send_response(code)
                    self.send_header("Content-Type", "text/html; charset=utf-8")
                    self.send_header("Content-Length", str(len(resp_bytes)))
                    self.end_headers()
                    self.wfile.write(resp_bytes)
                else:
                    resp_bytes = b'{"ok":true}'
                    self.send_response(code)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(resp_bytes)))
                    self.end_headers()
                    self.wfile.write(resp_bytes)

            def do_GET(self) -> None:
                self._handle_all("GET")

            def do_POST(self) -> None:
                self._handle_all("POST")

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

    def __enter__(self) -> "EphemeralWebhookReceiver":
        return self.start()

    def __exit__(self, *_exc: Any) -> None:
        self.stop()
