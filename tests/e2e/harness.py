"""Shared zero-dependency Fabushi E2E test harness (stdlib HTTP/WS + local server & CLI management)."""

from __future__ import annotations

import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

E2E_DIR = Path(__file__).resolve().parent
REPO_ROOT = E2E_DIR.parent.parent
if str(E2E_DIR) not in sys.path:
    sys.path.insert(0, str(E2E_DIR))

from _e2e_http_ws import HttpClient, WsClient  # noqa: E402

CANONICAL_API_PREFIX = "/api/v1/fabushi"
CANONICAL_PREFIX_HEADER = "x-fabushi-canonical-prefix"


def find_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def locate_binary(env_var: str, candidates: list[str]) -> Path | None:
    override = os.environ.get(env_var, "").strip()
    if override:
        p = Path(override)
        if p.is_file():
            return p
    for rel in candidates:
        p = REPO_ROOT / rel
        if p.is_file():
            return p
    return None


@dataclass
class CliResult:
    returncode: int
    stdout: str
    stderr: str


class FabushiE2eHarness:
    """Manages an isolated local `gpui_telegram_server` or attaches to `FABUSHI_E2E_BASE_URL`."""

    def __init__(
        self,
        base_url: str | None = None,
        timeout: float = 20.0,
        startup_timeout: float = 25.0,
    ) -> None:
        env_url = os.environ.get("FABUSHI_E2E_BASE_URL", "").strip()
        self._explicit_base_url = (base_url or env_url).rstrip("/")
        self.timeout = timeout
        self.startup_timeout = startup_timeout
        self._temp_dir: Path | None = None
        self._proc: subprocess.Popen[bytes] | None = None
        self.base_url: str = self._explicit_base_url
        self._http: HttpClient | None = None

    @property
    def http(self) -> HttpClient:
        if self._http is None:
            raise RuntimeError("FabushiE2eHarness is not started; use as a context manager")
        return self._http

    def ws_url(self, path: str = "/ws") -> str:
        base = self.base_url.replace("https://", "wss://").replace("http://", "ws://")
        return f"{base}{path}"

    def connect_ws(self, token: str, path: str = "/ws") -> WsClient:
        return WsClient(self.ws_url(path), headers={"Authorization": f"Bearer {token}"}, timeout=self.timeout)

    def start(self) -> FabushiE2eHarness:
        if self._explicit_base_url:
            self.base_url = self._explicit_base_url
            self._http = HttpClient(self.base_url, timeout=self.timeout)
            self._wait_for_health()
            return self

        server_bin = locate_binary(
            "FABUSHI_SERVER_BIN",
            [
                "target/debug/gpui_telegram_server",
                "target/release/gpui_telegram_server",
                "target/debug/gpui_telegram_server.exe",
                "target/release/gpui_telegram_server.exe",
            ],
        )
        if server_bin is None:
            raise RuntimeError(
                "No live FABUSHI_E2E_BASE_URL configured and no compiled gpui_telegram_server binary found."
            )

        self._temp_dir = Path(tempfile.mkdtemp(prefix="fabushi_e2e_srv_"))
        port = find_free_loopback_port()
        self.base_url = f"http://127.0.0.1:{port}"
        env = os.environ.copy()
        env.update(
            {
                "BIND_ADDR": f"127.0.0.1:{port}",
                "PORT": str(port),
                "FABUSHI_DATA_DIR": str(self._temp_dir / "data"),
                "DATABASE_PATH": str(self._temp_dir / "server.db"),
                "PUBLIC_BASE_URL": self.base_url,
                "RUST_LOG": env.get("RUST_LOG", "warn"),
            }
        )
        kwargs: dict[str, Any] = {
            "cwd": str(REPO_ROOT),
            "env": env,
            "stdout": subprocess.DEVNULL,
            "stderr": subprocess.PIPE,
        }
        if os.name == "posix":
            kwargs["start_new_session"] = True
        self._proc = subprocess.Popen([str(server_bin)], **kwargs)
        self._http = HttpClient(self.base_url, timeout=self.timeout)
        try:
            self._wait_for_health()
        except Exception:
            self.stop()
            raise
        return self

    def _wait_for_health(self) -> None:
        deadline = time.monotonic() + self.startup_timeout
        last_err = ""
        while time.monotonic() < deadline:
            if self._proc is not None and self._proc.poll() is not None:
                stderr = b""
                if self._proc.stderr is not None:
                    stderr = self._proc.stderr.read()
                raise RuntimeError(
                    f"gpui_telegram_server exited early (rc={self._proc.returncode}): "
                    f"{stderr.decode('utf-8', errors='replace')[:600]}"
                )
            try:
                st, _, _ = self.http.request("GET", "/health")
                if st == 200:
                    return
                last_err = f"HTTP {st}"
            except Exception as exc:
                last_err = str(exc)
            time.sleep(0.15)
        raise TimeoutError(f"Server at {self.base_url} did not become healthy: {last_err}")

    def stop(self) -> None:
        proc = self._proc
        self._proc = None
        if proc is not None and proc.poll() is None:
            try:
                if os.name == "posix":
                    os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
                else:
                    proc.terminate()
                proc.wait(timeout=5.0)
            except Exception:
                try:
                    if os.name == "posix":
                        os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                    else:
                        proc.kill()
                    proc.wait(timeout=3.0)
                except Exception:
                    pass
        if self._temp_dir is not None:
            shutil.rmtree(self._temp_dir, ignore_errors=True)
            self._temp_dir = None

    def __enter__(self) -> FabushiE2eHarness:
        return self.start()

    def __exit__(self, *_exc: object) -> None:
        self.stop()

    def register_user(self, prefix: str = "fabushi") -> dict[str, Any]:
        suffix = secrets.token_hex(4)
        username = f"{prefix}_{suffix}"
        payload = {
            "username": username,
            "password": f"Fabushi!{suffix}2026",
            "first_name": prefix.capitalize(),
            "device_name": "fabushi-e2e-harness",
            "auto_welcome": False,
        }
        status, body, _ = self.http.json("POST", "/api/v1/auth/register", payload)
        if status not in (200, 201) or not isinstance(body, dict) or not body.get("token"):
            raise AssertionError(f"register_user failed: HTTP {status} body={body!r}")
        return {
            "user_id": body.get("user_id") or (body.get("user") or {}).get("user_id"),
            "username": username,
            "token": body["token"],
        }

    def run_cli(
        self,
        args: list[str],
        extra_env: dict[str, str] | None = None,
        timeout: float = 20.0,
    ) -> CliResult | None:
        cli_bin = locate_binary(
            "FABUSHI_CLI_BIN",
            [
                "target/debug/fabushi",
                "target/release/fabushi",
                "target/debug/fabushi.exe",
                "target/release/fabushi.exe",
            ],
        )
        if cli_bin is None:
            return None
        tmp_home = Path(tempfile.mkdtemp(prefix="fabushi_e2e_cli_"))
        try:
            env = os.environ.copy()
            env["HOME"] = str(tmp_home)
            env["FABUSHI_DATA_DIR"] = str(tmp_home / ".fabushi")
            if self.base_url:
                env["FABUSHI_SERVER_URL"] = self.base_url
            if extra_env:
                env.update(extra_env)
            cp = subprocess.run(
                [str(cli_bin), *args],
                cwd=str(REPO_ROOT),
                env=env,
                capture_output=True,
                text=True,
                timeout=timeout,
                check=False,
            )
            return CliResult(cp.returncode, cp.stdout, cp.stderr)
        finally:
            shutil.rmtree(tmp_home, ignore_errors=True)


def assert_deprecation_headers(headers: dict[str, str], endpoint: str) -> None:
    if headers.get("deprecation") != "true":
        raise AssertionError(f"Legacy route {endpoint} missing Deprecation: true header: {headers}")
    if headers.get(CANONICAL_PREFIX_HEADER) != CANONICAL_API_PREFIX:
        raise AssertionError(
            f"Legacy route {endpoint} missing {CANONICAL_PREFIX_HEADER}: {CANONICAL_API_PREFIX}: {headers}"
        )


def assert_no_deprecation(headers: dict[str, str], endpoint: str) -> None:
    if headers.get("deprecation") is not None:
        raise AssertionError(f"Canonical route {endpoint} unexpectedly emitted Deprecation header: {headers}")
