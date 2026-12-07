//! Composer Limit Trays, 24h-Throttled Upgrade Modal & Zero-Config Unpaid Free-Model Picker (`OC-F30`).
//!
//! Provides:
//! - [`SessionGoLimitTray`]: Non-blocking inline tray surfaced on `429 provider.go-limit`
//!   (rolling / weekly / monthly window exhaustion) offering 1-click **"Turn on Extra Usage"**
//!   (via [`BillingClient::set_extra_usage`]) and **"Switch to free model"** fallback.
//! - [`SessionFreeLimitPanel`]: Composer gate strictly backed by [`opencode_core::FreeLimitMachine`]
//!   (`clamp_retry_after_ms` to `[0, 45d]` with `1h` fallback, `next_wake_at_ms() == None` when
//!   `FreeLimitState::Clear` -> zero idle wakes), rendering reset countdown, **Subscribe**, and
//!   **Connect Provider** CTAs.
//! - [`UpgradeModalThrottle`] & [`UpgradeModalView`]: 24-hour (`86_400`s) suppression throttle for
//!   Go Upsell and ChatGPT Usage Limit modals using [`opencode_core::DialogSize::Normal`].
//! - [`UnpaidFreeModelPicker`]: Zero-config onboarding picker that cleanly excludes paid-only
//!   models when no paid provider or subscription is active (`split_free_models`) while showcasing
//!   featured providers to connect.

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::settings::sections::settings_billing::format_usd_micros;
use fabushi_subscription::catalog::model_catalog;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_client::BillingClient;
use opencode_core::{
    DialogSize, FALLBACK_RETRY_AFTER_MS, FreeLimitEffect, FreeLimitEvent, FreeLimitMachine,
    FreeLimitState, MAX_RETRY_AFTER_MS,
};

/// 24-hour suppression throttle duration in seconds (`86_400`).
pub const UPGRADE_MODAL_THROTTLE_SECS: u64 = 24 * 60 * 60;
/// 24-hour suppression throttle duration in milliseconds (`86_400_000`).
pub const UPGRADE_MODAL_THROTTLE_MS: u64 = UPGRADE_MODAL_THROTTLE_SECS * 1_000;

/// Default curated free coding model used for 1-click fallback switching.
pub const DEFAULT_FREE_FALLBACK_MODEL_ID: &str = "fabushi-free-coder";

/// Outbound actions emitted by composer limit trays and onboarding pickers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitTrayEvent {
    EnableExtraUsage,
    ExtraUsageEnabled,
    SwitchToFreeModel {
        provider_id: String,
        model_id: String,
    },
    OpenSubscribe,
    OpenBillingTopUp,
    OpenConnectProvider(Option<String>),
    Dismissed,
}

/// Formats a remaining cooldown duration in milliseconds for `SessionFreeLimitPanel` & trays.
pub fn format_countdown_ms(remaining_ms: u64, is_zh: bool) -> String {
    if remaining_ms == 0 {
        return if is_zh {
            "即将重置".to_string()
        } else {
            "Resetting now".to_string()
        };
    }
    let total_secs = remaining_ms.div_ceil(1_000);
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    let secs = total_secs % 60;
    if days > 0 {
        if is_zh {
            format!("{days} 天 {hours} 小时")
        } else {
            format!("{days}d {hours}h")
        }
    } else if hours > 0 {
        if is_zh {
            format!("{hours} 小时 {mins} 分")
        } else {
            format!("{hours}h {mins}m")
        }
    } else if mins > 0 {
        if is_zh {
            format!("{mins} 分 {secs} 秒")
        } else {
            format!("{mins}m {secs}s")
        }
    } else if is_zh {
        format!("{secs} 秒")
    } else {
        format!("{secs}s")
    }
}

/// Classified Fabushi Cloud metered inference quota/billing error surfaced to composer trays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FabushiQuotaErrorKind {
    /// `429 provider.go-limit`: Go 5-hour rolling, weekly, or monthly allowance exhausted.
    GoLimit {
        window_name: String,
        resets_at_ms: Option<u64>,
    },
    /// `402 insufficient_funds`: prepaid credit balance insufficient or credit-only frontier model.
    InsufficientFunds { detail: Option<String> },
    /// `429 provider.free-limit`: free daily fair-use allowance exhausted.
    FreeLimit {
        retry_after_ms: Option<u64>,
        reason: Option<String>,
    },
}

fn extract_u64_after_markers(haystack: &str, markers: &[&str]) -> Option<u64> {
    let lower = haystack.to_ascii_lowercase();
    for marker in markers {
        if let Some(idx) = lower.find(marker) {
            let tail = &haystack[idx + marker.len()..];
            let digits: String = tail
                .chars()
                .skip_while(|c| !c.is_ascii_digit())
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(val) = digits.parse::<u64>() {
                if val > 0 {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn extract_rfc3339_resets_at_ms(haystack: &str) -> Option<u64> {
    let lower = haystack.to_ascii_lowercase();
    for marker in ["\"resetsat\"", "\"resets_at\"", "resetsat", "resets_at"] {
        if let Some(idx) = lower.find(marker) {
            let tail = &haystack[idx + marker.len()..];
            if let Some(start) = tail.find("20") {
                let candidate: String = tail[start..]
                    .chars()
                    .take_while(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.' | '+' | 'T' | 'Z')
                    })
                    .collect();
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&candidate) {
                    let ms = dt.timestamp_millis();
                    if ms > 0 {
                        return Some(ms as u64);
                    }
                }
            }
        }
    }
    None
}

/// Parses an inference error string into a structured [`FabushiQuotaErrorKind`] for composer trays.
pub fn classify_fabushi_quota_error(err: &str) -> Option<FabushiQuotaErrorKind> {
    let trimmed = err.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    if lower.contains("provider.go-limit")
        || lower.contains("provider_go_limit")
        || lower.contains("go_limit_exceeded")
        || (lower.contains("429") && (lower.contains("go-limit") || lower.contains("go allowance")))
    {
        let window_name = if lower.contains("monthly") || lower.contains("每月") {
            "monthly".to_string()
        } else if lower.contains("weekly") || lower.contains("每周") {
            "weekly".to_string()
        } else {
            "rolling".to_string()
        };
        let resets_at_ms = extract_u64_after_markers(
            trimmed,
            &["\"resets_at_ms\"", "resets_at_ms=", "resets_at_ms:"],
        )
        .or_else(|| extract_rfc3339_resets_at_ms(trimmed))
        .or_else(|| {
            extract_u64_after_markers(trimmed, &["\"retry_after_ms\"", "retry_after_ms"])
                .map(|delta| {
                    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
                    now_ms.saturating_add(delta)
                })
        });
        return Some(FabushiQuotaErrorKind::GoLimit {
            window_name,
            resets_at_ms,
        });
    }

    if lower.contains("provider.free-limit")
        || lower.contains("provider_free_limit")
        || lower.contains("free_limit_exceeded")
        || (lower.contains("429")
            && (lower.contains("free-limit")
                || lower.contains("free daily")
                || lower.contains("免费额度")))
    {
        let retry_after_ms = extract_u64_after_markers(
            trimmed,
            &["\"retry_after_ms\"", "retry_after_ms=", "retry_after_ms:"],
        )
        .or_else(|| {
            extract_u64_after_markers(
                trimmed,
                &["\"retry_after\"", "retry-after:", "retry_after="],
            )
            .map(|secs| secs.saturating_mul(1_000))
        });
        return Some(FabushiQuotaErrorKind::FreeLimit {
            retry_after_ms,
            reason: Some(trimmed.chars().take(220).collect()),
        });
    }

    if lower.contains("insufficient_funds")
        || lower.contains("insufficient_credits")
        || lower.contains("insufficient credits")
        || lower.contains("payment_required")
        || lower.contains("payment required")
        || lower.contains("http 402")
        || lower.contains("status 402")
        || lower.contains("(402)")
        || lower.contains("credit_balance_exhausted")
        || lower.contains("额度不足")
    {
        return Some(FabushiQuotaErrorKind::InsufficientFunds {
            detail: Some(trimmed.chars().take(220).collect()),
        });
    }

    None
}

/// Non-blocking inline composer tray shown when a Fabushi Go allowance window (`rolling`,
/// `weekly`, or `monthly`) returns `429 provider.go-limit` or when prepaid credit balance
/// returns `402 insufficient_funds`.
pub struct SessionGoLimitTray {
    pub visible: bool,
    pub is_insufficient_funds: bool,
    pub limit_window_name: String,
    pub resets_at_ms: Option<u64>,
    pub extra_usage_enabled: bool,
    pub credit_balance_micros: i64,
    pub free_fallback_model_id: String,
    pub is_enabling_extra_usage: bool,
    pub detail_override: Option<String>,
    pub error_message: Option<String>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    billing_client: Option<BillingClient>,
}

impl EventEmitter<LimitTrayEvent> for SessionGoLimitTray {}

impl Default for SessionGoLimitTray {
    fn default() -> Self {
        Self::new(
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }
}

impl SessionGoLimitTray {
    pub fn new(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            visible: false,
            is_insufficient_funds: false,
            limit_window_name: "rolling".to_string(),
            resets_at_ms: None,
            extra_usage_enabled: false,
            credit_balance_micros: 0,
            free_fallback_model_id: DEFAULT_FREE_FALLBACK_MODEL_ID.to_string(),
            is_enabling_extra_usage: false,
            detail_override: None,
            error_message: None,
            palette,
            language_id: language_id.to_string(),
            billing_client: None,
        }
    }

    pub fn attach_billing_client(&mut self, client: BillingClient) {
        self.billing_client = Some(client);
    }

    pub fn show_go_limit(
        &mut self,
        limit_window_name: impl Into<String>,
        resets_at_ms: Option<u64>,
        extra_usage_enabled: bool,
        credit_balance_micros: i64,
    ) {
        self.visible = true;
        self.is_insufficient_funds = false;
        self.limit_window_name = limit_window_name.into();
        self.resets_at_ms = resets_at_ms;
        self.extra_usage_enabled = extra_usage_enabled;
        self.credit_balance_micros = credit_balance_micros;
        self.detail_override = None;
        self.error_message = None;
    }

    /// Surfaces the non-blocking inline tray for `402 insufficient_funds` (depleted credits or
    /// pay-as-you-go frontier model without sufficient prepaid balance).
    pub fn show_insufficient_funds(
        &mut self,
        credit_balance_micros: i64,
        detail: Option<String>,
    ) {
        self.visible = true;
        self.is_insufficient_funds = true;
        self.resets_at_ms = None;
        self.credit_balance_micros = credit_balance_micros;
        self.detail_override = detail.filter(|d| !d.trim().is_empty());
        self.error_message = None;
    }

    /// Non-blocking dismissal so the user can keep composing or switch models freely.
    pub fn dismiss(&mut self) {
        self.visible = false;
        self.is_insufficient_funds = false;
        self.detail_override = None;
        self.error_message = None;
    }

    pub const fn is_non_blocking(&self) -> bool {
        true
    }

    /// Turns on Extra Usage overflow via `POST /api/v1/billing/extra-usage` (live `BillingClient`).
    pub fn enable_extra_usage(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            cx.emit(LimitTrayEvent::EnableExtraUsage);
            return;
        };
        self.is_enabling_extra_usage = true;
        self.error_message = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = client.set_extra_usage(true).await;
            let _ = weak.update(app, |this, cx| {
                this.is_enabling_extra_usage = false;
                match res {
                    Ok(resp) => {
                        this.extra_usage_enabled = resp.extra_usage_enabled;
                        if resp.extra_usage_enabled && this.credit_balance_micros > 0 {
                            this.visible = false;
                        }
                        cx.emit(LimitTrayEvent::ExtraUsageEnabled);
                    }
                    Err(err) => {
                        this.error_message = Some(format!("Failed to enable Extra Usage: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn switch_to_free_model(&mut self, cx: &mut Context<Self>) {
        let model_id = self.free_fallback_model_id.clone();
        self.visible = false;
        cx.emit(LimitTrayEvent::SwitchToFreeModel {
            provider_id: "fabushi".to_string(),
            model_id,
        });
        cx.notify();
    }
}

impl Render for SessionGoLimitTray {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let window_desc = match self.limit_window_name.as_str() {
            "weekly" => tr_str(&lang, "每周配额", "weekly window"),
            "monthly" => tr_str(&lang, "每月配额", "monthly window"),
            _ => tr_str(&lang, "5 小时滚动配额", "5-hour rolling window"),
        };
        let reset_suffix = self
            .resets_at_ms
            .map(|ts| {
                let rem = ts.saturating_sub(now_ms);
                format!(" · {}", format_countdown_ms(rem, is_zh))
            })
            .unwrap_or_default();
        let headline = if self.is_insufficient_funds {
            tr_str(
                &lang,
                "预充额度不足 (402 insufficient_funds)",
                "Insufficient Credits (402 insufficient_funds)",
            )
        } else {
            tr_str(
                &lang,
                "Go 限额提醒 (provider.go-limit)",
                "Go Quota Limit Reached (provider.go-limit)",
            )
        };
        let subtitle = if self.is_insufficient_funds {
            format!(
                "{} ({})",
                tr_str(
                    &lang,
                    "当前工作区预充额度不足以执行该模型 — 去充值/升级或切换至免费模型继续",
                    "Workspace credit balance is insufficient — top up/upgrade or switch to a free model",
                ),
                format_usd_micros(self.credit_balance_micros)
            )
        } else if !self.extra_usage_enabled {
            format!(
                "{} ({window_desc}{reset_suffix})",
                tr_str(
                    &lang,
                    "Go 配额已达上限 — 开启超额用量或切换至免费模型继续",
                    "Go allowance reached — turn on Extra Usage or switch to a free model",
                )
            )
        } else {
            format!(
                "{} ({}, {window_desc}{reset_suffix})",
                tr_str(
                    &lang,
                    "超额用量额度不足 — 充值预充额度或切换免费模型",
                    "Credit balance depleted for Extra Usage — top up or switch to free model",
                ),
                format_usd_micros(self.credit_balance_micros)
            )
        };

        let show_extra_usage_btn = !self.is_insufficient_funds && !self.extra_usage_enabled;
        let mut actions = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0));

        if show_extra_usage_btn {
            actions = actions.child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.surface_light())
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_on_light())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.enable_extra_usage(cx);
                        }),
                    )
                    .child(if self.is_enabling_extra_usage {
                        tr_str(&lang, "开启中…", "Enabling…")
                    } else {
                        tr_str(&lang, "开启超额用量 Extra Usage", "Turn on Extra Usage")
                    }),
            );
        }

        actions = actions
            .child(
                div()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(if show_extra_usage_btn {
                        ob.bg_control()
                    } else {
                        ob.surface_light()
                    })
                    .text_size(px(pal.scaled_px(12.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if show_extra_usage_btn {
                        ob.text_primary()
                    } else {
                        ob.text_on_light()
                    })
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| {
                            cx.emit(LimitTrayEvent::OpenBillingTopUp);
                        }),
                    )
                    .child(tr_str(&lang, "去充值/升级", "Top Up / Upgrade")),
            )
            .child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(pal.scaled_px(12.0)))
                    .text_color(ob.text_primary())
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.switch_to_free_model(cx);
                        }),
                    )
                    .child(tr_str(&lang, "切换免费模型", "Switch to free model")),
            )
            .child(
                div()
                    .p(px(5.0))
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.dismiss();
                            cx.emit(LimitTrayEvent::Dismissed);
                            cx.notify();
                        }),
                    )
                    .child(tg_icon_rgba(IconName::Close, 13.0, ob.text_muted())),
            );

        let border_col = if self.is_insufficient_funds {
            ob.danger()
        } else {
            ob.warning()
        };

        div()
            .w_full()
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(border_col)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(headline),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(11.5)))
                            .text_color(ob.text_muted())
                            .child(subtitle),
                    )
                    .when_some(self.error_message.clone(), |el, err| {
                        el.child(
                            div()
                                .text_size(px(pal.scaled_px(11.0)))
                                .text_color(ob.danger())
                                .child(err),
                        )
                    }),
            )
            .child(actions)
            .into_any_element()
    }
}

/// Composer panel shown on `429 provider.free-limit`, strictly backed by [`FreeLimitMachine`].
///
/// Guarantees:
/// - `retry_after_ms` clamped to `[0, 45d]` (`MAX_RETRY_AFTER_MS`) with `1h` (`FALLBACK_RETRY_AFTER_MS`) fallback.
/// - `next_wake_at_ms()` is `None` whenever [`FreeLimitState::Clear`] (zero idle timer wakes!).
pub struct SessionFreeLimitPanel {
    pub machine: FreeLimitMachine,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub persisted_expires_at_ms: Option<u64>,
}

impl EventEmitter<LimitTrayEvent> for SessionFreeLimitPanel {}

impl Default for SessionFreeLimitPanel {
    fn default() -> Self {
        Self::new(
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }
}

impl SessionFreeLimitPanel {
    pub fn new(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            machine: FreeLimitMachine::new(),
            palette,
            language_id: language_id.to_string(),
            persisted_expires_at_ms: None,
        }
    }

    pub const fn clamp_retry_after_ms(retry_after_ms: Option<u64>) -> u64 {
        let clamped = FreeLimitMachine::clamp_retry_after_ms(retry_after_ms);
        if clamped > MAX_RETRY_AFTER_MS {
            MAX_RETRY_AFTER_MS
        } else if clamped == 0 {
            FALLBACK_RETRY_AFTER_MS
        } else {
            clamped
        }
    }

    pub fn is_limited(&self) -> bool {
        self.machine.is_limited()
    }

    pub fn state(&self) -> &FreeLimitState {
        self.machine.state()
    }

    /// Returns `Some(expires_at_ms)` ONLY while limited, and `None` in `FreeLimitState::Clear`.
    pub fn next_wake_at_ms(&self) -> Option<u64> {
        self.machine.next_wake_at_ms()
    }

    pub fn remaining_ms(&self, now_ms: u64) -> Option<u64> {
        self.machine.remaining_ms(now_ms)
    }

    fn apply_effects(&mut self, effects: &[FreeLimitEffect]) {
        for eff in effects {
            match eff {
                FreeLimitEffect::PersistExpiry(exp) => self.persisted_expires_at_ms = *exp,
                FreeLimitEffect::ScheduleWake(_) => {}
                FreeLimitEffect::CancelWake => {
                    if matches!(self.machine.state(), FreeLimitState::Clear) {
                        self.persisted_expires_at_ms = None;
                    }
                }
            }
        }
    }

    pub fn on_free_limit_hit(
        &mut self,
        now_ms: u64,
        retry_after_ms: Option<u64>,
        reason: Option<String>,
    ) -> Vec<FreeLimitEffect> {
        let effects = self.machine.step(FreeLimitEvent::HitFreeLimit {
            now_ms,
            retry_after_ms,
            reason,
        });
        self.apply_effects(&effects);
        effects
    }

    pub fn hydrate(
        &mut self,
        persisted_expires_at_ms: u64,
        now_ms: u64,
        reason: Option<String>,
    ) -> Vec<FreeLimitEffect> {
        let effects = self.machine.step(FreeLimitEvent::Hydrate {
            persisted_expires_at_ms,
            now_ms,
            reason,
        });
        self.apply_effects(&effects);
        effects
    }

    pub fn on_paid_provider_connected(&mut self) -> Vec<FreeLimitEffect> {
        let effects = self.machine.step(FreeLimitEvent::PaidProviderConnected);
        self.apply_effects(&effects);
        effects
    }

    pub fn tick(&mut self, now_ms: u64) -> Vec<FreeLimitEffect> {
        let effects = self.machine.step(FreeLimitEvent::Tick { now_ms });
        self.apply_effects(&effects);
        effects
    }

    pub fn clear(&mut self) -> Vec<FreeLimitEffect> {
        let effects = self.machine.step(FreeLimitEvent::Clear);
        self.apply_effects(&effects);
        effects
    }
}

impl Render for SessionFreeLimitPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let FreeLimitState::Limited {
            expires_at_ms,
            reason,
        } = self.machine.state().clone()
        else {
            return div().into_any_element();
        };
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let is_zh = lang.starts_with("zh");
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let countdown = format_countdown_ms(self.machine.remaining_ms(now_ms).unwrap_or(0), is_zh);
        let detail = reason.unwrap_or_else(|| {
            if is_zh {
                format!("免费额度已达上限，将于 {countdown} 后重置 (ts={expires_at_ms})")
            } else {
                format!("Free daily allowance reached — resets in {countdown}")
            }
        });

        div()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface_raised())
            .border_1()
            .border_color(ob.frame_card_border())
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(tg_icon_rgba(IconName::ClockSending, 14.0, ob.warning()))
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(13.0)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(
                                        &lang,
                                        "免费额度冷却中",
                                        "Free Tier Limit Reached",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_muted())
                            .child(detail),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.surface_light())
                            .text_size(px(pal.scaled_px(12.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_on_light())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| {
                                    cx.emit(LimitTrayEvent::OpenSubscribe);
                                }),
                            )
                            .child(tr_str(&lang, "订阅 Go", "Subscribe")),
                    )
                    .child(
                        div()
                            .px(px(12.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(pal.scaled_px(12.0)))
                            .text_color(ob.text_primary())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| {
                                    cx.emit(LimitTrayEvent::OpenConnectProvider(None));
                                }),
                            )
                            .child(tr_str(&lang, "连接服务商", "Connect Provider")),
                    ),
            )
            .into_any_element()
    }
}

/// Modal variant subject to the 24-hour suppression throttle (`OC-F30`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpgradeModalKind {
    GoUpsell,
    ChatGptUsageLimit,
}

/// 24-hour (`86_400`s) suppression throttle tracker for Upgrade & ChatGPT Limit modals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpgradeModalThrottle {
    pub last_shown_go_upsell_ms: Option<u64>,
    pub last_shown_chatgpt_limit_ms: Option<u64>,
    pub active_modal: Option<UpgradeModalKind>,
    pub dialog_size: DialogSize,
}

impl UpgradeModalThrottle {
    pub fn new() -> Self {
        Self {
            last_shown_go_upsell_ms: None,
            last_shown_chatgpt_limit_ms: None,
            active_modal: None,
            dialog_size: DialogSize::Normal,
        }
    }

    pub fn last_shown_at_ms(&self, kind: UpgradeModalKind) -> Option<u64> {
        match kind {
            UpgradeModalKind::GoUpsell => self.last_shown_go_upsell_ms,
            UpgradeModalKind::ChatGptUsageLimit => self.last_shown_chatgpt_limit_ms,
        }
    }

    /// Returns `true` iff at least 24 hours (`UPGRADE_MODAL_THROTTLE_MS`) have elapsed since last display.
    pub fn should_show(&self, kind: UpgradeModalKind, now_ms: u64) -> bool {
        match self.last_shown_at_ms(kind) {
            None => true,
            Some(prev) => now_ms.saturating_sub(prev) >= UPGRADE_MODAL_THROTTLE_MS,
        }
    }

    /// Returns `true` when the modal is currently suppressed inside the 24h throttle window.
    pub fn is_suppressed(&self, kind: UpgradeModalKind, now_ms: u64) -> bool {
        !self.should_show(kind, now_ms)
    }

    /// Opens the modal if unthrottled, recording `last_shown_at_ms` and returning `true`.
    pub fn try_show(&mut self, kind: UpgradeModalKind, now_ms: u64) -> bool {
        if !self.should_show(kind, now_ms) {
            return false;
        }
        match kind {
            UpgradeModalKind::GoUpsell => self.last_shown_go_upsell_ms = Some(now_ms),
            UpgradeModalKind::ChatGptUsageLimit => self.last_shown_chatgpt_limit_ms = Some(now_ms),
        }
        self.active_modal = Some(kind);
        true
    }

    pub fn dismiss(&mut self) {
        self.active_modal = None;
    }
}

/// Curated model option displayed in [`UnpaidFreeModelPicker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeModelOption {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub is_free: bool,
    pub featured: bool,
}

/// Featured provider shortcut displayed alongside free models during cold-start onboarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeaturedProviderItem {
    pub provider_id: &'static str,
    pub display_name: &'static str,
    pub tagline: &'static str,
    pub popular: bool,
}

/// Zero-config Unpaid Free-Model Picker (`OC-F30`).
///
/// Cleanly excludes paid-only models when no paid subscription or connected provider is active.
pub struct UnpaidFreeModelPicker {
    pub visible: bool,
    pub has_paid_provider: bool,
    pub selected_model_id: Option<String>,
    pub catalog: Vec<FreeModelOption>,
    pub featured_providers: Vec<FeaturedProviderItem>,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
}

impl EventEmitter<LimitTrayEvent> for UnpaidFreeModelPicker {}

impl Default for UnpaidFreeModelPicker {
    fn default() -> Self {
        Self::new(
            false,
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }
}

impl UnpaidFreeModelPicker {
    pub fn new(has_paid_provider: bool, palette: TdesktopThemePalette, language_id: &str) -> Self {
        let catalog: Vec<FreeModelOption> = model_catalog()
            .into_iter()
            .map(|entry| FreeModelOption {
                provider_id: if entry.is_free {
                    "fabushi".to_string()
                } else {
                    entry.vendor.clone()
                },
                model_id: entry.model_id,
                display_name: entry.display_name,
                is_free: entry.is_free,
                featured: entry.is_free || entry.included_in_go,
            })
            .collect();
        let default_model = catalog
            .iter()
            .find(|m| m.is_free)
            .map(|m| m.model_id.clone());

        Self {
            visible: !has_paid_provider,
            has_paid_provider,
            selected_model_id: default_model,
            catalog,
            featured_providers: vec![
                FeaturedProviderItem {
                    provider_id: "fabushi-go",
                    display_name: "Fabushi Cloud / Go",
                    tagline: "Curated coding models · $10/mo",
                    popular: true,
                },
                FeaturedProviderItem {
                    provider_id: "openai",
                    display_name: "ChatGPT / Codex",
                    tagline: "Sign in with ChatGPT subscription",
                    popular: true,
                },
                FeaturedProviderItem {
                    provider_id: "anthropic",
                    display_name: "Claude Pro / Max",
                    tagline: "Native PKCE OAuth",
                    popular: true,
                },
                FeaturedProviderItem {
                    provider_id: "github-copilot",
                    display_name: "GitHub Copilot",
                    tagline: "Device code sign-in",
                    popular: true,
                },
                FeaturedProviderItem {
                    provider_id: "google-ai-ultra",
                    display_name: "Google AI Ultra",
                    tagline: "OAuth + DPoP",
                    popular: true,
                },
                FeaturedProviderItem {
                    provider_id: "ollama",
                    display_name: "Ollama / Local",
                    tagline: "Zero-auth local models",
                    popular: true,
                },
            ],
            palette,
            language_id: language_id.to_string(),
        }
    }

    /// Splits out eligible models: when `!has_paid_provider`, strictly excludes all paid-only models.
    pub fn split_free_models(
        models: &[FreeModelOption],
        has_paid_provider: bool,
    ) -> Vec<FreeModelOption> {
        if has_paid_provider {
            models.to_vec()
        } else {
            models.iter().filter(|m| m.is_free).cloned().collect()
        }
    }

    /// Returns the currently visible model options respecting `has_paid_provider`.
    pub fn available_models(&self) -> Vec<FreeModelOption> {
        Self::split_free_models(&self.catalog, self.has_paid_provider)
    }

    pub fn set_paid_provider_active(&mut self, has_paid_provider: bool) {
        self.has_paid_provider = has_paid_provider;
        if has_paid_provider {
            self.visible = false;
        }
    }
}

impl Render for UnpaidFreeModelPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.visible {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let models = self.available_models();

        div()
            .w_full()
            .p(px(14.0))
            .rounded(px(12.0))
            .bg(ob.bg_surface())
            .border_1()
            .border_color(ob.frame_card_border())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(13.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(
                                &lang,
                                "零配置免费模型（开箱即用）",
                                "Zero-Config Free Models",
                            )),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .text_size(px(pal.scaled_px(11.5)))
                            .text_color(ob.text_primary())
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| {
                                    cx.emit(LimitTrayEvent::OpenConnectProvider(None));
                                }),
                            )
                            .child(tr_str(&lang, "连接服务商", "Connect Provider")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .children(models.into_iter().map(|m| {
                        let is_sel = self.selected_model_id.as_deref() == Some(m.model_id.as_str());
                        let provider_id = m.provider_id.clone();
                        let model_id = m.model_id.clone();
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(if is_sel {
                                ob.surface_light()
                            } else {
                                ob.bg_control()
                            })
                            .text_size(px(pal.scaled_px(12.0)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_sel {
                                ob.text_on_light()
                            } else {
                                ob.text_primary()
                            })
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.selected_model_id = Some(model_id.clone());
                                    cx.emit(LimitTrayEvent::SwitchToFreeModel {
                                        provider_id: provider_id.clone(),
                                        model_id: model_id.clone(),
                                    });
                                    cx.notify();
                                }),
                            )
                            .child(m.display_name)
                    })),
            )
            .child(div().flex().flex_row().gap(px(6.0)).children(
                self.featured_providers.iter().map(|prov| {
                    let pid = prov.provider_id.to_string();
                    div()
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_control())
                        .text_size(px(pal.scaled_px(11.0)))
                        .text_color(ob.text_muted())
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(LimitTrayEvent::OpenConnectProvider(Some(pid.clone())));
                            }),
                        )
                        .child(prov.display_name)
                }),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn classify_fabushi_quota_error_handles_go_limit_free_limit_and_402() {
        let go_err = r#"HTTP 429 (provider.go-limit): weekly allowance reached, resets_at_ms=1733600000000"#;
        assert_eq!(
            classify_fabushi_quota_error(go_err),
            Some(FabushiQuotaErrorKind::GoLimit {
                window_name: "weekly".to_string(),
                resets_at_ms: Some(1_733_600_000_000),
            })
        );

        let free_err = r#"HTTP 429 (provider.free-limit): daily fair-use limit hit, retry_after_ms=60000"#;
        match classify_fabushi_quota_error(free_err) {
            Some(FabushiQuotaErrorKind::FreeLimit {
                retry_after_ms,
                reason,
            }) => {
                assert_eq!(retry_after_ms, Some(60_000));
                assert!(reason.is_some());
            }
            other => panic!("expected FreeLimit, got {other:?}"),
        }

        let funds_err = "PROVIDER_ERROR: HTTP 402 (insufficient_funds): workspace balance $0.00";
        assert!(matches!(
            classify_fabushi_quota_error(funds_err),
            Some(FabushiQuotaErrorKind::InsufficientFunds { .. })
        ));

        assert_eq!(
            classify_fabushi_quota_error("HTTP 500 internal server error"),
            None
        );

        let mut tray = SessionGoLimitTray::default();
        tray.show_insufficient_funds(0, Some("Balance $0.00".to_string()));
        assert!(tray.visible);
        assert!(tray.is_insufficient_funds);
        assert!(tray.is_non_blocking());
        tray.dismiss();
        assert!(!tray.visible);
        assert!(!tray.is_insufficient_funds);
    }
}
