//! Live Usage & Quotas Dialog (`OC-F30`).
//!
//! Renders bounded [`opencode_core::DialogSize`] geometry (`DialogSize::Large`, `680x600`)
//! displaying:
//! - Fabushi Go 3-window progress bars (`5-hour rolling`, `Weekly`, `Monthly`) with reset
//!   countdowns backed by `GET /api/v1/billing/usage/limits` & `/api/experimental/usage/limits`
//! - Workspace Console budget tracks (`BudgetUsageSummary`)
//! - Live external provider quota rings from `provider_usage_poller` (ChatGPT/Codex, Claude,
//!   Kimi, OpenCode Go)
//! - Danger-red exhausted tracks + fallback callout (`Top Up Credits` / `Turn on Extra Usage` /
//!   `Connect Provider`) when all active quotas are depleted
//! - 1-click **"Switch model"** recommendation CTA picking the healthiest available model.

use crate::i18n::tr_str;
use crate::theme::assets::{IconName, tg_icon_rgba};
use crate::theme::palette::{TdesktopThemeMode, TdesktopThemePalette};
use crate::views::app_shell::provider_usage_poller::parse_opencode_go_usage_json;
use crate::views::openbot::shell_state::{UsageRingMetric, UsageTone, format_usage_reset_in};
use crate::views::settings::sections::settings_billing::format_usd_micros;
use fabushi_subscription::catalog::model_catalog;
use gpui::*;
use gpui_telegram_client::BillingClient;
use gpui_telegram_proto::billing::{
    BudgetUsageSummary, GoAllowanceWindow, GoAllowanceWindows, UsageLimitsInfo,
};
use opencode_core::DialogSize;
use serde_json::Value;

/// High-contrast danger red track color used when a quota window or budget is exhausted.
pub const EXHAUSTED_DANGER_RED_HEX: u32 = 0xE5484D;

/// Actionable 1-click recommendation emitted when a healthier or free model is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRecommendation {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub reason: String,
    pub is_free_fallback: bool,
}

/// Outbound events emitted by [`UsageDialogView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageDialogEvent {
    Close,
    Refresh,
    SwitchModel {
        provider_id: String,
        model_id: String,
    },
    EnableExtraUsage,
    OpenBillingTopUp,
    OpenConnectProvider,
}

/// Formats a reset countdown from an epoch-millisecond deadline (`resets_at_ms`).
pub fn format_reset_countdown_ms(resets_at_ms: i64, now_ms: i64, is_zh: bool) -> String {
    if resets_at_ms <= now_ms {
        return if is_zh {
            "即将重置".to_string()
        } else {
            "Resets soon".to_string()
        };
    }
    format_usage_reset_in(resets_at_ms / 1_000, now_ms / 1_000, is_zh).unwrap_or_else(|| {
        if is_zh {
            "即将重置".to_string()
        } else {
            "Resets soon".to_string()
        }
    })
}

/// Returns `true` when a single Go allowance window is depleted/rate-limited.
pub fn is_go_window_exhausted(window: &GoAllowanceWindow) -> bool {
    window.percent >= 100.0
        || window.status.eq_ignore_ascii_case("exhausted")
        || window.status.eq_ignore_ascii_case("rate-limited")
        || window.status.eq_ignore_ascii_case("limited")
}

/// Live Usage & Quotas Dialog GPUI view (`OC-F30`).
pub struct UsageDialogView {
    pub is_open: bool,
    pub dialog_size: DialogSize,
    pub palette: TdesktopThemePalette,
    pub language_id: String,
    pub is_loading: bool,
    pub error_message: Option<String>,
    pub limits: Option<UsageLimitsInfo>,
    pub provider_rings: Vec<UsageRingMetric>,
    pub active_provider_id: Option<String>,
    pub active_model_id: Option<String>,
    billing_client: Option<BillingClient>,
}

impl EventEmitter<UsageDialogEvent> for UsageDialogView {}

impl Default for UsageDialogView {
    fn default() -> Self {
        Self::new(
            TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3390ec, 14, 12),
            "en",
        )
    }
}

impl UsageDialogView {
    pub fn new(palette: TdesktopThemePalette, language_id: &str) -> Self {
        Self {
            is_open: false,
            dialog_size: DialogSize::Large,
            palette,
            language_id: language_id.to_string(),
            is_loading: false,
            error_message: None,
            limits: None,
            provider_rings: Vec::new(),
            active_provider_id: None,
            active_model_id: None,
            billing_client: None,
        }
    }

    pub const fn dialog_size(&self) -> DialogSize {
        self.dialog_size
    }

    pub fn attach_billing_client(&mut self, client: BillingClient) {
        self.billing_client = Some(client);
    }

    pub fn open(&mut self) {
        self.is_open = true;
    }

    pub fn close(&mut self) {
        self.is_open = false;
    }

    pub fn set_palette(&mut self, palette: TdesktopThemePalette) {
        self.palette = palette;
    }

    pub fn set_language(&mut self, language_id: impl Into<String>) {
        self.language_id = language_id.into();
    }

    pub fn set_active_model(&mut self, provider_id: Option<String>, model_id: Option<String>) {
        self.active_provider_id = provider_id;
        self.active_model_id = model_id;
    }

    pub fn apply_usage_limits(&mut self, limits: UsageLimitsInfo) {
        self.limits = Some(limits);
        self.is_loading = false;
        self.error_message = None;
    }

    /// Immediately reflects live billing balance and Extra Usage changes emitted by Billing Center
    /// or WebSocket pushes while a full `/api/v1/billing/usage/limits` refresh runs in background.
    pub fn apply_billing_summary_snapshot(
        &mut self,
        credit_balance_micros: i64,
        extra_usage_enabled: bool,
    ) {
        if let Some(ref mut limits) = self.limits {
            limits.credit_balance_micros = credit_balance_micros;
            limits.extra_usage_enabled = extra_usage_enabled;
        }
    }

    pub fn apply_provider_rings(&mut self, rings: Vec<UsageRingMetric>) {
        self.provider_rings = rings;
    }

    /// Merges raw OpenCode Go `/zen/go/v1/usage` JSON into live provider rings using
    /// `provider_usage_poller::parse_opencode_go_usage_json`.
    pub fn ingest_opencode_go_ring_json(&mut self, payload: &Value, account_label: Option<String>) {
        let windows = parse_opencode_go_usage_json(payload);
        if windows.is_empty() {
            return;
        }
        let metric = UsageRingMetric::from_live_windows(
            fabushi_ui_specs::contracts::providers::AgentProviderId::OpenCode,
            "OpenCode Go",
            "opencode",
            account_label,
            windows,
            false,
        );
        self.provider_rings
            .retain(|r| r.provider_icon_key != "opencode");
        self.provider_rings.push(metric);
    }

    /// Refreshes live limits via `GET /api/v1/billing/usage/limits` (falling back to
    /// `/api/experimental/usage/limits` if needed).
    pub fn refresh_from_server(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.billing_client.clone() else {
            self.error_message = Some(
                tr_str(
                    &self.language_id,
                    "请先登录以获取实时配额数据",
                    "Sign in to fetch live usage limits",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        self.is_loading = true;
        self.error_message = None;
        cx.notify();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = match client.get_usage_limits().await {
                Ok(info) => Ok(info),
                Err(_) => client.get_experimental_usage_limits().await,
            };
            let _ = weak.update(app, |this, cx| {
                this.is_loading = false;
                match res {
                    Ok(info) => this.apply_usage_limits(info),
                    Err(err) => {
                        this.error_message = Some(format!("Failed to load usage limits: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Returns `true` if any active Go window (5h/weekly/monthly) is depleted.
    pub fn is_go_exhausted(&self) -> bool {
        let Some(go) = self.limits.as_ref().and_then(|l| l.go.as_ref()) else {
            return false;
        };
        is_go_window_exhausted(&go.rolling)
            || is_go_window_exhausted(&go.weekly)
            || is_go_window_exhausted(&go.monthly)
    }

    /// Returns `true` if any workspace budget track has reached `>= 100%`.
    pub fn any_budget_exhausted(&self) -> bool {
        self.limits
            .as_ref()
            .is_some_and(|l| l.budgets.iter().any(|b| b.percent >= 100.0))
    }

    /// Returns `true` when all tracked paid quotas (Go windows, budgets, and live provider rings)
    /// are exhausted/depleted, triggering the danger red track and fallback callout.
    pub fn all_models_exhausted(&self) -> bool {
        let has_go = self.limits.as_ref().and_then(|l| l.go.as_ref()).is_some();
        let has_rings = !self.provider_rings.is_empty();
        let has_budgets = self.limits.as_ref().is_some_and(|l| !l.budgets.is_empty());

        if !has_go && !has_rings && !has_budgets {
            return false;
        }
        let go_depleted = !has_go || self.is_go_exhausted();
        let rings_depleted = !has_rings
            || self.provider_rings.iter().all(|ring| {
                ring.unavailable
                    || ring
                        .windows
                        .iter()
                        .any(|w| w.used_percent >= 100.0 || w.remaining_percent <= 0.0)
                    || ring.primary_ratio.is_some_and(|r| r <= 0.0)
            });
        let budget_depleted = has_budgets && self.any_budget_exhausted();

        (go_depleted && rings_depleted) || budget_depleted
    }

    /// Recommends a 1-click "Switch model" target based on live provider quota rings and
    /// Fabushi's curated catalog (picking the healthiest non-exhausted provider or free fallback).
    pub fn recommended_switch_model(&self) -> Option<ModelRecommendation> {
        let best_ring = self
            .provider_rings
            .iter()
            .filter(|ring| {
                !ring.unavailable
                    && !ring
                        .windows
                        .iter()
                        .any(|w| w.used_percent >= 100.0 || w.remaining_percent <= 0.0)
            })
            .max_by(|a, b| {
                let ra = a.primary_ratio.unwrap_or(0.0);
                let rb = b.primary_ratio.unwrap_or(0.0);
                ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal)
            });

        if let Some(ring) = best_ring {
            let (provider_id, model_id, display_name) = match ring.provider_icon_key.as_str() {
                "codex" => ("openai", "gpt-5.3-codex", "GPT-5.3 Codex (ChatGPT)"),
                "claude" => ("anthropic", "claude-sonnet-4-5", "Claude Sonnet 4.5"),
                "kimi" => ("kimi", "kimi-k2.5", "Kimi K2.5"),
                "opencode" => ("fabushi-go", "deepseek-v3.2", "DeepSeek V3.2 (Go)"),
                _ => ("fabushi", "fabushi-free-coder", "Fabushi Free Coder"),
            };
            let rem_pct = (ring.primary_ratio.unwrap_or(1.0) * 100.0).round() as u32;
            let already_active = self.active_model_id.as_deref() == Some(model_id);
            if !already_active {
                return Some(ModelRecommendation {
                    provider_id: provider_id.to_string(),
                    model_id: model_id.to_string(),
                    display_name: display_name.to_string(),
                    reason: format!("{} has {}% remaining quota", ring.label, rem_pct),
                    is_free_fallback: false,
                });
            }
        }

        // Fall back to curated free model when paid pools are rate-limited or unavailable
        let free_model = model_catalog().into_iter().find(|m| m.is_free)?;
        Some(ModelRecommendation {
            provider_id: "fabushi".to_string(),
            model_id: free_model.model_id,
            display_name: free_model.display_name,
            reason: "Zero-cost fallback model available immediately".to_string(),
            is_free_fallback: true,
        })
    }

    fn render_progress_track(
        &self,
        title: &str,
        subtitle: &str,
        percent: f64,
        exhausted: bool,
    ) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let clamped = percent.clamp(0.0, 100.0);
        let fill_color = if exhausted || clamped >= 100.0 {
            rgb(EXHAUSTED_DANGER_RED_HEX)
        } else if clamped >= 75.0 {
            ob.warning()
        } else {
            ob.success()
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(12.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .child(title.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(11.5)))
                            .text_color(if exhausted {
                                ob.danger()
                            } else {
                                ob.text_muted()
                            })
                            .child(format!("{:.0}% · {}", clamped, subtitle)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(7.0))
                    .rounded(px(4.0))
                    .bg(ob.bg_control())
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative((clamped / 100.0) as f32))
                            .rounded(px(4.0))
                            .bg(fill_color),
                    ),
            )
            .into_any_element()
    }

    fn render_go_windows_section(&self, go: &GoAllowanceWindows, now_ms: i64) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");
        let specs = [
            (
                tr_str(&self.language_id, "5 小时滚动窗口", "5-hour Rolling"),
                &go.rolling,
            ),
            (
                tr_str(&self.language_id, "每周配额窗口", "Weekly Allowance"),
                &go.weekly,
            ),
            (
                tr_str(&self.language_id, "每月配额窗口", "Monthly Allowance"),
                &go.monthly,
            ),
        ];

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
                    .text_size(px(pal.scaled_px(13.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(
                        &self.language_id,
                        "Fabushi Go 三窗口配额",
                        "Fabushi Go 3-Window Allowance",
                    )),
            )
            .children(specs.into_iter().map(|(label, win)| {
                let countdown = if win.resets_at_ms > 0 {
                    format_reset_countdown_ms(win.resets_at_ms, now_ms, is_zh)
                } else {
                    win.resets_at.clone()
                };
                let reset_sub = if is_zh {
                    format!("重置倒计时: {countdown}")
                } else {
                    format!("Resets in {countdown}")
                };
                self.render_progress_track(
                    label,
                    &reset_sub,
                    win.percent,
                    is_go_window_exhausted(win),
                )
            }))
            .into_any_element()
    }

    fn render_budget_tracks_section(&self, budgets: &[BudgetUsageSummary]) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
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
                    .text_size(px(pal.scaled_px(13.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(
                        &self.language_id,
                        "工作区月度预算进度",
                        "Workspace Budget Tracks",
                    )),
            )
            .children(budgets.iter().map(|budget| {
                let name = budget
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{:?} Budget", budget.audience_type));
                let sub = format!(
                    "{} / {} · resets {}",
                    format_usd_micros(budget.spent_micros),
                    format_usd_micros(budget.monthly_limit_micros),
                    budget.resets_at
                );
                self.render_progress_track(&name, &sub, budget.percent, budget.percent >= 100.0)
            }))
            .into_any_element()
    }

    fn render_provider_rings_section(&self, now_unix_sec: i64) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let is_zh = self.language_id.starts_with("zh");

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
                    .text_size(px(pal.scaled_px(13.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ob.text_primary())
                    .child(tr_str(
                        &self.language_id,
                        "外部订阅实时配额环 (Codex / Claude / Kimi / OpenCode)",
                        "Connected Provider Quota Rings (Codex / Claude / Kimi / OpenCode)",
                    )),
            )
            .children(self.provider_rings.iter().map(|ring| {
                let header = match ring.account_label.as_deref() {
                    Some(acct) => format!("{} ({acct})", ring.label),
                    None => ring.label.clone(),
                };
                let windows_el =
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .children(ring.windows.iter().map(|w| {
                            let win_label = if is_zh { &w.label_zh } else { &w.label_en };
                            let reset = w
                                .resets_at_unix_sec
                                .and_then(|ts| format_usage_reset_in(ts, now_unix_sec, is_zh))
                                .unwrap_or_else(|| {
                                    tr_str(&self.language_id, "实时", "Live").to_string()
                                });
                            let exhausted = w.used_percent >= 100.0
                                || w.tone() == UsageTone::Critical && w.remaining_percent <= 0.0;
                            self.render_progress_track(
                                &format!("{header} · {win_label}"),
                                &reset,
                                f64::from(w.used_percent),
                                exhausted,
                            )
                        }));
                windows_el
            }))
            .into_any_element()
    }

    fn render_exhausted_fallback_callout(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = &self.language_id;
        div()
            .w_full()
            .p(px(14.0))
            .rounded(px(12.0))
            .bg(ob.bg_control_hover())
            .border_1()
            .border_color(rgb(EXHAUSTED_DANGER_RED_HEX))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(pal.scaled_px(13.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(EXHAUSTED_DANGER_RED_HEX))
                    .child(tr_str(
                        lang,
                        "所有已启用模型配额已耗尽",
                        "All active model quotas are exhausted",
                    )),
            )
            .child(
                div()
                    .text_size(px(pal.scaled_px(12.0)))
                    .text_color(ob.text_secondary())
                    .child(tr_str(
                        lang,
                        "你可以开启超额用量、充值预充额度或连接其他订阅服务商继续会话。",
                        "Turn on Extra Usage, add prepaid credits, or connect another provider to keep coding without interruption.",
                    )),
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
                                    cx.emit(UsageDialogEvent::OpenBillingTopUp);
                                }),
                            )
                            .child(tr_str(lang, "充值额度", "Add Credits")),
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
                                    cx.emit(UsageDialogEvent::EnableExtraUsage);
                                }),
                            )
                            .child(tr_str(lang, "开启超额用量", "Turn on Extra Usage")),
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
                                    cx.emit(UsageDialogEvent::OpenConnectProvider);
                                }),
                            )
                            .child(tr_str(lang, "连接服务商", "Connect Provider")),
                    ),
            )
            .into_any_element()
    }
}

impl Render for UsageDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }
        let pal = self.palette;
        let ob = pal.openbot_palette();
        let lang = self.language_id.clone();
        let (width_px, height_px) = self.dialog_size.dimensions().unwrap_or((680, 600));
        let now_ms = chrono::Utc::now().timestamp_millis();
        let now_unix_sec = now_ms / 1_000;
        let exhausted = self.all_models_exhausted();
        let recommendation = self.recommended_switch_model();

        let mut body = div().flex_1().flex().flex_col().gap(px(12.0));

        if let Some(ref err) = self.error_message {
            body = body.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control_hover())
                    .text_size(px(pal.scaled_px(12.0)))
                    .text_color(ob.danger())
                    .child(err.clone()),
            );
        }

        if exhausted {
            body = body.child(self.render_exhausted_fallback_callout(cx));
        }

        if let Some(ref limits) = self.limits {
            body = body.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(12.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.frame_card_border())
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .text_color(ob.text_muted())
                                    .child(tr_str(
                                        &lang,
                                        "Fabushi 云端预充额度",
                                        "Fabushi Cloud Credit Balance",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(15.0)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(format_usd_micros(limits.credit_balance_micros)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(pal.scaled_px(11.0)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if limits.extra_usage_enabled {
                                        ob.success()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .child(if limits.extra_usage_enabled {
                                        tr_str(&lang, "超额用量：已开启", "Extra Usage: On")
                                    } else {
                                        tr_str(&lang, "超额用量：已关闭", "Extra Usage: Off")
                                    }),
                            )
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(pal.scaled_px(11.5)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|_, _, _, cx| {
                                            cx.emit(UsageDialogEvent::OpenBillingTopUp);
                                        }),
                                    )
                                    .child(tr_str(&lang, "充值 / 升级", "Top Up / Plans")),
                            ),
                    ),
            );
            if let Some(ref go) = limits.go {
                body = body.child(self.render_go_windows_section(go, now_ms));
            }
            if !limits.budgets.is_empty() {
                body = body.child(self.render_budget_tracks_section(&limits.budgets));
            }
        }

        if !self.provider_rings.is_empty() {
            body = body.child(self.render_provider_rings_section(now_unix_sec));
        }

        if let Some(rec) = recommendation {
            let pid = rec.provider_id.clone();
            let mid = rec.model_id.clone();
            body = body.child(
                div()
                    .w_full()
                    .p(px(12.0))
                    .rounded(px(12.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.frame_card_border())
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(12.5)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(format!(
                                        "{}: {}",
                                        tr_str(&lang, "推荐切换模型", "Recommended model"),
                                        rec.display_name
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(pal.scaled_px(11.5)))
                                    .text_color(ob.text_muted())
                                    .child(rec.reason),
                            ),
                    )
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
                                cx.listener(move |_, _, _, cx| {
                                    cx.emit(UsageDialogEvent::SwitchModel {
                                        provider_id: pid.clone(),
                                        model_id: mid.clone(),
                                    });
                                }),
                            )
                            .child(tr_str(&lang, "一键切换模型", "Switch model")),
                    ),
            );
        }

        div()
            .w(px(width_px as f32))
            .max_h(px(height_px as f32))
            .p(px(18.0))
            .rounded(px(14.0))
            .bg(ob.bg_canvas())
            .border_1()
            .border_color(ob.border_strong())
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(pal.scaled_px(16.0)))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(&lang, "实时用量与配额", "Usage & Quotas")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(pal.scaled_px(12.0)))
                                    .text_color(ob.text_primary())
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.refresh_from_server(cx);
                                            cx.emit(UsageDialogEvent::Refresh);
                                        }),
                                    )
                                    .child(tr_str(&lang, "刷新", "Refresh")),
                            )
                            .child(
                                div()
                                    .p(px(6.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.close();
                                            cx.emit(UsageDialogEvent::Close);
                                            cx.notify();
                                        }),
                                    )
                                    .child(tg_icon_rgba(IconName::Close, 14.0, ob.text_primary())),
                            ),
                    ),
            )
            .child(body)
            .into_any_element()
    }
}
