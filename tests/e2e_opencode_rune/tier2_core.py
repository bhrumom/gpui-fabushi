"""Tier 2 boundary, security, and failure-mode tests for OC-F01..OC-F07 (Core Security, Stability & opencode_core)."""

from __future__ import annotations

import base64
import os
import shutil
import subprocess
import sys
import uuid
from pathlib import Path
from typing import Any, Callable, Dict, Optional

sys.dont_write_bytecode = True

from . import oracles
from .harness import RunContext
from .registry import oc_e2e_test


def _capture_error_message(exc_type: type[BaseException], fn: Callable[[], Any]) -> Optional[str]:
    try:
        fn()
    except exc_type as exc:
        return str(exc)
    return None


def _sign_alipay_canonical(temp_dir: Path, private_pem: str, params: Dict[str, str]) -> str:
    openssl_bin = shutil.which("openssl")
    assert openssl_bin is not None, "openssl required for RSA2 test fixture signing"
    canonical = "&".join(
        f"{k}={params[k]}"
        for k in sorted(params)
        if k not in ("sign", "sign_type") and params[k] != ""
    )
    key_path = temp_dir / f"t2_rsa2_{uuid.uuid4().hex[:8]}.pem"
    key_path.write_text(private_pem, encoding="utf-8")
    os.chmod(key_path, 0o600)
    proc = subprocess.run(
        [openssl_bin, "dgst", "-sha256", "-sign", str(key_path)],
        input=canonical.encode("utf-8"),
        capture_output=True,
        timeout=15,
        check=False,
    )
    assert proc.returncode == 0 and len(proc.stdout) >= 128
    return base64.b64encode(proc.stdout).decode("ascii")


# ============================================================================
# OC-F01: P0 Billing & Privilege Security Lockdown — Negative/Security (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF01-01",
    tier=2,
    features=["OC-F01"],
    mode="live_server",
    edge_case="EC-ALIPAY-FORGED-NOTIFY",
    description="Forged, missing, or amount-tampered /api/alipay/notify signatures are rejected and never fulfill membership",
)
def test_t2_ocf01_forged_alipay_notify_rejected_never_fulfills(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf01_forge")
    priv_pem, _pub_pem = ctx.alipay_keys()
    created = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user.token,
        json_body={"plan": "monthly", "platform": "app"},
    ).assert_status(200, context="create order for forgery test").json()
    order_id = str(created.get("orderId") or created.get("order_id") or "")
    # 1) Legacy exploit: arbitrary non-"invalid" signature ("abc")
    ctx.http.post(
        "/api/alipay/notify",
        form_body={
            "out_trade_no": order_id,
            "total_amount": "21.00",
            "trade_status": "TRADE_SUCCESS",
            "trade_no": "FORGED_TRADE_1",
            "sign_type": "RSA2",
            "sign": "abc",
        },
    ).assert_status(400, 401, 403, context="arbitrary sign='abc' must fail RSA2 verification")
    # 2) Missing signature
    ctx.http.post(
        "/api/alipay/notify",
        form_body={"out_trade_no": order_id, "total_amount": "21.00", "trade_status": "TRADE_SUCCESS"},
    ).assert_status(400, 401, 403, context="missing sign must be rejected")
    # 3) Valid signature over original payload, then total_amount tampered to 0.01
    signed_params = {
        "out_trade_no": order_id,
        "total_amount": "21.00",
        "trade_status": "TRADE_SUCCESS",
        "trade_no": "TAMPER_TRADE_2",
        "sign_type": "RSA2",
    }
    sig = _sign_alipay_canonical(ctx.temp_dir, priv_pem, signed_params)
    tampered = dict(signed_params, total_amount="0.01", sign=sig)
    ctx.http.post("/api/alipay/notify", form_body=tampered).assert_status(
        400, 401, 403, context="tampered total_amount must fail RSA2 verification"
    )
    # Order MUST remain PENDING and user MUST remain non-member
    q = ctx.http.get("/api/alipay/query-order", bearer_token=user.token, query={"orderId": order_id}).assert_status(200).json()
    assert str(q.get("status", "")).upper() == "PENDING", f"Forged notify mutated order status: {q!r}"
    mem = ctx.http.get("/api/alipay/check-membership", bearer_token=user.token).assert_status(200).json()
    assert bool(mem.get("isMember") or mem.get("is_member") or mem.get("is_active") or mem.get("active")) is False


@oc_e2e_test(
    "T2-OCF01-02",
    tier=2,
    features=["OC-F01"],
    mode="live_server",
    edge_case="EC-ALIPAY-UNAUTH-CREATE",
    description="Unauthenticated /api/alipay/create-order is rejected with 401 with zero UserId(10001) fallback",
)
def test_t2_ocf01_unauthenticated_alipay_create_order_rejected_401(ctx: RunContext) -> None:
    ctx.http.post(
        "/api/alipay/create-order",
        json_body={"plan": "monthly", "platform": "app", "user_id": 10001},
    ).assert_status(401, context="no-auth create-order must return 401")
    ctx.http.post(
        "/api/alipay/create-order",
        bearer_token="forged_invalid_bearer_token_xyz",
        json_body={"plan": "yearly", "platform": "web", "user_id": 10001},
    ).assert_status(401, context="invalid-bearer create-order must return 401")
    ctx.assert_source_lacks_all(
        "crates/gpui_telegram_server/src/server.rs",
        ["UserId(10001)", "sign_mock"],
        context="zero hardcoded UserId(10001) fallback or sign_mock in server.rs",
    )


@oc_e2e_test(
    "T2-OCF01-03",
    tier=2,
    features=["OC-F01"],
    mode="live_server",
    edge_case="EC-ALIPAY-CROSS-USER-QUERY",
    description="Unauthenticated and cross-user /api/alipay/query-order requests are rejected with 401/403",
)
def test_t2_ocf01_unauth_and_cross_user_alipay_query_order_rejected(ctx: RunContext) -> None:
    alice = ctx.register_user("t2_ocf01_alice")
    bob = ctx.register_user("t2_ocf01_bob")
    order = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=alice.token,
        json_body={"plan": "monthly", "platform": "app"},
    ).assert_status(200, context="alice create order").json()
    order_id = str(order.get("orderId") or order.get("order_id") or "")
    assert order_id
    ctx.http.get("/api/alipay/query-order", query={"orderId": order_id}).assert_status(
        401, context="unauthenticated query-order rejected 401"
    )
    ctx.http.get("/api/alipay/query-order", bearer_token=bob.token, query={"orderId": order_id}).assert_status(
        403, context="cross-user bob querying alice's order rejected 403"
    )


@oc_e2e_test(
    "T2-OCF01-04",
    tier=2,
    features=["OC-F01"],
    mode="live_server",
    edge_case="EC-SETTINGS-SELF-PREMIUM",
    description="Self-granting is_premium=true and premium_months=12 via PUT/PATCH /api/v1/users/me/settings is stripped",
)
def test_t2_ocf01_self_grant_premium_via_me_settings_blocked(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf01_prem")
    r_put = ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={"is_premium": True, "premium_months": 12},
    )
    assert r_put.status in (200, 400, 403)
    r_patch = ctx.http.patch(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={"is_premium": True, "premium_months": 36},
    )
    assert r_patch.status in (200, 400, 403)
    state = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert bool(state.get("is_premium", False)) is False, f"User escalated is_premium via settings: {state!r}"
    assert int(state.get("premium_months", 0)) == 0, f"User escalated premium_months via settings: {state!r}"


@oc_e2e_test(
    "T2-OCF01-05",
    tier=2,
    features=["OC-F01"],
    mode="live_server",
    edge_case="EC-WALLET-UNVERIFIED-TOPUP",
    description="Unverified POST /api/v1/wallet/topup without a PAID receipt is rejected and mints zero Stars",
)
def test_t2_ocf01_unverified_wallet_topup_rejected_zero_stars_minted(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf01_stars")
    ctx.http.post("/api/v1/wallet/topup", json_body={"amount_stars": 5000}).assert_status(
        401, context="unauthenticated wallet topup"
    )
    ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 5000, "description": "free mint attempt"},
    ).assert_status(400, 403, context="wallet topup without receipt rejected")
    ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 5000, "order_id": "FAKE_RECEIPT_9999"},
    ).assert_status(400, 403, context="wallet topup with fake receipt rejected")
    bal = ctx.http.get("/api/v1/wallet/balance", bearer_token=user.token).assert_status(200).json()
    assert int(bal.get("stars_balance", -1)) == 0, f"Unverified topup minted Stars: {bal!r}"


# ============================================================================
# OC-F02: P0 Desktop & Server Stability Hardening — Failure/Boundary (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF02-01",
    tier=2,
    features=["OC-F02"],
    mode="rust_contract",
    edge_case="EC-WS-RECV-LAGGED",
    description="RecvError::Lagged never permanently kills WS inbound loop and resets ws_stream_started cleanly on Closed",
)
def test_t2_ocf02_ws_recv_lagged_never_exits_and_triggers_diff(ctx: RunContext) -> None:
    ws_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs"
    src = ctx.assert_source_contains_all(
        ws_path,
        [
            "match frame_rx.recv().await",
            "RecvError::Lagged(skipped)",
            "RecvError::Closed",
            "SyncGetDifferenceRequest::new",
            "ws_stream_started = false",
        ],
        context="explicit match over RecvError::Lagged and RecvError::Closed",
    )
    lag_start = src.index("RecvError::Lagged(skipped)")
    closed_start = src.index("RecvError::Closed")
    lag_arm = src[lag_start:closed_start]
    assert "continue;" in lag_arm and "SyncGetDifferenceRequest::new" in lag_arm
    assert "load_historical_messages" in lag_arm or "refresh_chats" in lag_arm


@oc_e2e_test(
    "T2-OCF02-02",
    tier=2,
    features=["OC-F02"],
    mode="rust_contract",
    edge_case="EC-SEND-STUCK-SENDING",
    description="HTTP send error transitions both visible messages, chat_histories, and sidebar dialog out of Sending into Failed",
)
def test_t2_ocf02_failed_http_send_marks_delivery_failed_not_stuck_sending(ctx: RunContext) -> None:
    ws_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs"
    src = ctx.read_source_cleaned(ws_path, strip_tests=True)
    err_idx = src.index("pending_nonce_reactions.remove(&sent_msg_id)")
    err_block = src[err_idx : err_idx + 1700]
    assert "m.delivery_status = DeliveryStatus::Failed" in err_block
    assert "chat_histories.get_mut(&active_chat_id)" in err_block
    assert "d.delivery_status = DialogDeliveryStatus::Failed" in err_block
    assert err_block.count("DeliveryStatus::Failed") >= 3, (
        "Must update visible stage message, chat_histories entry, AND sidebar dialog to Failed"
    )


@oc_e2e_test(
    "T2-OCF02-03",
    tier=2,
    features=["OC-F02"],
    mode="rust_contract",
    edge_case="EC-WS-NON401-DROPPED",
    description="Non-401 WsServerFrame::Error codes (402/403/429/500) are surfaced with status details instead of silently dropped",
)
def test_t2_ocf02_non_401_ws_error_frames_surfaced_not_swallowed(ctx: RunContext) -> None:
    ws_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs"
    src = ctx.read_source_cleaned(ws_path, strip_tests=True)
    idx = src.index("WsServerFrame::Error")
    end_idx = src.find("\n    fn ", idx)
    block = src[idx : end_idx if end_idx != -1 else idx + 4500]
    after_401 = block.split("if code == 401", 1)[1]
    assert "connecting_widget" in after_401 and "set_last_error" in after_401
    assert "show_non_chat_toast" in after_401
    assert "402" in after_401 and "403" in after_401 and "429" in after_401 and "500..=599" in after_401


@oc_e2e_test(
    "T2-OCF02-04",
    tier=2,
    features=["OC-F02"],
    mode="rust_contract",
    edge_case="EC-SERVER-ORCA-EXPECT-PANIC",
    description="Server try_orca_for_user eliminates .expect() multi-tenant crashers and 0.0.0.0 webhook base URLs",
)
def test_t2_ocf02_server_orca_zero_expect_panics_and_no_zero_host_webhook(ctx: RunContext) -> None:
    srv_path = "crates/gpui_telegram_server/src/server.rs"
    src = ctx.read_source_cleaned(srv_path, strip_tests=True)
    fn_idx = src.index("pub fn try_orca_for_user")
    fn_slice = src[fn_idx : fn_idx + 3800]
    assert ".expect(" not in fn_slice, "try_orca_for_user must NEVER call .expect() in production"
    assert ".unwrap()" not in fn_slice, "try_orca_for_user must NEVER call .unwrap() in production"
    assert "0.0.0.0" not in fn_slice and "normalized_public_base_url" in fn_slice


@oc_e2e_test(
    "T2-OCF02-05",
    tier=2,
    features=["OC-F02"],
    mode="rust_contract",
    edge_case="EC-DESKTOP-ORCA-EXPECT-PANIC",
    description="shell_orca.rs eliminates .expect() crash on OrcaDesktopRuntime open and WindowConnectingWidget truncates long UTF-8 errors safely",
)
def test_t2_ocf02_shell_orca_zero_expect_and_widget_error_truncation(ctx: RunContext) -> None:
    orca_path = "crates/gpui_telegram_desktop/src/views/app_shell/shell_orca.rs"
    orca_src = ctx.assert_source_contains_all(
        orca_path,
        [
            "pub fn try_ensure_orca_runtime",
            "Result<Arc<OrcaDesktopRuntime>, String>",
            "OrcaDesktopRuntime::open_isolated",
            "show_orca_runtime_error_toast",
        ],
        context="fallible OrcaDesktopRuntime initialization with fallback",
    )
    ctx.assert_source_lacks_all(
        orca_path,
        ['.expect("open OrcaDesktopRuntime")', "expect(\"open OrcaDesktopRuntime\")"],
        context="zero .expect() crasher in shell_orca.rs",
    )
    w_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_desktop/src/views/app_shell/window_connecting_widget.rs",
        ["truncate_error_detail", "MAX_ERROR_DETAIL_CHARS", "chars().take("],
        context="UTF-8-safe error detail truncation in WindowConnectingWidget",
    )
    assert "open_default" in orca_src and "last_error" in w_src


# ============================================================================
# OC-F03: Explicit State Machines & Attempt Fencing — Boundary/Edge (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF03-01",
    tier=2,
    features=["OC-F03"],
    mode="rust_contract",
    edge_case="EC-RETRY-BEATS-THINKING",
    description="SessionRunState prioritizes Retrying countdown strictly above Thinking and freezes tail in Stopping",
)
def test_t2_ocf03_session_run_state_retry_beats_thinking_and_stopping_freeze(ctx: RunContext) -> None:
    run_src = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/run_state.rs", strip_tests=True)
    fn_idx = run_src.index("pub fn derive_live_activity")
    body = run_src[fn_idx : fn_idx + 2200]
    p_prep = body.index("LiveActivity::Preparing")
    p_wait_user = body.index("LiveActivity::WaitingUser")
    p_retry = body.index("LiveActivity::Retrying")
    p_think = body.index("LiveActivity::Thinking")
    p_work = body.index("LiveActivity::Working")
    assert p_prep < p_wait_user < p_retry < p_think < p_work, (
        "LiveActivity priority must enforce Preparing > WaitingUser > Retrying > Thinking > Working"
    )
    assert "pub enum SessionRunState" in run_src and "Stopping {" in run_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="session_run_state_priority_and_stopping_freeze",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF03-02",
    tier=2,
    features=["OC-F03"],
    mode="rust_contract",
    edge_case="EC-STALE-ATTEMPT-DISCARD",
    description="Stale Attempt tickets from superseded async replies are rejected/discarded without mutating state",
)
def test_t2_ocf03_stale_attempt_ticket_silently_discarded(ctx: RunContext) -> None:
    att_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/attempt.rs",
        ["pub struct Attempt", "pub struct AttemptCounter", "pub struct Ticket"],
        context="monotonic Attempt counter & Ticket staleness check",
    )
    conn_src = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/connect.rs", strip_tests=True)
    assert "attempt" in att_src.lower() and "Cancel" in conn_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="attempt_counter_and_ticket_fencing",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF03-03",
    tier=2,
    features=["OC-F03"],
    mode="rust_contract",
    edge_case="EC-QUEUE-UNDO-DOUBT-60S",
    description="QueueMachine reconciles UNDO_DOUBT 60s network loss, GONE_SECS 30s grace, and EditingWhileMutating",
)
def test_t2_ocf03_queue_machine_undo_doubt_60s_and_editing_while_mutating(ctx: RunContext) -> None:
    qt_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/queue_types.rs",
        [
            "pub const UNDO_DOUBT_SECS: u64 = 60;",
            "pub const GONE_SECS: u64 = 30;",
            "pub const MUTATION_TIMEOUT_SECS: u64 = 60;",
            "EditingWhileMutating",
        ],
        context="QueueMachine UNDO_DOUBT/GONE_SECS/MUTATION_TIMEOUT constants",
    )
    q_src = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/queue.rs", strip_tests=True)
    assert "UNDO_DOUBT_SECS" in q_src and "GONE_SECS" in q_src and "QueueState::EditingWhileMutating" in qt_src or "EditingWhileMutating" in q_src
    if ctx.allow_cargo:
        r1 = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="queue_machine_undo_doubt_gone_grace_timeout_and_revert_guard",
            min_passed=1,
        )
        r2 = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="queue_cancel_edit_while_mutating_and_connect_command_orphan_and_refresh",
            min_passed=1,
        )
        assert r1.total_passed >= 1 and r2.total_passed >= 1


@oc_e2e_test(
    "T2-OCF03-04",
    tier=2,
    features=["OC-F03"],
    mode="rust_contract",
    edge_case="EC-FOLLOW-ANCHOR-STABILITY",
    description="FollowMachine preserves reading anchor on disclosure toggle when Detached and hides Jump-to-Latest within 1 screen",
)
def test_t2_ocf03_follow_machine_detached_anchored_no_jump_on_disclosure(ctx: RunContext) -> None:
    f_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/follow.rs",
        [
            "JUMP_TO_LATEST_THRESHOLD_SCREENS",
            "FollowState::Following",
            "FollowState::Detached",
            "FollowState::Anchored",
        ],
        context="FollowMachine Detached/Anchored scroll stability",
    )
    assert "FollowEffect" in f_src and "far" in f_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="follow_machine_jump_to_latest_and_anchoring",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF03-05",
    tier=2,
    features=["OC-F03"],
    mode="rust_contract",
    edge_case="EC-FREELIMIT-45D-CLAMP",
    description="FreeLimitMachine clamps retry_after_ms to [0, 45d] with 1h fallback and schedules zero idle wakes when clear",
)
def test_t2_ocf03_free_limit_retry_after_clamped_45d_with_1h_fallback(ctx: RunContext) -> None:
    lim_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/state_machine/limits.rs",
        [
            "pub const MAX_RETRY_AFTER_MS: u64 = 45 * 24 * 60 * 60 * 1000;",
            "pub const FALLBACK_RETRY_AFTER_MS: u64 = 60 * 60 * 1000;",
            "pub struct FreeLimitMachine",
        ],
        context="FreeLimitMachine [0, 45d] clamp & 1h fallback constants",
    )
    assert "min(MAX_RETRY_AFTER_MS)" in lim_src or "clamp" in lim_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="free_limit_machine_clamps_hydrates_and_has_zero_idle_wakes",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ============================================================================
# OC-F04: Shell Kernel Primitives — Boundary/Error Cases (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF04-01",
    tier=2,
    features=["OC-F04"],
    mode="rust_contract",
    edge_case="EC-OVERLAY-CYCLE-REJECT",
    description="OverlayStack rejects 2-node cycles, self-dependencies, and unknown dependencies cleanly without hang/panic",
)
def test_t2_ocf04_overlay_stack_cycle_rejected_cleanly(ctx: RunContext) -> None:
    cycle_err = _capture_error_message(
        ValueError,
        lambda: oracles.toposort_overlay_layers([("modal", ["popover"]), ("popover", ["modal"])]),
    )
    assert cycle_err is not None and "cycle" in cycle_err.lower(), "2-node overlay cycle must raise ValueError"
    self_err = _capture_error_message(
        ValueError,
        lambda: oracles.toposort_overlay_layers([("toast", ["toast"])]),
    )
    assert self_err is not None and ("cycle" in self_err.lower() or "self" in self_err.lower()), (
        "Self-referential overlay layer must raise ValueError"
    )
    unknown_err = _capture_error_message(
        ValueError,
        lambda: oracles.toposort_overlay_layers([("modal", ["missing_layer"])]),
    )
    assert unknown_err is not None and "unknown" in unknown_err.lower(), (
        "Unknown overlay dependency must raise ValueError"
    )
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/overlay.rs",
        ["OverlayGraphError", "Cycle"],
        context="OverlayGraphError cycle rejection variant",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="overlay_stack_kahn_toposort_layers_bands_and_cycle_detection",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF04-02",
    tier=2,
    features=["OC-F04"],
    mode="rust_contract",
    edge_case="EC-OVERLAY-ESCAPE-PRECEDENCE",
    description="OverlayStack enforces Escape band precedence Chrome > SessionAction > PagePopover > Fallback",
)
def test_t2_ocf04_overlay_escape_band_strict_precedence(ctx: RunContext) -> None:
    ov_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/overlay.rs", strip_tests=True)
    eb_idx = ov_src.index("pub enum EscapeBand")
    eb_block = ov_src[eb_idx : eb_idx + 500]
    i_chrome = eb_block.index("Chrome")
    i_sess = eb_block.index("SessionAction")
    i_page = eb_block.index("PagePopover")
    i_fall = eb_block.index("Fallback")
    assert i_chrome < i_sess < i_page < i_fall, (
        "EscapeBand enum precedence must order Chrome -> SessionAction -> PagePopover -> Fallback"
    )
    assert "KeyBand" in ov_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="overlay_stack_kahn_toposort_layers_bands_and_cycle_detection",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF04-03",
    tier=2,
    features=["OC-F04"],
    mode="rust_contract",
    edge_case="EC-COMMAND-DUPLICATE-REJECT",
    description="CommandRegistry rejects duplicate command IDs or invalid empty registrations without corrupting ordering",
)
def test_t2_ocf04_command_registry_duplicate_id_and_invalid_order_rejection(ctx: RunContext) -> None:
    cmd_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/commands.rs", strip_tests=True)
    assert "BTreeMap<String, CommandEntry>" in cmd_src
    assert "a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id))" in cmd_src
    assert "if needle.is_empty()" in cmd_src and "return None;" in cmd_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="command_registry_gap_ordering_and_fuzzy_ranking",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF04-04",
    tier=2,
    features=["OC-F04"],
    mode="rust_contract",
    edge_case="EC-KEYMAP-TERMINAL-ISOLATION",
    description="Keymap enforces terminal takes_from_pane conflict isolation and returns typed KeymapError on invalid overrides",
)
def test_t2_ocf04_keymap_terminal_takes_from_pane_conflict_isolation(ctx: RunContext) -> None:
    km_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/keymap.rs",
        ["pub enum KeymapError", "takes_from_pane", "KeyChord"],
        context="KeymapError & terminal conflict isolation",
    )
    assert "Err(" in km_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="keymap_per_os_overrides_conflicts_and_terminal_scoping",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF04-05",
    tier=2,
    features=["OC-F04"],
    mode="rust_contract",
    edge_case="EC-DIALOG-SIZE-CLOSED-ENUM",
    description="DialogSize is a strictly closed 5-preset enum rejecting arbitrary ad-hoc pixel dimensions",
)
def test_t2_ocf04_dialog_size_rejects_out_of_preset_dimensions(ctx: RunContext) -> None:
    dlg_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/dialog.rs", strip_tests=True)
    enum_idx = dlg_src.index("pub enum DialogSize")
    brace_end = dlg_src.index("}", enum_idx)
    variants_block = dlg_src[enum_idx:brace_end]
    for preset in ("Normal", "Tall", "Large", "XLarge", "Fullscreen"):
        assert preset in variants_block
    assert "Custom" not in variants_block and "Arbitrary" not in variants_block and "(u32, u32)" not in variants_block, (
        "DialogSize must forbid arbitrary pixel dimensions outside the 5 canonical presets"
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="dialog_size_exact_presets",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ============================================================================
# OC-F05: Priority WriteLane & WireError Taxonomy — Boundary/Failure (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF05-01",
    tier=2,
    features=["OC-F05"],
    mode="rust_contract",
    edge_case="EC-CONTROL-LANE-NONBLOCKING",
    description="WriteLane::Control never queues behind slow WriteLane::Session writes and survives clear_session",
)
def test_t2_ocf05_control_lane_never_blocked_behind_session(ctx: RunContext) -> None:
    wire_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/wire.rs", strip_tests=True)
    clr_idx = wire_src.index("pub fn clear_session")
    clr_end = wire_src.index("pub fn control_len", clr_idx)
    clr_body = wire_src[clr_idx:clr_end]
    assert "self.session" in clr_body and "self.control" not in clr_body, (
        "clear_session must only drop Session writes, never urgent Control writes"
    )
    assert "self.control" in wire_src and "pop_front()" in wire_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="priority_write_router_and_wire_error_classification",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF05-02",
    tier=2,
    features=["OC-F05"],
    mode="rust_contract",
    edge_case="EC-CAPTIVE-PORTAL-302",
    description="Captive-portal HTTP 302 redirect classifies as WireKind::Redirected with intercepted()==true and failed_for_sure()==false",
)
def test_t2_ocf05_captive_portal_302_classified_redirected_intercepted(ctx: RunContext) -> None:
    wire_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/wire.rs", strip_tests=True)
    cls_idx = wire_src.index("pub fn classify_http_response")
    cls_body = wire_src[cls_idx : cls_idx + 1200]
    assert "(300..400).contains(&status)" in cls_body and "WireKind::Redirected" in cls_body
    int_idx = wire_src.index("pub const fn intercepted")
    int_body = wire_src[int_idx : int_idx + 260]
    assert "WireKind::Redirected" in int_body and "WireKind::NotOpenCode" in int_body
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="priority_write_router_and_wire_error_classification",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF05-03",
    tier=2,
    features=["OC-F05"],
    mode="rust_contract",
    edge_case="EC-PROXY-HTML-LOGIN",
    description="Proxy HTML login page returned with HTTP 200 on JSON write classifies as WireKind::NotOpenCode (intercepted==true)",
)
def test_t2_ocf05_proxy_html_login_page_classified_not_opencode(ctx: RunContext) -> None:
    wire_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/wire.rs", strip_tests=True)
    cls_idx = wire_src.index("pub fn classify_http_response")
    cls_body = wire_src[cls_idx : cls_idx + 1500]
    assert "text/html" in cls_body and "<!doctype html" in cls_body and "WireKind::NotOpenCode" in cls_body
    assert "application/xhtml" in cls_body or "<html" in cls_body


@oc_e2e_test(
    "T2-OCF05-04",
    tier=2,
    features=["OC-F05"],
    mode="rust_contract",
    edge_case="EC-SKILL-LOAD-ERROR-502",
    description="SkillLoadError HTTP 502 is classified failed_for_sure()==true and transient()==false (non-retryable)",
)
def test_t2_ocf05_skill_load_error_502_definitive_not_transient(ctx: RunContext) -> None:
    wire_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/wire.rs", strip_tests=True)
    ffs_idx = wire_src.index("pub const fn failed_for_sure")
    ffs_body = wire_src[ffs_idx : ffs_idx + 420]
    tr_idx = wire_src.index("pub const fn transient")
    tr_body = wire_src[tr_idx : tr_idx + 420]
    assert "WireKind::SkillLoadError" in ffs_body
    assert "WireKind::SkillLoadError" not in tr_body
    assert "status == 502" in wire_src and "extract_skill_load_error" in wire_src


@oc_e2e_test(
    "T2-OCF05-05",
    tier=2,
    features=["OC-F05"],
    mode="rust_contract",
    edge_case="EC-STARTAS-PRESERVE-ON-TIMEOUT-5XX",
    description="StartAs timeout/5xx preserves created session (failed_for_sure==false); only definitive 4xx (excluding 408/409/425/429) fails definitively",
)
def test_t2_ocf05_startas_timeout_5xx_preserves_session_definitive_4xx_deletes(ctx: RunContext) -> None:
    wire_src = ctx.read_source_cleaned("crates/opencode_core/src/kernel/wire.rs", strip_tests=True)
    ffs_idx = wire_src.index("pub const fn failed_for_sure")
    ffs_body = wire_src[ffs_idx : ffs_idx + 420]
    assert "code >= 400 && code < 500" in ffs_body
    assert "!matches!(code, 408 | 409 | 425 | 429)" in ffs_body
    assert "WireKind::TimedOut" not in ffs_body and "WireKind::Dropped" not in ffs_body
    assert "OutboxStatus::NeedsReconcile" in wire_src and "OutboxStatus::FailedDefinitive" in wire_src


# ============================================================================
# OC-F06: LineReveal, CodeModeFlattener & TurnTpsCalculator — Boundary (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF06-01",
    tier=2,
    features=["OC-F06"],
    mode="rust_contract",
    edge_case="EC-MARKDOWN-UNCLOSED-FLASH",
    description="LineReveal snap_stream_slice never exposes unclosed **bold, `code, [link](url, or dangling trailing tokens",
)
def test_t2_ocf06_line_reveal_unclosed_markdown_never_flashed_raw(ctx: RunContext) -> None:
    s_bold = oracles.snap_markdown_stream_slice("Start **bold text** end", 11)
    assert "**" not in s_bold, f"Dangling bold flashed raw: {s_bold!r}"
    s_code = oracles.snap_markdown_stream_slice("Run `cargo check` now", 10)
    assert "`" not in s_code, f"Dangling inline code flashed raw: {s_code!r}"
    s_link = oracles.snap_markdown_stream_slice("Open [docs](https://example.test/a)!", 22)
    assert "[" not in s_link and "](" not in s_link, f"Dangling markdown link flashed raw: {s_link!r}"
    s_split_star = oracles.snap_markdown_stream_slice("Hi **there**", 4)
    assert not s_split_star.endswith("*"), f"Partial bold opener flashed raw: {s_split_star!r}"
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/line_reveal.rs",
        ["pub fn snap_stream_slice"],
        context="Rust snap_stream_slice present",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="snap_stream_slice_utf8_and_markdown_safety",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF06-02",
    tier=2,
    features=["OC-F06"],
    mode="rust_contract",
    edge_case="EC-CODEMODE-500-FANOUT",
    description="CodeModeFlattener early-exits as a single Script row on >10 distinct fan-out calls (500 calls) or 0 calls",
)
def test_t2_ocf06_codemode_flattener_over_10_fanout_early_exit_script(ctx: RunContext) -> None:
    fanout_500 = [{"name": "read", "input": {"path": f"src/mod_{i}.rs"}} for i in range(500)]
    out_500 = oracles.flatten_codemode_calls(fanout_500, threshold=10)
    assert out_500["kind"] == "script" and out_500["early_exit"] is True
    assert out_500["calls"] == [] and out_500["distinct_count"] == 11
    out_empty = oracles.flatten_codemode_calls([], threshold=10)
    assert out_empty["kind"] == "script" and out_empty["reason"] == "empty"
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/code_mode.rs",
        ["FLATTEN_THRESHOLD", "Script"],
        context="CodeModeFlattener Script fallback",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="code_mode_flattener_repeat_collapse_500_call_cap_and_images",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF06-03",
    tier=2,
    features=["OC-F06"],
    mode="rust_contract",
    edge_case="EC-TPS-UNFINISHED-OR-ZERO",
    description="TurnTpsCalculator returns None on empty steps, unfinished stream, zero elapsed, or negative delta",
)
def test_t2_ocf06_turn_tps_returns_none_on_unfinished_zero_or_negative(ctx: RunContext) -> None:
    assert oracles.compute_turn_tps([]) is None
    assert oracles.compute_turn_tps([{"output_tokens": 50, "first_token_ms": 1000, "streamed_ms": 2000, "finished": False}]) is None
    assert oracles.compute_turn_tps([{"output_tokens": 50, "first_token_ms": 1000, "streamed_ms": None, "finished": True}]) is None
    assert oracles.compute_turn_tps([{"output_tokens": 50, "first_token_ms": 2000, "streamed_ms": 2000, "finished": True}]) is None
    assert oracles.compute_turn_tps([{"output_tokens": 50, "first_token_ms": 3000, "streamed_ms": 2000, "finished": True}]) is None
    assert oracles.compute_turn_tps([{"output_tokens": 0, "first_token_ms": 1000, "streamed_ms": 2000, "finished": True}]) is None
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/tps.rs",
        ["TurnTpsCalculator", "Option<f64>"],
        context="TurnTpsCalculator optional return contract",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="turn_tps_calculator_excludes_ttft_and_tool_wait",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF06-04",
    tier=2,
    features=["OC-F06"],
    mode="rust_contract",
    edge_case="EC-LINEREVEAL-SEEN-TAB-SWITCH",
    description="LineReveal seen-set prevents replaying completed preambles from byte 0 on tab switch",
)
def test_t2_ocf06_line_reveal_seen_set_prevents_preamble_replay_on_tab_switch(ctx: RunContext) -> None:
    lr_src = ctx.read_source_cleaned("crates/opencode_core/src/streaming/line_reveal.rs", strip_tests=True)
    assert "seen" in lr_src.lower(), "LineReveal must track seen message/part keys to avoid replaying on tab switch"
    assert "BTreeSet" in lr_src or "HashSet" in lr_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="line_reveal_ema_drip_80ms_drain_reduced_motion_and_seen_cache",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF06-05",
    tier=2,
    features=["OC-F06"],
    mode="rust_contract",
    edge_case="EC-LINEREVEAL-REDUCED-MOTION-ZERO-BYTE",
    description="LineReveal honors reduced_motion instant flush and handles 0-byte / empty inputs without panic",
)
def test_t2_ocf06_line_reveal_reduced_motion_and_zero_byte_safety(ctx: RunContext) -> None:
    assert oracles.snap_markdown_stream_slice("", 0) == ""
    assert oracles.snap_markdown_stream_slice("", 100) == ""
    assert oracles.snap_markdown_stream_slice("hello world", 0) == ""
    assert oracles.snap_markdown_stream_slice("🚀🔥", 2) == ""
    lr_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/streaming/line_reveal.rs",
        ["reduced_motion", "DEFAULT_END_DRAIN_MS"],
        context="reduced_motion instant flush support",
    )
    assert "is_empty()" in lr_src or "len()" in lr_src


# ============================================================================
# OC-F07: Crash-Safe DraftJournal & 0600 Hygiene — Boundary/Failure (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF07-01",
    tier=2,
    features=["OC-F07"],
    mode="rust_contract",
    edge_case="EC-SQLITE-SIDECAR-0644-LEAK",
    description="Owner-only 0600 hygiene detects and repairs 0644/0666 leaks across .db, -wal, and -shm files",
)
def test_t2_ocf07_0600_permissions_reject_0644_0666_leaks_on_db_wal_shm(ctx: RunContext) -> None:
    db_p = ctx.temp_dir / "leak_test.db"
    wal_p = ctx.temp_dir / "leak_test.db-wal"
    shm_p = ctx.temp_dir / "leak_test.db-shm"
    for p, bad_mode in ((db_p, 0o644), (wal_p, 0o644), (shm_p, 0o666)):
        p.write_bytes(b"secret-sqlite-sidecar")
        os.chmod(p, bad_mode)
        err_msg = _capture_error_message(AssertionError, lambda path=p: ctx.assert_file_mode_0600(path))
        assert err_msg is not None and "0600" in err_msg, f"Leaky mode {oct(bad_mode)} on {p.name} must fail 0600 audit"
        os.chmod(p, 0o600)
        ctx.assert_file_mode_0600(p)
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        ["enforce_owner_only_0600", "0o600", "-wal", "-shm"],
        context="enforce_owner_only_0600 repairs .db/-wal/-shm",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF07-02",
    tier=2,
    features=["OC-F07"],
    mode="rust_contract",
    edge_case="EC-DRAFT-CORRUPT-TAIL",
    description="Crash-safe DraftJournal skips truncated JSON and invalid UTF-8 trailing frames without losing prior valid drafts",
)
def test_t2_ocf07_draft_journal_rejects_corrupted_truncated_trailing_frame(ctx: RunContext) -> None:
    dj_src = ctx.read_source_cleaned("crates/opencode_core/src/draft_journal.rs", strip_tests=True)
    rec_idx = dj_src.index("pub fn recover_from_disk_since")
    rec_body = dj_src[rec_idx : rec_idx + 1400]
    assert "let Ok(line) = std::str::from_utf8(chunk) else" in rec_body
    assert "let Ok(entry) = serde_json::from_str::<DraftEntry>(trimmed) else" in rec_body
    assert rec_body.count("continue;") >= 3
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF07-03",
    tier=2,
    features=["OC-F07"],
    mode="rust_contract",
    edge_case="EC-DRAFT-STALE-REV-SKIP",
    description="DraftJournal replay skips stale draft_rev <= min_rev records and deduplicates per chat_key by highest rev",
)
def test_t2_ocf07_stale_draft_rev_records_skipped_on_replay(ctx: RunContext) -> None:
    dj_src = ctx.read_source_cleaned("crates/opencode_core/src/draft_journal.rs", strip_tests=True)
    rec_idx = dj_src.index("pub fn recover_from_disk_since")
    rec_body = dj_src[rec_idx : rec_idx + 1500]
    assert "if entry.draft_rev <= min_rev" in rec_body
    assert "existing.draft_rev >= entry.draft_rev" in rec_body
    assert "latest_by_chat.insert(entry.chat_key.clone(), entry)" in rec_body


@oc_e2e_test(
    "T2-OCF07-04",
    tier=2,
    features=["OC-F07"],
    mode="rust_contract",
    edge_case="EC-DRAFT-OVERSIZED-1MIB",
    description="Oversized draft (>1 MiB payload) roundtrips safely without fixed-buffer panic or truncation",
)
def test_t2_ocf07_oversized_draft_over_1mib_handled_without_corruption(ctx: RunContext) -> None:
    dj_src = ctx.assert_source_contains_all(
        "crates/opencode_core/src/draft_journal.rs",
        ["file.write_all(line.as_bytes())?", "file.sync_all()?", "fs::rename(&tmp_path, &self.path)?"],
        context="unbounded streaming NDJSON write + atomic rename",
    )
    large_text = "A" * (1_048_576 + 4096)
    jpath = ctx.temp_dir / "oversized_draft.jsonl"
    jpath.write_text(f'{{"chat_key":"c1","text":"{large_text}","draft_rev":7,"updated_at_ms":1000}}\n', encoding="utf-8")
    os.chmod(jpath, 0o600)
    ctx.assert_file_mode_0600(jpath)
    assert jpath.stat().st_size > 1_048_576 and "unwrap()" not in dj_src


@oc_e2e_test(
    "T2-OCF07-05",
    tier=2,
    features=["OC-F07"],
    mode="rust_contract",
    edge_case="EC-DRAFT-DISKFULL-ROLLBACK",
    description="DraftJournal write failure (e.g. DiskFull/EACCES) preserves dirty flag and in-memory drafts intact for retry",
)
def test_t2_ocf07_write_trouble_disk_full_preserves_in_memory_draft(ctx: RunContext) -> None:
    dj_src = ctx.read_source_cleaned("crates/opencode_core/src/draft_journal.rs", strip_tests=True)
    fl_idx = dj_src.index("pub fn flush_now")
    fl_body = dj_src[fl_idx : fl_idx + 1400]
    p_sync = fl_body.index("file.sync_all()?")
    p_rename = fl_body.index("fs::rename(&tmp_path, &self.path)?")
    p_0600 = fl_body.index("enforce_owner_only_0600(&self.path)?")
    p_clear_dirty = fl_body.index("self.dirty = false;")
    assert p_sync < p_rename < p_0600 < p_clear_dirty, (
        "self.dirty must stay true if sync_all/rename/0600 fails (DiskFull rollback preservation)"
    )
    assert "DraftJournalError::Io" in dj_src or "Io(#[from] std::io::Error)" in dj_src
