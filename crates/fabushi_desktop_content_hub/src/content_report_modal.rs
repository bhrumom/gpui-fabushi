//! Unified Reporter-Quota Content Reporting Modal (`举报`) across all Fabushi public domains.
//!
//! Displays the content domain badge, target title & ID, interactive `ReportReasonCategory` pills,
//! freeform detail input with full English + CJK IME support, a transparent official-subscription
//! reporter-quota notice, and live structured AI review results (immediate takedown confirmation
//! or no-violation notice referencing `@FabushiReviewBot`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::moderation_contracts::{
    FABUSHI_MODERATION_BOT_USERNAME, ModerationContentDomain, ReportReasonCategory,
    SubmitContentReportRequest, SubmitContentReportResponse,
};

use fabushi_desktop_ui::components::ui::TextInputController;
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use fabushi_desktop_ui::modal_surface::{
    macos_modal_card, macos_primary_pill_btn, macos_secondary_pill_btn,
};
use fabushi_desktop_ui::apple_primitives::{
    EditableFieldState, filter_pill, render_editable_field_box,
};

/// Maximum UTF-8 characters accepted in the freeform report detail field.
pub const MAX_REPORT_DETAIL_CHARS: usize = 1000;

/// Overlay state for the unified Content Reporting (`举报`) modal.
#[derive(Debug, Clone)]
pub struct ContentReportModalState {
    pub domain: ModerationContentDomain,
    pub target_id: String,
    pub target_title: String,
    pub reason_category: ReportReasonCategory,
    pub reason_detail: EditableFieldState,
    pub detail_focused: bool,
    pub is_submitting: bool,
    pub error_message: Option<String>,
    pub result: Option<SubmitContentReportResponse>,
}

impl ContentReportModalState {
    pub fn new(
        domain: ModerationContentDomain,
        target_id: impl Into<String>,
        target_title: impl Into<String>,
    ) -> Self {
        Self {
            domain,
            target_id: target_id.into(),
            target_title: target_title.into(),
            reason_category: ReportReasonCategory::IllegalOrHarmful,
            reason_detail: EditableFieldState::default(),
            detail_focused: true,
            is_submitting: false,
            error_message: None,
            result: None,
        }
    }

    pub fn has_focused_input(&self) -> bool {
        self.detail_focused && !self.is_submitting && self.result.is_none()
    }

    pub fn active_text_and_preedit(&self, fallback_ime: &TextInputController) -> (String, Option<String>) {
        if self.has_focused_input() {
            self.reason_detail.text_and_preedit(fallback_ime)
        } else {
            (String::new(), None)
        }
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>) {
        self.reason_detail.set_ime_preedit(preedit);
    }

    pub fn clear_ime_preedit(&mut self) -> bool {
        self.reason_detail.ime_preedit.take().is_some()
    }

    pub fn clear_active_field(&mut self) -> bool {
        if !self.has_focused_input() { return false; }
        self.reason_detail.clear();
        true
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if !self.has_focused_input() || text.is_empty() { return false; }
        let current_len = self.reason_detail.text.chars().count();
        if current_len >= MAX_REPORT_DETAIL_CHARS && !self.reason_detail.select_all { return false; }
        let remaining = if self.reason_detail.select_all {
            MAX_REPORT_DETAIL_CHARS
        } else {
            MAX_REPORT_DETAIL_CHARS.saturating_sub(current_len)
        };
        let clipped: String = text.chars().take(remaining).collect();
        if clipped.is_empty() { return false; }
        self.reason_detail.insert_text(&clipped);
        self.error_message = None;
        true
    }

    pub fn handle_non_char_key(&mut self, key: &str, is_shift: bool, is_alt: bool) -> bool {
        if !self.has_focused_input() {
            return false;
        }
        match key {
            "backspace" => self.reason_detail.backspace(is_alt),
            "delete" => self.reason_detail.delete_forward(),
            "left" => { self.reason_detail.move_left(); true }
            "right" => { self.reason_detail.move_right(); true }
            "home" => { self.reason_detail.move_home(); true }
            "end" => { self.reason_detail.move_end(); true }
            "enter" if is_shift => self.insert_text("\n"),
            _ => false,
        }
    }

    pub fn select_all(&mut self) -> bool {
        if !self.has_focused_input() {
            return false;
        }
        self.reason_detail.select_all_text();
        true
    }

    pub fn build_request(&self) -> SubmitContentReportRequest {
        SubmitContentReportRequest {
            domain: self.domain,
            target_id: self.target_id.clone(),
            reason_category: self.reason_category,
            reason_detail: self.reason_detail.text.trim().to_string(),
            evidence_urls: Vec::new(),
        }
    }
}

/// Concise category pill labels for the 8 standardized [`ReportReasonCategory`] values.
pub fn report_reason_pill_label(category: ReportReasonCategory, lang: &str) -> &'static str {
    match category {
        ReportReasonCategory::IllegalOrHarmful => tr_str(lang, "违法违规", "Illegal / Harmful"),
        ReportReasonCategory::NsfwOrViolence => tr_str(lang, "色情暴力", "NSFW / Violence"),
        ReportReasonCategory::ScamOrFraud => tr_str(lang, "诈骗欺诈", "Scam / Fraud"),
        ReportReasonCategory::CopyrightOrImpersonation => tr_str(lang, "侵权冒充", "Copyright / Impersonation"),
        ReportReasonCategory::MalwareOrPrivacy => tr_str(lang, "恶意代码或隐私泄露", "Malware / Privacy"),
        ReportReasonCategory::HarassmentOrHate => tr_str(lang, "骚扰仇恨", "Harassment / Hate"),
        ReportReasonCategory::SpamOrLowQuality => tr_str(lang, "垃圾低质", "Spam / Low Quality"),
        ReportReasonCategory::Other => tr_str(lang, "其他", "Other"),
    }
}

/// Parses raw server/HTTP moderation & reporting errors into clear, actionable ZH/EN UI copy.
pub fn format_moderation_error_for_ui(raw: &str, is_zh: bool) -> String {
    let trimmed = raw.trim();
    let mut fallback_json_message: Option<String> = None;
    if let Some(json_start) = trimmed.find('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&trimmed[json_start..]) {
            let localized_summary = if is_zh {
                val.get("summary_zh")
                    .or_else(|| val.get("message_zh"))
                    .or_else(|| val.get("verdict").and_then(|v| v.get("summary_zh")))
                    .and_then(|v| v.as_str())
            } else {
                val.get("summary_en")
                    .or_else(|| val.get("message_en"))
                    .or_else(|| val.get("verdict").and_then(|v| v.get("summary_en")))
                    .and_then(|v| v.as_str())
            };
            let hints: Vec<&str> = val
                .get("remediation_hints")
                .or_else(|| val.get("verdict").and_then(|v| v.get("remediation_hints")))
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).take(3).collect())
                .unwrap_or_default();
            if let Some(sum) = localized_summary.filter(|s| !s.trim().is_empty()) {
                if hints.is_empty() {
                    return sum.trim().to_string();
                }
                let prefix = if is_zh { "修改建议：" } else { "Suggestions: " };
                return format!("{} ({}{})", sum.trim(), prefix, hints.join("；"));
            }
            fallback_json_message = val
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("402")
        || lower.contains("insufficient")
        || lower.contains("entitlement")
        || lower.contains("go_limit")
        || lower.contains("subscription")
        || lower.contains("quota")
    {
        return if is_zh {
            "您的官方订阅额度或余额不足，无法发起官方 AI 审核/举报复核。请升级 Fabushi 官方订阅或充值 Credits 后重试。".to_string()
        } else {
            "Insufficient Fabushi official subscription quota or Credits balance for official AI moderation. Upgrade your subscription or top up Credits and try again.".to_string()
        };
    }
    if lower.contains("self_report") || lower.contains("own content") {
        return if is_zh {
            "不能举报自己发布的内容；如需下架，请直接设为「仅自己可见」或删除。".to_string()
        } else {
            "You cannot report your own content. Set its visibility to Private or delete it directly.".to_string()
        };
    }
    if lower.contains("duplicate") || lower.contains("already_reported") {
        return if is_zh {
            "您已举报过该版本的此内容，请勿重复提交。".to_string()
        } else {
            "You have already reported this version of the content.".to_string()
        };
    }
    if lower.contains("cooldown") || lower.contains("429") || lower.contains("rate") {
        return if is_zh {
            "举报提交过于频繁，请稍候片刻再试。".to_string()
        } else {
            "Too many report submissions in a short period. Please wait a moment and try again."
                .to_string()
        };
    }
    if lower.contains("private_target") || lower.contains("not_public") {
        return if is_zh {
            "该内容为私密内容，不可举报。".to_string()
        } else {
            "Private content cannot be reported.".to_string()
        };
    }
    if lower.contains("already_taken_down") || lower.contains("not_found") || lower.contains("404") {
        return if is_zh {
            "该内容已下架或不存在，无需重复举报。".to_string()
        } else {
            "This content has already been taken down or no longer exists.".to_string()
        };
    }
    fallback_json_message.unwrap_or_else(|| trimmed.to_string())
}

/// Renders the centered Content Reporting modal card inside `shell_overlays_render.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentReportModalAction {
    Close,
    SelectCategory(ReportReasonCategory),
    FocusDetail,
    Submit,
}

pub fn render_content_report_modal_card<V: 'static>(
    state: &ContentReportModalState,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<V>,
    on_action: impl Fn(&mut V, ContentReportModalAction, &mut Context<V>) + Clone + 'static,
) -> AnyElement {
    let on_close_1 = on_action.clone();
    let on_close_2 = on_action.clone();
    let on_close_3 = on_action.clone();
    let on_focus_detail = on_action.clone();
    let on_submit = on_action.clone();
    let ob = pal.openbot_palette();
    let is_zh = lang.starts_with("zh");
    let danger = ob.danger();
    let succ = ob.success();
    let warn = ob.warning();
    let accent = ob.accent();

    let domain_label = if is_zh {
        state.domain.display_name_zh()
    } else {
        state.domain.display_name_en()
    };
    let persona_label = if is_zh {
        state.domain.reviewer_persona_zh()
    } else {
        state.domain.reviewer_persona_en()
    };
    let short_id: String = if state.target_id.chars().count() > 28 {
        let head: String = state.target_id.chars().take(25).collect();
        format!("{head}…")
    } else {
        state.target_id.clone()
    };
    let display_title = if state.target_title.trim().is_empty() {
        short_id.clone()
    } else {
        state.target_title.clone()
    };
    let hover_close = ob.hover();
    let detail_field = state.reason_detail.clone();
    let detail_focused = state.has_focused_input();
    let selected_cat = state.reason_category;
    let is_submitting = state.is_submitting;
    let char_count = state.reason_detail.text.chars().count();

    let mut card = macos_modal_card("content-report-modal-card", pal)
        .w(px(520.0))
        .max_w(px(540.0))
        .max_h(px(680.0))
        .p(px(20.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|_, _, _, cx| cx.stop_propagation()),
        )
        // Header Row
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(8.0))
                                .bg(Rgba { a: 0.14, ..danger })
                                .border_1()
                                .border_color(Rgba { a: 0.30, ..danger })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(IconName::ShieldMod, 15.0, danger)),
                        )
                        .child(
                            div()
                                .text_size(px(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "举报违规内容", "Report Content")),
                        )
                        .child(
                            div()
                                .px(px(7.5))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(ob.accent_soft())
                                .border_1()
                                .border_color(Rgba { a: 0.28, ..accent })
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.accent_text())
                                .child(domain_label),
                        ),
                )
                .child(
                    div()
                        .id("content-report-modal-close-x")
                        .cursor_pointer()
                        .w(px(26.0))
                        .h(px(26.0))
                        .rounded_full()
                        .hover(move |s| s.bg(hover_close))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_close_1(this, ContentReportModalAction::Close, cx);
                            }),
                        )
                        .child("✕"),
                ),
        )
        // Target Summary Strip
        .child(
            div()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(10.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(display_title),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!("ID: {short_id}"))
                        .child(format!("· {persona_label}")),
                ),
        );

    if let Some(ref resp) = state.result {
        let taken_down = resp.takedown_applied;
        let tone = if taken_down { succ } else { accent };
        let summary_text = if is_zh {
            if !resp.message_zh.trim().is_empty() {
                resp.message_zh.clone()
            } else {
                resp.verdict.summary_zh.clone()
            }
        } else if !resp.message_en.trim().is_empty() {
            resp.message_en.clone()
        } else {
            resp.verdict.summary_en.clone()
        };

        card = card
            .child(
                div()
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(11.0))
                    .bg(Rgba { a: 0.10, ..tone })
                    .border_1()
                    .border_color(Rgba { a: 0.34, ..tone })
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(tone)
                                    .child(if taken_down {
                                        tr_str(
                                            lang,
                                            "✓ 已核实违规并立即自动下架",
                                            "✓ Violation Confirmed — Content Taken Down",
                                        )
                                    } else {
                                        tr_str(
                                            lang,
                                            "经官方 AI 审核员复核，未发现违规",
                                            "Reviewed by Official AI Reviewer — No Violation Found",
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded_full()
                                    .bg(Rgba { a: 0.16, ..tone })
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(tone)
                                    .child(format!(
                                        "{} · {}/100",
                                        resp.billed_model_id, resp.verdict.overall_score
                                    )),
                            ),
                    )
                    .when(!summary_text.trim().is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(18.5))
                                .text_color(ob.text_primary())
                                .child(summary_text),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(17.0))
                            .text_color(ob.text_secondary())
                            .child(if taken_down {
                                if is_zh {
                                    format!(
                                        "系统已自动下架该内容并刷新列表，同时已通过官方 AI 审核员（@{}）向您与作者发送通知。举报编号：{}",
                                        FABUSHI_MODERATION_BOT_USERNAME, resp.report_id
                                    )
                                } else {
                                    format!(
                                        "The content has been taken down and feeds refreshed. Both you and the author were notified by @{}. Report ID: {}",
                                        FABUSHI_MODERATION_BOT_USERNAME, resp.report_id
                                    )
                                }
                            } else if is_zh {
                                format!(
                                    "该内容暂保持在线。官方 AI 审核员（@{}）已向您的消息列表发送详细审核结果说明。举报编号：{}",
                                    FABUSHI_MODERATION_BOT_USERNAME, resp.report_id
                                )
                            } else {
                                format!(
                                    "The content remains live. Detailed reasoning has been sent to your messages by @{}. Report ID: {}",
                                    FABUSHI_MODERATION_BOT_USERNAME, resp.report_id
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .justify_end()
                    .child(
                        macos_primary_pill_btn(
                            "content-report-modal-done-btn",
                            tr_str(lang, "完成", "Done"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_close_2(this, ContentReportModalAction::Close, cx);
                            }),
                        ),
                    ),
            );
    } else {
        // Transparent Official Subscription Reporter-Quota Notice
        card = card
            .child(
                div()
                    .w_full()
                    .px(px(11.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .bg(Rgba { a: 0.10, ..warn })
                    .border_1()
                    .border_color(Rgba { a: 0.28, ..warn })
                    .text_size(px(11.5))
                    .line_height(px(17.5))
                    .text_color(ob.text_primary())
                    .child(tr_str(
                        lang,
                        "本次举报将使用您的官方订阅额度，由对应品类专属官方 AI 审核员严格复核：若核实违规，系统将立即自动下架并通知双方；若未发现违规，官方 AI 审核员（@FabushiReviewBot）将向您发送审核结果说明消息。",
                        "This report uses your Fabushi official subscription quota for strict review by the dedicated domain AI Reviewer: confirmed violations are taken down immediately with notifications to both parties; if no violation is found, @FabushiReviewBot will send you a detailed explanation message.",
                    )),
            )
            // Reason Category Pills
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_secondary())
                            .child(tr_str(lang, "选择举报原因", "Select Reason Category")),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(ReportReasonCategory::ALL.into_iter().map(|cat| {
                                let is_sel = selected_cat == cat;
                                filter_pill(
                                    SharedString::from(format!(
                                        "content-report-cat-{}",
                                        cat.as_str()
                                    )),
                                    report_reason_pill_label(cat, lang),
                                    is_sel,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener({
                                        let on_cat = on_action.clone();
                                        move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            on_cat(this, ContentReportModalAction::SelectCategory(cat), cx);
                                        }
                                    }),
                                )
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .child(if is_zh {
                                selected_cat.label_zh()
                            } else {
                                selected_cat.label_en()
                            }),
                    ),
            )
            // Freeform Detail Input
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_secondary())
                                    .child(tr_str(
                                        lang,
                                        "详细说明（可选）",
                                        "Details & Context (Optional)",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(format!("{char_count}/{MAX_REPORT_DETAIL_CHARS}")),
                            ),
                    )
                    .child(
                        render_editable_field_box(
                            "content-report-detail-input",
                            &detail_field,
                            tr_str(
                                lang,
                                "补充违规位置、欺诈/侵权线索或具体说明（支持中文输入，Shift+Enter 换行）…",
                                "Describe where the violation occurs or provide supporting context…",
                            ),
                            detail_focused,
                            true,
                            pal,
                        )
                        .min_h(px(76.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_focus_detail(this, ContentReportModalAction::FocusDetail, cx);
                            }),
                        ),
                    ),
            )
            // Error Banner
            .when_some(state.error_message.clone(), |col, err| {
                col.child(
                    div()
                        .w_full()
                        .px(px(11.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(Rgba { a: 0.12, ..danger })
                        .border_1()
                        .border_color(Rgba { a: 0.30, ..danger })
                        .text_size(px(11.5))
                        .line_height(px(17.0))
                        .text_color(danger)
                        .child(err),
                )
            })
            // Footer Actions
            .child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        macos_secondary_pill_btn(
                            "content-report-modal-cancel-btn",
                            tr_str(lang, "取消", "Cancel"),
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_close_3(this, ContentReportModalAction::Close, cx);
                            }),
                        ),
                    )
                    .child(
                        macos_primary_pill_btn(
                            "content-report-modal-submit-btn",
                            if is_submitting {
                                tr_str(
                                    lang,
                                    "官方 AI 审核员复核中…",
                                    "Official AI Reviewer Auditing…",
                                )
                            } else {
                                tr_str(
                                    lang,
                                    "使用订阅额度提交举报",
                                    "Submit Report (Official Quota)",
                                )
                            },
                            pal,
                        )
                        .when(is_submitting, |el| el.opacity(0.55))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                on_submit(this, ContentReportModalAction::Submit, cx);
                            }),
                        ),
                    ),
            );
    }

    card.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[std::prelude::v1::test]
    fn content_report_modal_state_tracks_category_ime_and_request() {
        let mut st = ContentReportModalState::new(
            ModerationContentDomain::Music,
            "cr_music_01",
            "Midnight Breeze",
        );
        assert!(st.has_focused_input());
        assert_eq!(st.reason_category, ReportReasonCategory::IllegalOrHarmful);

        st.reason_category = ReportReasonCategory::CopyrightOrImpersonation;
        assert!(st.insert_text("包含侵权翻录片段"));
        st.set_ime_preedit(Some("ce"));
        assert!(st.clear_ime_preedit());
        assert!(st.handle_non_char_key("enter", true, false));
        assert!(st.insert_text("第二行说明"));

        let req = st.build_request();
        assert_eq!(req.domain, ModerationContentDomain::Music);
        assert_eq!(req.target_id, "cr_music_01");
        assert_eq!(
            req.reason_category,
            ReportReasonCategory::CopyrightOrImpersonation
        );
        assert_eq!(req.reason_detail, "包含侵权翻录片段\n第二行说明");
    }

    #[std::prelude::v1::test]
    fn format_moderation_error_extracts_structured_json_and_localizes_codes() {
        let json_err = r#"HTTP 422: {"summary_zh":"歌词含不当用语","remediation_hints":["移除敏感词","重新提交"]}"#;
        let zh = format_moderation_error_for_ui(json_err, true);
        assert!(zh.contains("歌词含不当用语") && zh.contains("移除敏感词"));

        let self_json = r#"HTTP 403: {"error":"self_report_forbidden","message":"cannot report own content"}"#;
        assert!(format_moderation_error_for_ui(self_json, true).contains("不能举报自己"));
        assert!(format_moderation_error_for_ui(self_json, false).contains("own content"));

        let dup_json = r#"HTTP 409: {"error":"duplicate_report"}"#;
        assert!(format_moderation_error_for_ui(dup_json, true).contains("已举报过"));
        assert!(format_moderation_error_for_ui(dup_json, false).contains("already reported"));

        let quota_json = r#"HTTP 402: {"error":"insufficient_quota"}"#;
        assert!(format_moderation_error_for_ui(quota_json, true).contains("官方订阅额度"));
        let cooldown_json = r#"HTTP 429: {"error":"report_cooldown"}"#;
        assert!(format_moderation_error_for_ui(cooldown_json, true).contains("过于频繁"));
    }
}
