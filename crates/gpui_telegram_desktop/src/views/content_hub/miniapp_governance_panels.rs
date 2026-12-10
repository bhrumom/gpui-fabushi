#![forbid(unsafe_code)]

//! Inline Mini App governance UI panels embedded directly inside the Marketplace / App Store view:
//! 1. **Personal Web Shortcut Bar** (`+ 添加个人网页` — private, instant, never enters Public Store)
//! 2. **My Submissions & Domain Ownership Verification Panel** (`我的发布` — cryptographic proof
//!    via `.well-known`, DNS TXT, or HTML `<meta>`, plus live submission status & moderator feedback)
//! 3. **Role-Gated Admin Review Queue Panel** (`审核队列` — explicit approve / request_changes /
//!    reject / suspend / revoke workflow with reason codes & audit notes)

use fabushi_harness::apps::{ReviewReasonCode, format_publisher_label};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_package_contracts::AppDistributionKind;
use gpui_telegram_proto::miniapp_submission_contracts::{
    AdminReviewQueueItemDto, DomainChallengeDto, MyAppSubmissionItemDto, VerifiedDomainDto,
};

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::content_hub::apple_primitives::{
    EditableFieldState, apple_grouped_card, filter_pill, openbot_primary_cta_btn,
    openbot_secondary_btn, render_editable_field_box,
};
use crate::views::content_hub::miniapp_publish_modal::badge_pill;
use crate::views::content_hub::{
    ContentHubEvent, ContentHubInputTarget, ContentHubWorkspace, MiniAppStudioTab,
    ReviewerAccessState,
};

/// Selectable moderator reason codes surfaced in the Admin Review Queue panel.
const ADMIN_REASON_CODES: &[ReviewReasonCode] = &[
    ReviewReasonCode::DomainUnverified,
    ReviewReasonCode::ThirdPartyUnauthorizedWrapper,
    ReviewReasonCode::ImpersonationOrTrademark,
    ReviewReasonCode::MaliciousOrPhishing,
    ReviewReasonCode::PrivacyPolicyMissing,
    ReviewReasonCode::BrokenOrUnreachable,
    ReviewReasonCode::MetadataIncomplete,
    ReviewReasonCode::PolicyViolation,
];

/// Interactive desktop UI state for Personal Web Shortcuts, Domain Ownership Verification,
/// "我的发布" (My Submissions), and the role-gated Admin Review Queue.
#[derive(Debug, Clone)]
pub struct MiniAppGovernanceState {
    // 1. Personal Web Shortcut quick-add bar
    pub shortcut_bar_open: bool,
    pub shortcut_url: EditableFieldState,
    pub shortcut_title: EditableFieldState,
    pub shortcut_saving: bool,
    pub shortcut_error: Option<String>,
    pub shortcut_notice: Option<String>,

    // 2. My Submissions + Domain Ownership Verification inline panel
    pub my_submissions_open: bool,
    pub domain_host_input: EditableFieldState,
    pub active_challenge: Option<DomainChallengeDto>,
    pub selected_verify_method: String,
    pub is_creating_challenge: bool,
    pub is_verifying_domain: bool,
    pub domain_verify_error: Option<String>,
    pub domain_verify_notice: Option<String>,
    pub verified_domains: Vec<VerifiedDomainDto>,
    pub is_loading_domains: bool,

    // 3. Role-gated Admin Review Queue panel
    pub admin_queue_open: bool,
    pub admin_access: ReviewerAccessState,
    pub admin_status_filter: String,
    pub admin_queue_items: Vec<AdminReviewQueueItemDto>,
    pub is_loading_admin_queue: bool,
    pub admin_queue_error: Option<String>,
    pub admin_busy_app_id: Option<String>,
    pub admin_selected_reason_code: String,
    pub admin_review_notes: EditableFieldState,
}

impl Default for MiniAppGovernanceState {
    fn default() -> Self {
        Self {
            shortcut_bar_open: false,
            shortcut_url: EditableFieldState::default(),
            shortcut_title: EditableFieldState::default(),
            shortcut_saving: false,
            shortcut_error: None,
            shortcut_notice: None,
            my_submissions_open: false,
            domain_host_input: EditableFieldState::default(),
            active_challenge: None,
            selected_verify_method: "well_known_file".to_string(),
            is_creating_challenge: false,
            is_verifying_domain: false,
            domain_verify_error: None,
            domain_verify_notice: None,
            verified_domains: Vec::new(),
            is_loading_domains: false,
            admin_queue_open: false,
            admin_access: ReviewerAccessState::Unknown,
            admin_status_filter: "published".to_string(),
            admin_queue_items: Vec::new(),
            is_loading_admin_queue: false,
            admin_queue_error: None,
            admin_busy_app_id: None,
            admin_selected_reason_code: "domain_unverified".to_string(),
            admin_review_notes: EditableFieldState::default(),
        }
    }
}

impl MiniAppGovernanceState {
    pub fn has_any_preedit(&self) -> bool {
        self.shortcut_url.ime_preedit.is_some()
            || self.shortcut_title.ime_preedit.is_some()
            || self.domain_host_input.ime_preedit.is_some()
            || self.admin_review_notes.ime_preedit.is_some()
    }

    pub fn clear_all_preedits(&mut self) {
        self.shortcut_url.set_ime_preedit(None);
        self.shortcut_title.set_ime_preedit(None);
        self.domain_host_input.set_ime_preedit(None);
        self.admin_review_notes.set_ime_preedit(None);
    }

    pub fn reset_for_logout_or_account_switch(&mut self) {
        *self = Self::default();
    }
}

/// Maps any canonical backend Mini App status onto `(label, tone)` where tone is:
/// `1` = success (green), `2` = warning/pending (amber), `3` = danger (red), `0` = neutral.
pub fn miniapp_status_badge_meta(status: &str, lang: &str) -> (&'static str, u8) {
    match status.trim().to_ascii_lowercase().as_str() {
        "published" | "approved" => (tr_str(lang, "已上架", "Published"), 1),
        "private" | "private_exempt" => (tr_str(lang, "私密 · 免审核", "Private"), 0),
        "pending_domain_verification" => (tr_str(lang, "待验证域名", "Verify Domain"), 2),
        "pending_admin_review" => (tr_str(lang, "AI 自动审核", "AI Review"), 2),
        "changes_requested" => (tr_str(lang, "AI 审核未通过", "AI Needs Fixes"), 2),
        "rejected" => (tr_str(lang, "AI 审核未通过", "AI Rejected"), 3),
        "suspended" | "taken_down" => (tr_str(lang, "已下架", "Taken Down"), 3),
        "revoked" => (tr_str(lang, "已吊销", "Revoked"), 3),
        "quarantined" => (tr_str(lang, "已隔离", "Quarantined"), 3),
        "unpublished" => (tr_str(lang, "已下架", "Unpublished"), 0),
        "draft" => (tr_str(lang, "草稿", "Draft"), 0),
        _ => (tr_str(lang, "处理中", "Processing"), 0),
    }
}

fn tone_colors(tone: u8, pal: TdesktopThemePalette) -> (Rgba, Rgba, Rgba) {
    let ob = pal.openbot_palette();
    match tone {
        1 => {
            let fg = ob.success();
            (fg, Rgba { a: 0.14, ..fg }, Rgba { a: 0.30, ..fg })
        }
        2 => {
            let fg = ob.warning();
            (fg, Rgba { a: 0.14, ..fg }, Rgba { a: 0.30, ..fg })
        }
        3 => {
            let fg = ob.danger();
            (fg, Rgba { a: 0.14, ..fg }, Rgba { a: 0.32, ..fg })
        }
        _ => (ob.text_secondary(), ob.bg_control_active(), ob.border_hairline()),
    }
}

/// Renders the inline collapsible **"+ 添加个人网页"** (Personal Web Shortcut) bar.
pub fn render_personal_shortcut_bar(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let succ = ob.success();
    let danger = ob.danger();
    let url_field = ws.miniapp_gov.shortcut_url.clone();
    let title_field = ws.miniapp_gov.shortcut_title.clone();
    let url_focused = ws.active_input == ContentHubInputTarget::MiniAppShortcutUrl;
    let title_focused = ws.active_input == ContentHubInputTarget::MiniAppShortcutTitle;
    let saving = ws.miniapp_gov.shortcut_saving;
    let can_save = !url_field.text.trim().is_empty() && !saving;
    let err_msg = ws.miniapp_gov.shortcut_error.clone();
    let notice_msg = ws.miniapp_gov.shortcut_notice.clone();

    apple_grouped_card(pal)
        .p(px(14.0))
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(10.0))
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
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(
                                    &lang,
                                    "添加个人网页快捷方式",
                                    "Add Personal Web Shortcut",
                                )),
                        )
                        .child(badge_pill(
                            tr_str(&lang, "仅自己可见 · 不进入公共商店", "Private · Personal Only"),
                            ob.text_secondary(),
                            ob.bg_control_active(),
                            ob.border_hairline(),
                        )),
                )
                .child(
                    openbot_secondary_btn(
                        "miniapp-shortcut-bar-close",
                        tr_str(&lang, "收起", "Close"),
                        pal,
                    )
                    .px(px(9.0))
                    .py(px(3.5))
                    .text_size(px(11.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.miniapp_gov.shortcut_bar_open = false;
                            if matches!(
                                this.active_input,
                                ContentHubInputTarget::MiniAppShortcutUrl
                                    | ContentHubInputTarget::MiniAppShortcutTitle
                            ) {
                                this.blur_input();
                            }
                            cx.notify();
                        }),
                    ),
                ),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(tr_str(
                    &lang,
                    "无需域名验证或 AI 审核：可即时保存任意公开 HTTPS 网站供自己打开使用。若需面向所有用户公开发布到 Fabushi 商店，请使用「+ 发布小程序」完成域名所有权验证与官方订阅模型 AI 审核后自动上架。",
                    "Instant private bookmark with no review required. To list publicly in the Fabushi Store, use '+ Submit MiniApp' for domain ownership verification and Official Subscription AI Reviewer auto-publishing.",
                )),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_end()
                .gap(px(8.0))
                .child(
                    div().flex_1().min_w(px(220.0)).child(
                        render_editable_field_box(
                            "miniapp-shortcut-url-input",
                            &url_field,
                            "https://sarvakosa.com",
                            url_focused,
                            false,
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.focus_input(ContentHubInputTarget::MiniAppShortcutUrl, cx);
                            }),
                        ),
                    ),
                )
                .child(
                    div().w(px(200.0)).max_w_full().child(
                        render_editable_field_box(
                            "miniapp-shortcut-title-input",
                            &title_field,
                            tr_str(&lang, "名称（可选）", "Title (optional)"),
                            title_focused,
                            false,
                            pal,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.focus_input(ContentHubInputTarget::MiniAppShortcutTitle, cx);
                            }),
                        ),
                    ),
                )
                .child(
                    openbot_primary_cta_btn(
                        "miniapp-shortcut-save-btn",
                        if saving {
                            tr_str(&lang, "保存中…", "Saving…")
                        } else {
                            tr_str(&lang, "保存为个人快捷方式", "Save Shortcut")
                        },
                        pal,
                    )
                    .when(!can_save, |el| el.opacity(0.45))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if this.miniapp_gov.shortcut_saving {
                                return;
                            }
                            let url = this.miniapp_gov.shortcut_url.text.trim().to_string();
                            if url.is_empty() {
                                return;
                            }
                            let title = {
                                let t = this.miniapp_gov.shortcut_title.text.trim().to_string();
                                (!t.is_empty()).then_some(t)
                            };
                            this.miniapp_gov.shortcut_saving = true;
                            this.miniapp_gov.shortcut_error = None;
                            this.miniapp_gov.shortcut_notice = None;
                            cx.emit(ContentHubEvent::SavePersonalWebShortcut { url, title });
                            cx.notify();
                        }),
                    ),
                ),
        )
        .when_some(err_msg, |col, err| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        .when_some(notice_msg, |col, note| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..succ })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..succ })
                    .text_size(px(11.5))
                    .text_color(succ)
                    .child(note),
            )
        })
}

/// Renders the inline **"我的发布 & 域名所有权验证"** panel inside Mini Apps.
pub fn render_my_submissions_and_domains_panel(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let succ = ob.success();
    let danger = ob.danger();
    let host_field = ws.miniapp_gov.domain_host_input.clone();
    let host_focused = ws.active_input == ContentHubInputTarget::MiniAppDomainHost;
    let creating = ws.miniapp_gov.is_creating_challenge;
    let verifying = ws.miniapp_gov.is_verifying_domain;
    let can_create = !host_field.text.trim().is_empty() && !creating;
    let selected_method = ws.miniapp_gov.selected_verify_method.clone();
    let active_challenge = ws.miniapp_gov.active_challenge.clone();
    let verified_domains = ws.miniapp_gov.verified_domains.clone();
    let remote_submissions = ws.miniapp_publish_modal.remote_submissions.clone();
    let is_loading_subs = ws.miniapp_publish_modal.is_loading_submissions;
    let subs_error = ws.miniapp_publish_modal.submissions_error.clone();
    let managing_app_id = ws.miniapp_publish_modal.managing_app_id.clone();
    let domain_err = ws.miniapp_gov.domain_verify_error.clone();
    let domain_note = ws.miniapp_gov.domain_verify_notice.clone();

    apple_grouped_card(pal)
        .p(px(16.0))
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(14.0))
        // Panel Header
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
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(15.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(
                                    &lang,
                                    "我的发布与域名所有权验证",
                                    "My Submissions & Domain Verification",
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(tr_str(
                                    &lang,
                                    "公开发布第三方网站须先证明域名所有权，随后经安全预检与 Fabushi 官方订阅模型 AI 审核通过后即自动上架（私密发布仅自己可见且免审核）",
                                    "Public Web Apps require domain ownership verification, automated preflight, and Official Subscription AI Reviewer approval for instant auto-publishing (Private apps bypass review).",
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            openbot_secondary_btn(
                                "miniapp-mysub-refresh-btn",
                                if is_loading_subs {
                                    tr_str(&lang, "刷新中…", "Refreshing…")
                                } else {
                                    tr_str(&lang, "刷新", "Refresh")
                                },
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::MiniAppRefreshMySubmissionsAndDomains);
                                }),
                            ),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-mysub-chat-publish-btn",
                                tr_str(&lang, "✦ 和 Bot 发起发布", "✦ Publish with Bot"),
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.emit(ContentHubEvent::OpenMiniAppPublishStudio {
                                        initial_tab: MiniAppStudioTab::Website,
                                    });
                                }),
                            ),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-mysub-close-btn",
                                tr_str(&lang, "收起", "Close"),
                                pal,
                            )
                            .px(px(9.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.miniapp_gov.my_submissions_open = false;
                                    if this.active_input == ContentHubInputTarget::MiniAppDomainHost
                                    {
                                        this.blur_input();
                                    }
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        )
        // Section A: Verified Domains + Challenge Flow
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(10.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "{} ({})",
                                    tr_str(&lang, "我的已验证域名", "My Verified Domains"),
                                    verified_domains.len()
                                )),
                        ),
                )
                .when(!verified_domains.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(verified_domains.iter().map(|d| {
                                badge_pill(
                                    format!("✓ {} ({})", d.normalized_host, d.method),
                                    succ,
                                    Rgba { a: 0.14, ..succ },
                                    Rgba { a: 0.30, ..succ },
                                )
                            })),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_end()
                        .gap(px(8.0))
                        .child(
                            div().flex_1().min_w(px(220.0)).child(
                                render_editable_field_box(
                                    "miniapp-domain-host-input",
                                    &host_field,
                                    tr_str(
                                        &lang,
                                        "输入您拥有的域名或网址（例如 example.com）",
                                        "Enter your domain or HTTPS URL (e.g. example.com)",
                                    ),
                                    host_focused,
                                    false,
                                    pal,
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.focus_input(
                                            ContentHubInputTarget::MiniAppDomainHost,
                                            cx,
                                        );
                                    }),
                                ),
                            ),
                        )
                        .child(
                            openbot_primary_cta_btn(
                                "miniapp-domain-challenge-create-btn",
                                if creating {
                                    tr_str(&lang, "生成中…", "Generating…")
                                } else {
                                    tr_str(&lang, "生成验证令牌", "Generate Token")
                                },
                                pal,
                            )
                            .when(!can_create, |el| el.opacity(0.45))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    if this.miniapp_gov.is_creating_challenge {
                                        return;
                                    }
                                    let host =
                                        this.miniapp_gov.domain_host_input.text.trim().to_string();
                                    if host.is_empty() {
                                        return;
                                    }
                                    this.miniapp_gov.is_creating_challenge = true;
                                    this.miniapp_gov.domain_verify_error = None;
                                    this.miniapp_gov.domain_verify_notice = None;
                                    cx.emit(ContentHubEvent::MiniAppCreateDomainChallenge {
                                        host_or_url: host,
                                    });
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .when_some(active_challenge, |col, chg| {
                    col.child(render_domain_challenge_box(
                        &chg,
                        &selected_method,
                        verifying,
                        pal,
                        &lang,
                        cx,
                    ))
                })
                .when_some(domain_err, |col, err| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.12, ..danger })
                            .border_1()
                            .border_color(Rgba { a: 0.30, ..danger })
                            .text_size(px(11.5))
                            .text_color(danger)
                            .child(err),
                    )
                })
                .when_some(domain_note, |col, note| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.12, ..succ })
                            .border_1()
                            .border_color(Rgba { a: 0.30, ..succ })
                            .text_size(px(11.5))
                            .text_color(succ)
                            .child(note),
                    )
                }),
        )
        // Section B: Submitted Store Apps
        .when_some(subs_error, |col, err| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(format!(
                            "{} ({})",
                            tr_str(&lang, "商店提交记录", "Store Submissions"),
                            remote_submissions.len()
                        )),
                )
                .when(remote_submissions.is_empty() && !is_loading_subs, |inner| {
                    inner.child(
                        div()
                            .p(px(12.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(12.0))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                &lang,
                                "暂无公开商店提交记录。完成域名验证后，可点击「+ 发布小程序」提交审核。",
                                "No public store submissions yet. Verify your domain above, then click '+ Submit MiniApp'.",
                            )),
                    )
                })
                .children(remote_submissions.iter().map(|item| {
                    render_my_submission_card(item, managing_app_id.as_deref(), pal, &lang, cx)
                })),
        )
}

fn render_domain_challenge_box(
    chg: &DomainChallengeDto,
    selected_method: &str,
    verifying: bool,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let methods: &[(&str, &str, &str)] = &[
        ("well_known_file", "1. HTTPS .well-known 文件", "1. .well-known File"),
        ("dns_txt", "2. DNS TXT 记录", "2. DNS TXT"),
        ("html_meta", "3. HTML <meta> 标签", "3. HTML <meta>"),
    ];
    let (guide_title, copy_value) = match selected_method {
        "dns_txt" => (
            format!(
                "{}: {}  ({}: {})",
                tr_str(lang, "推荐主机记录", "Recommended TXT host"),
                chg.instructions.dns_txt_host,
                tr_str(lang, "或根域名", "or apex"),
                chg.instructions.dns_txt_apex_host
            ),
            chg.token.clone(),
        ),
        "html_meta" => (
            tr_str(
                lang,
                "请将下方 <meta> 标签放入首页 <head> 中：",
                "Place this <meta> tag inside your homepage <head>:",
            )
            .to_string(),
            chg.instructions.html_meta_tag.clone(),
        ),
        _ => (
            format!(
                "{}: {}",
                tr_str(lang, "请将令牌纯文本发布到", "Host the exact token at"),
                chg.instructions.well_known_txt_url
            ),
            chg.token.clone(),
        ),
    };
    let copy_tok = copy_value.clone();
    let chg_id_verify = chg.challenge_id.clone();
    let method_verify = selected_method.to_string();

    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(9.0))
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(format!(
                            "{}: {}",
                            tr_str(lang, "待验证域名", "Domain Challenge"),
                            chg.normalized_host
                        )),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .child(format!("ID: {}", chg.challenge_id)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(methods.iter().map(|&(slug, zh, en)| {
                    let s_owned = slug.to_string();
                    filter_pill(
                        SharedString::from(format!("miniapp-verify-method-{slug}")),
                        tr_str(lang, zh, en),
                        selected_method == slug,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.miniapp_gov.selected_verify_method = s_owned.clone();
                            cx.notify();
                        }),
                    )
                })),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(ob.text_secondary())
                .child(guide_title),
        )
        .child(
            div()
                .w_full()
                .p(px(8.0))
                .rounded(px(7.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .text_size(px(11.0))
                .text_color(ob.text_primary())
                .child(copy_value),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    openbot_secondary_btn(
                        "miniapp-domain-copy-token-btn",
                        tr_str(lang, "复制验证内容", "Copy Verification Value"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, _, _, cx| {
                            cx.emit(ContentHubEvent::MiniAppStudioCopyText {
                                text: copy_tok.clone(),
                                label: "verification token".to_string(),
                            });
                        }),
                    ),
                )
                .child(
                    openbot_primary_cta_btn(
                        "miniapp-domain-verify-now-btn",
                        if verifying {
                            tr_str(lang, "验证中…", "Verifying…")
                        } else {
                            tr_str(lang, "立即验证域名", "Verify Domain Now")
                        },
                        pal,
                    )
                    .when(verifying, |el| el.opacity(0.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if this.miniapp_gov.is_verifying_domain {
                                return;
                            }
                            this.miniapp_gov.is_verifying_domain = true;
                            this.miniapp_gov.domain_verify_error = None;
                            this.miniapp_gov.domain_verify_notice = None;
                            cx.emit(ContentHubEvent::MiniAppVerifyDomainChallenge {
                                challenge_id: chg_id_verify.clone(),
                                method: Some(method_verify.clone()),
                            });
                            cx.notify();
                        }),
                    ),
                ),
        )
}

fn render_my_submission_card(
    item: &MyAppSubmissionItemDto,
    managing_app_id: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let (st_lbl, st_tone) = miniapp_status_badge_meta(&item.status, lang);
    let (st_fg, st_bg, st_bd) = tone_colors(st_tone, pal);
    let status_lower = item.status.trim().to_ascii_lowercase();
    let is_published = status_lower == "published";
    let is_unpublished = status_lower == "unpublished";
    let is_busy = managing_app_id == Some(item.app_id.as_str());
    let advisory_score = item.ai_advisory_score.or(item.review_score);
    let reasons_text: Vec<String> = item
        .review_reason_codes
        .iter()
        .map(|code| {
            ReviewReasonCode::parse(code)
                .map(|r| r.label(lang).to_string())
                .unwrap_or_else(|| code.clone())
        })
        .collect();
    let aid_open = item.app_id.clone();
    let slug_open = item.slug.clone();
    let aid_unpub = item.app_id.clone();
    let aid_repub = item.app_id.clone();

    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(ob.bg_control())
        .border_1()
        .border_color(ob.border_hairline())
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
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!("{} v{}", item.name, item.version)),
                        )
                        .child(badge_pill(
                            match item.distribution_kind {
                                AppDistributionKind::HostedUrl => {
                                    tr_str(lang, "网站应用", "Web App")
                                }
                                AppDistributionKind::FappBundle => ".fapp",
                            },
                            ob.text_secondary(),
                            ob.bg_control_active(),
                            ob.border_hairline(),
                        ))
                        .child(badge_pill(st_lbl, st_fg, st_bg, st_bd))
                        .when(item.domain_verified, |row| {
                            let host_lbl = item
                                .verified_domain
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .map(|h| format!("✓ {}", h))
                                .unwrap_or_else(|| {
                                    tr_str(lang, "✓ 已验证域名", "✓ Domain Verified").to_string()
                                });
                            row.child(badge_pill(
                                host_lbl,
                                succ,
                                Rgba { a: 0.14, ..succ },
                                Rgba { a: 0.30, ..succ },
                            ))
                        })
                        .when_some(advisory_score, |row, score| {
                            row.child(badge_pill(
                                if lang.starts_with("zh") {
                                    format!("AI 辅助评估 {score}/100")
                                } else {
                                    format!("AI Risk Score {score}/100")
                                },
                                ob.text_secondary(),
                                ob.bg_surface(),
                                ob.border_hairline(),
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(is_published, |row| {
                            row.child(
                                openbot_secondary_btn(
                                    SharedString::from(format!("mysub-open-{}", item.app_id)),
                                    tr_str(lang, "打开", "Open"),
                                    pal,
                                )
                                .px(px(9.0))
                                .py(px(4.0))
                                .text_size(px(11.0))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        cx.emit(ContentHubEvent::MiniAppStudioOpenPublishedApp {
                                            app_id: aid_open.clone(),
                                            slug: slug_open.clone(),
                                        });
                                    }),
                                ),
                            )
                            .child(
                                openbot_secondary_btn(
                                    SharedString::from(format!("mysub-unpub-{}", item.app_id)),
                                    if is_busy {
                                        tr_str(lang, "处理中…", "Working…")
                                    } else {
                                        tr_str(lang, "下架", "Unpublish")
                                    },
                                    pal,
                                )
                                .px(px(9.0))
                                .py(px(4.0))
                                .text_size(px(11.0))
                                .when(is_busy, |el| el.opacity(0.5))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        if is_busy {
                                            return;
                                        }
                                        cx.emit(ContentHubEvent::MiniAppStudioManageSubmission {
                                            app_id: aid_unpub.clone(),
                                            action: "unpublish".to_string(),
                                        });
                                    }),
                                ),
                            )
                        })
                        .when(is_unpublished, |row| {
                            row.child(
                                openbot_secondary_btn(
                                    SharedString::from(format!("mysub-repub-{}", item.app_id)),
                                    tr_str(lang, "重新上架", "Republish"),
                                    pal,
                                )
                                .px(px(9.0))
                                .py(px(4.0))
                                .text_size(px(11.0))
                                .when(is_busy, |el| el.opacity(0.5))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |_this, _, _, cx| {
                                        if is_busy {
                                            return;
                                        }
                                        cx.emit(ContentHubEvent::MiniAppStudioManageSubmission {
                                            app_id: aid_repub.clone(),
                                            action: "republish".to_string(),
                                        });
                                    }),
                                ),
                            )
                        }),
                ),
        )
        .when(
            item.review_notes.as_deref().is_some_and(|s| !s.trim().is_empty())
                || !reasons_text.is_empty(),
            |col| {
                let mut feedback = String::new();
                if !reasons_text.is_empty() {
                    feedback.push_str(&reasons_text.join(" · "));
                }
                if let Some(notes) = item.review_notes.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if !feedback.is_empty() {
                        feedback.push_str(" — ");
                    }
                    feedback.push_str(notes);
                }
                col.child(
                    div()
                        .px(px(9.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(Rgba { a: 0.10, ..warn })
                        .border_1()
                        .border_color(Rgba { a: 0.28, ..warn })
                        .text_size(px(11.0))
                        .text_color(ob.text_primary())
                        .child(format!(
                            "{}: {feedback}",
                            tr_str(lang, "审核意见", "Review Feedback")
                        )),
                )
            },
        )
}

/// Renders the role-gated **"审核队列"** (Admin Review Queue) panel inside Mini Apps.
pub fn render_admin_review_queue_panel(
    ws: &mut ContentHubWorkspace,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.clone();
    let danger = ob.danger();
    let status_filter = ws.miniapp_gov.admin_status_filter.clone();
    let items = ws.miniapp_gov.admin_queue_items.clone();
    let is_loading = ws.miniapp_gov.is_loading_admin_queue;
    let queue_err = ws.miniapp_gov.admin_queue_error.clone();
    let busy_app_id = ws.miniapp_gov.admin_busy_app_id.clone();
    let selected_reason = ws.miniapp_gov.admin_selected_reason_code.clone();
    let notes_field = ws.miniapp_gov.admin_review_notes.clone();
    let notes_focused = ws.active_input == ContentHubInputTarget::MiniAppAdminNotes;

    let filter_tabs: &[(&str, &str, &str)] = &[
        ("published", "已上架", "Published"),
        ("changes_requested", "AI 审核未通过", "AI Needs Fixes"),
        ("suspended", "已下架", "Taken Down"),
        ("all", "全部", "All"),
    ];

    apple_grouped_card(pal)
        .p(px(16.0))
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(format!(
                            "{} ({})",
                            tr_str(&lang, "Fabushi 小程序 AI 审核记录", "Fabushi Mini App AI Moderation"),
                            items.len()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            openbot_secondary_btn(
                                "miniapp-admin-queue-refresh",
                                if is_loading {
                                    tr_str(&lang, "加载中…", "Loading…")
                                } else {
                                    tr_str(&lang, "刷新记录", "Refresh")
                                },
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    let st = (this.miniapp_gov.admin_status_filter != "all")
                                        .then(|| this.miniapp_gov.admin_status_filter.clone());
                                    cx.emit(ContentHubEvent::MiniAppRefreshAdminQueue {
                                        status: st,
                                    });
                                }),
                            ),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-admin-queue-close",
                                tr_str(&lang, "收起", "Close"),
                                pal,
                            )
                            .px(px(9.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.miniapp_gov.admin_queue_open = false;
                                    if this.active_input
                                        == ContentHubInputTarget::MiniAppAdminNotes
                                    {
                                        this.blur_input();
                                    }
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        )
        // Status Filter Pills
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(filter_tabs.iter().map(|&(slug, zh, en)| {
                    let s_owned = slug.to_string();
                    filter_pill(
                        SharedString::from(format!("miniapp-admin-filter-{slug}")),
                        tr_str(&lang, zh, en),
                        status_filter == slug,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.miniapp_gov.admin_status_filter = s_owned.clone();
                            let req_status = (s_owned != "all").then(|| s_owned.clone());
                            cx.emit(ContentHubEvent::MiniAppRefreshAdminQueue {
                                status: req_status,
                            });
                            cx.notify();
                        }),
                    )
                })),
        )
        // Governance Reason Code + Notes Bar
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.0))
                        .children(ADMIN_REASON_CODES.iter().map(|&rc| {
                            let code_str = rc.as_str().to_string();
                            filter_pill(
                                SharedString::from(format!("miniapp-admin-reason-{}", rc.as_str())),
                                rc.label(&lang),
                                selected_reason == rc.as_str(),
                                pal,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.miniapp_gov.admin_selected_reason_code = code_str.clone();
                                    cx.notify();
                                }),
                            )
                        })),
                )
                .child(
                    render_editable_field_box(
                        "miniapp-admin-review-notes-input",
                        &notes_field,
                        tr_str(
                            &lang,
                            "治理备注（要求修改/下架/暂停时附带给开发者的具体说明）",
                            "Governance notes (included with request_changes / reject / suspend)",
                        ),
                        notes_focused,
                        false,
                        pal,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.focus_input(ContentHubInputTarget::MiniAppAdminNotes, cx);
                        }),
                    ),
                ),
        )
        .when_some(queue_err, |col, err| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        .when(items.is_empty() && !is_loading, |col| {
            col.child(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(12.0))
                    .text_color(ob.text_muted())
                    .child(tr_str(
                        &lang,
                        "当前筛选条件下没有匹配的小程序记录。",
                        "No Mini App records match the active filter.",
                    )),
            )
        })
        .children(items.iter().map(|item| {
            render_admin_queue_item_card(item, busy_app_id.as_deref(), pal, &lang, cx)
        }))
}

fn render_admin_queue_item_card(
    item: &AdminReviewQueueItemDto,
    busy_app_id: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<ContentHubWorkspace>,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let is_busy = busy_app_id == Some(item.app_id.as_str());
    let (st_lbl, st_tone) = miniapp_status_badge_meta(&item.status, lang);
    let (st_fg, st_bg, st_bd) = tone_colors(st_tone, pal);
    let publisher = format_publisher_label(
        item.publisher_username.as_deref(),
        item.verified_domain.as_deref(),
        item.canonical_origin.as_deref(),
    );
    let aid_approve = item.app_id.clone();
    let ver_approve = item.version.clone();
    let aid_changes = item.app_id.clone();
    let ver_changes = item.version.clone();
    let aid_reject = item.app_id.clone();
    let ver_reject = item.version.clone();
    let status_lower = item.status.trim().to_ascii_lowercase();

    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(ob.bg_control())
        .border_1()
        .border_color(ob.border_hairline())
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
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!("{} v{}", item.name, item.version)),
                        )
                        .child(badge_pill(st_lbl, st_fg, st_bg, st_bd))
                        .child(if item.domain_verified {
                            let dom = item
                                .verified_domain
                                .as_deref()
                                .unwrap_or("verified");
                            let method = item
                                .domain_verification_method
                                .as_deref()
                                .unwrap_or("proof");
                            badge_pill(
                                format!("✓ {dom} ({method})"),
                                succ,
                                Rgba { a: 0.14, ..succ },
                                Rgba { a: 0.30, ..succ },
                            )
                        } else if item.distribution_kind == AppDistributionKind::HostedUrl {
                            badge_pill(
                                tr_str(lang, "⚠ 未验证域名", "⚠ Unverified Domain"),
                                warn,
                                Rgba { a: 0.14, ..warn },
                                Rgba { a: 0.30, ..warn },
                            )
                        } else {
                            badge_pill(
                                ".fapp",
                                ob.text_secondary(),
                                ob.bg_surface(),
                                ob.border_hairline(),
                            )
                        })
                        .when_some(item.ai_advisory_score, |row, score| {
                            row.child(badge_pill(
                                format!("AI {score}/100"),
                                ob.text_secondary(),
                                ob.bg_surface(),
                                ob.border_hairline(),
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!("{publisher} · uid:{}", item.publisher_user_id)),
                ),
        )
        .when_some(
            item.launch_url
                .as_deref()
                .or(item.canonical_origin.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            |col, url| {
                col.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .truncate()
                        .child(format!("URL: {url}")),
                )
            },
        )
        .when_some(
            item.ai_advisory_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            |col, summary| {
                col.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!(
                            "{}: {summary}",
                            tr_str(lang, "AI 辅助评估摘要", "AI Advisory Summary")
                        )),
                )
            },
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(6.0))
                .when(status_lower != "published", |row| {
                    row.child(
                        openbot_primary_cta_btn(
                            SharedString::from(format!("admin-approve-{}", item.app_id)),
                            tr_str(lang, "批准上架", "Approve"),
                            pal,
                        )
                        .px(px(10.0))
                        .py(px(4.5))
                        .text_size(px(11.5))
                        .when(is_busy, |el| el.opacity(0.5))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if is_busy {
                                    return;
                                }
                                let notes = {
                                    let t =
                                        this.miniapp_gov.admin_review_notes.text.trim().to_string();
                                    (!t.is_empty()).then_some(t)
                                };
                                cx.emit(ContentHubEvent::MiniAppSubmitAdminDecision {
                                    app_id: aid_approve.clone(),
                                    version: Some(ver_approve.clone()),
                                    decision: "approve".to_string(),
                                    reason_codes: Vec::new(),
                                    notes,
                                });
                            }),
                        ),
                    )
                })
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("admin-changes-{}", item.app_id)),
                        tr_str(lang, "要求修改", "Request Changes"),
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .when(is_busy, |el| el.opacity(0.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if is_busy {
                                return;
                            }
                            let reason = this.miniapp_gov.admin_selected_reason_code.clone();
                            let notes = {
                                let t = this.miniapp_gov.admin_review_notes.text.trim().to_string();
                                (!t.is_empty()).then_some(t)
                            };
                            cx.emit(ContentHubEvent::MiniAppSubmitAdminDecision {
                                app_id: aid_changes.clone(),
                                version: Some(ver_changes.clone()),
                                decision: "request_changes".to_string(),
                                reason_codes: vec![reason],
                                notes,
                            });
                        }),
                    ),
                )
                .child(
                    openbot_secondary_btn(
                        SharedString::from(format!("admin-reject-{}", item.app_id)),
                        if status_lower == "published" {
                            tr_str(lang, "暂停上架", "Suspend")
                        } else {
                            tr_str(lang, "拒绝", "Reject")
                        },
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .text_color(danger)
                    .when(is_busy, |el| el.opacity(0.5))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if is_busy {
                                return;
                            }
                            let reason = this.miniapp_gov.admin_selected_reason_code.clone();
                            let notes = {
                                let t = this.miniapp_gov.admin_review_notes.text.trim().to_string();
                                (!t.is_empty()).then_some(t)
                            };
                            let decision = if status_lower == "published" {
                                "suspend".to_string()
                            } else {
                                "reject".to_string()
                            };
                            cx.emit(ContentHubEvent::MiniAppSubmitAdminDecision {
                                app_id: aid_reject.clone(),
                                version: Some(ver_reject.clone()),
                                decision,
                                reason_codes: vec![reason],
                                notes,
                            });
                        }),
                    ),
                ),
        )
}
