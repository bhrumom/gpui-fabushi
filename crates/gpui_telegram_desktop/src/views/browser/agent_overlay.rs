//! Live Fabushi Agent Cursor Highlight & Actionable Takeover / JS Dialog / Permission Overlay.
//!
//! Renders:
//! 1. A sleek, non-intrusive visual agent cursor ring + floating concise action label pill at
//!    `(x, y)` inside the browser canvas while the active space is agent-controlled (automatically
//!    hidden on user takeover or while browsing `我的空间`).
//! 2. Crisp, actionable top-of-viewport banners for every `TakeoverReason` (`Login`, `Payment`,
//!    `Captcha`, `DomainApproval`, `SensitiveAction`), manual user takeover, pending JS dialogs,
//!    and site permissions—complete with 1-click 「我已完成，交回 Agent」 / 「同意 / 取消」
//!    actions and a subtle local-only login privacy badge.

use std::collections::HashMap;

use bot_browser::engine::{host_of, DialogKind, PermissionDecision, PermissionKind};
use bot_browser::{BrowserControlMode, TakeoverReason};
use browser_policy::BrowserPermissionPromptReason;
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::browser_session::OriginApprovalDecision;

use crate::theme::openbot_palette::OpenBotPalette;
use crate::theme::TdesktopThemePalette;
use crate::views::browser::design_mode::contain_draw_rect;
use crate::views::browser::engine_surface::compute_surface_draw_rect;
use crate::views::browser::openbot_browser_chrome::{openbot_browser_icon, OpenBotBrowserIcon};
use crate::views::browser::task_spaces::format_concise_action_pill;
use crate::views::browser::workspace::BrowserWorkspace;
use crate::views::browser::BrowserEngineKind;

/// Live page-space cursor highlight and concise action label for an agent-controlled session.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentCursorState {
    pub session_id: String,
    pub x: f32,
    pub y: f32,
    pub action_label: String,
    pub visible: bool,
    pub updated_at_ms: u64,
}

/// Canvas-local pixel coordinates for rendering the cursor ring and floating action pill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedCursorPx {
    pub cursor_left: f32,
    pub cursor_top: f32,
    pub pill_left: f32,
    pub pill_top: f32,
    pub flipped_left: bool,
    pub flipped_up: bool,
}

/// Projects page CSS coordinates `(css_x, css_y)` into canvas-local pixel coordinates inside the
/// drawn page rectangle `(draw_x, draw_y, draw_w, draw_h)`, clamping safely inside the viewport
/// and flipping the floating action pill when near the right or bottom edge.
#[allow(clippy::too_many_arguments)]
pub fn project_cursor_to_canvas_px(
    css_x: f32,
    css_y: f32,
    canvas_w: f32,
    canvas_h: f32,
    css_vp_w: f32,
    css_vp_h: f32,
    draw_x: f32,
    draw_y: f32,
    draw_w: f32,
    draw_h: f32,
) -> Option<ProjectedCursorPx> {
    if !css_x.is_finite()
        || !css_y.is_finite()
        || !canvas_w.is_finite()
        || !canvas_h.is_finite()
        || !css_vp_w.is_finite()
        || !css_vp_h.is_finite()
        || !draw_w.is_finite()
        || !draw_h.is_finite()
        || css_x < 0.0
        || css_y < 0.0
        || canvas_w < 16.0
        || canvas_h < 16.0
        || css_vp_w < 1.0
        || css_vp_h < 1.0
        || draw_w < 1.0
        || draw_h < 1.0
    {
        return None;
    }

    let raw_x = draw_x + (css_x / css_vp_w) * draw_w;
    let raw_y = draw_y + (css_y / css_vp_h) * draw_h;
    let cursor_left = raw_x.clamp(12.0, (canvas_w - 12.0).max(12.0));
    let cursor_top = raw_y.clamp(12.0, (canvas_h - 12.0).max(12.0));

    let est_pill_w = 180.0_f32;
    let est_pill_h = 26.0_f32;
    let flipped_left = cursor_left + 16.0 + est_pill_w > canvas_w - 8.0;
    let flipped_up = cursor_top + 14.0 + est_pill_h > canvas_h - 8.0;

    let pill_left = if flipped_left {
        (cursor_left - est_pill_w - 14.0).max(8.0)
    } else {
        (cursor_left + 16.0).min((canvas_w - est_pill_w - 8.0).max(8.0))
    };
    let pill_top = if flipped_up {
        (cursor_top - est_pill_h - 14.0).max(8.0)
    } else {
        (cursor_top + 14.0).min((canvas_h - est_pill_h - 8.0).max(8.0))
    };

    Some(ProjectedCursorPx {
        cursor_left,
        cursor_top,
        pill_left,
        pill_top,
        flipped_left,
        flipped_up,
    })
}

/// Pure-logic state container for live agent cursors across parallel browser sessions.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentOverlayState {
    pub cursors_by_session: HashMap<String, AgentCursorState>,
}

impl AgentOverlayState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates cursor coordinates and concise action label from `ActionStatusUpdated`.
    /// Automatically hides the cursor whenever the session is NOT under active agent control.
    #[allow(clippy::too_many_arguments)]
    pub fn update_action_status(
        &mut self,
        session_id: &str,
        label: &str,
        x: Option<f64>,
        y: Option<f64>,
        is_agent_controlled: bool,
        is_zh: bool,
        now_ms: u64,
    ) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        if !is_agent_controlled {
            self.hide_cursor(sid);
            return;
        }

        let pill = format_concise_action_pill(label, is_zh);
        match (x, y) {
            (Some(px), Some(py))
                if px.is_finite() && py.is_finite() && px >= 0.0 && py >= 0.0 =>
            {
                self.cursors_by_session.insert(
                    sid.to_string(),
                    AgentCursorState {
                        session_id: sid.to_string(),
                        x: px as f32,
                        y: py as f32,
                        action_label: pill,
                        visible: true,
                        updated_at_ms: now_ms,
                    },
                );
            }
            _ => {
                if let Some(existing) = self.cursors_by_session.get_mut(sid) {
                    existing.action_label = pill;
                    existing.updated_at_ms = now_ms;
                }
            }
        }
    }

    /// Synchronizes cursor visibility with control-mode transitions.
    /// Automatically hides the cursor on user takeover, takeover wait, or idle.
    pub fn on_control_mode_changed(&mut self, session_id: &str, mode: &BrowserControlMode) {
        if !matches!(mode, BrowserControlMode::AiControlling { .. }) {
            self.hide_cursor(session_id);
        }
    }

    pub fn hide_cursor(&mut self, session_id: &str) {
        if let Some(cursor) = self.cursors_by_session.get_mut(session_id.trim()) {
            cursor.visible = false;
        }
    }

    pub fn clear_session(&mut self, session_id: &str) {
        self.cursors_by_session.remove(session_id.trim());
    }

    /// Returns the active cursor to render ONLY when the viewed space is agent-controlled
    /// (`BrowserControlMode::AiControlling`) and NOT the user's personal `我的空间`.
    pub fn visible_cursor_for_session(
        &self,
        session_id: &str,
        control_mode: &BrowserControlMode,
        is_user_space_active: bool,
    ) -> Option<&AgentCursorState> {
        if is_user_space_active || !matches!(control_mode, BrowserControlMode::AiControlling { .. })
        {
            return None;
        }
        self.cursors_by_session
            .get(session_id.trim())
            .filter(|c| c.visible)
    }
}

// ============================================================================
// Pure-Logic Takeover / JS Dialog / Permission Banner Models & Formatters
// ============================================================================

/// Structured display model for the top-of-viewport Human Takeover Banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeoverOverlayBannerModel {
    pub code: &'static str,
    pub accent_rgb: u32,
    pub badge: String,
    pub title: String,
    pub explanation: String,
    pub primary_action_label: String,
    pub secondary_action_label: Option<String>,
    pub local_privacy_badge: Option<String>,
    pub show_login_import_cta: bool,
}

fn short_origin_host(origin: &str) -> String {
    let trimmed = origin.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let host = host_of(trimmed);
    if host.is_empty() {
        trimmed.to_string()
    } else {
        host
    }
}

fn local_only_login_privacy_badge(is_zh: bool) -> String {
    if is_zh {
        "仅本机登录态 · 零云端上传".to_string()
    } else {
        "Local-only session · Zero cloud upload".to_string()
    }
}

/// Formats a crisp, actionable top-of-viewport takeover banner for every `TakeoverReason`.
pub fn format_takeover_overlay_banner(
    reason: &TakeoverReason,
    is_zh: bool,
) -> TakeoverOverlayBannerModel {
    let resume_cta = if is_zh {
        "我已完成，交回 Agent".to_string()
    } else {
        "I'm done — Hand back to Agent".to_string()
    };

    match reason {
        TakeoverReason::Login {
            origin,
            signal,
            vault_available,
        } => {
            let host = short_origin_host(origin);
            let target = if host.is_empty() {
                if is_zh { "当前网站" } else { "this site" }
            } else {
                host.as_str()
            };
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: 0xF59E0B,
                badge: if is_zh { "登录接管" } else { "Login Takeover" }.to_string(),
                title: if is_zh {
                    format!("请在 {target} 完成登录或二次验证")
                } else {
                    format!("Sign in on {target} to continue")
                },
                explanation: if is_zh {
                    if *vault_available {
                        format!(
                            "触发原因：{signal}。你可直接在下方网页登录、从本地密码库填入或一键导入本机浏览器登录态，完成后点击「我已完成，交回 Agent」。"
                        )
                    } else {
                        format!(
                            "触发原因：{signal}。Fabushi 不会替你输入密码或验证码；请亲自完成登录，或一键导入本机浏览器登录态，完成后交回 Agent。"
                        )
                    }
                } else if *vault_available {
                    format!(
                        "Reason: {signal}. Sign in directly below, use your local vault, or import local browser logins, then hand control back to the Agent."
                    )
                } else {
                    format!(
                        "Reason: {signal}. Complete login or 2FA below (or import local browser logins), then hand control back to the Agent."
                    )
                },
                primary_action_label: resume_cta,
                secondary_action_label: Some(if is_zh {
                    "导入本机浏览器登录态".to_string()
                } else {
                    "Import Local Logins".to_string()
                }),
                local_privacy_badge: Some(local_only_login_privacy_badge(is_zh)),
                show_login_import_cta: true,
            }
        }
        TakeoverReason::Payment { origin, signal } => {
            let host = short_origin_host(origin);
            let target = if host.is_empty() {
                if is_zh { "当前结账页" } else { "checkout" }
            } else {
                host.as_str()
            };
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: 0xEF4444,
                badge: if is_zh {
                    "支付安全接管"
                } else {
                    "Payment Safety"
                }
                .to_string(),
                title: if is_zh {
                    format!("检测到 {target} 支付/结账操作，已暂停 Agent")
                } else {
                    format!("Payment detected on {target} — Agent paused")
                },
                explanation: if is_zh {
                    format!(
                        "触发原因：{signal}。Fabushi 严禁代为支付或填写银行卡，请亲自核对金额并完成操作，完成后交回 Agent。"
                    )
                } else {
                    format!(
                        "Reason: {signal}. Fabushi never submits payments or card details automatically. Review and complete checkout yourself, then hand back to Agent."
                    )
                },
                primary_action_label: resume_cta,
                secondary_action_label: None,
                local_privacy_badge: Some(local_only_login_privacy_badge(is_zh)),
                show_login_import_cta: false,
            }
        }
        TakeoverReason::Captcha { origin, signal } => {
            let host = short_origin_host(origin);
            let target = if host.is_empty() {
                if is_zh { "当前页面" } else { "this page" }
            } else {
                host.as_str()
            };
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: 0x8B5CF6,
                badge: if is_zh {
                    "人机验证接管"
                } else {
                    "CAPTCHA Verification"
                }
                .to_string(),
                title: if is_zh {
                    format!("请亲自完成 {target} 的人机验证")
                } else {
                    format!("Complete the CAPTCHA on {target}")
                },
                explanation: if is_zh {
                    format!(
                        "触发原因：{signal}。Fabushi 严格遵守站点验证规则，请你在下方页面亲自完成验证后交回 Agent。"
                    )
                } else {
                    format!(
                        "Reason: {signal}. Fabushi never bypasses CAPTCHAs. Complete the verification below and hand control back to the Agent."
                    )
                },
                primary_action_label: resume_cta,
                secondary_action_label: None,
                local_privacy_badge: None,
                show_login_import_cta: false,
            }
        }
        TakeoverReason::DomainApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => {
            let target = if !host.trim().is_empty() {
                host.trim()
            } else {
                origin.trim()
            };
            let warn = display_warning
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: if warn.is_some() { 0xEF4444 } else { 0x3B82F6 },
                badge: if is_zh { "域名授权" } else { "Domain Approval" }.to_string(),
                title: if is_zh {
                    format!("Agent 请求访问新域名：{target}")
                } else {
                    format!("Agent requested access to {target}")
                },
                explanation: if let Some(w) = warn {
                    if is_zh {
                        format!("安全告警：{w}。请仔细核实域名 {target} 后再同意放行。")
                    } else {
                        format!("Security warning: {w}. Verify {target} carefully before allowing.")
                    }
                } else if *is_loopback {
                    if is_zh {
                        format!("本机回环开发服务 {target} 需要你确认放行，私网与云元数据地址始终拦截。")
                    } else {
                        format!("Localhost dev service {target} requires confirmation. Private networks and IMDS remain blocked.")
                    }
                } else if is_zh {
                    format!("首次访问 {target}，请在下方确认放行，或在核对后点击「我已完成，交回 Agent」。")
                } else {
                    format!("First visit to {target}. Approve below or review and hand back to the Agent.")
                },
                primary_action_label: resume_cta,
                secondary_action_label: None,
                local_privacy_badge: None,
                show_login_import_cta: false,
            }
        }
        TakeoverReason::SensitiveAction {
            origin,
            description,
        } => {
            let host = short_origin_host(origin);
            let target = if host.is_empty() {
                if is_zh { "当前页面" } else { "this page" }
            } else {
                host.as_str()
            };
            if let Some(perm_reason) = BrowserPermissionPromptReason::from_alias(description) {
                let label = perm_reason.display_label(is_zh);
                let is_chooser = perm_reason.is_device_chooser();
                return TakeoverOverlayBannerModel {
                    code: reason.code(),
                    accent_rgb: if is_chooser { 0x8B5CF6 } else { 0xF59E0B },
                    badge: if is_chooser {
                        if is_zh { "硬件设备选择" } else { "Device Chooser" }
                    } else if perm_reason == BrowserPermissionPromptReason::ManualTakeover {
                        if is_zh { "你已接管" } else { "Manual Control" }
                    } else if is_zh {
                        "站点权限接管"
                    } else {
                        "Site Permission"
                    }
                    .to_string(),
                    title: if is_zh {
                        format!("{target} 触发「{label}」，已交由你处理")
                    } else {
                        format!("{target} requested {label} — handed to you")
                    },
                    explanation: if is_zh {
                        format!(
                            "原因码：{}。Fabushi 严禁代为授予浏览器权限或选择外设；请在下方页面亲自选择或拒绝，完成后点击「我已完成，交回 Agent」。",
                            perm_reason.as_key()
                        )
                    } else {
                        format!(
                            "Reason ({}): {}",
                            perm_reason.as_key(),
                            perm_reason.agent_guidance()
                        )
                    },
                    primary_action_label: resume_cta,
                    secondary_action_label: None,
                    local_privacy_badge: Some(local_only_login_privacy_badge(is_zh)),
                    show_login_import_cta: false,
                };
            }
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: 0xF97316,
                badge: if is_zh {
                    "敏感操作确认"
                } else {
                    "Sensitive Action"
                }
                .to_string(),
                title: if is_zh {
                    format!("请确认 {target} 上的敏感操作")
                } else {
                    format!("Confirm sensitive action on {target}")
                },
                explanation: if is_zh {
                    format!("{description}。请在下方实时页面亲自核对并执行，完成后交回 Agent。")
                } else {
                    format!("{description}. Verify and perform the action below, then hand control back to the Agent.")
                },
                primary_action_label: resume_cta,
                secondary_action_label: None,
                local_privacy_badge: Some(local_only_login_privacy_badge(is_zh)),
                show_login_import_cta: false,
            }
        }
        TakeoverReason::UserAssist {
            origin,
            description,
        } => {
            let host = short_origin_host(origin);
            let target = if host.is_empty() {
                if is_zh { "当前页面" } else { "this page" }
            } else {
                host.as_str()
            };
            TakeoverOverlayBannerModel {
                code: reason.code(),
                accent_rgb: 0x3B82F6,
                badge: if is_zh {
                    "助手请求协助"
                } else {
                    "Assistant Handoff"
                }
                .to_string(),
                title: if is_zh {
                    format!("助手请你协助操作 {target}")
                } else {
                    format!("Assistant needs your help on {target}")
                },
                explanation: if is_zh {
                    format!("{description}。请在下方实时页面完成后点击「我已完成」，助手将继续执行。")
                } else {
                    format!("{description}. Complete this step in the live page below, then click I'm Done so the assistant can continue.")
                },
                primary_action_label: resume_cta,
                secondary_action_label: None,
                local_privacy_badge: None,
                show_login_import_cta: false,
            }
        }
    }
}

/// Formats a compact banner when the user manually clicked 「接管」 on an Agent TaskSpace.
pub fn format_manual_takeover_banner(space_name: &str, is_zh: bool) -> TakeoverOverlayBannerModel {
    let clean_name = if space_name.trim().is_empty() {
        if is_zh { "当前任务空间" } else { "this TaskSpace" }
    } else {
        space_name.trim()
    };
    TakeoverOverlayBannerModel {
        code: "USER_TAKEOVER",
        accent_rgb: 0x6366F1,
        badge: if is_zh { "你已接管" } else { "Manual Control" }.to_string(),
        title: if is_zh {
            format!("正在手动控制「{clean_name}」（Agent 已暂停）")
        } else {
            format!("Manual control active on \"{clean_name}\" (Agent paused)")
        },
        explanation: if is_zh {
            "你可以自由点击、登录或调整页面状态；完成后一键交回 Agent 继续执行。".to_string()
        } else {
            "Interact freely with the page; click below when ready to hand control back to the Agent."
                .to_string()
        },
        primary_action_label: if is_zh {
            "我已完成，交回 Agent".to_string()
        } else {
            "I'm done — Hand back to Agent".to_string()
        },
        secondary_action_label: None,
        local_privacy_badge: Some(local_only_login_privacy_badge(is_zh)),
        show_login_import_cta: false,
    }
}

/// Formats an explicit action-needed banner when the active browser tab is in
/// `BrowserControlMode::WaitingForTakeover` without a structured `TakeoverReason` payload.
pub fn format_waiting_takeover_banner(
    origin_or_url: &str,
    reason_text: &str,
    is_zh: bool,
) -> TakeoverOverlayBannerModel {
    let host = short_origin_host(origin_or_url);
    let target = if host.is_empty() {
        if is_zh { "当前页面" } else { "this page" }
    } else {
        host.as_str()
    };
    let clean_reason = reason_text.trim();
    TakeoverOverlayBannerModel {
        code: "WAITING_FOR_TAKEOVER",
        accent_rgb: 0xF59E0B,
        badge: if is_zh { "等待你操作" } else { "Action needed" }.to_string(),
        title: if is_zh {
            format!("请在 {target} 上完成操作")
        } else {
            format!("Complete the step on {target}")
        },
        explanation: if !clean_reason.is_empty() {
            if is_zh {
                format!("{clean_reason}。完成后点击「我已完成」，助手将继续执行。")
            } else {
                format!("{clean_reason}. Click 'I'm done' once finished so the assistant can continue.")
            }
        } else if is_zh {
            "请先在下方网页完成登录、验证或确认操作，完成后点击「我已完成」，助手将继续执行。"
                .to_string()
        } else {
            "Finish signing in, verifying, or confirming in the page below, then click 'I'm done' so the assistant can continue."
                .to_string()
        },
        primary_action_label: if is_zh {
            "我已完成，交回 Agent".to_string()
        } else {
            "I'm done — Hand back to Agent".to_string()
        },
        secondary_action_label: None,
        local_privacy_badge: None,
        show_login_import_cta: false,
    }
}

/// Resolves the canonical top-of-viewport takeover prompt banner model shared by both the
/// Right Side Panel Browser and the full `BrowserWorkspace`.
///
/// Guarantees that ANY `BrowserControlMode::WaitingForTakeover` state renders a visible,
/// actionable prompt box even when `structured_reason` is absent (for example after tab
/// switches or non-policy takeover calls), while avoiding duplication with a visible
/// `DomainApproval` banner.
pub fn resolve_browser_takeover_banner_model(
    control_mode: &BrowserControlMode,
    structured_reason: Option<&TakeoverReason>,
    current_url: &str,
    active_space_name: &str,
    is_user_space_active: bool,
    has_pending_domain_approval: bool,
    is_zh: bool,
) -> Option<TakeoverOverlayBannerModel> {
    let raw_waiting_reason = match control_mode {
        BrowserControlMode::WaitingForTakeover { reason } => Some(reason.trim()),
        _ => None,
    };

    if let Some(reason) = structured_reason {
        if has_pending_domain_approval && matches!(reason, TakeoverReason::DomainApproval { .. }) {
            return None;
        }
        let mut model = format_takeover_overlay_banner(reason, is_zh);
        if let Some(extra) = raw_waiting_reason.filter(|s| !s.is_empty()) {
            let is_machine_prefix = extra.starts_with("PAYMENT_REQUIRED:")
                || extra.starts_with("CAPTCHA_CHALLENGE:")
                || extra.starts_with("AUTH_REQUIRED:")
                || extra.starts_with("SENSITIVE_ACTION:")
                || extra.starts_with("DOMAIN_APPROVAL:");
            if !is_machine_prefix && !model.explanation.contains(extra) {
                model.explanation = if is_zh {
                    format!("{extra}（{}）", model.explanation)
                } else {
                    format!("{extra} ({})", model.explanation)
                };
            }
        }
        return Some(model);
    }

    if let Some(reason) = raw_waiting_reason {
        return Some(format_waiting_takeover_banner(current_url, reason, is_zh));
    }

    if !is_user_space_active && matches!(control_mode, BrowserControlMode::UserTakeover { .. }) {
        return Some(format_manual_takeover_banner(active_space_name, is_zh));
    }

    None
}

/// Structured display model for the top-of-viewport JS Dialog banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsDialogBannerModel {
    pub badge: String,
    pub title: String,
    pub message: String,
    pub accept_label: String,
    pub cancel_label: Option<String>,
    pub is_leave_warning: bool,
}

/// Formats a pending JS `alert`/`confirm`/`prompt`/`beforeunload` dialog for the top banner.
pub fn format_js_dialog_banner(
    origin: &str,
    kind: DialogKind,
    message: &str,
    is_zh: bool,
) -> JsDialogBannerModel {
    let host = short_origin_host(origin);
    let source = if host.is_empty() {
        if is_zh { "当前页面" } else { "This page" }
    } else {
        host.as_str()
    };

    let (badge, title, accept_label, cancel_label) = match (kind, is_zh) {
        (DialogKind::Alert, true) => (
            "页面提示 (alert)",
            format!("{source} 弹出提示框"),
            "同意",
            None,
        ),
        (DialogKind::Alert, false) => (
            "Page Alert",
            format!("{source} shows an alert"),
            "Accept",
            None,
        ),
        (DialogKind::Confirm, true) => (
            "页面确认 (confirm)",
            format!("{source} 请求你的确认"),
            "同意",
            Some("取消"),
        ),
        (DialogKind::Confirm, false) => (
            "Page Confirm",
            format!("{source} asks for confirmation"),
            "Accept",
            Some("Cancel"),
        ),
        (DialogKind::Prompt, true) => (
            "页面输入 (prompt)",
            format!("{source} 请求输入文本"),
            "同意",
            Some("取消"),
        ),
        (DialogKind::Prompt, false) => (
            "Page Prompt",
            format!("{source} asks for input"),
            "Accept",
            Some("Cancel"),
        ),
        (DialogKind::Leave, true) => (
            "离开确认",
            format!("确认离开 {source} 吗？"),
            "同意离开",
            Some("取消"),
        ),
        (DialogKind::Leave, false) => (
            "Leave Site",
            format!("Leave {source}?"),
            "Leave",
            Some("Cancel"),
        ),
    };

    let body = if message.trim().is_empty() {
        if kind == DialogKind::Leave {
            if is_zh {
                "系统可能不会保存你所做的更改。".to_string()
            } else {
                "Changes you made may not be saved.".to_string()
            }
        } else if is_zh {
            "页面正等待对话框响应。".to_string()
        } else {
            "The page is waiting for a dialog response.".to_string()
        }
    } else {
        message.trim().to_string()
    };

    JsDialogBannerModel {
        badge: badge.to_string(),
        title,
        message: body,
        accept_label: accept_label.to_string(),
        cancel_label: cancel_label.map(ToString::to_string),
        is_leave_warning: kind == DialogKind::Leave,
    }
}

/// Structured display model for a site permission request banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionBannerModel {
    pub badge: String,
    pub message: String,
    pub allow_label: String,
    pub deny_label: String,
    pub waiting_note: Option<String>,
}

/// Formats a site permission banner (`Camera`, `Microphone`, `Location`, `Notifications`, `ClipboardRead`).
pub fn format_permission_banner(
    origin: &str,
    kinds: &[PermissionKind],
    waiting_count: usize,
    is_zh: bool,
) -> PermissionBannerModel {
    let host = short_origin_host(origin);
    let source = if host.is_empty() {
        if is_zh { "当前网站" } else { "This site" }
    } else {
        host.as_str()
    };
    let perm_names: Vec<&'static str> = kinds
        .iter()
        .map(|k| match (k, is_zh) {
            (PermissionKind::Camera, true) => "摄像头",
            (PermissionKind::Camera, false) => "camera",
            (PermissionKind::Microphone, true) => "麦克风",
            (PermissionKind::Microphone, false) => "microphone",
            (PermissionKind::Location, true) => "位置信息",
            (PermissionKind::Location, false) => "location",
            (PermissionKind::Notifications, true) => "通知",
            (PermissionKind::Notifications, false) => "notifications",
            (PermissionKind::ClipboardRead, true) => "读取剪贴板",
            (PermissionKind::ClipboardRead, false) => "clipboard read",
        })
        .collect();
    let joined = if perm_names.is_empty() {
        if is_zh { "设备权限".to_string() } else { "device permissions".to_string() }
    } else if is_zh {
        perm_names.join("、")
    } else {
        perm_names.join(" and ")
    };

    PermissionBannerModel {
        badge: if is_zh { "站点权限" } else { "Site Permission" }.to_string(),
        message: if is_zh {
            format!("{source} 请求使用：{joined}")
        } else {
            format!("{source} wants to use your {joined}")
        },
        allow_label: if is_zh { "同意" } else { "Allow" }.to_string(),
        deny_label: if is_zh { "取消" } else { "Cancel" }.to_string(),
        waiting_note: (waiting_count > 0).then(|| {
            if is_zh {
                format!("另有 {waiting_count} 项权限请求待处理")
            } else {
                format!("{waiting_count} more permission request(s) waiting")
            }
        }),
    }
}

/// Maps a CEF `PermissionKind` to its canonical 18-reason `BrowserPermissionPromptReason`.
pub const fn permission_kind_to_reason(kind: PermissionKind) -> BrowserPermissionPromptReason {
    match kind {
        PermissionKind::Camera => BrowserPermissionPromptReason::Camera,
        PermissionKind::Microphone => BrowserPermissionPromptReason::Microphone,
        PermissionKind::Location => BrowserPermissionPromptReason::Location,
        PermissionKind::Notifications => BrowserPermissionPromptReason::Notifications,
        PermissionKind::ClipboardRead => BrowserPermissionPromptReason::Clipboard,
    }
}

/// Fine-grained 18-reason Permission / Hardware Device Chooser overlay banner model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionReasonBannerModel {
    pub reason_keys: Vec<&'static str>,
    pub is_device_chooser: bool,
    pub accent_rgb: u32,
    pub badge: String,
    pub title: String,
    pub message: String,
    pub agent_guidance: String,
    pub allow_label: String,
    pub deny_label: String,
    pub waiting_note: Option<String>,
}

/// Formats a fine-grained Permission / Device Chooser banner covering all 18 canonical
/// [`BrowserPermissionPromptReason`] variants (`notifications`, `location`, `camera`, `microphone`,
/// `pan_tilt_zoom_microphone`, `midi`, `bluetooth`, `usb`, `serial`, `hid`, `protocol_handler`,
/// `clipboard`, `local_network_access`, `storage_access`, `window_management`, `local_fonts`,
/// `permission_prompt`, `manual_takeover`).
pub fn format_permission_reason_banner(
    origin: &str,
    reasons: &[BrowserPermissionPromptReason],
    waiting_count: usize,
    is_zh: bool,
) -> PermissionReasonBannerModel {
    let host = short_origin_host(origin);
    let source = if host.is_empty() {
        if is_zh { "当前网站" } else { "This site" }
    } else {
        host.as_str()
    };

    let effective: Vec<BrowserPermissionPromptReason> = if reasons.is_empty() {
        vec![BrowserPermissionPromptReason::PermissionPrompt]
    } else {
        let mut deduped = Vec::with_capacity(reasons.len());
        for &r in reasons {
            if !deduped.contains(&r) {
                deduped.push(r);
            }
        }
        deduped
    };

    let primary = effective[0];
    let is_device_chooser = effective.iter().any(|r| r.is_device_chooser());
    let is_manual = effective
        .iter()
        .all(|r| *r == BrowserPermissionPromptReason::ManualTakeover);
    let accent_rgb = if is_device_chooser {
        0x8B5CF6
    } else if is_manual {
        0x6366F1
    } else {
        0xF59E0B
    };

    let reason_keys: Vec<&'static str> = effective.iter().map(|r| r.as_key()).collect();
    let labels: Vec<&'static str> = effective.iter().map(|r| r.display_label(is_zh)).collect();
    let joined = if is_zh {
        labels.join("、")
    } else {
        labels.join(" and ")
    };

    let badge = if is_device_chooser {
        if is_zh { "硬件设备选择" } else { "Device Chooser" }
    } else if is_manual {
        if is_zh { "用户手动接管" } else { "Manual Control" }
    } else if is_zh {
        "站点权限"
    } else {
        "Site Permission"
    }
    .to_string();

    let title = if is_device_chooser {
        if is_zh {
            format!("{source} 请求选择外设：{joined}")
        } else {
            format!("{source} opened {joined}")
        }
    } else if is_manual {
        if is_zh {
            format!("{source} 已切换为用户手动控制")
        } else {
            format!("Manual control active on {source}")
        }
    } else if is_zh {
        format!("{source} 请求使用：{joined}")
    } else {
        format!("{source} wants to use: {joined}")
    };

    let message = if is_device_chooser {
        if is_zh {
            format!(
                "Agent 已自动暂停并交权（{}）：请亲自在浏览器中选择或取消外设授权，完成后交回 Agent。",
                reason_keys.join(", ")
            )
        } else {
            format!(
                "Agent paused ({}): select or cancel the hardware device directly, then hand control back.",
                reason_keys.join(", ")
            )
        }
    } else if is_manual {
        if is_zh {
            "你当前持有该任务空间的控制权；Agent 不会自行抢占。".to_string()
        } else {
            "You hold active control of this TaskSpace; the Agent will wait until you hand back."
                .to_string()
        }
    } else if is_zh {
        format!(
            "权限原因（{}）：Fabushi 不会替你自动授予浏览器权限，请确认是否允许。",
            reason_keys.join(", ")
        )
    } else {
        format!(
            "Permission ({}): Fabushi never auto-grants browser permissions; choose Allow or Cancel.",
            reason_keys.join(", ")
        )
    };

    PermissionReasonBannerModel {
        reason_keys,
        is_device_chooser,
        accent_rgb,
        badge,
        title,
        message,
        agent_guidance: primary.agent_guidance().to_string(),
        allow_label: if is_zh { "同意" } else { "Allow" }.to_string(),
        deny_label: if is_zh { "取消" } else { "Cancel" }.to_string(),
        waiting_note: (waiting_count > 0).then(|| {
            if is_zh {
                format!("另有 {waiting_count} 项权限请求待处理")
            } else {
                format!("{waiting_count} more permission request(s) waiting")
            }
        }),
    }
}

/// Parses raw snake_case keys or W3C/Chromium aliases into [`PermissionReasonBannerModel`].
pub fn format_permission_reason_banner_from_keys(
    origin: &str,
    reason_keys: &[&str],
    waiting_count: usize,
    is_zh: bool,
) -> PermissionReasonBannerModel {
    let parsed: Vec<BrowserPermissionPromptReason> = reason_keys
        .iter()
        .filter_map(|k| BrowserPermissionPromptReason::from_alias(k))
        .collect();
    format_permission_reason_banner(origin, &parsed, waiting_count, is_zh)
}

// ============================================================================
// BrowserWorkspace GPUI Renderers (Live Agent Cursor + Top Actionable Banners)
// ============================================================================

impl BrowserWorkspace {
    /// Projects and renders the sleek visual Fabushi agent cursor ring + floating action pill
    /// inside the browser canvas. Automatically hidden on user takeover or in `我的空间`.
    pub(crate) fn render_agent_cursor_overlay(
        &self,
        ob: &OpenBotPalette,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let mode = self.control_mode();
        let cursor = self.agent_overlay.visible_cursor_for_session(
            &self.active_session_id,
            &mode,
            self.task_spaces.is_user_space_active(),
        )?;

        let projected = if self.active_engine == BrowserEngineKind::CefEngine {
            let surf = self.cef_surface.as_ref()?.read(cx);
            let bounds = surf.viewport_bounds()?;
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let cef_tab = self.active_cef_tab_state();
            let device = cef_tab.as_ref().and_then(|t| t.device.as_ref());
            let (draw_x, draw_y, draw_w, draw_h, css_w, css_h) = if device.is_some() {
                compute_surface_draw_rect(bw, bh, device)
            } else {
                let (vp_w, vp_h) = cef_tab
                    .as_ref()
                    .map(|t| t.viewport_pt)
                    .filter(|(w, h)| w.is_finite() && h.is_finite() && *w >= 1.0 && *h >= 1.0)
                    .unwrap_or((bw, bh));
                (0.0, 0.0, bw, bh, vp_w, vp_h)
            };
            project_cursor_to_canvas_px(
                cursor.x, cursor.y, bw, bh, css_w, css_h, draw_x, draw_y, draw_w, draw_h,
            )?
        } else {
            let (bounds, img_sz, vp_sz) = self.cdp_surface_geometry(cx)?;
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let (draw_x, draw_y, draw_w, draw_h) = contain_draw_rect(bw, bh, img_sz);
            project_cursor_to_canvas_px(
                cursor.x,
                cursor.y,
                bw,
                bh,
                vp_sz.0.max(1) as f32,
                vp_sz.1.max(1) as f32,
                draw_x,
                draw_y,
                draw_w,
                draw_h,
            )?
        };

        let accent = ob.accent();
        let pill_bg = if ob.scheme.is_dark() {
            Rgba {
                r: 0.11,
                g: 0.12,
                b: 0.15,
                a: 0.92,
            }
        } else {
            Rgba {
                r: 0.99,
                g: 0.99,
                b: 1.0,
                a: 0.94,
            }
        };

        Some(
            div()
                .id("fabushi-agent-cursor-overlay")
                .absolute()
                .inset_0()
                // Concentric visual cursor ring at (cursor_left, cursor_top)
                .child(
                    div()
                        .absolute()
                        .left(px(projected.cursor_left - 14.0))
                        .top(px(projected.cursor_top - 14.0))
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .bg(TdesktopThemePalette::rgba_with_alpha(0x3B82F6, 0.16))
                        .border_2()
                        .border_color(accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w(px(7.0))
                                .h(px(7.0))
                                .rounded_full()
                                .bg(accent),
                        ),
                )
                // Sleek floating action label pill
                .child(
                    div()
                        .id("fabushi-agent-cursor-pill")
                        .absolute()
                        .left(px(projected.pill_left))
                        .top(px(projected.pill_top))
                        .max_w(px(196.0))
                        .h(px(24.0))
                        .px(px(9.0))
                        .rounded_full()
                        .bg(pill_bg)
                        .border_1()
                        .border_color(TdesktopThemePalette::rgba_with_alpha(0x3B82F6, 0.55))
                        .shadow_md()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::Sparkles,
                            11.0,
                            accent,
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_primary())
                                .child(cursor.action_label.clone()),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Renders crisp, actionable Human Takeover, Domain Approval, and Pending JS Dialog banners
    /// at the top of the browser viewport.
    pub(crate) fn render_agent_takeover_and_dialog_banners(
        &self,
        ob: &OpenBotPalette,
        is_zh: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let has_apr = self.pending_domain_approval.is_some();
        let control_mode = self.control_mode();
        let takeover_model = resolve_browser_takeover_banner_model(
            &control_mode,
            self.active_takeover_reason.as_ref(),
            &self.current_url,
            &self.task_spaces.active_space().name,
            self.task_spaces.is_user_space_active(),
            has_apr,
            is_zh,
        );
        let cef_tab = self.active_cef_tab_state();
        let open_js_dialog = cef_tab
            .as_ref()
            .and_then(|t| t.prompts.dialog.open().map(|d| (t.id, d.clone())));
        let open_permission = cef_tab.as_ref().and_then(|t| {
            t.prompts
                .permission
                .active()
                .map(|q| (t.id, q.request.clone(), t.prompts.permission.waiting_count()))
        });
        let wk_passkey_tab_key = (self.active_engine == BrowserEngineKind::WkWebView)
            .then(|| {
                self.session
                    .active_tab_id
                    .clone()
                    .unwrap_or_else(|| self.active_session_id.clone())
            });
        let wk_passkey_refused = wk_passkey_tab_key
            .as_deref()
            .and_then(|k| self.wkwebview_passkey_refused.get(k).cloned());

        if !has_apr
            && takeover_model.is_none()
            && open_js_dialog.is_none()
            && open_permission.is_none()
            && wk_passkey_refused.is_none()
        {
            return None;
        }

        let mut container = div()
            .id("fabushi-bw-subagent-top-banners")
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(ob.bg_surface())
            .border_b_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(8.0));

        // 1. Domain Approval Banner (preserves strict 500ms InputGuard & punycode spoof warning)
        if let Some(ref apr) = self.pending_domain_approval {
            let disp = apr.display_info();
            let unlocked = self
                .pending_domain_approval_guard
                .as_ref()
                .map(|g| g.is_unlocked(std::time::Instant::now()))
                .unwrap_or(false);
            let accent_hex = if disp.has_spoof_warning {
                0xEF4444
            } else {
                0x3B82F6
            };

            let mut allow_once = div()
                .id("fabushi-bw-domain-allow-once")
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_strong_hairline())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_primary())
                .child(if is_zh { "同意（本次）" } else { "Allow Once" });

            let mut allow_always = div()
                .id("fabushi-bw-domain-allow-always")
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(ob.accent())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xFFFFFF))
                .child(if is_zh {
                    "永久加入白名单"
                } else {
                    "Allow Always"
                });

            let mut deny_btn = div()
                .id("fabushi-bw-domain-deny")
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(7.0))
                .bg(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.14))
                .border_1()
                .border_color(TdesktopThemePalette::rgba_with_alpha(0xEF4444, 0.42))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xEF4444))
                .child(if is_zh { "取消 / 拒绝" } else { "Deny" });

            if unlocked {
                allow_once = allow_once
                    .cursor_pointer()
                    .hover(|s| s.bg(ob.bg_control_hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            if let Err(err) = this.resolve_pending_domain_approval_from_bar(
                                OriginApprovalDecision::AllowOnce,
                                cx,
                            ) {
                                eprintln!("[FabushiBrowser] domain approval bar AllowOnce failed: {err}");
                                this.status_banner = Some(err);
                                cx.notify();
                            }
                        }),
                    );
                allow_always = allow_always
                    .cursor_pointer()
                    .hover(|s| s.bg(ob.accent_hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            if let Err(err) = this.resolve_pending_domain_approval_from_bar(
                                OriginApprovalDecision::AllowAlways,
                                cx,
                            ) {
                                eprintln!("[FabushiBrowser] domain approval bar AllowAlways failed: {err}");
                                this.status_banner = Some(err);
                                cx.notify();
                            }
                        }),
                    );
                deny_btn = deny_btn
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            if let Err(err) = this.resolve_pending_domain_approval_from_bar(
                                OriginApprovalDecision::Deny { note: None },
                                cx,
                            ) {
                                eprintln!("[FabushiBrowser] domain approval bar Deny failed: {err}");
                                this.status_banner = Some(err);
                                cx.notify();
                            }
                        }),
                    );
            } else {
                allow_once = allow_once.opacity(0.45);
                allow_always = allow_always.opacity(0.45);
                deny_btn = deny_btn.opacity(0.45);
            }

            let mut apr_bar = div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(rgb(accent_hex))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded_full()
                                        .bg(TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.16))
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(accent_hex))
                                        .child(if is_zh { "域名授权" } else { "Domain Approval" }),
                                )
                                .when(!disp.host_prefix.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_muted())
                                            .child(disp.host_prefix.clone()),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(accent_hex))
                                        .child(disp.registrable.clone()),
                                )
                                .when(!disp.host_suffix.is_empty(), |r| {
                                    r.child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(ob.text_secondary())
                                            .child(disp.host_suffix.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(deny_btn)
                                .child(allow_once)
                                .child(allow_always),
                        ),
                );
            if let Some(warn) = disp.warning_text {
                apr_bar = apr_bar.child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xEF4444))
                        .child(format!("{warn}（Punycode: {}）", disp.punycode_host)),
                );
            }
            container = container.child(apr_bar);
        }

        // 2. Structured TakeoverReason, WaitingForTakeover, or Manual User Takeover Banner
        if let Some(model) = takeover_model {
            let active_space_id = self.task_spaces.active_space_id.clone();
            container = container.child(
                div()
                    .id("fabushi-bw-takeover-banner")
                    .w_full()
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(model.accent_rgb, 0.12))
                    .border_1()
                    .border_color(rgb(model.accent_rgb))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(1.5))
                                            .rounded_full()
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                model.accent_rgb,
                                                0.22,
                                            ))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(model.accent_rgb))
                                            .child(model.badge),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .truncate()
                                            .child(model.title),
                                    )
                                    .when_some(model.local_privacy_badge, |row, privacy| {
                                        row.child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(ob.bg_surface_raised())
                                                .border_1()
                                                .border_color(ob.border_hairline())
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(openbot_browser_icon(
                                                    OpenBotBrowserIcon::Lock,
                                                    10.0,
                                                    ob.success(),
                                                ))
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .text_color(ob.text_secondary())
                                                        .child(privacy),
                                                ),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .child(model.explanation),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .when(model.show_login_import_cta, |actions| {
                                let label = model.secondary_action_label.clone().unwrap_or_else(
                                    || {
                                        if is_zh {
                                            "导入本机浏览器登录态".to_string()
                                        } else {
                                            "Import Local Logins".to_string()
                                        }
                                    },
                                );
                                actions.child(
                                    div()
                                        .id("fabushi-bw-takeover-import-logins")
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(8.0))
                                        .bg(ob.bg_surface_raised())
                                        .border_1()
                                        .border_color(ob.border_strong_hairline())
                                        .hover(|s| s.bg(ob.hover()))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_login_import_popover(cx);
                                            }),
                                        )
                                        .child(openbot_browser_icon(
                                            OpenBotBrowserIcon::Cookie,
                                            12.0,
                                            ob.text_primary(),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .child(label),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id("fabushi-bw-takeover-resume")
                                    .h(px(28.0))
                                    .px(px(11.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(model.accent_rgb))
                                    .hover(|s| s.opacity(0.9))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.hand_back_task_space(&active_space_id, cx);
                                        }),
                                    )
                                    .child(model.primary_action_label),
                            ),
                    ),
            );
        }

        // 3. Pending JS Dialog Quick-Action Banner (`alert` / `confirm` / `prompt` / `beforeunload`)
        if let Some((cef_tab_id, dialog)) = open_js_dialog {
            let dlg_id = dialog.id;
            let banner = format_js_dialog_banner(&dialog.origin, dialog.kind, &dialog.message, is_zh);
            let accent_hex = if banner.is_leave_warning {
                0xF59E0B
            } else {
                0x3B82F6
            };

            container = container.child(
                div()
                    .id("fabushi-bw-js-dialog-banner")
                    .w_full()
                    .p(px(9.0))
                    .rounded(px(9.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.11))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.55))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                accent_hex, 0.20,
                                            ))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(accent_hex))
                                            .child(banner.badge),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .truncate()
                                            .child(banner.title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .truncate()
                                    .child(banner.message),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .when_some(banner.cancel_label, |row, cancel_text| {
                                row.child(
                                    div()
                                        .id("fabushi-bw-js-dialog-cancel")
                                        .h(px(26.0))
                                        .px(px(10.0))
                                        .rounded(px(7.0))
                                        .bg(ob.bg_control())
                                        .border_1()
                                        .border_color(ob.border_strong_hairline())
                                        .hover(|s| s.bg(ob.hover()))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.answer_active_js_dialog(
                                                    cef_tab_id, dlg_id, false, cx,
                                                );
                                            }),
                                        )
                                        .child(cancel_text),
                                )
                            })
                            .child(
                                div()
                                    .id("fabushi-bw-js-dialog-accept")
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(accent_hex))
                                    .hover(|s| s.opacity(0.9))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.answer_active_js_dialog(
                                                cef_tab_id, dlg_id, true, cx,
                                            );
                                        }),
                                    )
                                    .child(banner.accept_label),
                            ),
                    ),
            );
        }

        // 4. Fine-Grained 18-Reason Permission / Device Chooser Banner
        if let Some((cef_tab_id, req, waiting_count)) = open_permission {
            let req_id = req.id;
            let reasons: Vec<BrowserPermissionPromptReason> = req
                .kinds
                .iter()
                .copied()
                .map(permission_kind_to_reason)
                .collect();
            let banner =
                format_permission_reason_banner(&req.origin, &reasons, waiting_count, is_zh);
            let accent_hex = banner.accent_rgb;
            let key_pill = banner.reason_keys.join(", ");

            container = container.child(
                div()
                    .id("fabushi-bw-permission-reason-banner")
                    .w_full()
                    .p(px(9.0))
                    .rounded(px(9.0))
                    .bg(TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.11))
                    .border_1()
                    .border_color(TdesktopThemePalette::rgba_with_alpha(accent_hex, 0.55))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(TdesktopThemePalette::rgba_with_alpha(
                                                accent_hex, 0.20,
                                            ))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(accent_hex))
                                            .child(banner.badge),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.5))
                                            .py(px(1.0))
                                            .rounded_full()
                                            .bg(ob.bg_surface_raised())
                                            .text_size(px(9.5))
                                            .text_color(ob.text_muted())
                                            .child(key_pill),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .truncate()
                                            .child(banner.title),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .truncate()
                                    .child(banner.message),
                            )
                            .when_some(banner.waiting_note, |col, note| {
                                col.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(note),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("fabushi-bw-permission-deny")
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .rounded(px(7.0))
                                    .bg(ob.bg_control())
                                    .border_1()
                                    .border_color(ob.border_strong_hairline())
                                    .hover(|s| s.bg(ob.hover()))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.cef_host.answer_permission(
                                                cef_tab_id,
                                                req_id,
                                                PermissionDecision::BlockOnce,
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(banner.deny_label),
                            )
                            .child(
                                div()
                                    .id("fabushi-bw-permission-allow")
                                    .h(px(26.0))
                                    .px(px(10.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(accent_hex))
                                    .hover(|s| s.opacity(0.9))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xFFFFFF))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.cef_host.answer_permission(
                                                cef_tab_id,
                                                req_id,
                                                PermissionDecision::AllowOnce,
                                            );
                                            cx.notify();
                                        }),
                                    )
                                    .child(banner.allow_label),
                            ),
                    ),
            );
        }

        if let (Some(pk_tab_key), Some(pk_info)) = (wk_passkey_tab_key, wk_passkey_refused) {
            let open_url = pk_info
                .opener_url
                .as_deref()
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .or_else(|| {
                    (pk_info.page_url.starts_with("http://")
                        || pk_info.page_url.starts_with("https://"))
                        .then_some(pk_info.page_url.as_str())
                })
                .or_else(|| {
                    pk_info
                        .origin
                        .as_deref()
                        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                })
                .map(ToString::to_string);

            let mut actions = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0();

            if let Some(ext_url) = open_url {
                actions = actions.child(
                    div()
                        .id("browser-wk-passkey-open-external")
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xffffff))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = crate::views::app_shell::provider_reauth::open_external_url_in_system_browser(&ext_url);
                            cx.stop_propagation();
                        })
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::ExternalLink,
                            11.5,
                            rgb(0xffffff),
                        ))
                        .child(if is_zh {
                            "在系统浏览器中验证"
                        } else {
                            "Sign in in system browser"
                        }),
                );
            }

            let dismiss_key = pk_tab_key.clone();
            actions = actions
                .child(
                    div()
                        .id("browser-wk-passkey-import-cookies")
                        .h(px(26.0))
                        .px(px(9.0))
                        .rounded(px(6.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .text_color(ob.text_primary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.import_external_browser_sign_in_cookies(cx);
                            }),
                        )
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(if is_zh {
                            "导入 Chrome 登录"
                        } else {
                            "Import Chrome sign-in"
                        }),
                )
                .child(
                    div()
                        .id("browser-wk-passkey-dismiss")
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(5.0))
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dismiss_wkwebview_passkey_refused(&dismiss_key, cx);
                            }),
                        )
                        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(openbot_browser_icon(
                            OpenBotBrowserIcon::CloseX,
                            11.5,
                            ob.text_muted(),
                        )),
                );

            container = container.child(
                div()
                    .id("browser-wk-passkey-refused-bar")
                    .w_full()
                    .px(px(11.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_surface())
                    .border_1()
                    .border_color(ob.accent())
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .truncate()
                                    .child(if is_zh {
                                        "当前网站请求 Apple 通行密钥 (Passkey) 验证"
                                    } else {
                                        "This site requested Apple Passkey verification"
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_secondary())
                                    .child(if is_zh {
                                        "macOS 限制未获 Apple 浏览器特权的应用调用 iCloud 通行密钥，已自动跳过等待避免卡住。请点击页面中的「试试其他方式」改用密码/验证码登录，或在系统浏览器验证后一键导入。"
                                    } else {
                                        "macOS restricts iCloud Keychain passkeys to Apple-entitled browsers; auto-cancelled to prevent hanging. Click 'Try another way' to use password/2FA, or sign in via system browser and import."
                                    }),
                            ),
                    )
                    .child(actions),
            );
        }

        Some(container.into_any_element())
    }
}
