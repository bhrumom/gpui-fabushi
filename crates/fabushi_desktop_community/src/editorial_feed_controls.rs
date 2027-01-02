//! Minimalist Muse-style Editorial Feed (`动态`) view models and collapsible Controls & Brief panel.
//!
//! Keeps the default Feed canvas serene and borderless (`image.png` / `image_3.png`) while tucking
//! Brief editing, immediate generation, manual publishing, filtering, taste-profile inspection,
//! local schedule visibility, and the optional legacy Community Hub escape hatch cleanly behind
//! the top-right sliders toggle.

use fabushi_harness::feed::{
    DEFAULT_FEED_BRIEF, FeedAttachmentCard, FeedGenerationStage, FeedIconKind, FeedSeverity,
    FeedSignalKind,
};
use std::collections::HashSet;

use chrono::{Datelike, Local, NaiveDateTime, TimeZone, Timelike};
use gpui::prelude::FluentBuilder;
use gpui::*;

use fabushi_desktop_ui::components::ui::{
    ImeAnchorKey, notify_caret_activity, render_unified_multiline_input,
    render_unified_single_line_input,
};
use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::openbot_stage_chrome::{OpenBotStageIcon, openbot_stage_icon};

use super::state::ActiveCommunityInput;
use super::workspace::CommunityWorkspace;

/// Default editorial feed brief synchronized with `fabushi_harness::feed::DEFAULT_FEED_BRIEF`.
pub const DEFAULT_EDITORIAL_BRIEF: &str = DEFAULT_FEED_BRIEF;

/// Display mode for the unified single-column editorial feed renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorialFeedDisplayMode {
    /// Full-pane minimalist single-column editorial view (`image.png`).
    #[default]
    Standalone,
    /// Compact right-sidebar tab inside the Messages workspace (`image_3.png`).
    DockedSidebar,
}

/// Filter pill selection inside the collapsible controls panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorialFeedFilter {
    #[default]
    All,
    Unread,
    Actionable,
    Deadlines,
    Liked,
    Bookmarked,
}

impl EditorialFeedFilter {
    pub const ALL: [Self; 6] = [
        Self::All,
        Self::Unread,
        Self::Actionable,
        Self::Deadlines,
        Self::Liked,
        Self::Bookmarked,
    ];

    pub fn label(self, lang: &str) -> &'static str {
        match self {
            Self::All => tr_str(lang, "全部", "All"),
            Self::Unread => tr_str(lang, "未读", "Unread"),
            Self::Actionable => tr_str(lang, "待行动", "Actionable"),
            Self::Deadlines => tr_str(lang, "截止提醒", "Deadlines"),
            Self::Liked => tr_str(lang, "已赞", "Liked"),
            Self::Bookmarked => tr_str(lang, "已收藏", "Saved"),
        }
    }
}

/// Live Bot identity projection synced from `AppShell` (`fabushi_bots` + `my_bots`)
/// so every Editorial Feed post displays its producing Bot's live name, `@handle`, and avatar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditorialBotProfile {
    pub bot_user_id: i64,
    pub agent_id: String,
    pub display_name: String,
    pub handle: String,
    pub avatar_shape: String,
    pub avatar_color: String,
    pub avatar_url: Option<String>,
    pub companion_chat_id: Option<i64>,
}

/// Action footer intent for an editorial post (`💬 讨论` vs `✨ 立即开始`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorialActionKind {
    #[default]
    Discuss,
    StartNow,
}

/// Grounded external source link associated with an editorial post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorialSourceLink {
    pub label: String,
    pub url: String,
    pub domain: String,
}

/// Rich rounded preview card shown under a post (1-up card or 2-up thumbnails).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorialPreviewCard {
    pub site_name: String,
    pub tag: Option<String>,
    pub title: String,
    pub excerpt: String,
    pub domain: String,
    pub url: String,
    pub image_url: Option<String>,
}

/// UI projection of a ranked local autonomous editorial post.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorialPostItem {
    pub id: String,
    pub title: String,
    pub body: String,
    pub icon: String,
    pub category: String,
    pub why_shown: String,
    pub signal_kind: FeedSignalKind,
    pub severity: FeedSeverity,
    pub icon_kind: FeedIconKind,
    pub attachment_cards: Vec<FeedAttachmentCard>,
    pub source_origin: Option<String>,
    pub dismissed: bool,
    pub target_chat_hint: Option<String>,
    pub source_links: Vec<EditorialSourceLink>,
    pub preview_cards: Vec<EditorialPreviewCard>,
    pub action_kind: EditorialActionKind,
    pub action_label: String,
    pub action_prompt: Option<String>,
    pub deadline_at_ms: Option<i64>,
    pub is_read: bool,
    pub is_liked: bool,
    pub is_bookmarked: bool,
    pub is_reposted: bool,
    pub like_count: u32,
    pub reply_count: u32,
    pub repost_count: u32,
    pub author_bot_id: Option<i64>,
    pub author_agent_id: Option<String>,
    pub author_name: String,
    pub author_handle: Option<String>,
    pub author_avatar_shape: Option<String>,
    pub author_avatar_color: Option<String>,
    pub author_avatar_url: Option<String>,
    pub is_user_created: bool,
    pub manual_rank: Option<i64>,
    pub created_at_ms: i64,
    pub usefulness_score: f64,
    pub is_recent_bucket: bool,
}

/// Compact distilled taste profile projection (never exposes raw chat transcripts).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditorialTasteSummary {
    pub summary_text: String,
    pub preferred_topics: Vec<String>,
    pub avoid_topics: Vec<String>,
    pub activity_score: f64,
    pub updated_at_ms: Option<i64>,
}

/// Local autonomous scheduler status projection.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EditorialScheduleInfo {
    pub last_run_at_ms: Option<i64>,
    pub next_run_at_ms: Option<i64>,
    pub last_window: Option<String>,
    pub last_status: String,
    pub last_error: Option<String>,
    pub runs_today: u32,
}

/// Complete client-side UI state for the minimalist `动态` editorial feed.
#[derive(Debug, Clone)]
pub struct EditorialFeedUiState {
    pub display_mode: EditorialFeedDisplayMode,
    /// When `false` (default), `CommunityWorkspace` renders the pure minimalist `动态` editorial feed.
    /// Users can still opt in to the legacy multi-column ATProto Community Hub via Controls.
    pub legacy_community_mode: bool,
    pub controls_open: bool,
    pub manual_composer_open: bool,
    pub filter: EditorialFeedFilter,
    pub brief_saved: String,
    pub brief_draft: String,
    pub brief_revision: u64,
    pub topic_prompt_draft: String,
    pub manual_title_draft: String,
    pub manual_body_draft: String,
    pub manual_link_url_draft: String,
    pub manual_action_kind: EditorialActionKind,
    pub manual_error: Option<String>,
    pub posts: Vec<EditorialPostItem>,
    pub bot_profiles: Vec<EditorialBotProfile>,
    pub taste: EditorialTasteSummary,
    pub schedule: EditorialScheduleInfo,
    pub is_generating: bool,
    pub generation_stage: Option<FeedGenerationStage>,
    pub status_notice: Option<(String, bool)>,
    pub provider_unavailable_reason: Option<String>,
    pub open_menu_post_id: Option<String>,
    pub expanded_why_post_ids: HashSet<String>,
    pub editing_post_id: Option<String>,
    pub edit_title_draft: String,
    pub edit_body_draft: String,
    pub edit_why_draft: String,
    pub edit_deadline_draft: String,
    pub edit_error: Option<String>,
}

impl Default for EditorialFeedUiState {
    fn default() -> Self {
        Self {
            display_mode: EditorialFeedDisplayMode::Standalone,
            legacy_community_mode: false,
            controls_open: false,
            manual_composer_open: false,
            filter: EditorialFeedFilter::All,
            brief_saved: DEFAULT_EDITORIAL_BRIEF.to_string(),
            brief_draft: DEFAULT_EDITORIAL_BRIEF.to_string(),
            brief_revision: 1,
            topic_prompt_draft: String::new(),
            manual_title_draft: String::new(),
            manual_body_draft: String::new(),
            manual_link_url_draft: String::new(),
            manual_action_kind: EditorialActionKind::Discuss,
            manual_error: None,
            posts: Vec::new(),
            bot_profiles: Vec::new(),
            taste: EditorialTasteSummary::default(),
            schedule: EditorialScheduleInfo::default(),
            is_generating: false,
            generation_stage: None,
            status_notice: None,
            provider_unavailable_reason: None,
            open_menu_post_id: None,
            expanded_why_post_ids: HashSet::new(),
            editing_post_id: None,
            edit_title_draft: String::new(),
            edit_body_draft: String::new(),
            edit_why_draft: String::new(),
            edit_deadline_draft: String::new(),
            edit_error: None,
        }
    }
}

impl EditorialFeedUiState {
    pub fn brief_is_dirty(&self) -> bool {
        normalize_brief_for_compare(&self.brief_draft)
            != normalize_brief_for_compare(&self.brief_saved)
    }

    pub fn unread_count(&self) -> u32 {
        self.posts
            .iter()
            .filter(|p| !p.dismissed && !p.is_read)
            .count() as u32
    }

    pub fn bookmarked_count(&self) -> u32 {
        self.posts
            .iter()
            .filter(|p| !p.dismissed && p.is_bookmarked)
            .count() as u32
    }
}

/// Human-readable live stage label displayed while an editorial post is being generated.
pub(super) fn format_generation_stage_label(
    stage: Option<FeedGenerationStage>,
    lang: &str,
) -> &'static str {
    match stage {
        None | Some(FeedGenerationStage::GatheringContext) => {
            tr_str(lang, "正在整理 Brief 与检索最新信息…", "Gathering context & fresh sources…")
        }
        Some(FeedGenerationStage::Synthesizing) => {
            tr_str(lang, "正在调用 AI 为你撰写动态…", "Writing your editorial post…")
        }
        Some(FeedGenerationStage::Saving) => {
            tr_str(lang, "正在保存并排序…", "Saving to your feed…")
        }
    }
}

pub fn normalize_brief_for_compare(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Formats local wall-clock schedule time cleanly (`今日 20:30` / `明日 08:45` / fallback).
pub fn format_editorial_next_run(next_run_at_ms: Option<i64>, now_ms: i64, is_zh: bool) -> String {
    let Some(ms) = next_run_at_ms.filter(|&v| v > 0) else {
        return if is_zh {
            "本地早/晚自动窗口".to_string()
        } else {
            "Local morning/evening windows".to_string()
        };
    };
    let Some(dt_utc) = chrono::DateTime::from_timestamp_millis(ms) else {
        return if is_zh {
            "本地早/晚自动窗口".to_string()
        } else {
            "Local morning/evening windows".to_string()
        };
    };
    let dt = dt_utc.with_timezone(&Local);
    let now_dt = chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|d| d.with_timezone(&Local))
        .unwrap_or_else(Local::now);
    let same_day = dt.year() == now_dt.year() && dt.ordinal() == now_dt.ordinal();
    let tomorrow = dt.year() == now_dt.year() && dt.ordinal() == now_dt.ordinal() + 1;
    let hhmm = format!("{:02}:{:02}", dt.hour(), dt.minute());
    if is_zh {
        if same_day {
            format!("今日 {hhmm}")
        } else if tomorrow {
            format!("明日 {hhmm}")
        } else {
            format!("{}月{}日 {hhmm}", dt.month(), dt.day())
        }
    } else if same_day {
        format!("Today {hhmm}")
    } else if tomorrow {
        format!("Tomorrow {hhmm}")
    } else {
        format!("{:02}/{:02} {hhmm}", dt.month(), dt.day())
    }
}

/// Formats an optional deadline timestamp for inline edit (`YYYY-MM-DD HH:MM`).
pub fn format_deadline_input_ms(deadline_at_ms: Option<i64>) -> String {
    let Some(ms) = deadline_at_ms.filter(|&v| v > 0) else {
        return String::new();
    };
    let Some(dt_utc) = chrono::DateTime::from_timestamp_millis(ms) else {
        return String::new();
    };
    let dt = dt_utc.with_timezone(&Local);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

/// Parses an inline deadline input (`YYYY-MM-DD HH:MM` or `YYYY-MM-DD`) into local epoch ms.
pub fn parse_deadline_input_ms(raw: &str) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M") {
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .ok_or_else(|| "Invalid local date/time".to_string())?;
        return Ok(Some(local_dt.timestamp_millis()));
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(23, 59, 0) {
            let local_dt = Local
                .from_local_datetime(&naive)
                .earliest()
                .ok_or_else(|| "Invalid local date".to_string())?;
            return Ok(Some(local_dt.timestamp_millis()));
        }
    }
    Err("Use YYYY-MM-DD HH:MM or YYYY-MM-DD".to_string())
}

pub(super) fn editorial_ime_anchor(mode: EditorialFeedDisplayMode) -> ImeAnchorKey {
    match mode {
        EditorialFeedDisplayMode::Standalone => ImeAnchorKey::CommunityInput,
        EditorialFeedDisplayMode::DockedSidebar => ImeAnchorKey::SidePanelEditor,
    }
}

/// Renders the collapsible Brief, Generation, Filter, Manual Composer, and Taste/Schedule panel.
pub fn render_editorial_controls_panel(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let ed = &ws.state.editorial;
    let anchor = editorial_ime_anchor(mode);
    let active_input = ws.state.active_input;
    let preedit = ws.state.ime_preedit.as_deref();
    let is_dirty = ed.brief_is_dirty();
    let is_default_brief = normalize_brief_for_compare(&ed.brief_draft)
        == normalize_brief_for_compare(DEFAULT_EDITORIAL_BRIEF);
    let unread_n = ed.unread_count();
    let bookmarked_n = ed.bookmarked_count();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let next_run_str = format_editorial_next_run(ed.schedule.next_run_at_ms, now_ms, is_zh);
    let compact = mode == EditorialFeedDisplayMode::DockedSidebar;

    let brief_focused = active_input == ActiveCommunityInput::EditorialBrief;
    let topic_focused = active_input == ActiveCommunityInput::EditorialTopicPrompt;

    let mut panel = div()
        .id("editorial-controls-panel")
        .w_full()
        .min_w(px(0.0))
        .mt(px(12.0))
        .mb(px(14.0))
        .p(px(if compact { 12.0 } else { 15.0 }))
        .rounded(px(14.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_col()
        .gap(px(12.0));

    // --- 1. Brief Prompt Section ---
    panel = panel.child(
        div()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.text_primary())
                                    .child(tr_str(lang, "动态 Brief 提示词", "Feed Brief")),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(5.0))
                                    .bg(ob.bg_control())
                                    .text_size(px(10.5))
                                    .text_color(ob.text_muted())
                                    .child(format!("v{}", ed.brief_revision)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "改动保存后立即生成一条新动态",
                                "Real edits trigger a fresh post",
                            )),
                    ),
            )
            .child(
                div()
                    .id("editorial-brief-input-box")
                    .w_full()
                    .min_h(px(62.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(ob.bg_canvas())
                    .border_1()
                    .border_color(if brief_focused {
                        ob.accent()
                    } else {
                        ob.border_strong_hairline()
                    })
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            notify_caret_activity();
                            this.focus_editorial_input(ActiveCommunityInput::EditorialBrief, cx);
                        }),
                    )
                    .child(render_unified_multiline_input(
                        &ed.brief_draft,
                        if brief_focused { preedit } else { None },
                        tr_str(
                            lang,
                            "描述你最关心的截止提醒、工作流阻塞、账号/政策变动或长期关注项目…",
                            "Describe deadlines, workflow blockers, account/policy notices, and tracked projects…",
                        ),
                        brief_focused,
                        false,
                        13.0,
                        anchor,
                        &pal,
                    )),
            )
            // 1-click high-signal Brief focus presets
            .child({
                let presets: [(&'static str, &'static str, &'static str); 3] = [
                    (
                        "editorial-brief-preset-ops",
                        tr_str(lang, "截止与阻塞优先", "Deadlines & Blockers"),
                        tr_str(
                            lang,
                            "优先提醒即将到期的服务/续费/删除截止日、失败的工作流或等待确认的任务、OAuth 授权过期以及正在推进项目中的阻塞项。保持直接克制，不要空泛建议。",
                            "Prioritize concrete upcoming deadlines, renewals/deletions, failed workflows, pending approvals, expired OAuth connectors, and active project blockers. Stay direct and never generate generic tips.",
                        ),
                    ),
                    (
                        "editorial-brief-preset-eng",
                        tr_str(lang, "工程与 AI 动态", "AI & Engineering"),
                        tr_str(
                            lang,
                            "聚焦我在推进的工程项目、重要模型/框架版本变更、安全公告与即将到期的工程事项。仅在有真实依据或链接时生成，简洁易扫读。",
                            "Focus on active engineering work, important AI/framework releases, security advisories, and upcoming technical deadlines. Only surface grounded updates with real evidence.",
                        ),
                    ),
                    (
                        "editorial-brief-preset-billing",
                        tr_str(lang, "账单与政策合规", "Billing & Policy"),
                        tr_str(
                            lang,
                            "关注云服务账单额度、免费层回收/停机规则、隐私与 API 政策变更以及需要人工处理的订阅提醒，附上明确截止时间与操作入口。",
                            "Monitor cloud billing limits, free-tier reclamation notices, policy/API changes, and subscription deadlines with clear due dates and direct action links.",
                        ),
                    ),
                ];
                let mut row = div().flex().flex_wrap().items_center().gap(px(5.0));
                for (pid, label, preset_text) in presets {
                    let text_owned = preset_text.to_string();
                    row = row.child(
                        div()
                            .id(pid)
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded_full()
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(11.0))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.editorial.brief_draft = text_owned.clone();
                                    this.state.editorial.status_notice = None;
                                    cx.notify();
                                }),
                            )
                            .child(label),
                    );
                }
                row
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("editorial-brief-save-btn")
                                    .cursor_pointer()
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded(px(8.0))
                                    .bg(if is_dirty {
                                        ob.accent()
                                    } else {
                                        ob.bg_control()
                                    })
                                    .hover(|s| {
                                        s.bg(if is_dirty {
                                            ob.accent_hover()
                                        } else {
                                            ob.bg_control_hover()
                                        })
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_dirty {
                                        rgb(0xFFFFFF).into()
                                    } else {
                                        ob.text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.save_editorial_brief(cx);
                                        }),
                                    )
                                    .child(tr_str(lang, "保存并更新", "Save & Update")),
                            )
                            .when(!is_default_brief, |row| {
                                row.child(
                                    div()
                                        .id("editorial-brief-reset-btn")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(8.0))
                                        .hover(|s| s.bg(ob.hover()))
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.reset_editorial_brief_default(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "恢复默认", "Reset")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("editorial-generate-now-btn")
                            .when(!ed.is_generating, |el| el.cursor_pointer())
                            .when(ed.is_generating, |el| el.opacity(0.75))
                            .px(px(11.0))
                            .py(px(5.0))
                            .rounded(px(8.0))
                            .bg(if ed.is_generating {
                                ob.bg_control_active()
                            } else {
                                ob.bg_control()
                            })
                            .border_1()
                            .border_color(ob.border_hairline())
                            .when(!ed.is_generating, |el| {
                                el.hover(|s| s.bg(ob.bg_control_hover())).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.trigger_editorial_generate_now(cx);
                                    }),
                                )
                            })
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Sparkles,
                                12.5,
                                ob.accent_text(),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(if ed.is_generating {
                                        tr_str(lang, "正在生成…", "Generating…")
                                    } else {
                                        tr_str(lang, "立即生成", "Generate now")
                                    }),
                            ),
                    ),
            )
            // Optional specific topic instruction for on-demand generation
            .child(
                div()
                    .id("editorial-topic-prompt-input")
                    .w_full()
                    .h(px(32.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_canvas())
                    .border_1()
                    .border_color(if topic_focused {
                        ob.accent()
                    } else {
                        ob.border_hairline()
                    })
                    .cursor_text()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            notify_caret_activity();
                            this.focus_editorial_input(
                                ActiveCommunityInput::EditorialTopicPrompt,
                                cx,
                            );
                        }),
                    )
                    .child(openbot_stage_icon(
                        OpenBotStageIcon::Search,
                        12.0,
                        ob.text_dim(),
                    ))
                    .child(render_unified_single_line_input(
                        &ed.topic_prompt_draft,
                        if topic_focused { preedit } else { None },
                        tr_str(
                            lang,
                            "可选：输入指定主题按回车立即写一条…",
                            "Optional topic prompt (press Enter to generate)…",
                        ),
                        topic_focused,
                        false,
                        false,
                        12.0,
                        anchor,
                        &pal,
                    )),
            ),
    );

    // --- 2. Honest Status / Provider Unavailable Notice ---
    if let Some(ref reason) = ed.provider_unavailable_reason {
        panel = panel.child(render_provider_unavailable_banner(reason, &pal, lang, cx));
    } else if let Some((ref notice, is_err)) = ed.status_notice {
        panel = panel.child(render_editorial_status_banner(
            notice,
            is_err,
            ed.is_generating,
            &pal,
            lang,
            cx,
        ));
    }

    // --- 3. Filter Pills + Mark-All-Read + Manual Post Toggle ---
    let mut filters_row = div().flex().flex_wrap().items_center().gap(px(5.0));
    for f in EditorialFeedFilter::ALL {
        let active = ed.filter == f;
        let lbl = if f == EditorialFeedFilter::Unread && unread_n > 0 {
            format!("{} ({unread_n})", f.label(lang))
        } else if f == EditorialFeedFilter::Bookmarked && bookmarked_n > 0 {
            format!("{} ({bookmarked_n})", f.label(lang))
        } else {
            f.label(lang).to_string()
        };
        filters_row = filters_row.child(
            div()
                .id(SharedString::from(format!("editorial-filter-{f:?}")))
                .cursor_pointer()
                .px(px(9.0))
                .py(px(4.0))
                .rounded_full()
                .bg(if active {
                    ob.bg_control_active()
                } else {
                    Rgba::default()
                })
                .hover(|s| s.bg(ob.bg_control_hover()))
                .text_size(px(11.5))
                .font_weight(if active {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active {
                    ob.text_primary()
                } else {
                    ob.text_muted()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_editorial_filter(f, cx);
                    }),
                )
                .child(lbl),
        );
    }

    panel = panel.child(
        div()
            .pt(px(2.0))
            .border_t_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(filters_row)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(unread_n > 0, |row| {
                        row.child(
                            div()
                                .id("editorial-mark-all-read-btn")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .hover(|s| s.bg(ob.hover()))
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.mark_all_editorial_posts_read(cx);
                                    }),
                                )
                                .child(tr_str(lang, "全部已读", "Mark all read")),
                        )
                    })
                    .child(
                        div()
                            .id("editorial-manual-composer-toggle")
                            .cursor_pointer()
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .bg(if ed.manual_composer_open {
                                ob.bg_control_active()
                            } else {
                                ob.bg_control()
                            })
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .text_color(ob.text_secondary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_editorial_manual_composer(cx);
                                }),
                            )
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::Edit,
                                11.5,
                                ob.text_secondary(),
                            ))
                            .child(tr_str(lang, "手动发一条", "Write post")),
                    ),
            ),
    );

    // --- 4. Optional Compact Manual Post Composer ---
    if ed.manual_composer_open {
        let title_f = active_input == ActiveCommunityInput::EditorialManualTitle;
        let body_f = active_input == ActiveCommunityInput::EditorialManualBody;
        let url_f = active_input == ActiveCommunityInput::EditorialManualLinkUrl;
        let is_start_now = ed.manual_action_kind == EditorialActionKind::StartNow;

        panel = panel.child(
            div()
                .id("editorial-manual-composer")
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(ob.bg_canvas())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .id("editorial-manual-title-input")
                        .w_full()
                        .h(px(32.0))
                        .px(px(9.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if title_f {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::EditorialManualTitle,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &ed.manual_title_draft,
                            if title_f { preedit } else { None },
                            tr_str(lang, "标题（简短直白）", "Concise headline"),
                            title_f,
                            false,
                            false,
                            12.5,
                            anchor,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("editorial-manual-body-input")
                        .w_full()
                        .min_h(px(52.0))
                        .px(px(9.0))
                        .py(px(7.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if body_f {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .cursor_text()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::EditorialManualBody,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_multiline_input(
                            &ed.manual_body_draft,
                            if body_f { preedit } else { None },
                            tr_str(
                                lang,
                                "正文摘要（支持 [链接文字](https://...)）",
                                "Concise body (supports [link text](https://...))",
                            ),
                            body_f,
                            false,
                            12.5,
                            anchor,
                            &pal,
                        )),
                )
                .child(
                    div()
                        .id("editorial-manual-link-input")
                        .w_full()
                        .h(px(30.0))
                        .px(px(9.0))
                        .rounded(px(7.0))
                        .bg(ob.bg_surface())
                        .border_1()
                        .border_color(if url_f {
                            ob.accent()
                        } else {
                            ob.border_hairline()
                        })
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                notify_caret_activity();
                                this.focus_editorial_input(
                                    ActiveCommunityInput::EditorialManualLinkUrl,
                                    cx,
                                );
                            }),
                        )
                        .child(render_unified_single_line_input(
                            &ed.manual_link_url_draft,
                            if url_f { preedit } else { None },
                            tr_str(
                                lang,
                                "可选参考链接 https://…",
                                "Optional grounded link https://…",
                            ),
                            url_f,
                            false,
                            false,
                            12.0,
                            anchor,
                            &pal,
                        )),
                )
                .when_some(ed.manual_error.clone(), |col, err| {
                    col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(ob.danger())
                            .child(err),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id("editorial-manual-action-toggle")
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(ob.bg_control())
                                .hover(|s| s.bg(ob.bg_control_hover()))
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.editorial.manual_action_kind =
                                            match this.state.editorial.manual_action_kind {
                                                EditorialActionKind::Discuss => {
                                                    EditorialActionKind::StartNow
                                                }
                                                EditorialActionKind::StartNow => {
                                                    EditorialActionKind::Discuss
                                                }
                                            };
                                        cx.notify();
                                    }),
                                )
                                .child(if is_start_now {
                                    tr_str(lang, "底部按钮：立即开始", "Action: Start now")
                                } else {
                                    tr_str(lang, "底部按钮：讨论", "Action: Discuss")
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id("editorial-manual-cancel")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(7.0))
                                        .hover(|s| s.bg(ob.hover()))
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.toggle_editorial_manual_composer(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "取消", "Cancel")),
                                )
                                .child(
                                    div()
                                        .id("editorial-manual-publish")
                                        .cursor_pointer()
                                        .px(px(11.0))
                                        .py(px(4.5))
                                        .rounded(px(7.0))
                                        .bg(ob.accent())
                                        .hover(|s| s.bg(ob.accent_hover()))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(0xFFFFFF))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.submit_editorial_manual_post(cx);
                                            }),
                                        )
                                        .child(tr_str(lang, "发布到动态", "Publish")),
                                ),
                        ),
                ),
        );
    }

    // --- 5. Distilled Taste Summary + Local Schedule + Subtle Legacy Community Escape Hatch ---
    let taste_line = if !ed.taste.summary_text.trim().is_empty() {
        ed.taste.summary_text.trim().to_string()
    } else if !ed.taste.preferred_topics.is_empty() {
        ed.taste.preferred_topics.join(" · ")
    } else {
        tr_str(
            lang,
            "点赞、讨论或在主对话交流后将自动提炼你的口味偏好",
            "Likes, discussions, and main chat automatically distill your taste profile",
        )
        .to_string()
    };

    let schedule_line = if is_zh {
        format!("本地自主调度 · 下次预计 {next_run_str}")
    } else {
        format!("Local autonomous schedule · Next: {next_run_str}")
    };

    panel = panel.child(
        div()
            .pt(px(8.0))
            .border_t_1()
            .border_color(ob.border_hairline())
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_secondary())
                            .child(tr_str(lang, "口味总结", "Taste")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.5))
                            .text_color(ob.text_muted())
                            .line_clamp(2)
                            .child(taste_line),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(openbot_stage_icon(
                                OpenBotStageIcon::CalendarClock,
                                11.5,
                                ob.text_dim(),
                            ))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_dim())
                                    .child(schedule_line),
                            ),
                    )
                    .child(
                        div()
                            .id("editorial-open-legacy-community-hub")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(ob.hover()))
                            .text_size(px(11.0))
                            .text_color(ob.text_dim())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.enter_legacy_community_mode(cx);
                                }),
                            )
                            .child(tr_str(
                                lang,
                                "社区广场 / Bot 工作室 →",
                                "Community Hub / Bot Studio →",
                            )),
                    ),
            ),
    );

    panel.into_any_element()
}

/// Renders an honest, fail-closed notice when no AI provider is available for generation.
pub(super) fn render_provider_unavailable_banner(
    reason: &str,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id("editorial-provider-unavailable-banner")
        .w_full()
        .min_w(px(0.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(11.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_start()
                .gap(px(8.0))
                .child(
                    div().pt(px(2.0)).flex_shrink_0().child(openbot_stage_icon(
                        OpenBotStageIcon::TriangleAlert,
                        14.0,
                        ob.warning(),
                    )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(ob.text_secondary())
                        .child(reason.to_string()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id("editorial-unavailable-retry-btn")
                        .cursor_pointer()
                        .px(px(9.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .bg(ob.bg_control())
                        .hover(|s| s.bg(ob.bg_control_hover()))
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.trigger_editorial_generate_now(cx);
                            }),
                        )
                        .child(tr_str(lang, "重试", "Retry")),
                )
                .child(
                    div()
                        .id("editorial-open-provider-settings")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.5))
                        .rounded(px(7.0))
                        .bg(ob.accent())
                        .hover(|s| s.bg(ob.accent_hover()))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.open_editorial_provider_settings(cx);
                            }),
                        )
                        .child(tr_str(lang, "配置模型", "Configure AI")),
                ),
        )
        .into_any_element()
}

/// Renders a crisp, dismissible status / error feedback banner so generation failures or skipped
/// runs are never silently hidden from the user.
pub(super) fn render_editorial_status_banner(
    notice: &str,
    is_err: bool,
    is_generating: bool,
    pal: &fabushi_desktop_ui::theme::TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    div()
        .id("editorial-status-banner")
        .w_full()
        .min_w(px(0.0))
        .px(px(12.0))
        .py(px(9.0))
        .rounded(px(10.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(if is_err {
            ob.danger()
        } else {
            ob.border_strong_hairline()
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_start()
                .gap(px(7.0))
                .child(div().pt(px(2.0)).flex_shrink_0().child(openbot_stage_icon(
                    if is_err {
                        OpenBotStageIcon::TriangleAlert
                    } else {
                        OpenBotStageIcon::Sparkles
                    },
                    13.0,
                    if is_err {
                        ob.danger()
                    } else {
                        ob.accent_text()
                    },
                )))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .whitespace_normal()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(if is_err {
                            ob.danger()
                        } else {
                            ob.text_secondary()
                        })
                        .child(notice.to_string()),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(5.0))
                .when(!is_generating, |row| {
                    row.child(
                        div()
                            .id("editorial-status-retry-btn")
                            .cursor_pointer()
                            .px(px(8.5))
                            .py(px(4.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_control())
                            .hover(|s| s.bg(ob.bg_control_hover()))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_primary())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.trigger_editorial_generate_now(cx);
                                }),
                            )
                            .child(tr_str(lang, "重试", "Retry")),
                    )
                })
                .child(
                    div()
                        .id("editorial-status-dismiss-btn")
                        .cursor_pointer()
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(ob.hover()))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(ob.text_muted())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.dismiss_editorial_notice(cx);
                            }),
                        )
                        .child("×"),
                ),
        )
        .into_any_element()
}
