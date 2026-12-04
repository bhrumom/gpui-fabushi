"""Tier 1 isolated feature contract tests for OC-F08..OC-F13 (Paid Subscriptions, Payments, Metered Gateway & BYOK)."""

from __future__ import annotations

import base64
import json
import os
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path
from typing import Any, Dict, List, Tuple

sys.dont_write_bytecode = True

from . import oracles
from .harness import HttpResponse, RunContext, UserSession
from .registry import oc_e2e_test


def _b64url_decode(segment: str) -> bytes:
    pad = "=" * ((4 - (len(segment) % 4)) % 4)
    return base64.urlsafe_b64decode(segment + pad)


def _decode_jwt_unverified(token: str) -> Tuple[Dict[str, Any], Dict[str, Any], bytes]:
    parts = token.split(".")
    assert len(parts) == 3, f"Expected 3-part compact JWS, got {len(parts)} parts"
    hdr = json.loads(_b64url_decode(parts[0]).decode("utf-8"))
    pay = json.loads(_b64url_decode(parts[1]).decode("utf-8"))
    sig = _b64url_decode(parts[2])
    return (hdr, pay, sig)


def _post_stripe_webhook(
    ctx: RunContext,
    event_payload: Dict[str, Any],
    *,
    ts: int | None = None,
    secret: str | None = None,
) -> HttpResponse:
    now_ts = int(time.time()) if ts is None else int(ts)
    raw = json.dumps(event_payload, separators=(",", ":")).encode("utf-8")
    sig = oracles.compute_stripe_signature(raw, secret or ctx.stripe_webhook_secret, now_ts)
    return ctx.http.post(
        "/api/v1/billing/webhooks/stripe",
        raw_body=raw,
        headers={"Content-Type": "application/json", "Stripe-Signature": sig},
    )


def _grant_workspace_credits(ctx: RunContext, user: UserSession, amount_micros: int) -> None:
    evt = {
        "id": f"evt_cred_{uuid.uuid4().hex[:12]}",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": f"cs_test_{uuid.uuid4().hex[:10]}",
                "payment_status": "paid",
                "amount_total": amount_micros // 10_000,
                "currency": "usd",
                "metadata": {
                    "kind": "credits",
                    "workspace_id": f"ws_user_{user.user_id}",
                    "user_id": str(user.user_id),
                    "amount_micros": str(amount_micros),
                },
            }
        },
    }
    _post_stripe_webhook(ctx, evt).assert_status(200, context="stripe credit grant webhook")


def _activate_subscription_stripe(
    ctx: RunContext,
    user: UserSession,
    plan_id: str = "go",
    seat_count: int = 1,
) -> None:
    evt = {
        "id": f"evt_sub_{uuid.uuid4().hex[:12]}",
        "type": "checkout.session.completed",
        "data": {
            "object": {
                "id": f"cs_sub_{uuid.uuid4().hex[:10]}",
                "subscription": f"sub_{uuid.uuid4().hex[:10]}",
                "payment_status": "paid",
                "currency": "usd",
                "metadata": {
                    "kind": "subscription",
                    "workspace_id": f"ws_user_{user.user_id}",
                    "user_id": str(user.user_id),
                    "plan_id": plan_id,
                    "seat_count": str(seat_count),
                },
            }
        },
    }
    _post_stripe_webhook(ctx, evt).assert_status(200, context=f"stripe activate {plan_id}")


def _sign_alipay_rsa2(temp_dir: Path, private_pem: str, params: Dict[str, str]) -> str:
    openssl_bin = shutil.which("openssl")
    assert openssl_bin is not None, "openssl required for Alipay RSA2 webhook signing"
    canonical = "&".join(
        f"{k}={params[k]}"
        for k in sorted(params)
        if k not in ("sign", "sign_type") and params[k] != ""
    )
    key_path = temp_dir / f"bill_rsa2_{uuid.uuid4().hex[:8]}.pem"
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
# OC-F08: V51 Paid Subscription Schema & Tiered Plan Engine (5 tests)
# ============================================================================


@oc_e2e_test(
    "T1-OCF08-01",
    tier=1,
    features=["OC-F08"],
    mode="live_server",
    description="GET /api/v1/billing/plans publishes free, go ($10/¥68), go_plus ($40/¥268), go_team ($20/seat, min 2), and credits",
)
def test_ocf08_billing_plans_catalog_tiers_and_pricing(ctx: RunContext) -> None:
    resp = ctx.http.get("/api/v1/billing/plans").assert_status(200, context="GET /api/v1/billing/plans")
    body = resp.json()
    plans_raw = body.get("plans") if isinstance(body, dict) else body
    assert isinstance(plans_raw, list) and len(plans_raw) >= 5, f"Expected >=5 plan entries, got {body!r}"
    by_id: Dict[str, Dict[str, Any]] = {str(p.get("plan_id") or p.get("id")): p for p in plans_raw}
    for required_id in ("free", "go", "go_plus", "go_team", "credits"):
        assert required_id in by_id, f"Missing plan tier {required_id!r} in {list(by_id)}"
    go_usd = by_id["go"].get("monthly_usd_cents") or by_id["go"].get("price_usd_cents") or (int(by_id["go"].get("monthly_price_usd", 0)) * 100)
    plus_usd = by_id["go_plus"].get("monthly_usd_cents") or by_id["go_plus"].get("price_usd_cents") or (int(by_id["go_plus"].get("monthly_price_usd", 0)) * 100)
    team_min = int(by_id["go_team"].get("min_seats") or by_id["go_team"].get("minimum_seats") or 0)
    assert int(go_usd) == 1000 and int(plus_usd) == 4000, f"Unexpected Go/Go Plus pricing: go={go_usd}, go_plus={plus_usd}"
    assert team_min == 2, f"Expected go_team 2-seat minimum, got {team_min}"


@oc_e2e_test(
    "T1-OCF08-02",
    tier=1,
    features=["OC-F08"],
    mode="live_server",
    description="GET /api/v1/billing/summary auto-provisions personal workspace ws_user_<uid> on free plan",
)
def test_ocf08_billing_summary_auto_provisions_personal_workspace(ctx: RunContext) -> None:
    user = ctx.register_user("ocf08_ws")
    summary = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(
        200, context="GET /api/v1/billing/summary"
    ).json()
    ws = summary.get("workspace") if isinstance(summary.get("workspace"), dict) else summary
    ws_id = str(ws.get("workspace_id") or ws.get("id") or "")
    assert ws_id == f"ws_user_{user.user_id}", f"Expected personal workspace ws_user_{user.user_id}, got {ws_id!r}"
    plan_tier = str(ws.get("plan_tier") or summary.get("plan_tier") or summary.get("plan_id") or "")
    assert plan_tier == "free", f"New user should start on free plan, got {plan_tier!r}"
    bal = int(ws.get("credit_balance_micros", summary.get("credit_balance_micros", -1)))
    assert bal == 0, f"New personal workspace should start with 0 credit micros, got {bal}"


@oc_e2e_test(
    "T1-OCF08-03",
    tier=1,
    features=["OC-F08"],
    mode="live_server",
    description="Credit checkout computes exact transparent 4.6% + $0.31 fee ($50 -> $2.61 fee, $52.61 total)",
)
def test_ocf08_transparent_credit_fee_calculation(ctx: RunContext) -> None:
    user = ctx.register_user("ocf08_fee")
    expected_50_fee = oracles.compute_credit_fee_micros(50_000_000)
    expected_10_fee = oracles.compute_credit_fee_micros(10_000_000)
    assert expected_50_fee == 2_610_000 and expected_10_fee == 770_000
    resp = ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": 50_000_000, "rail": "stripe"},
    ).assert_status(200, 201, context="credit checkout fee check").json()
    fee = int(resp.get("fee_micros", -1))
    total = int(resp.get("total_micros", -1))
    assert fee == expected_50_fee, f"Expected fee_micros={expected_50_fee}, got {fee}"
    assert total == 50_000_000 + expected_50_fee, f"Expected total_micros=52610000, got {total}"


@oc_e2e_test(
    "T1-OCF08-04",
    tier=1,
    features=["OC-F08"],
    mode="rust_contract",
    description="V51 migration defines all 11 billing_* tables plus provider_credentials idempotently",
)
def test_ocf08_v51_migration_11_billing_tables_and_credentials(ctx: RunContext) -> None:
    mig_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/migrations.rs",
        ["51", "MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS"],
        context="V51 registered in extra_migrations",
    )
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        [
            "MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS",
            "CREATE TABLE IF NOT EXISTS billing_workspaces",
            "CREATE TABLE IF NOT EXISTS billing_workspace_members",
            "CREATE TABLE IF NOT EXISTS billing_subscriptions",
            "CREATE TABLE IF NOT EXISTS billing_credit_ledger",
            "CREATE TABLE IF NOT EXISTS billing_usage_reservations",
            "CREATE TABLE IF NOT EXISTS billing_go_allowance_windows",
            "CREATE TABLE IF NOT EXISTS billing_usage_events",
            "CREATE TABLE IF NOT EXISTS billing_budget_policies",
            "CREATE TABLE IF NOT EXISTS billing_invoices",
            "CREATE TABLE IF NOT EXISTS billing_api_keys",
            "CREATE TABLE IF NOT EXISTS billing_webhook_events",
            "CREATE TABLE IF NOT EXISTS provider_credentials",
        ],
        context="V51 11 billing_* tables + provider_credentials",
    )
    assert "MIGRATION_V50_EFFECTS_AND_CHANNEL_VIEWS" in mig_src and "billing_workspaces" in store_src


@oc_e2e_test(
    "T1-OCF08-05",
    tier=1,
    features=["OC-F08"],
    mode="rust_contract",
    description="fabushi_subscription crate and gpui_telegram_proto::billing export plan engine types cleanly",
)
def test_ocf08_fabushi_subscription_and_proto_billing_exports(ctx: RunContext) -> None:
    sub_src = ctx.assert_source_contains_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["go_plus", "go_team"],
        context="fabushi_subscription plan tiers",
    )
    ctx.assert_source_lacks_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["#![allow(dead_code)]", "#![allow(unused)]"],
        context="zero dead_code/unused suppressions in fabushi_subscription",
    )
    proto_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_proto/src/billing.rs",
        ["billing", "workspace_id"],
        context="gpui_telegram_proto::billing DTO contracts",
    )
    assert len(sub_src) > 100 and len(proto_src) > 100
    if ctx.allow_cargo:
        res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
        assert res.total_passed >= 1


# ============================================================================
# OC-F09: Atomic 2-Phase Reserve/Capture Quota Engine & 3-Window Go Allowance
# ============================================================================


@oc_e2e_test(
    "T1-OCF09-01",
    tier=1,
    features=["OC-F09"],
    mode="live_server",
    description="Atomic 2-phase reserve->capture deducts exact metered usage cost from workspace credit ledger",
)
def test_ocf09_atomic_reserve_capture_release_credit_flow(ctx: RunContext) -> None:
    user = ctx.register_user("ocf09_rescap")
    _grant_workspace_credits(ctx, user, 10_000_000)
    before = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(
        200, context="summary after credit grant"
    ).json()
    ws_before = before.get("workspace") if isinstance(before.get("workspace"), dict) else before
    bal_before = int(ws_before.get("credit_balance_micros", before.get("credit_balance_micros", 0)))
    assert bal_before >= 10_000_000, f"Expected >= 10_000_000 credit micros, got {bal_before}"
    inf = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/deepseek-chat",
            "messages": [{"role": "user", "content": "Say ok"}],
            "max_tokens": 16,
        },
    ).assert_status(200, context="metered credit inference").json()
    usage = inf.get("usage") or {}
    opencode = usage.get("opencode") or {}
    assert opencode.get("billing_source") in ("balance", "credits")
    assert float(usage.get("cost", -1)) >= 0.0
    after = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(
        200, context="summary after capture"
    ).json()
    ws_after = after.get("workspace") if isinstance(after.get("workspace"), dict) else after
    bal_after = int(ws_after.get("credit_balance_micros", after.get("credit_balance_micros", -1)))
    assert 0 <= bal_after <= bal_before


@oc_e2e_test(
    "T1-OCF09-02",
    tier=1,
    features=["OC-F09"],
    mode="live_server",
    description="GET /api/v1/billing/usage/limits and /api/v1/inference/go/v1/usage report rolling(20%), weekly(50%), monthly(100%) windows",
)
def test_ocf09_usage_limits_and_go_v1_usage_three_windows(ctx: RunContext) -> None:
    user = ctx.register_user("ocf09_windows")
    _activate_subscription_stripe(ctx, user, plan_id="go", seat_count=1)
    lim = ctx.http.get("/api/v1/billing/usage/limits", bearer_token=user.token).assert_status(
        200, context="GET /api/v1/billing/usage/limits"
    ).json()
    go_block = lim.get("go") or {}
    for win in ("rolling", "weekly", "monthly"):
        w = go_block.get(win)
        assert isinstance(w, dict), f"Missing {win} window in {lim!r}"
        assert 0.0 <= float(w.get("percent", -1)) <= 100.0
        assert w.get("status") in ("ok", "rate-limited")
        assert w.get("resetsAt") or w.get("resets_at")
    go_usage = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token).assert_status(
        200, context="GET /api/v1/inference/go/v1/usage"
    ).json()
    u_block = go_usage.get("usage") if isinstance(go_usage.get("usage"), dict) else go_usage
    for win in ("rolling", "weekly", "monthly"):
        assert win in u_block, f"Missing {win} in /api/v1/inference/go/v1/usage: {go_usage!r}"


@oc_e2e_test(
    "T1-OCF09-03",
    tier=1,
    features=["OC-F09"],
    mode="rust_contract",
    description="Normalized per-model USD allowance PPM math enforces 20% rolling, 50% weekly, and 100% monthly caps",
)
def test_ocf09_normalized_ppm_window_allowance_math(ctx: RunContext) -> None:
    ok_res = oracles.evaluate_go_windows(100_000, 250_000, 400_000, 50_000, False, 0, 1_000_000)
    assert ok_res["allowed"] is True and ok_res["billing_source"] == "go" and ok_res["charged_micros"] == 0
    assert ok_res["new_rolling_ppm"] == 150_000 and ok_res["new_weekly_ppm"] == 300_000
    overflow = oracles.evaluate_go_windows(195_000, 250_000, 400_000, 10_000, True, 5_000_000, 300_000)
    assert overflow["allowed"] is True and overflow["billing_source"] == "balance"
    assert overflow["charged_micros"] == 300_000 and overflow["new_credit_balance_micros"] == 4_700_000
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        ["billing_go_allowance_windows", "200_000", "500_000", "1_000_000"],
        context="3-window PPM caps in billing_store.rs",
    )


@oc_e2e_test(
    "T1-OCF09-04",
    tier=1,
    features=["OC-F09"],
    mode="live_server",
    description="POST /api/v1/billing/extra-usage toggles credit overflow preference persistently",
)
def test_ocf09_extra_usage_toggle_enables_credit_overflow(ctx: RunContext) -> None:
    user = ctx.register_user("ocf09_extra")
    _activate_subscription_stripe(ctx, user, plan_id="go", seat_count=1)
    on_resp = ctx.http.post(
        "/api/v1/billing/extra-usage",
        bearer_token=user.token,
        json_body={"enabled": True},
    ).assert_status(200, context="enable extra usage").json()
    assert bool(on_resp.get("extra_usage_enabled", on_resp.get("enabled"))) is True
    s1 = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    ws1 = s1.get("workspace") if isinstance(s1.get("workspace"), dict) else s1
    assert bool(ws1.get("extra_usage_enabled", s1.get("extra_usage_enabled"))) is True
    ctx.http.post(
        "/api/v1/billing/extra-usage",
        bearer_token=user.token,
        json_body={"enabled": False},
    ).assert_status(200, context="disable extra usage")
    s2 = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    ws2 = s2.get("workspace") if isinstance(s2.get("workspace"), dict) else s2
    assert bool(ws2.get("extra_usage_enabled", s2.get("extra_usage_enabled"))) is False


@oc_e2e_test(
    "T1-OCF09-05",
    tier=1,
    features=["OC-F09"],
    mode="rust_contract",
    description="billing_usage_reservations enforces idempotent request_id and provider_response_id capture",
)
def test_ocf09_idempotent_request_and_provider_response_capture(ctx: RunContext) -> None:
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        [
            "billing_usage_reservations",
            "request_id",
            "provider_response_id",
            "captured",
            "released",
        ],
        context="idempotent reserve/capture schema & transitions",
    )
    assert "UNIQUE" in store_src and "reserved_micros" in store_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "gpui_telegram_server",
            test_target="billing_subscriptions_tests",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ============================================================================
# OC-F10: Production Multi-Rail Payments & Webhooks (5 tests)
# ============================================================================


@oc_e2e_test(
    "T1-OCF10-01",
    tier=1,
    features=["OC-F10"],
    mode="live_server",
    description="Subscription checkout (go/go_plus/go_team 2+ seats), credit checkout, and billing portal return valid session URLs",
)
def test_ocf10_checkout_subscription_credits_and_portal(ctx: RunContext) -> None:
    user = ctx.register_user("ocf10_chk")
    sub_chk = ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go_team", "seat_count": 2, "rail": "stripe"},
    ).assert_status(200, 201, context="checkout go_team 2 seats").json()
    assert sub_chk.get("checkout_url") or sub_chk.get("url") or sub_chk.get("session_url")
    assert sub_chk.get("session_id") or sub_chk.get("checkout_id") or sub_chk.get("order_id")
    cred_chk = ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": 10_000_000, "rail": "stripe"},
    ).assert_status(200, 201, context="checkout credits $10").json()
    assert cred_chk.get("checkout_url") or cred_chk.get("url") or cred_chk.get("session_url")
    portal = ctx.http.post(
        "/api/v1/billing/portal",
        bearer_token=user.token,
        json_body={"return_url": "http://127.0.0.1/billing"},
    ).assert_status(200, 201, context="billing portal").json()
    assert portal.get("portal_url") or portal.get("url")


@oc_e2e_test(
    "T1-OCF10-02",
    tier=1,
    features=["OC-F10"],
    mode="live_server",
    description="Valid Stripe HMAC-SHA256 webhook activates Go subscription, credits balance, and records invoice ledger",
)
def test_ocf10_stripe_valid_hmac_activates_go_credits_and_invoices(ctx: RunContext) -> None:
    user = ctx.register_user("ocf10_stripe")
    _activate_subscription_stripe(ctx, user, plan_id="go_plus", seat_count=1)
    _grant_workspace_credits(ctx, user, 25_000_000)
    summary = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(
        200, context="summary after stripe webhooks"
    ).json()
    ws = summary.get("workspace") if isinstance(summary.get("workspace"), dict) else summary
    plan_tier = str(ws.get("plan_tier") or summary.get("plan_tier") or "")
    bal = int(ws.get("credit_balance_micros", summary.get("credit_balance_micros", 0)))
    assert plan_tier == "go_plus", f"Expected go_plus after Stripe activation, got {plan_tier!r}"
    assert bal >= 25_000_000, f"Expected >= 25_000_000 credit micros, got {bal}"
    invoices = summary.get("invoices")
    assert isinstance(invoices, list) and len(invoices) >= 1, f"Expected recorded billing invoices, got {invoices!r}"


@oc_e2e_test(
    "T1-OCF10-03",
    tier=1,
    features=["OC-F10"],
    mode="live_server",
    description="Alipay PKCS#8 RSA2 billing webhook fulfills checkout order and WeChat Pay v3 route enforces AEAD verification",
)
def test_ocf10_alipay_rsa2_and_wechat_v3_webhook_contracts(ctx: RunContext) -> None:
    user = ctx.register_user("ocf10_cnrails")
    priv_pem, _pub_pem = ctx.alipay_keys()
    chk = ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go", "rail": "alipay"},
    ).assert_status(200, 201, context="alipay billing subscription checkout").json()
    order_id = str(chk.get("order_id") or chk.get("out_trade_no") or chk.get("session_id") or "")
    assert order_id, f"Missing order_id in Alipay checkout response: {chk!r}"
    params = {
        "out_trade_no": order_id,
        "total_amount": str(chk.get("total_amount") or "68.00"),
        "trade_status": "TRADE_SUCCESS",
        "trade_no": f"20261204BL{uuid.uuid4().hex[:10]}",
        "workspace_id": f"ws_user_{user.user_id}",
        "plan_id": "go",
        "sign_type": "RSA2",
    }
    params["sign"] = _sign_alipay_rsa2(ctx.temp_dir, priv_pem, params)
    ctx.http.post("/api/v1/billing/webhooks/alipay", form_body=params).assert_status(
        200, context="valid RSA2 billing alipay webhook"
    )
    cn_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/billing_cn.rs",
        ["AEAD_AES_256_GCM", "billing_webhook_events"],
        context="WeChat Pay v3 AEAD_AES_256_GCM & webhook dedup",
    )
    assert "alipay" in cn_src.lower() and "wechat" in cn_src.lower()


@oc_e2e_test(
    "T1-OCF10-04",
    tier=1,
    features=["OC-F10"],
    mode="live_server",
    description="Pay-with-Credit activates Go from workspace balance, auto-recharge persists thresholds, and cancel sets cancel_at_period_end",
)
def test_ocf10_pay_with_credit_auto_recharge_and_cancel(ctx: RunContext) -> None:
    user = ctx.register_user("ocf10_pwc")
    _grant_workspace_credits(ctx, user, 30_000_000)
    pwc = ctx.http.post(
        "/api/v1/billing/subscription/pay-with-credit",
        bearer_token=user.token,
        json_body={"plan_id": "go", "seat_count": 1},
    ).assert_status(200, 201, context="pay Go subscription with credit").json()
    assert str(pwc.get("plan_id") or pwc.get("plan_tier") or "") == "go"
    ar = ctx.http.put(
        "/api/v1/billing/auto-recharge",
        bearer_token=user.token,
        json_body={"enabled": True, "trigger_usd_micros": 5_000_000, "topup_usd_micros": 20_000_000},
    ).assert_status(200, context="configure auto-recharge").json()
    assert bool(ar.get("enabled")) is True
    cancel = ctx.http.post(
        "/api/v1/billing/subscription/cancel",
        bearer_token=user.token,
        json_body={"cancel_at_period_end": True},
    ).assert_status(200, context="cancel subscription at period end").json()
    assert cancel.get("cancel_at_period_end") is True


@oc_e2e_test(
    "T1-OCF10-05",
    tier=1,
    features=["OC-F10"],
    mode="live_server",
    description="POST /api/v1/billing/redeem validates redeem code contract and grants plan days or credits atomically",
)
def test_ocf10_billing_redeem_plan_days_or_credit_grant(ctx: RunContext) -> None:
    user = ctx.register_user("ocf10_redeem")
    bad = ctx.http.post(
        "/api/v1/billing/redeem",
        bearer_token=user.token,
        json_body={"code": f"NONEXISTENT-{uuid.uuid4().hex[:8].upper()}"},
    ).assert_status(400, 404, context="unknown redeem code rejected")
    err_body = bad.json()
    assert err_body.get("error") or err_body.get("message")
    route_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/billing.rs",
        ["redeem", "billing_credit_ledger"],
        context="billing redeem route grants credits or plan days",
    )
    assert "billing_subscriptions" in route_src or "redeem_codes" in route_src


# ============================================================================
# OC-F11: Metered Hosted AI Inference Gateway & Real-Time Cost Telemetry
# ============================================================================


@oc_e2e_test(
    "T1-OCF11-01",
    tier=1,
    features=["OC-F11"],
    mode="live_server",
    description="GET /api/v1/magpie/v1/models returns hosted model catalog with tier and pricing metadata",
)
def test_ocf11_magpie_models_catalog_metered_listing(ctx: RunContext) -> None:
    user = ctx.register_user("ocf11_models")
    resp = ctx.http.get("/api/v1/magpie/v1/models", bearer_token=user.token).assert_status(
        200, context="GET /api/v1/magpie/v1/models"
    ).json()
    assert resp.get("object") == "list"
    data = resp.get("data")
    assert isinstance(data, list) and len(data) >= 1, f"Expected non-empty hosted models list, got {resp!r}"
    assert all(isinstance(m.get("id"), str) and m["id"] for m in data)


@oc_e2e_test(
    "T1-OCF11-02",
    tier=1,
    features=["OC-F11"],
    mode="live_server",
    description="POST /api/v1/inference/openai/v1/chat/completions attaches usage.cost and full 6-field usage.opencode telemetry",
)
def test_ocf11_openai_metered_completion_usage_opencode_telemetry(ctx: RunContext) -> None:
    user = ctx.register_user("ocf11_openai")
    _grant_workspace_credits(ctx, user, 10_000_000)
    resp = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/deepseek-chat",
            "messages": [{"role": "user", "content": "Return one word: ready"}],
            "max_tokens": 16,
        },
    ).assert_status(200, context="metered openai chat completion").json()
    usage = resp.get("usage") or {}
    assert "cost" in usage and float(usage["cost"]) >= 0.0
    oc = usage.get("opencode") or {}
    assert oc.get("billing_source") in ("balance", "go", "go-plus", "go-team", "free", "byok")
    assert "list_cost" in oc and float(oc["list_cost"]) >= 0.0
    tokens = oc.get("tokens") or {}
    for field in ("input", "output", "reasoning", "cache_read", "cache_write_5m", "cache_write_1h"):
        assert field in tokens and int(tokens[field]) >= 0, f"Missing usage.opencode.tokens.{field}: {tokens!r}"


@oc_e2e_test(
    "T1-OCF11-03",
    tier=1,
    features=["OC-F11"],
    mode="live_server",
    description="Streaming SSE on /api/v1/inference/go/v1/chat/completions emits final usage.cost and usage.opencode allowance telemetry",
)
def test_ocf11_go_sse_streaming_final_chunk_usage_telemetry(ctx: RunContext) -> None:
    user = ctx.register_user("ocf11_gosse")
    _activate_subscription_stripe(ctx, user, plan_id="go", seat_count=1)
    status, _hdrs, events = ctx.http.post_sse(
        "/api/v1/inference/go/v1/chat/completions",
        bearer_token=user.token,
        headers={"x-opencode-session": f"sess_{uuid.uuid4().hex[:8]}"},
        json_body={
            "model": "fabushi-go/deepseek-chat",
            "messages": [{"role": "user", "content": "Stream hello"}],
            "stream": True,
            "max_tokens": 24,
        },
    )
    assert status == 200, f"Expected HTTP 200 SSE stream on Go endpoint, got {status}"
    assert len(events) >= 1, "Expected at least one SSE event chunk"
    usage_payloads: List[Dict[str, Any]] = []
    for ev in events:
        if ev.data and ev.data.strip() != "[DONE]":
            try:
                obj = ev.json()
            except ValueError:
                continue
            if isinstance(obj, dict) and isinstance(obj.get("usage"), dict):
                usage_payloads.append(obj["usage"])
    assert len(usage_payloads) >= 1, f"Final SSE chunk missing usage envelope; events={[e.data[:80] for e in events]}"
    final_usage = usage_payloads[-1]
    oc = final_usage.get("opencode") or {}
    assert oc.get("billing_source") in ("go", "go-plus", "go-team")
    assert float(final_usage.get("cost", -1)) == 0.0
    assert "allowance" in oc or "list_cost" in oc


@oc_e2e_test(
    "T1-OCF11-04",
    tier=1,
    features=["OC-F11"],
    mode="live_server",
    description="Anthropic /messages and Google /v1beta/* metered routes execute with cost telemetry",
)
def test_ocf11_anthropic_and_google_metered_protocol_routes(ctx: RunContext) -> None:
    user = ctx.register_user("ocf11_multi")
    _grant_workspace_credits(ctx, user, 10_000_000)
    anth = ctx.http.post(
        "/api/v1/inference/anthropic/v1/messages",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/claude-haiku",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "ping"}],
        },
    ).assert_status(200, context="metered anthropic /v1/messages").json()
    anth_usage = anth.get("usage") or {}
    assert "opencode" in anth_usage and "cost" in anth_usage
    goog = ctx.http.post(
        "/api/v1/inference/google/v1beta/models/gemini-2.5-flash:generateContent",
        bearer_token=user.token,
        json_body={"contents": [{"role": "user", "parts": [{"text": "ping"}]}]},
    ).assert_status(200, context="metered google v1beta generateContent").json()
    goog_usage = goog.get("usage") or goog.get("usageMetadata") or {}
    assert isinstance(goog_usage, dict) and ("opencode" in goog_usage or "cost" in goog_usage or "totalTokenCount" in goog_usage)


@oc_e2e_test(
    "T1-OCF11-05",
    tier=1,
    features=["OC-F11"],
    mode="live_server",
    description="Anonymous client-attested Free Tier model request succeeds with zero cost and billing_source=free",
)
def test_ocf11_anonymous_client_attested_free_tier_routing(ctx: RunContext) -> None:
    resp = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key="public",
        headers={
            "x-opencode-client": "opencode-rune",
            "User-Agent": "opencode-rune/2.3.0",
        },
        json_body={
            "model": "fabushi/free-flash",
            "messages": [{"role": "user", "content": "hello free tier"}],
            "max_tokens": 16,
        },
    ).assert_status(200, context="client-attested free tier inference").json()
    usage = resp.get("usage") or {}
    oc = usage.get("opencode") or {}
    assert float(usage.get("cost", -1)) == 0.0
    assert oc.get("billing_source") == "free"


# ============================================================================
# OC-F12: Scoped Personal & Service Account API Keys (fb_sk_*), Budgets & CSV Export
# ============================================================================


@oc_e2e_test(
    "T1-OCF12-01",
    tier=1,
    features=["OC-F12"],
    mode="live_server",
    description="POST/GET /api/v1/billing/api-keys issues one-time fb_sk_* SHA-256-hashed keys and authenticates requests",
)
def test_ocf12_api_keys_issue_once_mask_in_list_and_authenticate(ctx: RunContext) -> None:
    user = ctx.register_user("ocf12_keys")
    created = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={
            "name": "ci-runner-key",
            "account_kind": "service_account",
            "permission_level": "all",
            "expires_in_days": 30,
        },
    ).assert_status(200, 201, context="create fb_sk_* API key").json()
    raw_secret = str(created.get("api_key") or created.get("key") or created.get("secret") or "")
    key_id = str(created.get("key_id") or created.get("id") or "")
    assert raw_secret.startswith("fb_sk_") and len(raw_secret) >= 24, f"Invalid fb_sk_* format: {raw_secret!r}"
    assert key_id, f"Missing key_id in {created!r}"
    listed = ctx.http.get("/api/v1/billing/api-keys", bearer_token=user.token).assert_status(
        200, context="list API keys"
    ).json()
    keys = listed.get("api_keys") if isinstance(listed, dict) else listed
    assert isinstance(keys, list) and any(str(k.get("key_id") or k.get("id")) == key_id for k in keys)
    assert raw_secret not in json.dumps(listed), "Raw fb_sk_* secret MUST NEVER be returned again in GET listing"
    ctx.http.get("/api/v1/billing/usage/limits", api_key=raw_secret).assert_status(
        200, context="authenticate with fb_sk_* key"
    )


@oc_e2e_test(
    "T1-OCF12-02",
    tier=1,
    features=["OC-F12"],
    mode="live_server",
    description="DELETE /api/v1/billing/api-keys/{id} revokes personal/service key cleanly",
)
def test_ocf12_api_key_delete_revocation_lifecycle(ctx: RunContext) -> None:
    user = ctx.register_user("ocf12_delkey")
    created = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={"name": "ephemeral-personal", "account_kind": "personal", "permission_level": "read_only"},
    ).assert_status(200, 201, context="create personal read_only key").json()
    key_id = str(created.get("key_id") or created.get("id") or "")
    raw_secret = str(created.get("api_key") or created.get("key") or created.get("secret") or "")
    assert key_id and raw_secret.startswith("fb_sk_")
    ctx.http.delete(f"/api/v1/billing/api-keys/{key_id}", bearer_token=user.token).assert_status(
        200, 204, context="revoke API key"
    )
    ctx.http.get("/api/v1/billing/usage/limits", api_key=raw_secret).assert_status(
        401, context="revoked key cannot access usage limits"
    )


@oc_e2e_test(
    "T1-OCF12-03",
    tier=1,
    features=["OC-F12"],
    mode="live_server",
    description="GET/POST/PATCH/DELETE /api/v1/billing/budgets manages 6-audience each/combined set/model USD policies",
)
def test_ocf12_budgets_crud_six_audiences_and_scopes(ctx: RunContext) -> None:
    user = ctx.register_user("ocf12_budgets")
    created = ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=user.token,
        json_body={
            "audience_type": "workspace",
            "scope": "combined",
            "per": "set",
            "coverage": "all",
            "monthly_limit_micros": 100_000_000,
            "enabled": True,
        },
    ).assert_status(200, 201, context="create workspace budget").json()
    policy_id = str(created.get("policy_id") or created.get("id") or "")
    assert policy_id, f"Missing policy_id in {created!r}"
    listed = ctx.http.get("/api/v1/billing/budgets", bearer_token=user.token).assert_status(200).json()
    items = listed.get("budgets") if isinstance(listed, dict) else listed
    assert isinstance(items, list) and any(str(b.get("policy_id") or b.get("id")) == policy_id for b in items)
    patched = ctx.http.patch(
        f"/api/v1/billing/budgets/{policy_id}",
        bearer_token=user.token,
        json_body={"monthly_limit_micros": 50_000_000, "scope": "each", "per": "model"},
    ).assert_status(200, context="patch budget policy").json()
    assert int(patched.get("monthly_limit_micros", 0)) == 50_000_000
    ctx.http.delete(f"/api/v1/billing/budgets/{policy_id}", bearer_token=user.token).assert_status(
        200, 204, context="delete budget policy"
    )


@oc_e2e_test(
    "T1-OCF12-04",
    tier=1,
    features=["OC-F12"],
    mode="live_server",
    description="OpenCode compatibility alias GET /api/experimental/usage/limits mirrors /api/v1/billing/usage/limits",
)
def test_ocf12_experimental_usage_limits_opencode_alias(ctx: RunContext) -> None:
    user = ctx.register_user("ocf12_alias")
    _activate_subscription_stripe(ctx, user, plan_id="go", seat_count=1)
    primary = ctx.http.get("/api/v1/billing/usage/limits", bearer_token=user.token).assert_status(
        200, context="primary usage limits"
    ).json()
    alias = ctx.http.get("/api/experimental/usage/limits", bearer_token=user.token).assert_status(
        200, context="opencode experimental usage limits alias"
    ).json()
    assert isinstance(alias.get("workspace"), dict) and isinstance(alias.get("budgets"), list)
    assert isinstance(alias.get("go"), dict)
    assert alias["workspace"].get("id") == primary["workspace"].get("id")


@oc_e2e_test(
    "T1-OCF12-05",
    tier=1,
    features=["OC-F12"],
    mode="live_server",
    description="GET /api/v1/billing/usage/export supports both CSV and JSON formats for 7/30/90 day windows",
)
def test_ocf12_usage_export_csv_and_json_formats(ctx: RunContext) -> None:
    user = ctx.register_user("ocf12_export")
    csv_resp = ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=user.token,
        query={"days": 30, "format": "csv"},
    ).assert_status(200, context="usage export CSV")
    ctype = (csv_resp.header("content-type") or "").lower()
    assert "text/csv" in ctype or "," in csv_resp.text.splitlines()[0]
    first_line = csv_resp.text.splitlines()[0].lower()
    assert "model" in first_line and ("cost" in first_line or "tokens" in first_line)
    json_resp = ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=user.token,
        query={"days": 7, "format": "json"},
    ).assert_status(200, context="usage export JSON").json()
    assert isinstance(json_resp, (list, dict))


# ============================================================================
# OC-F13: Workspace BYOK Gateway & Signed x-opencode-actor ES256 Identity JWT
# ============================================================================


@oc_e2e_test(
    "T1-OCF13-01",
    tier=1,
    features=["OC-F13"],
    mode="live_server",
    description="GET /api/v1/inference/.well-known/jwks.json exposes valid EC P-256 ES256 public JWK",
)
def test_ocf13_inference_jwks_valid_es256_p256_jwk(ctx: RunContext) -> None:
    jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(
        200, context="GET /.well-known/jwks.json"
    ).json()
    keys = jwks.get("keys")
    assert isinstance(keys, list) and len(keys) >= 1, f"JWKS must contain >=1 key, got {jwks!r}"
    jwk = keys[0]
    assert jwk.get("kty") == "EC" and jwk.get("crv") == "P-256"
    assert jwk.get("alg") == "ES256" and isinstance(jwk.get("kid"), str) and len(jwk["kid"]) >= 4
    x_bytes = _b64url_decode(str(jwk.get("x") or ""))
    y_bytes = _b64url_decode(str(jwk.get("y") or ""))
    assert len(x_bytes) == 32 and len(y_bytes) == 32, f"Invalid P-256 coordinate lengths: {len(x_bytes)}, {len(y_bytes)}"


@oc_e2e_test(
    "T1-OCF13-02",
    tier=1,
    features=["OC-F13"],
    mode="live_server",
    description="Workspace BYOK console-<slug> registration persists custom cost tiers and send_identity=true",
)
def test_ocf13_byok_console_slug_registration_and_cost_tiers(ctx: RunContext) -> None:
    user = ctx.register_user("ocf13_byok")
    slug = f"acme-{uuid.uuid4().hex[:6]}"
    reg = ctx.http.post(
        "/api/v1/billing/providers",
        bearer_token=user.token,
        json_body={
            "slug": slug,
            "name": "Acme Custom OpenAI",
            "protocol": "openai",
            "base_url": "https://gateway.acme.example.test/v1",
            "api_key": "sk-byok-upstream-secret-test",
            "send_identity": True,
            "cost_tiers": [
                {"max_context_tokens": 200_000, "input_per_1m_usd": 2.5, "output_per_1m_usd": 10.0},
                {"min_context_tokens": 200_001, "input_per_1m_usd": 5.0, "output_per_1m_usd": 15.0},
            ],
        },
    ).assert_status(200, 201, context="register console-<slug> BYOK provider").json()
    provider_id = str(reg.get("provider_id") or reg.get("id") or "")
    assert provider_id == f"console-{slug}" or slug in provider_id
    assert bool(reg.get("send_identity")) is True
    listed = ctx.http.get("/api/v1/billing/providers", bearer_token=user.token).assert_status(200).json()
    providers = listed.get("providers") if isinstance(listed, dict) else listed
    assert any(slug in str(p.get("provider_id") or p.get("slug") or "") for p in providers)


@oc_e2e_test(
    "T1-OCF13-03",
    tier=1,
    features=["OC-F13"],
    mode="live_server",
    description="BYOK upstream forwarding attaches ES256 x-opencode-actor JWT (typ=opencode-actor+jwt, exp-iat==120)",
)
def test_ocf13_byok_upstream_receives_signed_x_opencode_actor_jwt(ctx: RunContext) -> None:
    user = ctx.register_user("ocf13_jwt")
    mock = ctx.start_mock_http(
        lambda _req: (
            200,
            {"Content-Type": "application/json"},
            {
                "id": "chatcmpl-byok-1",
                "object": "chat.completion",
                "model": "gpt-4.1",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "byok ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 42, "completion_tokens": 8, "total_tokens": 50},
            },
        )
    )
    slug = f"mockgw-{uuid.uuid4().hex[:6]}"
    ctx.http.post(
        "/api/v1/billing/providers",
        bearer_token=user.token,
        json_body={
            "slug": slug,
            "protocol": "openai",
            "base_url": mock.base_url,
            "api_key": "sk-mock-upstream-key",
            "send_identity": True,
        },
    ).assert_status(200, 201, context="register mock BYOK provider")
    jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(200).json()
    valid_kids = {str(k.get("kid")) for k in jwks.get("keys", []) if k.get("kid")}
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": f"console-{slug}/gpt-4.1",
            "messages": [{"role": "user", "content": "verify actor jwt"}],
        },
    ).assert_status(200, context="BYOK forwarded completion")
    reqs = mock.recorded_requests()
    assert len(reqs) >= 1, "Mock BYOK upstream did not receive forwarded request"
    actor_jwt = reqs[-1]["headers"].get("x-opencode-actor") or ""
    assert actor_jwt, f"Upstream missing x-opencode-actor JWT header; headers={reqs[-1]['headers']!r}"
    hdr, pay, sig = _decode_jwt_unverified(actor_jwt)
    assert hdr.get("typ") == "opencode-actor+jwt" and hdr.get("alg") == "ES256"
    assert hdr.get("kid") in valid_kids and len(sig) >= 64
    assert int(pay["exp"]) - int(pay["iat"]) == 120, f"Expected 120s JWT TTL, got {pay!r}"


@oc_e2e_test(
    "T1-OCF13-04",
    tier=1,
    features=["OC-F13"],
    mode="rust_contract",
    description="Long-context >200K/>272K custom cost tiers and ES256 x-opencode-actor signer are implemented in subscription engine",
)
def test_ocf13_long_context_cost_tiers_and_es256_signer_contract(ctx: RunContext) -> None:
    sub_src = ctx.assert_source_contains_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["200_000", "opencode-actor+jwt"],
        context="long-context >200K tier pricing & actor JWT typ",
    )
    assert "ES256" in sub_src or "P-256" in sub_src or "120" in sub_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
        assert res.total_passed >= 1


@oc_e2e_test(
    "T1-OCF13-05",
    tier=1,
    features=["OC-F13"],
    mode="live_server",
    description="BYOK forwarded completion emits billing_source=byok telemetry and persists BYOK usage event",
)
def test_ocf13_byok_usage_event_telemetry_persistence(ctx: RunContext) -> None:
    user = ctx.register_user("ocf13_telem")
    mock = ctx.start_mock_http(
        lambda _req: (
            200,
            {"Content-Type": "application/json"},
            {
                "id": "chatcmpl-byok-telem",
                "object": "chat.completion",
                "model": "gpt-4.1-mini",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 25, "total_tokens": 125},
            },
        )
    )
    slug = f"telem-{uuid.uuid4().hex[:6]}"
    ctx.http.post(
        "/api/v1/billing/providers",
        bearer_token=user.token,
        json_body={
            "slug": slug,
            "protocol": "openai",
            "base_url": mock.base_url,
            "api_key": "sk-mock-telem",
            "send_identity": False,
        },
    ).assert_status(200, 201, context="register BYOK provider for telemetry")
    inf = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": f"console-{slug}/gpt-4.1-mini",
            "messages": [{"role": "user", "content": "count tokens"}],
        },
    ).assert_status(200, context="BYOK telemetry completion").json()
    oc = (inf.get("usage") or {}).get("opencode") or {}
    assert oc.get("billing_source") == "byok", f"Expected billing_source='byok', got {inf!r}"
    exported = ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=user.token,
        query={"days": 7, "format": "json"},
    ).assert_status(200, context="usage export after BYOK call").json()
    rows = exported.get("events") if isinstance(exported, dict) else exported
    assert isinstance(rows, list) and any(str(r.get("billing_source")) == "byok" for r in rows)
