"""Opaque-box E2E harness (BlueskyE2EEnv) for Bluesky Rust Rewrite & AI Bots.

100% Python 3.12 standard library. Zero external pip packages.
"""

from __future__ import annotations

import sys

sys.dont_write_bytecode = True

import base64
import collections
import fcntl
import http.client
import json
import os
import platform
import re
import secrets
import shutil
import signal
import socket
import ssl
import subprocess
import tempfile
import threading
import time
import urllib.parse
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Deque, Dict, List, Optional, Sequence, Tuple, Union

from tests.e2e_bluesky.atproto_wire import (
    CarV1,
    WsClient,
    decode_drisl,
    parse_car_v1,
    verify_jwt_claims,
    verify_signed_label,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LIVE_URL = "https://connect.ombhrum.com"
UI_PROBE_SCHEMA_VERSION = 1
UI_PROBE_SUITE_NAME = "bluesky-desktop-ui-v1"

_CARGO_RESULT_RE = re.compile(
    r"test result:\s+(ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored;"
)
_CARGO_TEST_LINE_RE = re.compile(r"^test\s+(\S+)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$")
_RUST_CRASH_RCS = frozenset({101, 132, 134, 135, 136, 139})


class BlueskyConfigError(RuntimeError):
    """Explicit CLI configuration error (causes runner to exit 2)."""


@dataclass
class HttpResponse:
    """Structured HTTP/XRPC/REST/Bot-API response."""

    status: int
    headers: Dict[str, str]
    body: bytes
    json_data: Optional[Any] = None

    def header(self, name: str, default: Optional[str] = None) -> Optional[str]:
        return self.headers.get(name.lower(), default)

    def text(self) -> str:
        return self.body.decode("utf-8", errors="replace")

    def require_json(self) -> Any:
        if self.json_data is None:
            raise AssertionError(
                f"Expected JSON body (HTTP {self.status}), got: {self.text()[:240]!r}"
            )
        return self.json_data


@dataclass
class PdsSession:
    """Live ATProto PDS account session."""

    did: str
    handle: str
    password: str
    access_jwt: str
    refresh_jwt: str
    did_doc: Optional[Dict[str, Any]] = None


@dataclass
class HumanAuth:
    """Legacy /api/v1/auth human user session."""

    user_id: int
    username: str
    token: str
    actor_id: str
    did: Optional[str] = None
    handle: Optional[str] = None


@dataclass
class BotAuth:
    """First-class AI Bot identity credentials."""

    bot_user_id: int
    owner_user_id: int
    actor_id: str
    username: str
    handle: str
    bot_token: str
    did: Optional[str] = None


@dataclass
class CargoTestResult:
    """Parsed anti-vacuous libtest execution summary."""

    package: str
    target: str
    passed_tests: List[str] = field(default_factory=list)
    failed_tests: List[str] = field(default_factory=list)
    ignored_tests: List[str] = field(default_factory=list)
    total_passed: int = 0
    stdout: str = ""


def _allocate_free_tcp_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _cargo_lock_already_held(lock_path: Path) -> bool:
    for var in ("BLUESKY_CARGO_LOCK_HELD", "OPENBOT_CARGO_LOCK_HELD", "CARGO_BUILD_LOCK_HELD"):
        if os.environ.get(var, "").strip().lower() in ("1", "true", "yes"):
            return True
    if lock_path.exists():
        try:
            target_stat = lock_path.stat()
            fd_dir = Path("/proc/self/fd")
            if fd_dir.is_dir():
                for entry in fd_dir.iterdir():
                    try:
                        fd_stat = os.stat(entry)
                        if (fd_stat.st_dev, fd_stat.st_ino) == (
                            target_stat.st_dev,
                            target_stat.st_ino,
                        ):
                            return True
                    except OSError:
                        continue
        except OSError:
            pass
    return False


def _prepare_cargo_env(extra: Optional[Dict[str, str]] = None) -> Dict[str, str]:
    env = dict(os.environ)
    env["CARGO_BUILD_JOBS"] = "2"
    # Never mutate .cargo/config.toml; inject gold linker fallback on Linux x86_64 when mold is absent
    if (
        sys.platform.startswith("linux")
        and platform.machine().lower() in ("x86_64", "amd64")
        and shutil.which("mold") is None
        and shutil.which("ld.gold") is not None
        and not env.get("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS")
    ):
        env["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"] = "-C link-arg=-fuse-ld=gold"
    if extra:
        env.update(extra)
    return env


def _parse_libtest_output(stdout: str, stderr: str) -> Tuple[List[str], List[str], List[str], int, int, int]:
    passed: List[str] = []
    failed: List[str] = []
    ignored: List[str] = []
    for line in stdout.splitlines():
        m = _CARGO_TEST_LINE_RE.match(line.strip())
        if m:
            name, status = m.group(1), m.group(2)
            if status == "ok":
                passed.append(name)
            elif status == "FAILED":
                failed.append(name)
            elif status == "ignored":
                ignored.append(name)
    total_passed = 0
    total_failed = 0
    total_ignored = 0
    matched_summary = False
    for m in _CARGO_RESULT_RE.finditer(stdout):
        matched_summary = True
        total_passed += int(m.group(2))
        total_failed += int(m.group(3))
        total_ignored += int(m.group(4))
    if not matched_summary:
        total_passed = len(passed)
        total_failed = len(failed)
        total_ignored = len(ignored)
    return passed, failed, ignored, total_passed, total_failed, total_ignored


def _extract_bearer(token: Optional[str], auth: Any) -> Optional[str]:
    if token is not None:
        return token
    if auth is None:
        return None
    if isinstance(auth, PdsSession):
        return auth.access_jwt
    if isinstance(auth, HumanAuth):
        return auth.token
    if isinstance(auth, str):
        return auth
    raise TypeError(f"Unsupported auth object: {type(auth).__name__}")


class BlueskyE2EEnv:
    """Opaque-box runtime environment for local & live Bluesky E2E tests."""

    def __init__(
        self,
        *,
        mode: str = "local",
        base_url: Optional[str] = None,
        live_url: str = DEFAULT_LIVE_URL,
        server_bin: Optional[str] = None,
        probe_bin: Optional[str] = None,
        probe_json: Optional[str] = None,
        in_memory_db: bool = True,
        http_timeout: float = 15.0,
        verbose: bool = False,
    ) -> None:
        if mode not in ("local", "live", "all"):
            raise BlueskyConfigError(f"Invalid mode {mode!r}; expected 'local', 'live', or 'all'")
        self.mode = mode
        self.live_url = live_url.rstrip("/")
        self._explicit_base_url = base_url.rstrip("/") if base_url else None
        self._server_bin_arg = server_bin
        self._probe_bin_arg = probe_bin
        self._probe_json_arg = probe_json
        self._in_memory_db = in_memory_db
        self.http_timeout = http_timeout
        self.verbose = verbose

        # Validate explicit binary / probe snapshot paths eagerly so invalid CLI flags exit 2
        if self._server_bin_arg is not None:
            p = Path(self._server_bin_arg)
            if not p.is_file() or not os.access(p, os.X_OK):
                raise BlueskyConfigError(f"Explicit --server-bin is not an executable file: {p}")
        if self._probe_bin_arg is not None:
            p = Path(self._probe_bin_arg)
            if not p.is_file() or not os.access(p, os.X_OK):
                raise BlueskyConfigError(f"Explicit --probe-bin is not an executable file: {p}")
        if self._probe_json_arg is not None:
            p = Path(self._probe_json_arg)
            if not p.is_file():
                raise BlueskyConfigError(f"Explicit --probe-json file not found: {p}")

        self._tmp_ctx = tempfile.TemporaryDirectory(prefix="bluesky_e2e_")
        self.tmp_dir = Path(self._tmp_ctx.name)
        self._admin_password = os.environ.get("BLUESKY_ADMIN_PASSWORD", "e2e-admin-" + secrets.token_hex(6))
        self._server_proc: Optional[subprocess.Popen[bytes]] = None
        self._server_url: Optional[str] = None
        self._server_logs: Deque[str] = collections.deque(maxlen=400)
        self._describe_cache: Optional[Dict[str, Any]] = None
        self._cargo_pkg_cache: Dict[str, CargoTestResult] = {}
        self._cargo_bin_cache: Dict[Tuple[str, str], Path] = {}
        self._cargo_ran = False
        self._ui_probe_cache: Optional[Dict[str, Any]] = None
        self._closed = False
        self._seq = 0

    def __enter__(self) -> "BlueskyE2EEnv":
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        self.close()

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        if self._server_proc is not None:
            proc = self._server_proc
            self._server_proc = None
            try:
                pgid = os.getpgid(proc.pid)
                os.killpg(pgid, signal.SIGTERM)
                proc.wait(timeout=3.0)
            except ProcessLookupError:
                pass
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                except ProcessLookupError:
                    pass
                try:
                    proc.wait(timeout=2.0)
                except subprocess.TimeoutExpired:
                    pass
            except OSError:
                try:
                    proc.terminate()
                    proc.wait(timeout=2.0)
                except Exception:
                    pass
            for pipe in (proc.stdout, proc.stderr):
                if pipe is not None:
                    try:
                        pipe.close()
                    except OSError:
                        pass
        try:
            self._tmp_ctx.cleanup()
        except OSError:
            pass
        if self._cargo_ran:
            subprocess.run(
                [sys.executable, "-B", str(REPO_ROOT / "scripts" / "clean_build_garbage.py")],
                cwd=str(REPO_ROOT),
                capture_output=True,
                check=False,
            )

    def _resolve_server_binary(self) -> Path:
        if self._server_bin_arg:
            return Path(self._server_bin_arg)
        env_bin = os.environ.get("GPUI_TELEGRAM_SERVER_BIN")
        if env_bin:
            p = Path(env_bin)
            if p.is_file() and os.access(p, os.X_OK):
                return p
        for rel in ("target/debug/gpui_telegram_server", "target/release/gpui_telegram_server"):
            cand = REPO_ROOT / rel
            if cand.is_file() and os.access(cand, os.X_OK):
                return cand
        raise RuntimeError(
            "Local gpui_telegram_server binary not found (checked --server-bin, "
            "GPUI_TELEGRAM_SERVER_BIN, target/debug/gpui_telegram_server, "
            "target/release/gpui_telegram_server); build the server or pass --base-url"
        )

    def _drain_stream(self, stream: Any, tag: str) -> None:
        try:
            for raw_line in iter(stream.readline, b""):
                line = raw_line.decode("utf-8", errors="replace").rstrip()
                self._server_logs.append(f"[{tag}] {line}")
        except OSError:
            pass

    def _ensure_local_server(self) -> str:
        if self._server_url is not None:
            if self._server_proc is not None and self._server_proc.poll() is not None:
                tail = "\n".join(list(self._server_logs)[-20:])
                raise RuntimeError(
                    f"Local gpui_telegram_server exited unexpectedly (rc={self._server_proc.returncode}):\n{tail}"
                )
            return self._server_url

        bin_path = self._resolve_server_binary()
        port = _allocate_free_tcp_port()
        media_dir = self.tmp_dir / "media"
        orca_dir = self.tmp_dir / "orca"
        media_dir.mkdir(parents=True, exist_ok=True)
        orca_dir.mkdir(parents=True, exist_ok=True)
        db_url = ":memory:" if self._in_memory_db else f"sqlite:///{self.tmp_dir / 'bluesky_e2e.db'}"

        proc_env = dict(os.environ)
        proc_env.update(
            {
                "HOST": "127.0.0.1",
                "PORT": str(port),
                "DATABASE_URL": db_url,
                "MEDIA_STORAGE_PATH": str(media_dir),
                "ORCA_DATA_DIR": str(orca_dir),
                "GPUI_OFFLINE_TEST": "1",
                "PDS_ADMIN_PASSWORD": self._admin_password,
                "OZONE_ADMIN_PASSWORD": self._admin_password,
                "RUST_LOG": "warn",
                "RUST_BACKTRACE": "1",
                "NO_COLOR": "1",
            }
        )
        proc = subprocess.Popen(
            [str(bin_path)],
            cwd=str(self.tmp_dir),
            env=proc_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        self._server_proc = proc
        if proc.stdout is not None:
            threading.Thread(target=self._drain_stream, args=(proc.stdout, "stdout"), daemon=True).start()
        if proc.stderr is not None:
            threading.Thread(target=self._drain_stream, args=(proc.stderr, "stderr"), daemon=True).start()

        base = f"http://localhost:{port}"
        deadline = time.monotonic() + 20.0
        last_err = ""
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                tail = "\n".join(list(self._server_logs)[-25:])
                raise RuntimeError(
                    f"gpui_telegram_server crashed during startup (rc={proc.returncode}):\n{tail}"
                )
            try:
                resp = self._raw_http("GET", f"{base}/health", timeout=1.5)
                if resp.status == 200:
                    self._server_url = base
                    return base
                last_err = f"HTTP {resp.status}"
            except RuntimeError as exc:
                last_err = str(exc)
            time.sleep(0.15)
        tail = "\n".join(list(self._server_logs)[-25:])
        raise RuntimeError(
            f"gpui_telegram_server did not become healthy at {base}/health ({last_err}):\n{tail}"
        )

    @property
    def base_url(self) -> str:
        if self._explicit_base_url is not None:
            return self._explicit_base_url
        if self.mode == "live":
            return self.live_url
        return self._ensure_local_server()

    @property
    def target_url(self) -> str:
        return self.base_url

    def _next_unique_suffix(self) -> str:
        self._seq += 1
        return f"{int(time.time()) % 100000:05d}{self._seq:02d}{secrets.token_hex(2)}"

    def _raw_http(
        self,
        method: str,
        url: str,
        *,
        body: Optional[bytes] = None,
        headers: Optional[Dict[str, str]] = None,
        timeout: Optional[float] = None,
    ) -> HttpResponse:
        parsed = urllib.parse.urlsplit(url)
        scheme = parsed.scheme.lower()
        if scheme not in ("http", "https"):
            raise RuntimeError(f"Unsupported HTTP URL scheme: {url!r}")
        host = parsed.hostname
        if not host:
            raise RuntimeError(f"Missing host in URL: {url!r}")
        port = parsed.port or (443 if scheme == "https" else 80)
        req_path = parsed.path or "/"
        if parsed.query:
            req_path = f"{req_path}?{parsed.query}"
        eff_timeout = timeout if timeout is not None else self.http_timeout
        conn: Union[http.client.HTTPConnection, http.client.HTTPSConnection]
        if scheme == "https":
            conn = http.client.HTTPSConnection(
                host, port, timeout=eff_timeout, context=ssl.create_default_context()
            )
        else:
            conn = http.client.HTTPConnection(host, port, timeout=eff_timeout)
        req_hdrs = {"User-Agent": "bluesky-e2e-harness/1.0"}
        if headers:
            req_hdrs.update(headers)
        try:
            conn.request(method.upper(), req_path, body=body, headers=req_hdrs)
            resp = conn.getresponse()
            raw = resp.read()
            resp_hdrs = {k.lower(): v for k, v in resp.getheaders()}
            parsed_json: Optional[Any] = None
            if raw:
                ctype = resp_hdrs.get("content-type", "")
                if "json" in ctype or raw[:1] in (b"{", b"["):
                    try:
                        parsed_json = json.loads(raw.decode("utf-8"))
                    except (UnicodeDecodeError, json.JSONDecodeError):
                        parsed_json = None
            return HttpResponse(
                status=resp.status,
                headers=resp_hdrs,
                body=raw,
                json_data=parsed_json,
            )
        except (OSError, http.client.HTTPException) as exc:
            raise RuntimeError(f"HTTP {method} {url} failed: {type(exc).__name__}: {exc}") from exc
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def http_request(
        self,
        method: str,
        path_or_url: str,
        *,
        params: Optional[Dict[str, Any]] = None,
        payload: Optional[Any] = None,
        raw_body: Optional[bytes] = None,
        content_type: Optional[str] = None,
        headers: Optional[Dict[str, str]] = None,
        token: Optional[str] = None,
        basic_auth: Optional[Tuple[str, str]] = None,
        timeout: Optional[float] = None,
    ) -> HttpResponse:
        if path_or_url.startswith(("http://", "https://")):
            url = path_or_url
        else:
            rel = path_or_url if path_or_url.startswith("/") else f"/{path_or_url}"
            url = f"{self.base_url}{rel}"
        if params:
            clean_params = {k: v for k, v in params.items() if v is not None}
            if clean_params:
                qs = urllib.parse.urlencode(clean_params, doseq=True)
                url = f"{url}&{qs}" if "?" in url else f"{url}?{qs}"
        req_hdrs: Dict[str, str] = {}
        if headers:
            req_hdrs.update(headers)
        if token is not None:
            req_hdrs["Authorization"] = f"Bearer {token}"
        elif basic_auth is not None:
            raw_cred = f"{basic_auth[0]}:{basic_auth[1]}".encode("utf-8")
            req_hdrs["Authorization"] = "Basic " + base64.b64encode(raw_cred).decode("ascii")
        body_bytes: Optional[bytes] = raw_body
        if payload is not None:
            body_bytes = json.dumps(payload, separators=(",", ":")).encode("utf-8")
            req_hdrs.setdefault("Content-Type", content_type or "application/json")
        elif body_bytes is not None and content_type:
            req_hdrs.setdefault("Content-Type", content_type)
        return self._raw_http(method, url, body=body_bytes, headers=req_hdrs, timeout=timeout)

    def xrpc_get(
        self,
        nsid: str,
        params: Optional[Dict[str, Any]] = None,
        *,
        token: Optional[str] = None,
        auth: Any = None,
        basic_auth: Optional[Tuple[str, str]] = None,
        headers: Optional[Dict[str, str]] = None,
        expected_status: Optional[int] = None,
    ) -> HttpResponse:
        bearer = _extract_bearer(token, auth)
        resp = self.http_request(
            "GET",
            f"/xrpc/{nsid}",
            params=params,
            token=bearer,
            basic_auth=basic_auth,
            headers=headers,
        )
        if expected_status is not None and resp.status != expected_status:
            raise AssertionError(
                f"GET /xrpc/{nsid} expected HTTP {expected_status}, got {resp.status}: {resp.text()[:240]}"
            )
        return resp

    def xrpc_post(
        self,
        nsid: str,
        payload: Optional[Any] = None,
        *,
        body: Optional[Any] = None,
        raw_body: Optional[bytes] = None,
        content_type: str = "application/json",
        token: Optional[str] = None,
        auth: Any = None,
        basic_auth: Optional[Tuple[str, str]] = None,
        headers: Optional[Dict[str, str]] = None,
        expected_status: Optional[int] = None,
    ) -> HttpResponse:
        bearer = _extract_bearer(token, auth)
        eff_payload = payload if payload is not None else body
        resp = self.http_request(
            "POST",
            f"/xrpc/{nsid}",
            payload=eff_payload,
            raw_body=raw_body,
            content_type=content_type,
            token=bearer,
            basic_auth=basic_auth,
            headers=headers,
        )
        if expected_status is not None and resp.status != expected_status:
            raise AssertionError(
                f"POST /xrpc/{nsid} expected HTTP {expected_status}, got {resp.status}: {resp.text()[:240]}"
            )
        return resp

    def rest_request(
        self,
        method: str,
        path: str,
        *,
        params: Optional[Dict[str, Any]] = None,
        payload: Optional[Any] = None,
        bearer: Optional[str] = None,
        bot_token: Optional[str] = None,
        act_as_actor_id: Optional[str] = None,
        headers: Optional[Dict[str, str]] = None,
    ) -> HttpResponse:
        req_hdrs: Dict[str, str] = dict(headers) if headers else {}
        if bot_token is not None:
            req_hdrs["Authorization"] = f"Bot {bot_token}"
        if act_as_actor_id is not None:
            req_hdrs["X-Community-Actor-Id"] = act_as_actor_id
        return self.http_request(
            method,
            path,
            params=params,
            payload=payload,
            token=bearer if bot_token is None else None,
            headers=req_hdrs,
        )

    def bot_api_call(
        self,
        bot_token: str,
        method: str,
        params: Optional[Dict[str, Any]] = None,
        *,
        route_style: str = "split",
        http_method: str = "POST",
    ) -> HttpResponse:
        if route_style == "split":
            path = f"/bot/{bot_token}/{method}"
        elif route_style == "concat":
            path = f"/bot{bot_token}/{method}"
        else:
            raise ValueError(f"Invalid route_style {route_style!r}; expected 'split' or 'concat'")
        if http_method.upper() == "GET":
            return self.http_request("GET", path, params=params)
        return self.http_request("POST", path, payload=params or {})

    def ws_connect(
        self,
        path_and_query: str,
        *,
        headers: Optional[Dict[str, str]] = None,
        timeout: float = 5.0,
        base_url: Optional[str] = None,
    ) -> WsClient:
        if path_and_query.startswith(("ws://", "wss://")):
            ws_url = path_and_query
        else:
            root = (base_url or self.base_url).rstrip("/")
            if root.startswith("https://"):
                ws_root = "wss://" + root[len("https://") :]
            elif root.startswith("http://"):
                ws_root = "ws://" + root[len("http://") :]
            else:
                raise RuntimeError(f"Cannot derive ws:// URL from base_url {root!r}")
            rel = path_and_query if path_and_query.startswith("/") else f"/{path_and_query}"
            ws_url = f"{ws_root}{rel}"
        return WsClient.connect(ws_url, headers=headers, timeout=timeout)

    # Wire oracle convenience methods
    def verify_car_v1(
        self,
        data: bytes,
        *,
        verify_cids: bool = True,
        strict_cbor: bool = True,
    ) -> CarV1:
        return parse_car_v1(data, verify_cids=verify_cids, strict_cbor=strict_cbor)

    def verify_drisl_cbor(self, data: bytes, *, strict: bool = True) -> Any:
        return decode_drisl(data, strict=strict)

    def verify_jwt(self, token: str, **kwargs: Any) -> Tuple[Dict[str, Any], Dict[str, Any]]:
        return verify_jwt_claims(token, **kwargs)

    def verify_signed_label(self, label: Dict[str, Any], multikey: str) -> bool:
        return verify_signed_label(label, multikey)

    # Artifact & external script helpers
    def check_artifact(self, rel_path: str) -> Path:
        target = (REPO_ROOT / rel_path).resolve()
        if not target.exists():
            raise AssertionError(f"Required workspace artifact missing: {rel_path}")
        return target

    def run_script(
        self,
        cmd: Sequence[str],
        *,
        cwd: Optional[Union[str, Path]] = None,
        env_extra: Optional[Dict[str, str]] = None,
        timeout: int = 60,
    ) -> subprocess.CompletedProcess[str]:
        run_env = dict(os.environ)
        run_env["PYTHONDONTWRITEBYTECODE"] = "1"
        if env_extra:
            run_env.update(env_extra)
        return subprocess.run(
            list(cmd),
            cwd=str(cwd or REPO_ROOT),
            env=run_env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )

    # Anti-vacuous Cargo test runner with lock-deadlock detection & compiled binary caching
    def _with_cargo_lock(self, fn: Any) -> Any:
        lock_file = Path("/tmp") / "cargo_build.lock"
        if _cargo_lock_already_held(lock_file):
            return fn(_prepare_cargo_env())
        with open(lock_file, "a+", encoding="utf-8") as lf:
            fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
            try:
                return fn(_prepare_cargo_env({"BLUESKY_CARGO_LOCK_HELD": "1"}))
            finally:
                fcntl.flock(lf.fileno(), fcntl.LOCK_UN)

    def _compile_test_binary(self, package: str, test_target: str, timeout: int) -> Path:
        key = (package, test_target)
        cached = self._cargo_bin_cache.get(key)
        if cached is not None and cached.is_file():
            return cached
        crate_toml = REPO_ROOT / "crates" / package / "Cargo.toml"
        if not crate_toml.is_file():
            raise AssertionError(f"Crate package manifest missing: crates/{package}/Cargo.toml")
        test_rs = REPO_ROOT / "crates" / package / "tests" / f"{test_target}.rs"
        if not test_rs.is_file():
            raise AssertionError(f"Rust test target missing: crates/{package}/tests/{test_target}.rs")

        def _build(run_env: Dict[str, str]) -> Path:
            self._cargo_ran = True
            proc = subprocess.run(
                [
                    "cargo",
                    "test",
                    "--no-run",
                    "-p",
                    package,
                    "--test",
                    test_target,
                    "--message-format=json",
                ],
                cwd=str(REPO_ROOT),
                env=run_env,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            if proc.returncode != 0:
                raise AssertionError(
                    f"cargo test --no-run failed for {package}::{test_target} (rc={proc.returncode}): "
                    f"{(proc.stderr or proc.stdout)[-600:]}"
                )
            exe_path: Optional[Path] = None
            for line in proc.stdout.splitlines():
                if not line.startswith("{"):
                    continue
                try:
                    msg = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if msg.get("reason") == "compiler-artifact":
                    target = msg.get("target") or {}
                    if target.get("name") == test_target and msg.get("executable"):
                        exe_path = Path(msg["executable"])
            if exe_path is None or not exe_path.is_file():
                raise AssertionError(
                    f"Could not locate compiled test executable for {package}::{test_target}"
                )
            return exe_path

        exe = self._with_cargo_lock(_build)
        self._cargo_bin_cache[key] = exe
        return exe

    def _run_package_full_tests(self, package: str, timeout: int) -> CargoTestResult:
        if package in self._cargo_pkg_cache:
            return self._cargo_pkg_cache[package]
        crate_toml = REPO_ROOT / "crates" / package / "Cargo.toml"
        if not crate_toml.is_file():
            raise AssertionError(f"Crate package manifest missing: crates/{package}/Cargo.toml")

        def _exec(run_env: Dict[str, str]) -> CargoTestResult:
            self._cargo_ran = True
            proc = subprocess.run(
                ["cargo", "test", "-p", package, "--", "--test-threads=2"],
                cwd=str(REPO_ROOT),
                env=run_env,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            combined = proc.stdout + "\n" + proc.stderr
            if proc.returncode in _RUST_CRASH_RCS or "panicked at" in combined:
                raise AssertionError(
                    f"Rust panic/crash running cargo test -p {package} (rc={proc.returncode}): "
                    f"{combined[-600:]}"
                )
            passed, failed, ignored, tot_p, tot_f, tot_i = _parse_libtest_output(
                proc.stdout, proc.stderr
            )
            if proc.returncode != 0 or tot_f > 0 or tot_i > 0:
                raise AssertionError(
                    f"cargo test -p {package} failed (rc={proc.returncode}, "
                    f"passed={tot_p}, failed={tot_f}, ignored={tot_i}): {combined[-600:]}"
                )
            return CargoTestResult(
                package=package,
                target="*",
                passed_tests=passed,
                failed_tests=failed,
                ignored_tests=ignored,
                total_passed=tot_p,
                stdout=proc.stdout,
            )

        res = self._with_cargo_lock(_exec)
        self._cargo_pkg_cache[package] = res
        return res

    def run_cargo_test(
        self,
        package: str,
        test_target: Optional[Union[str, Sequence[str]]] = None,
        test_filter: Optional[str] = None,
        *,
        topic_keywords: Optional[Sequence[str]] = None,
        min_passed: int = 1,
        env_extra: Optional[Dict[str, str]] = None,
        timeout: int = 2400,
    ) -> CargoTestResult:
        """Run Cargo tests anti-vacuously (requires passed >= min_passed >= 1, 0 failed/ignored)."""
        if min_passed < 1:
            raise ValueError("min_passed must be >= 1 to prevent vacuous cargo passes")

        # Mode 1: Package-level keyword matching (Explorer 2 Areas 1-4 progressive tests)
        keywords: Optional[Sequence[str]] = topic_keywords
        if keywords is None and isinstance(test_target, (list, tuple, set)):
            keywords = tuple(test_target)
            test_target = None
        if keywords is not None:
            pkg_res = self._run_package_full_tests(package, timeout=timeout)
            kw_lower = [k.lower() for k in keywords if k]
            matched = [
                name
                for name in pkg_res.passed_tests
                if any(kw in name.lower() for kw in kw_lower)
            ]
            if len(matched) < min_passed:
                raise AssertionError(
                    f"Vacuous cargo topic check in {package} for keywords {tuple(keywords)!r}: "
                    f"matched {len(matched)} < {min_passed} (total passed={pkg_res.total_passed})"
                )
            return CargoTestResult(
                package=package,
                target="*",
                passed_tests=matched,
                failed_tests=[],
                ignored_tests=[],
                total_passed=len(matched),
                stdout=pkg_res.stdout,
            )

        # Mode 2: Explicit integration test target + filter with compiled binary caching (M5/M6)
        if not isinstance(test_target, str) or not test_target:
            raise ValueError("test_target must be a non-empty test binary name or keyword sequence")
        exe_path = self._compile_test_binary(package, test_target, timeout=timeout)
        cmd = [str(exe_path)]
        if test_filter:
            cmd.append(test_filter)
        cmd.extend(["--nocapture", "--test-threads=2"])
        run_env = _prepare_cargo_env(env_extra)
        proc = subprocess.run(
            cmd,
            cwd=str(REPO_ROOT),
            env=run_env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        combined = proc.stdout + "\n" + proc.stderr
        if proc.returncode in _RUST_CRASH_RCS or "panicked at" in combined:
            raise AssertionError(
                f"Rust panic/crash in {package}::{test_target} ({test_filter!r}, rc={proc.returncode}): "
                f"{combined[-600:]}"
            )
        passed, failed, ignored, tot_p, tot_f, tot_i = _parse_libtest_output(
            proc.stdout, proc.stderr
        )
        if proc.returncode != 0 or tot_f > 0 or tot_i > 0:
            raise AssertionError(
                f"{package}::{test_target} ({test_filter!r}) failed (rc={proc.returncode}, "
                f"passed={tot_p}, failed={tot_f}, ignored={tot_i}): {combined[-600:]}"
            )
        if tot_p < min_passed:
            raise AssertionError(
                f"Vacuous cargo test filter {test_filter!r} in {package}::{test_target}: "
                f"passed={tot_p} < {min_passed}"
            )
        return CargoTestResult(
            package=package,
            target=test_target,
            passed_tests=passed,
            failed_tests=failed,
            ignored_tests=ignored,
            total_passed=tot_p,
            stdout=proc.stdout,
        )

    # Desktop UI Probe helpers (M5/M6 bluesky-desktop-ui-v1 JSON telemetry)
    def probe_ui_full(self) -> Dict[str, Any]:
        if self._ui_probe_cache is not None:
            return self._ui_probe_cache
        if self._probe_json_arg is not None:
            data = json.loads(Path(self._probe_json_arg).read_text(encoding="utf-8"))
        else:
            out_json = self.tmp_dir / "bluesky_ui_probe.json"
            if self._probe_bin_arg is not None:
                exe = Path(self._probe_bin_arg)
            else:
                exe = self._compile_test_binary(
                    "gpui_telegram_desktop", "bluesky_desktop_ui_e2e", timeout=240
                )
            run_env = _prepare_cargo_env({"BLUESKY_UI_EMIT_PROBE_JSON": str(out_json)})
            proc = subprocess.run(
                [str(exe), "--exact", "emit_bluesky_ui_probe_json", "--nocapture", "--test-threads=2"],
                cwd=str(REPO_ROOT),
                env=run_env,
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            if proc.returncode != 0 or not out_json.is_file():
                raise AssertionError(
                    f"bluesky_desktop_ui_e2e probe emission failed (rc={proc.returncode}): "
                    f"{(proc.stderr or proc.stdout)[-500:]}"
                )
            data = json.loads(out_json.read_text(encoding="utf-8"))
        if not isinstance(data, dict):
            raise AssertionError("UI probe payload must be a JSON object")
        if data.get("schema_version") != UI_PROBE_SCHEMA_VERSION:
            raise AssertionError(
                f"UI probe schema_version mismatch: {data.get('schema_version')!r}"
            )
        if data.get("suite") != UI_PROBE_SUITE_NAME:
            raise AssertionError(f"UI probe suite mismatch: {data.get('suite')!r}")
        if data.get("panics") != 0:
            raise AssertionError(f"UI probe reported panics={data.get('panics')!r}")
        self._ui_probe_cache = data
        return data

    def probe_ui_section(self, section: str) -> Dict[str, Any]:
        full = self.probe_ui_full()
        sec = full.get(section)
        if not isinstance(sec, dict):
            raise AssertionError(f"UI probe missing section {section!r}")
        return sec

    def probe_ui_scenario(
        self,
        scenario: str,
        section: Optional[str] = None,
    ) -> Dict[str, Any]:
        full = self.probe_ui_full()
        scenarios = full.get("scenarios")
        if not isinstance(scenarios, dict) or not isinstance(scenarios.get(scenario), dict):
            raise AssertionError(f"UI probe missing scenario {scenario!r}")
        sc = scenarios[scenario]
        if section is not None and isinstance(sc.get(section), dict):
            return sc[section]
        return sc

    # Genuine live account/session/bot/DID helpers (zero mocking!)
    def get_server_did_doc(self) -> Dict[str, Any]:
        resp = self.http_request("GET", "/.well-known/did.json")
        if resp.status != 200:
            raise AssertionError(
                f"GET /.well-known/did.json expected 200, got {resp.status}: {resp.text()[:200]}"
            )
        doc = resp.require_json()
        if not isinstance(doc, dict) or not isinstance(doc.get("id"), str):
            raise AssertionError(f"Invalid /.well-known/did.json payload: {doc!r}")
        return doc

    def get_service_did_and_multikey(self, fragment: str) -> Tuple[str, str]:
        doc = self.get_server_did_doc()
        did = doc["id"]
        want_suffix = fragment if fragment.startswith("#") else f"#{fragment}"
        for vm in doc.get("verificationMethod") or []:
            vm_id = vm.get("id", "")
            if vm_id == want_suffix or vm_id.endswith(want_suffix):
                mk = vm.get("publicKeyMultibase")
                if isinstance(mk, str) and mk:
                    return did, mk
        raise AssertionError(f"DID document missing verificationMethod {want_suffix!r}")

    def make_unique_handle(self, prefix: str = "e2e") -> str:
        if self._describe_cache is None:
            resp = self.xrpc_get("com.atproto.server.describeServer", expected_status=200)
            self._describe_cache = resp.require_json()
        domains = self._describe_cache.get("availableUserDomains") or []
        if not domains or not isinstance(domains[0], str):
            raise AssertionError(
                f"describeServer returned empty availableUserDomains: {self._describe_cache!r}"
            )
        domain = domains[0].lstrip(".")
        clean_prefix = re.sub(r"[^a-z0-9]", "", prefix.lower())[:10] or "e2e"
        return f"{clean_prefix}-{self._next_unique_suffix()}.{domain}"

    def create_pds_account(
        self,
        prefix: str = "u",
        *,
        handle: Optional[str] = None,
        password: Optional[str] = None,
        email: Optional[str] = None,
        invite_code: Optional[str] = None,
    ) -> PdsSession:
        eff_handle = handle or self.make_unique_handle(prefix)
        eff_password = password or f"BskyE2E!{secrets.token_hex(6)}"
        eff_email = email or f"{eff_handle.split('.')[0]}@e2e.example.com"
        body: Dict[str, Any] = {
            "handle": eff_handle,
            "email": eff_email,
            "password": eff_password,
        }
        if invite_code is not None:
            body["inviteCode"] = invite_code
        resp = self.xrpc_post("com.atproto.server.createAccount", body, expected_status=200)
        data = resp.require_json()
        did = data.get("did")
        access_jwt = data.get("accessJwt")
        refresh_jwt = data.get("refreshJwt")
        if not (isinstance(did, str) and isinstance(access_jwt, str) and isinstance(refresh_jwt, str)):
            raise AssertionError(f"createAccount missing required fields: {data!r}")
        return PdsSession(
            did=did,
            handle=data.get("handle", eff_handle),
            password=eff_password,
            access_jwt=access_jwt,
            refresh_jwt=refresh_jwt,
            did_doc=data.get("didDoc"),
        )

    def register_legacy_user(
        self,
        prefix: str = "u",
        *,
        password: Optional[str] = None,
    ) -> HumanAuth:
        suffix = self._next_unique_suffix()
        clean_p = re.sub(r"[^a-z0-9_]", "", prefix.lower())[:10] or "u"
        username = f"{clean_p}_{suffix}"
        eff_pw = password or f"E2ePass!{secrets.token_hex(4)}"
        resp = self.rest_request(
            "POST",
            "/api/v1/auth/register",
            payload={
                "username": username,
                "password": eff_pw,
                "first_name": f"User{suffix[:4]}",
                "auto_welcome": False,
            },
        )
        if resp.status not in (200, 201):
            raise AssertionError(
                f"POST /api/v1/auth/register failed ({resp.status}): {resp.text()[:240]}"
            )
        data = resp.require_json()
        uid = int(data["user_id"])
        tok = str(data["token"])
        return HumanAuth(
            user_id=uid,
            username=username,
            token=tok,
            actor_id=f"u:{uid}",
            did=data.get("did"),
            handle=data.get("handle"),
        )

    def create_bot_actor(
        self,
        human: HumanAuth,
        prefix: str = "b",
        *,
        autonomy: str = "manual",
        capabilities: Optional[List[str]] = None,
        actor_kind: str = "bot",
        handle: Optional[str] = None,
    ) -> BotAuth:
        suffix = self._next_unique_suffix()
        clean_p = re.sub(r"[^a-z0-9_]", "", prefix.lower())[:8] or "b"
        eff_handle = handle or f"{clean_p}_{suffix}_bot"
        payload: Dict[str, Any] = {
            "handle": eff_handle,
            "display_name": f"E2E Bot {suffix[:4]}",
            "bio": "Automated Bluesky E2E test bot",
            "bot_autonomy_mode": autonomy,
            "bot_capabilities": capabilities if capabilities is not None else ["chat", "reply"],
            "bot_persona": "Concise helpful AI bot",
            "actor_kind": actor_kind,
        }
        resp = self.rest_request(
            "POST",
            "/api/v1/community/identities/bot",
            payload=payload,
            bearer=human.token,
        )
        if resp.status not in (200, 201):
            raise AssertionError(
                f"POST /api/v1/community/identities/bot failed ({resp.status}): {resp.text()[:240]}"
            )
        data = resp.require_json()
        actor = data.get("actor") or {}
        bot_uid = int(data["bot_user_id"])
        bot_did = actor.get("did") or data.get("did")
        bot_handle = actor.get("handle") or eff_handle
        return BotAuth(
            bot_user_id=bot_uid,
            owner_user_id=human.user_id,
            actor_id=actor.get("actor_id", f"b:{bot_uid}"),
            username=data.get("username", eff_handle),
            handle=bot_handle,
            bot_token=str(data["bot_token"]),
            did=bot_did,
        )

    def create_human_and_bot(
        self,
        prefix: str = "b",
        *,
        autonomy: str = "manual",
        capabilities: Optional[List[str]] = None,
        actor_kind: str = "bot",
    ) -> Tuple[HumanAuth, BotAuth]:
        human = self.register_legacy_user(prefix=f"h{prefix}")
        bot = self.create_bot_actor(
            human,
            prefix=prefix,
            autonomy=autonomy,
            capabilities=capabilities,
            actor_kind=actor_kind,
        )
        return human, bot

    def get_admin_basic_auth(self) -> Tuple[str, str]:
        user = os.environ.get("BLUESKY_ADMIN_USER", "admin")
        return (user, self._admin_password)

    def get_ozone_mod_auth(self) -> Tuple[Optional[str], Optional[Tuple[str, str]]]:
        """Return (bearer_jwt, basic_auth) for Ozone admin/moderator XRPC endpoints."""
        tok = os.environ.get("BLUESKY_OZONE_MOD_JWT")
        if tok:
            return (tok, None)
        return (None, self.get_admin_basic_auth())
