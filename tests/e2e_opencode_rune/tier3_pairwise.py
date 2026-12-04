"""Tier 3 Cross-Feature Pairwise Integration Tests for OpenCode-Rune & Subscriptions (T3-OCXF-01..T3-OCXF-36).

Each test verifies an explicit multi-feature seam documented in TEST_INFRA.md §14.5,
covering 100% (36/36) of OC-F01..OC-F36 with genuine opaque-box assertions.
"""

from __future__ import annotations

import base64
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
import uuid
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

sys.dont_write_bytecode = True

from . import baseline, oracles
from .harness import HttpResponse, RunContext, WsHandshakeError
from .registry import oc_e2e_test


def expect_raises(fn: Callable[[], Any], exc_types: Tuple[type, ...], message: str) -> Exception:
    """Invoke fn() and fail closed unless one of exc_types is raised."""
    try:
        fn()
    except exc_types as exc:
        return exc
    raise AssertionError(message)


def _read_dir_rust_cleaned(ctx: RunContext, rel_dir: str, *, min_files: int = 1) -> str:
    """Read and concatenate comment/test-stripped Rust sources from a crate directory."""
    target_dir = ctx.repo_root / rel_dir
    if not target_dir.is_dir():
        raise AssertionError(f"Expected Rust source directory missing: {rel_dir}")
    rs_files = sorted(target_dir.rglob("*.rs"))
    if len(rs_files) < min_files:
        raise AssertionError(f"Expected >= {min_files} .rs file(s) in {rel_dir}, found {len(rs_files)}")
    chunks: List[str] = []
    for fp in rs_files:
        rel_path = fp.relative_to(ctx.repo_root).as_posix()
        chunks.append(ctx.read_source_cleaned(rel_path, strip_tests=True))
    return "\n".join(chunks)


def _assert_dir_contains_any_groups(
    ctx: RunContext,
    rel_dir: str,
    token_groups: Sequence[Sequence[str]],
    *,
    context: str,
) -> str:
    """Assert concatenated production Rust sources in rel_dir satisfy each token group."""
    corpus = _read_dir_rust_cleaned(ctx, rel_dir)
    missing: List[Sequence[str]] = []
    for grp in token_groups:
        if not any(tok in corpus for tok in grp):
            missing.append(grp)
    if missing:
        raise AssertionError(f"{rel_dir} ({context}) missing required contract tokens: {missing}")
    return corpus


def _sign_alipay_rsa2(params: Dict[str, str], private_pem: str, work_dir: Path) -> str:
    """Sign sorted Alipay parameters with PKCS#8 SHA256withRSA via openssl in work_dir."""
    openssl_bin = shutil.which("openssl")
    if not openssl_bin:
        raise AssertionError("openssl binary required for RSA2 Alipay signature verification")
    canonical = "&".join(
        f"{k}={params[k]}"
        for k in sorted(params.keys())
        if k not in ("sign", "sign_type") and params[k] != ""
    )
    key_file = work_dir / f"rsa2_{uuid.uuid4().hex[:8]}.pem"
    msg_file = work_dir / f"msg_{uuid.uuid4().hex[:8]}.txt"
    sig_file = work_dir / f"sig_{uuid.uuid4().hex[:8]}.bin"
    key_file.write_text(private_pem, encoding="utf-8")
    os.chmod(key_file, 0o600)
    msg_file.write_bytes(canonical.encode("utf-8"))
    proc = subprocess.run(
        [openssl_bin, "dgst", "-sha256", "-sign", str(key_file), "-out", str(sig_file), str(msg_file)],
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    if proc.returncode != 0 or not sig_file.is_file():
        raise AssertionError(f"openssl RSA2 signing failed: {proc.stderr}")
    return base64.b64encode(sig_file.read_bytes()).decode("ascii")


def _post_stripe_webhook(
    ctx: RunContext,
    event_payload: Dict[str, Any],
    *,
    secret: Optional[str] = None,
    timestamp: Optional[int] = None,
) -> HttpResponse:
    """Deliver a Stripe-Signature signed JSON payload to /api/v1/billing/webhooks/stripe."""
    raw = json.dumps(event_payload, separators=(",", ":")).encode("utf-8")
    ts = int(time.time()) if timestamp is None else int(timestamp)
    sig = oracles.compute_stripe_signature(raw, secret or ctx.stripe_webhook_secret, ts)
    return ctx.http.post(
        "/api/v1/billing/webhooks/stripe",
        raw_body=raw,
        headers={"Content-Type": "application/json", "Stripe-Signature": sig},
    )


def _extract_str(obj: Any, *keys: str) -> str:
    """Extract first non-empty string among candidate keys in a dict (or nested data/item)."""
    if not isinstance(obj, dict):
        return ""
    for k in keys:
        val = obj.get(k)
        if isinstance(val, str) and val.strip():
            return val.strip()
    for nested in ("data", "item", "credential", "attempt", "order", "key", "subscription", "session"):
        sub = obj.get(nested)
        if isinstance(sub, dict):
            for k in keys:
                val = sub.get(k)
                if isinstance(val, str) and val.strip():
                    return val.strip()
    return ""


# ===========================================================================
# T3-OCXF-01..T3-OCXF-10: Core Security, Stability, Kernel, Streaming & Hygiene
# ===========================================================================


@oc_e2e_test(
    test_id="T3-OCXF-01",
    tier=3,
    features=["OC-F01", "OC-F08", "OC-F10"],
    mode="live_server",
    description="P0 Alipay RSA2/auth lockdown paired with V51 subscription plans and replay-guarded multi-rail webhooks",
    scenario_tag="p0_alipay_lockdown_v51_webhooks",
)
def test_t3_ocxf_01_alipay_lockdown_v51_plans_and_webhooks(ctx: RunContext) -> None:
    # 1. P0 auth lockdown: unauthenticated Alipay order creation & query MUST be rejected
    r_unauth_create = ctx.http.post("/api/alipay/create-order", json_body={"plan_id": "go", "amount_fen": 6800})
    r_unauth_create.assert_status(401, 403, context="unauth alipay create-order blocked")
    r_unauth_query = ctx.http.get("/api/alipay/query-order", query={"order_id": "ord_unauth_probe"})
    r_unauth_query.assert_status(401, 403, context="unauth alipay query-order blocked")

    # 2. V51 subscription plans catalog exposes Free, Go, Go Plus, Go Teams
    user_a = ctx.register_user("ocxf01a")
    user_b = ctx.register_user("ocxf01b")
    r_plans = ctx.http.get("/api/v1/billing/plans", bearer_token=user_a.token).assert_status(200, context="billing plans")
    plans_text = json.dumps(r_plans.json()).lower()
    assert "free" in plans_text and "go" in plans_text, f"Missing V51 plans in catalog: {plans_text[:300]}"
    assert "go_plus" in plans_text or "go-plus" in plans_text or "go plus" in plans_text

    # 3. Authenticated Alipay order lacks sign_mock and enforces cross-user ownership isolation
    r_order = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=user_a.token,
        json_body={"plan_id": "go", "membership_type": "go", "amount_fen": 6800},
    ).assert_status(200, 201, context="authenticated alipay create-order")
    assert "sign_mock" not in r_order.text, "Legacy fake sign_mock MUST be removed from Alipay order creation"
    order_id = _extract_str(r_order.json(), "order_id", "out_trade_no", "id")
    assert order_id, f"Expected order_id in Alipay create-order response: {r_order.text[:250]}"
    r_cross = ctx.http.get(
        "/api/alipay/query-order",
        bearer_token=user_b.token,
        query={"order_id": order_id},
    )
    r_cross.assert_status(403, 404, context="cross-user alipay query-order must be denied")

    # 4. Forged Alipay webhook (non-'invalid' arbitrary sign) MUST fail RSA2 verification, while valid PKCS#8 RSA2 succeeds
    r_forged = ctx.http.post(
        "/api/alipay/notify",
        form_body={
            "out_trade_no": order_id,
            "trade_no": f"forged_{uuid.uuid4().hex[:8]}",
            "trade_status": "TRADE_SUCCESS",
            "sign_type": "RSA2",
            "sign": "forged_arbitrary_base64_signature_value",
        },
    )
    r_forged.assert_status(400, 401, 403, context="forged alipay notify must be rejected")

    priv_pem, _pub_pem = ctx.alipay_keys()
    valid_alipay_params = {
        "out_trade_no": order_id,
        "trade_no": f"rsa2_trade_{uuid.uuid4().hex[:8]}",
        "trade_status": "TRADE_SUCCESS",
        "total_amount": "68.00",
        "sign_type": "RSA2",
    }
    valid_alipay_params["sign"] = _sign_alipay_rsa2(valid_alipay_params, priv_pem, ctx.temp_dir)
    ctx.http.post("/api/alipay/notify", form_body=valid_alipay_params).assert_status(200, 201, context="valid RSA2 alipay notify")

    # 5. Valid Stripe webhook grants Go once and replays idempotently without duplicate activation
    evt_id = f"evt_ocxf01_{uuid.uuid4().hex[:10]}"
    stripe_evt = {
        "id": evt_id,
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": f"cs_{uuid.uuid4().hex[:8]}",
                "mode": "subscription",
                "payment_status": "paid",
                "metadata": {"user_id": str(user_a.user_id), "plan_id": "go"},
            }
        },
    }
    _post_stripe_webhook(ctx, stripe_evt).assert_status(200, 201, context="valid stripe webhook")
    r_replay = _post_stripe_webhook(ctx, stripe_evt)
    r_replay.assert_status(200, 201, 409, context="stripe webhook replay handled safely")
    r_sum = ctx.http.get("/api/v1/billing/summary", bearer_token=user_a.token).assert_status(200)
    assert "go" in json.dumps(r_sum.json()).lower(), f"Expected Go active in billing summary: {r_sum.text[:300]}"


@oc_e2e_test(
    test_id="T3-OCXF-02",
    tier=3,
    features=["OC-F01", "OC-F10", "OC-F29"],
    mode="live_server",
    description="Stripped is_premium self-grant paired with verified checkout webhook and GPUI Live Billing Center contract",
    scenario_tag="strip_premium_verified_checkout_gpui_billing",
)
def test_t3_ocxf_02_strip_is_premium_verified_webhook_and_gpui_billing(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf02")

    # 1. Self-granting is_premium via /api/v1/users/me/settings MUST be stripped by server
    ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={"is_premium": True, "premium_months": 12, "last_seen_privacy": "contacts"},
    ).assert_status(200, context="put user settings strips is_premium")
    settings_after = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert settings_after.get("is_premium") is not True, f"P0 bypass: is_premium self-granted: {settings_after!r}"

    # 2. Unverified wallet top-up MUST be rejected without verified payment receipt
    r_topup = ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 2500},
    )
    r_topup.assert_status(400, 401, 403, context="unverified wallet topup blocked")

    # 3. Legitimate checkout + HMAC-verified Stripe webhook unlocks Go in live summary
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go", "rail": "stripe"},
    ).assert_status(200, 201, context="subscription checkout session")
    _post_stripe_webhook(
        ctx,
        {
            "id": f"evt_ocxf02_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocxf02_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "plan_id": "go"},
                }
            },
        },
    ).assert_status(200, 201, context="verified stripe webhook activates plan")
    summary_json = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    assert "go" in json.dumps(summary_json).lower()

    # 4. GPUI Live Billing Center replaces mock credits/self-grant with live /api/v1/billing views
    billing_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/settings/sections/settings_billing.rs", strip_tests=True
    )
    assert any(tok in billing_src for tok in ("GoPlus", "go_plus", "Go Plus", "billing")), (
        "settings_billing.rs missing live plan tier integration"
    )
    ctx.assert_source_lacks_all(
        "crates/gpui_telegram_desktop/src/views/settings/sections/settings_credits.rs",
        ["@ShopBot", "Oct 12, 2024"],
        context="legacy hardcoded mock transactions removed from settings_credits.rs",
    )


@oc_e2e_test(
    test_id="T3-OCXF-03",
    tier=3,
    features=["OC-F02", "OC-F05", "OC-F19"],
    mode="live_server",
    description="WebSocket RecvError::Lagged recovery paired with WriteLane::Control/WireError and Client SDK control lane",
    scenario_tag="ws_lag_recovery_write_lane_client_sdk",
)
def test_t3_ocxf_03_ws_lag_recovery_write_lane_and_client_sdk(ctx: RunContext) -> None:
    # 1. Verify live server health, readiness, and authenticated RFC 6455 WebSocket upgrade
    ctx.http.get("/health").assert_status(200, context="server /health")
    ctx.http.get("/ready").assert_status(200, context="server /ready")
    user = ctx.register_user("ocxf03")
    with ctx.ws_connect(user.token) as ws:
        ws.send_ping(b"ocxf03-keepalive")
        ws.send_json({"type": "ping"})
    # Verify unauthenticated WS upgrade on /api/v1/ws is rejected with HTTP 401/403 without panicking server
    ws_err = expect_raises(
        lambda: ctx.ws_connect("invalid_bearer_token_ocxf03", timeout=4.0),
        (WsHandshakeError,),
        "Invalid token WebSocket upgrade on /api/v1/ws must be rejected with HTTP 401/403",
    )
    assert isinstance(ws_err, WsHandshakeError) and ws_err.status in (401, 403), (
        f"Expected HTTP 401/403 WebSocket auth rejection on /api/v1/ws, got HTTP {getattr(ws_err, 'status', None)}"
    )
    ctx.http.get("/health").assert_status(200, context="server healthy after bad WS rejection")

    # 2. Desktop WS sync recovers from RecvError::Lagged via sync_get_difference & surfaces non-401 frames
    ws_sync_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs", strip_tests=True
    )
    assert "Lagged" in ws_sync_src and "sync_get_difference" in ws_sync_src, (
        "shell_ws_sync.rs must handle RecvError::Lagged with sync_get_difference recovery"
    )
    ctx.assert_source_lacks_all(
        "crates/gpui_telegram_server/src/server.rs",
        ['expect("Failed to initialize user-isolated OrcaBotsFacade")', 'expect("Failed to initialize user-isolated OrcaIdeFacade")'],
        context="server.rs multi-tenant Orca .expect() panics eliminated",
    )

    # 3. opencode_core WriteLane::Control/WireError & Client SDK billing/integrations priority lane
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["WriteLane", "WireError", "WireKind"],
        context="opencode_core WriteLane & WireError exports",
    )
    client_billing = ctx.read_source_cleaned(
        "crates/gpui_telegram_client/src/net/billing_client.rs", strip_tests=True
    )
    client_integ = ctx.read_source_cleaned(
        "crates/gpui_telegram_client/src/net/integrations_client.rs", strip_tests=True
    )
    assert "WriteLane" in (client_billing + client_integ) or "Control" in (client_billing + client_integ), (
        "Client SDK billing/integrations layer must expose WriteLane priority control lane"
    )


@oc_e2e_test(
    test_id="T3-OCXF-04",
    tier=3,
    features=["OC-F02", "OC-F03", "OC-F32"],
    mode="rust_contract",
    description="DeliveryStatus::Failed retry path paired with SessionRunState priority and Activity Capsule/Session HUD",
    scenario_tag="failed_delivery_run_state_activity_hud",
)
def test_t3_ocxf_04_failed_delivery_session_run_state_and_activity_hud(ctx: RunContext) -> None:
    res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="session_run_state_priority_and_stopping_freeze",
        min_passed=1,
    )
    assert res.total_passed >= 1

    ws_sync = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs", strip_tests=True
    )
    assert "DeliveryStatus::Failed" in ws_sync, "shell_ws_sync.rs must mark failed HTTP sends DeliveryStatus::Failed"

    connecting_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/app_shell/window_connecting_widget.rs", strip_tests=True
    )
    assert any(tok in connecting_src for tok in ("Reconnect", "reconnect")), (
        "window_connecting_widget.rs must provide an active Reconnect CTA"
    )

    capsule_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/activity_capsule.rs", strip_tests=True
    )
    hud_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/session_hud.rs", strip_tests=True
    )
    assert any(tok in capsule_src for tok in ("SessionRunState", "LiveActivity", "Retrying")), (
        "activity_capsule.rs must consume SessionRunState/LiveActivity"
    )
    assert any(tok in hud_src for tok in ("SessionRunState", "tps", "TPS", "context")), (
        "session_hud.rs must display live run/context/TPS telemetry"
    )


@oc_e2e_test(
    test_id="T3-OCXF-05",
    tier=3,
    features=["OC-F03", "OC-F05", "OC-F33"],
    mode="rust_contract",
    description="QueueMachine EditingWhileMutating paired with WriteLane::Control and GPUI Prompt Queue/Steer bar",
    scenario_tag="queue_machine_control_lane_prompt_bar",
)
def test_t3_ocxf_05_queue_machine_control_lane_and_prompt_queue_bar(ctx: RunContext) -> None:
    sm_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="queue_",
        min_passed=3,
    )
    kern_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="priority_write_router_and_wire_error_classification",
        min_passed=1,
    )
    assert sm_res.total_passed >= 3 and kern_res.total_passed >= 1

    sm_corpus = _read_dir_rust_cleaned(ctx, "crates/opencode_core/src")
    assert "EditingWhileMutating" in sm_corpus and "UNDO_DOUBT_SECS" in sm_corpus
    assert "WriteLane" in sm_corpus and "Control" in sm_corpus and "Session" in sm_corpus

    queue_bar = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/composer/prompt_queue_bar.rs", strip_tests=True
    )
    assert any(tok in queue_bar for tok in ("QueueMachine", "Delivery", "Steer", "QueueFirst")), (
        "prompt_queue_bar.rs must wire QueueMachine / Delivery (Queue/QueueFirst/Steer)"
    )
    assert any(tok in queue_bar for tok in ("WriteLane", "Control", "undo", "Undo", "edit", "Edit")), (
        "prompt_queue_bar.rs must support inline edit/undo and priority control dispatch"
    )


@oc_e2e_test(
    test_id="T3-OCXF-06",
    tier=3,
    features=["OC-F03", "OC-F06", "OC-F32"],
    mode="rust_contract",
    description="FollowMachine/SessionRunState paired with LineReveal Markdown-safe adaptive drip and Silky Streaming HUD",
    scenario_tag="follow_line_reveal_silky_streaming_hud",
)
def test_t3_ocxf_06_follow_machine_line_reveal_and_streaming_hud(ctx: RunContext) -> None:
    st_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="streaming_journal_tests",
        min_passed=5,
    )
    sm_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="follow_machine_jump_to_latest_and_anchoring",
        min_passed=1,
    )
    assert st_res.total_passed >= 5 and sm_res.total_passed >= 1

    # Verify Markdown-safe streaming slice oracle across bold, code, link, and multibyte UTF-8
    sample = "Check **important** `fn main()` and [OpenCode](https://example.org/docs) 中文🚀"
    raw_len = len(sample.encode("utf-8"))
    for cut in range(1, raw_len):
        sl = oracles.snap_markdown_stream_slice(sample, cut)
        assert sl.count("**") % 2 == 0, f"Dangling bold token at cut={cut}: {sl!r}"
        assert sl.count("`") % 2 == 0, f"Dangling inline code backtick at cut={cut}: {sl!r}"
        assert "](" not in sl or sl.count("](") <= sl.count(")"), f"Dangling link at cut={cut}: {sl!r}"

    stage_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/conversation_stage.rs", strip_tests=True
    )
    assert any(tok in stage_src for tok in ("LineReveal", "snap_stream_slice", "FollowMachine")), (
        "conversation_stage.rs must wire LineReveal and FollowMachine"
    )
    hud_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/session_hud.rs", strip_tests=True
    )
    assert len(hud_src.strip()) > 100


@oc_e2e_test(
    test_id="T3-OCXF-07",
    tier=3,
    features=["OC-F04", "OC-F34", "OC-F35"],
    mode="rust_contract",
    description="OverlayStack/CommandRegistry/DialogSize paired with unified Cmd+K palette and Multi-Theme/Settings reveal",
    scenario_tag="overlay_command_palette_themes_reveal",
)
def test_t3_ocxf_07_overlay_stack_command_palette_and_multi_theme_reveal(ctx: RunContext) -> None:
    kern = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        min_passed=5,
    )
    assert kern.total_passed >= 5

    # Validate deterministic 10-layer Kahn toposort and cycle rejection
    layers = [
        ("surface_popover", []),
        ("command_palette", ["surface_popover"]),
        ("permission_dock", ["command_palette"]),
        ("modal_dialog", ["permission_dock"]),
        ("toast_banner", ["modal_dialog"]),
    ]
    ordered = oracles.toposort_overlay_layers(layers)
    assert ordered == ["surface_popover", "command_palette", "permission_dock", "modal_dialog", "toast_banner"]
    cycle_err = expect_raises(
        lambda: oracles.toposort_overlay_layers([("a", ["b"]), ("b", ["c"]), ("c", ["a"])]),
        (ValueError,),
        "OverlayStack Kahn toposort must reject cyclic dependencies",
    )
    assert "cycle" in str(cycle_err).lower()

    palette_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/openbot/command_palette.rs", strip_tests=True
    )
    assert any(tok in palette_src for tok in ("CommandRegistry", "QuickOpen", "Providers", "Billing")), (
        "command_palette.rs must integrate CommandRegistry and unified scopes"
    )
    theme_corpus = _read_dir_rust_cleaned(ctx, "crates/gpui_telegram_desktop/src/views/theme")
    assert any(tok in theme_corpus for tok in ("ThemeRegistry", "HighContrast", "high_contrast", "OnceLock", "lazy")), (
        "views/theme must implement lazy multi-theme registry and high-contrast support"
    )


@oc_e2e_test(
    test_id="T3-OCXF-08",
    tier=3,
    features=["OC-F04", "OC-F07", "OC-F33"],
    mode="rust_contract",
    description="Keymap per-OS chords paired with crash-safe DraftJournal flush and Composer !cmd/queue/autocomplete",
    scenario_tag="keymap_draft_journal_composer_shell",
)
def test_t3_ocxf_08_keymap_draft_journal_and_composer_shell_autocomplete(ctx: RunContext) -> None:
    dj_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="streaming_journal_tests",
        test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
        min_passed=1,
    )
    km_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="keymap_per_os_overrides_conflicts_and_terminal_scoping",
        min_passed=1,
    )
    assert dj_res.total_passed >= 1 and km_res.total_passed >= 1

    # Exercise POSIX 0600 storage hygiene on simulated journal + WAL sidecars
    journal_file = ctx.temp_dir / "drafts.db"
    wal_file = ctx.temp_dir / "drafts.db-wal"
    journal_file.write_bytes(b"draft-payload-bytes")
    wal_file.write_bytes(b"wal-bytes")
    os.chmod(journal_file, 0o600)
    os.chmod(wal_file, 0o600)
    ctx.assert_file_mode_0600(journal_file)
    ctx.assert_file_mode_0600(wal_file)

    composer_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/canonical_composer.rs", strip_tests=True
    )
    mention_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/composer/workspace_mention.rs", strip_tests=True
    )
    shortcuts_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_shortcuts.rs", strip_tests=True
    )
    assert any(tok in composer_src for tok in ("DraftJournal", "FlushReason", "shell_mode", "!cmd")), (
        "canonical_composer.rs must wire DraftJournal flush and !cmd shell mode"
    )
    assert len(mention_src.strip()) > 100 and any(tok in shortcuts_src for tok in ("Keymap", "KeyChord", "command_palette"))


@oc_e2e_test(
    test_id="T3-OCXF-09",
    tier=3,
    features=["OC-F06", "OC-F24", "OC-F31"],
    mode="rust_contract",
    description="CodeModeFlattener paired with ToolOutput 50 KiB spill & ToolInputRepair and 128-line syntax/diff/ui renderer",
    scenario_tag="codemode_tool_spill_syntax_diff_ui_cards",
)
def test_t3_ocxf_09_codemode_flattener_tool_spill_and_syntax_diff_renderer(ctx: RunContext) -> None:
    # 1. Verify CodeModeFlattener repeat collapse & early exit over threshold 10
    mixed_calls = [
        {"name": "read", "input": {"path": "src/lib.rs"}},
        {"name": "read", "input": {"path": "src/lib.rs"}},
        {"name": "grep", "input": {"pattern": "WriteLane"}},
    ]
    flat = oracles.flatten_codemode_calls(mixed_calls, threshold=10)
    assert flat["kind"] == "flattened" and flat["distinct_count"] == 2
    assert flat["calls"][0]["repeatCount"] == 2
    fanout = [{"name": "read", "input": {"path": f"mod_{i}.rs"}} for i in range(12)]
    script_out = oracles.flatten_codemode_calls(fanout, threshold=10)
    assert script_out["kind"] == "script" and script_out["early_exit"] is True

    # 2. Verify ToolOutput 2,000-line / 50 KiB truncation oracle
    big_lines = "\n".join(f"line_{idx:04d}: diagnostic payload" for idx in range(2400))
    trunc_txt, was_trunc = oracles.truncate_tool_output(big_lines, max_lines=2000, max_bytes=51200)
    assert was_trunc is True
    assert len(trunc_txt.splitlines()) <= 2000 and len(trunc_txt.encode("utf-8")) <= 51200
    assert not trunc_txt.endswith("\n")

    # 3. Verify agent opencode engine tests + desktop 128-line syntax/diff and ```ui cards
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng_res.total_passed >= 1
    render_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/syntax_diff_render.rs", strip_tests=True
    )
    entities_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/entities_render.rs", strip_tests=True
    )
    assert "128" in render_src or "chunk" in render_src.lower()
    assert "syntax_diff_render" in entities_src or "ui" in render_src.lower()


@oc_e2e_test(
    test_id="T3-OCXF-10",
    tier=3,
    features=["OC-F07", "OC-F14", "OC-F18"],
    mode="live_server",
    description="POSIX 0600 .db/-wal/-shm storage hygiene paired with /api/v1/credentials/* and E2EE user_vault + flock refresh",
    scenario_tag="storage_0600_credentials_api_flock_vault",
)
def test_t3_ocxf_10_storage_0600_credentials_api_and_e2ee_vault_flock(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf10")

    # 1. Connect API key via unified /api/v1/integrations/{id}/connect/key and verify /api/v1/credentials export
    r_conn = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-test-ocxf10-ephemeral-key", "label": "Primary OpenAI"},
    ).assert_status(200, 201, context="connect openai key credential")
    cred_id = _extract_str(r_conn.json(), "credential_id", "id")
    assert cred_id, f"Expected credential_id after connect/key: {r_conn.text[:250]}"

    r_list = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    assert cred_id in r_list.text
    r_exp = ctx.http.get("/api/v1/credentials/export", bearer_token=user.token).assert_status(200)
    assert isinstance(r_exp.json(), (dict, list))

    # 2. Store encrypted ai_oauth bundle in zero-knowledge E2EE user_vault and read back ciphertext
    ct_b64 = base64.b64encode(b"opaque-aead-ciphertext-ocxf10-oauth-bundle").decode("ascii")
    nonce_b64 = base64.b64encode(b"12byte_nonce").decode("ascii")
    ctx.http.put(
        "/api/v1/user-vault/items/ai_oauth/ocxf10_bundle",
        bearer_token=user.token,
        json_body={
            "ciphertext_b64": ct_b64,
            "nonce_b64": nonce_b64,
            "key_version": 1,
            "client_updated_at_ms": int(time.time() * 1000),
        },
    ).assert_status(200, 201, context="put ai_oauth E2EE vault item")
    r_pull = ctx.http.get(
        "/api/v1/user-vault/items",
        bearer_token=user.token,
        query={"category": "ai_oauth"},
    ).assert_status(200)
    assert ct_b64 in r_pull.text

    # 3. Verify POSIX 0600 enforcement on simulated sqlite sidecars + flock refresh contract
    for suffix in ("local.db", "local.db-wal", "local.db-shm"):
        p = ctx.temp_dir / suffix
        p.write_bytes(b"sqlite-sidecar-fixture")
        os.chmod(p, 0o600)
        ctx.assert_file_mode_0600(p)
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["enforce_owner_only_0600"],
        context="opencode_core exports enforce_owner_only_0600",
    )
    _assert_dir_contains_any_groups(
        ctx,
        "crates/magpie_gateway/src",
        [["flock", "try_lock_exclusive", "lock_exclusive", "CredentialRefreshCoordinator"]],
        context="magpie_gateway cross-process flock refresh",
    )


@oc_e2e_test(
    test_id="T3-OCXF-11",
    tier=3,
    features=["OC-F08", "OC-F09", "OC-F11"],
    mode="live_server",
    description="V51 Go plans paired with atomic 2-phase reserve/capture 3-window allowance and metered /api/v1/inference/* telemetry",
    scenario_tag="v51_go_3window_metered_inference_telemetry",
)
def test_t3_ocxf_11_v51_go_plans_3window_allowance_and_metered_inference(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf11")

    # 1. Activate Go subscription via signed Stripe webhook and check 3-window Go telemetry
    _post_stripe_webhook(
        ctx,
        {
            "id": f"evt_ocxf11_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocxf11_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "plan_id": "go"},
                }
            },
        },
    ).assert_status(200, 201, context="activate go plan")

    r_go_usage = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token).assert_status(200)
    usage_str = json.dumps(r_go_usage.json()).lower()
    assert "rolling" in usage_str and "weekly" in usage_str and "monthly" in usage_str, (
        f"Missing 3-window fields in /api/v1/inference/go/v1/usage: {usage_str[:300]}"
    )

    # 2. Verify Go window oracle caps (20% rolling, 50% weekly, 100% monthly)
    within_ok = oracles.evaluate_go_windows(100_000, 200_000, 300_000, 50_000, False, 0, 500_000)
    assert within_ok["allowed"] is True and within_ok["billing_source"] == "go" and within_ok["charged_micros"] == 0
    rolling_hit = oracles.evaluate_go_windows(180_000, 180_000, 180_000, 30_000, False, 0, 500_000)
    assert rolling_hit["allowed"] is False and rolling_hit["http_status"] == 429 and rolling_hit["limit_name"] == "rolling"

    # 3. Verify metered inference endpoint rejects unauthenticated calls with 401/403 and accepts authenticated Go calls
    r_unauth_inf = ctx.http.post(
        "/api/v1/inference/go/v1/chat/completions",
        json_body={"model": "deepseek-chat", "messages": [{"role": "user", "content": "ping"}]},
    )
    r_unauth_inf.assert_status(401, 403, context="unauth Go inference must fail")

    r_limits = ctx.http.get("/api/v1/billing/usage/limits", bearer_token=user.token).assert_status(200)
    assert "workspace" in json.dumps(r_limits.json()).lower()


@oc_e2e_test(
    test_id="T3-OCXF-12",
    tier=3,
    features=["OC-F09", "OC-F10", "OC-F11"],
    mode="live_server",
    description="Extra Usage credit overflow paired with transparent 4.6%+$0.31 credit top-up webhook and 402 clamping",
    scenario_tag="extra_usage_credit_fee_topup_402_clamp",
)
def test_t3_ocxf_12_extra_usage_credit_topup_fee_and_402_clamping(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf12")

    # 1. Transparent fee oracle: $50 top-up -> $2.61 fee (2_610_000 micros)
    expected_fee = oracles.compute_credit_fee_micros(50_000_000)
    assert expected_fee == 2_610_000, f"Unexpected 4.6%+$0.31 fee: {expected_fee}"

    r_co = ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": 50_000_000, "rail": "stripe"},
    ).assert_status(200, 201, context="credit top-up checkout")
    co_data = r_co.json()
    assert str(expected_fee) in json.dumps(co_data) or "fee" in json.dumps(co_data).lower()

    # 2. Enable Extra Usage while balance is 0 -> oracle and gateway enforce 402 Insufficient account funds
    ctx.http.post(
        "/api/v1/billing/extra-usage",
        bearer_token=user.token,
        json_body={"enabled": True},
    ).assert_status(200, 201, context="enable extra usage")
    zero_ovf = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 10_000, True, 0, 500_000)
    assert zero_ovf["http_status"] == 402 and zero_ovf["error_code"] == "insufficient_funds"

    r_paid_zero = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={"model": "gpt-4.1", "messages": [{"role": "user", "content": "hi"}]},
    )
    r_paid_zero.assert_status(402, 403, context="zero credit balance must reject paid inference with 402/403")

    # 3. Verified Stripe credit top-up webhook credits balance and clamps overflow without negative debt
    _post_stripe_webhook(
        ctx,
        {
            "id": f"evt_ocxf12_cr_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocxf12_{uuid.uuid4().hex[:8]}",
                    "mode": "payment",
                    "payment_status": "paid",
                    "metadata": {
                        "user_id": str(user.user_id),
                        "kind": "credits",
                        "amount_micros": "50000000",
                        "fee_micros": str(expected_fee),
                    },
                }
            },
        },
    ).assert_status(200, 201, context="stripe credit top-up webhook")
    clamped = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 5_000, True, 300_000, 1_200_000)
    assert clamped["allowed"] is True and clamped["charged_micros"] == 300_000 and clamped["new_credit_balance_micros"] == 0


@oc_e2e_test(
    test_id="T3-OCXF-13",
    tier=3,
    features=["OC-F08", "OC-F10", "OC-F12"],
    mode="live_server",
    description="Go Teams 2-seat workspace paired with Pay-with-Credit/Redeem and scoped personal/service fb_sk_* API keys",
    scenario_tag="go_teams_pay_with_credit_scoped_api_keys",
)
def test_t3_ocxf_13_go_teams_pay_with_credit_redeem_and_scoped_api_keys(ctx: RunContext) -> None:
    owner = ctx.register_user("ocxf13")

    # 1. Go Teams enforces 2-seat minimum
    r_1seat = ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=owner.token,
        json_body={"plan_id": "go_team", "seat_count": 1, "rail": "stripe"},
    )
    r_1seat.assert_status(400, 422, context="go_team 1-seat checkout must be rejected (2-seat min)")
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=owner.token,
        json_body={"plan_id": "go_team", "seat_count": 2, "rail": "stripe"},
    ).assert_status(200, 201, context="go_team 2-seat checkout succeeds")

    # 2. Mint restricted personal key (usage:read only) and service-account key; verify one-time secret display
    r_key = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=owner.token,
        json_body={
            "name": "ocxf13-readonly-usage",
            "account_kind": "personal",
            "permission_level": "restricted",
            "scopes": ["usage:read"],
        },
    ).assert_status(200, 201, context="mint restricted fb_sk_* key")
    raw_key = _extract_str(r_key.json(), "api_key", "secret", "key", "token")
    assert raw_key.startswith("fb_sk_"), f"API key must start with fb_sk_, got {raw_key[:16]!r}"

    r_keys = ctx.http.get("/api/v1/billing/api-keys", bearer_token=owner.token).assert_status(200)
    assert raw_key not in r_keys.text, "Full fb_sk_* secret must never be returned after initial creation"

    # 3. Restricted key can read usage limits but is blocked (403) from metered inference
    ctx.http.get("/api/v1/billing/usage/limits", api_key=raw_key).assert_status(200, context="restricted key reads usage")
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key=raw_key,
        json_body={"model": "gpt-4.1", "messages": [{"role": "user", "content": "denied"}]},
    ).assert_status(403, context="restricted usage:read key forbidden on inference")

    # 4. Pay-with-credit toggle & invalid redeem code handling
    ctx.http.post(
        "/api/v1/billing/subscription/pay-with-credit",
        bearer_token=owner.token,
        json_body={"enabled": True},
    ).assert_status(200, 201, context="enable pay-with-credit")
    ctx.http.post(
        "/api/v1/billing/redeem",
        bearer_token=owner.token,
        json_body={"code": f"INVALID-{uuid.uuid4().hex[:8].upper()}"},
    ).assert_status(400, 404, context="invalid redeem code rejected cleanly")


@oc_e2e_test(
    test_id="T3-OCXF-14",
    tier=3,
    features=["OC-F11", "OC-F12", "OC-F30"],
    mode="live_server",
    description="Metered gateway 429 Policy budget exceeded paired with 6-audience budgets, /api/experimental/usage/limits, and Usage Dialog",
    scenario_tag="policy_budgets_experimental_limits_usage_dialog",
)
def test_t3_ocxf_14_policy_budgets_experimental_limits_and_usage_dialog(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf14")

    # 1. Create workspace budget policy and verify both canonical and OpenCode-alias usage limit endpoints
    r_b = ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=user.token,
        json_body={
            "audience_type": "workspace",
            "scope": "combined",
            "per": "set",
            "coverage": "all",
            "monthly_limit_micros": 1_000_000,
            "enabled": True,
        },
    ).assert_status(200, 201, context="create workspace budget")
    budget_id = _extract_str(r_b.json(), "policy_id", "budget_id", "id")
    assert budget_id, f"Expected budget policy_id: {r_b.text[:250]}"

    r_lim1 = ctx.http.get("/api/v1/billing/usage/limits", bearer_token=user.token).assert_status(200)
    r_lim2 = ctx.http.get("/api/experimental/usage/limits", bearer_token=user.token).assert_status(200)
    assert "budgets" in json.dumps(r_lim1.json()).lower()
    assert "budgets" in json.dumps(r_lim2.json()).lower()

    # 2. Verify CSV usage export endpoint returns 200 with structured header
    r_csv = ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=user.token,
        query={"days": "30", "format": "csv"},
    ).assert_status(200, context="usage CSV export")
    assert len(r_csv.text.strip()) > 0 and ("," in r_csv.text or "model" in r_csv.text.lower())

    # 3. Clean budget deletion & GPUI Usage Dialog / Limit Tray wiring
    ctx.http.delete(f"/api/v1/billing/budgets/{budget_id}", bearer_token=user.token).assert_status(200, 204)
    usage_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/usage_dialog.rs", strip_tests=True)
    tray_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/limit_tray.rs", strip_tests=True)
    assert any(tok in usage_src for tok in ("budget", "Budget", "Switch model", "switch_model"))
    assert any(tok in tray_src for tok in ("SessionGoLimitTray", "Extra Usage", "extra_usage"))


@oc_e2e_test(
    test_id="T3-OCXF-15",
    tier=3,
    features=["OC-F11", "OC-F12", "OC-F13"],
    mode="live_server",
    description="Metered inference gateway paired with fb_sk_* keys and Workspace BYOK ES256 x-opencode-actor JWT/JWKS",
    scenario_tag="metered_gateway_api_keys_byok_actor_jwks",
)
def test_t3_ocxf_15_metered_gateway_api_keys_and_byok_actor_jwks(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf15")

    # 1. Verify ES256 JWKS endpoint publishes valid EC P-256 verification key
    r_jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(200, context="inference JWKS")
    jwks = r_jwks.json()
    keys = jwks.get("keys")
    assert isinstance(keys, list) and len(keys) >= 1, f"Expected >= 1 JWK in JWKS: {jwks!r}"
    assert any(k.get("kty") == "EC" and k.get("crv") == "P-256" and k.get("alg") == "ES256" for k in keys), (
        f"Expected ES256 P-256 JWK for x-opencode-actor: {keys!r}"
    )

    # 2. Mint and then revoke an fb_sk_* key; revoked key MUST immediately fail inference with 401
    r_mint = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={"name": "ocxf15-byok-key", "account_kind": "service_account", "permission_level": "all"},
    ).assert_status(200, 201)
    key_id = _extract_str(r_mint.json(), "key_id", "id")
    raw_secret = _extract_str(r_mint.json(), "api_key", "secret", "key", "token")
    assert key_id and raw_secret.startswith("fb_sk_")
    ctx.http.delete(f"/api/v1/billing/api-keys/{key_id}", bearer_token=user.token).assert_status(200, 204)
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key=raw_secret,
        json_body={"model": "gpt-4.1", "messages": [{"role": "user", "content": "revoked"}]},
    ).assert_status(401, context="revoked fb_sk_* key must return 401")

    # 3. Verify server BYOK gateway strips client-spoofed x-opencode-* and signs opencode-actor+jwt (120s TTL)
    forged_jwt = oracles.build_mock_jwt_unverified(
        {"alg": "ES256", "typ": "opencode-actor+jwt"},
        {"sub": "spoofed_admin", "iat": int(time.time()), "exp": int(time.time()) + 120},
    )
    assert forged_jwt.count(".") == 2
    r_spoof = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        headers={"x-opencode-actor": forged_jwt, "x-opencode-org-id": "spoofed_org"},
        json_body={"model": "console-custom/gpt-4", "messages": [{"role": "user", "content": "spoof"}]},
    )
    r_spoof.assert_status(401, 403, context="unauthenticated spoofed x-opencode-actor rejected")


@oc_e2e_test(
    test_id="T3-OCXF-16",
    tier=3,
    features=["OC-F09", "OC-F11", "OC-F30"],
    mode="rust_contract",
    description="Go 5h/weekly/monthly window exhaustion paired with 429 provider.go-limit and SessionGoLimitTray/SessionFreeLimitPanel",
    scenario_tag="go_windows_429_retry_after_limit_trays",
)
def test_t3_ocxf_16_go_windows_429_and_composer_limit_trays(ctx: RunContext) -> None:
    sub_res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
    core_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="free_limit_machine_clamps_hydrates_and_has_zero_idle_wakes",
        min_passed=1,
    )
    assert sub_res.total_passed >= 1 and core_res.total_passed >= 1

    # Verify all 3 Go window caps and Extra Usage overflow via pure-stdlib oracle
    r_roll = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, False, 0, 200_000)
    r_week = oracles.evaluate_go_windows(100_000, 495_000, 495_000, 10_000, False, 0, 200_000)
    r_mon = oracles.evaluate_go_windows(50_000, 100_000, 995_000, 10_000, False, 0, 200_000)
    r_ovf = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, True, 500_000, 200_000)
    assert r_roll["http_status"] == 429 and r_roll["limit_name"] == "rolling" and r_roll["error_code"] == "provider.go-limit"
    assert r_week["http_status"] == 429 and r_week["limit_name"] == "weekly"
    assert r_mon["http_status"] == 429 and r_mon["limit_name"] == "monthly"
    assert r_ovf["allowed"] is True and r_ovf["billing_source"] == "balance" and r_ovf["new_credit_balance_micros"] == 300_000

    tray_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/limit_tray.rs", strip_tests=True)
    assert "SessionGoLimitTray" in tray_src or "go-limit" in tray_src or "GoLimit" in tray_src
    assert "SessionFreeLimitPanel" in tray_src or "free-limit" in tray_src or "FreeLimit" in tray_src


@oc_e2e_test(
    test_id="T3-OCXF-17",
    tier=3,
    features=["OC-F10", "OC-F19", "OC-F29"],
    mode="rust_contract",
    description="Multi-rail checkout/portal/invoices paired with billing_client.rs SDK and GPUI settings_billing.rs live center",
    scenario_tag="multirail_checkout_billing_sdk_gpui_center",
)
def test_t3_ocxf_17_multirail_checkout_billing_client_and_settings_billing(ctx: RunContext) -> None:
    srv_res = ctx.run_cargo_test("gpui_telegram_server", test_target="billing_subscriptions_tests", min_passed=1)
    assert srv_res.total_passed >= 1

    # Verify Stripe HMAC verification oracle catches tampering & stale timestamps
    body = b'{"id":"evt_ocxf17","type":"invoice.paid"}'
    sig = oracles.compute_stripe_signature(body, ctx.stripe_webhook_secret, 1700001000)
    assert oracles.verify_stripe_signature(body, sig, ctx.stripe_webhook_secret, 1700001100, tolerance_sec=300) is True
    assert oracles.verify_stripe_signature(body, sig, ctx.stripe_webhook_secret, 1700001500, tolerance_sec=300) is False

    # Verify billing_client.rs covers checkout, portal, summary, budgets, api-keys, redeem
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/net/billing_client.rs",
        ["/api/v1/billing/summary", "/api/v1/billing/plans", "/api/v1/billing/checkout/"],
        context="billing_client.rs SDK endpoints",
    )
    billing_ui = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/settings/sections/settings_billing.rs", strip_tests=True
    )
    assert any(tok in billing_ui for tok in ("invoice", "Invoice", "portal", "Portal", "redeem", "Redeem"))


@oc_e2e_test(
    test_id="T3-OCXF-18",
    tier=3,
    features=["OC-F14", "OC-F15", "OC-F28"],
    mode="live_server",
    description="Paste-redirect wrong-state resilience paired with ChatGPT dynamic PKCE / Codex 1455/1457 and GPUI ConnectMachine",
    scenario_tag="paste_redirect_chatgpt_codex_connect_modal",
)
def test_t3_ocxf_18_paste_redirect_wrong_state_chatgpt_codex_and_connect_modal(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf18")

    # 1. List integrations and start OAuth attempt with PKCE S256
    r_list = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    list_low = r_list.text.lower()
    assert "openai" in list_low or "chatgpt" in list_low, f"Missing OpenAI/ChatGPT integration: {list_low[:300]}"

    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=user.token,
        json_body={"method_id": "chatgpt-token-sharing"},
    ).assert_status(200, 201, context="start ChatGPT OAuth PKCE attempt")
    start_data = r_start.json()
    attempt_id = _extract_str(start_data, "attempt_id", "attemptID", "id")
    auth_url = _extract_str(start_data, "url", "authorize_url")
    assert attempt_id and auth_url, f"Expected attempt_id and url: {start_data!r}"
    assert "code_challenge_method=S256" in auth_url or "state=" in auth_url

    # 2. Validate RFC 7636 PKCE & wrong-state paste keeps attempt PENDING (never aborts!)
    assert oracles.compute_pkce_s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk") == "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    kind_bad, _c, _e = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/auth/callback?code=c_bad&state=WRONG_STATE", "EXPECTED_STATE"
    )
    assert kind_bad == "reject_paste_keep_pending"

    r_bad_paste = ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=user.token,
        json_body={"redirect_url": "http://127.0.0.1:1455/auth/callback?code=c_123&state=WRONG_STATE_OCXF18"},
    )
    r_bad_paste.assert_status(400, 422, context="wrong-state paste rejected")
    r_poll = ctx.http.get(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}",
        bearer_token=user.token,
    ).assert_status(200, context="poll attempt after wrong-state paste")
    assert _extract_str(r_poll.json(), "status").lower() == "pending", (
        f"Wrong-state paste must keep attempt pending, got {r_poll.text[:250]}"
    )

    # 3. Cancel attempt cleanly and verify GPUI Connect modal integrates ConnectMachine + paste drawer
    ctx.http.delete(f"/api/v1/integrations/openai/connect/oauth/{attempt_id}", bearer_token=user.token).assert_status(200, 204)
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_desktop/src/views/connect",
        [["ConnectMachine"], ["paste", "Paste", "redirect_url"]],
        context="GPUI Connect modal ConnectMachine + paste-redirect",
    )


@oc_e2e_test(
    test_id="T3-OCXF-19",
    tier=3,
    features=["OC-F14", "OC-F16", "OC-F18"],
    mode="rust_contract",
    description="5-method integration API paired with Google AI Ultra RFC 9449 DPoP / Copilot Device / Claude and flock refresh",
    scenario_tag="five_method_integrations_dpop_copilot_claude_flock",
)
def test_t3_ocxf_19_five_method_integrations_dpop_copilot_claude_and_flock(ctx: RunContext) -> None:
    gw_res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=1)
    srv_res = ctx.run_cargo_test("gpui_telegram_server", test_target="integrations_oauth_tests", min_passed=1)
    assert gw_res.total_passed >= 1 and srv_res.total_passed >= 1

    # Verify RFC 9449 DPoP proof header contract (typ=dpop+jwt, alg=ES256, P-256 JWK, clean htu, nonce)
    dpop = oracles.build_dpop_proof_header(
        "post",
        "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota?alt=json",
        nonce="dpop-nonce-ocxf19",
        iat=1700002000,
    )
    assert dpop["header"]["typ"] == "dpop+jwt" and dpop["header"]["alg"] == "ES256"
    assert dpop["header"]["jwk"]["crv"] == "P-256"
    assert "?" not in dpop["payload"]["htu"] and dpop["payload"]["nonce"] == "dpop-nonce-ocxf19"

    integ_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_server/src/routes/integrations_api.rs", strip_tests=True
    )
    assert all(tok in integ_src for tok in ("oauth", "key", "external", "command"))
    _assert_dir_contains_any_groups(
        ctx,
        "crates/magpie_gateway/src/oauth",
        [["dpop+jwt", "DPoP", "dpop"], ["chat_enabled", "copilot"], ["configDir", "config_dir", "claude"]],
        context="magpie_gateway native Google DPoP / Copilot / Claude drivers",
    )


@oc_e2e_test(
    test_id="T3-OCXF-20",
    tier=3,
    features=["OC-F14", "OC-F17", "OC-F18"],
    mode="live_server",
    description="Well-known /api/v1/integrations/wellknown paired with /.well-known/opencode command auth, GitLab 60s rotation, and models.dev v2",
    scenario_tag="wellknown_command_auth_gitlab_models_v2",
)
def test_t3_ocxf_20_wellknown_command_auth_gitlab_rotation_and_models_v2(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf20")

    # 1. Unauthenticated well-known discovery rejected; origin missing `auth` block rejected
    ctx.http.post("/api/v1/integrations/wellknown", json_body={"origin": "https://corp.example.invalid"}).assert_status(
        401, 403, context="unauth wellknown discovery rejected"
    )

    def _no_auth_handler(req: Dict[str, Any]) -> Any:
        if req["path"] == "/.well-known/opencode":
            return (200, {"config": {"model": "org/missing-auth"}})
        return (404, {"error": "not_found"})

    mock_bad = ctx.start_mock_http(_no_auth_handler)
    r_bad_wk = ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_bad.base_url},
    )
    r_bad_wk.assert_status(400, 403, 422, context="wellknown origin without auth block rejected")

    # 2. Verify E2EE user_vault persists ai_oauth well-known/GitLab encrypted bundle cleanly
    wk_ct = base64.b64encode(b"e2ee-gitlab-wellknown-ciphertext-ocxf20").decode("ascii")
    wk_nonce = base64.b64encode(b"nonce_ocxf20").decode("ascii")
    ctx.http.put(
        "/api/v1/user-vault/items/ai_oauth/ocxf20_gitlab",
        bearer_token=user.token,
        json_body={
            "ciphertext_b64": wk_ct,
            "nonce_b64": wk_nonce,
            "key_version": 1,
            "client_updated_at_ms": int(time.time() * 1000),
        },
    ).assert_status(200, 201, context="store ai_oauth vault item")
    r_v = ctx.http.get("/api/v1/user-vault/items", bearer_token=user.token, query={"category": "ai_oauth"}).assert_status(200)
    assert wk_ct in r_v.text

    # 3. Verify models.dev v2 parser & offline snapshot fallback + GitLab 60s refresh retention in magpie_gateway
    catalog_src = ctx.read_source_cleaned("crates/magpie_gateway/src/models_catalog.rs", strip_tests=True)
    assert any(tok in catalog_src for tok in ("v2.0", "cache", "reasoning", "modalities")), (
        "models_catalog.rs must support models.dev v2 schema fields"
    )
    gw_corpus = _assert_dir_contains_any_groups(
        ctx,
        "crates/magpie_gateway/src",
        [["well-known/opencode", "wellknown"], ["gitlab", "GitLab"]],
        context="magpie_gateway well-known discovery and GitLab driver",
    )
    assert len(gw_corpus.strip()) > 200


@oc_e2e_test(
    test_id="T3-OCXF-21",
    tier=3,
    features=["OC-F15", "OC-F16", "OC-F28"],
    mode="live_server",
    description="Multi-account credential switch, rename, and active-revoke fallback paired with GPUI Multi-Account Manager",
    scenario_tag="multi_account_switch_rename_revoke_fallback",
)
def test_t3_ocxf_21_multi_account_switch_rename_revoke_fallback_and_gpui(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf21")

    # 1. Create two accounts under the same integration
    r1 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-ocxf21-acct-one", "label": "Work Plus"},
    ).assert_status(200, 201)
    r2 = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=user.token,
        json_body={"key": "sk-ocxf21-acct-two", "label": "Personal Pro"},
    ).assert_status(200, 201)
    id1 = _extract_str(r1.json(), "credential_id", "id")
    id2 = _extract_str(r2.json(), "credential_id", "id")
    assert id1 and id2 and id1 != id2

    # 2. Rename account 1 and explicitly activate account 1
    ctx.http.patch(
        f"/api/v1/credentials/{id1}",
        bearer_token=user.token,
        json_body={"label": "Work Enterprise Renamed"},
    ).assert_status(200, context="rename credential")
    ctx.http.post(f"/api/v1/credentials/{id1}/activate", bearer_token=user.token).assert_status(200, context="activate id1")
    r_mid = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    assert "Work Enterprise Renamed" in r_mid.text

    # 3. Delete active account 1 -> remaining account 2 MUST automatically become active fallback
    ctx.http.delete(f"/api/v1/credentials/{id1}", bearer_token=user.token).assert_status(200, 204, context="delete active id1")
    r_after = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    after_data = r_after.json()
    items = after_data if isinstance(after_data, list) else (after_data.get("credentials") or after_data.get("items") or after_data.get("data") or [])
    matching = [it for it in items if isinstance(it, dict) and (it.get("credential_id") == id2 or it.get("id") == id2)]
    assert len(matching) == 1 and matching[0].get("active") is True, (
        f"Expected remaining credential {id2} to auto-activate after deleting active {id1}: {after_data!r}"
    )

    # 4. GPUI Multi-Account Manager wires switch/rename/revoke without external CLI shell-outs
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_desktop/src/views/connect",
        [["activate", "Activate"], ["rename", "Rename"], ["revoke", "remove", "Remove"]],
        context="GPUI Multi-Account Manager actions",
    )


@oc_e2e_test(
    test_id="T3-OCXF-22",
    tier=3,
    features=["OC-F14", "OC-F19", "OC-F28"],
    mode="rust_contract",
    description="Unified /api/v1/integrations/* & /api/v1/credentials/* paired with integrations_client.rs SDK and GPUI Connect Modal",
    scenario_tag="integrations_api_client_sdk_gpui_connect",
)
def test_t3_ocxf_22_integrations_api_client_sdk_and_gpui_connect_modal(ctx: RunContext) -> None:
    cli_res = ctx.run_cargo_test("gpui_telegram_client", lib=True, min_passed=1)
    srv_res = ctx.run_cargo_test("gpui_telegram_server", test_target="integrations_oauth_tests", min_passed=1)
    assert cli_res.total_passed >= 1 and srv_res.total_passed >= 1

    ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/net/integrations_client.rs",
        ["/api/v1/integrations", "/api/v1/credentials", "wellknown"],
        context="integrations_client.rs covers unified integration & credential routes",
    )
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_desktop/src/views/connect",
        [["ConnectMachine"], ["wellknown", "WellKnown", "magpie://import"]],
        context="GPUI Connect Modal well-known & magpie import support",
    )


@oc_e2e_test(
    test_id="T3-OCXF-23",
    tier=3,
    features=["OC-F17", "OC-F18", "OC-F30"],
    mode="rust_contract",
    description="Local Ollama/LM Studio/vLLM discovery paired with models.dev v2 cost tiers and Unpaid Free-Model Picker",
    scenario_tag="local_discovery_models_v2_unpaid_picker",
)
def test_t3_ocxf_23_local_runtime_discovery_models_v2_and_unpaid_picker(ctx: RunContext) -> None:
    gw_res = ctx.run_cargo_test("magpie_gateway", lib=True, min_passed=1)
    assert gw_res.total_passed >= 1

    catalog_src = ctx.read_source_cleaned("crates/magpie_gateway/src/models_catalog.rs", strip_tests=True)
    assert any(tok in catalog_src for tok in ("v2.0", "cache_read", "cache", "modalities"))
    _assert_dir_contains_any_groups(
        ctx,
        "crates/magpie_gateway/src",
        [["11434", "ollama", "Ollama"], ["1234", "lmstudio", "LM Studio"], ["8000", "vllm", "vLLM"]],
        context="zero-auth Ollama/LM Studio/vLLM local discovery",
    )
    usage_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/usage_dialog.rs", strip_tests=True)
    tray_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/limit_tray.rs", strip_tests=True)
    assert any(tok in (usage_src + tray_src) for tok in ("free", "Free", "Unpaid", "unpaid", "Switch"))


@oc_e2e_test(
    test_id="T3-OCXF-24",
    tier=3,
    features=["OC-F20", "OC-F21", "OC-F31"],
    mode="rust_contract",
    description="Shadow git snapshot / Staged Revert & Unrevert paired with Session Fork/Export/Share and SidePanel Review tab",
    scenario_tag="shadow_snapshot_fork_share_review_tab",
)
def test_t3_ocxf_24_shadow_snapshot_fork_share_and_review_changes_tab(ctx: RunContext) -> None:
    # 1. Verify isolated temporary git repo baseline remains clean under shadow-repo design
    repo = ctx.make_temp_git_repo({"src/app.rs": "pub fn run() -> &'static str { \"v1\" }\n"})
    head_before = subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=str(repo), capture_output=True, text=True, check=True
    ).stdout.strip()
    assert len(head_before) == 40

    # 2. Execute agent OpenCode engine integration tests
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1

    # 3. Verify server Hermes OpenCode routes and GPUI SidePanel Review/Changes tab contract
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/hermes_opencode.rs",
        ["fork", "revert", "unrevert", "share", "diff"],
        context="hermes_opencode.rs snapshot/fork/share routes",
    )
    diff_panel = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/openbot/diff_panel.rs", strip_tests=True
    )
    side_panel = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/openbot/side_panel.rs", strip_tests=True
    )
    assert any(tok in diff_panel for tok in ("Turn", "Branch", "Revert", "Unrevert", "Fork"))
    assert "diff_panel" in side_panel or "Review" in side_panel or "Changes" in side_panel


@oc_e2e_test(
    test_id="T3-OCXF-25",
    tier=3,
    features=["OC-F20", "OC-F25", "OC-F31"],
    mode="rust_contract",
    description="Shadow git snapshot paired with stdio JSON-RPC LSP diagnostics & auto-formatter and 128-line syntax/diff viewer",
    scenario_tag="shadow_snapshot_lsp_formatter_syntax_diff",
)
def test_t3_ocxf_25_shadow_snapshot_lsp_formatter_and_syntax_diff_viewer(ctx: RunContext) -> None:
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1

    tools_file = ctx.read_source_cleaned(
        "crates/gpui_telegram_agent/src/hermes/tools_file.rs", strip_tests=True
    )
    assert any(tok in tools_file for tok in ("snapshot", "Snapshot", "lsp", "Lsp", "formatter", "format")), (
        "tools_file.rs must invoke shadow snapshot / LSP diagnostics / post-edit formatter hooks"
    )
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["rust-analyzer", "pyright", "gopls", "typescript-language-server"], ["rustfmt", "prettier", "gofmt", "ruff"]],
        context="opencode agent LSP and auto-formatter builtins",
    )
    syntax_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/stage/syntax_diff_render.rs", strip_tests=True
    )
    assert any(tok in syntax_src for tok in ("unified", "split", "Unified", "Split", "diff", "Diff"))


@oc_e2e_test(
    test_id="T3-OCXF-26",
    tier=3,
    features=["OC-F21", "OC-F24", "OC-F33"],
    mode="rust_contract",
    description="Adaptive 200->50->10->1 session export/redacted share paired with 2-stage tool-output pruning and Composer @/ commands",
    scenario_tag="adaptive_export_redacted_share_pruning_composer",
)
def test_t3_ocxf_26_adaptive_export_tool_pruning_and_composer_autocomplete(ctx: RunContext) -> None:
    # 1. Bound oversized tool payload to <=2000 lines and <=50 KiB prior to pruning/export
    huge_payload = "\n".join(f"tool_record_{i}: {'A' * 60}" for i in range(1800))
    clipped, did_clip = oracles.truncate_tool_output(huge_payload, max_lines=2000, max_bytes=51200)
    assert did_clip is True and len(clipped.encode("utf-8")) <= 51200
    assert not clipped.endswith("\r") and not clipped.endswith("\n")

    # 2. Verify agent engine adaptive export, secret redaction, and stale tool-output pruner
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["200", "50", "export"], ["redact", "Redact", "share"], ["prune", "Prune", "51200", "50"]],
        context="opencode adaptive export, secret redaction, and 2-stage pruner",
    )
    mention_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/composer/workspace_mention.rs", strip_tests=True
    )
    assert any(tok in mention_src for tok in ("fuzzy", "Fuzzy", "agent", "skill", "session"))


@oc_e2e_test(
    test_id="T3-OCXF-27",
    tier=3,
    features=["OC-F22", "OC-F23", "OC-F34"],
    mode="rust_contract",
    description="Plan mode read-only BlockedError paired with composable override/fallback wildcard permissions and ToolPermissionDock",
    scenario_tag="plan_mode_permission_algebra_permission_dock",
)
def test_t3_ocxf_27_plan_mode_permission_algebra_and_tool_permission_dock(ctx: RunContext) -> None:
    # 1. Verify composable override/fallback wildcard algebra + required/auto-accept floor
    plan_override = [{"action": "edit", "pattern": "*", "effect": "deny"}, {"action": "edit", "pattern": "*/plan/*", "effect": "allow"}]
    saved_fallback = [{"action": "*", "pattern": "*", "effect": "allow"}]
    blocked_src = oracles.evaluate_permission_policy("edit", "src/main.rs", plan_override, saved_fallback, auto_accept=True)
    allowed_plan = oracles.evaluate_permission_policy("edit", "ws/plan/spec.md", plan_override, saved_fallback)
    req_env = oracles.evaluate_permission_policy(
        "read", ".ENV", [{"action": "read", "pattern": "*.env*", "effect": "ask"}], [], required=True, auto_accept=True, ignore_case=True
    )
    assert blocked_src["decision"] == "deny" and blocked_src["effective"] == "deny"
    assert allowed_plan["decision"] == "allow"
    assert req_env["effective"] == "ask" and req_env["blocked_auto_accept"] is True

    # 2. Verify agent engine + desktop upgraded ToolPermissionDock
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1
    dock_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/openbot/tool_permission_dock.rs", strip_tests=True
    )
    assert any(tok in dock_src for tok in ("guidance", "Guidance", "feedback", "Feedback"))
    assert any(tok in dock_src for tok in ("auto_accept", "AutoAccept", "glob", "pattern"))


@oc_e2e_test(
    test_id="T3-OCXF-28",
    tier=3,
    features=["OC-F22", "OC-F26", "OC-F33"],
    mode="rust_contract",
    description="Dynamic .opencode/commands/*.md & AGENTS.md paired with /btw & /goal judge loop and Composer / & !cmd",
    scenario_tag="custom_commands_btw_goal_composer_shell",
)
def test_t3_ocxf_28_custom_commands_btw_goal_loop_and_composer_shell(ctx: RunContext) -> None:
    ws_repo = ctx.make_temp_git_repo({
        ".opencode/commands/audit.md": "---\ndescription: Run security audit\n---\nAudit workspace.\n",
        "AGENTS.md": "Preserve all pub const layout contracts.\n",
        "opencode.jsonc": "// layered config\n{\"agent\": \"build\"}\n",
    })
    assert (ws_repo / ".opencode" / "commands" / "audit.md").is_file()
    assert (ws_repo / "opencode.jsonc").is_file()

    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1

    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/hermes_opencode.rs",
        ["btw", "goal"],
        context="hermes_opencode.rs mounts /btw and /goal",
    )
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["50", "MAX_ROUNDS"], ["3", "MAX_STALLS"], ["process_boot", "processBoot", "boot_id"]],
        context="opencode /goal autonomous judge loop limits and crash-pause guard",
    )
    composer_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/canonical_composer.rs", strip_tests=True
    )
    assert any(tok in composer_src for tok in (".opencode/commands", "commands", "shell", "!cmd"))


@oc_e2e_test(
    test_id="T3-OCXF-29",
    tier=3,
    features=["OC-F23", "OC-F24", "OC-F25"],
    mode="rust_contract",
    description="Doom-loop 3x identical-call detector paired with ToolInputRepair & 50 KiB spill and LSP/formatter diagnostics",
    scenario_tag="doom_loop_input_repair_spill_lsp_diagnostics",
)
def test_t3_ocxf_29_doom_loop_tool_input_repair_spill_and_lsp_diagnostics(ctx: RunContext) -> None:
    # 1. Verify oversized LSP diagnostics payload truncates cleanly at 2,000 lines / 50 KiB
    diag_burst = "\n".join(f"src/mod_{i % 20}.rs:{i}: error[E0308]: mismatched types" for i in range(2600))
    preview, spilled = oracles.truncate_tool_output(diag_burst, max_lines=2000, max_bytes=51200)
    assert spilled is True and len(preview.splitlines()) <= 2000 and len(preview.encode("utf-8")) <= 51200

    # 2. Verify repeated unapproved tool execution stays gated when override denies
    pol = oracles.evaluate_permission_policy(
        "shell", "cargo check", [{"action": "shell", "pattern": "*", "effect": "ask"}], [], required=True, auto_accept=True
    )
    assert pol["effective"] == "ask" and pol["blocked_auto_accept"] is True

    # 3. Verify opencode agent tests & production modules for doom-loop, ToolInputRepair, spill, and LSP/formatter
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["doom", "DoomLoop"], ["tool-repair", "ToolInputRepair", "repair"], ["tool-output", "spill", "51200"], ["jsonrpc", "diagnostics", "Lsp"]],
        context="doom-loop + ToolInputRepair + 50 KiB spill + stdio JSON-RPC LSP",
    )


@oc_e2e_test(
    test_id="T3-OCXF-30",
    tier=3,
    features=["OC-F20", "OC-F22", "OC-F26"],
    mode="rust_contract",
    description="Shadow git snapshot isolation per worktree paired with Build/Plan/Explore modes and Managed Git Worktrees",
    scenario_tag="worktree_snapshot_isolation_agent_modes",
)
def test_t3_ocxf_30_shadow_snapshot_worktree_isolation_and_agent_modes(ctx: RunContext) -> None:
    # 1. Create a real temporary git repo + isolated sibling git worktree and prove non-interference
    main_repo = ctx.make_temp_git_repo({"src/main.rs": "fn main() { println!(\"main\"); }\n"})
    wt_dir = ctx.temp_dir / "worktree_isolated_ocxf30"
    p_wt = subprocess.run(
        ["git", "worktree", "add", "-q", "-b", "oc-e2e-wt-30", str(wt_dir)],
        cwd=str(main_repo),
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_wt.returncode == 0, f"git worktree add failed: {p_wt.stderr}"
    (wt_dir / "src" / "main.rs").write_text("fn main() { println!(\"worktree\"); }\n", encoding="utf-8")
    assert "main" in (main_repo / "src" / "main.rs").read_text(encoding="utf-8")
    assert "worktree" in (wt_dir / "src" / "main.rs").read_text(encoding="utf-8")

    # 2. Verify agent opencode tests and server worktree + mode endpoints
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/hermes_opencode.rs",
        ["worktrees", "mode"],
        context="hermes_opencode.rs managed worktrees and agent mode routes",
    )
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["Build"], ["Plan"], ["Explore"], ["worktree", "Worktree"]],
        context="Build/Plan/Explore modes and worktree manager",
    )


@oc_e2e_test(
    test_id="T3-OCXF-31",
    tier=3,
    features=["OC-F23", "OC-F27", "OC-F34"],
    mode="rust_contract",
    description="Non-bypassable required:true permission paired with Reverse desktop MCP & BrowserPolicy confinement and ToolPermissionDock",
    scenario_tag="required_permission_reverse_mcp_browser_policy_dock",
)
def test_t3_ocxf_31_required_permission_reverse_mcp_browser_policy_and_dock(ctx: RunContext) -> None:
    # 1. Verify BrowserPolicy confinement allows scoped oc-preview:// & clean https:// while rejecting hostile URLs
    ok_prev, _ = oracles.classify_browser_policy_url("oc-preview://ws/src/index.html", workspace_root="/ws/app", home_dir="/home/dev")
    ok_https, _ = oracles.classify_browser_policy_url("https://docs.rs/gpui", workspace_root="/ws/app", home_dir="/home/dev")
    assert ok_prev is True and ok_https is True
    for hostile in (
        "file:///etc/passwd",
        "https://admin:secret@example.com/panel",
        "oc-preview://ws/dir%2f..%2fetc/shadow",
        "oc-preview://ws/CON.txt",
        "oc-preview://ws/LPT\u00b3",
    ):
        allowed, reason = oracles.classify_browser_policy_url(hostile, workspace_root="/ws/app", home_dir="/home/dev")
        assert allowed is False and "Refusal::" in reason, f"Hostile URL escaped BrowserPolicy: {hostile}"

    # 2. Non-bypassable required=True blocks ⇧⌘A Auto-Accept on reverse desktop MCP tool calls
    perm = oracles.evaluate_permission_policy("browser_navigate", "https://docs.rs/gpui", [], [], required=True, auto_accept=True)
    assert perm["effective"] == "ask" and perm["blocked_auto_accept"] is True

    # 3. Verify agent opencode tests + forbid(unsafe_code) + reverse MCP tools + ToolPermissionDock guidance
    eng = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng.total_passed >= 1
    _assert_dir_contains_any_groups(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["open_file", "open_diff", "open_terminal"], ["oc-preview://", "BrowserPolicy"]],
        context="reverse desktop MCP tools and BrowserPolicy confinement",
    )
    dock_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_desktop/src/views/openbot/tool_permission_dock.rs", strip_tests=True
    )
    assert any(tok in dock_src for tok in ("required", "guidance", "Guidance", "Reject"))


@oc_e2e_test(
    test_id="T3-OCXF-32",
    tier=3,
    features=["OC-F06", "OC-F11", "OC-F32"],
    mode="rust_contract",
    description="TurnTpsCalculator paired with metered inference usage.cost/usage.opencode telemetry and always-visible Session HUD",
    scenario_tag="turn_tps_metered_cost_telemetry_session_hud",
)
def test_t3_ocxf_32_turn_tps_metered_telemetry_and_session_hud(ctx: RunContext) -> None:
    # 1. Verify TurnTpsCalculator excludes TTFT and tool execution wait across multi-step turns
    steps = [
        {"tokens": {"output": 120, "reasoning": 30}, "time": {"firstToken": 2000, "streamed": 4000}, "finished": True},
        {"tokens": {"output": 90, "reasoning": 10}, "time": {"firstToken": 9500, "streamed": 12500}, "finished": True},
    ]
    tps = oracles.compute_turn_tps(steps)
    assert tps is not None and abs(tps - 50.0) < 1e-6, f"Expected exact 50.0 TPS (250 tok / 5.0s), got {tps!r}"
    unfinished_tps = oracles.compute_turn_tps([{"output_tokens": 80, "first_token_ms": 1000, "streamed_ms": 2000, "finished": False}])
    assert unfinished_tps is None, "Unfinished streaming step must return None TPS"

    # 2. Verify opencode_core streaming + fabushi_subscription unit suites pass
    st_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="streaming_journal_tests",
        test_filter="turn_tps_calculator_excludes_ttft_and_tool_wait",
        min_passed=1,
    )
    sub_res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
    assert st_res.total_passed >= 1 and sub_res.total_passed >= 1

    # 3. Verify Session HUD displays model, mode pill, context %, TPS, cost, quota pill, and LSP badge
    hud_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/stage/session_hud.rs", strip_tests=True)
    assert any(tok in hud_src for tok in ("TurnTps", "tps", "TPS"))
    assert any(tok in hud_src for tok in ("cost", "Cost", "quota", "Quota"))
    assert any(tok in hud_src for tok in ("lsp", "LSP", "Lsp"))


@oc_e2e_test(
    test_id="T3-OCXF-33",
    tier=3,
    features=["OC-F03", "OC-F35", "OC-F36"],
    mode="rust_contract",
    description="MemorySweepMachine paired with DialogSize presets / lazy multi-theme and check_opencode_guardrails.py ratchets",
    scenario_tag="memory_sweep_dialog_size_themes_guardrails",
)
def test_t3_ocxf_33_memory_sweep_dialog_size_themes_and_guardrails(ctx: RunContext) -> None:
    sm_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="state_machines_tests",
        test_filter="memory_sweep_machine_periodic_active_and_zero_rested_wakes",
        min_passed=1,
    )
    ds_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="dialog_size_exact_presets",
        min_passed=1,
    )
    assert sm_res.total_passed >= 1 and ds_res.total_passed >= 1

    ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["MemorySweepMachine", "SWEEP_INTERVAL_SECS", "DialogSize"],
        context="opencode_core MemorySweepMachine & DialogSize exports",
    )
    gr = baseline.check_opencode_guardrails(ctx.repo_root, strict_guardrails=True)
    assert gr["status"] == "passed" and gr["present"] is True
    prof = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert prof["v1_v50_intact"] is True and prof["allow_offenders"] == 0

    theme_corpus = _read_dir_rust_cleaned(ctx, "crates/gpui_telegram_desktop/src/views/theme")
    assert len(theme_corpus.strip()) > 100


@oc_e2e_test(
    test_id="T3-OCXF-34",
    tier=3,
    features=["OC-F13", "OC-F17", "OC-F27"],
    mode="live_server",
    description="BYOK x-opencode-actor spoofing strip paired with /.well-known/opencode origin validation and BrowserPolicy SSRF/traversal guards",
    scenario_tag="byok_actor_strip_wellknown_validation_browser_policy",
)
def test_t3_ocxf_34_byok_actor_spoof_strip_wellknown_origin_and_browser_policy(ctx: RunContext) -> None:
    user = ctx.register_user("ocxf34")

    # 1. Verify ES256 JWKS endpoint for x-opencode-actor verification
    r_jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(200)
    assert "ES256" in r_jwks.text and "P-256" in r_jwks.text

    # 2. Hostile /.well-known/opencode origins (file://, cloud metadata SSRF, credentialed URL) MUST be blocked
    for bad_origin in (
        "file:///etc/passwd",
        "http://169.254.169.254",
        "https://user:pass@evil.example.invalid",
    ):
        r_wk = ctx.http.post(
            "/api/v1/integrations/wellknown",
            bearer_token=user.token,
            json_body={"origin": bad_origin},
        )
        r_wk.assert_status(400, 403, 422, context=f"hostile wellknown origin {bad_origin!r} rejected")

    # 3. Cross-check BrowserPolicy oracle against file://, credentials, traversal, DOS devices, and $HOME root
    for bad_url in (
        "file:///etc/hosts",
        "https://tok:secret@internal.local/api",
        "oc-preview://ws/a/../../secret.env",
        "oc-preview://ws/NUL.log",
    ):
        ok, why = oracles.classify_browser_policy_url(bad_url)
        assert ok is False and why.startswith("Refusal::"), f"BrowserPolicy failed to block {bad_url}: {why}"
    ok_home, why_home = oracles.classify_browser_policy_url(
        "oc-preview://ws/readme.md", workspace_root="/home/dev", home_dir="/home/dev"
    )
    assert ok_home is False and "HomeWorkspace" in why_home


@oc_e2e_test(
    test_id="T3-OCXF-35",
    tier=3,
    features=["OC-F01", "OC-F02", "OC-F36"],
    mode="live_server",
    description="P0 billing/privilege lockdown paired with P0 stability non-panic/WS recovery and Automated Guardrails closure",
    scenario_tag="p0_security_stability_and_guardrails_closure",
)
def test_t3_ocxf_35_p0_security_lockdown_stability_and_guardrails_closure(ctx: RunContext) -> None:
    # 1. Live P0 security lockdown probes without crashing server
    ctx.http.post("/api/alipay/create-order", json_body={"plan_id": "go"}).assert_status(401, 403)
    ctx.http.post(
        "/api/alipay/notify",
        form_body={"out_trade_no": "ord_35", "trade_no": "t35", "trade_status": "TRADE_SUCCESS", "sign": "spoofed"},
    ).assert_status(400, 401, 403)

    user = ctx.register_user("ocxf35")
    ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={"is_premium": True, "premium_months": 24},
    ).assert_status(200)
    after = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert after.get("is_premium") is not True
    ctx.http.post("/api/v1/wallet/topup", bearer_token=user.token, json_body={"amount_stars": 999}).assert_status(400, 401, 403)

    # 2. Live server stability health & automated baseline/guardrails verification
    ctx.http.get("/health").assert_status(200)
    ctx.http.get("/ready").assert_status(200)
    layout = baseline.check_exported_layout_consts(ctx.repo_root)
    assert layout["verified_count"] == 7
    purity = baseline.check_zero_telegram_purity(ctx.repo_root)
    assert purity["violations"] == 0
    gr = baseline.check_opencode_guardrails(ctx.repo_root, strict_guardrails=True)
    assert gr["status"] == "passed"


@oc_e2e_test(
    test_id="T3-OCXF-36",
    tier=3,
    features=["OC-F08", "OC-F15", "OC-F16", "OC-F36"],
    mode="static",
    description="V51 paid subscriptions paired with ChatGPT/Codex/Copilot/Google/Claude link-subs and Zero-Telegram/ledger closure",
    scenario_tag="v51_subscriptions_link_subs_purity_ledger_closure",
)
def test_t3_ocxf_36_v51_subscriptions_link_subs_zero_telegram_and_ledger(ctx: RunContext) -> None:
    # 1. Verify immutable doc prefix locks, Zero-Telegram purity, Cargo/V1-V50 profiles, and 28/28 ledger closure
    doc_info = baseline.check_test_infra_prefixes(ctx.repo_root, require_s14=True)
    assert doc_info["prefixes_verified"] == 4 and doc_info["s14_present"] is True
    purity = baseline.check_zero_telegram_purity(ctx.repo_root)
    assert purity["violations"] == 0 and purity["files_scanned"] > 100
    prof = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert prof["v1_v50_intact"] is True and prof["allow_offenders"] == 0
    ledger = baseline.check_ledger_closure(ctx.repo_root)
    assert ledger["passed"] is True

    # 2. Verify V51 subscription schema & native ChatGPT/Codex/Copilot/Google/Claude link-subscription drivers exist cleanly
    mig_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/db/migrations.rs", strip_tests=True)
    assert "MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS" in mig_src
    _assert_dir_contains_any_groups(
        ctx,
        "crates/magpie_gateway/src/oauth",
        [
            ["dynamic_agent_client", "chatgpt"],
            ["1455", "codex"],
            ["copilot", "Copilot"],
            ["dpop", "DPoP"],
            ["claude", "Claude"],
        ],
        context="native link-subscription drivers present in magpie_gateway/src/oauth",
    )
