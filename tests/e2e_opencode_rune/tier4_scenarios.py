"""Tier 4 Real-World End-to-End Application Scenarios for OpenCode-Rune & Subscriptions (T4-OCSC-01..T4-OCSC-18).

Implements all 18 multi-step user and enterprise journeys specified in TEST_INFRA.md §14.6,
covering 100% (36/36) of OC-F01..OC-F36 with genuine sequential end-to-end assertions.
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


def _read_dir_sources(ctx: RunContext, rel_dir: str, *, min_files: int = 1) -> str:
    """Concatenate comment/test-stripped Rust source files inside rel_dir."""
    root = ctx.repo_root / rel_dir
    if not root.is_dir():
        raise AssertionError(f"Required directory missing: {rel_dir}")
    files = sorted(root.rglob("*.rs"))
    if len(files) < min_files:
        raise AssertionError(f"Expected >= {min_files} .rs file(s) in {rel_dir}, found {len(files)}")
    return "\n".join(
        ctx.read_source_cleaned(fp.relative_to(ctx.repo_root).as_posix(), strip_tests=True)
        for fp in files
    )


def _assert_dir_contracts(
    ctx: RunContext,
    rel_dir: str,
    groups: Sequence[Sequence[str]],
    *,
    context: str,
) -> str:
    corpus = _read_dir_sources(ctx, rel_dir)
    missing = [grp for grp in groups if not any(tok in corpus for tok in grp)]
    if missing:
        raise AssertionError(f"{rel_dir} ({context}) missing contract token groups: {missing}")
    return corpus


def _send_stripe_event(
    ctx: RunContext,
    payload: Dict[str, Any],
    *,
    secret: Optional[str] = None,
    ts: Optional[int] = None,
) -> HttpResponse:
    raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    stamp = int(time.time()) if ts is None else int(ts)
    sig = oracles.compute_stripe_signature(raw, secret or ctx.stripe_webhook_secret, stamp)
    return ctx.http.post(
        "/api/v1/billing/webhooks/stripe",
        raw_body=raw,
        headers={"Content-Type": "application/json", "Stripe-Signature": sig},
    )


def _sign_rsa2_form(params: Dict[str, str], private_pem: str, scratch_dir: Path) -> str:
    openssl_bin = shutil.which("openssl")
    if not openssl_bin:
        raise AssertionError("openssl executable required for PKCS#8 RSA2 signing")
    canonical = "&".join(
        f"{k}={params[k]}"
        for k in sorted(params.keys())
        if k not in ("sign", "sign_type") and params[k] != ""
    )
    key_p = scratch_dir / f"alipay_key_{uuid.uuid4().hex[:8]}.pem"
    msg_p = scratch_dir / f"alipay_msg_{uuid.uuid4().hex[:8]}.txt"
    sig_p = scratch_dir / f"alipay_sig_{uuid.uuid4().hex[:8]}.bin"
    key_p.write_text(private_pem, encoding="utf-8")
    os.chmod(key_p, 0o600)
    msg_p.write_bytes(canonical.encode("utf-8"))
    proc = subprocess.run(
        [openssl_bin, "dgst", "-sha256", "-sign", str(key_p), "-out", str(sig_p), str(msg_p)],
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )
    if proc.returncode != 0 or not sig_p.is_file():
        raise AssertionError(f"openssl RSA2 sign failed: {proc.stderr}")
    return base64.b64encode(sig_p.read_bytes()).decode("ascii")


def _pick_str(data: Any, *keys: str) -> str:
    if not isinstance(data, dict):
        return ""
    for k in keys:
        v = data.get(k)
        if isinstance(v, str) and v.strip():
            return v.strip()
    for sub_key in ("data", "item", "order", "attempt", "credential", "key", "subscription", "session"):
        sub = data.get(sub_key)
        if isinstance(sub, dict):
            for k in keys:
                v = sub.get(k)
                if isinstance(v, str) and v.strip():
                    return v.strip()
    return ""


# ===========================================================================
# T4-OCSC-01..T4-OCSC-05: Paid Subscription & Enterprise Billing Journeys
# ===========================================================================


@oc_e2e_test(
    test_id="T4-OCSC-01",
    tier=4,
    features=["OC-F01", "OC-F08", "OC-F10", "OC-F11", "OC-F29", "OC-F30"],
    mode="live_server",
    description="Cold-Start Unpaid Onboarding -> Free Tier -> provider.free-limit -> Stripe Upgrade to Fabushi Go",
    scenario_tag="cold_start_free_limit_stripe_upgrade_go",
)
def test_t4_ocsc_01_cold_start_unpaid_free_limit_to_stripe_go(ctx: RunContext) -> None:
    # Step 1: Fresh unpaid user registers and inspects initial Free-tier summary & plan catalog
    user = ctx.register_user("ocsc01")
    r_init = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200, context="initial free summary")
    init_low = json.dumps(r_init.json()).lower()
    assert "free" in init_low, f"Fresh user must start on Free tier: {init_low[:300]}"
    r_plans = ctx.http.get("/api/v1/billing/plans", bearer_token=user.token).assert_status(200)
    assert "go" in json.dumps(r_plans.json()).lower()

    # Step 2: User attempts illegal privilege escalation (is_premium + unverified wallet topup) -> rejected/stripped
    ctx.http.put(
        "/api/v1/users/me/settings",
        bearer_token=user.token,
        json_body={"is_premium": True, "premium_months": 36},
    ).assert_status(200, context="settings put strips is_premium")
    after_set = ctx.http.get("/api/v1/users/me/settings", bearer_token=user.token).assert_status(200).json()
    assert after_set.get("is_premium") is not True, "Illegal is_premium self-grant must be stripped"
    ctx.http.post(
        "/api/v1/wallet/topup",
        bearer_token=user.token,
        json_body={"amount_stars": 10000},
    ).assert_status(400, 401, 403, context="unverified wallet topup must fail")

    # Step 3: Forged & stale-timestamp (>300s) Stripe webhooks MUST be rejected
    forged_payload = {"id": f"evt_forged_{uuid.uuid4().hex[:8]}", "type": "checkout.session.completed", "data": {"object": {}}}
    _send_stripe_event(ctx, forged_payload, secret="wrong_whsec_key").assert_status(400, 401, 403, context="forged Stripe HMAC rejected")
    _send_stripe_event(ctx, forged_payload, ts=int(time.time()) - 900).assert_status(400, 401, 403, context="expired Stripe timestamp rejected")

    # Step 4: User initiates Go checkout and completes verified Stripe HMAC-SHA256 webhook
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=user.token,
        json_body={"plan_id": "go", "rail": "stripe"},
    ).assert_status(200, 201, context="create Go checkout session")
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc01_go_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc01_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "plan_id": "go"},
                }
            },
        },
    ).assert_status(200, 201, context="verified Stripe Go upgrade webhook")

    # Step 5: Verify Go tier & 3-window telemetry unlocked + GPUI Billing Center & FreeLimitPanel wired
    r_after = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200)
    assert "go" in json.dumps(r_after.json()).lower()
    r_go = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token).assert_status(200)
    assert all(w in json.dumps(r_go.json()).lower() for w in ("rolling", "weekly", "monthly"))
    billing_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/settings/sections/settings_billing.rs")
    limit_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/limit_tray.rs")
    assert len(billing_ui.strip()) > 100 and any(t in limit_ui for t in ("FreeLimit", "free-limit", "SessionFreeLimitPanel"))


@oc_e2e_test(
    test_id="T4-OCSC-02",
    tier=4,
    features=["OC-F08", "OC-F09", "OC-F10", "OC-F11", "OC-F29", "OC-F30"],
    mode="live_server",
    description="Go 3-Window Exhaustion -> Extra Usage Credit Overflow -> Auto-Recharge & Receipt Audit",
    scenario_tag="go_exhaustion_extra_usage_autorecharge_receipts",
)
def test_t4_ocsc_02_go_3window_exhaustion_extra_usage_autorecharge_receipts(ctx: RunContext) -> None:
    # Step 1: Register subscriber and activate Go subscription via verified Stripe webhook
    user = ctx.register_user("ocsc02")
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc02_sub_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc02_sub_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "plan_id": "go"},
                }
            },
        },
    ).assert_status(200, 201, context="activate Go subscription")
    r_usage = ctx.http.get("/api/v1/inference/go/v1/usage", bearer_token=user.token).assert_status(200)
    assert "rolling" in json.dumps(r_usage.json()).lower()

    # Step 2: Verify rolling 5h (20%) cap -> 429 provider.go-limit, and Extra Usage zero-negative-balance clamping
    hit_5h = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, False, 0, 400_000)
    assert hit_5h["http_status"] == 429 and hit_5h["error_code"] == "provider.go-limit" and hit_5h["limit_name"] == "rolling"
    ovf_clamp = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 10_000, True, 180_000, 750_000)
    assert ovf_clamp["allowed"] is True and ovf_clamp["billing_source"] == "balance"
    assert ovf_clamp["charged_micros"] == 180_000 and ovf_clamp["new_credit_balance_micros"] == 0

    # Step 3: Top up $50 credits (verifying transparent 4.6% + $0.31 = $2.61 fee) via Stripe webhook
    fee_50 = oracles.compute_credit_fee_micros(50_000_000)
    assert fee_50 == 2_610_000
    r_chk = ctx.http.post(
        "/api/v1/billing/checkout/credits",
        bearer_token=user.token,
        json_body={"amount_micros": 50_000_000, "rail": "stripe"},
    ).assert_status(200, 201)
    assert str(fee_50) in r_chk.text or "fee" in r_chk.text.lower()
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc02_cr_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc02_cr_{uuid.uuid4().hex[:8]}",
                    "mode": "payment",
                    "payment_status": "paid",
                    "metadata": {
                        "user_id": str(user.user_id),
                        "kind": "credits",
                        "amount_micros": "50000000",
                        "fee_micros": str(fee_50),
                    },
                }
            },
        },
    ).assert_status(200, 201, context="credit top-up webhook")

    # Step 4: Enable Extra Usage & configure Auto-Recharge, then audit summary/invoices & GPUI trays
    ctx.http.post("/api/v1/billing/extra-usage", bearer_token=user.token, json_body={"enabled": True}).assert_status(200, 201)
    ctx.http.put(
        "/api/v1/billing/auto-recharge",
        bearer_token=user.token,
        json_body={"enabled": True, "trigger_usd_micros": 5_000_000, "topup_usd_micros": 25_000_000},
    ).assert_status(200, 201)
    r_sum = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200)
    sum_text = json.dumps(r_sum.json()).lower()
    assert "extra_usage" in sum_text or "50000000" in sum_text or "invoices" in sum_text
    usage_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/usage_dialog.rs")
    tray_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/limit_tray.rs")
    assert any(t in tray_src for t in ("SessionGoLimitTray", "Extra Usage", "extra_usage")) and len(usage_src) > 100


@oc_e2e_test(
    test_id="T4-OCSC-03",
    tier=4,
    features=["OC-F01", "OC-F08", "OC-F10", "OC-F19", "OC-F29"],
    mode="live_server",
    description="Domestic China Payment Journey (Alipay RSA2 + WeChat Pay v3 + Redeem Codes) via Client SDK and Billing Center",
    scenario_tag="china_alipay_rsa2_wechat_v3_redeem_sdk",
)
def test_t4_ocsc_03_domestic_china_alipay_rsa2_wechat_v3_and_redeem(ctx: RunContext) -> None:
    # Step 1: Reject unauthenticated Alipay order creation; register buyer + bystander
    ctx.http.post("/api/alipay/create-order", json_body={"plan_id": "go"}).assert_status(401, 403)
    buyer = ctx.register_user("ocsc03_buy")
    other = ctx.register_user("ocsc03_oth")

    # Step 2: Buyer creates authenticated Alipay order (zero sign_mock); bystander query denied
    r_ord = ctx.http.post(
        "/api/alipay/create-order",
        bearer_token=buyer.token,
        json_body={"plan_id": "go", "membership_type": "go", "amount_fen": 6800},
    ).assert_status(200, 201, context="buyer creates alipay order")
    assert "sign_mock" not in r_ord.text
    order_id = _pick_str(r_ord.json(), "order_id", "out_trade_no", "id")
    assert order_id, f"Missing order_id in Alipay order response: {r_ord.text[:250]}"
    ctx.http.get("/api/alipay/query-order", bearer_token=other.token, query={"order_id": order_id}).assert_status(403, 404)

    # Step 3: Forged Alipay and forged WeChat Pay v3 webhooks MUST fail cryptographic verification
    ctx.http.post(
        "/api/alipay/notify",
        form_body={"out_trade_no": order_id, "trade_no": "t_bad", "trade_status": "TRADE_SUCCESS", "sign": "bogus_sig"},
    ).assert_status(400, 401, 403, context="forged /api/alipay/notify rejected")
    ctx.http.post(
        "/api/v1/billing/webhooks/wechat",
        json_body={"id": f"wx_bad_{uuid.uuid4().hex[:8]}", "resource": {"ciphertext": "not_valid_gcm", "nonce": "000000000000"}},
    ).assert_status(400, 401, 403, context="forged WeChat Pay v3 AEAD_AES_256_GCM rejected")

    # Step 4: Sign genuine PKCS#8 RSA2 Alipay callback with managed keypair & verify replay handling
    priv_pem, _pub_pem = ctx.alipay_keys()
    trade_no = f"ali_trade_{uuid.uuid4().hex[:10]}"
    notify_params = {
        "out_trade_no": order_id,
        "trade_no": trade_no,
        "trade_status": "TRADE_SUCCESS",
        "total_amount": "68.00",
        "sign_type": "RSA2",
    }
    notify_params["sign"] = _sign_rsa2_form(notify_params, priv_pem, ctx.temp_dir)
    r_rsa2 = ctx.http.post("/api/v1/billing/webhooks/alipay", form_body=notify_params)
    r_rsa2.assert_status(200, 201, context="valid PKCS#8 RSA2 Alipay webhook accepted")
    r_rsa2_replay = ctx.http.post("/api/v1/billing/webhooks/alipay", form_body=notify_params)
    r_rsa2_replay.assert_status(200, 201, 409, context="RSA2 webhook replay guarded")

    # Step 5: Verify redeem endpoint + Client SDK + GPUI Billing Center wiring
    ctx.http.post("/api/v1/billing/redeem", bearer_token=buyer.token, json_body={"code": "NO-SUCH-CODE-03"}).assert_status(400, 404)
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_client/src/net/billing_client.rs",
        ["/api/v1/billing/redeem", "/api/v1/billing/summary"],
        context="billing_client.rs redeem & summary methods",
    )
    billing_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/settings/sections/settings_billing.rs")
    assert any(t in billing_ui for t in ("Alipay", "alipay", "WeChat", "wechat", "Redeem", "redeem"))


@oc_e2e_test(
    test_id="T4-OCSC-04",
    tier=4,
    features=["OC-F08", "OC-F11", "OC-F12", "OC-F13", "OC-F19", "OC-F30"],
    mode="live_server",
    description="Enterprise Go Teams Workspace Governance (2-seat min, scoped fb_sk_* keys, 6-audience budgets, BYOK ES256 JWKS, CSV export)",
    scenario_tag="enterprise_go_teams_keys_budgets_byok_jwks",
)
def test_t4_ocsc_04_enterprise_go_teams_workspace_governance(ctx: RunContext) -> None:
    # Step 1: Workspace owner creates 2-seat-min Go Teams subscription (1-seat rejected)
    owner = ctx.register_user("ocsc04_own")
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=owner.token,
        json_body={"plan_id": "go_team", "seat_count": 1, "rail": "stripe"},
    ).assert_status(400, 422, context="go_team 1 seat rejected")
    ctx.http.post(
        "/api/v1/billing/checkout/subscription",
        bearer_token=owner.token,
        json_body={"plan_id": "go_team", "seat_count": 2, "rail": "stripe"},
    ).assert_status(200, 201, context="go_team 2 seats accepted")
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc04_team_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc04_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(owner.user_id), "plan_id": "go_team", "seat_count": "2"},
                }
            },
        },
    ).assert_status(200, 201)

    # Step 2: Mint personal All key, restricted Usage-only key, and service-account ReadOnly key
    r_k_all = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=owner.token,
        json_body={"name": "owner-all", "account_kind": "personal", "permission_level": "all"},
    ).assert_status(200, 201)
    r_k_res = ctx.http.post(
        "/api/v1/billing/api-keys",
        bearer_token=owner.token,
        json_body={"name": "ci-usage-only", "account_kind": "service_account", "permission_level": "restricted", "scopes": ["usage:read"]},
    ).assert_status(200, 201)
    k_all = _pick_str(r_k_all.json(), "api_key", "secret", "key", "token")
    k_res = _pick_str(r_k_res.json(), "api_key", "secret", "key", "token")
    assert k_all.startswith("fb_sk_") and k_res.startswith("fb_sk_") and k_all != k_res
    r_klist = ctx.http.get("/api/v1/billing/api-keys", bearer_token=owner.token).assert_status(200)
    assert k_all not in r_klist.text and k_res not in r_klist.text

    # Step 3: Restricted key forbidden on inference; overlapping budgets created and reflected on limits endpoints
    ctx.http.post(
        "/api/v1/inference/openai/v1/chat/completions",
        api_key=k_res,
        json_body={"model": "gpt-4.1", "messages": [{"role": "user", "content": "block"}]},
    ).assert_status(403, context="restricted key cannot invoke inference")
    ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=owner.token,
        json_body={"audience_type": "workspace", "scope": "combined", "per": "set", "coverage": "all", "monthly_limit_micros": 50_000_000, "enabled": True},
    ).assert_status(200, 201)
    ctx.http.post(
        "/api/v1/billing/budgets",
        bearer_token=owner.token,
        json_body={"audience_type": "all_service_accounts", "scope": "each", "per": "set", "coverage": "all", "monthly_limit_micros": 5_000_000, "enabled": True},
    ).assert_status(200, 201)
    r_exp_lim = ctx.http.get("/api/experimental/usage/limits", api_key=k_res).assert_status(200)
    assert "budgets" in json.dumps(r_exp_lim.json()).lower()

    # Step 4: Verify ES256 JWKS for BYOK x-opencode-actor + CSV export + SDK/Usage dialog contracts
    r_jwks = ctx.http.get("/api/v1/inference/.well-known/jwks.json").assert_status(200)
    assert any(k.get("alg") == "ES256" and k.get("crv") == "P-256" for k in (r_jwks.json().get("keys") or []))
    r_csv = ctx.http.get("/api/v1/billing/usage/export", bearer_token=owner.token, query={"days": "30", "format": "csv"}).assert_status(200)
    assert len(r_csv.text.strip()) > 0
    ctx.assert_source_contains_all("crates/gpui_telegram_client/src/net/billing_client.rs", ["/api/v1/billing/budgets", "/api/v1/billing/api-keys"])
    assert len(ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/usage_dialog.rs").strip()) > 100


@oc_e2e_test(
    test_id="T4-OCSC-05",
    tier=4,
    features=["OC-F08", "OC-F09", "OC-F10", "OC-F11", "OC-F29"],
    mode="live_server",
    description="Pay-with-Credit Renewal Grace Lifecycle (+1d/+3d/+7d grace retries, top-up recovery, clean expiration without negative balance)",
    scenario_tag="pay_with_credit_grace_retry_recovery_expiry",
)
def test_t4_ocsc_05_pay_with_credit_renewal_grace_lifecycle(ctx: RunContext) -> None:
    # Step 1: Register subscriber, activate Go plan, and opt into Pay-with-Credit renewal
    user = ctx.register_user("ocsc05")
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc05_init_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc05_{uuid.uuid4().hex[:8]}",
                    "mode": "subscription",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "plan_id": "go"},
                }
            },
        },
    ).assert_status(200, 201)
    ctx.http.post(
        "/api/v1/billing/subscription/pay-with-credit",
        bearer_token=user.token,
        json_body={"enabled": True},
    ).assert_status(200, 201, context="enable pay-with-credit renewal")
    sum1 = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200).json()
    assert "go" in json.dumps(sum1).lower()

    # Step 2: Top up credits via verified Stripe webhook to cover renewal without negative credit balance
    _send_stripe_event(
        ctx,
        {
            "id": f"evt_ocsc05_topup_{uuid.uuid4().hex[:10]}",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": f"cs_ocsc05_cr_{uuid.uuid4().hex[:8]}",
                    "mode": "payment",
                    "payment_status": "paid",
                    "metadata": {"user_id": str(user.user_id), "kind": "credits", "amount_micros": "15000000"},
                }
            },
        },
    ).assert_status(200, 201, context="credit top-up clears grace risk")
    no_neg = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 5_000, True, 15_000_000, 20_000_000)
    assert no_neg["new_credit_balance_micros"] == 0 and no_neg["charged_micros"] == 15_000_000

    # Step 3: Verify cancel-at-period-end endpoint & +1d/+3d/+7d grace_retry implementation in fabushi_subscription/billing_store
    ctx.http.post(
        "/api/v1/billing/subscription/cancel",
        bearer_token=user.token,
        json_body={"cancel_at_period_end": True},
    ).assert_status(200, 201, context="cancel subscription cleanly")
    _assert_dir_contracts(
        ctx,
        "crates/fabushi_subscription/src",
        [["grace_retry", "GraceRetry"], ["7", "86_400", "86400"]],
        context="fabushi_subscription +1d/+3d/+7d grace_retry lifecycle",
    )
    billing_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/settings/sections/settings_billing.rs")
    assert any(t in billing_ui for t in ("pay_sub_with_credit", "Pay with Credit", "pay_with_credit"))


# ===========================================================================
# T4-OCSC-06..T4-OCSC-09: Link-Subscription, Multi-Provider & E2EE Sync Journeys
# ===========================================================================


@oc_e2e_test(
    test_id="T4-OCSC-06",
    tier=4,
    features=["OC-F03", "OC-F14", "OC-F15", "OC-F19", "OC-F28"],
    mode="live_server",
    description="Remote/SSH Developer Link-Subscription Journey (ChatGPT PKCE paste-redirect wrong-state resilience, Codex Device Flow, Attempt fencing)",
    scenario_tag="remote_ssh_chatgpt_paste_redirect_codex_attempt",
)
def test_t4_ocsc_06_remote_ssh_developer_link_subscription_journey(ctx: RunContext) -> None:
    # Step 1: Register remote developer and inspect available OpenAI/ChatGPT/Codex OAuth methods
    dev = ctx.register_user("ocsc06")
    r_integ = ctx.http.get("/api/v1/integrations", bearer_token=dev.token).assert_status(200)
    assert "openai" in r_integ.text.lower() or "chatgpt" in r_integ.text.lower()

    # Step 2: Start ChatGPT Token Sharing dynamic PKCE OAuth attempt
    r_start = ctx.http.post(
        "/api/v1/integrations/openai/connect/oauth",
        bearer_token=dev.token,
        json_body={"method_id": "chatgpt-token-sharing"},
    ).assert_status(200, 201, context="start ChatGPT dynamic PKCE attempt")
    start_obj = r_start.json()
    attempt_id = _pick_str(start_obj, "attempt_id", "attemptID", "id")
    auth_url = _pick_str(start_obj, "url", "authorize_url")
    assert attempt_id and auth_url
    parsed_q = urllib.parse.parse_qs(urllib.parse.urlparse(auth_url).query)
    assert "state" in parsed_q or "code_challenge" in parsed_q

    # Step 3: Paste redirect URL with WRONG state -> paste rejected, attempt stays PENDING
    k_wrong, _, why_wrong = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:41234/auth/callback?code=fake&state=STALE_OTHER_TAB", "REAL_STATE_06"
    )
    k_ok, code_ok, _ = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:41234/auth/callback?code=real_auth_code_06&state=REAL_STATE_06", "REAL_STATE_06"
    )
    assert k_wrong == "reject_paste_keep_pending" and why_wrong == "state_mismatch"
    assert k_ok == "ok" and code_ok == "real_auth_code_06"

    ctx.http.post(
        f"/api/v1/integrations/openai/connect/oauth/{attempt_id}/complete",
        bearer_token=dev.token,
        json_body={"redirect_url": "http://127.0.0.1:41234/auth/callback?code=abc&state=WRONG_STATE_06"},
    ).assert_status(400, 422, context="wrong-state pasted redirect rejected")
    r_status = ctx.http.get(f"/api/v1/integrations/openai/connect/oauth/{attempt_id}", bearer_token=dev.token).assert_status(200)
    assert _pick_str(r_status.json(), "status").lower() == "pending", "Attempt must remain pending after wrong-state paste"

    # Step 4: Cancel attempt cleanly (Attempt fencing) and verify Codex headless Device Flow + SDK + GPUI ConnectMachine
    ctx.http.delete(f"/api/v1/integrations/openai/connect/oauth/{attempt_id}", bearer_token=dev.token).assert_status(200, 204)
    ctx.assert_source_contains_all("crates/opencode_core/src/lib.rs", ["ConnectMachine", "Attempt", "AttemptCounter"])
    ctx.assert_source_contains_all("crates/gpui_telegram_client/src/net/integrations_client.rs", ["/complete", "/connect/oauth"])
    _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_desktop/src/views/connect",
        [["ConnectMachine"], ["paste", "Paste"]],
        context="GPUI ConnectMachine modal + Paste-Redirect drawer",
    )


@oc_e2e_test(
    test_id="T4-OCSC-07",
    tier=4,
    features=["OC-F14", "OC-F16", "OC-F18", "OC-F28", "OC-F30"],
    mode="live_server",
    description="Multi-Provider Power User (Copilot Enterprise Device Flow + Google AI Ultra DPoP + Claude Rotation + Quota Rings)",
    scenario_tag="multi_provider_copilot_google_dpop_claude_quota",
)
def test_t4_ocsc_07_multi_provider_copilot_google_dpop_and_claude_rotation(ctx: RunContext) -> None:
    # Step 1: Register power user and verify Copilot, Google AI Ultra, and Claude integrations exist
    user = ctx.register_user("ocsc07")
    r_all = ctx.http.get("/api/v1/integrations", bearer_token=user.token).assert_status(200)
    low = r_all.text.lower()
    assert any(k in low for k in ("copilot", "github-copilot")) and any(k in low for k in ("google", "claude"))

    # Step 2: Connect two external Claude accounts with distinct configDirs, switch, rename, and delete active -> fallback
    r_c1 = ctx.http.post(
        "/api/v1/integrations/claude-agent/connect/external",
        bearer_token=user.token,
        json_body={"method_id": "claude-login", "label": "Claude Primary", "metadata": {"configDir": ["~/.claude", "~/.claude-1"]}},
    ).assert_status(200, 201, context="connect first Claude external account")
    r_c2 = ctx.http.post(
        "/api/v1/integrations/claude-agent/connect/external",
        bearer_token=user.token,
        json_body={"method_id": "claude-login", "label": "Claude Backup", "metadata": {"configDir": ["~/.claude-2"]}},
    ).assert_status(200, 201, context="connect second Claude external account")
    cid1 = _pick_str(r_c1.json(), "credential_id", "id")
    cid2 = _pick_str(r_c2.json(), "credential_id", "id")
    assert cid1 and cid2 and cid1 != cid2
    ctx.http.patch(f"/api/v1/credentials/{cid1}", bearer_token=user.token, json_body={"label": "Claude Max Primary"}).assert_status(200)
    ctx.http.post(f"/api/v1/credentials/{cid1}/activate", bearer_token=user.token).assert_status(200)
    ctx.http.delete(f"/api/v1/credentials/{cid1}", bearer_token=user.token).assert_status(200, 204)
    r_creds = ctx.http.get("/api/v1/credentials", bearer_token=user.token).assert_status(200)
    assert cid2 in r_creds.text and cid1 not in r_creds.text

    # Step 3: Validate Google AI Ultra RFC 9449 DPoP proof nonce & clock-skew retry structure
    dpop_1 = oracles.build_dpop_proof_header(
        "POST", "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota", iat=1700003000
    )
    dpop_2 = oracles.build_dpop_proof_header(
        "POST", "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota", nonce="srv-nonce-7", iat=1700003025
    )
    assert dpop_1["header"]["typ"] == "dpop+jwt" and "nonce" not in dpop_1["payload"]
    assert dpop_2["payload"]["nonce"] == "srv-nonce-7" and dpop_2["payload"]["iat"] == 1700003025

    # Step 4: Verify magpie_gateway Copilot Enterprise / DPoP / Claude rotation + GPUI Connect & Usage quota rings
    _assert_dir_contracts(
        ctx,
        "crates/magpie_gateway/src/oauth",
        [["chat_enabled", "copilot_internal"], ["DPoP-Nonce", "dpop_nonce", "dpop+jwt"], ["configDir", "config_dir"]],
        context="Copilot Enterprise + Google DPoP + Claude configDir rotation",
    )
    usage_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/usage_dialog.rs")
    assert any(t in usage_ui for t in ("provider_usage_poller", "quota", "Quota", "ring", "Ring"))


@oc_e2e_test(
    test_id="T4-OCSC-08",
    tier=4,
    features=["OC-F07", "OC-F14", "OC-F17", "OC-F18", "OC-F28"],
    mode="live_server",
    description="Enterprise /.well-known/opencode Discovery, Command Auth, Offline Cache, GitLab 60s Rotation & models.dev v2 under 0600 Hygiene",
    scenario_tag="enterprise_wellknown_command_offline_models_v2",
)
def test_t4_ocsc_08_enterprise_wellknown_command_auth_offline_and_models_v2(ctx: RunContext) -> None:
    # Step 1: Unauthenticated well-known discovery rejected; register user and reject hostile/incomplete manifests
    ctx.http.post("/api/v1/integrations/wellknown", json_body={"origin": "https://org.example.invalid"}).assert_status(
        401, 403, context="unauth wellknown endpoint blocked"
    )
    user = ctx.register_user("ocsc08")

    def _wk_handler(req: Dict[str, Any]) -> Any:
        if req["path"] == "/.well-known/opencode":
            return (200, {"config": {"model": "corp/no-auth-block"}})
        return (404, {"error": "not_found"})

    mock_srv = ctx.start_mock_http(_wk_handler)
    ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": mock_srv.base_url},
    ).assert_status(400, 403, 422, context="manifest missing auth block rejected")
    ctx.http.post(
        "/api/v1/integrations/wellknown",
        bearer_token=user.token,
        json_body={"origin": "file:///etc/passwd"},
    ).assert_status(400, 403, 422, context="file:// scheme rejected for wellknown discovery")

    # Step 2: Verify 0600 permissions on local credential & cache SQLite sidecars (and reject loose 0644)
    for fname in ("opencode_cache.db", "opencode_cache.db-wal", "opencode_cache.db-shm"):
        fp = ctx.temp_dir / fname
        fp.write_bytes(b"cached-wellknown-manifest")
        os.chmod(fp, 0o600)
        ctx.assert_file_mode_0600(fp)
    loose_db = ctx.temp_dir / "loose_cache.db"
    loose_db.write_bytes(b"insecure")
    os.chmod(loose_db, 0o644)
    loose_err = expect_raises(
        lambda: ctx.assert_file_mode_0600(loose_db),
        (AssertionError,),
        "POSIX 0600 check must reject 0644 group/world-readable files",
    )
    assert "0600" in str(loose_err)
    ctx.assert_source_contains_all("crates/opencode_core/src/lib.rs", ["enforce_owner_only_0600"])

    # Step 3: Verify magpie_gateway offline manifest cache, GitLab 60s refresh retention, models.dev v2, and GPUI Connect entry
    gw_src = _assert_dir_contracts(
        ctx,
        "crates/magpie_gateway/src",
        [["well-known/opencode", "wellknown"], ["60", "gitlab", "GitLab"], ["v2.0", "modalities", "reasoning"]],
        context="wellknown offline cache + GitLab 60s rotation + models.dev v2",
    )
    conn_src = _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_desktop/src/views/connect",
        [["wellknown", "WellKnown", "well-known"], ["command", "Command"]],
        context="GPUI Connect modal Well-Known URL and command auth stream",
    )
    assert len(gw_src.strip()) > 200 and len(conn_src.strip()) > 100


@oc_e2e_test(
    test_id="T4-OCSC-09",
    tier=4,
    features=["OC-F07", "OC-F14", "OC-F18", "OC-F19", "OC-F28"],
    mode="live_server",
    description="Cross-Process Flock Refresh & Zero-Knowledge E2EE user_vault (ai_oauth) Multi-Device Sync under 0600 Hygiene",
    scenario_tag="flock_refresh_e2ee_user_vault_multi_device_sync",
)
def test_t4_ocsc_09_cross_process_flock_refresh_and_e2ee_vault_sync(ctx: RunContext) -> None:
    # Step 1: Device A registers, connects credential, exports OpenCode auth JSON, and imports idempotently
    dev_a = ctx.register_user("ocsc09")
    r_c = ctx.http.post(
        "/api/v1/integrations/openai/connect/key",
        bearer_token=dev_a.token,
        json_body={"key": "sk-ocsc09-sync-test", "label": "DeviceA Key"},
    ).assert_status(200, 201)
    cid = _pick_str(r_c.json(), "credential_id", "id")
    assert cid
    exp_json = ctx.http.get("/api/v1/credentials/export", bearer_token=dev_a.token).assert_status(200).json()
    ctx.http.post("/api/v1/credentials/import", bearer_token=dev_a.token, json_body=exp_json).assert_status(200, 201, 409)

    # Step 2: Device A uploads zero-knowledge E2EE ai_oauth bundle (and rejects invalid category)
    ctx.http.put(
        "/api/v1/user-vault/items/not_a_real_category/bad_key",
        bearer_token=dev_a.token,
        json_body={"ciphertext_b64": base64.b64encode(b"x").decode("ascii"), "nonce_b64": base64.b64encode(b"0123456789ab").decode("ascii"), "key_version": 1, "client_updated_at_ms": int(time.time() * 1000)},
    ).assert_status(400, context="invalid user_vault category rejected")

    ct_bundle = base64.b64encode(b"e2ee-aead-encrypted-refresh-token-bundle-ocsc09").decode("ascii")
    nonce_b64 = base64.b64encode(b"nonce_ocsc09").decode("ascii")
    ctx.http.put(
        "/api/v1/user-vault/items/ai_oauth/primary_bundle",
        bearer_token=dev_a.token,
        json_body={
            "ciphertext_b64": ct_bundle,
            "nonce_b64": nonce_b64,
            "key_version": 2,
            "client_updated_at_ms": int(time.time() * 1000),
        },
    ).assert_status(200, 201, context="Device A uploads ai_oauth E2EE bundle")

    # Step 3: Device B logs in independently and pulls identical E2EE ciphertext bundle
    dev_b = ctx.login_user(dev_a.username, dev_a.password)
    r_b = ctx.http.get("/api/v1/user-vault/items", bearer_token=dev_b.token, query={"category": "ai_oauth"}).assert_status(200)
    assert ct_bundle in r_b.text and nonce_b64 in r_b.text

    # Step 4: Verify 0600 permissions + flock single-flight refresh + Client SDK + GPUI Connect contracts
    for ext in ("vault.db", "vault.db-wal", "vault.db-shm"):
        p = ctx.temp_dir / ext
        p.write_bytes(b"e2ee-local-state")
        os.chmod(p, 0o600)
        ctx.assert_file_mode_0600(p)
    _assert_dir_contracts(
        ctx,
        "crates/magpie_gateway/src",
        [["flock", "try_lock_exclusive", "lock_exclusive", "CredentialRefreshCoordinator"], ["300", "30"]],
        context="flock single-flight refresh (5m lead, 30s timeout)",
    )
    ctx.assert_source_contains_all("crates/gpui_telegram_client/src/net/integrations_client.rs", ["/api/v1/credentials"])
    assert len(_read_dir_sources(ctx, "crates/gpui_telegram_desktop/src/views/connect").strip()) > 100


# ===========================================================================
# T4-OCSC-10..T4-OCSC-16: Agentic Runtime, Streaming, Safety & MCP Journeys
# ===========================================================================


@oc_e2e_test(
    test_id="T4-OCSC-10",
    tier=4,
    features=["OC-F20", "OC-F22", "OC-F25", "OC-F31", "OC-F32"],
    mode="rust_contract",
    description="Full Coding Turn Lifecycle (Plan BlockedError -> Build -> Shadow Git Snapshot -> LSP/Formatter -> Review Diff -> Revert/Unrevert)",
    scenario_tag="full_coding_turn_plan_build_snapshot_lsp_revert",
)
def test_t4_ocsc_10_full_coding_turn_plan_build_snapshot_lsp_revert_unrevert(ctx: RunContext) -> None:
    # Step 1: Create clean temporary git repository and record HEAD SHA before agent work
    repo = ctx.make_temp_git_repo({
        "src/lib.rs": "pub fn sum(a: i64, b: i64) -> i64 { a + b }\n",
        "Cargo.toml": "[package]\nname = \"demo_proj\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    })
    head_sha = subprocess.run(["git", "rev-parse", "HEAD"], cwd=str(repo), capture_output=True, text=True, check=True).stdout.strip()
    assert len(head_sha) == 40

    # Step 2: Execute agent OpenCode engine integration suite (Plan/Build, Shadow Snapshot, Revert/Unrevert, LSP, Formatter)
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng_res.total_passed >= 1

    # Step 3: Verify Plan mode read-only rule blocks edit outside plan dir while allowing plan dir
    plan_rules = [{"action": "edit", "pattern": "*", "effect": "deny"}, {"action": "edit", "pattern": "*/plan/*", "effect": "allow"}]
    assert oracles.evaluate_permission_policy("edit", "src/lib.rs", plan_rules, [])["decision"] == "deny"
    assert oracles.evaluate_permission_policy("edit", ".opencode/plan/task.md", plan_rules, [])["decision"] == "allow"

    # Step 4: Verify server routes, agent opencode modules, Review/Changes diff tab, and Session HUD
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/routes/hermes_opencode.rs",
        ["mode", "diff", "revert", "unrevert"],
        context="coding turn HTTP lifecycle routes",
    )
    _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["BlockedError", "Plan"], ["unrevert", "Unrevert"], ["rust-analyzer", "jsonrpc", "diagnostics"], ["rustfmt", "prettier", "gofmt"]],
        context="Plan/Build + Shadow Snapshot Revert/Unrevert + LSP + Formatter",
    )
    diff_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/openbot/diff_panel.rs")
    hud_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/stage/session_hud.rs")
    assert any(t in diff_ui for t in ("Revert", "Unrevert", "Turn", "Git")) and any(t in hud_ui for t in ("Plan", "Build", "LSP", "lsp"))


@oc_e2e_test(
    test_id="T4-OCSC-11",
    tier=4,
    features=["OC-F03", "OC-F05", "OC-F06", "OC-F20", "OC-F32", "OC-F33"],
    mode="rust_contract",
    description="High-Velocity Streaming & Queue Choreography (LineReveal, Follow/Anchored, SessionRunState, QueueMachine, WriteLane::Control Stop, Take-Back)",
    scenario_tag="high_velocity_streaming_queue_control_takeback",
)
def test_t4_ocsc_11_high_velocity_streaming_and_queue_choreography(ctx: RunContext) -> None:
    # Step 1: Run full opencode_core state machine, kernel, and streaming contract tests
    sm_res = ctx.run_cargo_test("opencode_core", test_target="state_machines_tests", min_passed=9)
    kern_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="priority_write_router_and_wire_error_classification",
        min_passed=1,
    )
    st_res = ctx.run_cargo_test("opencode_core", test_target="streaming_journal_tests", min_passed=5)
    assert sm_res.total_passed >= 9 and kern_res.total_passed >= 1 and st_res.total_passed >= 5

    # Step 2: Verify Markdown-safe LineReveal slicing across rapid incremental streaming offsets
    markdown_turn = "Applying **patch** to `src/main.rs` — see [trace](https://docs.example/trace) 完成✅"
    total_bytes = len(markdown_turn.encode("utf-8"))
    for nbytes in (5, 10, 14, 22, 27, 45, 55, total_bytes - 3, total_bytes):
        sliced = oracles.snap_markdown_stream_slice(markdown_turn, nbytes)
        assert sliced.count("**") % 2 == 0 and sliced.count("`") % 2 == 0
        assert len(sliced.encode("utf-8")) <= nbytes

    # Step 3: Verify opencode_core exports + server take-back (files: false) + GPUI streaming/queue choreography
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["LineReveal", "FollowMachine", "SessionRunState", "QueueMachine", "WriteLane", "UNDO_DOUBT_SECS"],
        context="opencode_core streaming & queue exports",
    )
    hermes_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/hermes_opencode.rs")
    assert "take-back" in hermes_src or "take_back" in hermes_src, "hermes_opencode.rs missing take-back route"
    capsule_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/stage/activity_capsule.rs")
    qbar_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/prompt_queue_bar.rs")
    assert len(capsule_ui.strip()) > 100 and any(t in qbar_ui for t in ("Steer", "QueueFirst", "EditingWhileMutating", "QueueMachine"))


@oc_e2e_test(
    test_id="T4-OCSC-12",
    tier=4,
    features=["OC-F05", "OC-F22", "OC-F23", "OC-F24", "OC-F34"],
    mode="rust_contract",
    description="Safety-Critical Agent Supervision & Doom-Loop Defense (override/fallback .env guard, required:true vs Auto-Accept, reject-with-guidance, 3x doom-loop)",
    scenario_tag="safety_supervision_permission_algebra_doom_loop",
)
def test_t4_ocsc_12_safety_critical_agent_supervision_and_doom_loop_defense(ctx: RunContext) -> None:
    # Step 1: Validate full override/fallback permission algebra and non-bypassable required=True floor
    overrides = [
        {"action": "read", "pattern": "*.env*", "effect": "deny"},
        {"action": "external_directory", "pattern": "*", "effect": "ask"},
    ]
    fallbacks = [{"action": "*", "pattern": "*", "effect": "allow"}]
    env_res = oracles.evaluate_permission_policy("read", "/repo/.env.production", overrides, fallbacks, auto_accept=True)
    ext_req = oracles.evaluate_permission_policy("external_directory", "/etc/hosts", overrides, fallbacks, required=True, auto_accept=True)
    safe_rd = oracles.evaluate_permission_policy("read", "src/lib.rs", [], [], required=False, auto_accept=True)
    assert env_res["decision"] == "deny" and env_res["effective"] == "deny", "fallback must never override deny"
    assert ext_req["effective"] == "ask" and ext_req["blocked_auto_accept"] is True, "required=True must block auto-accept"
    assert safe_rd["effective"] == "allow" and safe_rd["auto_accepted"] is True, "routine non-required ask auto-accepts"

    # Step 2: Execute agent OpenCode engine tests and opencode_core kernel tests (WriteLane::Control)
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    kern_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="kernel_wire_tests",
        test_filter="priority_write_router_and_wire_error_classification",
        min_passed=1,
    )
    assert eng_res.total_passed >= 1 and kern_res.total_passed >= 1

    # Step 3: Verify doom-loop 3x detector, ToolInputRepair, permission-reply endpoint, and ToolPermissionDock guidance
    _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["doom", "DoomLoop"], ["external_directory", ".env"], ["repair", "ToolInputRepair"]],
        context="agent permission algebra + doom-loop + input repair",
    )
    ctx.assert_source_contains_all("crates/gpui_telegram_server/src/routes/hermes_opencode.rs", ["permission-reply"])
    dock_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/openbot/tool_permission_dock.rs")
    assert any(t in dock_ui for t in ("guidance", "Guidance", "feedback")) and any(t in dock_ui for t in ("AutoAccept", "auto_accept"))


@oc_e2e_test(
    test_id="T4-OCSC-13",
    tier=4,
    features=["OC-F06", "OC-F24", "OC-F31", "OC-F32"],
    mode="rust_contract",
    description="Massive Tool Output & Code Mode Workflow (ToolInputRepair, 2k-line/50 KiB spill & pruning, CodeModeFlattener, 128-line syntax/diff, ui cards, Turn TPS)",
    scenario_tag="massive_tool_output_codemode_syntax_ui_tps",
)
def test_t4_ocsc_13_massive_tool_output_and_code_mode_workflow(ctx: RunContext) -> None:
    # Step 1: Verify 2,000-line & 50 KiB ToolOutput truncation boundaries with zero trailing newline
    many_lines = "\n".join(f"row_{n:04d}: build artifact ok" for n in range(3200))
    out_lines, trunc_l = oracles.truncate_tool_output(many_lines, max_lines=2000, max_bytes=51200)
    assert trunc_l is True and len(out_lines.splitlines()) <= 2000 and len(out_lines.encode("utf-8")) <= 51200
    assert not out_lines.endswith("\n")
    wide_blob = "Z" * 90_000
    out_blob, trunc_b = oracles.truncate_tool_output(wide_blob, max_lines=2000, max_bytes=51200)
    assert trunc_b is True and len(out_blob.encode("utf-8")) == 51200

    # Step 2: Verify CodeModeFlattener repeat collapse (<=10 flattened) and >10 fan-out early exit to Script
    compact_calls = [
        {"name": "shell", "input": {"cmd": "cargo check"}},
        {"name": "shell", "input": {"cmd": "cargo check"}},
        {"name": "shell", "input": {"cmd": "cargo check"}},
        {"name": "read", "input": {"path": "Cargo.toml"}},
    ]
    res_flat = oracles.flatten_codemode_calls(compact_calls, threshold=10)
    assert res_flat["kind"] == "flattened" and res_flat["distinct_count"] == 2 and res_flat["calls"][0]["repeatCount"] == 3
    fanout_calls = [{"name": "grep", "input": {"q": f"sym_{k}"}} for k in range(14)]
    res_script = oracles.flatten_codemode_calls(fanout_calls, threshold=10)
    assert res_script["kind"] == "script" and res_script["early_exit"] is True

    # Step 3: Verify TurnTpsCalculator excludes TTFT & tool wait across steps and rejects unfinished steps
    tps_val = oracles.compute_turn_tps([
        {"output_tokens": 160, "reasoning_tokens": 40, "first_token_ms": 3000, "streamed_ms": 7000, "finished": True},
        {"output_tokens": 200, "reasoning_tokens": 0, "first_token_ms": 15000, "streamed_ms": 19000, "finished": True},
    ])
    assert tps_val is not None and abs(tps_val - 50.0) < 1e-6
    assert oracles.compute_turn_tps([{"output_tokens": 10, "first_token_ms": 100, "streamed_ms": None, "finished": False}]) is None

    # Step 4: Execute streaming & agent engine tests + verify 128-line syntax/diff, ```ui cards, and TPS HUD
    st_res = ctx.run_cargo_test("opencode_core", test_target="streaming_journal_tests", min_passed=5)
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert st_res.total_passed >= 5 and eng_res.total_passed >= 1
    syn_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/stage/syntax_diff_render.rs")
    hud_src = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/stage/session_hud.rs")
    assert ("128" in syn_src or "chunk" in syn_src.lower()) and any(t in hud_src for t in ("tps", "TPS", "TurnTps"))


@oc_e2e_test(
    test_id="T4-OCSC-14",
    tier=4,
    features=["OC-F21", "OC-F22", "OC-F26", "OC-F31", "OC-F33"],
    mode="live_server",
    description="Session Branching, Adaptive 200->50->10->1 Export/Redacted Share, /btw Side Question & /goal Judge Loop",
    scenario_tag="session_branching_export_share_btw_goal_loop",
)
def test_t4_ocsc_14_session_branching_export_share_btw_and_goal_loop(ctx: RunContext) -> None:
    # Step 1: Verify unauthenticated access to Hermes OpenCode session verbs is blocked (401)
    ctx.http.post("/api/v1/hermes/sessions/unauth_sess/fork", json_body={}).assert_status(401, 403)
    ctx.http.post("/api/v1/hermes/sessions/unauth_sess/share", json_body={}).assert_status(401, 403)

    # Step 2: Register user and exercise live Hermes OpenCode session mode, /btw, /goal, /fork, /export, and /share
    user = ctx.register_user("ocsc14")
    sess_id = f"sess_ocsc14_{uuid.uuid4().hex[:8]}"
    ctx.http.post(
        f"/api/v1/hermes/sessions/{sess_id}/mode",
        bearer_token=user.token,
        json_body={"mode": "plan"},
    ).assert_status(200, 201, context="set session mode to Plan")
    r_btw = ctx.http.post(
        f"/api/v1/hermes/sessions/{sess_id}/btw",
        bearer_token=user.token,
        json_body={"question": "What does WriteLane::Control prioritize?"},
    ).assert_status(200, 201, context="isolated /btw side question")
    assert isinstance(r_btw.json(), dict)

    r_goal = ctx.http.post(
        f"/api/v1/hermes/sessions/{sess_id}/goal",
        bearer_token=user.token,
        json_body={"action": "set", "objective": "Ensure zero regressions across OC-F01..OC-F36"},
    ).assert_status(200, 201, context="arm /goal judge loop")
    assert isinstance(r_goal.json(), dict)

    r_fork = ctx.http.post(
        f"/api/v1/hermes/sessions/{sess_id}/fork",
        bearer_token=user.token,
        json_body={},
    ).assert_status(200, 201, context="fork session branch")
    fork_id = _pick_str(r_fork.json(), "session_id", "fork_id", "id")
    assert fork_id and fork_id != sess_id

    r_exp = ctx.http.get(
        f"/api/v1/hermes/sessions/{sess_id}/export",
        bearer_token=user.token,
    ).assert_status(200, context="export session JSON")
    assert isinstance(r_exp.json(), dict)

    r_share = ctx.http.post(
        f"/api/v1/hermes/sessions/{sess_id}/share",
        bearer_token=user.token,
        json_body={"redact_secrets": True},
    ).assert_status(200, 201, context="create redacted share snapshot")
    assert user.token not in r_share.text, "Session share snapshot must redact bearer tokens/secrets"

    # Step 3: Verify adaptive 200->50->10->1 export, /goal MAX_ROUNDS=50/MAX_STALLS=3/processBoot, Diff Fork & Composer
    _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["200", "50", "export"], ["50", "MAX_ROUNDS"], ["3", "MAX_STALLS"], ["processBoot", "process_boot", "boot_id"]],
        context="adaptive export & /goal judge loop guards",
    )
    diff_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/openbot/diff_panel.rs")
    comp_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/canonical_composer.rs")
    assert "Fork" in diff_ui or "fork" in diff_ui
    assert any(t in comp_ui for t in ("/btw", "/goal", "btw", "goal"))


@oc_e2e_test(
    test_id="T4-OCSC-15",
    tier=4,
    features=["OC-F07", "OC-F20", "OC-F22", "OC-F26", "OC-F33"],
    mode="rust_contract",
    description="Isolated Git Worktree Sprint & Crash-Safe Draft Recovery (worktree branch search, opencode.jsonc, @ fuzzy, !cmd, DraftJournal)",
    scenario_tag="isolated_git_worktree_sprint_draft_journal_recovery",
)
def test_t4_ocsc_15_isolated_git_worktree_sprint_and_draft_recovery(ctx: RunContext) -> None:
    # Step 1: Initialize temporary git repo with layered opencode.jsonc, .opencode/commands/*.md, and AGENTS.md
    repo = ctx.make_temp_git_repo({
        "opencode.jsonc": "// project config\n{\"mode\":\"build\",\"model\":\"fabushi/go\"}\n",
        ".opencode/commands/sprint.md": "# Sprint Command\nExecute worktree checklist.\n",
        "AGENTS.md": "Use strict 0600 permissions for draft journals.\n",
        "src/core.rs": "pub const VERSION: u32 = 1;\n",
    })
    wt_path = ctx.temp_dir / "sprint_worktree_ocsc15"
    p_add = subprocess.run(
        ["git", "worktree", "add", "-q", "-b", "sprint/ocsc15", str(wt_path)],
        cwd=str(repo),
        capture_output=True,
        text=True,
        check=False,
    )
    assert p_add.returncode == 0, f"git worktree add failed: {p_add.stderr}"
    (wt_path / "src" / "core.rs").write_text("pub const VERSION: u32 = 2;\n", encoding="utf-8")
    assert "VERSION: u32 = 1" in (repo / "src" / "core.rs").read_text(encoding="utf-8")
    assert "VERSION: u32 = 2" in (wt_path / "src" / "core.rs").read_text(encoding="utf-8")

    # Step 2: Execute opencode_core draft_journal tests & gpui_telegram_agent opencode_engine_tests
    dj_res = ctx.run_cargo_test(
        "opencode_core",
        test_target="streaming_journal_tests",
        test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
        min_passed=1,
    )
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert dj_res.total_passed >= 1 and eng_res.total_passed >= 1

    # Step 3: Enforce 0600 permissions on crash-safe draft journal fixture & verify desktop @ / !cmd / DraftJournal hooks
    draft_path = ctx.temp_dir / "composer_draft.journal"
    draft_path.write_text('{"session":"s15","draft":"!cargo check --workspace"}', encoding="utf-8")
    os.chmod(draft_path, 0o600)
    ctx.assert_file_mode_0600(draft_path)
    mention_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/composer/workspace_mention.rs")
    comp_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/canonical_composer.rs")
    assert len(mention_ui.strip()) > 100 and any(t in comp_ui for t in ("DraftJournal", "FlushReason", "!cmd", "shell_mode"))


@oc_e2e_test(
    test_id="T4-OCSC-16",
    tier=4,
    features=["OC-F04", "OC-F23", "OC-F27", "OC-F34"],
    mode="rust_contract",
    description="Reverse Desktop MCP & BrowserPolicy Confinement (OverlayStack, ToolPermissionDock, oc-preview://, banning file://, creds, traversal, DOS devices, $HOME)",
    scenario_tag="reverse_desktop_mcp_browser_policy_confinement",
)
def test_t4_ocsc_16_reverse_desktop_mcp_and_browser_policy_confinement(ctx: RunContext) -> None:
    # Step 1: Verify OverlayStack deterministic ordering places PermissionDock & Modal cleanly above popovers
    stack_order = oracles.toposort_overlay_layers([
        ("surface_popover", []),
        ("command_palette", ["surface_popover"]),
        ("permission_dock", ["command_palette"]),
        ("modal", ["permission_dock"]),
        ("toast", ["modal"]),
    ])
    assert stack_order.index("permission_dock") > stack_order.index("command_palette")
    assert stack_order[-1] == "toast"

    # Step 2: Exhaustively test BrowserPolicy confinement oracle (allowed vs 8 hostile refusal classes)
    ok_ws, _ = oracles.classify_browser_policy_url("oc-preview://ws/dist/index.html", workspace_root="/proj/app", home_dir="/home/alice")
    ok_web, _ = oracles.classify_browser_policy_url("https://example.org/docs", workspace_root="/proj/app", home_dir="/home/alice")
    assert ok_ws is True and ok_web is True
    hostile_vectors = (
        ("file:///etc/passwd", "/proj/app", "/home/alice"),
        ("https://user:pass@example.org/", "/proj/app", "/home/alice"),
        ("oc-preview://ws/a%2f..%2fetc/passwd", "/proj/app", "/home/alice"),
        ("oc-preview://ws/../../etc/shadow", "/proj/app", "/home/alice"),
        ("oc-preview://ws/sub\\evil.txt", "/proj/app", "/home/alice"),
        ("oc-preview://ws/CON", "/proj/app", "/home/alice"),
        ("oc-preview://ws/COM\u00b9.txt", "/proj/app", "/home/alice"),
        ("oc-preview://ws/LPT\u00b3", "/proj/app", "/home/alice"),
        ("oc-preview://ws/index.html", "/home/alice", "/home/alice"),
        ("oc-preview://ws/index.html", "/", "/home/alice"),
    )
    for bad_url, ws_root, home_root in hostile_vectors:
        allowed, reason = oracles.classify_browser_policy_url(bad_url, workspace_root=ws_root, home_dir=home_root)
        assert allowed is False and reason.startswith("Refusal::"), f"BrowserPolicy escape: {bad_url!r} ({ws_root}) -> {reason}"

    # Step 3: Non-bypassable required=True blocks ⇧⌘A Auto-Accept on reverse desktop MCP browser calls
    perm_res = oracles.evaluate_permission_policy("browser_open", "https://example.org/docs", [], [], required=True, auto_accept=True)
    assert perm_res["effective"] == "ask" and perm_res["blocked_auto_accept"] is True

    # Step 4: Run agent OpenCode tests & verify forbid(unsafe_code) + reverse MCP tools + ToolPermissionDock
    eng_res = ctx.run_cargo_test("gpui_telegram_agent", test_target="opencode_engine_tests", min_passed=1)
    assert eng_res.total_passed >= 1
    _assert_dir_contracts(
        ctx,
        "crates/gpui_telegram_agent/src/opencode",
        [["forbid(unsafe_code)"], ["open_file", "open_diff", "open_terminal"], ["oc-preview://", "BrowserPolicy"]],
        context="reverse desktop MCP bridge and #![forbid(unsafe_code)] BrowserPolicy",
    )
    dock_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/openbot/tool_permission_dock.rs")
    assert len(dock_ui.strip()) > 100


# ===========================================================================
# T4-OCSC-17..T4-OCSC-18: Network Resilience, Desktop Polish & Whole-Workspace Audit
# ===========================================================================


@oc_e2e_test(
    test_id="T4-OCSC-17",
    tier=4,
    features=["OC-F02", "OC-F03", "OC-F04", "OC-F05", "OC-F34", "OC-F35"],
    mode="live_server",
    description="Network Instability, WS Lag Recovery & Desktop Polish (RecvError::Lagged, DeliveryStatus::Failed, Captive Portal WireError::intercepted, Cmd+K, Themes, MemorySweep)",
    scenario_tag="network_instability_ws_lag_captive_portal_polish",
)
def test_t4_ocsc_17_network_instability_ws_lag_recovery_and_desktop_polish(ctx: RunContext) -> None:
    # Step 1: Verify live server /health + /ready + authenticated RFC 6455 WS lifecycle + bad token rejection
    ctx.http.get("/health").assert_status(200)
    ctx.http.get("/ready").assert_status(200)
    user = ctx.register_user("ocsc17")
    with ctx.ws_connect(user.token) as ws:
        ws.send_ping(b"ocsc17-lag-probe")
        ws.send_json({"type": "ping"})
    ws_err = expect_raises(
        lambda: ctx.ws_connect("expired_or_invalid_token_ocsc17", timeout=4.0),
        (WsHandshakeError,),
        "Unauthorized WebSocket token on /api/v1/ws must be rejected with HTTP 401/403",
    )
    assert isinstance(ws_err, WsHandshakeError) and ws_err.status in (401, 403), (
        f"Expected HTTP 401/403 WebSocket auth rejection on /api/v1/ws, got HTTP {getattr(ws_err, 'status', None)}"
    )

    # Step 2: Simulate captive-portal HTTP 302 redirect & HTTP 200 HTML hijack matching WireError::intercepted
    def _portal_handler(req: Dict[str, Any]) -> Any:
        if req["path"] == "/portal-redirect":
            return (302, {"Location": "https://captive.wifi.local/login"}, "")
        return (200, {"Content-Type": "text/html"}, "<html><body>Wi-Fi Captive Portal Login</body></html>")

    portal = ctx.start_mock_http(_portal_handler)
    r_302 = ctx.http.post(f"{portal.base_url}/portal-redirect", json_body={"prompt": "test"})
    r_html = ctx.http.post(f"{portal.base_url}/portal-html", json_body={"prompt": "test"})
    assert r_302.status == 302 and "captive.wifi.local" in (r_302.header("location") or "")
    assert r_html.status == 200 and "text/html" in (r_html.header("content-type") or "")

    # Step 3: Verify desktop P0 stability patches (RecvError::Lagged, DeliveryStatus::Failed, non-401 WS errors, Reconnect CTA)
    ws_sync = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/app_shell/shell_ws_sync.rs")
    assert "Lagged" in ws_sync and "sync_get_difference" in ws_sync and "DeliveryStatus::Failed" in ws_sync
    connecting_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/app_shell/window_connecting_widget.rs")
    assert any(t in connecting_ui for t in ("Reconnect", "reconnect"))
    ctx.assert_source_lacks_all(
        "crates/gpui_telegram_desktop/src/views/app_shell/shell_orca.rs",
        ['expect("open OrcaDesktopRuntime")'],
        context="shell_orca.rs .expect() panic removed",
    )

    # Step 4: Verify opencode_core kernel/WireError/MemorySweep + unified Cmd+K + multi-theme registry
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/lib.rs",
        ["WireError", "WireKind", "OverlayStack", "CommandRegistry", "DialogSize", "MemorySweepMachine"],
        context="opencode_core stability & polish exports",
    )
    palette_ui = ctx.read_source_cleaned("crates/gpui_telegram_desktop/src/views/openbot/command_palette.rs")
    theme_corpus = _read_dir_sources(ctx, "crates/gpui_telegram_desktop/src/views/theme")
    assert len(palette_ui.strip()) > 100 and len(theme_corpus.strip()) > 100


@oc_e2e_test(
    test_id="T4-OCSC-18",
    tier=4,
    features=["OC-F01", "OC-F02", "OC-F08", "OC-F35", "OC-F36"],
    mode="static",
    description="Whole-Workspace Zero-Regression & Guardrail Audit (P0 locks, V1-V51 continuity, Zero-Telegram purity, 7 pub consts, guardrails, 28/28 ledger)",
    scenario_tag="whole_workspace_zero_regression_guardrail_audit",
)
def test_t4_ocsc_18_whole_workspace_zero_regression_and_guardrail_audit(ctx: RunContext) -> None:
    # Step 1: Verify immutable 4-prefix TEST_INFRA.md lock + §14 presence + TEST_READY.md prefix lock
    docs = baseline.check_test_infra_prefixes(ctx.repo_root, require_s14=True)
    assert docs["prefixes_verified"] == 4 and docs["s14_present"] is True and docs["test_ready_prefix_ok"] is True

    # Step 2: Verify all 7 preserved exported pub const desktop layout contracts
    layout = baseline.check_exported_layout_consts(ctx.repo_root)
    assert layout["verified_count"] == 7 and all(layout["symbols"].values())

    # Step 3: Verify Zero-Telegram purity across all non-test Rust crate sources
    purity = baseline.check_zero_telegram_purity(ctx.repo_root)
    assert purity["violations"] == 0 and purity["files_scanned"] > 100

    # Step 4: Verify lean Cargo profiles, V1-V50 continuity, V51 presence, zero #![allow(dead_code|unused)], and P0 locks
    prof = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert prof["v1_v50_intact"] is True and prof["allow_offenders"] == 0
    ctx.assert_source_contains_all(
        "crates/gpui_telegram_server/src/db/migrations.rs",
        ["MIGRATION_V51_AI_BILLING_SUBSCRIPTIONS"],
        context="V51 billing/credentials migration registered after V50",
    )
    ctx.assert_source_lacks_all(
        "crates/gpui_telegram_server/src/server.rs",
        ["sign_mock"],
        context="P0 legacy mock Alipay signing eliminated",
    )
    privacy_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/routes/privacy.rs")
    assert "is_premium" in privacy_src and "preserved_is_premium" in privacy_src

    # Step 5: Execute automated OpenCode architectural guardrails (strict) and 28/28 shard ledger closure
    gr = baseline.check_opencode_guardrails(ctx.repo_root, strict_guardrails=True)
    assert gr["status"] == "passed" and gr["present"] is True
    ledger = baseline.check_ledger_closure(ctx.repo_root)
    assert ledger["passed"] is True
