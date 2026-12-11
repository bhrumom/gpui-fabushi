#![forbid(unsafe_code)]

//! Chat-native Fabushi MiniApp Studio prompt builders and local `~/.fabushi/miniapp-studio/*`
//! project scanner helpers.
//!
//! All MiniApp & hosted-website submission, Stage-1 security preflight, explicit local AI quota
//! authorization (`BotAssistCard::MiniAppReviewAuth`), Official Local AI Review, and App Store
//! publishing now execute seamlessly inline inside the chat conversation without popup modals.

use std::fs;
use std::path::PathBuf;

use fabushi_harness::apps::{
    AppDistributionKind as HarnessDistributionKind, LocalAiReviewAttestation,
    OFFICIAL_REVIEW_MIN_CONTENT_SCORE, OFFICIAL_REVIEW_MIN_OVERALL_SCORE,
    OFFICIAL_REVIEW_MIN_PRIVACY_SCORE, OFFICIAL_REVIEW_MIN_SECURITY_SCORE,
    OFFICIAL_REVIEW_RUBRIC_VERSION, PreflightReport, ReviewDecision, ReviewProgressEvent,
    SubmissionDraft, SubmissionStatus, WebsiteDraftOverrides, WebsiteInspectionReport,
    default_miniapp_studio_root,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_agent::hermes::ReviewQuotaProviderInfo;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind as ProtoDistributionKind, miniapp_category_matches_filter,
    normalize_miniapp_category,
};
use gpui_telegram_proto::miniapp_repo_contracts::MiniAppReleaseChannel;
use gpui_telegram_proto::miniapp_submission_contracts::{
    MyAppSubmissionItemDto, SubmitStoreAppResponse,
};

use crate::components::ui::TextInputController;
use crate::i18n::tr_str;
use crate::theme::{IconName, TdesktopThemePalette, tg_icon_rgba};
use crate::views::content_hub::apple_primitives::{
    EditableFieldState, apple_grouped_card, filter_pill, openbot_primary_cta_btn,
    openbot_secondary_btn, render_editable_field_box,
};
use crate::views::content_hub::miniapp_repo_panel::{
    MiniAppRepoPanelState, render_miniapp_repo_management_panel,
};
use crate::views::content_hub::{ContentHubEvent, ContentHubWorkspace};

/// Quick category selector chips offered in the MiniApp publishing studio so authors
/// can pick `游戏 (game)`, `工具 (tool)`, etc. in one click while keeping the exact same
/// publishing pipeline.
pub const MINIAPP_PUBLISH_CATEGORY_CHIPS: &[(&str, &str, &str)] = &[
    ("tool", "工具 (tool)", "Tool"),
    ("game", "游戏 (game)", "Game"),
    ("productivity", "效率 (productivity)", "Productivity"),
    ("ai", "AI (ai)", "AI"),
    ("entertainment", "娱乐 (entertainment)", "Entertainment"),
    ("education", "教育 (education)", "Education"),
    ("other", "其他", "Other"),
];

/// Logical entry intent routed from App Store / Marketplace triggers into Fabushi Bot chat
/// (and tab discriminator for [`MiniAppPublishModalState`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MiniAppStudioTab {
    #[default]
    Website,
    FappPackage,
    MySubmissions,
}

/// Editable text field target inside [`MiniAppPublishModalState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MiniAppPublishField {
    WebsiteUrl,
    SiteName,
    SiteTagline,
    SiteDescription,
    SiteCategory,
    SiteTags,
    SiteIconUrl,
    SiteAttribution,
    PackagePath,
    RepoReleaseNotes,
    RepoGitHubUrl,
}

impl MiniAppPublishField {
    const WEBSITE_FIELDS: &'static [Self] = &[
        Self::WebsiteUrl,
        Self::SiteName,
        Self::SiteCategory,
        Self::SiteTagline,
        Self::SiteTags,
        Self::SiteDescription,
        Self::SiteIconUrl,
        Self::SiteAttribution,
    ];

    pub fn is_multiline(self) -> bool {
        matches!(self, Self::SiteDescription | Self::RepoReleaseNotes)
    }

    pub fn next_in_tab(self, tab: MiniAppStudioTab, reverse: bool) -> Self {
        match tab {
            MiniAppStudioTab::Website => {
                let list = Self::WEBSITE_FIELDS;
                let idx = list.iter().position(|&f| f == self).unwrap_or(0);
                let next = if reverse {
                    (idx + list.len() - 1) % list.len()
                } else {
                    (idx + 1) % list.len()
                };
                list[next]
            }
            MiniAppStudioTab::FappPackage => Self::PackagePath,
            MiniAppStudioTab::MySubmissions => match self {
                Self::RepoReleaseNotes => Self::RepoGitHubUrl,
                Self::RepoGitHubUrl => Self::RepoReleaseNotes,
                _ => Self::RepoReleaseNotes,
            },
        }
    }
}
/// One scanned local MiniApp project directory discovered under `~/.fabushi/miniapp-studio/*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStudioProjectEntry {
    pub folder_name: String,
    pub path: String,
    pub display_name: String,
    pub app_id: Option<String>,
    pub version: Option<String>,
}

/// Scans `~/.fabushi/miniapp-studio/*` (or canonical `default_miniapp_studio_root()`) for local
/// MiniApp project folders created via Bot co-creation or SDK scaffolding.
pub fn scan_local_miniapp_studio_projects() -> Vec<LocalStudioProjectEntry> {
    let Ok(root) = default_miniapp_studio_root() else {
        return Vec::new();
    };
    scan_studio_projects_in_dir(&root)
}

/// Scans an explicit studio root directory for valid MiniApp/Plugin project directories or
/// standard plugin archives (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or legacy `.fapp`).
pub fn scan_studio_projects_in_dir(root: &std::path::Path) -> Vec<LocalStudioProjectEntry> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path: PathBuf = entry.path();
        let Some(folder_name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if folder_name.starts_with('.') {
            continue;
        }
        let is_dir = path.is_dir();
        let is_archive = path.is_file()
            && fabushi_harness::apps::is_supported_plugin_archive_filename(&folder_name);
        if !is_dir && !is_archive {
            continue;
        }
        let mut display_name = folder_name.clone();
        let mut app_id = None;
        let mut version = None;
        if is_dir {
            let manifest_path = path.join("manifest.json");
            if let Ok(raw) = fs::read_to_string(&manifest_path) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(n) = val
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        display_name = n.to_string();
                    }
                    app_id = val
                        .get("id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    version = val
                        .get("version")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
            }
        }
        found.push(LocalStudioProjectEntry {
            folder_name,
            path: path.to_string_lossy().into_owned(),
            display_name,
            app_id,
            version,
        });
    }
    found.sort_by(|a, b| a.folder_name.cmp(&b.folder_name));
    found
}

/// Concise starter prompt pre-filled into the Fabushi Bot chat composer when clicking
/// `+ 发布小程序` from App Store or Marketplace.
pub fn default_bot_publish_prompt(is_zh: bool) -> String {
    if is_zh {
        "帮我提交一个网站或小程序到 Fabushi（可选择私密发布仅自己可见免审核，或公开发布到 Fabushi 商店：完成域名所有权验证与安全预检后，由 Fabushi 官方订阅模型 AI 审核通过即自动上架）："
            .to_string()
    } else {
        "Help me submit a website or MiniApp to Fabushi (either publish privately for my eyes only with no review, or publish publicly to the Fabushi Store via domain verification, preflight, and instant Official Subscription AI Reviewer auto-publishing): "
            .to_string()
    }
}

/// Auto-sent prompt when the user clicks「我的发布」from App Store to inspect and manage
/// published MiniApps conversationally with Fabushi Bot.
pub fn default_bot_my_submissions_prompt(is_zh: bool) -> String {
    if is_zh {
        "帮我查看我已验证的域名、已提交的小程序列表和最新官方 AI 审核状态".to_string()
    } else {
        "Show my verified domains, submitted MiniApps, and latest Official AI review statuses"
            .to_string()
    }
}

/// Builds the default conversational prompt for co-creating a standalone plugin/MiniApp `.zip` package with Bot.
pub fn default_bot_cocreate_prompt(is_zh: bool) -> String {
    if is_zh {
        "帮我共创一个 Fabushi 标准插件压缩包（.zip，兼容 Codex/Agent 插件、Web 小程序与 Skill 包），创建并完善后直接本地预览，支持私密发布（免审核）或经 Fabushi 官方订阅模型 AI 审核通过后自动上架。我想做的主题是："
            .to_string()
    } else {
        "Help me co-create a standard Fabushi plugin archive (.zip, compatible with Codex/Agent plugins, Web MiniApps, and Skill packs), preview it locally, and either publish privately (no review) or submit for Official Subscription AI Reviewer auto-publishing. My idea is: "
            .to_string()
    }
}

/// Builds a concise structured remediation prompt sent directly into Bot chat when a user clicks
/// 「交给 AI 自动修复」 on an inline review card after Stage-1 preflight or Official AI Review
/// returns `ChangesRequested` / `Reject`.
pub fn build_bot_fix_prompt_for_draft(draft: &SubmissionDraft, is_zh: bool) -> String {
    let mut lines = Vec::new();
    if is_zh {
        lines.push(format!(
            "请帮我自动修复小程序「{}」（app_id: `{}`, draft_id: `{}`）的审核问题，修复完成后重新预检并提交 Fabushi 官方订阅模型 AI 审核自动上架：",
            draft.manifest.name, draft.app_id, draft.draft_id
        ));
    } else {
        lines.push(format!(
            "Please auto-fix the review findings for MiniApp '{}' (app_id: `{}`, draft_id: `{}`), then re-prepare and submit for Fabushi Official Subscription AI Review auto-publishing:",
            draft.manifest.name, draft.app_id, draft.draft_id
        ));
    }
    if let Some(ref dir) = draft.project_dir {
        lines.push(format!("- project_dir: {}", dir.display()));
    }
    if let Some(ref hw) = draft.manifest.hosted_web {
        lines.push(format!("- launch_url: {}", hw.launch_url));
    }
    if !draft.preflight_report.blockers.is_empty() {
        lines.push(if is_zh {
            "\n[安全预检阻断项]".to_string()
        } else {
            "\n[Stage-1 Preflight Blockers]".to_string()
        });
        for b in &draft.preflight_report.blockers {
            let path_part = b
                .path
                .as_deref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            let hint_part = b
                .fix_hint
                .as_deref()
                .map(|h| format!(" → Fix: {h}"))
                .unwrap_or_default();
            lines.push(format!("- [{}]{}: {}{}", b.code, path_part, b.message, hint_part));
        }
    }
    if let Some(ref att) = draft.attestation {
        if !att.verdict.blocking_issues.is_empty() {
            lines.push(if is_zh {
                "\n[官方 AI 审核阻断问题]".to_string()
            } else {
                "\n[Official AI Review Blocking Issues]".to_string()
            });
            for issue in &att.verdict.blocking_issues {
                let path_part = issue
                    .path
                    .as_deref()
                    .map(|p| format!(" ({p})"))
                    .unwrap_or_default();
                let hint_part = issue
                    .fix_hint
                    .as_deref()
                    .map(|h| format!(" → Fix: {h}"))
                    .unwrap_or_default();
                lines.push(format!(
                    "- [{} / {}]{}: {}{}",
                    issue.dimension, issue.code, path_part, issue.message, hint_part
                ));
            }
        }
        if !att.verdict.fix_hints.is_empty() {
            lines.push(if is_zh {
                "\n[审核官建议修复项]".to_string()
            } else {
                "\n[Reviewer Fix Hints]".to_string()
            });
            for h in &att.verdict.fix_hints {
                lines.push(format!("- {h}"));
            }
        }
    }
    lines.join("\n")
}

/// Full interactive state for the Fabushi Store Publishing & Official AI Review Studio modal.
#[derive(Debug, Clone, Default)]
pub struct MiniAppPublishModalState {
    pub is_open: bool,
    pub active_tab: MiniAppStudioTab,
    pub focused_field: Option<MiniAppPublishField>,
    pub language_id: String,

    // Tab 1: Third-Party Website URL
    pub website_url: EditableFieldState,
    pub site_name: EditableFieldState,
    pub site_tagline: EditableFieldState,
    pub site_description: EditableFieldState,
    pub site_category: EditableFieldState,
    pub site_tags: EditableFieldState,
    pub site_icon_url: EditableFieldState,
    pub site_attribution: EditableFieldState,
    pub is_inspecting_site: bool,
    pub inspected_report: Option<WebsiteInspectionReport>,
    pub inspect_error: Option<String>,

    // Tab 2: .fapp / Bot Co-Create
    pub studio_projects: Vec<LocalStudioProjectEntry>,
    pub package_path: EditableFieldState,
    pub is_previewing: bool,
    pub preview_notice: Option<String>,

    // Tab 3: My Submissions & Expandable Repo/Versioning Studio
    pub local_drafts: Vec<SubmissionDraft>,
    pub remote_submissions: Vec<MyAppSubmissionItemDto>,
    pub is_loading_submissions: bool,
    pub submissions_error: Option<String>,
    pub managing_app_id: Option<String>,
    pub repo_panel: MiniAppRepoPanelState,

    // Shared Official AI Review & Consent Panel
    pub active_draft: Option<SubmissionDraft>,
    pub is_preparing_draft: bool,
    pub pending_publish_channel: MiniAppReleaseChannel,
    pub pending_publish_visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    pub pending_source_rev_id: Option<String>,
    pub provider_info: Option<ReviewQuotaProviderInfo>,
    /// Set when the modal was opened by a Bot's `ConsentRequested` event and is awaiting user click.
    pub pending_bot_consent_draft_id: Option<String>,
    pub is_reviewing: bool,
    pub is_submitting_store: bool,
    pub review_progress_log: Vec<ReviewProgressEvent>,
    pub last_published: Option<SubmitStoreAppResponse>,
    pub error_message: Option<String>,
    pub status_notice: Option<String>,
}

impl MiniAppPublishModalState {
    pub fn open(&mut self, tab: MiniAppStudioTab) {
        self.clear_all_preedits();
        self.is_open = true;
        self.active_tab = tab;
        self.error_message = None;
        self.inspect_error = None;
        self.focused_field = match tab {
            MiniAppStudioTab::Website => Some(MiniAppPublishField::WebsiteUrl),
            MiniAppStudioTab::FappPackage => Some(MiniAppPublishField::PackagePath),
            MiniAppStudioTab::MySubmissions => None,
        };
    }

    pub fn open_for_bot_consent(
        &mut self,
        draft: SubmissionDraft,
        provider: ReviewQuotaProviderInfo,
    ) {
        self.clear_all_preedits();
        self.is_open = true;
        self.active_tab = match draft.distribution_kind {
            HarnessDistributionKind::HostedUrl => MiniAppStudioTab::Website,
            HarnessDistributionKind::FappBundle => MiniAppStudioTab::FappPackage,
        };
        if let Some(ref hw) = draft.manifest.hosted_web {
            self.website_url.set_text(hw.launch_url.clone());
            self.site_name.set_text(draft.manifest.name.clone());
            self.site_description.set_text(draft.manifest.description.clone());
            self.site_category.set_text(draft.manifest.category.clone());
            self.site_icon_url
                .set_text(hw.icon_url.clone().unwrap_or_default());
            self.site_attribution.set_text(hw.attribution_text.clone());
        }
        if let Some(ref p) = draft.project_dir.as_ref().or(draft.fapp_path.as_ref()) {
            self.package_path.set_text(p.to_string_lossy().into_owned());
        }
        self.pending_bot_consent_draft_id = Some(draft.draft_id.clone());
        self.active_draft = Some(draft);
        self.provider_info = Some(provider);
        self.focused_field = None;
        self.is_reviewing = false;
        self.is_submitting_store = false;
        self.last_published = None;
        self.error_message = None;
        self.status_notice = None;
    }

    pub fn apply_website_inspection(&mut self, report: WebsiteInspectionReport) {
        self.website_url.set_text(report.final_url.clone());
        self.site_name.set_text(report.suggested_manifest.name.clone());
        self.site_description
            .set_text(report.suggested_manifest.description.clone());
        self.site_category
            .set_text(report.suggested_manifest.category.clone());
        let tagline = report
            .suggested_manifest
            .listing
            .as_ref()
            .and_then(|l| l.tagline.clone())
            .unwrap_or_default();
        let tags = report
            .suggested_manifest
            .listing
            .as_ref()
            .map(|l| l.tags.join(", "))
            .unwrap_or_default();
        self.site_tagline.set_text(tagline);
        self.site_tags.set_text(tags);
        self.site_icon_url
            .set_text(report.icon_url.clone().unwrap_or_default());
        self.site_attribution.set_text(report.attribution_text.clone());
        self.inspected_report = Some(report);
        self.is_inspecting_site = false;
        self.inspect_error = None;
        self.active_draft = None;
        self.last_published = None;
        self.review_progress_log.clear();
    }

    pub fn select_quick_category(&mut self, category_slug: &str) {
        let normalized = normalize_miniapp_category(category_slug);
        self.site_category.set_text(normalized);
        self.site_category.set_ime_preedit(None);
        self.error_message = None;
    }

    pub fn build_website_overrides(&self) -> WebsiteDraftOverrides {
        let opt_non_empty = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let tags: Vec<String> = self
            .site_tags
            .text
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        WebsiteDraftOverrides {
            name: opt_non_empty(&self.site_name.text),
            description: opt_non_empty(&self.site_description.text),
            category: opt_non_empty(&self.site_category.text)
                .map(|raw| normalize_miniapp_category(&raw)),
            tagline: opt_non_empty(&self.site_tagline.text),
            tags: (!tags.is_empty()).then_some(tags),
            privacy_disclosure: None,
            release_notes: None,
        }
    }

    pub fn resume_local_draft(&mut self, draft: SubmissionDraft) {
        self.clear_all_preedits();
        self.active_tab = match draft.distribution_kind {
            HarnessDistributionKind::HostedUrl => MiniAppStudioTab::Website,
            HarnessDistributionKind::FappBundle => MiniAppStudioTab::FappPackage,
        };
        if let Some(ref hw) = draft.manifest.hosted_web {
            self.website_url.set_text(hw.launch_url.clone());
            self.site_name.set_text(draft.manifest.name.clone());
            self.site_description.set_text(draft.manifest.description.clone());
            self.site_category.set_text(draft.manifest.category.clone());
            self.site_icon_url
                .set_text(hw.icon_url.clone().unwrap_or_default());
            self.site_attribution.set_text(hw.attribution_text.clone());
        }
        if let Some(ref p) = draft.project_dir.as_ref().or(draft.fapp_path.as_ref()) {
            self.package_path.set_text(p.to_string_lossy().into_owned());
        }
        self.active_draft = Some(draft);
        self.pending_bot_consent_draft_id = None;
        self.last_published = None;
        self.error_message = None;
        self.focused_field = None;
    }

    pub fn close(&mut self) {
        self.is_open = false;
        self.focused_field = None;
        self.pending_bot_consent_draft_id = None;
        self.clear_all_preedits();
    }

    pub fn reset_for_logout_or_account_switch(&mut self) {
        let lang = std::mem::take(&mut self.language_id);
        *self = Self::default();
        self.language_id = lang;
    }

    pub fn has_focused_field(&self) -> bool {
        self.is_open && self.focused_field.is_some()
    }

    pub fn is_active_field_multiline(&self) -> bool {
        self.focused_field
            .is_some_and(MiniAppPublishField::is_multiline)
    }

    pub fn has_any_preedit(&self) -> bool {
        self.website_url.ime_preedit.is_some()
            || self.site_name.ime_preedit.is_some()
            || self.site_tagline.ime_preedit.is_some()
            || self.site_description.ime_preedit.is_some()
            || self.site_category.ime_preedit.is_some()
            || self.site_tags.ime_preedit.is_some()
            || self.site_icon_url.ime_preedit.is_some()
            || self.site_attribution.ime_preedit.is_some()
            || self.package_path.ime_preedit.is_some()
            || self.repo_panel.release_notes.ime_preedit.is_some()
            || self.repo_panel.github_url.ime_preedit.is_some()
    }

    pub fn clear_all_preedits(&mut self) {
        self.website_url.set_ime_preedit(None);
        self.site_name.set_ime_preedit(None);
        self.site_tagline.set_ime_preedit(None);
        self.site_description.set_ime_preedit(None);
        self.site_category.set_ime_preedit(None);
        self.site_tags.set_ime_preedit(None);
        self.site_icon_url.set_ime_preedit(None);
        self.site_attribution.set_ime_preedit(None);
        self.package_path.set_ime_preedit(None);
        self.repo_panel.release_notes.set_ime_preedit(None);
        self.repo_panel.github_url.set_ime_preedit(None);
    }

    fn field(&self, target: MiniAppPublishField) -> &EditableFieldState {
        match target {
            MiniAppPublishField::WebsiteUrl => &self.website_url,
            MiniAppPublishField::SiteName => &self.site_name,
            MiniAppPublishField::SiteTagline => &self.site_tagline,
            MiniAppPublishField::SiteDescription => &self.site_description,
            MiniAppPublishField::SiteCategory => &self.site_category,
            MiniAppPublishField::SiteTags => &self.site_tags,
            MiniAppPublishField::SiteIconUrl => &self.site_icon_url,
            MiniAppPublishField::SiteAttribution => &self.site_attribution,
            MiniAppPublishField::PackagePath => &self.package_path,
            MiniAppPublishField::RepoReleaseNotes => &self.repo_panel.release_notes,
            MiniAppPublishField::RepoGitHubUrl => &self.repo_panel.github_url,
        }
    }

    fn field_mut(&mut self, target: MiniAppPublishField) -> &mut EditableFieldState {
        match target {
            MiniAppPublishField::WebsiteUrl => &mut self.website_url,
            MiniAppPublishField::SiteName => &mut self.site_name,
            MiniAppPublishField::SiteTagline => &mut self.site_tagline,
            MiniAppPublishField::SiteDescription => &mut self.site_description,
            MiniAppPublishField::SiteCategory => &mut self.site_category,
            MiniAppPublishField::SiteTags => &mut self.site_tags,
            MiniAppPublishField::SiteIconUrl => &mut self.site_icon_url,
            MiniAppPublishField::SiteAttribution => &mut self.site_attribution,
            MiniAppPublishField::PackagePath => &mut self.package_path,
            MiniAppPublishField::RepoReleaseNotes => &mut self.repo_panel.release_notes,
            MiniAppPublishField::RepoGitHubUrl => &mut self.repo_panel.github_url,
        }
    }

    pub fn set_ime_preedit(&mut self, preedit: Option<&str>) {
        if preedit.is_none() {
            self.clear_all_preedits();
        } else if let Some(target) = self.focused_field {
            self.field_mut(target).set_ime_preedit(preedit);
        }
    }

    pub fn active_text_and_preedit(
        &self,
        fallback_ime: &TextInputController,
    ) -> (String, Option<String>) {
        self.focused_field
            .map(|t| self.field(t).text_and_preedit(fallback_ime))
            .unwrap_or_else(|| (String::new(), fallback_ime.ime_preedit.clone()))
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        let Some(target) = self.focused_field else {
            return false;
        };
        self.field_mut(target).insert_text(text);
        true
    }

    pub fn clear_active_field(&mut self) -> bool {
        let Some(target) = self.focused_field else {
            return false;
        };
        self.field_mut(target).clear();
        true
    }

    pub fn select_all_active_field(&mut self) -> bool {
        let Some(target) = self.focused_field else {
            return false;
        };
        self.field_mut(target).select_all_text();
        true
    }

    pub fn handle_non_char_key(&mut self, key: &str, is_shift: bool, is_alt: bool) -> bool {
        if key == "tab" {
            self.clear_all_preedits();
            let current = self.focused_field.unwrap_or(match self.active_tab {
                MiniAppStudioTab::Website => MiniAppPublishField::WebsiteUrl,
                MiniAppStudioTab::FappPackage => MiniAppPublishField::PackagePath,
                MiniAppStudioTab::MySubmissions => {
                    if !self.repo_panel.is_open() {
                        return false;
                    }
                    MiniAppPublishField::RepoReleaseNotes
                }
            });
            self.focused_field = Some(current.next_in_tab(self.active_tab, is_shift));
            return true;
        }
        let Some(target) = self.focused_field else {
            return false;
        };
        match key {
            "backspace" => {
                self.field_mut(target).backspace(is_alt);
                true
            }
            "delete" => {
                self.field_mut(target).delete_forward();
                true
            }
            "left" | "arrowleft" => {
                self.field_mut(target).move_left();
                true
            }
            "right" | "arrowright" => {
                self.field_mut(target).move_right();
                true
            }
            "home" => {
                self.field_mut(target).move_home();
                true
            }
            "end" => {
                self.field_mut(target).move_end();
                true
            }
            "enter" if target.is_multiline() => {
                self.field_mut(target).insert_text("\n");
                true
            }
            "enter" => true,
            _ => false,
        }
    }
}

pub(crate) fn render_studio_field(
    id: &'static str,
    label: &str,
    placeholder: &str,
    target: MiniAppPublishField,
    multiline: bool,
    modal: &MiniAppPublishModalState,
    hub: Entity<ContentHubWorkspace>,
    pal: TdesktopThemePalette,
) -> Div {
    let ob = pal.openbot_palette();
    let focused = modal.focused_field == Some(target);
    let field = modal.field(target);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ob.text_secondary())
                .child(label.to_string()),
        )
        .child(
            render_editable_field_box(id, field, placeholder, focused, multiline, pal)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.clear_all_preedits();
                        h.miniapp_publish_modal.focused_field = Some(target);
                        hcx.emit(ContentHubEvent::FocusInputTaken);
                        hcx.notify();
                    });
                }),
        )
}

pub(crate) fn badge_pill(label: impl Into<String>, fg: Rgba, bg: Rgba, border: Rgba) -> Div {
    div()
        .px(px(8.0))
        .py(px(2.5))
        .rounded(px(999.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(label.into())
}

fn distribution_badge_label(kind: HarnessDistributionKind, lang: &str) -> &'static str {
    match kind {
        HarnessDistributionKind::HostedUrl => tr_str(lang, "网站应用", "Web App"),
        HarnessDistributionKind::FappBundle => ".zip",
    }
}

fn proto_distribution_badge_label(kind: ProtoDistributionKind, lang: &str) -> &'static str {
    match kind {
        ProtoDistributionKind::HostedUrl => tr_str(lang, "网站应用", "Web App"),
        ProtoDistributionKind::FappBundle => ".zip",
    }
}

fn draft_status_label(status: SubmissionStatus, lang: &str) -> (&'static str, bool, bool) {
    // returns (label, is_good, is_danger)
    match status {
        SubmissionStatus::Draft => (tr_str(lang, "草稿", "Draft"), false, false),
        SubmissionStatus::PreflightFailed => {
            (tr_str(lang, "预检未通过", "Preflight Blocked"), false, true)
        }
        SubmissionStatus::ReadyForReview => {
            (tr_str(lang, "待官方 AI 审核", "Ready for AI Review"), false, false)
        }
        SubmissionStatus::AiReviewing => {
            (tr_str(lang, "官方 AI 审核中…", "Official AI Reviewing…"), false, false)
        }
        SubmissionStatus::ReviewChangesRequested => {
            (tr_str(lang, "AI 审核未通过", "AI Needs Fixes"), false, true)
        }
        SubmissionStatus::ReviewApproved => {
            (tr_str(lang, "AI 审核已通过", "AI Review Approved"), true, false)
        }
        SubmissionStatus::Published => (tr_str(lang, "已上架", "Published"), true, false),
        SubmissionStatus::PendingAdminReview => {
            (tr_str(lang, "AI 自动审核", "AI Auto-Review"), false, false)
        }
        SubmissionStatus::ServerRejected => (tr_str(lang, "AI 审核未通过", "Rejected"), false, true),
        SubmissionStatus::Unpublished => (tr_str(lang, "已下架", "Unpublished"), false, false),
    }
}

fn remote_status_label(status: &str, lang: &str) -> (&'static str, bool, bool) {
    match status.trim().to_ascii_lowercase().as_str() {
        "published" | "approved" => (tr_str(lang, "已上架", "Published"), true, false),
        "private" | "private_exempt" => (tr_str(lang, "私密 · 免审核", "Private"), true, false),
        "pending_domain_verification" => {
            (tr_str(lang, "待验证域名", "Verify Domain"), false, false)
        }
        "pending_admin_review" => (tr_str(lang, "AI 自动审核", "AI Review"), false, false),
        "changes_requested" => (tr_str(lang, "AI 审核未通过", "AI Needs Fixes"), false, true),
        "rejected" => (tr_str(lang, "AI 审核未通过", "AI Rejected"), false, true),
        "suspended" | "taken_down" => (tr_str(lang, "已下架", "Taken Down"), false, true),
        "revoked" => (tr_str(lang, "已吊销", "Revoked"), false, true),
        "unpublished" => (tr_str(lang, "已下架", "Unpublished"), false, false),
        "quarantined" => (tr_str(lang, "已隔离", "Quarantined"), false, true),
        _ => (tr_str(lang, "处理中", "Processing"), false, false),
    }
}

fn format_progress_event(ev: &ReviewProgressEvent, lang: &str) -> String {
    match ev {
        ReviewProgressEvent::Stage1Completed {
            passed,
            blocker_count,
            warning_count,
        } => {
            if *passed {
                format!(
                    "✓ {} ({} {})",
                    tr_str(lang, "Stage-1 安全预检通过", "Stage-1 preflight passed"),
                    warning_count,
                    tr_str(lang, "条警告", "warnings")
                )
            } else {
                format!(
                    "✕ {} ({} {})",
                    tr_str(lang, "Stage-1 安全预检阻断", "Stage-1 preflight blocked"),
                    blocker_count,
                    tr_str(lang, "个阻断项", "blockers")
                )
            }
        }
        ReviewProgressEvent::AwaitingUserConsent {
            estimated_input_tokens,
            estimated_output_tokens,
            ..
        } => format!(
            "● {} (~{} in / ~{} out tokens)",
            tr_str(
                lang,
                "等待您确认提交官方 AI 审核",
                "Awaiting your confirmation for Official AI Review"
            ),
            estimated_input_tokens,
            estimated_output_tokens
        ),
        ReviewProgressEvent::AiReviewStarted { rubric_version, .. } => format!(
            "● {} ({rubric_version})",
            tr_str(
                lang,
                "官方订阅模型 AI 审核员已启动独立隔离审查",
                "Official Subscription AI Reviewer started isolated audit"
            )
        ),
        ReviewProgressEvent::RepairRetryStarted { attempt, .. } => format!(
            "● {} (#{attempt})",
            tr_str(
                lang,
                "审核报告格式正在自动校准重试",
                "Auto-normalizing review report format (retry)"
            )
        ),
        ReviewProgressEvent::DimensionEvaluated { dimension, score } => {
            format!("✓ {dimension}: {score}/100")
        }
        ReviewProgressEvent::VerdictEnforced {
            decision,
            overall_score,
            blocking_issues,
        } => format!(
            "● {} — {:?} ({overall_score}/100, {} {})",
            tr_str(lang, "已生成 6 维安全评分", "6-dimension review scorecard ready"),
            decision,
            blocking_issues,
            tr_str(lang, "个阻断项", "blockers")
        ),
        ReviewProgressEvent::AttestationSigned { reviewed_at, .. } => format!(
            "✓ {} ({reviewed_at})",
            tr_str(
                lang,
                "已使用开发者 Ed25519 密钥签发评估证明",
                "Signed Ed25519 review attestation"
            )
        ),
        ReviewProgressEvent::PublishingStarted { .. } => format!(
            "● {}",
            tr_str(
                lang,
                "正在由 Fabushi 官方订阅模型 AI 审核并自动上架",
                "Running Fabushi Official Subscription AI Review & auto-publishing"
            )
        ),
        ReviewProgressEvent::Published {
            app_id, status, ..
        } => {
            if status.eq_ignore_ascii_case("private")
                || status.eq_ignore_ascii_case("private_exempt")
            {
                format!(
                    "✓ {} ({app_id})",
                    tr_str(lang, "私密发布 · 仅自己可见（免审核）", "Private · Only Me (No Review)")
                )
            } else if status.eq_ignore_ascii_case("published")
                || status.eq_ignore_ascii_case("approved")
            {
                format!(
                    "✓ {} ({app_id}, {status})",
                    tr_str(
                        lang,
                        "官方订阅模型 AI 审核通过 · 已自动上架",
                        "Official AI Approved · Auto-Published"
                    )
                )
            } else {
                format!(
                    "● {} ({app_id}, {status})",
                    tr_str(
                        lang,
                        "AI 审核未通过 · 请按建议修改",
                        "AI Review Failed · Please Revise"
                    )
                )
            }
        }
        ReviewProgressEvent::ReviewFailed { reason } => {
            format!("✕ {}: {reason}", tr_str(lang, "审核未完成", "Review failed"))
        }
    }
}

/// Renders the interactive body of the Fabushi Store Publishing & Official AI Review Studio modal.
pub fn render_miniapp_publish_modal_body(hub: Entity<ContentHubWorkspace>, cx: &App) -> AnyElement {
    let (pal, lang, modal) = {
        let h = hub.read(cx);
        (
            h.palette,
            h.language_id.clone(),
            h.miniapp_publish_modal.clone(),
        )
    };
    let ob = pal.openbot_palette();
    let hover_close = ob.hover();
    let total_mine = modal.remote_submissions.len() + modal.local_drafts.len();

    let hub_tab_web = hub.clone();
    let hub_tab_fapp = hub.clone();
    let hub_tab_mine = hub.clone();
    let hub_close = hub.clone();

    div()
        .id("miniapp-publish-studio-modal-body")
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        // Header + 3-Tab Switcher
        .child(
            div()
                .flex_shrink_0()
                .px(px(20.0))
                .py(px(14.0))
                .border_b_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .w(px(30.0))
                                .h(px(30.0))
                                .rounded(px(9.0))
                                .bg(ob.bg_control_active())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(IconName::HubAppStore, 16.0, ob.text_primary())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            &lang,
                                            "Fabushi 发布工作室 · 官方 AI 审核与自动上架",
                                            "Fabushi Publishing Studio · Official AI Auto-Publish",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            &lang,
                                            "支持私密发布（仅自己可见，免审核）或公开发布经安全预检与 Fabushi 官方订阅模型 AI 审核通过后自动上架",
                                            "Supports Private publishing (no review) or Public publishing with preflight and instant Official Subscription AI Reviewer auto-publishing",
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("miniapp-publish-studio-close-btn")
                        .cursor_pointer()
                        .w(px(28.0))
                        .h(px(28.0))
                        .rounded_full()
                        .hover(move |s| s.bg(hover_close))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            hub_close.update(cx, |_h, hcx| {
                                hcx.emit(ContentHubEvent::CloseMiniAppPublishStudio);
                            });
                        })
                        .child(tg_icon_rgba(IconName::Close, 14.0, ob.text_muted())),
                ),
        )
        // Segmented 3-Tab Navigation Bar
        .child(
            div()
                .flex_shrink_0()
                .px(px(20.0))
                .py(px(10.0))
                .bg(ob.bg_surface())
                .border_b_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    filter_pill(
                        "miniapp-studio-tab-website",
                        tr_str(&lang, "🌐 发布网站", "🌐 Publish Website"),
                        modal.active_tab == MiniAppStudioTab::Website,
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_tab_web.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.clear_all_preedits();
                            h.miniapp_publish_modal.active_tab = MiniAppStudioTab::Website;
                            h.miniapp_publish_modal.focused_field =
                                Some(MiniAppPublishField::WebsiteUrl);
                            hcx.emit(ContentHubEvent::FocusInputTaken);
                            hcx.notify();
                        });
                    }),
                )
                .child(
                    filter_pill(
                        "miniapp-studio-tab-fapp",
                        tr_str(&lang, "📦 发布插件压缩包 (.zip / .tar.gz)", "📦 Publish Plugin (.zip / .tar.gz)"),
                        modal.active_tab == MiniAppStudioTab::FappPackage,
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_tab_fapp.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.clear_all_preedits();
                            h.miniapp_publish_modal.active_tab = MiniAppStudioTab::FappPackage;
                            h.miniapp_publish_modal.focused_field =
                                Some(MiniAppPublishField::PackagePath);
                            hcx.emit(ContentHubEvent::MiniAppStudioScanLocalProjects);
                            hcx.emit(ContentHubEvent::FocusInputTaken);
                            hcx.notify();
                        });
                    }),
                )
                .child(
                    filter_pill(
                        "miniapp-studio-tab-mine",
                        if total_mine > 0 {
                            format!(
                                "{} ({total_mine})",
                                tr_str(&lang, "我的发布", "My Submissions")
                            )
                        } else {
                            tr_str(&lang, "我的发布", "My Submissions").to_string()
                        },
                        modal.active_tab == MiniAppStudioTab::MySubmissions,
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_tab_mine.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.clear_all_preedits();
                            h.miniapp_publish_modal.active_tab = MiniAppStudioTab::MySubmissions;
                            h.miniapp_publish_modal.focused_field = None;
                            hcx.emit(ContentHubEvent::MiniAppStudioRefreshSubmissions);
                            hcx.notify();
                        });
                    }),
                ),
        )
        // Main Scrollable Body
        .child(
            div()
                .id("miniapp-publish-studio-scroll")
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .overflow_y_scroll()
                .p(px(20.0))
                .flex()
                .flex_col()
                .gap(px(14.0))
                .when_some(modal.error_message.clone(), |col, err| {
                    let danger = ob.danger();
                    col.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(10.0))
                            .bg(Rgba { a: 0.14, ..danger })
                            .border_1()
                            .border_color(Rgba { a: 0.34, ..danger })
                            .text_size(px(12.0))
                            .text_color(danger)
                            .child(err),
                    )
                })
                .when_some(modal.status_notice.clone(), |col, note| {
                    let succ = ob.success();
                    col.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(10.0))
                            .bg(Rgba { a: 0.14, ..succ })
                            .border_1()
                            .border_color(Rgba { a: 0.30, ..succ })
                            .text_size(px(12.0))
                            .text_color(succ)
                            .child(note),
                    )
                })
                .child(match modal.active_tab {
                    MiniAppStudioTab::Website => {
                        render_website_tab(hub.clone(), &modal, pal, &lang)
                    }
                    MiniAppStudioTab::FappPackage => {
                        render_fapp_package_tab(hub.clone(), &modal, pal, &lang)
                    }
                    MiniAppStudioTab::MySubmissions => {
                        render_my_submissions_tab(hub.clone(), &modal, pal, &lang)
                    }
                })
                .when(
                    modal.active_tab != MiniAppStudioTab::MySubmissions
                        && (modal.active_draft.is_some() || modal.last_published.is_some()),
                    |col| {
                        col.child(render_official_review_and_consent_panel(
                            hub.clone(),
                            &modal,
                            pal,
                            &lang,
                        ))
                    },
                ),
        )
        .into_any_element()
}

fn render_website_tab(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let hub_inspect = hub.clone();
    let hub_preflight = hub.clone();
    let url_value = modal.website_url.text.clone();
    let can_inspect = !url_value.trim().is_empty() && !modal.is_inspecting_site;
    let can_preflight = modal.inspected_report.is_some() && !modal.is_preparing_draft;

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Step 1: URL Bar + Inspect Button
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang,
                            "1. 输入公开 HTTPS 网站地址（自动提取元信息与安全隔离策略）",
                            "1. Enter a public HTTPS Website URL (auto-detects metadata & sandbox posture)",
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_end()
                        .gap(px(10.0))
                        .child(div().flex_1().min_w(px(0.0)).child(render_studio_field(
                            "miniapp-studio-website-url",
                            tr_str(lang, "网站地址 / URL", "Website URL"),
                            "sarvakosa.com / https://sarvakosa.com",
                            MiniAppPublishField::WebsiteUrl,
                            false,
                            modal,
                            hub.clone(),
                            pal,
                        )))
                        .child(
                            openbot_primary_cta_btn(
                                "miniapp-studio-inspect-site-btn",
                                if modal.is_inspecting_site {
                                    tr_str(lang, "识别中…", "Inspecting…")
                                } else {
                                    tr_str(lang, "自动识别网站", "Inspect Website")
                                },
                                pal,
                            )
                            .when(!can_inspect, |el| el.opacity(0.45))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if !can_inspect {
                                    return;
                                }
                                let u = url_value.clone();
                                hub_inspect.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.is_inspecting_site = true;
                                    h.miniapp_publish_modal.inspect_error = None;
                                    h.miniapp_publish_modal.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioInspectWebsite {
                                        url: u.clone(),
                                    });
                                    hcx.notify();
                                });
                            }),
                        ),
                )
                .when_some(modal.inspect_error.clone(), |col, err| {
                    let danger = ob.danger();
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.12, ..danger })
                            .border_1()
                            .border_color(Rgba { a: 0.30, ..danger })
                            .text_size(px(11.5))
                            .text_color(danger)
                            .child(err),
                    )
                })
                .when_some(modal.inspected_report.as_ref(), |col, report| {
                    let succ = ob.success();
                    let warn = ob.warning();
                    let embed_label = if report.embeddability.prefers_native_webview {
                        tr_str(lang, "原生 WebView 适配", "Native WebView Ready")
                    } else {
                        tr_str(lang, "标准网页嵌入", "Standard Web Embed")
                    };
                    let xfo_text = report
                        .embeddability
                        .x_frame_options
                        .as_deref()
                        .unwrap_or("none");
                    let csp_text = report
                        .embeddability
                        .csp_frame_ancestors
                        .as_deref()
                        .unwrap_or("none");
                    col.child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(ob.bg_control())
                            .border_1()
                            .border_color(ob.border_hairline())
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(badge_pill(
                                        format!("HTTPS {}", report.http_status),
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.30, ..succ },
                                    ))
                                    .child(badge_pill(
                                        embed_label,
                                        ob.text_primary(),
                                        ob.bg_control_active(),
                                        ob.border_hairline(),
                                    ))
                                    .child(badge_pill(
                                        tr_str(
                                            lang,
                                            "第三方零桥接隔离沙箱",
                                            "Zero-Bridge Third-Party Sandbox",
                                        ),
                                        warn,
                                        Rgba { a: 0.14, ..warn },
                                        Rgba { a: 0.30, ..warn },
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .child(format!(
                                        "{}: {}  ·  app_id: {}",
                                        tr_str(lang, "规范源", "Canonical Origin"),
                                        report.final_origin,
                                        report.suggested_app_id
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(ob.text_muted())
                                    .child(format!(
                                        "X-Frame-Options: {xfo_text} · frame-ancestors: {csp_text} · responsive: {}",
                                        report.embeddability.viewport_responsive
                                    )),
                            ),
                    )
                }),
        )
        // Step 2: Editable Metadata Form + Run Preflight
        .when(modal.inspected_report.is_some(), |col| {
            col.child(
                apple_grouped_card(pal)
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_primary())
                            .child(tr_str(
                                lang,
                                "2. 商店展示信息（可编辑后执行 Stage-1 安全预检）",
                                "2. Store Listing Metadata (edit then run Stage-1 Security Preflight)",
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_muted())
                                    .child(tr_str(
                                        lang,
                                        "快捷分类（游戏、工具、效率等均走同一发布流程）",
                                        "Quick Category (Games, Tools & more use the same publish flow)",
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .children(MINIAPP_PUBLISH_CATEGORY_CHIPS.iter().map(
                                        |&(slug, zh, en)| {
                                            let raw_cat = modal.site_category.text.trim();
                                            let selected = if slug == "other" {
                                                !raw_cat.is_empty()
                                                    && !MINIAPP_PUBLISH_CATEGORY_CHIPS
                                                        .iter()
                                                        .filter(|&&(s, _, _)| s != "other")
                                                        .any(|&(s, _, _)| {
                                                            miniapp_category_matches_filter(
                                                                raw_cat, s,
                                                            )
                                                        })
                                            } else {
                                                !raw_cat.is_empty()
                                                    && miniapp_category_matches_filter(
                                                        raw_cat, slug,
                                                    )
                                            };
                                            let hub_cat = hub.clone();
                                            filter_pill(
                                                SharedString::from(format!(
                                                    "miniapp-studio-category-chip-{slug}"
                                                )),
                                                tr_str(lang, zh, en),
                                                selected,
                                                pal,
                                            )
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                hub_cat.update(cx, |h, hcx| {
                                                    h.miniapp_publish_modal
                                                        .select_quick_category(slug);
                                                    hcx.notify();
                                                });
                                            })
                                        },
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(div().flex_1().child(render_studio_field(
                                "miniapp-studio-site-name",
                                tr_str(lang, "应用名称", "App Name"),
                                tr_str(lang, "例如：Sarvakosa 佛学词典", "e.g. Sarvakosa"),
                                MiniAppPublishField::SiteName,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            )))
                            .child(div().w(px(180.0)).child(render_studio_field(
                                "miniapp-studio-site-category",
                                tr_str(lang, "分类", "Category"),
                                "tool / game / productivity",
                                MiniAppPublishField::SiteCategory,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            ))),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(div().flex_1().child(render_studio_field(
                                "miniapp-studio-site-tagline",
                                tr_str(lang, "一句话副标题", "Tagline"),
                                tr_str(lang, "简短亮点介绍", "Short tagline"),
                                MiniAppPublishField::SiteTagline,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            )))
                            .child(div().flex_1().child(render_studio_field(
                                "miniapp-studio-site-tags",
                                tr_str(lang, "标签（逗号分隔）", "Tags (comma-separated)"),
                                "dictionary, study, web",
                                MiniAppPublishField::SiteTags,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            ))),
                    )
                    .child(render_studio_field(
                        "miniapp-studio-site-desc",
                        tr_str(lang, "应用简介", "Description"),
                        tr_str(lang, "准确描述该网站的功能与用途（至少 10 字）", "Clear factual description (>= 10 chars)"),
                        MiniAppPublishField::SiteDescription,
                        true,
                        modal,
                        hub.clone(),
                        pal,
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .child(div().flex_1().child(render_studio_field(
                                "miniapp-studio-site-icon",
                                tr_str(lang, "图标 URL（可选）", "Icon URL (optional)"),
                                "https://example.com/favicon.png",
                                MiniAppPublishField::SiteIconUrl,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            )))
                            .child(div().flex_1().child(render_studio_field(
                                "miniapp-studio-site-attribution",
                                tr_str(lang, "第三方归属声明", "Third-Party Attribution"),
                                tr_str(lang, "第三方网站 · 版权归原站所有", "Third-party website"),
                                MiniAppPublishField::SiteAttribution,
                                false,
                                modal,
                                hub.clone(),
                                pal,
                            ))),
                    )
                    .child(
                        div()
                            .pt(px(4.0))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                openbot_primary_cta_btn(
                                    "miniapp-studio-run-website-preflight-btn",
                                    if modal.is_preparing_draft {
                                        tr_str(lang, "安全预检中…", "Running Preflight…")
                                    } else {
                                        tr_str(lang, "执行安全预检", "Run Preflight")
                                    },
                                    pal,
                                )
                                .when(!can_preflight, |el| el.opacity(0.45))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    if !can_preflight {
                                        return;
                                    }
                                    hub_preflight.update(cx, |h, hcx| {
                                        h.miniapp_publish_modal.is_preparing_draft = true;
                                        h.miniapp_publish_modal.error_message = None;
                                        hcx.emit(ContentHubEvent::MiniAppStudioPrepareWebsiteDraft);
                                        hcx.notify();
                                    });
                                }),
                            ),
                    ),
            )
        })
        .into_any_element()
}

fn render_fapp_package_tab(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let hub_cocreate = hub.clone();
    let hub_rescan = hub.clone();
    let hub_preview = hub.clone();
    let hub_pack = hub.clone();
    let path_val = modal.package_path.text.clone();
    let has_path = !path_val.trim().is_empty();
    let can_preview = has_path && !modal.is_previewing;
    let can_pack = has_path && !modal.is_preparing_draft;

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // Hero CTA: Co-Create MiniApp with Bot
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .border_color(ob.border_strong_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(240.0))
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .w(px(38.0))
                                .h(px(38.0))
                                .flex_shrink_0()
                                .rounded(px(10.0))
                                .bg(ob.bg_control_active())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(IconName::HubSparkles, 19.0, ob.text_primary())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(tr_str(
                                            lang,
                                            "还没有插件包？直接和你的 Fabushi Bot 对话共创",
                                            "No plugin archive yet? Co-create one directly with your Fabushi Bot",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(
                                            lang,
                                            "Bot 自动生成 ~/.fabushi/miniapp-studio/ 工程、右侧面板实时预览，并引导官方 AI 审核上架",
                                            "Bot scaffolds under ~/.fabushi/miniapp-studio/, previews live in the side panel, and guides Official AI Review",
                                        )),
                                ),
                        ),
                )
                .child(
                    openbot_primary_cta_btn(
                        "miniapp-studio-cocreate-bot-btn",
                        tr_str(lang, "✦ 和 Bot 共创小程序", "✦ Co-Create with Bot"),
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_cocreate.update(cx, |_h, hcx| {
                            hcx.emit(ContentHubEvent::MiniAppStudioCoCreateWithBot);
                        });
                    }),
                ),
        )
        // Scanned Local Projects + Custom Path + Preview / Pack & Preflight
        .child(
            apple_grouped_card(pal)
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(
                                    lang,
                                    "本地工程与插件压缩包（~/.fabushi/miniapp-studio/*）",
                                    "Local Projects & Plugin Archives (~/.fabushi/miniapp-studio/*)",
                                )),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-studio-rescan-projects-btn",
                                tr_str(lang, "刷新扫描", "Rescan"),
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.0))
                            .text_size(px(11.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                hub_rescan.update(cx, |_h, hcx| {
                                    hcx.emit(ContentHubEvent::MiniAppStudioScanLocalProjects);
                                });
                            }),
                        ),
                )
                .when(!modal.studio_projects.is_empty(), |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(modal.studio_projects.iter().map(|proj| {
                                let p_path = proj.path.clone();
                                let selected = modal.package_path.text.trim() == p_path.as_str();
                                let hub_chip = hub.clone();
                                let chip_label = match proj.version.as_deref() {
                                    Some(ver) => format!("{} v{}", proj.display_name, ver),
                                    None => proj.display_name.clone(),
                                };
                                filter_pill(
                                    SharedString::from(format!(
                                        "miniapp-studio-proj-{}",
                                        proj.folder_name
                                    )),
                                    chip_label,
                                    selected,
                                    pal,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let chosen = p_path.clone();
                                    hub_chip.update(cx, |h, hcx| {
                                        h.miniapp_publish_modal.package_path.set_text(chosen);
                                        h.miniapp_publish_modal.focused_field =
                                            Some(MiniAppPublishField::PackagePath);
                                        h.miniapp_publish_modal.error_message = None;
                                        hcx.notify();
                                    });
                                })
                            })),
                    )
                })
                .when(modal.studio_projects.is_empty(), |col| {
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(11.5))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "暂未在 ~/.fabushi/miniapp-studio/ 发现本地工程；可点击上方「和 Bot 共创小程序」或在下方粘贴本地目录或 .zip / .tar.gz 插件压缩包路径。",
                                "No projects found in ~/.fabushi/miniapp-studio/ yet. Click 'Co-Create with Bot' above or paste a project directory or .zip / .tar.gz plugin archive path below.",
                            )),
                    )
                })
                .child(render_studio_field(
                    "miniapp-studio-package-path",
                    tr_str(
                        lang,
                        "工程目录或插件压缩包路径 (.zip / .tar.gz)",
                        "Project Directory or Plugin Archive (.zip / .tar.gz)",
                    ),
                    "~/.fabushi/miniapp-studio/my-app  or  /path/to/plugin.zip",
                    MiniAppPublishField::PackagePath,
                    false,
                    modal,
                    hub.clone(),
                    pal,
                ))
                .when_some(modal.preview_notice.clone(), |col, note| {
                    let succ = ob.success();
                    col.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.12, ..succ })
                            .border_1()
                            .border_color(Rgba { a: 0.28, ..succ })
                            .text_size(px(11.5))
                            .text_color(succ)
                            .child(note),
                    )
                })
                .child(
                    div()
                        .pt(px(2.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child({
                            let hub_ch_st = hub.clone();
                            let hub_ch_bt = hub.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_muted())
                                        .child(tr_str(lang, "发布通道:", "Channel:")),
                                )
                                .child(
                                    filter_pill(
                                        "miniapp-fapp-tab-ch-stable",
                                        "stable",
                                        modal.pending_publish_channel
                                            == MiniAppReleaseChannel::Stable,
                                        pal,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        hub_ch_st.update(cx, |h, hcx| {
                                            h.miniapp_publish_modal.pending_publish_channel =
                                                MiniAppReleaseChannel::Stable;
                                            hcx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    filter_pill(
                                        "miniapp-fapp-tab-ch-beta",
                                        "beta",
                                        modal.pending_publish_channel
                                            == MiniAppReleaseChannel::Beta,
                                        pal,
                                    )
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        hub_ch_bt.update(cx, |h, hcx| {
                                            h.miniapp_publish_modal.pending_publish_channel =
                                                MiniAppReleaseChannel::Beta;
                                            hcx.notify();
                                        });
                                    }),
                                )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    openbot_secondary_btn(
                                        "miniapp-studio-preview-fapp-btn",
                                        if modal.is_previewing {
                                            tr_str(lang, "启动预览中…", "Opening Preview…")
                                        } else {
                                            tr_str(lang, "本地预览", "Preview Locally")
                                        },
                                        pal,
                                    )
                                    .when(!can_preview, |el| el.opacity(0.45))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        if !can_preview {
                                            return;
                                        }
                                        let p = path_val.clone();
                                        hub_preview.update(cx, |h, hcx| {
                                            h.miniapp_publish_modal.is_previewing = true;
                                            h.miniapp_publish_modal.error_message = None;
                                            hcx.emit(
                                                ContentHubEvent::MiniAppStudioPreviewProject {
                                                    path: p.clone(),
                                                },
                                            );
                                            hcx.notify();
                                        });
                                    }),
                                )
                                .child(
                                    openbot_primary_cta_btn(
                                        "miniapp-studio-pack-preflight-btn",
                                        if modal.is_preparing_draft {
                                            tr_str(lang, "打包预检中…", "Packing & Preflighting…")
                                        } else {
                                            tr_str(lang, "打包并预检", "Pack & Preflight")
                                        },
                                        pal,
                                    )
                                    .when(!can_pack, |el| el.opacity(0.45))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        if !can_pack {
                                            return;
                                        }
                                        hub_pack.update(cx, |h, hcx| {
                                            let p =
                                                h.miniapp_publish_modal.package_path.text.clone();
                                            h.miniapp_publish_modal.is_preparing_draft = true;
                                            h.miniapp_publish_modal.error_message = None;
                                            hcx.emit(
                                                ContentHubEvent::MiniAppStudioPrepareFappDraft {
                                                    path: p,
                                                },
                                            );
                                            hcx.notify();
                                        });
                                    }),
                                ),
                        ),
                ),
        )
        .into_any_element()
}

fn render_my_submissions_tab(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let hub_refresh = hub.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        // Toolbar
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(
                            lang,
                            "已提交的官方商店应用与本地草稿",
                            "Official Store Submissions & Local Drafts",
                        )),
                )
                .child(
                    openbot_secondary_btn(
                        "miniapp-studio-refresh-submissions-btn",
                        if modal.is_loading_submissions {
                            tr_str(lang, "刷新中…", "Refreshing…")
                        } else {
                            tr_str(lang, "刷新列表", "Refresh")
                        },
                        pal,
                    )
                    .px(px(10.0))
                    .py(px(4.5))
                    .text_size(px(11.5))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_refresh.update(cx, |_h, hcx| {
                            hcx.emit(ContentHubEvent::MiniAppStudioRefreshSubmissions);
                        });
                    }),
                ),
        )
        .when_some(modal.submissions_error.clone(), |col, err| {
            let danger = ob.danger();
            col.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..danger })
                    .border_1()
                    .border_color(Rgba { a: 0.28, ..danger })
                    .text_size(px(11.5))
                    .text_color(danger)
                    .child(err),
            )
        })
        // Remote Store Submissions
        .when(!modal.remote_submissions.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_muted())
                            .child(format!(
                                "{} ({})",
                                tr_str(lang, "云端官方商店记录", "Published / Cloud Store Apps"),
                                modal.remote_submissions.len()
                            )),
                    )
                    .children(modal.remote_submissions.iter().map(|item| {
                        render_remote_submission_row(hub.clone(), item, modal, pal, lang)
                    })),
            )
        })
        // Local Drafts
        .when(!modal.local_drafts.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ob.text_muted())
                            .child(format!(
                                "{} ({})",
                                tr_str(lang, "本地审核草稿", "Local Review Drafts"),
                                modal.local_drafts.len()
                            )),
                    )
                    .children(modal.local_drafts.iter().map(|draft| {
                        render_local_draft_row(hub.clone(), draft, pal, lang)
                    })),
            )
        })
        .when(
            modal.remote_submissions.is_empty()
                && modal.local_drafts.is_empty()
                && !modal.is_loading_submissions,
            |col| {
                col.child(
                    apple_grouped_card(pal)
                        .p(px(24.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "暂无发布记录", "No Submissions Yet")),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(ob.text_muted())
                                .child(tr_str(
                                    lang,
                                    "可在「发布网站」粘贴公开 HTTPS 网址，或在「发布插件压缩包」上传 .zip / .tar.gz 或与 Bot 共创插件。",
                                    "Submit a public HTTPS website in 'Publish Website' or upload a .zip / .tar.gz plugin archive or co-create one with your Bot.",
                                )),
                        ),
                )
            },
        )
        .into_any_element()
}

fn render_remote_submission_row(
    hub: Entity<ContentHubWorkspace>,
    item: &MyAppSubmissionItemDto,
    modal: &MiniAppPublishModalState,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let (st_lbl, st_good, st_bad) = remote_status_label(&item.status, lang);
    let st_fg = if st_good {
        succ
    } else if st_bad {
        ob.danger()
    } else {
        ob.text_secondary()
    };
    let st_bg = if st_good || st_bad {
        Rgba { a: 0.14, ..st_fg }
    } else {
        ob.bg_control_active()
    };
    let st_bd = if st_good || st_bad {
        Rgba { a: 0.30, ..st_fg }
    } else {
        ob.border_hairline()
    };
    let status_lower = item.status.trim().to_ascii_lowercase();
    let is_published = status_lower == "published";
    let is_unpublished = status_lower == "unpublished";
    let is_busy = modal.managing_app_id.as_deref() == Some(item.app_id.as_str());
    let is_repo_open = modal.repo_panel.is_open_for(&item.app_id);

    let stable_ver = item.active_stable_version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let beta_ver = item.active_beta_version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let repo_url = item.repository_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let rev_badge: Option<String> = if is_repo_open {
        modal
            .repo_panel
            .repo_info
            .as_ref()
            .filter(|r| r.revision_count > 0)
            .map(|r| format!("{} {}", r.revision_count, tr_str(lang, "个修订", "revs")))
            .or_else(|| {
                item.head_rev_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|h| format!("rev {}", h.chars().take(8).collect::<String>()))
            })
    } else {
        item.head_rev_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|h| format!("rev {}", h.chars().take(8).collect::<String>()))
    };
    let version_count_label = if item.versions.len() > 1 {
        Some(format!(
            "{} {}",
            item.versions.len(),
            tr_str(lang, "个版本", "versions")
        ))
    } else {
        None
    };

    let hub_continue = hub.clone();
    let hub_repo = hub.clone();
    let hub_gh = hub.clone();
    let hub_open = hub.clone();
    let hub_unpub = hub.clone();
    let hub_repub = hub.clone();
    let item_for_repo = item.clone();
    let aid_cont = item.app_id.clone();
    let slug_cont = item.slug.clone();
    let name_cont = item.name.clone();
    let ver_cont = stable_ver.unwrap_or(&item.version).to_string();
    let kind_cont = item.distribution_kind;
    let head_cont = item.head_rev_id.clone();
    let aid_open = item.app_id.clone();
    let slug_open = item.slug.clone();
    let aid_unpub = item.app_id.clone();
    let aid_repub = item.app_id.clone();

    let row_card = apple_grouped_card(pal)
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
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
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(format!("{} v{}", item.name, item.version)),
                                )
                                .child(badge_pill(
                                    proto_distribution_badge_label(item.distribution_kind, lang),
                                    ob.text_secondary(),
                                    ob.bg_control_active(),
                                    ob.border_hairline(),
                                ))
                                .child(badge_pill(st_lbl, st_fg, st_bg, st_bd))
                                .when_some(stable_ver, |row, sv| {
                                    row.child(badge_pill(
                                        format!("stable v{sv}"),
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.28, ..succ },
                                    ))
                                })
                                .when_some(beta_ver, |row, bv| {
                                    row.child(badge_pill(
                                        format!("beta v{bv}"),
                                        warn,
                                        Rgba { a: 0.14, ..warn },
                                        Rgba { a: 0.28, ..warn },
                                    ))
                                })
                                .when_some(rev_badge, |row, rlbl| {
                                    row.child(badge_pill(
                                        rlbl,
                                        ob.text_secondary(),
                                        ob.bg_control_active(),
                                        ob.border_hairline(),
                                    ))
                                })
                                .when_some(version_count_label, |row, vlbl| {
                                    row.child(badge_pill(
                                        vlbl,
                                        ob.text_muted(),
                                        ob.bg_control(),
                                        ob.border_hairline(),
                                    ))
                                })
                                .when_some(repo_url.map(str::to_string), |row, url_str| {
                                    row.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "miniapp-mine-gh-{}",
                                                item.app_id
                                            )))
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                                let u = url_str.clone();
                                                hub_gh.update(cx, |_h, hcx| {
                                                    hcx.emit(
                                                        ContentHubEvent::MarketplaceOpenExternalUrl {
                                                            url: u,
                                                        },
                                                    );
                                                });
                                            })
                                            .child(badge_pill(
                                                "GitHub ↗",
                                                ob.text_primary(),
                                                ob.bg_control_active(),
                                                ob.border_strong_hairline(),
                                            )),
                                    )
                                })
                                .when(item.allow_remix, |row| {
                                    row.child(badge_pill(
                                        tr_str(lang, "Remix · 允许二创", "Remix"),
                                        succ,
                                        Rgba { a: 0.12, ..succ },
                                        Rgba { a: 0.26, ..succ },
                                    ))
                                })
                                .when_some(item.review_score, |row, score| {
                                    row.child(badge_pill(
                                        if lang.starts_with("zh") {
                                            format!("AI 审核 {score}分")
                                        } else {
                                            format!("AI Review {score}")
                                        },
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.28, ..succ },
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_muted())
                                .child(format!(
                                    "{} · {} {}",
                                    item.app_id,
                                    item.install_count,
                                    tr_str(lang, "次安装", "installs")
                                )),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            openbot_primary_cta_btn(
                                SharedString::from(format!(
                                    "miniapp-mine-continue-bot-{}",
                                    item.app_id
                                )),
                                tr_str(lang, "✦ 继续和 Bot 修改", "✦ Continue with Bot"),
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let aid = aid_cont.clone();
                                let sl = slug_cont.clone();
                                let nm = name_cont.clone();
                                let ver = ver_cont.clone();
                                let head = head_cont.clone();
                                hub_continue.update(cx, |_h, hcx| {
                                    hcx.emit(ContentHubEvent::MiniAppStudioContinueWithBot {
                                        app_id: aid,
                                        slug: sl,
                                        name: nm,
                                        version: ver,
                                        distribution_kind: kind_cont,
                                        head_rev_id: head,
                                    });
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                SharedString::from(format!("miniapp-mine-repo-{}", item.app_id)),
                                if is_repo_open {
                                    tr_str(lang, "▾ 收起版本与发布管理", "▾ Hide Versions & Releases")
                                } else {
                                    tr_str(lang, "版本与发布管理", "Versions & Releases")
                                },
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let snap = item_for_repo.clone();
                                hub_repo.update(cx, |h, hcx| {
                                    if h.miniapp_publish_modal.repo_panel.is_open_for(&snap.app_id)
                                    {
                                        h.miniapp_publish_modal.repo_panel.close();
                                        h.miniapp_publish_modal.focused_field = None;
                                    } else {
                                        let aid = snap.app_id.clone();
                                        let sl = snap.slug.clone();
                                        h.miniapp_publish_modal
                                            .repo_panel
                                            .open_for_submission(&snap);
                                        hcx.emit(ContentHubEvent::MiniAppStudioLoadRepoPanel {
                                            app_id: aid,
                                            slug: sl,
                                        });
                                    }
                                    hcx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .when(is_published, |row| {
                            row.child(
                                openbot_secondary_btn(
                                    SharedString::from(format!(
                                        "miniapp-mine-open-{}",
                                        item.app_id
                                    )),
                                    tr_str(lang, "打开", "Open"),
                                    pal,
                                )
                                .px(px(10.0))
                                .py(px(4.5))
                                .text_size(px(11.0))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let a = aid_open.clone();
                                    let s = slug_open.clone();
                                    hub_open.update(cx, |_h, hcx| {
                                        hcx.emit(ContentHubEvent::MiniAppStudioOpenPublishedApp {
                                            app_id: a,
                                            slug: s,
                                        });
                                    });
                                }),
                            )
                            .child(
                                openbot_secondary_btn(
                                    SharedString::from(format!(
                                        "miniapp-mine-unpub-{}",
                                        item.app_id
                                    )),
                                    if is_busy {
                                        tr_str(lang, "处理中…", "Working…")
                                    } else {
                                        tr_str(lang, "下架", "Unpublish")
                                    },
                                    pal,
                                )
                                .px(px(10.0))
                                .py(px(4.5))
                                .text_size(px(11.0))
                                .when(is_busy, |el| el.opacity(0.5))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    if is_busy {
                                        return;
                                    }
                                    let a = aid_unpub.clone();
                                    hub_unpub.update(cx, |_h, hcx| {
                                        hcx.emit(ContentHubEvent::MiniAppStudioManageSubmission {
                                            app_id: a,
                                            action: "unpublish".to_string(),
                                        });
                                    });
                                }),
                            )
                        })
                        .when(is_unpublished, |row| {
                            row.child(
                                openbot_secondary_btn(
                                    SharedString::from(format!(
                                        "miniapp-mine-repub-{}",
                                        item.app_id
                                    )),
                                    if is_busy {
                                        tr_str(lang, "处理中…", "Working…")
                                    } else {
                                        tr_str(lang, "重新上架", "Republish")
                                    },
                                    pal,
                                )
                                .px(px(10.0))
                                .py(px(4.5))
                                .text_size(px(11.0))
                                .when(is_busy, |el| el.opacity(0.5))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    if is_busy {
                                        return;
                                    }
                                    let a = aid_repub.clone();
                                    hub_repub.update(cx, |_h, hcx| {
                                        hcx.emit(ContentHubEvent::MiniAppStudioManageSubmission {
                                            app_id: a,
                                            action: "republish".to_string(),
                                        });
                                    });
                                }),
                            )
                        }),
                ),
        );

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(row_card)
        .when(is_repo_open, |col| {
            col.child(render_miniapp_repo_management_panel(
                hub, modal, item, pal, lang,
            ))
        })
}

fn render_local_draft_row(
    hub: Entity<ContentHubWorkspace>,
    draft: &SubmissionDraft,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let (st_lbl, st_good, st_bad) = draft_status_label(draft.status, lang);
    let st_fg = if st_good {
        ob.success()
    } else if st_bad {
        ob.danger()
    } else {
        ob.text_secondary()
    };
    let st_bg = if st_good || st_bad {
        Rgba { a: 0.14, ..st_fg }
    } else {
        ob.bg_control_active()
    };
    let st_bd = if st_good || st_bad {
        Rgba { a: 0.30, ..st_fg }
    } else {
        ob.border_hairline()
    };
    let draft_clone = draft.clone();
    let short_sha: String = draft.content_sha256.chars().take(12).collect();

    apple_grouped_card(pal)
        .p(px(12.0))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(220.0))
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
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "{} v{}",
                                    draft.manifest.name, draft.manifest.version
                                )),
                        )
                        .child(badge_pill(
                            distribution_badge_label(draft.distribution_kind, lang),
                            ob.text_secondary(),
                            ob.bg_control_active(),
                            ob.border_hairline(),
                        ))
                        .child(badge_pill(st_lbl, st_fg, st_bg, st_bd))
                        .when_some(draft.attestation.as_ref(), |row, att| {
                            let score = att.verdict.overall_score;
                            let col = if att.verdict.decision == ReviewDecision::Approve {
                                ob.success()
                            } else {
                                ob.warning()
                            };
                            row.child(badge_pill(
                                if lang.starts_with("zh") {
                                    format!("AI 审核 {score}分")
                                } else {
                                    format!("AI Review {score}")
                                },
                                col,
                                Rgba { a: 0.14, ..col },
                                Rgba { a: 0.28, ..col },
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!("{} · sha256:{short_sha}…", draft.app_id)),
                ),
        )
        .child(
            openbot_secondary_btn(
                SharedString::from(format!("miniapp-draft-resume-{}", draft.draft_id)),
                tr_str(lang, "继续审核", "Resume Review"),
                pal,
            )
            .px(px(10.0))
            .py(px(4.5))
            .text_size(px(11.5))
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let d = draft_clone.clone();
                hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.resume_local_draft(d);
                    hcx.notify();
                });
            }),
        )
}

fn render_official_review_and_consent_panel(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let mut stack = div().w_full().flex().flex_col().gap(px(12.0));

    // 1. Celebratory Published Card (when submission succeeded)
    if let Some(ref pub_resp) = modal.last_published {
        stack = stack.child(render_published_success_card(
            hub.clone(),
            pub_resp,
            pal,
            lang,
        ));
    }

    let Some(ref draft) = modal.active_draft else {
        return stack.into_any_element();
    };

    // 2. Stage-1 Deterministic Preflight Checklist
    stack = stack.child(render_preflight_report_card(
        hub.clone(),
        draft,
        &draft.preflight_report,
        pal,
        lang,
    ));

    // 3. Official AI Reviewer & Visibility Consent Card
    let provider_ready = modal.provider_info.as_ref().is_some_and(|p| p.ready);
    let is_private_publish = modal.pending_publish_visibility.is_private();
    let is_bot_consent = modal.pending_bot_consent_draft_id.as_deref()
        == Some(draft.draft_id.as_str());
    let can_confirm_review = draft.preflight_report.passed
        && (provider_ready || is_private_publish)
        && !modal.is_reviewing
        && !modal.is_submitting_store;

    let hub_confirm = hub.clone();
    let hub_decline = hub.clone();
    let hub_settings = hub.clone();
    let draft_id_for_confirm = draft.draft_id.clone();

    let reviewer_card = apple_grouped_card(pal)
        .p(px(16.0))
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
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(28.0))
                                .h(px(28.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control_active())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(tg_icon_rgba(IconName::ShieldMod, 15.0, ob.text_primary())),
                        )
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "{} · {}",
                                    tr_str(lang, "法布施官方 AI 审核官", "Fabushi Official AI Reviewer"),
                                    OFFICIAL_REVIEW_RUBRIC_VERSION
                                )),
                        ),
                )
                .when(is_bot_consent, |row| {
                    let warn = ob.warning();
                    row.child(badge_pill(
                        tr_str(lang, "来自 Bot 审核请求 · 等待本人确认", "Requested by Bot · Confirm Quota"),
                        warn,
                        Rgba { a: 0.14, ..warn },
                        Rgba { a: 0.30, ..warn },
                    ))
                }),
        )
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(ob.text_secondary())
                .child(if modal.pending_publish_visibility.is_private() {
                    tr_str(
                        lang,
                        "私密发布 · 仅自己可见（免审核）：将直接保存为仅自己可见，不消耗官方订阅 AI 审核额度，且不会出现在公开应用商店。",
                        "Private Publish (No Review): saved for your eyes only with zero official AI moderation quota spent and hidden from the public store.",
                    )
                } else {
                    tr_str(
                        lang,
                        "公开发布审核仅由 Fabushi 官方订阅指定模型在服务端权威执行（不支持本地/免费模型），官方 AI 审核通过后即自动上架公开商店，无需等待人工审核。",
                        "Public Store moderation runs exclusively server-side on Fabushi official subscription models (local/free models are disallowed); approved apps go live automatically.",
                    )
                }),
        )
        // Publish Visibility Selector (Public AI Auto-Publish vs Private No-Review)
        .child({
            let hub_vis_pub = hub.clone();
            let hub_vis_priv = hub.clone();
            let vis = modal.pending_publish_visibility;
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(tr_str(lang, "发布范围", "Visibility")),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            filter_pill(
                                "miniapp-studio-vis-public",
                                tr_str(
                                    lang,
                                    "公开（官方 AI 审核通过即上架）",
                                    "Public (Official AI Auto-Publish)",
                                ),
                                vis.is_public(),
                                pal,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                hub_vis_pub.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.pending_publish_visibility =
                                        gpui_telegram_proto::moderation_contracts::ContentVisibility::Public;
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            filter_pill(
                                "miniapp-studio-vis-private",
                                tr_str(
                                    lang,
                                    "仅自己可见（免审核）",
                                    "Private · Only Me (No Review)",
                                ),
                                vis.is_private(),
                                pal,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                hub_vis_priv.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.pending_publish_visibility =
                                        gpui_telegram_proto::moderation_contracts::ContentVisibility::Private;
                                    hcx.notify();
                                });
                            }),
                        ),
                )
        })
        // Active Provider + Estimated Token Usage Strip
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(match modal.provider_info.as_ref() {
                    Some(info) if info.ready => {
                        let succ = ob.success();
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(badge_pill(
                                tr_str(lang, "模型就绪", "Provider Ready"),
                                succ,
                                Rgba { a: 0.14, ..succ },
                                Rgba { a: 0.28, ..succ },
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(ob.text_primary())
                                    .child(format!("{} / {}", info.provider_name, info.model_id)),
                            )
                    }
                    Some(info) => {
                        let danger = ob.danger();
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(badge_pill(
                                tr_str(lang, "未配置可用 AI 模型（拒绝启动）", "No AI Provider Configured"),
                                danger,
                                Rgba { a: 0.14, ..danger },
                                Rgba { a: 0.30, ..danger },
                            ))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(danger)
                                    .child(info.message.clone().unwrap_or_else(|| {
                                        tr_str(
                                            lang,
                                            "请先在「设置 -> AI 模型服务商」中配置真实模型额度后再启动官方审核。",
                                            "Configure a real LLM provider in Settings -> AI Providers before starting Official Review.",
                                        )
                                        .to_string()
                                    })),
                            )
                    }
                    None => div()
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .child(tr_str(lang, "正在检测 AI 模型配置…", "Checking AI provider…")),
                })
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_muted())
                        .child(format!(
                            "{}: ~{} in / ~{} out tokens",
                            tr_str(lang, "预估额度", "Est. Quota"),
                            draft.preflight_report.estimated_input_tokens,
                            draft.preflight_report.estimated_output_tokens
                        )),
                ),
        )
        // Explicit Consent Action Row
        .child(
            div()
                .pt(px(2.0))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .when(!provider_ready && !is_private_publish, |row| {
                    row.child(
                        openbot_secondary_btn(
                            "miniapp-studio-open-provider-settings-btn",
                            tr_str(lang, "前往配置 AI 模型", "Open AI Settings"),
                            pal,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            hub_settings.update(cx, |_h, hcx| {
                                hcx.emit(ContentHubEvent::MiniAppStudioOpenSettingsProviders);
                            });
                        }),
                    )
                })
                .when(is_bot_consent, |row| {
                    row.child(
                        openbot_secondary_btn(
                            "miniapp-studio-decline-bot-consent-btn",
                            tr_str(lang, "暂不审核", "Decline"),
                            pal,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            hub_decline.update(cx, |_h, hcx| {
                                hcx.emit(ContentHubEvent::MiniAppStudioDeclineBotConsent);
                            });
                        }),
                    )
                })
                .child(
                    openbot_primary_cta_btn(
                        "miniapp-studio-confirm-review-btn",
                        if modal.is_submitting_store {
                            if modal.pending_publish_visibility.is_private() {
                                tr_str(lang, "正在私密保存…", "Saving Privately…")
                            } else {
                                tr_str(
                                    lang,
                                    "官方订阅模型 AI 审核并自动上架中…",
                                    "Official AI Reviewing & Auto-Publishing…",
                                )
                            }
                        } else if modal.is_reviewing {
                            tr_str(lang, "官方 AI 审核进行中…", "Official AI Review Running…")
                        } else if modal.pending_publish_visibility.is_private() {
                            tr_str(lang, "私密发布（仅自己可见 · 免审核）", "Publish Privately (No Review)")
                        } else {
                            tr_str(
                                lang,
                                "确认提交官方 AI 审核并自动上架",
                                "Confirm Official AI Review & Auto-Publish",
                            )
                        },
                        pal,
                    )
                    .when(!can_confirm_review, |el| el.opacity(0.45))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if !can_confirm_review {
                            return;
                        }
                        let did = draft_id_for_confirm.clone();
                        hub_confirm.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.is_reviewing = true;
                            h.miniapp_publish_modal.error_message = None;
                            h.miniapp_publish_modal.status_notice = None;
                            hcx.emit(ContentHubEvent::MiniAppStudioConfirmOfficialReview {
                                draft_id: did.clone(),
                            });
                            hcx.notify();
                        });
                    }),
                ),
        );

    stack = stack.child(reviewer_card);

    // 4. Live Review Progress Stream
    if !modal.review_progress_log.is_empty() {
        stack = stack.child(
            apple_grouped_card(pal)
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_primary())
                        .child(tr_str(lang, "实时审核进度", "Live Official Review Progress")),
                )
                .children(modal.review_progress_log.iter().map(|ev| {
                    div()
                        .text_size(px(11.5))
                        .text_color(ob.text_secondary())
                        .child(format_progress_event(ev, lang))
                })),
        );
    }

    // 5. 6-Dimension Scorecard & Rejection Recovery
    if let Some(ref att) = draft.attestation {
        stack = stack.child(render_scorecard_and_recovery_card(
            hub.clone(),
            draft,
            att,
            pal,
            lang,
        ));
    }

    stack.into_any_element()
}

fn render_preflight_report_card(
    hub: Entity<ContentHubWorkspace>,
    draft: &SubmissionDraft,
    report: &PreflightReport,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let danger = ob.danger();
    let warn = ob.warning();
    let is_zh = lang.starts_with("zh");
    let fix_prompt = build_bot_fix_prompt_for_draft(draft, is_zh);
    let hub_fix = hub.clone();

    apple_grouped_card(pal)
        .p(px(14.0))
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
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "Stage-1 确定性安全预检", "Stage-1 Security Preflight")),
                        )
                        .child(if report.passed {
                            badge_pill(
                                tr_str(lang, "PASS · 已通过", "PASS"),
                                succ,
                                Rgba { a: 0.14, ..succ },
                                Rgba { a: 0.30, ..succ },
                            )
                        } else {
                            badge_pill(
                                format!(
                                    "{} ({})",
                                    tr_str(lang, "BLOCKED · 阻断", "BLOCKED"),
                                    report.blockers.len()
                                ),
                                danger,
                                Rgba { a: 0.14, ..danger },
                                Rgba { a: 0.32, ..danger },
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!(
                            "{} · sha256:{}…",
                            draft.app_id,
                            draft.content_sha256.chars().take(12).collect::<String>()
                        )),
                ),
        )
        .when(!report.summary.trim().is_empty(), |col| {
            col.child(
                div()
                    .text_size(px(11.5))
                    .text_color(ob.text_secondary())
                    .child(report.summary.clone()),
            )
        })
        .when(!report.blockers.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .children(report.blockers.iter().map(|f| {
                        div()
                            .p(px(9.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.10, ..danger })
                            .border_1()
                            .border_color(Rgba { a: 0.28, ..danger })
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(danger)
                                    .child(format!(
                                        "[{}] {}",
                                        f.code,
                                        f.path.as_deref().unwrap_or("")
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_primary())
                                    .child(f.message.clone()),
                            )
                            .when_some(f.fix_hint.clone(), |inner, hint| {
                                inner.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(ob.text_secondary())
                                        .child(format!("💡 {hint}")),
                                )
                            })
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .child(
                        openbot_secondary_btn(
                            "miniapp-studio-preflight-bot-fix-btn",
                            tr_str(lang, "发给 Bot 自动修复", "Send to Bot to Fix"),
                            pal,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let p = fix_prompt.clone();
                            hub_fix.update(cx, |_h, hcx| {
                                hcx.emit(ContentHubEvent::MiniAppStudioSendFixToBot { prompt: p });
                            });
                        }),
                    ),
            )
        })
        .when(!report.warnings.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(report.warnings.iter().map(|w| {
                        div()
                            .px(px(9.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .bg(Rgba { a: 0.10, ..warn })
                            .border_1()
                            .border_color(Rgba { a: 0.25, ..warn })
                            .text_size(px(11.0))
                            .text_color(warn)
                            .child(format!("⚠ [{}] {}", w.code, w.message))
                    })),
            )
        })
}

fn render_scorecard_and_recovery_card(
    hub: Entity<ContentHubWorkspace>,
    draft: &SubmissionDraft,
    att: &LocalAiReviewAttestation,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let verdict = &att.verdict;
    let is_approved = verdict.decision == ReviewDecision::Approve;
    let (dec_label, dec_col) = match verdict.decision {
        ReviewDecision::Approve => (tr_str(lang, "审核通过 · Approved", "Approved"), succ),
        ReviewDecision::ChangesRequested => (
            tr_str(lang, "需修改 · Changes Requested", "Changes Requested"),
            warn,
        ),
        ReviewDecision::Reject => (tr_str(lang, "审核拒绝 · Rejected", "Rejected"), danger),
    };

    let d = verdict.dimensions;
    let dims: [(&str, u8, Option<u8>); 6] = [
        (
            tr_str(lang, "安全与反恶意", "Security & Anti-Malware"),
            d.security_malware,
            Some(OFFICIAL_REVIEW_MIN_SECURITY_SCORE),
        ),
        (
            tr_str(lang, "隐私与权限", "Privacy & Permissions"),
            d.privacy_permissions,
            Some(OFFICIAL_REVIEW_MIN_PRIVACY_SCORE),
        ),
        (
            tr_str(lang, "内容与合规", "Content & Legal Safety"),
            d.content_legal_safety,
            Some(OFFICIAL_REVIEW_MIN_CONTENT_SCORE),
        ),
        (
            tr_str(lang, "功能与可用性", "Functionality & Usability"),
            d.functionality_renderability,
            None,
        ),
        (
            tr_str(lang, "商店信息质量", "Store Listing Quality"),
            d.metadata_store_quality,
            None,
        ),
        (
            tr_str(lang, "网址与网络安全", "URL & Network Safety"),
            d.url_web_safety,
            None,
        ),
    ];

    let is_zh = lang.starts_with("zh");
    let fix_prompt = build_bot_fix_prompt_for_draft(draft, is_zh);
    let hub_fix = hub.clone();
    let hub_rerun = hub.clone();
    let is_website = draft.distribution_kind == HarnessDistributionKind::HostedUrl;
    let rerun_path = draft
        .project_dir
        .as_ref()
        .or(draft.fapp_path.as_ref())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    apple_grouped_card(pal)
        .p(px(16.0))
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
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "官方 6 维评分报告", "Official 6-Dimension Scorecard")),
                        )
                        .child(badge_pill(
                            dec_label,
                            dec_col,
                            Rgba { a: 0.14, ..dec_col },
                            Rgba { a: 0.30, ..dec_col },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(22.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(if verdict.overall_score >= OFFICIAL_REVIEW_MIN_OVERALL_SCORE {
                                    succ
                                } else {
                                    dec_col
                                })
                                .child(format!("{}", verdict.overall_score)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(format!("/ 100 (≥{OFFICIAL_REVIEW_MIN_OVERALL_SCORE})")),
                        ),
                ),
        )
        // 6 Dimension Score Bars
        .child(div().flex().flex_wrap().gap(px(8.0)).children(
            dims.into_iter().map(|(label, score, min_req)| {
                let passed_dim = min_req.map_or(score >= 60, |m| score >= m);
                let bar_col = if passed_dim { succ } else { danger };
                let bar_pct = (f32::from(score.min(100)) / 100.0).clamp(0.04, 1.0);
                div()
                    .w(px(208.0))
                    .max_w_full()
                    .p(px(10.0))
                    .rounded(px(9.0))
                    .bg(ob.bg_control())
                    .border_1()
                    .border_color(ob.border_hairline())
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_secondary())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(bar_col)
                                    .child(match min_req {
                                        Some(m) => format!("{score} (≥{m})"),
                                        None => format!("{score}"),
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(5.0))
                            .rounded(px(999.0))
                            .bg(ob.bg_control_active())
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(bar_pct))
                                    .rounded(px(999.0))
                                    .bg(bar_col),
                            ),
                    )
            }),
        ))
        // Summary & Token Usage
        .child(
            div()
                .p(px(10.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(ob.text_primary())
                        .child(verdict.summary.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(ob.text_muted())
                        .child(format!(
                            "{} / {} · tokens: {} in / {} out ({} total)",
                            att.provider_name,
                            att.model_id,
                            att.token_usage.input_tokens,
                            att.token_usage.output_tokens,
                            att.token_usage.total_tokens
                        )),
                ),
        )
        // Rejection / ChangesRequested Issues + Fix Hints + 1-Click Bot Recovery
        .when(!is_approved, |col| {
            col.when(!verdict.blocking_issues.is_empty(), |inner| {
                inner.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(danger)
                                .child(tr_str(lang, "阻断问题清单", "Blocking Issues")),
                        )
                        .children(verdict.blocking_issues.iter().map(|issue| {
                            div()
                                .p(px(9.0))
                                .rounded(px(8.0))
                                .bg(Rgba { a: 0.10, ..danger })
                                .border_1()
                                .border_color(Rgba { a: 0.28, ..danger })
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(danger)
                                        .child(format!(
                                            "[{} · {}]{}",
                                            issue.dimension,
                                            issue.code,
                                            issue
                                                .path
                                                .as_deref()
                                                .map(|p| format!(" {p}"))
                                                .unwrap_or_default()
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_primary())
                                        .child(issue.message.clone()),
                                )
                                .when_some(issue.fix_hint.clone(), |card, hint| {
                                    card.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(ob.text_secondary())
                                            .child(format!("💡 {hint}")),
                                    )
                                })
                        })),
                )
            })
            .when(!verdict.fix_hints.is_empty(), |inner| {
                inner.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(tr_str(lang, "修复建议", "Fix Hints")),
                        )
                        .children(verdict.fix_hints.iter().map(|hint| {
                            div()
                                .text_size(px(11.5))
                                .text_color(ob.text_secondary())
                                .child(format!("• {hint}"))
                        })),
                )
            })
            .child(
                div()
                    .pt(px(2.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        openbot_primary_cta_btn(
                            "miniapp-studio-send-bot-fix-btn",
                            tr_str(lang, "✦ 发给 Bot 自动修复", "✦ Send to Bot to Fix"),
                            pal,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let p = fix_prompt.clone();
                            hub_fix.update(cx, |_h, hcx| {
                                hcx.emit(ContentHubEvent::MiniAppStudioSendFixToBot { prompt: p });
                            });
                        }),
                    )
                    .child(
                        openbot_secondary_btn(
                            "miniapp-studio-rerun-preflight-btn",
                            tr_str(lang, "重新预检提交", "Re-run Preflight"),
                            pal,
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let path_owned = rerun_path.clone();
                            hub_rerun.update(cx, |h, hcx| {
                                h.miniapp_publish_modal.is_preparing_draft = true;
                                h.miniapp_publish_modal.error_message = None;
                                if is_website {
                                    hcx.emit(ContentHubEvent::MiniAppStudioPrepareWebsiteDraft);
                                } else {
                                    let p = if !path_owned.trim().is_empty() {
                                        path_owned
                                    } else {
                                        h.miniapp_publish_modal.package_path.text.clone()
                                    };
                                    hcx.emit(ContentHubEvent::MiniAppStudioPrepareFappDraft {
                                        path: p,
                                    });
                                }
                                hcx.notify();
                            });
                        }),
                    ),
            )
        })
}

fn render_published_success_card(
    hub: Entity<ContentHubWorkspace>,
    resp: &SubmitStoreAppResponse,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let is_private = resp.status.eq_ignore_ascii_case("private")
        || resp.status.eq_ignore_ascii_case("private_exempt");
    let is_live =
        resp.status.eq_ignore_ascii_case("published") || resp.status.eq_ignore_ascii_case("approved");
    let accent = if is_live {
        succ
    } else if is_private {
        ob.accent()
    } else {
        warn
    };
    let deep_link = if resp.deep_link.trim().is_empty() {
        format!("fabushi://apps/{}", resp.slug)
    } else {
        resp.deep_link.clone()
    };

    let hub_copy = hub.clone();
    let hub_open = hub.clone();
    let link_copy = deep_link.clone();
    let app_id_open = resp.app_id.clone();
    let slug_open = resp.slug.clone();

    apple_grouped_card(pal)
        .p(px(16.0))
        .bg(Rgba { a: 0.10, ..accent })
        .border_color(Rgba { a: 0.35, ..accent })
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
                        .text_size(px(15.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent)
                        .child(if is_live {
                            tr_str(
                                lang,
                                "🎉 官方订阅模型 AI 审核通过 · 已自动上架！",
                                "🎉 Approved by Official AI Reviewer · Auto-Published!",
                            )
                        } else if is_private {
                            tr_str(
                                lang,
                                "✓ 私密发布 · 仅自己可见（免审核）",
                                "✓ Published Privately · Only Visible to You (No Review)",
                            )
                        } else {
                            tr_str(
                                lang,
                                "● AI 审核未通过 · 请按建议修改",
                                "● AI Review Failed · Please Revise",
                            )
                        }),
                )
                .child(badge_pill(
                    if lang.starts_with("zh") {
                        format!("AI 审核 {}分", resp.review_score)
                    } else {
                        format!("AI Review {}", resp.review_score)
                    },
                    accent,
                    Rgba { a: 0.16, ..accent },
                    Rgba { a: 0.36, ..accent },
                )),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_primary())
                .child(format!(
                    "{} v{}  ·  {}  ·  audit: {}",
                    resp.app_id, resp.version, resp.status, resp.audit_id
                )),
        )
        .child(
            div()
                .p(px(10.0))
                .rounded(px(8.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_primary())
                        .child(deep_link),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            openbot_secondary_btn(
                                "miniapp-studio-copy-deeplink-btn",
                                tr_str(lang, "复制深链", "Copy Deep Link"),
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(5.0))
                            .text_size(px(11.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let l = link_copy.clone();
                                hub_copy.update(cx, |_h, hcx| {
                                    hcx.emit(ContentHubEvent::MiniAppStudioCopyText {
                                        text: l,
                                        label: "deep link".to_string(),
                                    });
                                });
                            }),
                        )
                        .when(is_live, |row| {
                            row.child(
                                openbot_primary_cta_btn(
                                    "miniapp-studio-open-published-btn",
                                    tr_str(lang, "立即打开小程序", "Open MiniApp Now"),
                                    pal,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    let a = app_id_open.clone();
                                    let s = slug_open.clone();
                                    hub_open.update(cx, |_h, hcx| {
                                        hcx.emit(ContentHubEvent::MiniAppStudioOpenPublishedApp {
                                            app_id: a,
                                            slug: s,
                                        });
                                    });
                                }),
                            )
                        }),
                ),
        )
}
