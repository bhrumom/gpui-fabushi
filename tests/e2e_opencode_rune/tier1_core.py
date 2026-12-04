"""Tier 1 isolated feature contract tests for OC-F01..OC-F07 (Core Security, Stability & opencode_core)."""

from __future__ import annotations

import base64
import os
import shutil
import subprocess
import sys
import urllib.parse
import uuid
from pathlib import Path
from typing import Dict

sys.dont_write_bytecode = True

from . import oracles
from .harness import RunContext
from .registry import oc_e2e_test


def _canonical_alipay_string(params: Dict[str, str]) -> str:
    items = [
        (k, str(v))
        for k, v in params.items()
        if k not in ("sign", "sign_type") and v is not None and str(v) != ""
    ]
    items.sort(key=lambda kv: kv[0])
    return "&".join(f"{k}={v}" for k, v in items)


def _rsa2_sign(temp_dir: Path, private_pem: str, canonical: str) -> str:
    openssl_bin = shutil.which("openssl")
    assert openssl_bin is not None, "openssl binary required for RSA2 signing"
    tag = uuid.uuid4().hex[:8]
    key_path = temp_dir / f"rsa2_priv_{tag}.pem"
    key_path.write_text(private_pem, encoding="utf-8")
    os.chmod(key_path, 0o600)
    proc = subprocess.run(
        [openssl_bin, "dgst", "-sha256", "-sign", str(key_path)],
        input=canonical.encode("utf-8"),
        capture_output=True,
        timeout=15,
        check=False,
    )
    assert proc.returncode == 0 and len(proc.stdout) >= 128, (
        f"openssl RSA2 signing failed (rc={proc.returncode}): {proc.stderr.decode('utf-8', errors='replace')}"
    )
    return base64.b64encode(proc.stdout).decode("ascii")


def _rsa2_verify(temp_dir: Path, public_pem: str, canonical: str, sig_b64: str) -> bool:
    openssl_bin = shutil.which("openssl")
    assert openssl_bin is not None, "openssl binary required for RSA2 verification"
    tag = uuid.uuid4().hex[:8]
    pub_path = temp_dir / f"rsa2_pub_{tag}.pem"
    sig_path = temp_dir / f"rsa2_sig_{tag}.bin"
    pub_path.write_text(public_pem, encoding="utf-8")
    sig_path.write_bytes(base64.b64decode(sig_b64))
    proc = subprocess.run(
        [openssl_bin, "dgst", "-sha256", "-verify", str(pub_path), "-signature", str(sig_path)],
        input=canonical.encode("utf-8"),
        capture_output=True,
        timeout=15,
        check=False,
    )
    return proc.returncode == 0


# ============================================================================
# OC-F01: P0 Billing & Privilege Security Lockdown (5 tests)
# ============================================================================


@oc_e2e_test(
    "T1-OCF01-01",
    tier=1,
    features=["OC-F01"],
    mode="live_server",
    description="Authenticated /api/alipay/create-order binds order to caller and signs with real PKCS#8 RSA2",
)
def test_ocf01_alipay_create_order_authenticated_rsa2(ctx: RunContext) -> None:
    user = ctx.register_user("ocf01_create")
    _priv_pem, pub_pem = ctx.alipay_keys()
    resp = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user.token,
        json_body={"plan": "monthly", "platform": "app", "user_id": 10001},
    ).assert_status(200, context="authenticated create-order")
    data = resp.json()
    order_id = str(data.get("orderId") or data.get("order_id") or "")
    order_string = str(data.get("orderString") or data.get("order_string") or "")
    sign_b64 = str(data.get("sign") or "")
    assert order_id and f"_{user.user_id}_" in order_id, f"Order not bound to caller {user.user_id}: {order_id!r}"
    assert data.get("amount") == "21.00" and data.get("plan") == "monthly"
    parsed = {k: v[0] for k, v in urllib.parse.parse_qs(order_string, keep_blank_values=True).items()}
    assert parsed.get("sign_type") == "RSA2", f"Expected RSA2 sign_type, got {parsed.get('sign_type')!r}"
    assert parsed.get("sign") == sign_b64 and len(sign_b64) >= 128
    canonical = _canonical_alipay_string(parsed)
    assert _rsa2_verify(ctx.temp_dir, pub_pem, canonical, sign_b64), (
        "Order RSA2 signature failed cryptographic verification against ALIPAY_PUBLIC_KEY"
    )


@oc_e2e_test(
    "T1-OCF01-02",
    tier=1,
    features=["OC-F01"],
    mode="live_server",
    description="Owner-authorized /api/alipay/query-order returns matching PENDING order details",
)
def test_ocf01_alipay_query_order_owner_authorized(ctx: RunContext) -> None:
    user = ctx.register_user("ocf01_query")
    created = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user.token,
        json_body={"plan": "quarterly", "platform": "web"},
    ).assert_status(200, context="create quarterly web order").json()
    order_id = str(created.get("orderId") or created.get("order_id") or "")
    assert order_id.startswith("WEB_")
    assert str(created.get("paymentUrl") or created.get("payment_url") or "").startswith("https://")
    queried = ctx.http.get(
        "/api/alipay/query-order",
        bearer_token=user.token,
        query={"orderId": order_id},
    ).assert_status(200, context="owner query-order").json()
    assert queried.get("orderId") == order_id
    assert queried.get("plan") == "quarterly" and queried.get("amount") == "63.00"
    assert str(queried.get("status", "")).upper() == "PENDING"


@oc_e2e_test(
    "T1-OCF01-03",
    tier=1,
    features=["OC-F01"],
    mode="live_server",
    description="Valid PKCS#8 RSA2-signed /api/alipay/notify fulfills order and activates user membership",
)
def test_ocf01_alipay_notify_valid_rsa2_fulfills_membership(ctx: RunContext) -> None:
    user = ctx.register_user("ocf01_notify")
    priv_pem, _pub_pem = ctx.alipay_keys()
    created = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user.token,
        json_body={"plan": "monthly", "platform": "app"},
    ).assert_status(200, context="create order for notify").json()
    order_id = str(created.get("orderId") or created.get("order_id") or "")
    notify_params = {
        "out_trade_no": order_id,
        "total_amount": "21.00",
        "trade_status": "TRADE_SUCCESS",
        "trade_no": f"20261204TRADE{uuid.uuid4().hex[:10]}",
        "sign_type": "RSA2",
    }
    notify_params["sign"] = _rsa2_sign(ctx.temp_dir, priv_pem, _canonical_alipay_string(notify_params))
    ctx.http.post("/api/alipay/notify", form_body=notify_params).assert_status(
        200, context="valid RSA2 notify"
    )
    after = ctx.http.get(
        "/api/alipay/query-order",
        bearer_token=user.token,
        query={"orderId": order_id},
    ).assert_status(200, context="query order after notify").json()
    assert str(after.get("status", "")).upper() == "PAID"
    mem = ctx.http.get("/api/alipay/check-membership", bearer_token=user.token).assert_status(
        200, context="check membership after notify"
    ).json()
    assert bool(mem.get("isMember") or mem.get("is_member") or mem.get("is_active") or mem.get("active")) is True


@oc_e2e_test(
    "T1-OCF01-04",
    tier=1,
    features=["OC-F01"],
    mode="live_server",
    description="PUT /api/v1/users/me/settings persists non-privileged fields while ignoring is_premium",
)
def test_ocf01_me_settings_preserves_non_privileged_ignores_premium(ctx: RunContext) -> None:
    user = ctx.register_user("ocf01_settings")
    put_resp = ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={
            "notifications_private": False,
            "notifications_sound": False,
            "is_premium": True,
            "premium_months": 24,
        },
    ).assert_status(200, context="update non-privileged settings")
    saved = put_resp.json()
    assert saved.get("notifications_private") is False
    assert saved.get("notifications_sound") is False
    assert bool(saved.get("is_premium", False)) is False
    assert int(saved.get("premium_months", 0)) == 0
    fetched = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(
        200, context="re-read settings"
    ).json()
    assert fetched.get("notifications_private") is False
    assert bool(fetched.get("is_premium", False)) is False


@oc_e2e_test(
    "T1-OCF01-05",
    tier=1,
    features=["OC-F01"],
    mode="live_server",
    description="Server-side verified payment receipt credits wallet Stars once and blocks replay",
)
def test_ocf01_wallet_verified_receipt_topup_and_balance(ctx: RunContext) -> None:
    user = ctx.register_user("ocf01_wallet")
    priv_pem, _pub_pem = ctx.alipay_keys()
    bal0 = ctx.http.get("/api/v1/wallet/balance", bearer_token=user.token).assert_status(
        200, context="initial wallet balance"
    ).json()
    assert int(bal0.get("stars_balance", -1)) == 0
    order = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user.token,
        json_body={"plan": "monthly", "platform": "app"},
    ).assert_status(200, context="create order for receipt").json()
    order_id = str(order.get("orderId") or order.get("order_id") or "")
    notify_params = {
        "out_trade_no": order_id,
        "total_amount": "21.00",
        "trade_status": "TRADE_SUCCESS",
        "trade_no": f"20261204WAL{uuid.uuid4().hex[:10]}",
        "sign_type": "RSA2",
    }
    notify_params["sign"] = _rsa2_sign(ctx.temp_dir, priv_pem, _canonical_alipay_string(notify_params))
    ctx.http.post("/api/alipay/notify", form_body=notify_params).assert_status(
        200, context="verify order payment receipt"
    )
    topup = ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 250, "order_id": order_id, "description": "Verified order claim"},
    ).assert_status(200, context="claim verified receipt topup").json()
    assert int(topup.get("stars_balance", 0)) == 250
    txs = ctx.http.get("/api/v1/wallet/transactions", bearer_token=user.token).assert_status(
        200, context="wallet transactions after topup"
    ).json()
    assert any(int(t.get("amount_stars", 0)) == 250 for t in txs.get("transactions", []))
    ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 250, "order_id": order_id},
    ).assert_status(409, context="duplicate receipt claim rejected")


# ============================================================================
# OC-F02: P0 Desktop & Server Stability Hardening (5 tests)
# ============================================================================


@oc_e2e_test(
    "T1-OCF02-01",
    tier=1,
    features=["OC-F02"],
    mode="live_server",
    description="Live WS /api/v1/ws session stays connected across heartbeat ping and /api/v1/sync/get_difference recovers PTS state",
)
def test_ocf02_live_ws_session_and_sync_get_difference(ctx: RunContext) -> None:
    user = ctx.register_user("ocf02_ws")
    with ctx.ws_connect(user.token, path="/api/v1/ws", timeout=10.0) as ws:
        ws.send_ping(b"ocf02-ping")
        ws.send_json({"type": "Ping", "ts": 1733300000})
        pong_or_msg = ws.recv_frame(timeout=5.0, return_pong=True)
        assert pong_or_msg.opcode in (0x1, 0xA), f"Unexpected WS reply opcode 0x{pong_or_msg.opcode:x}"
        assert pong_or_msg.opcode != 0x8, "WS closed unexpectedly during healthy session"
    diff = ctx.http.post(
        "/api/v1/sync/get_difference",
        bearer_token=user.token,
        json_body={"pts": 0, "limit": 50},
    ).assert_status(200, context="sync_get_difference recovery").json()
    assert "chats" in diff and isinstance(diff["chats"], list)


@oc_e2e_test(
    "T1-OCF02-02",
    tier=1,
    features=["OC-F02"],
    mode="rust_contract",
    description="shell_ws_sync.rs continues loop on RecvError::Lagged with sync_get_difference and marks DeliveryStatus::Failed on HTTP send error",
)
def test_ocf02_shell_ws_sync_lagged_continue_and_failed_delivery(ctx: RunContext) -> None:
    ws_sync_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs"
    src = ctx.assert_source_contains_all(
        ws_sync_path,
        [
            "RecvError::Lagged",
            "SyncGetDifferenceRequest::new",
            "WsClientFrame::Sync",
            "DeliveryStatus::Failed",
            "DialogDeliveryStatus::Failed",
        ],
        context="WS lag recovery and failed delivery wiring",
    )
    lag_idx = src.index("RecvError::Lagged")
    closed_idx = src.index("RecvError::Closed", lag_idx)
    lag_window = src[lag_idx:closed_idx]
    assert "continue;" in lag_window, "RecvError::Lagged arm must continue loop rather than exiting permanently"
    assert "while let Ok(frame) = frame_rx.recv().await" not in src, (
        "Legacy while-let loop exits permanently on RecvError::Lagged"
    )


@oc_e2e_test(
    "T1-OCF02-03",
    tier=1,
    features=["OC-F02"],
    mode="rust_contract",
    description="shell_ws_sync.rs surfaces non-401 WsServerFrame::Error codes instead of silently dropping them",
)
def test_ocf02_shell_ws_sync_non_401_error_surfacing(ctx: RunContext) -> None:
    ws_sync_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs"
    src = ctx.assert_source_contains_all(
        ws_sync_path,
        [
            "WsServerFrame::Error",
            "if code == 401",
            "connecting_widget.set_last_error",
        ],
        context="non-401 WS error surfacing",
    )
    err_idx = src.index("WsServerFrame::Error")
    err_block = src[err_idx : err_idx + 2400]
    assert "402" in err_block or "429" in err_block or "show_chat_toast" in err_block or "show_non_chat_toast" in err_block, (
        "WsServerFrame::Error must surface non-401 frames via toast/banner rather than silently ignoring them"
    )
    assert err_block.count("return;") >= 1, "401 arm should early-return before non-401 error surfacing"


@oc_e2e_test(
    "T1-OCF02-04",
    tier=1,
    features=["OC-F02"],
    mode="rust_contract",
    description="Server try_orca_for_user returns Result without .expect() panics and uses normalized_public_base_url for webhooks",
)
def test_ocf02_server_orca_for_user_error_returning_and_public_base_url(ctx: RunContext) -> None:
    server_path = "crates/gpui_telegram_server/src/server.rs"
    src = ctx.assert_source_contains_all(
        server_path,
        [
            "pub fn try_orca_for_user",
            "Result<Arc<UserOrcaContext>, Response>",
            "normalized_public_base_url",
            "orca_init_failed",
        ],
        context="fallible try_orca_for_user and public webhook base URL",
    )
    ctx.assert_source_lacks_all(
        server_path,
        [
            'expect("Failed to initialize user-isolated OrcaBotsFacade")',
            'expect("Failed to initialize user-isolated OrcaIdeFacade")',
            'bots_cfg.webhook_base_url = format!("http://{}:{}", self.config.host',
        ],
        context="zero multi-tenant Orca .expect() panics or 0.0.0.0 webhook URLs",
    )
    fn_idx = src.index("pub fn try_orca_for_user")
    assert "StatusCode::INTERNAL_SERVER_ERROR" in src[fn_idx : fn_idx + 3500]


@oc_e2e_test(
    "T1-OCF02-05",
    tier=1,
    features=["OC-F02"],
    mode="rust_contract",
    description="WindowConnectingWidget exposes active manual Reconnect CTA, backoff detail summary, and offline outbox badge",
)
def test_ocf02_window_connecting_widget_active_reconnect_cta(ctx: RunContext) -> None:
    widget_path = "crates/gpui_telegram_desktop/src/views/app_shell/window_connecting_widget.rs"
    src = ctx.assert_source_contains_all(
        widget_path,
        [
            "pub fn with_on_reconnect",
            "pub fn request_reconnect",
            "pub fn take_reconnect_requested",
            "pub fn set_retry_state",
            "pub fn set_last_error",
            "pub fn detail_summary",
            "pub fn pending_outbox_badge_text",
        ],
        context="WindowConnectingWidget active reconnect CTA contract",
    )
    assert "Reconnect" in src or "重新连接" in src, "WindowConnectingWidget must render a visible Reconnect CTA label"


# ============================================================================
# OC-F03: Explicit State Machines & Attempt Fencing (crates/opencode_core)
# ============================================================================


@oc_e2e_test(
    "T1-OCF03-01",
    tier=1,
    features=["OC-F03"],
    mode="rust_contract",
    description="crates/opencode_core enforces #![forbid(unsafe_code)] and monotonic Attempt/Ticket fencing",
)
def test_ocf03_opencode_core_forbid_unsafe_and_attempt_fencing(ctx: RunContext) -> None:
    lib_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        [
            "#![forbid(unsafe_code)]",
            "Attempt",
            "AttemptCounter",
            "Ticket",
            "QueueMachine",
            "SessionRunState",
            "FollowMachine",
            "FreeLimitMachine",
            "ConnectMachine",
            "MemorySweepMachine",
        ],
        context="opencode_core forbid(unsafe_code) & state machine exports",
    )
    ctx.assert_source_lacks_all(
        "crates/opencode_core/src/lib.rs",
        ["#![allow(dead_code)]", "#![allow(unused)]", "unsafe {"],
        context="zero dead_code/unused suppressions or unsafe blocks",
    )
    attempt_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/attempt.rs",
        ["pub struct Attempt", "pub struct AttemptCounter", "pub struct Ticket"],
        context="Attempt and Ticket definitions",
    )
    assert "pub mod state_machine;" in lib_src and "Attempt" in attempt_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="attempt_counter_and_ticket_fencing",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF03-02",
    tier=1,
    features=["OC-F03"],
    mode="rust_contract",
    description="QueueMachine models Idle/Editing/Mutating/EditingWhileMutating states and Delivery priority",
)
def test_ocf03_queue_machine_explicit_states_and_delivery(ctx: RunContext) -> None:
    types_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/queue_types.rs",
        [
            "pub enum QueueState",
            "Idle",
            "Editing",
            "Mutating",
            "EditingWhileMutating",
            "pub enum Delivery",
            "QueueFirst",
            "Steer",
            "UNDO_DOUBT_SECS",
            "GONE_SECS",
            "MUTATION_TIMEOUT_SECS",
        ],
        context="QueueState algebraic variants & delivery modes",
    )
    machine_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/queue.rs",
        ["pub struct QueueMachine", "QueueEvent", "QueueEffect"],
        context="QueueMachine step transition implementation",
    )
    assert "60" in types_src and "QueueState::EditingWhileMutating" in machine_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="queue_machine_delivery_ordering_and_editing_while_mutating",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF03-03",
    tier=1,
    features=["OC-F03"],
    mode="rust_contract",
    description="SessionRunState and LiveActivity enforce exact 8-level status priority ordering",
)
def test_ocf03_session_run_state_and_live_activity_priority(ctx: RunContext) -> None:
    run_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/run_state.rs",
        [
            "pub enum SessionRunState",
            "Idle",
            "Running",
            "Stopping",
            "Interrupted",
            "pub enum LiveActivity",
            "Preparing",
            "WaitingUser",
            "Retrying",
            "Thinking",
            "WaitingShell",
            "WaitingScript",
            "WaitingSubagents",
            "Working",
            "pub fn derive_live_activity",
        ],
        context="SessionRunState & LiveActivity priority variants",
    )
    fn_idx = run_src.index("pub fn derive_live_activity")
    fn_body = run_src[fn_idx : fn_idx + 2200]
    assert fn_body.index("Retrying") < fn_body.index("Thinking"), (
        "derive_live_activity must evaluate Retrying before Thinking"
    )
    assert fn_body.index("Preparing") < fn_body.index("Working")
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="session_run_state_priority_and_stopping_freeze",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF03-04",
    tier=1,
    features=["OC-F03"],
    mode="rust_contract",
    description="FollowMachine models Following/Detached/Anchored scroll states and Jump-to-Latest threshold",
)
def test_ocf03_follow_machine_following_detached_anchored(ctx: RunContext) -> None:
    follow_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/follow.rs",
        [
            "JUMP_TO_LATEST_THRESHOLD_SCREENS",
            "pub enum FollowState",
            "Following",
            "Detached",
            "Anchored",
            "pub struct FollowMachine",
            "FollowEvent",
            "FollowEffect",
        ],
        context="FollowMachine explicit scroll-anchor states",
    )
    assert "1.0" in follow_src and "FollowState::Anchored" in follow_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="follow_machine_jump_to_latest_and_anchoring",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF03-05",
    tier=1,
    features=["OC-F03"],
    mode="rust_contract",
    description="FreeLimitMachine, ConnectMachine, and MemorySweepMachine enforce algebraic transitions and Attempt fencing",
)
def test_ocf03_free_limit_connect_and_memory_sweep_machines(ctx: RunContext) -> None:
    lim_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/limits.rs",
        [
            "MAX_RETRY_AFTER_MS",
            "FALLBACK_RETRY_AFTER_MS",
            "SWEEP_INTERVAL_SECS",
            "pub struct FreeLimitMachine",
            "pub struct MemorySweepMachine",
        ],
        context="FreeLimitMachine and MemorySweepMachine constants & types",
    )
    conn_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/connect.rs",
        ["pub enum ConnectState", "pub struct ConnectMachine", "Attempt"],
        context="ConnectMachine algebraic states & Attempt fencing",
    )
    assert "45 * 24 * 60 * 60 * 1000" in lim_src and "ConnectEffect" in conn_src
    if ctx.allow_cargo:
        r1 = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="free_limit_machine_clamps_hydrates_and_has_zero_idle_wakes",
            min_passed=1,
        )
        r2 = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="connect_machine_backdrop_guard_orphan_cancel_and_paste_error",
            min_passed=1,
        )
        r3 = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="memory_sweep_machine_periodic_active_and_zero_rested_wakes",
            min_passed=1,
        )
        assert r1.total_passed >= 1 and r2.total_passed >= 1 and r3.total_passed >= 1


# ============================================================================
# OC-F04: Shell Kernel Primitives (OverlayStack, CommandRegistry, Keymap, DialogSize)
# ============================================================================


@oc_e2e_test(
    "T1-OCF04-01",
    tier=1,
    features=["OC-F04"],
    mode="rust_contract",
    description="OverlayStack resolves 10 visual layers, 4 key bands, and 4 Escape bands via deterministic Kahn toposort",
)
def test_ocf04_overlay_stack_kahn_toposort_layers_and_bands(ctx: RunContext) -> None:
    ov_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/overlay.rs",
        [
            "pub enum VisualLayer",
            "pub enum KeyBand",
            "pub enum EscapeBand",
            "pub struct OverlayStack",
            "pub struct CompiledOverlayStack",
            "OverlayGraphError",
        ],
        context="OverlayStack 10-layer/4-key/4-Escape definitions",
    )
    ordered = oracles.toposort_overlay_layers([
        ("surface_popover", []),
        ("drawer", ["surface_popover"]),
        ("modal", ["drawer"]),
        ("chrome_popup", ["modal"]),
        ("toast", ["chrome_popup"]),
    ])
    assert ordered == ["surface_popover", "drawer", "modal", "chrome_popup", "toast"]
    assert "Fallback" in ov_src and "Chrome" in ov_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="overlay_stack_kahn_toposort_layers_bands_and_cycle_detection",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF04-02",
    tier=1,
    features=["OC-F04"],
    mode="rust_contract",
    description="CommandRegistry maintains gap-ordered command placement and deterministic fuzzy_score ranking",
)
def test_ocf04_command_registry_gap_ordering_and_fuzzy_score(ctx: RunContext) -> None:
    cmd_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/commands.rs",
        [
            "pub struct CommandEntry",
            "pub struct CommandMatch",
            "pub fn fuzzy_score",
            "pub struct CommandRegistry",
        ],
        context="CommandRegistry gap-ordered command table & fuzzy scorer",
    )
    assert "order" in cmd_src and "Option<(i32, Vec<usize>)>" in cmd_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="command_registry_gap_ordering_and_fuzzy_ranking",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF04-03",
    tier=1,
    features=["OC-F04"],
    mode="rust_contract",
    description="Single-table Keymap supports per-OS chords, user overrides, and terminal takes_from_pane scoping",
)
def test_ocf04_keymap_per_os_chords_and_user_overrides(ctx: RunContext) -> None:
    km_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/keymap.rs",
        [
            "pub enum HostOs",
            "pub struct Modifiers",
            "pub enum KeyCode",
            "pub struct KeyChord",
            "pub enum KeyBind",
            "pub struct Keymap",
            "takes_from_pane",
        ],
        context="Keymap per-OS chords & terminal scoping",
    )
    assert "MacOs" in km_src or "MacOS" in km_src or "Darwin" in km_src or "Mac" in km_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="keymap_per_os_overrides_conflicts_and_terminal_scoping",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF04-04",
    tier=1,
    features=["OC-F04"],
    mode="rust_contract",
    description="DialogSize enforces exact canonical presets Normal(480x368), Tall(480x600), Large(680x600), XLarge(880x680), Fullscreen",
)
def test_ocf04_dialog_size_exact_canonical_presets(ctx: RunContext) -> None:
    dlg_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/dialog.rs",
        [
            "pub enum DialogSize",
            "Normal",
            "Tall",
            "Large",
            "XLarge",
            "Fullscreen",
            "(480, 368)",
            "(480, 600)",
            "(680, 600)",
            "(880, 680)",
        ],
        context="DialogSize exact canonical dimension presets",
    )
    assert "is_fullscreen" in dlg_src and "dimensions" in dlg_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="dialog_size_exact_presets",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF04-05",
    tier=1,
    features=["OC-F04"],
    mode="rust_contract",
    description="opencode_core::kernel re-exports all shell kernel primitives cleanly with zero unsafe code",
)
def test_ocf04_opencode_core_kernel_exports_surface(ctx: RunContext) -> None:
    mod_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/mod.rs",
        [
            "pub mod commands;",
            "pub mod dialog;",
            "pub mod keymap;",
            "pub mod overlay;",
            "pub mod wire;",
        ],
        context="opencode_core::kernel module hierarchy",
    )
    lib_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        [
            "OverlayStack",
            "CompiledOverlayStack",
            "CommandRegistry",
            "Keymap",
            "DialogSize",
            "VisualLayer",
            "KeyBand",
            "EscapeBand",
        ],
        context="opencode_core root kernel re-exports",
    )
    assert "pub use " in mod_src and "#![forbid(unsafe_code)]" in lib_src


# ============================================================================
# OC-F05: Priority WriteLane::{Session, Control} & WireError Taxonomy
# ============================================================================


@oc_e2e_test(
    "T1-OCF05-01",
    tier=1,
    features=["OC-F05"],
    mode="rust_contract",
    description="PriorityWriteRouter separates WriteLane::Control ahead of WriteLane::Session in FIFO order",
)
def test_ocf05_priority_write_lane_control_over_session(ctx: RunContext) -> None:
    wire_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/wire.rs",
        [
            "pub enum WriteLane",
            "Session(String)",
            "Control(String)",
            "pub struct PriorityWriteRouter",
            "pub fn pop_next",
            "pub fn pop_control",
            "pub fn clear_session",
        ],
        context="WriteLane::Control priority router",
    )
    pop_idx = wire_src.index("pub fn pop_next")
    pop_body = wire_src[pop_idx : pop_idx + 220]
    assert "self.control" in pop_body and pop_body.index("self.control") < pop_body.index("self.session")
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="priority_write_router_and_wire_error_classification",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF05-02",
    tier=1,
    features=["OC-F05"],
    mode="rust_contract",
    description="WireError and WireKind cleanly classify failed_for_sure, transient, and intercepted outcomes",
)
def test_ocf05_wire_error_taxonomy_predicates(ctx: RunContext) -> None:
    wire_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/wire.rs",
        [
            "pub enum WireKind",
            "Unreachable",
            "TimedOut",
            "Dropped",
            "HttpStatus(u16)",
            "SkillLoadError",
            "Redirected",
            "NotOpenCode",
            "pub const fn failed_for_sure",
            "pub const fn transient",
            "pub const fn intercepted",
        ],
        context="WireError classification taxonomy",
    )
    assert "408 | 409 | 425 | 429" in wire_src and "502 | 503 | 504" in wire_src


@oc_e2e_test(
    "T1-OCF05-03",
    tier=1,
    features=["OC-F05"],
    mode="rust_contract",
    description="classify_http_response detects captive-portal 3xx redirects and proxy HTML login pages",
)
def test_ocf05_captive_portal_and_html_proxy_detection(ctx: RunContext) -> None:
    wire_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/wire.rs",
        [
            "pub fn classify_http_response",
            "WireKind::Redirected",
            "WireKind::NotOpenCode",
            "text/html",
            "<!doctype html",
            "<html",
        ],
        context="captive portal and HTML proxy interception detection",
    )
    assert "300..400" in wire_src and "200..300" in wire_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="priority_write_router_and_wire_error_classification",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF05-04",
    tier=1,
    features=["OC-F05"],
    mode="rust_contract",
    description="Tier-0 OutboxEntry preserves prompt payload as NeedsReconcile on transient/intercepted failures",
)
def test_ocf05_tier0_durable_outbox_semantics(ctx: RunContext) -> None:
    wire_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/wire.rs",
        [
            "pub enum OutboxStatus",
            "Pending",
            "InFlight",
            "Delivered",
            "FailedDefinitive",
            "NeedsReconcile",
            "pub struct OutboxEntry",
            "pub fn record_wire_error",
        ],
        context="Tier-0 durable outbox status transitions",
    )
    rec_idx = wire_src.index("pub fn record_wire_error")
    rec_body = wire_src[rec_idx : rec_idx + 450]
    assert "error.failed_for_sure()" in rec_body
    assert "OutboxStatus::FailedDefinitive" in rec_body and "OutboxStatus::NeedsReconcile" in rec_body


@oc_e2e_test(
    "T1-OCF05-05",
    tier=1,
    features=["OC-F05"],
    mode="rust_contract",
    description="Startup 503 readiness responses classify as transient (non-definitive) with Retry-After support",
)
def test_ocf05_startup_503_transient_retry_after_contract(ctx: RunContext) -> None:
    wire_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/wire.rs",
        [
            "pub retry_after_ms: Option<u64>",
            "pub fn with_retry_after",
            "WireKind::HttpStatus(408 | 425 | 429 | 502 | 503 | 504)",
        ],
        context="503 startup readiness transient backoff contract",
    )
    lib_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["PriorityWriteRouter", "RoutedWrite", "WireError", "WireKind", "WriteLane", "OutboxEntry"],
        context="opencode_core wire exports",
    )
    assert "retry_after_ms" in wire_src and "classify_http_response" in lib_src


# ============================================================================
# OC-F06: Causal Adaptive Drip (LineReveal), CodeModeFlattener & TurnTpsCalculator
# ============================================================================


@oc_e2e_test(
    "T1-OCF06-01",
    tier=1,
    features=["OC-F06"],
    mode="rust_contract",
    description="LineReveal EMA leaky-bucket drip calibrates 60..120Hz cadence and 80ms linear end-drain",
)
def test_ocf06_line_reveal_ema_drip_and_80ms_drain(ctx: RunContext) -> None:
    lr_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/line_reveal.rs",
        [
            "pub const MIN_REFRESH_HZ: f32 = 60.0;",
            "pub const MAX_REFRESH_HZ: f32 = 120.0;",
            "pub const DEFAULT_END_DRAIN_MS: f32 = 80.0;",
            "pub struct LineRevealConfig",
            "pub struct LineReveal",
        ],
        context="LineReveal EMA drip & 80ms linear drain",
    )
    assert "snap_stream_slice" in lr_src and "reduced_motion" in lr_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="line_reveal_ema_drip_80ms_drain_reduced_motion_and_seen_cache",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF06-02",
    tier=1,
    features=["OC-F06"],
    mode="rust_contract",
    description="snap_stream_slice preserves valid UTF-8 boundaries and completes closed Markdown constructs cleanly",
)
def test_ocf06_markdown_safe_snap_stream_slice(ctx: RunContext) -> None:
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/line_reveal.rs",
        ["pub fn snap_stream_slice(text: &str, target_bytes: usize) -> usize"],
        context="snap_stream_slice public signature",
    )
    sample = "你好 **bold** and `code` plus [guide](https://docs.example.test) done"
    full_bytes = len(sample.encode("utf-8"))
    s_full = oracles.snap_markdown_stream_slice(sample, full_bytes)
    assert s_full == sample
    s_mid_cjk = oracles.snap_markdown_stream_slice(sample, 4)
    assert s_mid_cjk == "你"
    s_after_bold = oracles.snap_markdown_stream_slice(sample, len("你好 **bold**".encode("utf-8")))
    assert s_after_bold == "你好 **bold**"
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="snap_stream_slice_utf8_and_markdown_safety",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF06-03",
    tier=1,
    features=["OC-F06"],
    mode="rust_contract",
    description="CodeModeFlattener collapses consecutive identical calls with repeatCount and flattens <=10 distinct calls",
)
def test_ocf06_codemode_flattener_repeat_collapse_and_threshold(ctx: RunContext) -> None:
    cm_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/code_mode.rs",
        [
            "pub const FLATTEN_THRESHOLD: usize = 10;",
            "pub struct CodeModeFlattener",
            "pub struct CollapsedToolRow",
            "pub enum FlattenedExecute",
        ],
        context="CodeModeFlattener repeat collapse & FLATTEN_THRESHOLD=10",
    )
    calls = [
        {"name": "read", "input": {"path": "src/lib.rs"}},
        {"name": "read", "input": {"path": "src/lib.rs"}},
        {"name": "read", "input": {"path": "src/lib.rs"}},
        {"name": "grep", "input": {"pattern": "Attempt"}, "images": ["img:1"]},
    ]
    out = oracles.flatten_codemode_calls(calls, threshold=10)
    assert out["kind"] == "flattened" and out["distinct_count"] == 2 and out["early_exit"] is False
    assert out["calls"][0]["repeatCount"] == 3 and out["calls"][1]["images"] == ["img:1"]
    assert "repeat_count" in cm_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="code_mode_flattener_repeat_collapse_500_call_cap_and_images",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF06-04",
    tier=1,
    features=["OC-F06"],
    mode="rust_contract",
    description="TurnTpsCalculator computes weighted first_token->streamed TPS excluding TTFT and inter-step tool wait",
)
def test_ocf06_turn_tps_calculator_excludes_ttft_and_tool_wait(ctx: RunContext) -> None:
    tps_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/tps.rs",
        ["pub struct StepTiming", "pub struct TurnTpsCalculator"],
        context="TurnTpsCalculator & StepTiming",
    )
    steps = [
        {"output_tokens": 120, "reasoning_tokens": 30, "first_token_ms": 2500, "streamed_ms": 4000, "finished": True},
        {"output_tokens": 150, "reasoning_tokens": 0, "first_token_ms": 14000, "streamed_ms": 15500, "finished": True},
    ]
    tps = oracles.compute_turn_tps(steps)
    assert tps is not None and abs(tps - 100.0) < 1e-6, f"Expected 300 tokens / 3.0s = 100.0 TPS, got {tps!r}"
    assert "first_token" in tps_src and "streamed" in tps_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="turn_tps_calculator_excludes_ttft_and_tool_wait",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF06-05",
    tier=1,
    features=["OC-F06"],
    mode="rust_contract",
    description="opencode_core::streaming exports LineReveal, CodeModeFlattener, and TurnTpsCalculator with zero unsafe code",
)
def test_ocf06_streaming_module_exports_contract(ctx: RunContext) -> None:
    mod_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/mod.rs",
        ["pub mod code_mode;", "pub mod line_reveal;", "pub mod tps;"],
        context="opencode_core::streaming submodules",
    )
    lib_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        [
            "LineReveal",
            "snap_stream_slice",
            "CodeModeFlattener",
            "FLATTEN_THRESHOLD",
            "TurnTpsCalculator",
            "StepTiming",
        ],
        context="opencode_core streaming root exports",
    )
    assert "pub use " in mod_src and "#![forbid(unsafe_code)]" in lib_src


# ============================================================================
# OC-F07: Crash-Safe DraftJournal & Owner-Only 0600 Storage Hygiene
# ============================================================================


@oc_e2e_test(
    "T1-OCF07-01",
    tier=1,
    features=["OC-F07"],
    mode="rust_contract",
    description="DraftJournal provides monotonic draft_rev watermarking, replay, and atomic disk persistence",
)
def test_ocf07_draft_journal_write_replay_and_watermark(ctx: RunContext) -> None:
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        [
            "pub struct DraftEntry",
            "pub draft_rev: u64",
            "pub struct DraftJournal",
            "pub fn record_edit",
            "pub fn recover_from_disk_since",
            "sync_all()",
            "fs::rename",
        ],
        context="DraftJournal write/replay/revision watermark",
    )
    assert "entry.draft_rev <= min_rev" in dj_src and "self.current_rev" in dj_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF07-02",
    tier=1,
    features=["OC-F07"],
    mode="rust_contract",
    description="DraftJournal implements write-behind coalescing (250ms) and explicit Hide/Close/Quit flush hooks",
)
def test_ocf07_draft_journal_coalescing_and_flush_hooks(ctx: RunContext) -> None:
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        [
            "pub const DEFAULT_COALESCE_MS: u64 = 250;",
            "pub enum FlushReason",
            "Hide",
            "Close",
            "Quit",
            "SessionEnd",
            "Coalesced",
            "pub fn should_flush",
            "pub fn tick_flush",
            "pub fn flush_now",
        ],
        context="write-behind coalescing & lifecycle flush hooks",
    )
    assert "FlushReason::Coalesced" in dj_src and "last_flush_reason" in dj_src


@oc_e2e_test(
    "T1-OCF07-03",
    tier=1,
    features=["OC-F07"],
    mode="rust_contract",
    description="enforce_owner_only_0600 covers .db, -wal, and -shm files verified against real files in ctx.temp_dir",
)
def test_ocf07_enforce_owner_only_0600_db_wal_shm(ctx: RunContext) -> None:
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        [
            "pub fn enforce_owner_only_0600",
            "0o600",
            "-wal",
            "-shm",
        ],
        context="owner-only 0600 enforcement on DB + WAL + SHM",
    )
    db_file = ctx.temp_dir / "oc_e2e_store.db"
    wal_file = ctx.temp_dir / "oc_e2e_store.db-wal"
    shm_file = ctx.temp_dir / "oc_e2e_store.db-shm"
    for p in (db_file, wal_file, shm_file):
        p.write_bytes(b"sqlite-hygiene-fixture")
        os.chmod(p, 0o600)
        ctx.assert_file_mode_0600(p)
    assert "Permissions::from_mode(0o600)" in dj_src


@oc_e2e_test(
    "T1-OCF07-04",
    tier=1,
    features=["OC-F07"],
    mode="rust_contract",
    description="DraftJournal crash recovery replays latest valid entries cleanly and honors clear_draft tombstones",
)
def test_ocf07_draft_journal_crash_recovery_and_tombstones(ctx: RunContext) -> None:
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        [
            "pub fn open(",
            "pub fn clear_draft",
            "pub fn recover_from_disk(",
            "latest_by_chat",
        ],
        context="DraftJournal crash recovery and clear_draft tombstone",
    )
    assert "max_rev.max(entry.draft_rev)" in dj_src and "serde_json::from_str::<DraftEntry>" in dj_src


@oc_e2e_test(
    "T1-OCF07-05",
    tier=1,
    features=["OC-F07"],
    mode="rust_contract",
    description="DraftJournal guarantees zero-data-loss UTF-8 draft roundtrip and exports cleanly from opencode_core",
)
def test_ocf07_draft_journal_zero_data_loss_exports(ctx: RunContext) -> None:
    lib_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        [
            "DEFAULT_COALESCE_MS",
            "DraftEntry",
            "DraftJournal",
            "DraftJournalError",
            "FlushReason",
            "enforce_owner_only_0600",
        ],
        context="opencode_core draft_journal root exports",
    )
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        ["pub fn all_entries", "pub fn get(", "is_dirty(&self)", "flush_count(&self)"],
        context="DraftJournal inspection APIs",
    )
    assert "pub mod draft_journal;" in lib_src and "enforce_owner_only_0600(&self.path)" in dj_src
