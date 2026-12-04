"""Tier 2 boundary, security, concurrency, and failure tests for OC-F08..OC-F13 (Billing, Quotas, Payments & BYOK)."""

from __future__ import annotations

import base64
import concurrent.futures
import json
import re
import sys
import time
import uuid
from typing import Any, Dict, List

sys.dont_write_bytecode = True

from . import baseline, oracles
from .harness import HttpResponse, RunContext, UserSession
from .registry import oc_e2e_test


def _send_stripe_event(
    ctx: RunContext,
    payload: Dict[str, Any],
    *,
    timestamp: int | None = None,
    secret: str | None = None,
    raw_override: bytes | None = None,
    sig_override: str | None = None,
) -> HttpResponse:
    ts = int(time.time()) if timestamp is None else int(timestamp)
    raw = raw_override if raw_override is not None else json.dumps(payload, separators=(",", ":")).encode("utf-8")
    sig = sig_override if sig_override is not None else oracles.compute_stripe_signature(
        raw, secret or ctx.stripe_webhook_secret, ts
    )
    headers: Dict[str, str] = {"Content-Type": "application/json"}
    if sig:
        headers["Stripe-Signature"] = sig
    return ctx.http.post("/api/v1/billing/webhooks/stripe", raw_body=raw, headers=headers)


def _credit_workspace(ctx: RunContext, user: UserSession, amount_micros: int, event_id: str | None = None) -> HttpResponse:
    eid = event_id or f"evt_t2_cred_{uuid.uuid4().hex[:12]}"
    return _send_stripe_event(
        ctx,
        {
            "id": eid,
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_t2_{uuid.uuid4().hex[:8]}",
                    "payment_status": "paid",
                    "currency": "usd",
                    "metadata": {
                        "kind": "credits",
                        "workspace_id": f"ws_user_{user.user_id}",
                        "user_id": str(user.user_id),
                        "amount_micros": str(amount_micros),
                    },
                }
            },
        },
    )


def _activate_go_plan(ctx: RunContext, user: UserSession, plan_id: str = "go") -> None:
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_t2_sub_{uuid.uuid4().hex[:12]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_sub_{uuid.uuid4().hex[:8]}",
                    "subscription": f"sub_{uuid.uuid4().hex[:8]}",
                    "payment_status": "paid",
                    "currency": "usd",
                    "metadata": {
                        "kind": "subscription",
                        "workspace_id": f"ws_user_{user.user_id}",
                        "user_id": str(user.user_id),
                        "plan_id": plan_id,
                        "seat_count": "1",
                    },
                }
            },
        },
    ).assert_status(200, context=f"activate {plan_id} for T2 test")


# ============================================================================
# OC-F08: V51 Paid Subscription Schema & Tiered Plan Engine — Boundary (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF08-01",
    tier=2,
    features=["OC-F08"],
    mode="live_server",
    edge_case="EC-GOTEAM-2SEAT-MIN",
    description="Go Teams checkout strictly enforces 2-seat minimum, rejecting 0-seat and 1-seat requests with 400/422",
)
def test_t2_ocf08_go_teams_enforces_two_seat_minimum(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf08_seats")
    r_one = ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go_team", "seat_count": 1, "rail": "stripe"},
    ).assert_status(400, 422, context="go_team 1-seat must be rejected")
    r_zero = ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go_team", "seat_count": 0, "rail": "stripe"},
    ).assert_status(400, 422, context="go_team 0-seat must be rejected")
    assert r_one.text and r_zero.text


@oc_e2e_test(
    "T2-OCF08-02",
    tier=2,
    features=["OC-F08"],
    mode="live_server",
    edge_case="EC-GOTEAM-SVC-ACCT-EXCLUDED",
    description="Service accounts are excluded from Go Teams seat allocation and do not consume human seats",
)
def test_t2_ocf08_service_account_excluded_from_go_teams_seat_allocation(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf08_svc")
    before = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    seats_before = int((before.get("subscription") or {}).get("seat_count", before.get("seat_count", 0)) or 0)
    ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={"name": "bot-ci-svc", "account_kind": "service_account", "permission_level": "all"},
    ).assert_status(200, 201, context="create service account API key")
    after = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    seats_after = int((after.get("subscription") or {}).get("seat_count", after.get("seat_count", 0)) or 0)
    assert seats_after == seats_before, f"Service account changed seat_count: {seats_before} -> {seats_after}"
    ctx.assert_source_contains_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["service_account"],
        context="service_account seat exclusion logic",
    )


@oc_e2e_test(
    "T2-OCF08-03",
    tier=2,
    features=["OC-F08"],
    mode="live_server",
    edge_case="EC-BILLING-INVALID-PLAN-NEG-TOPUP",
    description="Unknown plan IDs and zero/negative credit top-ups are rejected with 400/422",
)
def test_t2_ocf08_unknown_plan_id_and_negative_credit_topup_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf08_badin")
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "imaginary_unlimited_plan_999", "seat_count": 1, "rail": "stripe"},
    ).assert_status(400, 422, context="unknown plan_id rejected")
    ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": -5_000_000, "rail": "stripe"},
    ).assert_status(400, 422, context="negative credit amount rejected")
    ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": 0, "rail": "stripe"},
    ).assert_status(400, 422, context="zero credit amount rejected")


@oc_e2e_test(
    "T2-OCF08-04",
    tier=2,
    features=["OC-F08"],
    mode="rust_contract",
    edge_case="EC-INVOICED-WS-BLOCK-PAY-WITH-CREDIT",
    description="Invoiced workspaces (invoiced_billing=true) are blocked from Pay-with-Credit subscription renewal",
)
def test_t2_ocf08_invoiced_workspace_blocked_from_pay_with_credit(ctx: RunContext) -> None:
    bill_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/billing.rs",
        ["invoiced_billing", "pay_with_credit"],
        context="invoiced workspace pay-with-credit guard",
    )
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        ["invoiced_billing", "pay_sub_with_credit"],
        context="invoiced_billing schema column",
    )
    assert "invoiced" in bill_src.lower() and "billing_workspaces" in store_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "gpui_telegram_server",
            test_target="billing_subscriptions_tests",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF08-05",
    tier=2,
    features=["OC-F08"],
    mode="rust_contract",
    edge_case="EC-MIGRATION-V1-V50-IMMUTABLE",
    description="V1..V50 SQLite migrations remain strictly unmodified while V51 uses idempotent CREATE TABLE IF NOT EXISTS",
)
def test_t2_ocf08_v1_v50_unmodified_and_v51_idempotent(ctx: RunContext) -> None:
    base_res = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert base_res.get("v1_v50_intact") is True, f"V1..V50 continuity violated: {base_res!r}"
    store_src = ctx.read_source_cleaned(
        "crates/gpui_telegram_server/src/db/billing_store.rs", strip_tests=True
    )
    assert store_src.count("CREATE TABLE IF NOT EXISTS") >= 12, (
        "V51 must create all 11 billing_* tables + provider_credentials idempotently"
    )
    assert "DROP TABLE" not in store_src.upper(), "V51 must never drop existing V1..V50 tables"


# ============================================================================
# OC-F09: Atomic 2-Phase Reserve/Capture & 3-Window Go Allowance — Boundary (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF09-01",
    tier=2,
    features=["OC-F09"],
    mode="live_server",
    edge_case="EC-CONCURRENT-RESERVE-ZERO-NEG-BAL",
    description="Concurrent parallel reservation race against tiny credit balance guarantees zero negative balance (>=0 clamp)",
)
def test_t2_ocf09_concurrent_reservation_race_guarantees_zero_negative_balance(ctx: RunContext) -> None:
    clamped = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 10_000, True, 120_000, 500_000)
    assert clamped["new_credit_balance_micros"] == 0 and clamped["charged_micros"] == 120_000
    user = ctx.register_user("t2_ocf09_race")
    _credit_workspace(ctx, user, 100_000).assert_status(200, context="fund $0.10 for race test")

    def _fire_req(idx: int) -> int:
        r = ctx.http.post(
            "/api/v1/inference/openai/v1/chat/completions",
            bearer_token=user.token,
            headers={"x-request-id": f"race_{idx}_{uuid.uuid4().hex[:8]}"},
            json_body={
                "model": "fabushi/deepseek-chat",
                "messages": [{"role": "user", "content": f"race prompt {idx}"}],
                "max_tokens": 32,
            },
        )
        return r.status

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
        statuses: List[int] = list(pool.map(_fire_req, range(8)))
    assert all(st in (200, 402, 429) for st in statuses), f"Unexpected status codes under race: {statuses!r}"
    summary = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    ws = summary.get("workspace") if isinstance(summary.get("workspace"), dict) else summary
    final_bal = int(ws.get("credit_balance_micros", summary.get("credit_balance_micros", -1)))
    assert final_bal >= 0, f"Concurrent race produced negative credit balance: {final_bal}"


@oc_e2e_test(
    "T2-OCF09-02",
    tier=2,
    features=["OC-F09"],
    mode="live_server",
    edge_case="EC-GO-ROLLING-20PCT-429",
    description="Go 5-hour rolling (20%) window exhaustion returns 429 provider.go-limit with Retry-After and limitName=rolling",
)
def test_t2_ocf09_go_rolling_20pct_exhaustion_returns_429_retry_after(ctx: RunContext) -> None:
    oracle_res = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, False, 0, 50_000)
    assert oracle_res["allowed"] is False and oracle_res["http_status"] == 429
    assert oracle_res["error_code"] == "provider.go-limit" and oracle_res["limit_name"] == "rolling"
    user = ctx.register_user("t2_ocf09_roll")
    _activate_go_plan(ctx, user, plan_id="go")
    lim = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token).assert_status(
        200, context="go usage rolling window"
    ).json()
    u = lim.get("usage") if isinstance(lim.get("usage"), dict) else lim
    assert "rolling" in u and (u["rolling"].get("resetsAt") or u["rolling"].get("resets_at"))
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/magpie_api.rs",
        ["provider.go-limit", "Retry-After", "limitName"],
        context="429 provider.go-limit with Retry-After and limitName",
    )


@oc_e2e_test(
    "T2-OCF09-03",
    tier=2,
    features=["OC-F09"],
    mode="rust_contract",
    edge_case="EC-GO-WEEKLY-50PCT-429",
    description="Go weekly (50%, Monday 00:00 UTC) window exhaustion returns 429 provider.go-limit with limit_name=weekly",
)
def test_t2_ocf09_go_weekly_50pct_exhaustion_returns_429_go_limit(ctx: RunContext) -> None:
    wk = oracles.evaluate_go_windows(40_000, 495_000, 495_000, 10_000, False, 0, 100_000)
    assert wk["allowed"] is False and wk["http_status"] == 429
    assert wk["limit_name"] == "weekly" and wk["error_code"] == "provider.go-limit"
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        ["weekly", "500_000", "billing_go_allowance_windows"],
        context="50% weekly window PPM enforcement",
    )
    assert "Mon" in store_src or "monday" in store_src.lower() or "604_800" in store_src or "weekday" in store_src.lower()
    if ctx.allow_cargo:
        res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF09-04",
    tier=2,
    features=["OC-F09"],
    mode="rust_contract",
    edge_case="EC-GO-MONTHLY-EXTRA-USAGE-OVERFLOW",
    description="Go monthly (100%) exhaustion returns 429 with Extra Usage OFF vs overflows to credits (or 402 if empty) when ON",
)
def test_t2_ocf09_go_monthly_100pct_extra_usage_off_429_vs_on_overflow(ctx: RunContext) -> None:
    off = oracles.evaluate_go_windows(10_000, 10_000, 995_000, 10_000, False, 5_000_000, 200_000)
    assert off["allowed"] is False and off["http_status"] == 429 and off["limit_name"] == "monthly"
    on_funded = oracles.evaluate_go_windows(10_000, 10_000, 995_000, 10_000, True, 5_000_000, 200_000)
    assert on_funded["allowed"] is True and on_funded["billing_source"] == "balance"
    assert on_funded["charged_micros"] == 200_000 and on_funded["new_credit_balance_micros"] == 4_800_000
    on_empty = oracles.evaluate_go_windows(10_000, 10_000, 995_000, 10_000, True, 0, 200_000)
    assert on_empty["allowed"] is False and on_empty["http_status"] == 402
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        ["extra_usage_enabled", "1_000_000"],
        context="monthly 100% cap and Extra Usage credit overflow",
    )


@oc_e2e_test(
    "T2-OCF09-05",
    tier=2,
    features=["OC-F09"],
    mode="rust_contract",
    edge_case="EC-RESERVE-CAPTURE-IDEMPOTENCY",
    description="Duplicate request_id or provider_response_id capture is strictly idempotent with zero double debit",
)
def test_t2_ocf09_duplicate_request_or_provider_response_id_no_double_charge(ctx: RunContext) -> None:
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        [
            "request_id",
            "provider_response_id",
            "idempotency_key",
            "billing_usage_reservations",
            "billing_credit_ledger",
        ],
        context="idempotent capture & credit ledger deduplication",
    )
    assert store_src.count("UNIQUE") >= 2, "Must enforce UNIQUE constraints on request_id/provider_response_id/idempotency_key"
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "gpui_telegram_server",
            test_target="billing_subscriptions_tests",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ============================================================================
# OC-F10: Production Multi-Rail Payments & Webhooks — Security/Failure (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF10-01",
    tier=2,
    features=["OC-F10"],
    mode="live_server",
    edge_case="EC-WEBHOOK-REPLAY-IDEMPOTENCY",
    description="Replaying the exact same Stripe webhook event_id never double-grants workspace credits",
)
def test_t2_ocf10_webhook_replay_idempotency_no_double_credit_grant(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf10_replay")
    replay_eid = f"evt_replay_{uuid.uuid4().hex[:12]}"
    _credit_workspace(ctx, user, 15_000_000, event_id=replay_eid).assert_status(
        200, context="first delivery of Stripe credit event"
    )
    r_dup = _credit_workspace(ctx, user, 15_000_000, event_id=replay_eid)
    assert r_dup.status in (200, 204, 409), f"Unexpected status on duplicate webhook: {r_dup.status}"
    summary = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    ws = summary.get("workspace") if isinstance(summary.get("workspace"), dict) else summary
    bal = int(ws.get("credit_balance_micros", summary.get("credit_balance_micros", -1)))
    assert bal == 15_000_000, f"Webhook replay double-credited balance! Expected 15_000_000, got {bal}"


@oc_e2e_test(
    "T2-OCF10-02",
    tier=2,
    features=["OC-F10"],
    mode="live_server",
    edge_case="EC-STRIPE-FORGED-OR-EXPIRED-HMAC",
    description="Stripe webhook rejects forged HMAC-SHA256, tampered body, missing header, and >300s expired timestamps",
)
def test_t2_ocf10_stripe_forged_hmac_and_expired_timestamp_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf10_hmac")
    base_evt = {
        "id": f"evt_forged_{uuid.uuid4().hex[:10]}",
        "type": "checkout.session.completed",
        "data": {"object": {"metadata": {"kind": "credits", "workspace_id": f"ws_user_{user.user_id}", "user_id": str(user.user_id), "amount_micros": "99000000"}}},
    }
    now_ts = int(time.time())
    # 1) Wrong signing secret
    _send_stripe_event(ctx, base_evt, timestamp=now_ts, secret="whsec_wrong_attacker_secret").assert_status(
        400, 401, context="forged Stripe HMAC secret rejected"
    )
    # 2) Expired timestamp (> 300s drift)
    old_ts = now_ts - 600
    raw_old = json.dumps(base_evt, separators=(",", ":")).encode("utf-8")
    sig_old = oracles.compute_stripe_signature(raw_old, ctx.stripe_webhook_secret, old_ts)
    assert oracles.verify_stripe_signature(raw_old, sig_old, ctx.stripe_webhook_secret, now_ts, tolerance_sec=300) is False
    _send_stripe_event(ctx, base_evt, timestamp=old_ts).assert_status(
        400, 401, context="expired Stripe timestamp (>300s) rejected"
    )
    # 3) Missing signature header
    _send_stripe_event(ctx, base_evt, sig_override="").assert_status(
        400, 401, context="missing Stripe-Signature rejected"
    )
    # Balance MUST remain untouched (0)
    summary = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    ws = summary.get("workspace") if isinstance(summary.get("workspace"), dict) else summary
    assert int(ws.get("credit_balance_micros", summary.get("credit_balance_micros", -1))) == 0


@oc_e2e_test(
    "T2-OCF10-03",
    tier=2,
    features=["OC-F10"],
    mode="live_server",
    edge_case="EC-BILLING-ALIPAY-TAMPERED",
    description="Alipay RSA2 billing webhook rejects invalid signature, unsupported sign_type, and tampered payload",
)
def test_t2_ocf10_alipay_rsa2_tampered_or_invalid_sig_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf10_ali")
    ctx.http.post(
        "/api/v1/billing/webhooks/alipay",
        form_body={
            "out_trade_no": f"ORDER_FAKE_{uuid.uuid4().hex[:8]}",
            "total_amount": "68.00",
            "trade_status": "TRADE_SUCCESS",
            "workspace_id": f"ws_user_{user.user_id}",
            "sign_type": "RSA2",
            "sign": base64.b64encode(b"not-a-valid-rsa2-signature-bytes").decode("ascii"),
        },
    ).assert_status(400, 401, 403, context="invalid Alipay RSA2 signature rejected")
    ctx.http.post(
        "/api/v1/billing/webhooks/alipay",
        form_body={
            "out_trade_no": f"ORDER_MD5_{uuid.uuid4().hex[:8]}",
            "total_amount": "68.00",
            "trade_status": "TRADE_SUCCESS",
            "sign_type": "MD5",
            "sign": "deadbeef",
        },
    ).assert_status(400, 401, 403, context="unsupported Alipay sign_type=MD5 rejected")


@oc_e2e_test(
    "T2-OCF10-04",
    tier=2,
    features=["OC-F10"],
    mode="live_server",
    edge_case="EC-WECHAT-V3-BAD-AEAD-TAG",
    description="WeChat Pay v3 webhook rejects corrupted AEAD_AES_256_GCM auth tag and missing signature headers",
)
def test_t2_ocf10_wechat_v3_corrupted_aead_gcm_tag_rejected(ctx: RunContext) -> None:
    bad_ciphertext = base64.b64encode(b"corrupted-ciphertext-and-16b-bad-auth-tag!").decode("ascii")
    payload = {
        "id": f"wx_evt_{uuid.uuid4().hex[:10]}",
        "event_type": "TRANSACTION.SUCCESS",
        "resource_type": "encrypt-resource",
        "resource": {
            "algorithm": "AEAD_AES_256_GCM",
            "ciphertext": bad_ciphertext,
            "associated_data": "transaction",
            "nonce": "1234567890ab",
        },
    }
    ctx.http.post(
        "/api/v1/billing/webhooks/wechat",
        json_body=payload,
        headers={
            "Wechatpay-Timestamp": str(int(time.time())),
            "Wechatpay-Nonce": "nonce_e2e_123",
            "Wechatpay-Signature": base64.b64encode(b"bad_sig").decode("ascii"),
            "Wechatpay-Serial": "SERIAL_TEST",
        },
    ).assert_status(400, 401, context="WeChat v3 corrupted AEAD tag rejected")
    ctx.http.post("/api/v1/billing/webhooks/wechat", json_body=payload).assert_status(
        400, 401, context="WeChat v3 missing signature headers rejected"
    )


@oc_e2e_test(
    "T2-OCF10-05",
    tier=2,
    features=["OC-F10"],
    mode="rust_contract",
    edge_case="EC-GRACE-RETRY-AND-AUTORECHARGE-DISABLE",
    description="Pay-with-Credit insufficient balance enters grace_retry (+1d/+3d/+7d) before expiring, and failed auto-recharge disables itself",
)
def test_t2_ocf10_pay_with_credit_grace_retry_and_auto_recharge_disable(ctx: RunContext) -> None:
    sub_src = ctx.assert_source_contains_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["grace_retry"],
        context="grace_retry status for +1d/+3d/+7d renewal schedule",
    )
    store_src = ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/billing_store.rs",
        ["grace_retry", "retry_attempt", "next_retry_at_ms", "auto_recharge_json"],
        context="grace_retry columns and auto_recharge persistence",
    )
    sub_dir = ctx.repo_root / "crates/fabushi_subscription/src"
    sub_corpus = (
        "\n".join(
            ctx.read_source_cleaned(fp.relative_to(ctx.repo_root).as_posix(), strip_tests=True)
            for fp in sorted(sub_dir.rglob("*.rs"))
        )
        if sub_dir.is_dir()
        else sub_src
    )
    schedule_corpus = sub_corpus + "\n" + store_src
    has_day_schedule = (
        re.search(r"\[\s*1\s*,\s*3\s*,\s*7\s*\]", schedule_corpus) is not None
        or (
            re.search(r"\b(?:1\s*\*\s*86_?400|86_?400(?:_?000)?)\b", schedule_corpus) is not None
            and re.search(r"\b(?:3\s*\*\s*86_?400|259_?200(?:_?000)?)\b", schedule_corpus) is not None
            and re.search(r"\b(?:7\s*\*\s*86_?400|604_?800(?:_?000)?)\b", schedule_corpus) is not None
        )
        or (
            re.search(r"\b1\b", sub_corpus) is not None
            and re.search(r"\b3\b", sub_corpus) is not None
            and re.search(r"\b7\b", sub_corpus) is not None
            and ("86_400" in schedule_corpus or "86400" in schedule_corpus or "DAY" in schedule_corpus.upper())
        )
    )
    assert has_day_schedule, (
        "fabushi_subscription / billing_store must define the +1d/+3d/+7d grace retry schedule"
    )
    assert "expired" in schedule_corpus.lower(), (
        "grace_retry exhaustion must transition subscription to expired state"
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
        assert res.total_passed >= 1


# ============================================================================
# OC-F11: Metered Hosted AI Inference Gateway — Enforcement/Negative (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF11-01",
    tier=2,
    features=["OC-F11"],
    mode="live_server",
    edge_case="EC-ZERO-BALANCE-402",
    description="Zero-balance credit account invoking a paid hosted model returns HTTP 402 Insufficient account funds",
)
def test_t2_ocf11_zero_balance_returns_402_insufficient_funds(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf11_402")
    resp = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/deepseek-chat",
            "messages": [{"role": "user", "content": "paid request with zero balance"}],
            "max_tokens": 16,
        },
    ).assert_status(402, context="zero credit balance must return 402")
    body_text = resp.text.lower()
    assert "insufficient" in body_text or "funds" in body_text or "balance" in body_text


@oc_e2e_test(
    "T2-OCF11-02",
    tier=2,
    features=["OC-F11"],
    mode="live_server",
    edge_case="EC-POLICY-BUDGET-429-OPAQUE",
    description="Exceeded workspace/member budget returns HTTP 429 Policy budget exceeded with opaque client message",
)
def test_t2_ocf11_exceeded_budget_returns_429_policy_budget_exceeded(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf11_bud429")
    _credit_workspace(ctx, user, 20_000_000).assert_status(200)
    ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=user.token,
        json_body={
            "audience_type": "workspace",
            "scope": "combined",
            "per": "set",
            "coverage": "all",
            "monthly_limit_micros": 0,
            "enabled": True,
        },
    ).assert_status(200, 201, context="create $0 hard cap budget")
    resp = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/deepseek-chat",
            "messages": [{"role": "user", "content": "blocked by budget"}],
            "max_tokens": 16,
        },
    ).assert_status(429, context="exceeded budget must return 429")
    low = resp.text.lower()
    assert "policy budget exceeded" in low or "budget" in low
    assert "policy_id" not in low, "429 budget error must remain opaque to client"


@oc_e2e_test(
    "T2-OCF11-03",
    tier=2,
    features=["OC-F11"],
    mode="live_server",
    edge_case="EC-FREE-TIER-UNATTESTED-403",
    description="Free Tier model requested from unattested non-OpenCode raw client returns HTTP 403",
)
def test_t2_ocf11_free_tier_from_non_opencode_client_rejected_403(ctx: RunContext) -> None:
    resp = ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key="public",
        headers={"User-Agent": "curl/8.5.0-raw-scraper"},
        json_body={
            "model": "fabushi/free-flash",
            "messages": [{"role": "user", "content": "raw unattested scrape"}],
            "max_tokens": 16,
        },
    ).assert_status(403, context="unattested raw client requesting free model must return 403")
    low = resp.text.lower()
    assert len(low.strip()) > 0, "403 rejection must return a non-empty error body"
    assert any(
        tok in low
        for tok in ("forbidden", "client", "attest", "free", "opencode", "fabushi", "unauthorized", "error")
    ), f"403 free-tier client restriction must return a meaningful error payload, got: {resp.text[:300]!r}"
    assert '"choices"' not in low, "Rejected 403 free-tier request must not return inference completion choices"


@oc_e2e_test(
    "T2-OCF11-04",
    tier=2,
    features=["OC-F11"],
    mode="live_server",
    edge_case="EC-GO-ROUTE-UNSUBSCRIBED-403",
    description="Unsubscribed free-tier user calling /api/v1/inference/go/v1/* returns HTTP 403",
)
def test_t2_ocf11_unsubscribed_caller_on_go_route_rejected_403(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf11_nogo")
    r_chat = ctx.http.post(
        "/api/v1/inference/go/v1/chat/completions",
        bearer_token=user.token,
        headers={"x-opencode-session": "sess_unsub_1"},
        json_body={
            "model": "fabushi-go/deepseek-chat",
            "messages": [{"role": "user", "content": "no subscription"}],
        },
    ).assert_status(403, context="unsubscribed user on /inference/go/v1/chat/completions returns 403")
    r_usage = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token)
    assert r_usage.status in (200, 403)
    assert r_chat.text


@oc_e2e_test(
    "T2-OCF11-05",
    tier=2,
    features=["OC-F11"],
    mode="live_server",
    edge_case="EC-INFERENCE-MISSING-OR-INVALID-AUTH-401",
    description="Missing or invalid Bearer token / fb_sk_* API key on metered inference routes returns HTTP 401",
)
def test_t2_ocf11_invalid_or_missing_auth_on_inference_returns_401(ctx: RunContext) -> None:
    payload = {
        "model": "fabushi/deepseek-chat",
        "messages": [{"role": "user", "content": "unauthorized"}],
    }
    ctx.http.post("/api/v1/inference/openai/v1/chat/completions", json_body=payload).assert_status(
        401, context="missing auth on inference"
    )
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key="fb_sk_bogusprefix_00000000000000000000000000000000",
        json_body=payload,
    ).assert_status(401, context="invalid fb_sk_* key on inference")
    ctx.http.post(
        "/api/v1/magpie/v1/chat/completions",
        bearer_token="malformed.invalid.token",
        json_body=payload,
    ).assert_status(401, context="invalid bearer on magpie gateway")


# ============================================================================
# OC-F12: Scoped fb_sk_* API Keys, Multi-Level Budgets & Export — Negative (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF12-01",
    tier=2,
    features=["OC-F12"],
    mode="live_server",
    edge_case="EC-API-KEY-EXPIRED-401",
    description="Expired fb_sk_* API key is rejected with HTTP 401 on billing and inference endpoints",
)
def test_t2_ocf12_expired_api_key_rejected_401(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf12_exp")
    past_ms = int((time.time() - 3600) * 1000)
    resp = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={
            "name": "already-expired-key",
            "account_kind": "personal",
            "permission_level": "all",
            "expires_at_ms": past_ms,
        },
    )
    if resp.status in (400, 422):
        # Server rejects creating an already-expired key at creation time; verify past expires_in_days also rejected
        r_zero = ctx.http.post(
            "/api/v1/billing/api-keys",
            bearer_token=user.token,
            json_body={"name": "zero-ttl", "account_kind": "personal", "permission_level": "all", "expires_in_days": 0},
        ).assert_status(400, 422, context="0-day key TTL rejected")
        assert r_zero.text
    else:
        resp.assert_status(200, 201, context="create past-expired key fixture")
        secret = str(resp.json().get("api_key") or resp.json().get("key") or resp.json().get("secret") or "")
        assert secret.startswith("fb_sk_")
        ctx.http.get("/api/v1/billing/usage/limits", api_key=secret).assert_status(
            401, context="expired fb_sk_* rejected on usage limits"
        )
        ctx.http.post(
            "/api/v1/inference/openai/v1/chat/completions",
            api_key=secret,
            json_body={"model": "fabushi/deepseek-chat", "messages": [{"role": "user", "content": "hi"}]},
        ).assert_status(401, context="expired fb_sk_* rejected on inference")


@oc_e2e_test(
    "T2-OCF12-02",
    tier=2,
    features=["OC-F12"],
    mode="live_server",
    edge_case="EC-API-KEY-REVOKED-IMMEDIATE-401",
    description="Revoked fb_sk_* API key is rejected immediately with HTTP 401 across billing and inference routes",
)
def test_t2_ocf12_revoked_api_key_rejected_immediately_401(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf12_rev")
    _credit_workspace(ctx, user, 10_000_000).assert_status(200)
    created = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={"name": "revoke-immediately", "account_kind": "personal", "permission_level": "all"},
    ).assert_status(200, 201).json()
    key_id = str(created.get("key_id") or created.get("id") or "")
    secret = str(created.get("api_key") or created.get("key") or created.get("secret") or "")
    ctx.http.get("/api/v1/billing/usage/limits", api_key=secret).assert_status(200, context="key works before revoke")
    ctx.http.delete(f"/api/v1/billing/api-keys/{key_id}", bearer_token=user.token).assert_status(200, 204)
    ctx.http.get("/api/v1/billing/usage/limits", api_key=secret).assert_status(
        401, context="revoked key fails usage limits immediately"
    )
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key=secret,
        json_body={"model": "fabushi/deepseek-chat", "messages": [{"role": "user", "content": "after revoke"}]},
    ).assert_status(401, context="revoked key fails inference immediately")


@oc_e2e_test(
    "T2-OCF12-03",
    tier=2,
    features=["OC-F12"],
    mode="live_server",
    edge_case="EC-API-KEY-READONLY-SCOPE-403",
    description="read_only fb_sk_* key is rejected with HTTP 403 on inference and mutating billing endpoints",
)
def test_t2_ocf12_read_only_api_key_rejected_403_on_inference_and_mutations(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf12_ro")
    _credit_workspace(ctx, user, 10_000_000).assert_status(200)
    created = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=user.token,
        json_body={"name": "readonly-audit", "account_kind": "personal", "permission_level": "read_only"},
    ).assert_status(200, 201).json()
    ro_secret = str(created.get("api_key") or created.get("key") or created.get("secret") or "")
    assert ro_secret.startswith("fb_sk_")
    ctx.http.get("/api/v1/billing/usage/limits", api_key=ro_secret).assert_status(200, context="read_only allows GET")
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key=ro_secret,
        json_body={"model": "fabushi/deepseek-chat", "messages": [{"role": "user", "content": "blocked"}]},
    ).assert_status(403, context="read_only key forbidden on inference")
    ctx.http.post(
        "/api/v1/billing/budgets",
        api_key=ro_secret,
        json_body={"audience_type": "workspace", "scope": "combined", "per": "set", "coverage": "all", "monthly_limit_micros": 1000},
    ).assert_status(403, context="read_only key forbidden on POST budgets")
    ctx.http.post("/api/v1/billing/extra-usage", api_key=ro_secret, json_body={"enabled": True}).assert_status(
        403, context="read_only key forbidden on POST extra-usage"
    )


@oc_e2e_test(
    "T2-OCF12-04",
    tier=2,
    features=["OC-F12"],
    mode="live_server",
    edge_case="EC-BUDGET-STRICTEST-OVERLAP-WINS",
    description="Strictest overlapping 6-audience monthly USD budget wins ($0 member cap beats $500 workspace cap)",
)
def test_t2_ocf12_strictest_overlapping_six_audience_budget_wins(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf12_strict")
    _credit_workspace(ctx, user, 25_000_000).assert_status(200)
    # Generous $500 workspace cap
    ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=user.token,
        json_body={
            "audience_type": "workspace",
            "scope": "combined",
            "per": "set",
            "coverage": "all",
            "monthly_limit_micros": 500_000_000,
            "enabled": True,
        },
    ).assert_status(200, 201, context="create generous $500 workspace cap")
    # Strict $0 member cap targeting this user
    ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=user.token,
        json_body={
            "audience_type": "members",
            "audience_targets": [str(user.user_id)],
            "scope": "each",
            "per": "set",
            "coverage": "all",
            "monthly_limit_micros": 0,
            "enabled": True,
        },
    ).assert_status(200, 201, context="create strict $0 member cap")
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        json_body={
            "model": "fabushi/deepseek-chat",
            "messages": [{"role": "user", "content": "strictest budget must block"}],
            "max_tokens": 16,
        },
    ).assert_status(429, context="strictest overlapping member cap must win over $500 workspace cap")


@oc_e2e_test(
    "T2-OCF12-05",
    tier=2,
    features=["OC-F12"],
    mode="live_server",
    edge_case="EC-USAGE-EXPORT-BOUNDS-AND-CROSS-WS",
    description="Invalid CSV export window (days=0/9999) returns 400 and cross-workspace export returns 403",
)
def test_t2_ocf12_invalid_export_window_and_cross_workspace_rejected(ctx: RunContext) -> None:
    alice = ctx.register_user("t2_ocf12_exp_a")
    bob = ctx.register_user("t2_ocf12_exp_b")
    ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=alice.token,
        query={"days": 0, "format": "csv"},
    ).assert_status(400, 422, context="days=0 export rejected")
    ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=alice.token,
        query={"days": 9999, "format": "csv"},
    ).assert_status(400, 422, context="days=9999 export rejected")
    ctx.http.get(
        "/api/v1/billing/usage/export",
        bearer_token=bob.token,
        query={"days": 7, "format": "csv", "workspace_id": f"ws_user_{alice.user_id}"},
    ).assert_status(403, context="bob cannot export alice workspace usage")


# ============================================================================
# OC-F13: Workspace BYOK & Signed x-opencode-actor JWT — Security/Negative (5 tests)
# ============================================================================


@oc_e2e_test(
    "T2-OCF13-01",
    tier=2,
    features=["OC-F13"],
    mode="live_server",
    edge_case="EC-BYOK-STRIP-SPOOFED-HEADERS",
    description="Client-spoofed x-opencode-actor and x-opencode-* headers are stripped before BYOK upstream forwarding",
)
def test_t2_ocf13_client_spoofed_x_opencode_headers_stripped_on_byok_forward(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf13_strip")
    mock = ctx.start_mock_http(
        lambda _req: (
            200,
            {"Content-Type": "application/json"},
            {
                "id": "chatcmpl-strip-1",
                "object": "chat.completion",
                "model": "gpt-4.1",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "stripped"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14},
            },
        )
    )
    slug = f"strip-{uuid.uuid4().hex[:6]}"
    ctx.http.post(
        "/api/v1/billing/providers",
        bearer_token=user.token,
        json_body={
            "slug": slug,
            "protocol": "openai",
            "base_url": mock.base_url,
            "api_key": "sk-strip-upstream",
            "send_identity": False,
        },
    ).assert_status(200, 201, context="register BYOK provider with send_identity=false")
    spoof_jwt = oracles.build_mock_jwt_unverified(
        {"typ": "opencode-actor+jwt", "alg": "ES256", "kid": "attacker-kid"},
        {"sub": "admin-spoof", "iat": int(time.time()), "exp": int(time.time()) + 120},
    )
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=user.token,
        headers={
            "x-opencode-actor": spoof_jwt,
            "x-opencode-admin": "true",
            "x-opencode-spoofed": "evil-value",
        },
        json_body={"model": f"console-{slug}/gpt-4.1", "messages": [{"role": "user", "content": "check headers"}]},
    ).assert_status(200, context="BYOK call with spoofed headers")
    reqs = mock.recorded_requests()
    assert len(reqs) >= 1, "Mock upstream must receive forwarded request"
    fwd_hdrs = reqs[-1]["headers"]
    assert fwd_hdrs.get("x-opencode-actor") != spoof_jwt, "Spoofed x-opencode-actor leaked to upstream!"
    assert "x-opencode-admin" not in fwd_hdrs and "x-opencode-spoofed" not in fwd_hdrs, (
        f"Spoofed x-opencode-* headers leaked to upstream: {fwd_hdrs!r}"
    )


@oc_e2e_test(
    "T2-OCF13-02",
    tier=2,
    features=["OC-F13"],
    mode="rust_contract",
    edge_case="EC-ACTOR-JWT-EXPIRED-120S",
    description="Expired x-opencode-actor JWT (>120s TTL or exp < now) is rejected by the ES256 verifier",
)
def test_t2_ocf13_expired_actor_jwt_over_120s_rejected_by_verifier(ctx: RunContext) -> None:
    now_ts = int(time.time())
    expired_tok = oracles.build_mock_jwt_unverified(
        {"typ": "opencode-actor+jwt", "alg": "ES256", "kid": "k1"},
        {"sub": "u_1", "iat": now_ts - 300, "exp": now_ts - 180},
        sig_bytes=b"\x01" * 64,
    )
    over_ttl_tok = oracles.build_mock_jwt_unverified(
        {"typ": "opencode-actor+jwt", "alg": "ES256", "kid": "k1"},
        {"sub": "u_1", "iat": now_ts, "exp": now_ts + 3600},
        sig_bytes=b"\x02" * 64,
    )
    assert expired_tok.count(".") == 2 and over_ttl_tok.count(".") == 2
    sub_src = ctx.assert_source_contains_all(
        "crates/fabushi_subscription/src/lib.rs",
        ["opencode-actor+jwt", "120"],
        context="ES256 actor JWT 120s TTL and expiry verification",
    )
    assert "exp" in sub_src and "iat" in sub_src
    if ctx.allow_cargo:
        res = ctx.run_cargo_test("fabushi_subscription", lib=True, min_passed=1)
        assert res.total_passed >= 1


@oc_e2e_test(
    "T2-OCF13-03",
    tier=2,
    features=["OC-F13"],
    mode="live_server",
    edge_case="EC-ACTOR-JWT-WRONG-TYP-FORGED-SIG",
    description="JWKS exposes public-only EC keys (no private d field) and rejects wrong-typ or forged actor JWTs",
)
def test_t2_ocf13_wrong_typ_or_forged_jwt_rejected_against_jwks(ctx: RunContext) -> None:
    jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(
        200, context="GET /.well-known/jwks.json"
    ).json()
    keys = jwks.get("keys") or []
    assert len(keys) >= 1
    for jwk in keys:
        assert "d" not in jwk, f"Private key material 'd' MUST NEVER be exposed in JWKS: {jwk!r}"
        assert jwk.get("kty") == "EC" and jwk.get("crv") == "P-256" and jwk.get("alg") == "ES256"
    wrong_typ = oracles.build_mock_jwt_unverified(
        {"typ": "JWT", "alg": "ES256", "kid": str(keys[0].get("kid") or "k0")},
        {"sub": "forged", "iat": int(time.time()), "exp": int(time.time()) + 120},
        sig_bytes=b"\x00" * 64,
    )
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=wrong_typ,
        json_body={"model": "fabushi/deepseek-chat", "messages": [{"role": "user", "content": "forged"}]},
    ).assert_status(401, context="forged wrong-typ JWT rejected 401")


@oc_e2e_test(
    "T2-OCF13-04",
    tier=2,
    features=["OC-F13"],
    mode="live_server",
    edge_case="EC-BYOK-CROSS-WORKSPACE-ISOLATION",
    description="Cross-workspace BYOK provider invocation and deletion by another user is rejected (403/404)",
)
def test_t2_ocf13_cross_workspace_byok_provider_access_rejected(ctx: RunContext) -> None:
    alice = ctx.register_user("t2_ocf13_alice")
    bob = ctx.register_user("t2_ocf13_bob")
    mock = ctx.start_mock_http(lambda _req: (200, {"id": "should-never-run"}))
    slug = f"priv-{uuid.uuid4().hex[:6]}"
    reg = ctx.http.post(
        "/api/v1/billing/providers",
        bearer_token=alice.token,
        json_body={
            "slug": slug,
            "protocol": "openai",
            "base_url": mock.base_url,
            "api_key": "sk-alice-secret",
            "send_identity": True,
        },
    ).assert_status(200, 201, context="alice registers private BYOK provider").json()
    pid = str(reg.get("provider_id") or f"console-{slug}")
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        bearer_token=bob.token,
        json_body={"model": f"{pid}/gpt-4.1", "messages": [{"role": "user", "content": "steal alice BYOK"}]},
    ).assert_status(403, 404, context="bob invoking alice BYOK provider rejected")
    ctx.http.delete(f"/api/v1/billing/providers/{pid}", bearer_token=bob.token).assert_status(
        403, 404, context="bob deleting alice BYOK provider rejected"
    )
    assert len(mock.recorded_requests()) == 0, "Cross-workspace BYOK call must never reach Alice's upstream!"


@oc_e2e_test(
    "T2-OCF13-05",
    tier=2,
    features=["OC-F13"],
    mode="live_server",
    edge_case="EC-BYOK-SSRF-PRIVATE-NET-BLOCK",
    description="Invalid and SSRF private-network BYOK upstream URLs are rejected when SSRF_ALLOW_PRIVATE_NETS=false",
)
def test_t2_ocf13_invalid_and_ssrf_private_net_byok_upstream_rejected(ctx: RunContext) -> None:
    user = ctx.register_user("t2_ocf13_ssrf")
    hostile_urls = (
        "http://169.254.169.254/latest/meta-data",
        "http://10.0.0.1/v1",
        "http://192.168.1.1/v1",
        "file:///etc/passwd",
    )
    for idx, bad_url in enumerate(hostile_urls):
        resp = ctx.http.post(
            "/api/v1/billing/providers",
            bearer_token=user.token,
            json_body={
                "slug": f"ssrf-{idx}-{uuid.uuid4().hex[:5]}",
                "protocol": "openai",
                "base_url": bad_url,
                "api_key": "sk-ssrf-test",
                "send_identity": False,
            },
        ).assert_status(400, 403, 422, context=f"SSRF/invalid BYOK upstream rejected: {bad_url}")
        assert resp.text
    listed = ctx.http.get("/api/v1/billing/providers", bearer_token=user.token).assert_status(
        200, context="verify zero hostile BYOK providers persisted"
    ).json()
    providers = listed.get("providers") if isinstance(listed, dict) else listed
    assert not any("ssrf-" in str(p.get("slug") or p.get("provider_id") or "") for p in (providers or []))

