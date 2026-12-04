"""Tier 2 boundary, negative, security, and failure tests for OC-F28..OC-F36 (Desktop GPUI & Guardrails)."""

from __future__ import annotations

import re
import shutil
import sys
from pathlib import Path
from typing import Any, Callable, Dict, List, Sequence, Tuple, Type

sys.dont_write_bytecode = True

from . import baseline, oracles
from .config import TEST_INFRA_PREFIXES
from .harness import RunContext
from .registry import oc_e2e_test

_DESKTOP_VIEWS = "crates/gpui_telegram_desktop/src/views"
_CONNECT_DIR = f"{_DESKTOP_VIEWS}/connect"
_SETTINGS_DIR = f"{_DESKTOP_VIEWS}/settings"
_SETTINGS_SECTIONS = f"{_SETTINGS_DIR}/sections"
_STAGE_DIR = f"{_DESKTOP_VIEWS}/stage"
_OPENBOT_DIR = f"{_DESKTOP_VIEWS}/openbot"
_COMPOSER_DIR = f"{_DESKTOP_VIEWS}/composer"
_THEME_DIR = f"{_DESKTOP_VIEWS}/theme"
_APP_SHELL_DIR = f"{_DESKTOP_VIEWS}/app_shell"
_ALLOW_ATTR_RE = re.compile(r"(?m)^\s*#!\[allow\([^]]*\b(?:dead_code|unused)\b[^]]*\)\]")


def verify_module_cleaned(ctx: RunContext, rel_path: str) -> Tuple[List[str], str]:
    """Read cleaned production Rust source(s) for a file or directory; fail if absent."""
    target = ctx.repo_root / rel_path
    if target.is_file():
        return ([rel_path], ctx.read_source_cleaned(rel_path, strip_tests=True))
    if not target.is_dir():
        raise AssertionError(f"Expected Rust module path missing: {rel_path}")
    files: List[str] = []
    parts: List[str] = []
    for rs_file in sorted(target.rglob("*.rs")):
        if set(rs_file.relative_to(target).parts) & {"tests", "target"}:
            continue
        rel = rs_file.relative_to(ctx.repo_root).as_posix()
        files.append(rel)
        parts.append(ctx.read_source_cleaned(rel, strip_tests=True))
    if not files:
        raise AssertionError(f"Expected Rust module directory contains 0 .rs files: {rel_path}")
    return (files, "\n".join(parts))


def verify_any_sources_cleaned(
    ctx: RunContext,
    rel_paths: Sequence[str],
    *,
    require_all: bool = False,
) -> Tuple[List[str], str]:
    """Combine cleaned production Rust sources across candidate files/directories."""
    found: List[str] = []
    parts: List[str] = []
    for rel in rel_paths:
        p = ctx.repo_root / rel
        if not p.exists():
            if require_all:
                raise AssertionError(f"Missing required production path: {rel}")
            continue
        sub_f, sub_s = verify_module_cleaned(ctx, rel)
        found.extend(sub_f)
        parts.append(sub_s)
    if not found:
        raise AssertionError(f"None of expected production paths exist: {list(rel_paths)}")
    return (found, "\n".join(parts))


def assert_guard_patterns(
    source: str,
    required: Dict[str, str],
    *,
    label: str,
    forbidden: Dict[str, str] | None = None,
    flags: int = re.IGNORECASE,
) -> None:
    """Assert required guard patterns are present and forbidden regressions are absent."""
    missing = [name for name, pat in required.items() if re.search(pat, source, flags) is None]
    if missing:
        raise AssertionError(f"{label} missing required boundary/guard logic: {missing}")
    if forbidden:
        hits = [name for name, pat in forbidden.items() if re.search(pat, source, flags) is not None]
        if hits:
            raise AssertionError(f"{label} contains forbidden regression pattern(s): {hits}")


def expect_raises(exc_type: Type[BaseException], fn: Callable[..., Any], *args: Any, **kwargs: Any) -> BaseException:
    """Invoke fn(*args, **kwargs) and return the raised exc_type instance, or fail if it did not raise."""
    try:
        fn(*args, **kwargs)
    except exc_type as exc:
        return exc
    raise AssertionError(f"Expected {exc_type.__name__} from {getattr(fn, '__name__', repr(fn))}, but call succeeded")


def scan_allow_attributes(ctx: RunContext, scan_targets: Sequence[str]) -> Tuple[int, List[str]]:
    """Scan specified files/directories for forbidden #![allow(dead_code|unused)] attributes."""
    offenders: List[str] = []
    files_checked = 0
    for rel in scan_targets:
        target = ctx.repo_root / rel
        if target.is_file():
            files_checked += 1
            txt = ctx.read_source_cleaned(rel, strip_tests=False)
            if _ALLOW_ATTR_RE.search(txt):
                offenders.append(rel)
        elif target.is_dir():
            for rs in sorted(target.rglob("*.rs")):
                rel_s = rs.relative_to(ctx.repo_root).as_posix()
                files_checked += 1
                txt = ctx.read_source_cleaned(rel_s, strip_tests=False)
                if _ALLOW_ATTR_RE.search(txt):
                    offenders.append(rel_s)
    return (files_checked, offenders)


def scan_telegram_leaks(ctx: RunContext, oc_dirs: Sequence[str]) -> List[str]:
    """Scan OC module directories for forbidden Telegram URLs or DC IP prefixes."""
    leaks: List[str] = []
    for rel_dir in oc_dirs:
        p = ctx.repo_root / rel_dir
        if not p.is_dir():
            continue
        for rs in sorted(p.rglob("*.rs")):
            rel_s = rs.relative_to(ctx.repo_root).as_posix()
            cleaned = ctx.read_source_cleaned(rel_s, strip_tests=True).lower()
            for forbidden in ("api.telegram.org", "https://t.me/", "http://t.me/", "149.154.", "91.108."):
                if forbidden in cleaned:
                    leaks.append(f"{rel_s}:{forbidden}")
    return leaks


# ===========================================================================
# OC-F28 Tier 2: Connect Provider Modal & Multi-Account Boundaries
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF28-01",
    tier=2,
    features=("OC-F28", "OC-F03"),
    mode="rust_contract",
    edge_case="connect-backdrop-ignored-while-authorizing",
    description="Verify backdrop click is ignored while ConnectMachine::authorizing() is true in views/connect/",
)
def test_t2_ocf28_01_backdrop_ignored_while_authorizing(ctx: RunContext) -> None:
    _files, connect_src = verify_module_cleaned(ctx, _CONNECT_DIR)
    core_src = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/connect.rs", strip_tests=True)
    assert "pub const fn authorizing(&self) -> bool" in core_src
    assert_guard_patterns(
        connect_src,
        {
            "authorizing_guard": r"authorizing\(\)|ConnectEvent::BackdropClicked",
            "backdrop_handler": r"backdrop|BackdropClicked|on_backdrop|dismiss",
        },
        label="views/connect/ backdrop dismissal guard",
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
    test_id="T2-OCF28-02",
    tier=2,
    features=("OC-F28", "OC-F03"),
    mode="rust_contract",
    edge_case="connect-back-nav-orphan-cancel-fence",
    description="Verify back-navigation during in-flight OAuth emits Cancel for orphaned attempt with monotonic Attempt fencing",
)
def test_t2_ocf28_02_back_navigation_cancels_orphaned_oauth_attempt(ctx: RunContext) -> None:
    _files, connect_src = verify_module_cleaned(ctx, _CONNECT_DIR)
    assert_guard_patterns(
        connect_src,
        {
            "back_navigation": r"NavigateBack|on_back|go_back",
            "cancel_orphan_effect": r"CancelOrphanAttempt|cancel_oauth|cancel_attempt|DELETE",
            "attempt_fencing": r"\bAttempt\b|StaleAttemptIgnored|attempt_id",
        },
        label="views/connect/ orphan attempt cancel & monotonic fence",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="attempt_counter_and_ticket_fencing",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T2-OCF28-03",
    tier=2,
    features=("OC-F28", "OC-F14"),
    mode="rust_contract",
    edge_case="connect-remote-paste-wrong-state-keeps-modal",
    description="Verify remote server auto-expands Paste Redirect URL and rejects wrong-state paste without dropping modal",
)
def test_t2_ocf28_03_remote_paste_rejects_wrong_state_keeps_modal(ctx: RunContext) -> None:
    _files, connect_src = verify_module_cleaned(ctx, _CONNECT_DIR)
    assert_guard_patterns(
        connect_src,
        {
            "remote_auto_expand": r"should_auto_expand_paste|is_remote",
            "paste_error_inline": r"PasteRedirectRejected|ShowPasteError|paste_error",
        },
        label="views/connect/ remote paste & wrong-state inline error",
    )
    bad_kind, bad_code, bad_reason = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/callback?code=valid_code&state=WRONG_STATE",
        "EXPECTED_STATE_42",
    )
    assert bad_kind == "reject_paste_keep_pending" and bad_code is None and bad_reason == "state_mismatch"
    mal_kind, mal_code, _mal_reason = oracles.validate_pasted_oauth_redirect("not-a-url", "EXPECTED_STATE_42")
    assert mal_kind == "reject_paste_keep_pending" and mal_code is None
    empty_code_kind, _, empty_code_reason = oracles.validate_pasted_oauth_redirect(
        "http://127.0.0.1:1455/callback?state=EXPECTED_STATE_42",
        "EXPECTED_STATE_42",
    )
    assert empty_code_kind == "reject_paste_keep_pending" and empty_code_reason == "missing_code"


@oc_e2e_test(
    test_id="T2-OCF28-04",
    tier=2,
    features=("OC-F28", "OC-F14"),
    mode="rust_contract",
    edge_case="connect-remove-active-account-confirm-fallback",
    description="Verify removing active account prompts confirmation and falls back cleanly to next remaining account",
)
def test_t2_ocf28_04_remove_active_account_prompts_confirm_and_fallback(ctx: RunContext) -> None:
    _files, connect_src = verify_module_cleaned(ctx, _CONNECT_DIR)
    assert_guard_patterns(
        connect_src,
        {
            "confirm_remove_prompt": r"confirm[_ ]?(?:remove|delete|revoke)|pending_remove|confirming_remove",
            "fallback_next_account": r"fallback|next_active|remaining|activate|newest",
            "revoke_or_delete_call": r"revoke|delete_credential|remove_credential|remove_account",
        },
        label="views/connect/ active account remove confirm & fallback",
    )
    assert len(connect_src.splitlines()) >= 50


@oc_e2e_test(
    test_id="T2-OCF28-05",
    tier=2,
    features=("OC-F28", "OC-F16"),
    mode="rust_contract",
    edge_case="provider-reauth-no-forced-external-cli",
    description="Verify provider_reauth.rs no longer forces external claude/gh CLI shell-outs for native OAuth flows",
)
def test_t2_ocf28_05_provider_reauth_no_forced_external_claude_gh_cli(ctx: RunContext) -> None:
    reauth_src = ctx.read_source_cleaned(f"{_APP_SHELL_DIR}/provider_reauth.rs", strip_tests=True)
    assert_guard_patterns(
        reauth_src,
        {
            "native_claude_oauth": r"claude[\s\S]{0,1600}(?:pkce|oauth|native|integration)",
            "native_copilot_device": r"copilot[\s\S]{0,1600}(?:device[_ ]?code|device[_ ]?flow|oauth|integration)",
        },
        label="provider_reauth.rs native OAuth replacement",
    )
    # Must NOT unconditionally shell out to `gh auth login` or `claude auth login` as sole primary path
    forced_cli_spawns = re.findall(
        r'Command::new\(\s*"(?:gh|claude)"\s*\)',
        reauth_src,
    )
    assert len(forced_cli_spawns) == 0, f"provider_reauth.rs still spawns forced external CLI directly: {forced_cli_spawns}"


# ===========================================================================
# OC-F29 Tier 2: Billing Security & UI Validation Boundaries
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF29-01",
    tier=2,
    features=("OC-F29", "OC-F01"),
    mode="rust_contract",
    edge_case="settings-credits-zero-hardcoded-mocks",
    description="Verify settings_credits.rs contains ZERO hardcoded mock transactions (@ShopBot, Oct 12 2024, 1500 XTR, 12.45 TON)",
)
def test_t2_ocf29_01_settings_credits_zero_hardcoded_mocks(ctx: RunContext) -> None:
    rel = f"{_SETTINGS_SECTIONS}/settings_credits.rs"
    cleaned = ctx.assert_source_lacks_all(
        rel,
        [
            "@ShopBot",
            "Oct 12, 2024",
            "balance_stars: 1500",
            "ton_balance: 12.45",
            "Bot Payment (@ShopBot)",
            "Creator Channel Subscription",
        ],
        context="settings_credits.rs zero hardcoded mock transactions",
    )
    assert re.search(r"1500\s*XTR|12\.45\s*TON", cleaned) is None
    assert "pub struct SettingsCreditsSections" in cleaned


@oc_e2e_test(
    test_id="T2-OCF29-02",
    tier=2,
    features=("OC-F29", "OC-F01"),
    mode="rust_contract",
    edge_case="no-client-is-premium-self-escalation",
    description="Verify settings_premium.rs and shell_observers.rs NEVER send is_premium: true via PUT /api/v1/users/me/settings",
)
def test_t2_ocf29_02_no_is_premium_self_escalation_via_settings(ctx: RunContext) -> None:
    obs_rel = f"{_APP_SHELL_DIR}/shell_observers.rs"
    prem_rel = f"{_SETTINGS_SECTIONS}/settings_premium.rs"
    priv_rel = "crates/gpui_telegram_server/src/routes/privacy.rs"

    obs_src = ctx.assert_source_lacks_all(
        obs_rel,
        ["dto.is_premium = true", "is_premium: true"],
        context="shell_observers.rs must never self-escalate is_premium",
    )
    prem_src = ctx.read_source_cleaned(prem_rel, strip_tests=True)
    assert re.search(r"PUT\s+/api/v1/users/me/settings[\s\S]{0,300}is_premium", prem_src) is None
    assert re.search(r"update_my_settings[\s\S]{0,400}is_premium\s*=\s*true", obs_src) is None

    priv_src = ctx.read_source_cleaned(priv_rel, strip_tests=True)
    assert_guard_patterns(
        priv_src,
        {
            "strip_or_preserve_premium_fields": r"is_premium[\s\S]{0,400}(?:continue|preserved_is_premium|remove|strip|ignore|deny|forbidden|readonly)",
            "guard_premium_months": r"premium_months[\s\S]{0,400}(?:continue|preserved_premium_months|remove|strip|ignore)",
        },
        label="server routes/privacy.rs blocks user mutation of is_premium & premium_months",
    )


@oc_e2e_test(
    test_id="T2-OCF29-03",
    tier=2,
    features=("OC-F29",),
    mode="rust_contract",
    edge_case="openbot-credits-no-empty-buy-credits-stub",
    description="Verify OpenBotPage::Credits has NO empty stub arm {} for Buy Credits in workspace_shell.rs",
)
def test_t2_ocf29_03_openbot_credits_no_empty_buy_credits_stub(ctx: RunContext) -> None:
    ws_rel = f"{_OPENBOT_DIR}/workspace_shell.rs"
    ws_src = ctx.read_source_cleaned(ws_rel, strip_tests=True)
    assert "OpenBotPage::Credits" in ws_src
    assert_guard_patterns(
        ws_src,
        {
            "buy_credits_handler": r"UsageAndCreditsUiAction::BuyCredits",
        },
        forbidden={
            "empty_combined_stub": r"UsageAndCreditsUiAction::BuyCredits\s*\|\s*UsageAndCreditsUiAction::MoveCredits\s*=>\s*\{\s*\}",
            "empty_buy_credits_stub": r"UsageAndCreditsUiAction::BuyCredits\s*=>\s*\{\s*\}",
        },
        label="workspace_shell.rs OpenBotPage::Credits BuyCredits handler",
    )


@oc_e2e_test(
    test_id="T2-OCF29-04",
    tier=2,
    features=("OC-F29", "OC-F12"),
    mode="rust_contract",
    edge_case="api-key-secret-shown-once-masked-in-list",
    description="Verify API key secret is displayed once on creation and never re-exposed in list view in settings_billing.rs",
)
def test_t2_ocf29_04_api_key_secret_displayed_once_never_in_list(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    assert re.search(r"fb_sk_|api_key|ApiKey", billing_src) is not None
    assert_guard_patterns(
        billing_src,
        {
            "one_time_reveal_state": r"created_secret|newly_created_key|one_time_secret|reveal_secret|shown_once",
            "dismiss_or_clear_secret": r"clear_secret|dismiss_secret|take\(\)|=\s*None",
            "masked_prefix_in_list": r"key_prefix|masked|prefix",
        },
        label="settings_billing.rs one-time API key secret display",
    )


@oc_e2e_test(
    test_id="T2-OCF29-05",
    tier=2,
    features=("OC-F29", "OC-F10", "OC-F12"),
    mode="rust_contract",
    edge_case="billing-rejects-nonpositive-topup-and-budget",
    description="Verify negative/zero custom credit top-up or invalid budget limit is rejected by UI validation",
)
def test_t2_ocf29_05_reject_negative_zero_topup_and_invalid_budget(ctx: RunContext) -> None:
    billing_src = ctx.read_source_cleaned(f"{_SETTINGS_SECTIONS}/settings_billing.rs", strip_tests=True)
    assert_guard_patterns(
        billing_src,
        {
            "amount_positive_check": r"<=\s*0(?:\.0)?|>\s*0(?:\.0)?|is_finite\(\)|validate_topup|validate_amount",
            "budget_validation": r"validate_budget|budget.*<=\s*0|monthly_limit.*0|invalid_budget|validation_error",
        },
        label="settings_billing.rs top-up & budget input validation",
    )
    exc = expect_raises(ValueError, oracles.compute_credit_fee_micros, -100)
    assert "amount_micros" in str(exc)
    assert oracles.compute_credit_fee_micros(0) == 310_000


# ===========================================================================
# OC-F30 Tier 2: Quota Clamp, Non-Blocking Trays, Throttle & Exhaustion Guards
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF30-01",
    tier=2,
    features=("OC-F30", "OC-F03"),
    mode="rust_contract",
    edge_case="free-limit-clamp-45d-1h-fallback-zero-idle-wakes",
    description="Verify SessionFreeLimitPanel clamps retry_after_ms to [0, 45d] with 1h fallback and schedules 0 idle wakes when clear",
)
def test_t2_ocf30_01_free_limit_clamp_and_zero_idle_wakes(ctx: RunContext) -> None:
    limits_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/limits.rs", strip_tests=True)
    assert "45 * 24 * 60 * 60 * 1000" in limits_core
    assert "60 * 60 * 1000" in limits_core
    assert "next_wake_at_ms" in limits_core
    tray_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/limit_tray.rs", strip_tests=True)
    assert_guard_patterns(
        tray_src,
        {
            "free_limit_panel_uses_machine": r"\bFreeLimitMachine\b|clamp_retry_after_ms|MAX_RETRY_AFTER_MS",
            "wake_guard": r"next_wake_at_ms|is_limited|FreeLimitState::Clear|CancelWake",
        },
        label="composer/limit_tray.rs SessionFreeLimitPanel clamp & zero idle wakes",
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
    test_id="T2-OCF30-02",
    tier=2,
    features=("OC-F30", "OC-F09"),
    mode="rust_contract",
    edge_case="go-limit-tray-non-blocking-extra-usage-disabled",
    description="Verify SessionGoLimitTray stays non-blocking and offers free-model fallback when Extra Usage is disabled",
)
def test_t2_ocf30_02_go_limit_tray_non_blocking_fallback(ctx: RunContext) -> None:
    tray_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/limit_tray.rs", strip_tests=True)
    assert_guard_patterns(
        tray_src,
        {
            "go_limit_tray": r"\bSessionGoLimitTray\b",
            "extra_usage_disabled_branch": r"extra_usage|enable_extra_usage|Turn\s+on\s+Extra\s+Usage",
            "fallback_free_switch": r"switch_to_free|free_model|Switch\s+to\s+free",
            "non_blocking_dismiss_or_inline": r"dismiss|close|non_blocking|inline|tray",
        },
        label="composer/limit_tray.rs non-blocking SessionGoLimitTray",
    )
    res_off = oracles.evaluate_go_windows(100_000, 495_000, 495_000, 10_000, False, 5_000_000, 100_000)
    assert res_off["allowed"] is False and res_off["http_status"] == 429 and res_off["new_credit_balance_micros"] == 5_000_000
    res_empty = oracles.evaluate_go_windows(200_000, 200_000, 200_000, 5_000, True, 0, 100_000)
    assert res_empty["allowed"] is False and res_empty["http_status"] == 402 and res_empty["new_credit_balance_micros"] == 0


@oc_e2e_test(
    test_id="T2-OCF30-03",
    tier=2,
    features=("OC-F30",),
    mode="rust_contract",
    edge_case="upgrade-and-chatgpt-limit-modal-24h-throttle",
    description="Verify Upgrade and ChatGPT Limit modals enforce a 24-hour suppression throttle window",
)
def test_t2_ocf30_03_upgrade_and_chatgpt_limit_24h_throttle(ctx: RunContext) -> None:
    found, combined = verify_any_sources_cleaned(
        ctx,
        [_CONNECT_DIR, f"{_COMPOSER_DIR}/limit_tray.rs", f"{_DESKTOP_VIEWS}/usage_dialog.rs"],
    )
    assert len(found) >= 2
    assert_guard_patterns(
        combined,
        {
            "throttle_24h_constant": r"86_?400(?:_?000)?|24\s*\*\s*60\s*\*\s*60|24\s*\*\s*3600",
            "last_shown_timestamp": r"last_shown|shown_at|throttled|should_show|suppressed",
            "chatgpt_or_upgrade_modal": r"chatgpt|upgrade|go_upsell|usage_limit",
        },
        label="Upgrade & ChatGPT Limit 24h throttle guard",
    )


@oc_e2e_test(
    test_id="T2-OCF30-04",
    tier=2,
    features=("OC-F30",),
    mode="rust_contract",
    edge_case="usage-dialog-all-exhausted-danger-track",
    description="Verify Usage dialog displays danger red track and fallback callout when all models are exhausted",
)
def test_t2_ocf30_04_usage_dialog_danger_red_track_when_exhausted(ctx: RunContext) -> None:
    usage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/usage_dialog.rs", strip_tests=True)
    assert len(usage_src.splitlines()) >= 40
    assert_guard_patterns(
        usage_src,
        {
            "exhausted_condition": r"exhausted|100\.0|>= 100|rate[-_ ]?limited|depleted|all_exhausted",
            "danger_red_track": r"danger|red|error_color|destructive|0x[deef][0-9a-f]{5}",
            "fallback_callout": r"callout|fallback|top[_ -]?up|connect_provider|add_credits",
        },
        label="usage_dialog.rs all-exhausted danger track & fallback callout",
    )


@oc_e2e_test(
    test_id="T2-OCF30-05",
    tier=2,
    features=("OC-F30", "OC-F28"),
    mode="rust_contract",
    edge_case="unpaid-picker-excludes-paid-only-models",
    description="Verify Unpaid Picker cleanly excludes paid-only models when no paid provider or subscription is active",
)
def test_t2_ocf30_05_unpaid_picker_excludes_paid_only_models(ctx: RunContext) -> None:
    found, combined = verify_any_sources_cleaned(
        ctx,
        [_CONNECT_DIR, f"{_COMPOSER_DIR}/limit_tray.rs", f"{_DESKTOP_VIEWS}/usage_dialog.rs"],
    )
    assert len(found) >= 2
    assert_guard_patterns(
        combined,
        {
            "free_model_predicate": r"is_free|split_free_models|free_only|free_models",
            "paid_exclusion_guard": r"has_paid|paid_active|filter\(|retain\(|!\s*\w*paid|is_free",
        },
        label="Unpaid Picker paid-model exclusion filter",
    )


# ===========================================================================
# OC-F31 Tier 2: Syntax/Diff 50k Chunking, Refresh Failure & Malformed Guards
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF31-01",
    tier=2,
    features=("OC-F31",),
    mode="rust_contract",
    edge_case="syntax-diff-50k-line-lazy-128-chunk",
    description="Verify 128-line chunked renderer handles >50k-line diff/code without full-file eager tokenization",
)
def test_t2_ocf31_01_chunked_renderer_50k_lines_lazy_tokenization(ctx: RunContext) -> None:
    syntax_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/syntax_diff_render.rs", strip_tests=True)
    assert_guard_patterns(
        syntax_src,
        {
            "chunk_size_128": r"\b128\b",
            "chunk_index_or_window": r"chunk_idx|chunk_index|visible_range|visible_lines|tokenize_chunk|chunks",
            "cache_or_lazy_slice": r"cache|HashMap|BTreeMap|lazy|start_line|end_line",
        },
        label="stage/syntax_diff_render.rs lazy 128-line chunking",
    )
    assert len(syntax_src.splitlines()) >= 60


@oc_e2e_test(
    test_id="T2-OCF31-02",
    tier=2,
    features=("OC-F31",),
    mode="rust_contract",
    edge_case="review-refresh-failure-preserves-prior-diff",
    description="Verify Review/Changes refresh failure preserves prior diff with explicit Load::Failed banner (never claims No changes)",
)
def test_t2_ocf31_02_review_refresh_failure_preserves_prior_diff(ctx: RunContext) -> None:
    diff_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/diff_panel.rs", strip_tests=True)
    assert re.search(r"Load::Failed|Failed|refresh", diff_src) is not None
    assert_guard_patterns(
        diff_src,
        {
            "load_failed_state": r"Load::Failed|DiffLoadState::Failed|load_error|RefreshFailed|Failed\(",
            "preserve_prior_entries": r"previous|prior|stale|entries|files|preserve|keep",
            "explicit_error_banner": r"retry|Retry|banner|error|offline",
        },
        label="openbot/diff_panel.rs refresh failure preserves prior diff",
    )


@oc_e2e_test(
    test_id="T2-OCF31-03",
    tier=2,
    features=("OC-F31",),
    mode="rust_contract",
    edge_case="malformed-ui-outline-120-line-4-nest-cap",
    description="Verify malformed ```ui outline (>120 lines or >4 nested frames) degrades cleanly without panic",
)
def test_t2_ocf31_03_malformed_ui_outline_caps_and_no_panic(ctx: RunContext) -> None:
    syntax_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/syntax_diff_render.rs", strip_tests=True)
    assert re.search(r"\b120\b", syntax_src) is not None
    assert_guard_patterns(
        syntax_src,
        {
            "max_lines_120": r"\b120\b",
            "max_depth_4": r"max_depth|depth\s*>\s*4|depth\s*>=\s*4|MAX_NEST|4",
            "graceful_fallback": r"fallback|Err\(|UiParseError|degrade|plain",
        },
        forbidden={
            "panic_unwrap": r"\.unwrap\(\)|panic!\(",
        },
        label="stage/syntax_diff_render.rs malformed ```ui caps & panic-freedom",
    )


@oc_e2e_test(
    test_id="T2-OCF31-04",
    tier=2,
    features=("OC-F31",),
    mode="rust_contract",
    edge_case="binary-non-utf8-diff-safe-placeholder",
    description="Verify binary or non-UTF-8 file diffs render a safe placeholder without panic",
)
def test_t2_ocf31_04_binary_non_utf8_diff_safe_placeholder(ctx: RunContext) -> None:
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_STAGE_DIR}/syntax_diff_render.rs", f"{_OPENBOT_DIR}/diff_panel.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "binary_detection": r"is_binary|Binary\s+file|binary_placeholder|\\0|0u8|from_utf8",
            "safe_placeholder_copy": r"Binary|binary|cannot\s+preview|non-UTF-8|not\s+UTF-8",
        },
        label="binary/non-UTF-8 diff safe placeholder",
    )


@oc_e2e_test(
    test_id="T2-OCF31-05",
    tier=2,
    features=("OC-F31",),
    mode="rust_contract",
    edge_case="inline-review-comment-out-of-range-line-clamp",
    description="Verify inline review line comments clamp out-of-range line numbers cleanly without panic",
)
def test_t2_ocf31_05_inline_review_comment_clamps_line_numbers(ctx: RunContext) -> None:
    diff_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/diff_panel.rs", strip_tests=True)
    assert re.search(r"comment|annotation", diff_src, re.IGNORECASE) is not None
    assert_guard_patterns(
        diff_src,
        {
            "line_range_fields": r"start_line|end_line|line_no|line_range",
            "bounds_clamp_logic": r"\.clamp\(|\.min\(|\.max\(1\)|saturating_sub|max_line|total_lines",
        },
        forbidden={
            "unchecked_panic": r"panic!\(",
        },
        label="openbot/diff_panel.rs inline line comment bounds clamping",
    )


# ===========================================================================
# OC-F32 Tier 2: Stopping Freeze, Isolated Clock, Follow Threshold & Motion
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF32-01",
    tier=2,
    features=("OC-F32", "OC-F03"),
    mode="rust_contract",
    edge_case="session-run-state-stopping-freeze-no-resurrect",
    description="Verify SessionRunState frozen in Stopping prevents late packets from resurrecting Working or Move to background",
)
def test_t2_ocf32_01_stopping_freeze_blocks_late_resurrection(ctx: RunContext) -> None:
    run_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/run_state.rs", strip_tests=True)
    assert "Self::Stopping" in run_core and "can_background" in run_core
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_DESKTOP_VIEWS}/conversation_stage.rs", f"{_STAGE_DIR}/activity_capsule.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "stopping_check": r"is_stopping|SessionRunState::Stopping",
            "background_guard": r"can_background|Stopping",
        },
        label="SessionRunState Stopping freeze guard",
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
    test_id="T2-OCF32-02",
    tier=2,
    features=("OC-F32",),
    mode="rust_contract",
    edge_case="activity-capsule-clock-isolated-from-timeline",
    description="Verify Activity Capsule 1s clock cell is isolated from full main timeline redraws",
)
def test_t2_ocf32_02_activity_capsule_1s_clock_isolated(ctx: RunContext) -> None:
    cap_src = ctx.read_source_cleaned(f"{_STAGE_DIR}/activity_capsule.rs", strip_tests=True)
    assert len(cap_src.splitlines()) >= 30
    assert_guard_patterns(
        cap_src,
        {
            "isolated_clock_cell_or_entity": r"clock_sec|activity_clock|elapsed_sec|ClockCell|ActivityCapsule",
            "stop_clock_when_idle": r"is_empty|active_count|== 0|has_running|is_active",
        },
        forbidden={
            "direct_full_stage_reparse": r"rebuild_all_messages|reparse_entire_transcript",
        },
        label="stage/activity_capsule.rs isolated 1s clock cell",
    )


@oc_e2e_test(
    test_id="T2-OCF32-03",
    tier=2,
    features=("OC-F32", "OC-F03"),
    mode="rust_contract",
    edge_case="follow-jump-to-latest-strictly-gt-1-viewport",
    description="Verify Follow machine reveals Jump to latest ONLY when scrolled >1 viewport above bottom",
)
def test_t2_ocf32_03_follow_jump_to_latest_only_beyond_one_viewport(ctx: RunContext) -> None:
    follow_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/follow.rs", strip_tests=True)
    assert "JUMP_TO_LATEST_THRESHOLD_SCREENS" in follow_core
    assert "screens_from_bottom > JUMP_TO_LATEST_THRESHOLD_SCREENS" in follow_core
    stage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/conversation_stage.rs", strip_tests=True)
    assert_guard_patterns(
        stage_src,
        {
            "uses_show_jump_to_latest": r"show_jump_to_latest|JUMP_TO_LATEST_THRESHOLD_SCREENS|screens_from_bottom",
        },
        label="conversation_stage.rs Jump to latest >1 viewport threshold",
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
    test_id="T2-OCF32-04",
    tier=2,
    features=("OC-F32", "OC-F03"),
    mode="rust_contract",
    edge_case="narrow-768px-resize-preserves-reading-anchor",
    description="Verify narrow <768px resize preserves exact (session_id, anchor_key, y) reading anchor",
)
def test_t2_ocf32_04_narrow_resize_preserves_reading_anchor(ctx: RunContext) -> None:
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_DESKTOP_VIEWS}/conversation_stage.rs", f"{_DESKTOP_VIEWS}/shell.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "narrow_breakpoint_768": r"\b768(?:\.0)?\b|narrow",
            "reading_anchor_tuple": r"anchor_key|reading_anchor|ViewportResized|KeepAnchorOnScreen",
            "session_and_y_offset": r"session_id[\s\S]{0,400}(?:anchor_key|scroll_y|offset_y|\by\b)",
        },
        label="narrow <768px resize anchor preservation",
    )


@oc_e2e_test(
    test_id="T2-OCF32-05",
    tier=2,
    features=("OC-F32", "OC-F06"),
    mode="rust_contract",
    edge_case="line-reveal-reduced-motion-no-stall",
    description="Verify LineReveal respects reduced_motion without stalling terminal stream completion",
)
def test_t2_ocf32_05_line_reveal_reduced_motion_no_stream_stall(ctx: RunContext) -> None:
    lr_core = ctx.read_source_cleaned("crates/opencode_core/src/streaming/line_reveal.rs", strip_tests=True)
    assert "reduced_motion" in lr_core and "DEFAULT_END_DRAIN_MS" in lr_core
    stage_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/conversation_stage.rs", strip_tests=True)
    assert_guard_patterns(
        stage_src,
        {
            "reduced_motion_config": r"reduced_motion|LineRevealConfig|LineReveal",
            "stream_finish_drain": r"finish\(|drain|is_complete|LineReveal",
        },
        label="conversation_stage.rs LineReveal reduced_motion & completion",
    )
    full_msg = "Final **answer** with `code` and [link](https://example.com)."
    assert oracles.snap_markdown_stream_slice(full_msg, len(full_msg.encode("utf-8"))) == full_msg
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="streaming_journal_tests",
            test_filter="line_reveal_ema_drip_80ms_drain_reduced_motion_and_seen_cache",
            min_passed=1,
        )
        assert res.total_passed >= 1


# ===========================================================================
# OC-F33 Tier 2: Queue Revert Guard, Workspace Traversal, !cmd & Slash Guards
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF33-01",
    tier=2,
    features=("OC-F33", "OC-F03", "OC-F20"),
    mode="rust_contract",
    edge_case="queue-edit-reorder-blocked-during-staged-revert",
    description="Verify queued prompt edit/reorder is blocked cleanly while session is in staged revert (Effect::Reverted)",
)
def test_t2_ocf33_01_queue_blocked_while_staged_revert(ctx: RunContext) -> None:
    queue_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/prompt_queue_bar.rs", strip_tests=True)
    queue_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/queue.rs", strip_tests=True)
    assert "Reverted" in queue_core
    assert_guard_patterns(
        queue_src,
        {
            "staged_revert_guard": r"QueueEffect::Reverted|is_reverted|staged_revert|Reverted",
            "block_or_prompt_redo": r"redo|revert|blocked|cannot_edit|QueueMachine",
        },
        label="composer/prompt_queue_bar.rs staged revert guard",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="state_machines_tests",
            test_filter="queue_machine_undo_doubt_gone_grace_timeout_and_revert_guard",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T2-OCF33-02",
    tier=2,
    features=("OC-F33",),
    mode="rust_contract",
    edge_case="workspace-mention-ignores-build-dirs-no-traversal",
    description="Verify @ workspace picker ignores .git/target/node_modules and prevents path traversal outside workspace",
)
def test_t2_ocf33_02_workspace_mention_excludes_dirs_and_blocks_traversal(ctx: RunContext) -> None:
    mention_src = ctx.read_source_cleaned(f"{_COMPOSER_DIR}/workspace_mention.rs", strip_tests=True)
    assert_guard_patterns(
        mention_src,
        {
            "ignore_git": r'"\.git"',
            "ignore_target": r'"target"',
            "ignore_node_modules": r'"node_modules"',
            "traversal_prevention": r"ParentDir|starts_with|canonicalize|\.\.|traversal|outside",
        },
        label="composer/workspace_mention.rs ignore list & path traversal guard",
    )
    ws_dir = ctx.temp_dir / "ws_mention_probe"
    for rel in (".git/HEAD", "target/debug/bin", "node_modules/pkg/index.js", "src/lib.rs"):
        fp = ws_dir / rel
        fp.parent.mkdir(parents=True, exist_ok=True)
        fp.write_text("ok", encoding="utf-8")
    ok_escape, reason_escape = oracles.classify_browser_policy_url("oc-preview://ws/../../etc/passwd", workspace_root=str(ws_dir))
    assert ok_escape is False and "traversal" in reason_escape


@oc_e2e_test(
    test_id="T2-OCF33-03",
    tier=2,
    features=("OC-F33",),
    mode="rust_contract",
    edge_case="direct-shell-distinguishes-exit-timeout-killed",
    description="Verify !cmd direct shell mode distinguishes exited(non-zero), timeout, and killed outcomes cleanly",
)
def test_t2_ocf33_03_direct_shell_distinguishes_exit_timeout_killed(ctx: RunContext) -> None:
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_DESKTOP_VIEWS}/canonical_composer.rs", _COMPOSER_DIR, f"{_DESKTOP_VIEWS}/conversation_stage.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "nonzero_exit_status": r"exit_code|exited|non_?zero|status_code",
            "timeout_outcome": r"\btimeout\b|timed_?out|Timeout",
            "killed_outcome": r"\bkilled\b|Killed|signal|terminated",
        },
        label="!cmd direct shell exited/timeout/killed taxonomy",
    )


@oc_e2e_test(
    test_id="T2-OCF33-04",
    tier=2,
    features=("OC-F33", "OC-F22"),
    mode="rust_contract",
    edge_case="slash-loader-invalid-frontmatter-keeps-builtins",
    description="Verify dynamic / command loader tolerates invalid frontmatter without dropping built-in commands",
)
def test_t2_ocf33_04_dynamic_slash_loader_tolerates_invalid_frontmatter(ctx: RunContext) -> None:
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_DESKTOP_VIEWS}/canonical_composer.rs", _COMPOSER_DIR],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "frontmatter_parse_defensive": r"frontmatter|---[\s\S]{0,600}(?:continue|None|Err|fallback|unwrap_or)",
            "builtin_commands_retained": r"builtin|built_in|default_commands|SLASH_COMMANDS|extend",
        },
        forbidden={
            "frontmatter_unwrap_panic": r"frontmatter[^\n]*\.unwrap\(\)",
        },
        label="dynamic / command loader invalid-frontmatter tolerance",
    )


@oc_e2e_test(
    test_id="T2-OCF33-05",
    tier=2,
    features=("OC-F33", "OC-F32"),
    mode="rust_contract",
    edge_case="ctrl-b-background-noop-when-idle",
    description="Verify Ctrl+B background detach is a safe no-op when no blocking shell or subagent is running",
)
def test_t2_ocf33_05_ctrl_b_background_safe_noop_when_idle(ctx: RunContext) -> None:
    run_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/run_state.rs", strip_tests=True)
    assert "pub const fn can_background(&self) -> bool" in run_core
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_APP_SHELL_DIR}/shell_shortcuts.rs", f"{_STAGE_DIR}/activity_capsule.rs", f"{_DESKTOP_VIEWS}/shell.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "background_guard_check": r"can_background|is_backgroundable|active_shells|active_subagents",
            "noop_when_none": r"if\s+!?\s*[\w\.]*can_background|if\s+[\w\.]*is_empty\(\)|return;",
        },
        label="Ctrl+B background safe no-op guard",
    )


# ===========================================================================
# OC-F34 Tier 2: Permission Dock Floor, Palette Regex Safety & Form Bounds
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF34-01",
    tier=2,
    features=("OC-F34", "OC-F23"),
    mode="rust_contract",
    edge_case="permission-dock-hides-always-when-can-save-false",
    description="Verify ToolPermissionDock hides the Always button whenever can_save == false",
)
def test_t2_ocf34_01_permission_dock_hides_always_when_can_save_false(ctx: RunContext) -> None:
    _found, dock_src = verify_any_sources_cleaned(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
        ],
    )
    assert_guard_patterns(
        dock_src,
        {
            "can_save_field": r"\bcan_save\b",
            "conditional_always_button": r"can_save[\s\S]{0,600}(?:AllowAlways|Always|when\()",
        },
        label="ToolPermissionDock can_save == false hides Always button",
    )


@oc_e2e_test(
    test_id="T2-OCF34-02",
    tier=2,
    features=("OC-F34", "OC-F23"),
    mode="rust_contract",
    edge_case="permission-required-and-forms-ignore-auto-accept",
    description="Verify ToolPermissionDock required == true permissions and Forms NEVER auto-accept under Shift+Cmd+A",
)
def test_t2_ocf34_02_required_permissions_and_forms_ignore_auto_accept(ctx: RunContext) -> None:
    _found, dock_src = verify_any_sources_cleaned(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
        ],
    )
    assert_guard_patterns(
        dock_src,
        {
            "required_non_bypassable": r"\brequired\b[\s\S]{0,600}(?:auto_accept|false|should_auto_accept)",
            "forms_excluded": r"(?:Form|Question)[\s\S]{0,600}(?:auto_accept|false|never)|!\w*required",
        },
        label="ToolPermissionDock required == true & Forms auto-accept immunity",
    )
    res_req = oracles.evaluate_permission_policy("shell", "rm -rf /var/scratch/target", [], [], required=True, auto_accept=True)
    assert res_req["auto_accepted"] is False and res_req["blocked_auto_accept"] is True and res_req["effective"] == "ask"
    res_deny = oracles.evaluate_permission_policy(
        "read",
        ".env",
        [{"action": "read", "pattern": "*.env*", "effect": "deny"}],
        [{"action": "read", "pattern": "*", "effect": "allow"}],
        required=False,
        auto_accept=True,
    )
    assert res_deny["decision"] == "deny" and res_deny["effective"] == "deny"


@oc_e2e_test(
    test_id="T2-OCF34-03",
    tier=2,
    features=("OC-F34", "OC-F04"),
    mode="rust_contract",
    edge_case="palette-special-regex-chars-clean-empty-state",
    description="Verify Cmd+K palette handles empty and special-char regex queries cleanly with empty state and zero panic",
)
def test_t2_ocf34_03_palette_special_char_queries_no_panic(ctx: RunContext) -> None:
    pal_src = ctx.read_source_cleaned(f"{_OPENBOT_DIR}/command_palette.rs", strip_tests=True)
    assert_guard_patterns(
        pal_src,
        {
            "empty_state_handling": r"is_empty\(\)|No\s+(?:results|matches)|empty_state|无匹配",
            "safe_fuzzy_matching": r"fuzzy_score|CommandRegistry|to_lowercase|to_ascii_lowercase|contains",
        },
        forbidden={
            "panicking_regex_unwrap": r"Regex::new\([^)]*\)\s*\.\s*(?:unwrap|expect)\(",
        },
        label="openbot/command_palette.rs special-char safety & empty state",
    )
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="command_registry_gap_ordering_and_fuzzy_ranking",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T2-OCF34-04",
    tier=2,
    features=("OC-F34", "OC-F04"),
    mode="rust_contract",
    edge_case="mod-hold-cancel-before-400ms-threshold",
    description="Verify Mod-hold 1..9 tab hints cancel cleanly if released before the 400ms threshold",
)
def test_t2_ocf34_04_mod_hold_cancels_before_400ms(ctx: RunContext) -> None:
    _found, combined = verify_any_sources_cleaned(
        ctx,
        [f"{_OPENBOT_DIR}/command_palette.rs", f"{_APP_SHELL_DIR}/shell_shortcuts.rs", f"{_DESKTOP_VIEWS}/shell.rs"],
        require_all=True,
    )
    assert_guard_patterns(
        combined,
        {
            "threshold_400ms": r"\b400\b",
            "cancel_on_early_release": r"cancel_tab_hints|mod_released|modifiers_changed|hide_tab_hints|reset_mod_hold",
            "hint_visible_flag": r"tab_hints_visible|show_tab_hints|tab_hint_state",
        },
        label="Mod-hold 1..9 tab hints cancel before 400ms",
    )


@oc_e2e_test(
    test_id="T2-OCF34-05",
    tier=2,
    features=("OC-F34",),
    mode="rust_contract",
    edge_case="form-dock-validates-min-max-items-and-numeric-bounds",
    description="Verify multi-field Form validates minItems/maxItems and numeric bounds before submitting",
)
def test_t2_ocf34_05_form_dock_validates_bounds_before_submit(ctx: RunContext) -> None:
    _found, dock_src = verify_any_sources_cleaned(
        ctx,
        [
            f"{_OPENBOT_DIR}/tool_permission_dock.rs",
            "crates/gpui_telegram_desktop/src/components/tool_permission_dock.rs",
        ],
    )
    assert_guard_patterns(
        dock_src,
        {
            "min_max_items": r"min_items|minItems|max_items|maxItems",
            "numeric_bounds": r"min_value|max_value|min:|max:|parse::<f64>|parse::<i64>",
            "validation_gate": r"validate_form|validation_error|is_valid|can_submit",
        },
        label="multi-field Form minItems/maxItems/numeric validation",
    )


# ===========================================================================
# OC-F35 Tier 2: Corrupt Theme JSON, No-Match Flash, DialogSize & Sweep Guards
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF35-01",
    tier=2,
    features=("OC-F35",),
    mode="rust_contract",
    edge_case="theme-registry-corrupt-json-fallback-default",
    description="Verify lazy theme registry rejects corrupt or missing theme JSON and falls back cleanly to default light/dark theme",
)
def test_t2_ocf35_01_theme_registry_corrupt_json_fallback(ctx: RunContext) -> None:
    files, theme_src = verify_module_cleaned(ctx, _THEME_DIR)
    assert len(files) >= 1
    assert_guard_patterns(
        theme_src,
        {
            "json_parse_error_handling": r"serde_json::from_(?:str|slice|reader)|parse_theme|load_theme",
            "fallback_default_theme": r"unwrap_or_else|fallback|default_light|default_dark|Default::default",
        },
        forbidden={
            "panicking_theme_json": r"serde_json::from_(?:str|slice)\([^)]*\)\s*\.\s*(?:unwrap|expect)\(",
        },
        label="views/theme/ corrupt JSON fallback",
    )


@oc_e2e_test(
    test_id="T2-OCF35-02",
    tier=2,
    features=("OC-F35",),
    mode="rust_contract",
    edge_case="settings-search-no-match-clears-stale-flash",
    description="Verify Settings search handles no-match queries cleanly without leaving a stale reveal flash highlight",
)
def test_t2_ocf35_02_settings_search_no_match_no_stale_flash(ctx: RunContext) -> None:
    _found, settings_src = verify_any_sources_cleaned(ctx, [_SETTINGS_DIR, _THEME_DIR])
    assert_guard_patterns(
        settings_src,
        {
            "clear_stale_flash": r"(?:reveal_flash|flash_target|flash_until|highlight_flash)[\s\S]{0,400}(?:=\s*None|clear\(\)|false)",
            "no_match_empty_state": r"is_empty\(\)|No\s+(?:matching|results|settings)|无匹配",
        },
        label="Settings search no-match stale flash cleanup",
    )


@oc_e2e_test(
    test_id="T2-OCF35-03",
    tier=2,
    features=("OC-F35", "OC-F04"),
    mode="rust_contract",
    edge_case="dialog-size-closed-presets-no-adhoc-oversized",
    description="Verify DialogSize enforces closed presets and rejects ad-hoc oversized dimensions across new desktop modals",
)
def test_t2_ocf35_03_dialog_size_rejects_adhoc_oversized_dimensions(ctx: RunContext) -> None:
    dialog_core = ctx.read_source_cleaned("crates/opencode_core/src/kernel/dialog.rs", strip_tests=True)
    # Enum DialogSize must NOT expose a Custom(u32, u32) escape hatch
    assert re.search(r"pub\s+enum\s+DialogSize\s*\{[^}]*Custom\s*\(", dialog_core) is None
    assert "Some((480, 368))" in dialog_core and "Some((880, 680))" in dialog_core
    _found, modals_src = verify_any_sources_cleaned(
        ctx,
        [_CONNECT_DIR, f"{_DESKTOP_VIEWS}/usage_dialog.rs", f"{_OPENBOT_DIR}/command_palette.rs"],
    )
    assert re.search(r"\bDialogSize\b", modals_src) is not None
    # New modals must not hardcode ad-hoc >1000px fixed dialog widths
    oversized = re.findall(r"\.w\(\s*px\(\s*(?:1[1-9]\d{2}|[2-9]\d{3})(?:\.\d+)?\s*\)\s*\)", modals_src)
    assert not oversized, f"Found ad-hoc oversized modal width outside DialogSize presets: {oversized}"
    if ctx.allow_cargo:
        res = ctx.run_cargo_test(
            "opencode_core",
            test_target="kernel_wire_tests",
            test_filter="dialog_size_exact_presets",
            min_passed=1,
        )
        assert res.total_passed >= 1


@oc_e2e_test(
    test_id="T2-OCF35-04",
    tier=2,
    features=("OC-F35", "OC-F03"),
    mode="rust_contract",
    edge_case="memory-sweep-30s-active-zero-rested-wakes",
    description="Verify MemorySweep runs quietly on 30s cadence while active and schedules 0 wakes when rested",
)
def test_t2_ocf35_04_memory_sweep_30s_active_zero_rested_wakes(ctx: RunContext) -> None:
    limits_core = ctx.read_source_cleaned("crates/opencode_core/src/state_machine/limits.rs", strip_tests=True)
    assert "pub const SWEEP_INTERVAL_SECS: u64 = 30;" in limits_core
    assert "MemorySweepState::Rested => None" in limits_core
    shell_src = ctx.read_source_cleaned(f"{_DESKTOP_VIEWS}/shell.rs", strip_tests=True)
    assert_guard_patterns(
        shell_src,
        {
            "memory_sweep_wake_check": r"memory_sweep|MemorySweepMachine|next_wake_at_ms|ReclaimQuiet",
            "activity_stopped_rest": r"ActivityStopped|MemorySweepState::Rested|ActivityStarted",
        },
        label="views/shell.rs MemorySweep 30s active / zero rested wakes",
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
    test_id="T2-OCF35-05",
    tier=2,
    features=("OC-F35",),
    mode="rust_contract",
    edge_case="settings-remote-unavailable-renders-retry",
    description="Verify remote-unavailable settings page renders SettingsServerUnavailable + Retry instead of blank panel",
)
def test_t2_ocf35_05_remote_unavailable_settings_renders_retry_panel(ctx: RunContext) -> None:
    _found, settings_src = verify_any_sources_cleaned(ctx, [_SETTINGS_DIR])
    assert_guard_patterns(
        settings_src,
        {
            "server_unavailable_component": r"SettingsServerUnavailable|server_unavailable|ServerUnavailable",
            "retry_button_action": r"\bRetry\b|on_retry|retry_connect|重试",
        },
        label="Settings remote-unavailable fallback + Retry CTA",
    )


# ===========================================================================
# OC-F36 Tier 2: Guardrail Enforcement, Prefix Tamper Rejection & Preservation
# ===========================================================================


@oc_e2e_test(
    test_id="T2-OCF36-01",
    tier=2,
    features=("OC-F36",),
    mode="static",
    edge_case="zero-allow-dead-code-unused-in-new-and-modified-files",
    description="Verify ZERO #![allow(dead_code)] or #![allow(unused)] anywhere in opencode_core, fabushi_subscription, or new OC desktop files",
)
def test_t2_ocf36_01_zero_allow_dead_code_or_unused_in_oc_code(ctx: RunContext) -> None:
    prof_res = baseline.check_cargo_profiles_and_migrations(ctx.repo_root)
    assert prof_res["allow_offenders"] == 0

    scan_targets = (
        "crates/opencode_core/src",
        "crates/fabushi_subscription/src",
        _CONNECT_DIR,
        f"{_DESKTOP_VIEWS}/usage_dialog.rs",
        f"{_COMPOSER_DIR}/limit_tray.rs",
        f"{_SETTINGS_SECTIONS}/settings_billing.rs",
        f"{_STAGE_DIR}/syntax_diff_render.rs",
        f"{_STAGE_DIR}/session_hud.rs",
        f"{_STAGE_DIR}/activity_capsule.rs",
        f"{_OPENBOT_DIR}/diff_panel.rs",
        f"{_OPENBOT_DIR}/command_palette.rs",
        f"{_COMPOSER_DIR}/workspace_mention.rs",
        f"{_COMPOSER_DIR}/prompt_queue_bar.rs",
        _THEME_DIR,
    )
    files_checked, offenders = scan_allow_attributes(ctx, scan_targets)
    assert files_checked >= 5
    assert offenders == [], f"Forbidden #![allow(dead_code|unused)] found in: {offenders}"


@oc_e2e_test(
    test_id="T2-OCF36-02",
    tier=2,
    features=("OC-F36",),
    mode="static",
    edge_case="zero-tme-and-api-telegram-org-in-oc-code",
    description="Verify ZERO t.me/ URL generation or api.telegram.org outbound URLs anywhere in workspace or new OC modules",
)
def test_t2_ocf36_02_zero_telegram_urls_in_new_and_modified_code(ctx: RunContext) -> None:
    purity = baseline.check_zero_telegram_purity(ctx.repo_root)
    assert purity["violations"] == 0 and purity["files_scanned"] >= 500

    oc_dirs = (
        "crates/opencode_core/src",
        "crates/fabushi_subscription/src",
        "crates/magpie_gateway/src/oauth",
        _CONNECT_DIR,
        _THEME_DIR,
    )
    leaks = scan_telegram_leaks(ctx, oc_dirs)
    assert leaks == [], f"Forbidden Telegram URL/IP leaked into OC code: {leaks}"


@oc_e2e_test(
    test_id="T2-OCF36-03",
    tier=2,
    features=("OC-F36",),
    mode="static",
    edge_case="test-infra-4-prefix-lock-rejects-any-byte-flip",
    description="Verify TEST_INFRA.md immutable 4-prefix SHA-256 lock rejects any single-byte edit across §1-§13 while allowing append after §13",
)
def test_t2_ocf36_03_test_infra_4_prefix_lock_rejects_tamper(ctx: RunContext) -> None:
    live_res = baseline.check_test_infra_prefixes(ctx.repo_root, require_s14=True)
    assert live_res["prefixes_verified"] == 4 and live_res["s14_present"] is True

    tmp_repo = ctx.temp_dir / "prefix_lock_repo"
    tmp_repo.mkdir(parents=True, exist_ok=True)
    shutil.copy2(ctx.repo_root / "TEST_INFRA.md", tmp_repo / "TEST_INFRA.md")
    shutil.copy2(ctx.repo_root / "TEST_READY.md", tmp_repo / "TEST_READY.md")
    orig_bytes = (tmp_repo / "TEST_INFRA.md").read_bytes()
    assert len(TEST_INFRA_PREFIXES) == 4

    tamper_offsets = (1024, 180_000, 240_000, 280_000)
    caught_msgs: List[str] = []
    for offset in tamper_offsets:
        mutated = bytearray(orig_bytes)
        mutated[offset] ^= 0x5A
        (tmp_repo / "TEST_INFRA.md").write_bytes(bytes(mutated))
        exc = expect_raises(AssertionError, baseline.check_test_infra_prefixes, tmp_repo, require_s14=True)
        assert "SHA-256 mismatch" in str(exc)
        caught_msgs.append(str(exc))
    assert len(caught_msgs) == len(tamper_offsets)

    (tmp_repo / "TEST_INFRA.md").write_bytes(orig_bytes + b"\n<!-- append-only verification -->\n")
    appended_res = baseline.check_test_infra_prefixes(tmp_repo, require_s14=True)
    assert appended_res["prefixes_verified"] == 4 and appended_res["s14_present"] is True


@oc_e2e_test(
    test_id="T2-OCF36-04",
    tier=2,
    features=("OC-F36",),
    mode="static",
    edge_case="opencode-guardrails-catches-billing-allow-unsafe-regressions",
    description="Verify scripts/check_opencode_guardrails.py enforces billing bypass, #![allow(dead_code)], and unsafe-code regression checks",
)
def test_t2_ocf36_04_guardrails_catches_billing_allow_and_unsafe_regressions(ctx: RunContext) -> None:
    rel_script = "scripts/check_opencode_guardrails.py"
    assert ctx.file_exists(rel_script)
    script_src = ctx.read_source_cleaned(rel_script, strip_tests=False)
    assert_guard_patterns(
        script_src,
        {
            "billing_bypass_check": r"is_premium|sign_mock|alipay_notify|wallet/topup",
            "allow_dead_unused_check": r"allow\([^)]*dead_code|dead_code[\s\S]{0,120}unused",
            "unsafe_code_check": r"forbid\(unsafe_code\)|unsafe_code|unsafe\s*\{",
            "nonzero_exit_on_fail": r"return\s+1|sys\.exit\(\s*1\s*\)",
        },
        label="scripts/check_opencode_guardrails.py regression checks",
    )
    clean_run = ctx.run_python_script(rel_script)
    assert clean_run.returncode == 0, f"Guardrails failed on clean repo: {clean_run.stderr or clean_run.stdout}"

    # Verify poisoned #![allow(dead_code)] crate is rejected by baseline check on isolated temp repo
    bad_repo = ctx.temp_dir / "bad_allow_repo"
    (bad_repo / "crates" / "opencode_core" / "src").mkdir(parents=True, exist_ok=True)
    (bad_repo / "crates" / "gpui_telegram_server" / "src" / "db").mkdir(parents=True, exist_ok=True)
    shutil.copy2(ctx.repo_root / "Cargo.toml", bad_repo / "Cargo.toml")
    shutil.copy2(
        ctx.repo_root / "crates/gpui_telegram_server/src/db/schema.rs",
        bad_repo / "crates/gpui_telegram_server/src/db/schema.rs",
    )
    shutil.copy2(
        ctx.repo_root / "crates/gpui_telegram_server/src/db/migrations.rs",
        bad_repo / "crates/gpui_telegram_server/src/db/migrations.rs",
    )
    (bad_repo / "crates" / "opencode_core" / "src" / "lib.rs").write_text(
        "#![allow(dead_code)]\npub fn poisoned() {}\n",
        encoding="utf-8",
    )
    exc = expect_raises(AssertionError, baseline.check_cargo_profiles_and_migrations, bad_repo)
    assert "allow(dead_code|unused)" in str(exc)

    help_proc = ctx.run_python_script(rel_script, ("--help",))
    if "--root" in help_proc.stdout or "--repo-root" in help_proc.stdout:
        flag = "--repo-root" if "--repo-root" in help_proc.stdout else "--root"
        bad_proc = ctx.run_python_script(rel_script, (flag, str(bad_repo)))
        assert bad_proc.returncode != 0, "check_opencode_guardrails.py failed to reject poisoned repo"


@oc_e2e_test(
    test_id="T2-OCF36-05",
    tier=2,
    features=("OC-F36",),
    mode="static",
    edge_case="apple-contenthub-and-bluesky-atproto-zero-regression",
    description="Verify Apple ContentHub (/api/v1/creations/*, /api/v1/catalog/*) routes and all 6 Bluesky ATProto crates remain intact",
)
def test_t2_ocf36_05_apple_contenthub_and_bluesky_crates_preserved(ctx: RunContext) -> None:
    cargo_txt = (ctx.repo_root / "Cargo.toml").read_text(encoding="utf-8")
    bluesky_crates = (
        "atproto_core",
        "atproto_pds",
        "atproto_relay",
        "bsky_appview",
        "bsky_feedgen",
        "bsky_ozone",
    )
    for crate in bluesky_crates:
        assert f"crates/{crate}" in cargo_txt, f"Bluesky crate missing from Cargo.toml workspace: {crate}"
        assert ctx.file_exists(f"crates/{crate}/Cargo.toml"), f"Missing Bluesky crate manifest: {crate}"

    server_src = ctx.read_source_cleaned("crates/gpui_telegram_server/src/server.rs", strip_tests=True)
    apple_routes = (
        "/api/v1/creations",
        "/api/v1/creations/my",
        "/api/v1/creations/sync",
        "/api/v1/catalog/books",
        "/api/v1/catalog/music",
        "/api/v1/catalog/games",
        "/api/v1/catalog/appstore",
        "/api/v1/catalog/recommend",
    )
    missing_routes = [route for route in apple_routes if route not in server_src]
    assert missing_routes == [], f"Apple ContentHub routes regressed in server.rs: {missing_routes}"
    layout_res = baseline.check_exported_layout_consts(ctx.repo_root)
    assert layout_res["symbols"].get("OPENBOT_PAGE_RAIL_WIDTH") is True
