"""Tier 1 isolated feature tests for OC-F28..OC-F36 (Desktop GPUI & Architectural Guardrails)."""

from __future__ import annotations

import re
import sys
from pathlib import Path
from typing import Dict, List, Sequence, Tuple

sys.dont_write_bytecode = True

from . import baseline, oracles
from .harness import RunContext
from .registry import oc_e2e_test

_DESKTOP_VIEWS = "crates/gpui_telegram_desktop/src/views"
_CONNECT_DIR = f"{_DESKTOP_VIEWS}/connect"
_SETTINGS_SECTIONS = f"{_DESKTOP_VIEWS}/settings/sections"
_STAGE_DIR = f"{_DESKTOP_VIEWS}/stage"
_OPENBOT_DIR = f"{_DESKTOP_VIEWS}/openbot"
_COMPOSER_DIR = f"{_DESKTOP_VIEWS}/composer"
_THEME_DIR = f"{_DESKTOP_VIEWS}/theme"
_APP_SHELL_DIR = f"{_DESKTOP_VIEWS}/app_shell"


def verify_cleaned_module_tree(ctx: RunContext, rel_path: str) -> Tuple[List[str], str]:
    """Read and clean all non-test Rust production sources under a file or directory."""
    target = ctx.repo_root / rel_path
    if target.is_file():
        return ([rel_path], ctx.read_source_cleaned(rel_path, strip_tests=True))
    if not target.is_dir():
        raise AssertionError(f"Required desktop Rust module path missing: {rel_path}")
    rel_files: List[str] = []
    chunks: List[str] = []
    for rs_path in sorted(target.rglob("*.rs")):
        rel_parts = set(rs_path.relative_to(target).parts)
        if rel_parts & {"tests", "target"}:
            continue
        rel_str = rs_path.relative_to(ctx.repo_root).as_posix()
        rel_files.append(rel_str)
        chunks.append(ctx.read_source_cleaned(rel_str, strip_tests=True))
    if not rel_files:
        raise AssertionError(f"Required desktop Rust module directory has no .rs files: {rel_path}")
    return (rel_files, "\n".join(chunks))


def verify_combined_sources(ctx: RunContext, rel_paths: Sequence[str], *, require_all: bool = False) -> Tuple[List[str], str]:
    """Combine cleaned production Rust source across one or more candidate files/directories."""
    found: List[str] = []
    chunks: List[str] = []
    for rel in rel_paths:
        target = ctx.repo_root / rel
        if not target.exists():
            if require_all:
                raise AssertionError(f"Required source path missing: {rel}")
            continue
        sub_files, sub_text = verify_cleaned_module_tree(ctx, rel)
        found.extend(sub_files)
        chunks.append(sub_text)
    if not found:
        raise AssertionError(f"None of required desktop source paths exist: {list(rel_paths)}")
    return (found, "\n".join(chunks))


def assert_patterns_present(
    source: str,
    patterns: Dict[str, str],
    *,
    label: str,
    flags: int = re.IGNORECASE,
) -> Dict[str, str]:
    """Assert every named requirement regex matches in cleaned production source."""
    matched: Dict[str, str] = {}
    missing: List[str] = []
    for concept, pattern in patterns.items():
        m = re.search(pattern, source, flags)
        if m is None:
            missing.append(concept)
        else:
            matched[concept] = m.group(0)
    if missing:
        raise AssertionError(f"{label} missing required production contract(s): {missing}")
    return matched


# ===========================================================================
# OC-F28: GPUI Unified Connect Provider Modal & Multi-Account Manager
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF28-01",
    tier=1,
    features=("OC-F28", "OC-F03"),
    mode="rust_contract",
    description="Verify ConnectMachine GPUI modal integration and Popular/All provider search catalog in views/connect/",
)
def test_t1_ocf28_01_connect_machine_and_provider_catalog(ctx: RunContext) -> None:
    files, src = verify_cleaned_module_tree(ctx, _CONNECT_DIR)
    assert len(files) >= 1
    assert_patterns_present(
        src,
        {
            "connect_machine": r"\bConnectMachine\b",
            "connect_state_or_event": r"\bConnect(?:State|Event|Effect)\b",
            "popular_and_all_tabs": r"popular[\s\S]{0,800}all|all[\s\S]{0,800}popular",
            "search_query": r"\b(?:search|filter|query)\w*\b",
            "fabushi_go": r"fabushi|opencode[-_ ]?go",
            "chatgpt_codex": r"chatgpt|codex",
            "claude_copilot": r"claude[\s\S]*copilot|copilot[\s\S]*claude",
            "google_ultra": r"google[-_ ]?ai[-_ ]?plan|google[-_ ]?ai[-_ ]?ultra|vertex",
            "extended_providers": r"openrouter|supergrok|grok|gitlab|bedrock|azure|ollama|lm[\s_-]?studio",
        },
        label="views/connect/ catalog & ConnectMachine",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="connect_machine_backdrop_guard_orphan_cancel_and_paste_error",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF28-02",
    tier=1,
    features=("OC-F28", "OC-F14"),
    mode="rust_contract",
    description="Verify views/connect/ 5-method picker (oauth/key/external/command/env), dynamic conditional forms, and views/mod.rs export",
)
def test_t1_ocf28_02_method_picker_and_conditional_forms(ctx: RunContext) -> None:
    _files, src = verify_cleaned_module_tree(ctx, _CONNECT_DIR)
    views_mod = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+connect\b", views_mod) is not None
    matched = assert_patterns_present(
        src,
        {
            "method_oauth": r"\boauth\b",
            "method_key": r"\b(?:api_?key|connect/key|method.*key|key)\b",
            "method_external": r"\bexternal\b",
            "method_command": r"\bcommand\b",
            "method_env": r"\benv\b",
            "dynamic_form_state": r"\b(?:ConnectState::Form|SubmitForm|form_fields|FormField|requires_form)\b",
            "conditional_when": r"\b(?:when|condition|visible_when|predicate|depends_on)\b",
        },
        label="views/connect/ method picker & conditional forms",
    )
    assert len(matched) == 7


@oc_e2e_test(
    test_id="T1-OCF28-03",
    tier=1,
    features=("OC-F28", "OC-F15"),
    mode="rust_contract",
    description="Verify Device Code copy box, browser OAuth launch, and auto-expanded Paste Redirect URL drawer in views/connect/",
)
def test_t1_ocf28_03_device_code_and_paste_redirect_drawer(ctx: RunContext) -> None:
    _files, src = verify_cleaned_module_tree(ctx, _CONNECT_DIR)
    assert_patterns_present(
        src,
        {
            "device_user_code": r"\buser_code\b|device[_ ]?code",
            "copy_code_action": r"copy|clipboard",
            "open_browser_action": r"OpenBrowserUrl|open_browser|open_url",
            "paste_redirect_drawer": r"SubmitPastedRedirect|paste_redirect|Paste\s+redirect",
            "remote_auto_expand": r"should_auto_expand_paste|is_remote|paste_supported",
        },
        label="views/connect/ Device Code & Paste Redirect drawer",
    )
    ok_kind, ok_code, ok_err = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/auth/callback?code=oc_code_99&state=st_good_28",
        "st_good_28",
    )
    assert ok_kind == "ok" and ok_code == "oc_code_99" and ok_err is None
    err_kind, err_code, err_msg = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/auth/callback?error=access_denied&state=st_good_28",
        "st_good_28",
    )
    assert err_kind == "provider_error" and err_code is None and err_msg is not None


@oc_e2e_test(
    test_id="T1-OCF28-04",
    tier=1,
    features=("OC-F28", "OC-F17"),
    mode="rust_contract",
    description="Verify Command output scroller, Well-Known URL (/.well-known/opencode), and magpie://import entry in views/connect/",
)
def test_t1_ocf28_04_command_scroller_wellknown_and_magpie_import(ctx: RunContext) -> None:
    _files, src = verify_cleaned_module_tree(ctx, _CONNECT_DIR)
    assert_patterns_present(
        src,
        {
            "command_stream_scroller": r"CommandStarted|command_status|command_output|stderr",
            "wellknown_entry": r"wellknown|well[-_ ]?known|\.well-known/opencode",
            "magpie_import_entry": r"magpie://import|import_link|import_url",
        },
        label="views/connect/ Command scroller, Well-Known & magpie://import",
    )
    assert len(src.splitlines()) >= 40
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="connect_command_orphan_and_refresh",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF28-05",
    tier=1,
    features=("OC-F28", "OC-F16"),
    mode="rust_contract",
    description="Verify Multi-Account Manager (switch/rename/revoke/+ Add) and native OAuth upgrade in provider_reauth.rs",
)
def test_t1_ocf28_05_multi_account_manager_and_native_reauth(ctx: RunContext) -> None:
    _files, connect_src = verify_cleaned_module_tree(ctx, _CONNECT_DIR)
    reauth_src = ctx.read_source_cleaned(f"{_APP_SHELL_DIR}/provider_reauth.rs", strip_tests=True)
    ai_providers_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_ai_providers.rs", strip_tests=True)
    assert_patterns_present(
        connect_src,
        {
            "switch_activate_account": r"\b(?:activate|switch_account|set_active|active_credential)\b",
            "rename_account": r"\b(?:rename|update_label|edit_label)\b",
            "revoke_remove_account": r"\b(?:revoke|remove_account|delete_credential|disconnect)\b",
            "add_account_cta": r"add[\s_]+account|\+\s*add",
        },
        label="views/connect/ Multi-Account Manager",
    )
    assert_patterns_present(
        reauth_src,
        {
            "native_oauth_flow": r"oauth|pkce|device[_ ]?code|device[_ ]?flow",
            "copilot_or_claude_native": r"copilot[\s\S]{0,1200}(?:device|oauth|integration)|claude[\s\S]{0,1200}(?:pkce|oauth|integration)",
        },
        label="provider_reauth.rs native OAuth support",
    )
    assert re.search(r"connect|ConnectModal|ConnectMachine|integrations", ai_providers_src, re.IGNORECASE) is not None


# ===========================================================================
# OC-F29: GPUI Live Subscription & Billing Center
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF29-01",
    tier=1,
    features=("OC-F29", "OC-F08"),
    mode="live_server",
    description="Verify live Fabushi Plan cards (Free/Go/Go Plus/Go Teams) backed by /api/v1/billing/plans and /api/v1/billing/summary",
)
def test_t1_ocf29_01_live_billing_plans_and_summary_center(ctx: RunContext) -> None:
    user = ctx.register_user(prefix="ocf29_plans")
    plans_resp = ctx.http.get("/api/v1/billing/plans", bearer_token=user.token).assert_status(200, context="GET /api/v1/billing/plans")
    plans_body = plans_resp.json()
    plans_blob = str(plans_body).lower()
    assert "go" in plans_blob and ("go_plus" in plans_blob or "go plus" in plans_blob)
    assert "free" in plans_blob and ("go_team" in plans_blob or "go teams" in plans_blob or "teams" in plans_blob)

    summary_resp = ctx.http.get("/api/v1/billing/summary", bearer_token=user.token).assert_status(200, context="GET /api/v1/billing/summary")
    summary_data = summary_resp.json()
    assert isinstance(summary_data, dict) and len(summary_data) >= 2

    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    assert_patterns_present(
        billing_src,
        {
            "plan_free": r"\bFree\b|\"free\"",
            "plan_go": r"\bGo\b|\"go\"",
            "plan_go_plus": r"Go\s+Plus|go_plus",
            "plan_go_teams": r"Go\s+Teams|go_team",
            "billing_api_wiring": r"/api/v1/billing|BillingSummary|BillingPlan|billing_summary|billing_plans",
        },
        label="settings_billing.rs live plan cards",
    )


@oc_e2e_test(
    test_id="T1-OCF29-02",
    tier=1,
    features=("OC-F29", "OC-F10"),
    mode="rust_contract",
    description="Verify Stripe/Alipay/WeChat checkout launchers, Credit Balance Top-Up ($10/$50/$100/Custom), and transparent fee oracle",
)
def test_t1_ocf29_02_checkout_launchers_and_credit_topup_presets(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    assert_patterns_present(
        billing_src,
        {
            "rail_stripe": r"\bstripe\b",
            "rail_alipay": r"\balipay\b|支付宝",
            "rail_wechat": r"\bwechat\b|微信",
            "topup_presets": r"(?:\$?10\b|10_000_000)[\s\S]*(?:\$?50\b|50_000_000)[\s\S]*(?:\$?100\b|100_000_000)",
            "custom_amount": r"\bcustom\b|自定义",
            "credit_balance": r"credit_balance|balance_micros|Balance",
        },
        label="settings_billing.rs checkout launchers & top-up presets",
    )
    assert oracles.compute_credit_fee_micros(10_000_000) == 770_000
    assert oracles.compute_credit_fee_micros(50_000_000) == 2_610_000
    assert oracles.compute_credit_fee_micros(100_000_000) == 4_910_000


@oc_e2e_test(
    test_id="T1-OCF29-03",
    tier=1,
    features=("OC-F29", "OC-F09"),
    mode="rust_contract",
    description="Verify Auto-Recharge, Extra Usage, and Pay-with-Credit live toggles in settings_billing.rs and module export",
)
def test_t1_ocf29_03_auto_recharge_extra_usage_and_pay_with_credit_toggles(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    sections_mod = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+settings_billing\b", sections_mod) is not None
    matched = assert_patterns_present(
        billing_src,
        {
            "auto_recharge_toggle": r"auto[_ -]?recharge",
            "extra_usage_toggle": r"extra[_ -]?usage",
            "pay_with_credit_toggle": r"pay[_ -]?(?:sub_)?with[_ -]?credit",
            "threshold_or_topup": r"threshold|trigger|topup",
        },
        label="settings_billing.rs live billing toggles",
    )
    assert len(matched) == 4


@oc_e2e_test(
    test_id="T1-OCF29-04",
    tier=1,
    features=("OC-F29", "OC-F10"),
    mode="rust_contract",
    description="Verify Invoices/Receipts list and Redeem Code submission in settings_billing.rs",
)
def test_t1_ocf29_04_invoices_receipts_and_redeem_code_ui(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    matched = assert_patterns_present(
        billing_src,
        {
            "invoices_list": r"\binvoice[s]?\b|账单|发票",
            "receipt_or_pdf": r"\breceipt\b|\bpdf_url\b|\breceipt_url\b|收据",
            "redeem_code_input": r"\bredeem\b|兑换码",
            "redeem_submit_action": r"redeem_code|submit_redeem|apply_redeem|/billing/redeem",
        },
        label="settings_billing.rs invoices & redeem codes",
    )
    assert len(matched) == 4
    assert len(billing_src.splitlines()) >= 80


@oc_e2e_test(
    test_id="T1-OCF29-05",
    tier=1,
    features=("OC-F29", "OC-F12"),
    mode="rust_contract",
    description="Verify Personal/Service Account fb_sk_* API Keys, Workspace Budgets, and preserved settings_premium/settings_credits exports",
)
def test_t1_ocf29_05_api_keys_budgets_and_preserved_exports(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    assert_patterns_present(
        billing_src,
        {
            "api_keys_manager": r"api[_ ]?key|fb_sk_",
            "service_account_kind": r"service[_ ]?account|personal",
            "workspace_budgets": r"\bbudget[s]?\b|monthly_limit|budget_limit",
            "key_scopes_or_revoke": r"\b(?:restricted|read_?only|revoke|expires)\b",
        },
        label="settings_billing.rs API Keys & Workspace Budgets",
    )
    ctx.assert_source_contains_all(
        f"{_SETTINGS_SECTIONS}/settings_premium.rs",
        [
            "pub struct PremiumTier",
            "pub struct SettingsPremiumSections",
            "pub fn new()",
            "pub fn new_live(",
            "pub fn select_tier(",
            "pub fn subscribe(",
            "pub fn toggle_visibility(",
        ],
        context="preserved settings_premium.rs exports",
    )
    ctx.assert_source_contains_all(
        f"{_SETTINGS_SECTIONS}/settings_credits.rs",
        [
            "pub const K_FIRST_PAGE_LIMIT",
            "pub struct StarsTransaction",
            "pub struct SettingsCreditsSections",
            "pub fn new()",
            "pub fn new_live(",
            "pub fn sync_wallet(",
            "pub fn add_stars(",
            "pub fn can_withdraw(",
            "pub fn topup(",
            "pub fn credits(",
        ],
        context="preserved settings_credits.rs exports",
    )


# ===========================================================================
# OC-F30: GPUI Usage & Quotas Dialog, Limit Trays & Unpaid Onboarding Picker
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF30-01",
    tier=1,
    features=("OC-F30", "OC-F09", "OC-F12"),
    mode="live_server",
    description="Verify usage_dialog.rs Go 3-window progress bars (5h/weekly/monthly + reset countdown), Console budgets, and live limits endpoints",
)
def test_t1_ocf30_01_usage_dialog_go_windows_and_budget_tracks(ctx: RunContext) -> None:
    user = ctx.register_user(prefix="ocf30_usage")
    r_v1 = ctx.http.get("/api/v1/billing/usage/limits", bearer_token=user.token).assert_status(
        200, context="GET /api/v1/billing/usage/limits"
    )
    r_exp = ctx.http.get("/api/experimental/usage/limits", bearer_token=user.token).assert_status(
        200, context="GET /api/experimental/usage/limits"
    )
    d_v1 = r_v1.json()
    d_exp = r_exp.json()
    assert isinstance(d_v1, dict) and isinstance(d_exp, dict)
    assert "workspace" in d_v1 or "budgets" in d_v1 or "go" in d_v1

    usage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/usage_dialog.rs", strip_tests=True)
    assert_patterns_present(
        usage_src,
        {
            "rolling_5h_window": r"rolling|5h|5[- ]?hour",
            "weekly_window": r"\bweekly\b|周",
            "monthly_window": r"\bmonthly\b|月",
            "reset_countdown": r"reset|countdown|resets_at|resetsAt",
            "budget_tracks": r"\bbudget[s]?\b|progress|percent",
        },
        label="usage_dialog.rs 3-window & budget bars",
    )


@oc_e2e_test(
    test_id="T1-OCF30-02",
    tier=1,
    features=("OC-F30", "OC-F18"),
    mode="rust_contract",
    description="Verify provider_usage_poller Codex/Claude/Kimi/OpenCode live rings and 1-click Switch model recommendation in usage_dialog.rs",
)
def test_t1_ocf30_02_provider_usage_rings_and_switch_model_cta(ctx: RunContext) -> None:
    poller_src = ctx.read_source_cleaned(f"{_APP_SHELL_DIR}/provider_usage_poller.rs", strip_tests=True)
    usage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/usage_dialog.rs", strip_tests=True)
    assert_patterns_present(
        poller_src,
        {
            "poller_codex": r"codex|chatgpt\.com/backend-api/wham/usage",
            "poller_claude": r"claude|api\.anthropic\.com/api/oauth/usage",
            "poller_kimi": r"kimi|api\.kimi\.com/coding/v1/usages",
            "poller_opencode": r"opencode|zen/go/v1/usage",
        },
        label="provider_usage_poller.rs 4-provider polling",
    )
    assert_patterns_present(
        usage_src,
        {
            "provider_rings_integration": r"provider_usage|usage_poller|codex|claude|kimi|ring|quota",
            "switch_model_recommendation": r"switch[_ ]?model|recommend",
        },
        label="usage_dialog.rs live rings & Switch model CTA",
    )


@oc_e2e_test(
    test_id="T1-OCF30-03",
    tier=1,
    features=("OC-F30", "OC-F09"),
    mode="rust_contract",
    description="Verify composer SessionGoLimitTray (Turn on Extra Usage + Switch to free model) and Go window overflow oracle",
)
def test_t1_ocf30_03_session_go_limit_tray_and_overflow_oracle(ctx: RunContext) -> None:
    tray_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/limit_tray.rs", strip_tests=True)
    assert_patterns_present(
        tray_src,
        {
            "go_limit_tray_struct": r"\bSessionGoLimitTray\b",
            "extra_usage_cta": r"extra[_ ]?usage|Turn\s+on\s+Extra\s+Usage",
            "switch_free_model_cta": r"free[_ ]?model|Switch\s+to\s+free",
            "go_limit_reason": r"go[-_ ]?limit|rolling|weekly|monthly",
        },
        label="composer/limit_tray.rs SessionGoLimitTray",
    )
    blocked = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, False, 5_000_000, 150_000)
    assert blocked["allowed"] is False and blocked["http_status"] == 429 and blocked["error_code"] == "provider.go-limit"
    overflow = oracles.evaluate_go_windows(195_000, 195_000, 195_000, 10_000, True, 5_000_000, 150_000)
    assert overflow["allowed"] is True and overflow["billing_source"] == "balance" and overflow["charged_micros"] == 150_000


@oc_e2e_test(
    test_id="T1-OCF30-04",
    tier=1,
    features=("OC-F30", "OC-F03"),
    mode="rust_contract",
    description="Verify composer SessionFreeLimitPanel (reset countdown + Subscribe + Connect Provider) backed by FreeLimitMachine",
)
def test_t1_ocf30_04_session_free_limit_panel_and_machine(ctx: RunContext) -> None:
    tray_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/limit_tray.rs", strip_tests=True)
    assert_patterns_present(
        tray_src,
        {
            "free_limit_panel_struct": r"\bSessionFreeLimitPanel\b",
            "free_limit_machine": r"\bFreeLimitMachine\b|\bFreeLimitState\b|\bFreeLimitEvent\b",
            "reset_countdown": r"remaining_ms|countdown|reset|expires_at",
            "subscribe_cta": r"\bSubscribe\b|subscribe|upgrade",
            "connect_provider_cta": r"Connect\s+Provider|connect_provider|open_connect",
        },
        label="composer/limit_tray.rs SessionFreeLimitPanel",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="free_limit_machine_clamps_hydrates_and_has_zero_idle_wakes",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF30-05",
    tier=1,
    features=("OC-F30", "OC-F28"),
    mode="rust_contract",
    description="Verify Unpaid Free-Model Picker and 24h-throttled Upgrade modal across connect/limit_tray/usage_dialog views",
)
def test_t1_ocf30_05_unpaid_free_model_picker_and_upgrade_modal(ctx: RunContext) -> None:
    found, combined = verify_combined_sources(
        ctx,
        [_CONNECT_DIR, f"{_COMPOSER_DIR}/limit_tray.rs", f"{_DESKTOP_VIEWS}/usage_dialog.rs"],
    )
    assert len(found) >= 2
    assert_patterns_present(
        combined,
        {
            "unpaid_picker": r"unpaid|free[_ ]?model[_ ]?picker|FreeModelPicker|split_free_models",
            "featured_providers": r"featured|popular|connect_provider",
            "upgrade_modal": r"upgrade[_ ]?modal|GoUpsell|UpgradeModal|go_upsell",
            "throttle_24h": r"86_?400|24\s*\*\s*60\s*\*\s*60|24\s*\*\s*3600|throttle",
        },
        label="Unpaid Free-Model Picker & 24h-throttled Upgrade modal",
    )


# ===========================================================================
# OC-F31: 128-Line Chunked Syntax/Diff Renderer, ```ui Cards & Review Tab
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF31-01",
    tier=1,
    features=("OC-F31",),
    mode="rust_contract",
    description="Verify syntax_diff_render.rs 128-line chunked multi-language tokenizer wired into RichBlock::PreCode in entities_render.rs",
)
def test_t1_ocf31_01_syntax_tokenizer_wired_into_precode(ctx: RunContext) -> None:
    syntax_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/syntax_diff_render.rs", strip_tests=True)
    entities_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/entities_render.rs", strip_tests=True)
    stage_mod = ctx.read_source_cleaned(f"{_STAGE_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+syntax_diff_render\b", stage_mod) is not None
    assert_patterns_present(
        syntax_src,
        {
            "chunk_size_128": r"\b128\b",
            "token_kinds": r"\b(?:Keyword|String|Comment|Number|Type|Punctuation|Identifier)\b",
            "multi_languages": r"rust[\s\S]*python|typescript|javascript|json|bash|shell",
        },
        label="stage/syntax_diff_render.rs multi-language 128-line tokenizer",
    )
    assert_patterns_present(
        entities_src,
        {
            "precode_arm": r"RichBlock::PreCode",
            "syntax_render_call": r"syntax_diff_render|render_syntax|render_code_block|render_diff_card|render_ui_card",
        },
        label="stage/entities_render.rs PreCode syntax_diff_render wiring",
    )


@oc_e2e_test(
    test_id="T1-OCF31-02",
    tier=1,
    features=("OC-F31",),
    mode="rust_contract",
    description="Verify line number gutters and collapsible large-code threshold in syntax_diff_render.rs",
)
def test_t1_ocf31_02_line_numbers_and_collapsible_code_threshold(ctx: RunContext) -> None:
    syntax_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/syntax_diff_render.rs", strip_tests=True)
    matched = assert_patterns_present(
        syntax_src,
        {
            "line_numbers": r"line_number|line_no|gutter|lineno",
            "collapse_threshold": r"collapse|collapsed|threshold|max_preview_lines|expand",
            "expand_toggle": r"Show\s+more|Expand|Collapse|toggle_expand|is_collapsed",
        },
        label="stage/syntax_diff_render.rs line numbers & collapse threshold",
    )
    assert len(matched) == 3
    assert len(syntax_src.splitlines()) >= 60


@oc_e2e_test(
    test_id="T1-OCF31-03",
    tier=1,
    features=("OC-F31",),
    mode="rust_contract",
    description="Verify green/red added/removed lines and word-level unified and split diff cards in syntax_diff_render.rs",
)
def test_t1_ocf31_03_unified_split_word_level_diff_cards(ctx: RunContext) -> None:
    syntax_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/syntax_diff_render.rs", strip_tests=True)
    matched = assert_patterns_present(
        syntax_src,
        {
            "diff_line_kinds": r"\b(?:Added|Removed|Context|Hunk)\b",
            "word_level_diff": r"word_diff|intraline|inline_diff|word_spans|compute_word_diff",
            "unified_mode": r"\bUnified\b|unified",
            "split_mode": r"\bSplit\b|side_by_side|split_diff",
        },
        label="stage/syntax_diff_render.rs unified/split word-level diff cards",
    )
    assert len(matched) == 4


@oc_e2e_test(
    test_id="T1-OCF31-04",
    tier=1,
    features=("OC-F31",),
    mode="rust_contract",
    description="Verify native ```ui outline card parser supporting all 18 OpenCode-Rune UI primitives in syntax_diff_render.rs",
)
def test_t1_ocf31_04_native_ui_outline_cards_18_primitives(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_STAGE_DIR}/syntax_diff_render.rs", f"{_STAGE_DIR}/entities_render.rs"],
        require_all=True,
    )
    primitives = (
        "row", "col", "box", "screen", "phone", "arrow",
        "title", "text", "item", "kv", "say", "tools",
        "from", "toggle", "button", "field", "chips", "rule",
    )
    missing_prims = [
        p for p in primitives if re.search(rf'"{p}"|\b{p}\b', combined, re.IGNORECASE) is None
    ]
    assert not missing_prims, f"Missing ```ui outline primitives in syntax_diff_render/entities_render: {missing_prims}"
    assert_patterns_present(
        combined,
        {
            "ui_fence_detect": r'"ui"|UiOutline|UiCard|parse_ui_outline|render_ui_outline',
            "semantic_tone": r"tone|accent|muted|danger|warning|success",
        },
        label="native ```ui outline cards",
    )


@oc_e2e_test(
    test_id="T1-OCF31-05",
    tier=1,
    features=("OC-F31", "OC-F20", "OC-F21"),
    mode="rust_contract",
    description="Verify live Review/Changes tab (diff_panel.rs) docked in OpenBotRightSidePanel with Turn/Git/Branch, inline comments, and Revert/Unrevert/Fork",
)
def test_t1_ocf31_05_review_changes_tab_docked_in_side_panel(ctx: RunContext) -> None:
    diff_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/diff_panel.rs", strip_tests=True)
    side_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/side_panel.rs", strip_tests=True)
    openbot_mod = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+diff_panel\b", openbot_mod) is not None
    assert_patterns_present(
        diff_src,
        {
            "change_modes": r"\bTurn\b[\s\S]*\bGit\b[\s\S]*\bBranch\b|\bBranch\b[\s\S]*\bGit\b[\s\S]*\bTurn\b",
            "inline_line_comment": r"comment|annotation|add_line_comment|send_to_composer",
            "revert_unrevert_fork": r"revert[\s\S]*unrevert[\s\S]*fork|fork[\s\S]*revert",
        },
        label="openbot/diff_panel.rs Review/Changes tab",
    )
    assert_patterns_present(
        side_src,
        {
            "review_changes_pane": r"\b(?:Review|Changes|Diff)\b",
            "preserved_panes": r"\bBrowser\b[\s\S]*\bFiles\b[\s\S]*\bThreads\b[\s\S]*\bSettings\b",
        },
        label="openbot/side_panel.rs Review/Changes docking",
    )


# ===========================================================================
# OC-F32: Silky Streaming (LineReveal), Follow Scroll, RunState, Capsule & HUD
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF32-01",
    tier=1,
    features=("OC-F32", "OC-F06"),
    mode="rust_contract",
    description="Verify LineReveal Causal Adaptive Drip wired into conversation_stage.rs with Markdown-safe slicing",
)
def test_t1_ocf32_01_line_reveal_wired_in_conversation_stage(ctx: RunContext) -> None:
    stage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/conversation_stage.rs", strip_tests=True)
    assert_patterns_present(
        stage_src,
        {
            "line_reveal_import_or_field": r"\bLineReveal\b|line_reveal",
            "snap_or_advance": r"snap_stream_slice|advance|visible_text|push_delta|finish",
        },
        label="conversation_stage.rs LineReveal wiring",
    )
    snapped_bold = oracles.snap_markdown_stream_slice("Testing **bold** prose", 12)
    assert "**" not in snapped_bold
    snapped_link = oracles.snap_markdown_stream_slice("Read [guide](https://example.com/doc) now", 20)
    assert "[guide](" not in snapped_link
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="line_reveal_ema_drip_80ms_drain_reduced_motion_and_seen_cache",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF32-02",
    tier=1,
    features=("OC-F32", "OC-F03"),
    mode="rust_contract",
    description="Verify Follow/Detached/Anchored scroll machine with Jump to latest pill in conversation_stage.rs",
)
def test_t1_ocf32_02_follow_anchored_scroll_and_jump_pill(ctx: RunContext) -> None:
    stage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/conversation_stage.rs", strip_tests=True)
    assert_patterns_present(
        stage_src,
        {
            "follow_machine": r"\bFollowMachine\b|\bFollowState\b|\bFollowEvent\b",
            "jump_to_latest_pill": r"show_jump_to_latest|Jump\s+to\s+latest|JumpToLatest",
            "disclosure_anchor": r"Anchored|DisclosureToggled|KeepAnchorOnScreen",
        },
        label="conversation_stage.rs Follow/Anchored scroll",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="follow_machine_jump_to_latest_and_anchoring",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF32-03",
    tier=1,
    features=("OC-F32", "OC-F03"),
    mode="rust_contract",
    description="Verify SessionRunState coherent tail labels (Retry > Thinking precedence) wired into conversation_stage/activity_capsule",
)
def test_t1_ocf32_03_session_run_state_coherent_tail_labels(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/conversation_stage.rs", f"{_STAGE_DIR}/activity_capsule.rs"],
        require_all=True,
    )
    assert_patterns_present(
        combined,
        {
            "session_run_state": r"\bSessionRunState\b",
            "live_activity": r"\bLiveActivity\b|derive_live_activity",
            "stopping_and_retrying": r"\bRetrying\b[\s\S]*\bThinking\b|\bStopping\b",
        },
        label="SessionRunState tail label wiring",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="session_run_state_priority_and_stopping_freeze",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF32-04",
    tier=1,
    features=("OC-F32", "OC-F05"),
    mode="rust_contract",
    description="Verify activity_capsule.rs Running-Work Activity Capsule (tabular figures, isolated 1s clock, hover-to-stop, Ctrl+B background)",
)
def test_t1_ocf32_04_running_work_activity_capsule(ctx: RunContext) -> None:
    cap_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/activity_capsule.rs", strip_tests=True)
    stage_mod = ctx.read_source_cleaned(f"{_STAGE_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+activity_capsule\b", stage_mod) is not None
    matched = assert_patterns_present(
        cap_src,
        {
            "work_counts": r"subagent[\s\S]*shell|shell[\s\S]*subagent",
            "tabular_figures": r"tabular|tnum|monospace|format!\(.*\d",
            "isolated_clock": r"clock|elapsed|tick|1000|Duration::from_secs\(1\)",
            "hover_to_stop": r"hover|stop|on_stop",
            "background_detach": r"background|ctrl[\s_-]?b|can_background",
        },
        label="stage/activity_capsule.rs Running-Work Activity Capsule",
    )
    assert len(matched) == 5


@oc_e2e_test(
    test_id="T1-OCF32-05",
    tier=1,
    features=("OC-F32", "OC-F06"),
    mode="rust_contract",
    description="Verify session_hud.rs always-visible Session HUD (model, Build/Plan/Explore pill, context %, TPS, cost, quota pill, LSP badge)",
)
def test_t1_ocf32_05_always_visible_session_hud(ctx: RunContext) -> None:
    hud_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/session_hud.rs", strip_tests=True)
    stage_mod = ctx.read_source_cleaned(f"{_STAGE_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+session_hud\b", stage_mod) is not None
    assert_patterns_present(
        hud_src,
        {
            "model_readout": r"\bmodel\w*\b",
            "agent_mode_pill": r"\bBuild\b[\s\S]*\bPlan\b[\s\S]*\bExplore\b|agent_mode",
            "context_percent": r"context_?pct|context_?percent|context_?ratio",
            "tps_metric": r"\btps\b|tokens_per_second|TurnTps",
            "session_cost": r"\bcost\w*\b|usd",
            "quota_pill": r"\bquota\w*\b|allowance|usage",
            "lsp_badge": r"\blsp\w*\b|diagnostic",
        },
        label="stage/session_hud.rs always-visible HUD",
    )
    tps = oracles.compute_turn_tps(
        [{"output_tokens": 120, "reasoning_tokens": 30, "first_token_ms": 5000, "streamed_ms": 8000, "finished": True}]
    )
    assert tps is not None and abs(tps - 50.0) < 0.01


# ===========================================================================
# OC-F33: Prompt Queue/Steer Bar, @ Workspace Autocomplete, Dynamic / & !cmd
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF33-01",
    tier=1,
    features=("OC-F33", "OC-F03"),
    mode="rust_contract",
    description="Verify prompt_queue_bar.rs (Enter queue, Alt+Enter queue-first, Mod+Enter steer, inline edit while mutating, undo)",
)
def test_t1_ocf33_01_prompt_queue_steer_bar(ctx: RunContext) -> None:
    queue_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/prompt_queue_bar.rs", strip_tests=True)
    composer_mod = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+prompt_queue_bar\b", composer_mod) is not None
    assert_patterns_present(
        queue_src,
        {
            "queue_machine": r"\bQueueMachine\b|\bQueueEvent\b|\bQueueState\b",
            "delivery_variants": r"\bQueueFirst\b[\s\S]*\bSteer\b|\bSteer\b[\s\S]*\bQueueFirst\b",
            "inline_edit_mutating": r"EditingWhileMutating|BeginEdit|SaveEdit|inline_edit",
            "undo_action": r"\bUndo\b|RequestUndo|undo",
        },
        label="composer/prompt_queue_bar.rs Queue/Steer bar",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="queue_machine_delivery_ordering_and_editing_while_mutating",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF33-02",
    tier=1,
    features=("OC-F33",),
    mode="rust_contract",
    description="Verify workspace_mention.rs @ fuzzy file/dir/agent/skill/session autocomplete wired into field_autocomplete.rs & canonical_composer.rs",
)
def test_t1_ocf33_02_workspace_at_fuzzy_autocomplete(ctx: RunContext) -> None:
    mention_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/workspace_mention.rs", strip_tests=True)
    auto_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/field_autocomplete.rs", strip_tests=True)
    comp_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/canonical_composer.rs", strip_tests=True)
    assert_patterns_present(
        mention_src,
        {
            "file_and_dir_kinds": r"\bFile\b[\s\S]*\bDir(?:ectory)?\b|\bDirectory\b[\s\S]*\bFile\b",
            "agent_skill_session": r"\bAgent\b[\s\S]*\bSkill\b[\s\S]*\bSession\b|agent[\s\S]*skill[\s\S]*session",
            "fuzzy_matching": r"fuzzy|fuzzy_score|score",
        },
        label="composer/workspace_mention.rs @ fuzzy autocomplete",
    )
    assert re.search(r"workspace_mention|WorkspaceMention|MentionKind", auto_src + "\n" + comp_src) is not None


@oc_e2e_test(
    test_id="T1-OCF33-03",
    tier=1,
    features=("OC-F33", "OC-F22"),
    mode="rust_contract",
    description="Verify dynamic / commands (.opencode/commands/*.md + built-ins + MCP prompts) in composer modules",
)
def test_t1_ocf33_03_dynamic_slash_commands_loader(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/canonical_composer.rs", _COMPOSER_DIR],
    )
    matched = assert_patterns_present(
        combined,
        {
            "opencode_commands_dir": r"\.opencode/commands|\.fabushi/commands|commands/\*\.md",
            "markdown_command_load": r"\.md|frontmatter|load_custom_commands|discover_commands|dynamic_commands",
            "mcp_prompts_integration": r"mcp_prompt|McpPrompt|mcp.*command|builtin",
        },
        label="dynamic / command loader",
    )
    assert len(matched) == 3


@oc_e2e_test(
    test_id="T1-OCF33-04",
    tier=1,
    features=("OC-F33", "OC-F22"),
    mode="rust_contract",
    description="Verify Tab/Shift+Tab mode cycling (Build/Plan/Explore) in canonical_composer.rs and shell_shortcuts.rs",
)
def test_t1_ocf33_04_tab_agent_mode_cycling(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/canonical_composer.rs", f"{_APP_SHELL_DIR}/shell_shortcuts.rs", _COMPOSER_DIR],
        require_all=True,
    )
    matched = assert_patterns_present(
        combined,
        {
            "build_plan_explore_modes": r"\bBuild\b[\s\S]{0,600}\bPlan\b[\s\S]{0,600}\bExplore\b",
            "tab_cycle_handler": r"cycle_agent_mode|next_agent_mode|prev_agent_mode|AgentMode|shift_tab|backtab",
        },
        label="Tab/Shift+Tab Build/Plan/Explore mode cycling",
    )
    assert len(matched) == 2


@oc_e2e_test(
    test_id="T1-OCF33-05",
    tier=1,
    features=("OC-F33", "OC-F07"),
    mode="rust_contract",
    description="Verify !cmd direct shell mode and DraftJournal crash-safe flush hook in canonical_composer.rs",
)
def test_t1_ocf33_05_direct_shell_mode_and_draft_journal_flush(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/canonical_composer.rs", _COMPOSER_DIR, f"{_DESKTOP_VIEWS}/shell.rs"],
        require_all=True,
    )
    assert_patterns_present(
        combined,
        {
            "direct_shell_mode": r"shell_mode|PromptMode|!\w*|direct_shell|run_shell",
            "draft_journal_wiring": r"\bDraftJournal\b|draft_journal",
            "flush_hook": r"FlushReason|flush_draft|flush\(",
        },
        label="!cmd shell mode & DraftJournal flush",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="draft_journal_coalescing_hide_flush_crash_recovery_and_0600_hygiene",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ===========================================================================
# OC-F34: Unified Cmd+K Palette & Upgraded Interactive Permission/Question Dock
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF34-01",
    tier=1,
    features=("OC-F34", "OC-F04"),
    mode="rust_contract",
    description="Verify command_palette.rs unified Cmd+K/Cmd+P palette (All/Sessions/Commands/Archived/QuickOpen/Providers/Billing) wired in shell_shortcuts.rs",
)
def test_t1_ocf34_01_unified_command_palette_and_shortcuts(ctx: RunContext) -> None:
    pal_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/command_palette.rs", strip_tests=True)
    short_src = ctx.read_source_cleaned(f"{_APP_SHELL_DIR}/shell_shortcuts.rs", strip_tests=True)
    openbot_mod = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/mod.rs", strip_tests=True)
    assert re.search(r"\bpub\s+mod\s+command_palette\b", openbot_mod) is not None
    assert_patterns_present(
        pal_src,
        {
            "command_registry": r"\bCommandRegistry\b|fuzzy_score",
            "scope_all_sessions_commands": r"\bAll\b[\s\S]*\bSessions\b[\s\S]*\bCommands\b",
            "scope_archived_quickopen": r"\bArchived\b[\s\S]*\bQuickOpen\b|\bQuickOpen\b[\s\S]*\bArchived\b",
            "scope_providers_billing": r"\bProviders\b[\s\S]*\bBilling\b|\bBilling\b[\s\S]*\bProviders\b",
        },
        label="openbot/command_palette.rs unified Cmd+K scopes",
    )
    assert re.search(r"command_palette|CommandPalette|open_command_palette|cmd_k|cmd_p", short_src, re.IGNORECASE) is not None
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="command_registry_gap_ordering_and_fuzzy_ranking",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF34-02",
    tier=1,
    features=("OC-F34", "OC-F04"),
    mode="rust_contract",
    description="Verify 400ms Mod-hold 1..9 tab hints and OverlayStack topological ordering contract",
)
def test_t1_ocf34_02_mod_hold_tab_hints_and_overlay_stack(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_OPENBOT_DIR}/command_palette.rs", f"{_APP_SHELL_DIR}/shell_shortcuts.rs", f"{_DESKTOP_VIEWS}/shell.rs"],
        require_all=True,
    )
    assert_patterns_present(
        combined,
        {
            "mod_hold_400ms": r"\b400\b[\s\S]{0,400}(?:tab_hint|mod_hold|shortcut_hint|hint)|(?:tab_hint|mod_hold)[\s\S]{0,400}\b400\b",
            "tab_numbers_1_to_9": r"1\.\.=9|1\.\.10|\btab_hints?\b",
            "overlay_stack_integration": r"\bOverlayStack\b|\bKeymap\b",
        },
        label="400ms Mod-hold 1..9 tab hints & OverlayStack",
    )
    ordered = oracles.toposort_overlay_layers([
        ("toast", ["modal"]),
        ("modal", ["palette"]),
        ("palette", ["surface_popover"]),
        ("surface_popover", []),
    ])
    assert ordered == ["surface_popover", "palette", "modal", "toast"]


@oc_e2e_test(
    test_id="T1-OCF34-03",
    tier=1,
    features=("OC-F34", "OC-F23"),
    mode="rust_contract",
    description="Verify upgraded tool_permission_dock.rs glob pattern preview and Once/Always/Reject with inline guidance",
)
def test_t1_ocf34_03_permission_dock_glob_and_reject_guidance(ctx: RunContext) -> None:
    found, dock_src = verify_combined_sources(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
        ],
    )
    assert len(found) >= 1
    assert_patterns_present(
        dock_src,
        {
            "glob_pattern_preview": r"\bglob\b|pattern_preview|wildcard|rule_pattern",
            "once_always_reject": r"\bAllowOnce\b[\s\S]*\bAllowAlways\b[\s\S]*\b(?:Deny|Reject)\b",
            "reject_inline_guidance": r"guidance|reject_reason|feedback|reject_with_guidance",
        },
        label="upgraded tool_permission_dock.rs glob & reject guidance",
    )


@oc_e2e_test(
    test_id="T1-OCF34-04",
    tier=1,
    features=("OC-F34", "OC-F23"),
    mode="rust_contract",
    description="Verify Shift+Cmd+A Auto-Accept indicator, per-project toggle, and permission policy auto-accept oracle",
)
def test_t1_ocf34_04_auto_accept_indicator_and_policy_oracle(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
            f"{_APP_SHELL_DIR}/shell_shortcuts.rs",
        ],
    )
    assert_patterns_present(
        combined,
        {
            "auto_accept_state": r"auto_accept|AutoAccept",
            "auto_accept_shortcut_or_badge": r"⇧⌘A|shift.*a|auto[- ]?accept",
        },
        label="Shift+Cmd+A Auto-Accept indicator",
    )
    routine = oracles.evaluate_permission_policy("read", "src/main.rs", [], [], required=False, auto_accept=True)
    assert routine["auto_accepted"] is True and routine["effective"] == "allow"
    off_res = oracles.evaluate_permission_policy("read", "src/main.rs", [], [], required=False, auto_accept=False)
    assert off_res["auto_accepted"] is False and off_res["effective"] == "ask"


@oc_e2e_test(
    test_id="T1-OCF34-05",
    tier=1,
    features=("OC-F34",),
    mode="rust_contract",
    description="Verify multi-field Form/Question dock supporting Text, Number, Boolean, and Multi field kinds",
)
def test_t1_ocf34_05_multi_field_form_question_dock(ctx: RunContext) -> None:
    _found, dock_src = verify_combined_sources(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
        ],
    )
    matched = assert_patterns_present(
        dock_src,
        {
            "form_question_dock": r"FormField|QuestionDock|PendingForm|FormDock|question_form",
            "field_text": r"\bText\b",
            "field_number": r"\bNumber\b",
            "field_boolean": r"\bBoolean\b|\bBool\b",
            "field_multi": r"\bMulti\b|MultiSelect",
        },
        label="multi-field Form/Question dock",
    )
    assert len(matched) == 5


# ===========================================================================
# OC-F35: Multi-Theme Registry, Settings Search Reveal Flash, DialogSize & Sweep
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF35-01",
    tier=1,
    features=("OC-F35",),
    mode="rust_contract",
    description="Verify lazy multi-theme registry under views/theme/ preserving default light/dark, expanded presets, and high-contrast",
)
def test_t1_ocf35_01_lazy_multi_theme_registry_and_presets(ctx: RunContext) -> None:
    files, src = verify_cleaned_module_tree(ctx, _THEME_DIR)
    assert len(files) >= 1
    assert_patterns_present(
        src,
        {
            "lazy_loading": r"\bOnceLock\b|\bLazyLock\b|lazy|get_or_init",
            "light_and_dark_defaults": r"\blight\b[\s\S]*\bdark\b|\bdark\b[\s\S]*\blight\b",
            "high_contrast": r"high[_ -]?contrast|HighContrast",
            "theme_registry_presets": r"ThemeRegistry|ThemePreset|themes|preset",
        },
        label="views/theme/ lazy multi-theme registry",
    )


@oc_e2e_test(
    test_id="T1-OCF35-02",
    tier=1,
    features=("OC-F35",),
    mode="rust_contract",
    description="Verify Settings rail search with smooth reveal flash highlight across settings views",
)
def test_t1_ocf35_02_settings_rail_search_reveal_flash(ctx: RunContext) -> None:
    found, settings_src = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/settings", _THEME_DIR],
    )
    assert len(found) >= 2
    assert_patterns_present(
        settings_src,
        {
            "settings_search_filter": r"search_query|filter_settings|settings_search|rail_search",
            "reveal_flash_highlight": r"reveal_flash|flash_highlight|highlight_flash|flash_until|1800|1_800",
        },
        label="Settings rail search reveal flash",
    )


@oc_e2e_test(
    test_id="T1-OCF35-03",
    tier=1,
    features=("OC-F35", "OC-F04"),
    mode="rust_contract",
    description="Verify standardized DialogSize presets (Normal/Tall/Large/XLarge/Fullscreen) applied across desktop modals",
)
def test_t1_ocf35_03_dialog_size_presets_across_modals(ctx: RunContext) -> None:
    dialog_core = ctx.read_source_cleaned("crates/opencode_core/src/kernel/dialog.rs", strip_tests=True)
    ctx.assert_source_contains_all(
        "crates/opencode_core/src/kernel/dialog.rs",
        ["Normal", "Tall", "Large", "XLarge", "Fullscreen", "480", "368", "600", "680", "880"],
        context="opencode_core DialogSize presets",
    )
    assert "pub enum DialogSize" in dialog_core
    _found, modals_src = verify_combined_sources(
        ctx,
        [_CONNECT_DIR, f"{_DESKTOP_VIEWS}/usage_dialog.rs", f"{_OPENBOT_DIR}/command_palette.rs"],
    )
    assert re.search(r"\bDialogSize::(?:Normal|Tall|Large|XLarge|Fullscreen)\b|\bDialogSize\b", modals_src) is not None
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="dialog_size_exact_presets",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF35-04",
    tier=1,
    features=("OC-F35", "OC-F03"),
    mode="rust_contract",
    description="Verify quiet periodic MemorySweep reclamation wired into views/shell.rs",
)
def test_t1_ocf35_04_memory_sweep_wired_in_shell(ctx: RunContext) -> None:
    shell_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/shell.rs", strip_tests=True)
    assert_patterns_present(
        shell_src,
        {
            "memory_sweep_machine": r"\bMemorySweepMachine\b|memory_sweep",
            "reclaim_quiet": r"ReclaimQuiet|MemorySweepEvent|MemorySweepEffect",
        },
        label="views/shell.rs MemorySweep wiring",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="memory_sweep_machine_periodic_active_and_zero_rested_wakes",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T1-OCF35-05",
    tier=1,
    features=("OC-F35",),
    mode="rust_contract",
    description="Verify tab-switch and tab-close immediate resource reclamation hooks in shell.rs / shell_bot_fusion.rs",
)
def test_t1_ocf35_05_tab_switch_close_resource_reclamation(ctx: RunContext) -> None:
    _found, combined = verify_combined_sources(
        ctx,
        [f"{_DESKTOP_VIEWS}/shell.rs", f"{_APP_SHELL_DIR}/shell_bot_fusion.rs"],
        require_all=True,
    )
    matched = assert_patterns_present(
        combined,
        {
            "tab_switched_event": r"MemorySweepEvent::TabSwitched|reclaim_on_tab|trim_caches|reclaim_quiet",
            "tab_close_or_switch_hook": r"close_tab|switch_tab|select_tab|select_session|on_tab_switch",
        },
        label="tab-switch/close resource reclamation",
    )
    assert len(matched) == 2


# ===========================================================================
# OC-F36: Automated Architectural Guardrails, Zero-Regression & Ledger Closure
# ===========================================================================


@oc_e2e_test(
    test_id="T1-OCF36-01",
    tier=1,
    features=("OC-F36",),
    mode="static",
    description="Verify scripts/check_opencode_guardrails.py exists and executes cleanly with exit code 0",
)
def test_t1_ocf36_01_opencode_guardrails_script_clean_run(ctx: RunContext) -> None:
    assert ctx.file_exists("scripts/check_opencode_guardrails.py")
    info = baseline.check_opencode_guardrails(ctx.repo_root, strict_guardrails=True)
    assert info["present"] is True and info["status"] == "passed" and info["returncode"] == 0
    proc = ctx.run_python_script("scripts/check_opencode_guardrails.py")
    assert proc.returncode == 0, f"check_opencode_guardrails.py failed: {proc.stderr or proc.stdout}"


@oc_e2e_test(
    test_id="T1-OCF36-02",
    tier=1,
    features=("OC-F36",),
    mode="static",
    description="Verify all 7 exported pub const desktop layout contracts remain intact with exact pixel dimensions",
)
def test_t1_ocf36_02_seven_exported_layout_pub_consts(ctx: RunContext) -> None:
    res = baseline.check_exported_layout_consts(ctx.repo_root)
    assert res["verified_count"] == 7
    expected_consts = (
        "NAV_RAIL_WIDTH",
        "DEFAULT_WIDTH",
        "ROW_HEIGHT",
        "DRAWER_WIDTH",
        "MSG_MIN_WIDTH",
        "MSG_MAX_WIDTH",
        "OPENBOT_PAGE_RAIL_WIDTH",
    )
    for sym in expected_consts:
        assert res["symbols"].get(sym) is True, f"Exported layout const broken: {sym}"
    text_card = ctx.read_source_cleaned(f"{_STAGE_DIR}/cards/text_card.rs", strip_tests=True)
    assert "MSG_MIN_WIDTH" in text_card and "MSG_MAX_WIDTH" in text_card


@oc_e2e_test(
    test_id="T1-OCF36-03",
    tier=1,
    features=("OC-F36",),
    mode="static",
    description="Verify Zero-Telegram purity across all non-test crates/ Rust sources",
)
def test_t1_ocf36_03_zero_telegram_purity_workspace_scan(ctx: RunContext) -> None:
    res = baseline.check_zero_telegram_purity(ctx.repo_root)
    assert res["violations"] == 0
    assert res["files_scanned"] >= 500
    oc_core_files, oc_core_src = verify_cleaned_module_tree(ctx, "crates/opencode_core/src")
    assert len(oc_core_files) >= 5
    assert "api.telegram.org" not in oc_core_src.lower() and "t.me/" not in oc_core_src.lower()


@oc_e2e_test(
    test_id="T1-OCF36-04",
    tier=1,
    features=("OC-F36",),
    mode="static",
    description="Verify scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo passes 28/28 shard closure",
)
def test_t1_ocf36_04_verify_ledger_closure_28_shards(ctx: RunContext) -> None:
    shards_dir = ctx.repo_root / "docs" / "specs" / "ledger" / "shards"
    shard_files = sorted(shards_dir.glob("*.json")) if shards_dir.is_dir() else []
    assert len(shard_files) == 28, f"Expected 28 ledger shard JSON files, found {len(shard_files)}"
    res = baseline.check_ledger_closure(ctx.repo_root, strict_dist=False)
    assert res["passed"] is True


@oc_e2e_test(
    test_id="T1-OCF36-05",
    tier=1,
    features=("OC-F36",),
    mode="static",
    description="Verify lean Cargo.toml profiles, V1-V50 migration immutability, and TEST_INFRA.md 4-prefix lock",
)
def test_t1_ocf36_05_lean_cargo_v1_v50_and_test_infra_locks(ctx: RunContext) -> None:
    prof_res = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert prof_res["v1_v50_intact"] is True
    assert prof_res["allow_offenders"] == 0
    assert prof_res["lean_profiles"]["debug_0"] is True
    assert prof_res["lean_profiles"]["strip_debuginfo"] is True
    assert prof_res["lean_profiles"]["incremental_false"] is True
    doc_res = baseline.check_test_infra_prefixes(ctx.repo_root, require_s14=True)
    assert doc_res["prefixes_verified"] == 4
    assert doc_res["s14_present"] is True
    assert doc_res["test_ready_prefix_ok"] is True
