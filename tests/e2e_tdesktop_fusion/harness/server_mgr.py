"""Isolated server process manager, RAII RunContext, and live API actor factories."""

from __future__ import annotations

import collections
import dataclasses
import os
import signal
import socket
import subprocess
import tempfile
import threading
import time
import urllib.parse
import uuid
from pathlib import Path
from typing import Any, Deque, Dict, List, Optional, Sequence, Tuple

from .config import REPO_ROOT
from .http_ws import HttpResponse, ServerUnreachableError, StdlibHttpClient, StdlibWebSocketClient

PANIC_EXIT_CODES = frozenset({101, 132, 134, 135, 136, 139})


@dataclasses.dataclass
class UserSession:
    user_id: int
    username: str
    password: str
    token: str
    session_id: str
    first_name: str = "User"
    account_generation: int = 1


@dataclasses.dataclass
class BotSession:
    bot_user_id: int
    username: str
    display_name: str
    bot_token: str
    owner: UserSession
    companion_chat_id: Optional[int] = None


def allocate_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class ManagedServerProcess:
    """Spawn and cleanly tear down an isolated ephemeral gpui_telegram_server instance."""

    def __init__(
        self,
        bin_path: Path,
        *,
        startup_timeout: float = 20.0,
        extra_env: Optional[Dict[str, str]] = None,
    ) -> None:
        self.bin_path = Path(bin_path).resolve()
        self.startup_timeout = startup_timeout
        self.extra_env = dict(extra_env or {})
        self.port: int = 0
        self.base_url: str = ""
        self.turn_secret: str = ""
        self._tmp: Optional[tempfile.TemporaryDirectory[str]] = None
        self._proc: Optional[subprocess.Popen[str]] = None
        self._stdout_tail: Deque[str] = collections.deque(maxlen=120)
        self._stderr_tail: Deque[str] = collections.deque(maxlen=120)

    def _drain(self, stream: Any, buf: Deque[str]) -> None:
        try:
            for line in iter(stream.readline, ""):
                buf.append(line.rstrip("\n"))
        except Exception:
            pass

    def start(self) -> "ManagedServerProcess":
        if not self.bin_path.is_file() or not os.access(self.bin_path, os.X_OK):
            raise FileNotFoundError(f"--spawn-server binary missing or not executable: {self.bin_path}")
        try:
            self._tmp = tempfile.TemporaryDirectory(prefix="tdesktop_fusion_srv_")
            tmp_root = Path(self._tmp.name)
            db_path = tmp_root / "gpui_telegram.db"
            media_dir = tmp_root / "media"
            media_dir.mkdir(parents=True, exist_ok=True)

            self.port = allocate_free_loopback_port()
            self.base_url = f"http://127.0.0.1:{self.port}"
            self.turn_secret = f"tdf_e2e_turn_{uuid.uuid4().hex}"

            env = dict(os.environ)
            for ambient_key in (
                "STUN_URLS",
                "WEBAUTHN_RP_ID",
                "WEBAUTHN_ORIGIN",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "RATE_LIMIT_RPS",
                "RATE_LIMIT_BURST",
                "MAX_UPLOAD_BYTES",
            ):
                env.pop(ambient_key, None)
            env.update({
                "HOST": "127.0.0.1",
                "PORT": str(self.port),
                "DATABASE_URL": f"sqlite://{db_path}",
                "MEDIA_STORAGE_PATH": str(media_dir),
                "PUBLIC_BASE_URL": self.base_url,
                "TURN_SECRET": self.turn_secret,
                "TURN_URLS": "stun:127.0.0.1:3478,turn:127.0.0.1:3478?transport=udp",
                "STUN_URL": "stun:127.0.0.1:3478",
                "TURN_URL": "turn:127.0.0.1:3478?transport=udp",
                "GPUI_EXPOSE_DEBUG_OTP": "false",
                "GPUI_HIDE_DEBUG_CODE": "1",
                "SSRF_ALLOW_PRIVATE_NETS": "false",
                "GPUI_OFFLINE_TEST": "1",
                "NO_COLOR": "1",
                "RUST_BACKTRACE": "1",
            })
            env.update(self.extra_env)

            self._proc = subprocess.Popen(
                [str(self.bin_path)],
                cwd=str(tmp_root),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                start_new_session=True,
            )
            threading.Thread(target=self._drain, args=(self._proc.stdout, self._stdout_tail), daemon=True).start()
            threading.Thread(target=self._drain, args=(self._proc.stderr, self._stderr_tail), daemon=True).start()

            client = StdlibHttpClient(self.base_url, default_timeout=2.0)
            deadline = time.monotonic() + self.startup_timeout
            last_health = 0
            last_ready = 0
            while time.monotonic() < deadline:
                rc = self._proc.poll()
                if rc is not None:
                    err_tail = "\n".join(list(self._stderr_tail)[-25:])
                    out_tail = "\n".join(list(self._stdout_tail)[-15:])
                    panic_note = " (RUST PANIC/SIGNAL)" if rc in PANIC_EXIT_CODES else ""
                    raise ServerUnreachableError(
                        f"Spawned server exited prematurely with rc={rc}{panic_note}\n"
                        f"STDERR:\n{err_tail}\nSTDOUT:\n{out_tail}"
                    )
                try:
                    r_health = client.get("/health", timeout=1.5)
                    last_health = r_health.status
                    if r_health.status == 200:
                        r_ready = client.get("/ready", timeout=1.5)
                        last_ready = r_ready.status
                        if r_ready.status == 200:
                            return self
                except ServerUnreachableError:
                    pass
                time.sleep(0.15)

            err_tail = "\n".join(list(self._stderr_tail)[-25:])
            raise ServerUnreachableError(
                f"Spawned server failed readiness within {self.startup_timeout}s "
                f"(last /health={last_health}, /ready={last_ready}). STDERR:\n{err_tail}"
            )
        except Exception:
            self.stop()
            raise

    def stop(self) -> None:
        proc = self._proc
        if proc is not None:
            try:
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                    try:
                        proc.wait(timeout=5.0)
                    except subprocess.TimeoutExpired:
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        try:
                            proc.wait(timeout=2.0)
                        except subprocess.TimeoutExpired:
                            pass
            finally:
                for pipe in (proc.stdout, proc.stderr):
                    if pipe is not None:
                        try:
                            pipe.close()
                        except Exception:
                            pass
                self._proc = None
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


def extract_ws_event(frame: Any) -> Tuple[Optional[str], Any]:
    """Unwrap WsServerFrame::Update or PtsPush into (event_type, event_data)."""
    if not isinstance(frame, dict):
        return (None, None)
    ftype = frame.get("type")
    payload = frame.get("payload")
    if ftype == "Update" and isinstance(payload, dict):
        return (payload.get("type"), payload.get("data"))
    if ftype == "PtsPush" and isinstance(payload, dict):
        ev = payload.get("event")
        if isinstance(ev, dict):
            return (ev.get("type"), ev.get("data"))
    return (ftype, payload)


class RunContext:
    """RAII per-test execution context providing isolated temp dir, HTTP/WS clients, and live helpers."""

    def __init__(
        self,
        *,
        repo_root: Path = REPO_ROOT,
        server_url: Optional[str] = None,
        turn_secret: Optional[str] = None,
        spawn_bin: Optional[Path] = None,
        startup_timeout: float = 20.0,
        verbose: bool = False,
    ) -> None:
        self.repo_root: Path = Path(repo_root).resolve()
        self.server_url: Optional[str] = server_url.rstrip("/") if server_url else None
        self.turn_secret: Optional[str] = turn_secret or os.environ.get("TURN_SECRET")
        self.spawn_bin: Optional[Path] = Path(spawn_bin).resolve() if spawn_bin else None
        self.startup_timeout: float = startup_timeout
        self.verbose: bool = verbose
        self.http: StdlibHttpClient = StdlibHttpClient(self.server_url)
        self._tmp_ctx: Optional[tempfile.TemporaryDirectory[str]] = None
        self.temp_dir: Path = self.repo_root
        self._open_sockets: List[StdlibWebSocketClient] = []
        self._ssrf_open_server: Optional[ManagedServerProcess] = None

    def __enter__(self) -> "RunContext":
        self._tmp_ctx = tempfile.TemporaryDirectory(prefix="tdf_e2e_")
        self.temp_dir = Path(self._tmp_ctx.name)
        return self

    def close(self) -> None:
        for ws in self._open_sockets:
            try:
                ws.close()
            except Exception:
                pass
        self._open_sockets.clear()
        if self._ssrf_open_server is not None:
            try:
                self._ssrf_open_server.stop()
            except Exception:
                pass
            self._ssrf_open_server = None
        if self._tmp_ctx is not None:
            try:
                self._tmp_ctx.cleanup()
            except Exception:
                pass
            self._tmp_ctx = None

    def __exit__(self, *_exc: Any) -> None:
        self.close()

    def unique_tag(self, prefix: str = "tdf") -> str:
        return f"{prefix}_{uuid.uuid4().hex[:10]}"

    def require_server_url(self) -> str:
        if not self.server_url:
            raise AssertionError(
                "Live test requires --server-url or --spawn-server (fail-closed, zero mock-pass)"
            )
        return self.server_url

    def get_ssrf_open_server_url(self) -> str:
        """Lazily spawn an isolated server with SSRF_ALLOW_PRIVATE_NETS=true for loopback OG/IV positive tests."""
        if self._ssrf_open_server is not None:
            return self._ssrf_open_server.base_url
        if self.spawn_bin is not None:
            self._ssrf_open_server = ManagedServerProcess(
                self.spawn_bin,
                startup_timeout=self.startup_timeout,
                extra_env={"SSRF_ALLOW_PRIVATE_NETS": "true"},
            ).start()
            return self._ssrf_open_server.base_url
        return self.require_server_url()

    def ws_connect(
        self,
        path: str = "/api/v1/ws",
        *,
        token: Optional[str] = None,
        bot_token: Optional[str] = None,
        query: Optional[Dict[str, Any]] = None,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 10.0,
        auto_pong: bool = True,
    ) -> StdlibWebSocketClient:
        base = self.require_server_url()
        ws_base = base.replace("https://", "wss://", 1).replace("http://", "ws://", 1)
        req_path = path if path.startswith("/") else f"/{path}"
        q_items = [(k, str(v)) for k, v in (query or {}).items() if v is not None]
        if q_items:
            sep = "&" if "?" in req_path else "?"
            req_path = f"{req_path}{sep}{urllib.parse.urlencode(q_items)}"
        hdrs = dict(headers or {})
        if token is not None:
            hdrs["Authorization"] = f"Bearer {token}"
        elif bot_token is not None:
            hdrs["Authorization"] = f"Bot {bot_token}"
        ws = StdlibWebSocketClient(
            f"{ws_base}{req_path}",
            headers=hdrs,
            timeout=timeout,
            auto_pong=auto_pong,
        )
        self._open_sockets.append(ws)
        return ws

    def register_user(
        self,
        prefix: str = "u",
        *,
        password: Optional[str] = None,
        first_name: Optional[str] = None,
        device_name: str = "TdfE2E-Desktop",
    ) -> UserSession:
        uname = f"{prefix}_{uuid.uuid4().hex[:10]}"
        pwd = password or f"Pass!{uuid.uuid4().hex[:12]}"
        fname = first_name or f"Test {prefix}"
        resp = self.http.post(
            "/api/v1/auth/register",
            json_body={
                "username": uname,
                "password": pwd,
                "first_name": fname,
                "device_name": device_name,
                "auto_welcome": False,
            },
        ).assert_status(200, 201, context="register_user")
        data = resp.json()
        assert isinstance(data.get("user_id"), int) and data["user_id"] > 0, f"Bad user_id: {data}"
        assert isinstance(data.get("token"), str) and len(data["token"]) >= 16, f"Bad token: {data}"
        return UserSession(
            user_id=int(data["user_id"]),
            username=str(data.get("username", uname)),
            password=pwd,
            token=str(data["token"]),
            session_id=str(data.get("session_id", "")),
            first_name=str(data.get("first_name", fname)),
            account_generation=int(data.get("account_generation", 1)),
        )

    def login_user(
        self,
        username: str,
        password: str,
        *,
        device_name: str = "TdfE2E-Device2",
    ) -> HttpResponse:
        return self.http.post(
            "/api/v1/auth/login",
            json_body={
                "username": username,
                "password": password,
                "device_name": device_name,
            },
        )

    def create_bot(
        self,
        owner: UserSession,
        prefix: str = "tdf",
        *,
        display_name: Optional[str] = None,
        commands: Optional[List[Dict[str, str]]] = None,
    ) -> BotSession:
        uname = f"{prefix}_{uuid.uuid4().hex[:8]}_bot"
        dname = display_name or f"Bot {prefix}"
        body: Dict[str, Any] = {
            "display_name": dname,
            "username": uname,
            "description": f"E2E bot {uname}",
            "about": "Self-hosted E2E test bot",
        }
        if commands is not None:
            body["commands"] = commands
        resp = self.http.post(
            "/api/v1/bots",
            bearer_token=owner.token,
            json_body=body,
        ).assert_status(200, 201, context="create_bot")
        data = resp.json()
        bot_obj = data.get("bot") or {}
        bot_token = str(data.get("bot_token", ""))
        bot_uid = int(bot_obj.get("bot_user_id") or bot_obj.get("user_id") or 0)
        assert bot_uid > 0 and ":" in bot_token, f"Malformed create_bot response: {data}"
        return BotSession(
            bot_user_id=bot_uid,
            username=str(bot_obj.get("username", uname)),
            display_name=str(bot_obj.get("display_name", dname)),
            bot_token=bot_token,
            owner=owner,
            companion_chat_id=data.get("companion_chat_id"),
        )

    def create_chat(
        self,
        creator: UserSession,
        *,
        chat_type: Any = "group",
        title: Optional[str] = None,
        peer_user_id: Optional[int] = None,
        member_ids: Optional[Sequence[int]] = None,
        is_forum: bool = False,
        username: Optional[str] = None,
        client_nonce: Optional[str] = None,
    ) -> Dict[str, Any]:
        payload: Dict[str, Any] = {"chat_type": chat_type}
        if title is not None:
            payload["title"] = title
        if peer_user_id is not None:
            payload["peer_user_id"] = int(peer_user_id)
        if member_ids is not None:
            payload["member_ids"] = [int(x) for x in member_ids]
        if is_forum:
            payload["is_forum"] = True
        if username is not None:
            payload["username"] = username
        if client_nonce is not None:
            payload["client_nonce"] = client_nonce
        resp = self.http.post(
            "/api/v1/chats",
            bearer_token=creator.token,
            json_body=payload,
        ).assert_status(200, 201, context="create_chat")
        data = resp.json()
        cid = data.get("chat_id") or data.get("id")
        assert isinstance(cid, int) and cid > 0, f"Invalid chat_id in create_chat: {data}"
        data["chat_id"] = cid
        return data

    def send_message(
        self,
        sender: UserSession,
        chat_id: int,
        text: Optional[str] = None,
        **extra: Any,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = dict(extra)
        if text is not None:
            body["text"] = text
        resp = self.http.post(
            f"/api/v1/chats/{chat_id}/messages",
            bearer_token=sender.token,
            json_body=body,
        ).assert_status(200, 201, context="send_message")
        data = resp.json()
        mid = data.get("message_id") or data.get("id")
        assert isinstance(mid, int) and mid > 0, f"Invalid message_id in send_message: {data}"
        data["message_id"] = mid
        return data

    def upload_bytes(
        self,
        user: UserSession,
        data: bytes,
        *,
        filename: str = "sample.bin",
        mime_type: str = "application/octet-stream",
        chat_id: Optional[int] = None,
        is_voice: bool = False,
        is_video_note: bool = False,
    ) -> Dict[str, Any]:
        query: Dict[str, Any] = {"filename": filename, "mime_type": mime_type}
        if chat_id is not None:
            query["chat_id"] = chat_id
        if is_voice:
            query["is_voice"] = "true"
        if is_video_note:
            query["is_video_note"] = "true"
        resp = self.http.post(
            "/api/v1/media/upload",
            bearer_token=user.token,
            query=query,
            multipart_files=[("file", filename, data, mime_type)],
        ).assert_status(200, 201, context="upload_bytes")
        meta = resp.json()
        fid = meta.get("file_id") or meta.get("media_id")
        assert isinstance(fid, str) and len(fid) >= 16, f"Invalid upload file_id: {meta}"
        meta["file_id"] = fid
        return meta
