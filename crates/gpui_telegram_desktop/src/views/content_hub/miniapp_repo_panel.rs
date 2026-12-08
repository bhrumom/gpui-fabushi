#![forbid(unsafe_code)]

//! Expandable Repository, Versioning, Channel Rollback, GitHub Sync & E2EE Developer Key Sync
//! sub-panel (`MiniAppRepoPanelState`) mounted inside `MiniAppPublishModal` Tab 3 (`MySubmissions`).

use std::cmp::Ordering;
use std::collections::BTreeSet;

use fabushi_harness::apps::{
    GitCheckpointEntry, SemVer, SemVerBumpKind as HarnessBumpKind, bump_semver, is_valid_app_slug,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppDiffResponse, MiniAppFileChangeKind, MiniAppReleaseChannel, MiniAppRepoAuthorKind,
    MiniAppRepoInfoDto, MiniAppRevisionDto, SemVerBumpKind as ProtoBumpKind,
};
use gpui_telegram_proto::miniapp_submission_contracts::MyAppSubmissionItemDto;

use crate::i18n::tr_str;
use crate::theme::TdesktopThemePalette;
use crate::views::content_hub::apple_primitives::{
    EditableFieldState, apple_grouped_card, filter_pill, openbot_primary_cta_btn,
    openbot_secondary_btn,
};
use crate::views::content_hub::miniapp_publish_modal::{
    MiniAppPublishField, MiniAppPublishModalState, badge_pill, render_studio_field,
};
use crate::views::content_hub::{ContentHubEvent, ContentHubWorkspace};

const MAX_DIFF_PREVIEW_LINES_PER_FILE: usize = 60;

/// Active sub-tab inside the expandable MiniApp repository & release management panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MiniAppRepoSubTab {
    #[default]
    Timeline,
    Release,
    Channels,
    GitHub,
}

/// Color-coding category for a single unified diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Added,
    Removed,
    Hunk,
    Context,
}

/// Classifies a unified diff line for syntax tinting in the Desktop diff viewer.
pub fn classify_unified_diff_line(line: &str) -> DiffLineKind {
    if line.starts_with("@@") {
        DiffLineKind::Hunk
    } else if line.starts_with('+') && !line.starts_with("+++") {
        DiffLineKind::Added
    } else if line.starts_with('-') && !line.starts_with("---") {
        DiffLineKind::Removed
    } else {
        DiffLineKind::Context
    }
}

/// Compares two SemVer strings (`MAJOR.MINOR.PATCH` with optional prerelease/build).
pub fn compare_semver_strings(a: &str, b: &str) -> Option<Ordering> {
    let pa = SemVer::parse(a.trim())?;
    let pb = SemVer::parse(b.trim())?;
    Some(pa.cmp(&pb))
}

/// Previews the next SemVer version for a given bump kind, falling back gracefully on unparseable
/// versions so button labels remain informative.
pub fn preview_next_semver(current: &str, bump: ProtoBumpKind) -> String {
    let harness_kind = match bump {
        ProtoBumpKind::Patch => HarnessBumpKind::Patch,
        ProtoBumpKind::Minor => HarnessBumpKind::Minor,
        ProtoBumpKind::Major => HarnessBumpKind::Major,
    };
    bump_semver(current.trim(), harness_kind).unwrap_or_else(|_| match bump {
        ProtoBumpKind::Patch => "0.1.1".to_string(),
        ProtoBumpKind::Minor => "0.2.0".to_string(),
        ProtoBumpKind::Major => "1.0.0".to_string(),
    })
}

/// Returns a localized display label for a revision's author kind (`user`/`bot`/`github`/`system`).
pub fn author_kind_badge_label(kind: MiniAppRepoAuthorKind, lang: &str) -> &'static str {
    match kind {
        MiniAppRepoAuthorKind::User => tr_str(lang, "作者", "User"),
        MiniAppRepoAuthorKind::Bot => "Bot",
        MiniAppRepoAuthorKind::Github => "GitHub",
        MiniAppRepoAuthorKind::System => tr_str(lang, "系统", "System"),
    }
}

/// Derives a collision-free, valid MiniApp slug (`a-z0-9-`, `<= 48` chars) for 1-click Remix/Fork.
pub fn derive_fork_slug(source_slug: &str, existing_local_slugs: &[String]) -> String {
    let cleaned_base: String = source_slug
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed_base = cleaned_base.trim_matches('-');
    let mut base = if trimmed_base.is_empty() {
        "miniapp".to_string()
    } else {
        trimmed_base.to_string()
    };
    // Keep room for `-remix-99` suffix within 48-char slug limit.
    if base.len() > 36 {
        base.truncate(36);
        base = base.trim_end_matches('-').to_string();
        if base.is_empty() {
            base = "miniapp".to_string();
        }
    }

    let taken: BTreeSet<String> = existing_local_slugs
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();

    let first = format!("{base}-remix");
    if is_valid_app_slug(&first) && !taken.contains(&first) {
        return first;
    }
    for n in 2..=999 {
        let candidate = format!("{base}-remix-{n}");
        if is_valid_app_slug(&candidate) && !taken.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-remix-new")
}

/// Builds the rich pre-filled Bot chat prompt when a creator clicks「继续和 Bot 修改」on an
/// existing published MiniApp (including cross-machine auto-pull context).
#[allow(clippy::too_many_arguments)]
pub fn build_bot_iterate_prompt(
    app_name: &str,
    app_id: &str,
    slug: &str,
    live_version: &str,
    workspace_dir: Option<&str>,
    recent_changelog: Option<&str>,
    pulled_from_cloud: bool,
    is_zh: bool,
) -> String {
    let mut lines = Vec::new();
    if is_zh {
        lines.push(format!(
            "请帮我继续迭代优化已上架的小程序「{app_name}」（app_id: `{app_id}`, slug: `{slug}`, 当前线上版本: v{live_version}）："
        ));
        if let Some(dir) = workspace_dir.map(str::trim).filter(|s| !s.is_empty()) {
            if pulled_from_cloud {
                lines.push(format!(
                    "- 已自动从云端拉取最新源码到本地工作区：`{dir}`"
                ));
            } else {
                lines.push(format!("- 本地工作区路径：`{dir}`"));
            }
        }
        if let Some(notes) = recent_changelog.map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- 最近变更记录：{notes}"));
        }
        lines.push(
            "- 修改后请先调用 miniapp_preview_install 在右侧面板实时预览（会自动保存本地 Git 检查点）；确认满意后帮我用 miniapp_bump_version 升版并执行 Diff 感知官方 AI 审核后发布新版本。"
                .to_string(),
        );
        lines.push("这次我想修改的功能是：".to_string());
    } else {
        lines.push(format!(
            "Help me continue iterating on my published MiniApp '{app_name}' (app_id: `{app_id}`, slug: `{slug}`, live version: v{live_version}):"
        ));
        if let Some(dir) = workspace_dir.map(str::trim).filter(|s| !s.is_empty()) {
            if pulled_from_cloud {
                lines.push(format!(
                    "- Automatically pulled latest cloud revision into local workspace: `{dir}`"
                ));
            } else {
                lines.push(format!("- Local workspace path: `{dir}`"));
            }
        }
        if let Some(notes) = recent_changelog.map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- Recent changelog: {notes}"));
        }
        lines.push(
            "- After editing, run miniapp_preview_install for live side-panel preview (auto-saves a local Git checkpoint), then use miniapp_bump_version and Diff-Aware Official AI Review when ready to release."
                .to_string(),
        );
        lines.push("What I want to change next: ".to_string());
    }
    lines.join("\n")
}

/// Builds the pre-filled Bot co-creation prompt immediately after a user forks/remixes a store app.
#[allow(clippy::too_many_arguments)]
pub fn build_bot_remix_prompt(
    new_name: &str,
    new_app_id: &str,
    new_slug: &str,
    source_app_id: &str,
    source_version: &str,
    workspace_dir: &str,
    is_zh: bool,
) -> String {
    if is_zh {
        format!(
            "我刚刚从商店 Fork 了小程序 `{source_app_id}` (v{source_version}) 为我的新二创项目「{new_name}」（new_app_id: `{new_app_id}`, slug: `{new_slug}`），源码已拉取到本地工作区：`{workspace_dir}`。\n请先查看该目录结构与 manifest.json，帮我按我的想法改造界面与功能，每次改动后调用 miniapp_preview_install 实时预览，完成后再走官方 AI 审核上架。我想把它改造成："
        )
    } else {
        format!(
            "I just forked `{source_app_id}` (v{source_version}) into my new remix MiniApp '{new_name}' (app_id: `{new_app_id}`, slug: `{new_slug}`), unpacked into local workspace: `{workspace_dir}`.\nPlease inspect the project and manifest.json, help me customize it, preview each iteration via miniapp_preview_install, and prepare Official AI Review when ready. Here is how I want to remix it: "
        )
    }
}

/// Interactive state for the expandable「版本与发布管理」panel inside Tab 3 (`MySubmissions`).
#[derive(Debug, Clone, Default)]
pub struct MiniAppRepoPanelState {
    pub selected_app_id: Option<String>,
    pub selected_slug: String,
    pub selected_name: String,
    pub selected_version: String,
    pub active_sub_tab: MiniAppRepoSubTab,

    pub is_loading: bool,
    pub busy_action: Option<String>,
    pub error_message: Option<String>,
    pub status_notice: Option<String>,

    pub repo_info: Option<MiniAppRepoInfoDto>,
    pub revisions: Vec<MiniAppRevisionDto>,
    pub local_checkpoints: Vec<GitCheckpointEntry>,
    pub local_workspace_path: Option<String>,
    pub published_versions: Vec<String>,

    pub is_loading_diff: bool,
    pub selected_diff_rev_id: Option<String>,
    pub active_diff: Option<MiniAppDiffResponse>,

    pub target_channel: MiniAppReleaseChannel,
    pub release_notes: EditableFieldState,

    pub github_url: EditableFieldState,
    pub allow_remix: bool,
    pub generated_workflow_preview: Option<String>,

    pub dev_key_id: Option<String>,
    pub dev_key_sync_notice: Option<String>,
}

impl MiniAppRepoPanelState {
    pub fn is_open(&self) -> bool {
        self.selected_app_id.is_some()
    }

    pub fn is_open_for(&self, app_id: &str) -> bool {
        self.selected_app_id.as_deref() == Some(app_id)
    }

    pub fn open_for_submission(&mut self, item: &MyAppSubmissionItemDto) {
        self.selected_app_id = Some(item.app_id.clone());
        self.selected_slug = item.slug.clone();
        self.selected_name = item.name.clone();
        self.selected_version = item
            .active_stable_version
            .clone()
            .unwrap_or_else(|| item.version.clone());
        self.active_sub_tab = MiniAppRepoSubTab::Timeline;
        self.is_loading = true;
        self.busy_action = None;
        self.error_message = None;
        self.status_notice = None;
        self.repo_info = None;
        self.revisions.clear();
        self.local_checkpoints.clear();
        self.local_workspace_path = None;
        self.published_versions = item.versions.clone();
        self.is_loading_diff = false;
        self.selected_diff_rev_id = None;
        self.active_diff = None;
        self.target_channel = MiniAppReleaseChannel::Stable;
        self.release_notes.clear();
        self.github_url
            .set_text(item.repository_url.clone().unwrap_or_default());
        self.allow_remix = item.allow_remix;
        self.generated_workflow_preview = None;
        self.dev_key_sync_notice = None;
    }

    pub fn close(&mut self) {
        self.selected_app_id = None;
        self.is_loading = false;
        self.busy_action = None;
        self.error_message = None;
        self.status_notice = None;
        self.active_diff = None;
        self.selected_diff_rev_id = None;
        self.release_notes.set_ime_preedit(None);
        self.github_url.set_ime_preedit(None);
    }

    /// Applies asynchronously fetched cloud repo metadata, revision history, and local Git
    /// checkpoints if the panel is still showing `app_id`.
    pub fn apply_loaded_bundle(
        &mut self,
        app_id: &str,
        repo: Option<MiniAppRepoInfoDto>,
        revisions: Vec<MiniAppRevisionDto>,
        local_checkpoints: Vec<GitCheckpointEntry>,
        local_workspace_path: Option<String>,
        dev_key_id: Option<String>,
    ) {
        if self.selected_app_id.as_deref() != Some(app_id) {
            return;
        }
        self.is_loading = false;
        if let Some(ref info) = repo {
            if let Some(ref url) = info.repository_url {
                if self.github_url.text.trim().is_empty() {
                    self.github_url.set_text(url.clone());
                }
            }
            self.allow_remix = info.allow_remix;
            if let Some(ref stable) = info.active_stable_version {
                self.selected_version = stable.clone();
            }
        }
        self.repo_info = repo;
        self.revisions = revisions;
        self.local_checkpoints = local_checkpoints;
        self.local_workspace_path = local_workspace_path;
        self.dev_key_id = dev_key_id;
    }

    /// Applies a loaded revision diff if `app_id` is still selected, and pre-fills empty
    /// `release_notes` with the server's auto-drafted `suggested_release_notes`.
    pub fn apply_diff(&mut self, app_id: &str, rev_id: String, diff: MiniAppDiffResponse) {
        if self.selected_app_id.as_deref() != Some(app_id) {
            return;
        }
        self.is_loading_diff = false;
        self.selected_diff_rev_id = Some(rev_id);
        if self.release_notes.text.trim().is_empty()
            && !diff.suggested_release_notes.trim().is_empty()
        {
            self.release_notes
                .set_text(diff.suggested_release_notes.trim().to_string());
        }
        self.active_diff = Some(diff);
    }

    pub fn effective_stable_version(&self, item: &MyAppSubmissionItemDto) -> Option<String> {
        self.repo_info
            .as_ref()
            .and_then(|r| r.active_stable_version.clone())
            .or_else(|| item.active_stable_version.clone())
            .or_else(|| {
                (!item.version.trim().is_empty()
                    && item.status.eq_ignore_ascii_case("published"))
                .then(|| item.version.clone())
            })
    }

    pub fn effective_beta_version(&self, item: &MyAppSubmissionItemDto) -> Option<String> {
        self.repo_info
            .as_ref()
            .and_then(|r| r.active_beta_version.clone())
            .or_else(|| item.active_beta_version.clone())
    }

    pub fn effective_head_rev_id(&self, item: &MyAppSubmissionItemDto) -> Option<String> {
        self.repo_info
            .as_ref()
            .and_then(|r| r.head_rev_id.clone())
            .or_else(|| self.revisions.first().map(|r| r.rev_id.clone()))
            .or_else(|| item.head_rev_id.clone())
    }

    /// Merges and sorts all published immutable versions (highest SemVer first) for instant
    /// channel rollback & promotion.
    pub fn all_published_versions(&self, item: &MyAppSubmissionItemDto) -> Vec<String> {
        let mut unique: BTreeSet<String> = BTreeSet::new();
        for v in &item.versions {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                unique.insert(trimmed.to_string());
            }
        }
        for v in &self.published_versions {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                unique.insert(trimmed.to_string());
            }
        }
        if let Some(v) = self.effective_stable_version(item) {
            unique.insert(v);
        }
        if let Some(v) = self.effective_beta_version(item) {
            unique.insert(v);
        }
        for rev in &self.revisions {
            if let Some(ref rv) = rev.release_version {
                let trimmed = rv.trim();
                if !trimmed.is_empty() {
                    unique.insert(trimmed.to_string());
                }
            }
        }
        if !item.version.trim().is_empty() {
            unique.insert(item.version.trim().to_string());
        }
        let mut versions: Vec<String> = unique.into_iter().collect();
        versions.sort_by(|a, b| {
            compare_semver_strings(b, a).unwrap_or_else(|| b.cmp(a))
        });
        versions
    }
}

/// Renders the expandable「版本与发布管理」panel inside Tab 3 (`MySubmissions`) for `item`.
pub fn render_miniapp_repo_management_panel(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    item: &MyAppSubmissionItemDto,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let rp = &modal.repo_panel;

    let app_id = item.app_id.clone();
    let slug = item.slug.clone();
    let stable_ver = rp.effective_stable_version(item);
    let beta_ver = rp.effective_beta_version(item);
    let head_rev = rp.effective_head_rev_id(item);
    let has_local = rp.local_workspace_path.is_some();
    let is_busy = rp.is_loading || rp.busy_action.is_some();

    let hub_pull = hub.clone();
    let hub_refresh = hub.clone();
    let hub_close = hub.clone();
    let aid_pull = app_id.clone();
    let slug_pull = slug.clone();
    let ver_pull = stable_ver.clone().or_else(|| Some(item.version.clone()));
    let rev_pull = head_rev.clone();
    let aid_refresh = app_id.clone();
    let slug_refresh = slug.clone();

    let tabs: &[(MiniAppRepoSubTab, &'static str, &'static str, &'static str)] = &[
        (
            MiniAppRepoSubTab::Timeline,
            "timeline",
            "版本时间轴",
            "Timeline & Diff",
        ),
        (
            MiniAppRepoSubTab::Release,
            "release",
            "一键升版",
            "Auto-Bump",
        ),
        (
            MiniAppRepoSubTab::Channels,
            "channels",
            "通道与秒级回滚",
            "Channels & Rollback",
        ),
        (
            MiniAppRepoSubTab::GitHub,
            "github",
            "GitHub · 二创 · 密钥",
            "GitHub · Remix · Key",
        ),
    ];

    apple_grouped_card(pal)
        .p(px(14.0))
        .bg(ob.bg_surface())
        .border_color(ob.border_strong_hairline())
        .flex()
        .flex_col()
        .gap(px(10.0))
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
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "{} · {}",
                                    tr_str(lang, "版本与发布管理", "Version & Release Studio"),
                                    item.name
                                )),
                        )
                        .child(if has_local {
                            badge_pill(
                                tr_str(lang, "本地工作区就绪", "Local Workspace Ready"),
                                succ,
                                Rgba { a: 0.14, ..succ },
                                Rgba { a: 0.28, ..succ },
                            )
                        } else {
                            badge_pill(
                                tr_str(lang, "仅云端 · 可一键拉取", "Cloud Only · Pull Ready"),
                                warn,
                                Rgba { a: 0.14, ..warn },
                                Rgba { a: 0.28, ..warn },
                            )
                        })
                        .when_some(
                            rp.repo_info
                                .as_ref()
                                .filter(|r| r.revision_count > 0)
                                .map(|r| r.revision_count),
                            |row, cnt| {
                                row.child(badge_pill(
                                    format!("{cnt} {}", tr_str(lang, "个修订", "revs")),
                                    ob.text_secondary(),
                                    ob.bg_control_active(),
                                    ob.border_hairline(),
                                ))
                            },
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            openbot_secondary_btn(
                                SharedString::from(format!("miniapp-repo-pull-{app_id}")),
                                if has_local {
                                    tr_str(lang, "从云端同步", "Sync Cloud")
                                } else {
                                    tr_str(lang, "拉取到本地", "Pull to Local")
                                },
                                pal,
                            )
                            .px(px(9.0))
                            .py(px(3.5))
                            .text_size(px(11.0))
                            .when(is_busy, |el| el.opacity(0.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if is_busy {
                                    return;
                                }
                                let aid = aid_pull.clone();
                                let sl = slug_pull.clone();
                                let fv = ver_pull.clone();
                                let rv = rev_pull.clone();
                                hub_pull.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("pull".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioPullRepoToLocal {
                                        app_id: aid,
                                        slug: sl,
                                        fallback_version: fv,
                                        rev_id: rv,
                                    });
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                SharedString::from(format!("miniapp-repo-refresh-{app_id}")),
                                if rp.is_loading {
                                    tr_str(lang, "加载中…", "Loading…")
                                } else {
                                    tr_str(lang, "刷新", "Refresh")
                                },
                                pal,
                            )
                            .px(px(9.0))
                            .py(px(3.5))
                            .text_size(px(11.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let aid = aid_refresh.clone();
                                let sl = slug_refresh.clone();
                                hub_refresh.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.is_loading = true;
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioLoadRepoPanel {
                                        app_id: aid,
                                        slug: sl,
                                    });
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                SharedString::from(format!("miniapp-repo-close-{app_id}")),
                                tr_str(lang, "收起", "Collapse"),
                                pal,
                            )
                            .px(px(9.0))
                            .py(px(3.5))
                            .text_size(px(11.0))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                hub_close.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.close();
                                    h.miniapp_publish_modal.focused_field = None;
                                    hcx.notify();
                                });
                            }),
                        ),
                ),
        )
        // Sub-tab bar
        .child(div().flex().flex_wrap().items_center().gap(px(6.0)).children(
            tabs.iter().map(|&(sub_tab, slug_id, zh, en)| {
                let hub_tab = hub.clone();
                filter_pill(
                    SharedString::from(format!("miniapp-repo-subtab-{slug_id}")),
                    tr_str(lang, zh, en),
                    rp.active_sub_tab == sub_tab,
                    pal,
                )
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    hub_tab.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.clear_all_preedits();
                        h.miniapp_publish_modal.repo_panel.active_sub_tab = sub_tab;
                        h.miniapp_publish_modal.focused_field = match sub_tab {
                            MiniAppRepoSubTab::Release => {
                                Some(MiniAppPublishField::RepoReleaseNotes)
                            }
                            MiniAppRepoSubTab::GitHub => Some(MiniAppPublishField::RepoGitHubUrl),
                            MiniAppRepoSubTab::Timeline | MiniAppRepoSubTab::Channels => None,
                        };
                        hcx.notify();
                    });
                })
            }),
        ))
        // Panel-local error & notice
        .when_some(rp.error_message.clone(), |col, err| {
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
        .when_some(rp.status_notice.clone(), |col, note| {
            col.child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..succ })
                    .border_1()
                    .border_color(Rgba { a: 0.28, ..succ })
                    .text_size(px(11.5))
                    .text_color(succ)
                    .child(note),
            )
        })
        // Active Sub-Tab Body
        .child(match rp.active_sub_tab {
            MiniAppRepoSubTab::Timeline => render_timeline_subtab(
                hub,
                rp,
                item,
                head_rev.as_deref(),
                pal,
                lang,
            ),
            MiniAppRepoSubTab::Release => render_release_bump_subtab(
                hub,
                modal,
                item,
                stable_ver.as_deref(),
                head_rev.as_deref(),
                pal,
                lang,
            ),
            MiniAppRepoSubTab::Channels => render_channels_rollback_subtab(
                hub,
                rp,
                item,
                stable_ver.as_deref(),
                beta_ver.as_deref(),
                pal,
                lang,
            ),
            MiniAppRepoSubTab::GitHub => render_github_remix_key_subtab(
                hub,
                modal,
                item,
                pal,
                lang,
            ),
        })
}

fn render_timeline_subtab(
    hub: Entity<ContentHubWorkspace>,
    rp: &MiniAppRepoPanelState,
    item: &MyAppSubmissionItemDto,
    head_rev: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let is_busy = rp.busy_action.is_some();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Cloud Revisions Section
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ob.text_secondary())
                        .child(format!(
                            "{} ({})",
                            tr_str(lang, "云端修订历史 (Cloud Revisions)", "Cloud Revisions"),
                            rp.revisions.len()
                        )),
                )
                .when(rp.revisions.is_empty() && !rp.is_loading, |col| {
                    col.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(ob.bg_control())
                            .text_size(px(11.5))
                            .text_color(ob.text_muted())
                            .child(tr_str(
                                lang,
                                "暂无云端修订记录；点击上方「刷新」或通过 Bot / CLI 提交一次改动后自动生成版本时间轴。",
                                "No cloud revisions yet. Click Refresh or push an edit via Bot / CLI to hydrate the revision timeline.",
                            )),
                    )
                })
                .children(rp.revisions.iter().take(15).map(|rev| {
                    let is_head = head_rev == Some(rev.rev_id.as_str());
                    let is_selected_diff =
                        rp.selected_diff_rev_id.as_deref() == Some(rev.rev_id.as_str());
                    let short_rev: String = rev.rev_id.chars().take(10).collect();
                    let hub_diff = hub.clone();
                    let hub_rev = hub.clone();
                    let aid_diff = item.app_id.clone();
                    let from_diff = rev.parent_rev_id.clone();
                    let to_diff = rev.rev_id.clone();
                    let aid_rev = item.app_id.clone();
                    let slug_rev = item.slug.clone();
                    let target_rev = rev.rev_id.clone();
                    let expected_head = head_rev.map(str::to_string);

                    div()
                        .p(px(9.0))
                        .rounded(px(9.0))
                        .bg(if is_selected_diff {
                            ob.bg_control_active()
                        } else {
                            ob.bg_control()
                        })
                        .border_1()
                        .border_color(ob.border_hairline())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(200.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(badge_pill(
                                            author_kind_badge_label(rev.author_kind, lang),
                                            ob.text_secondary(),
                                            ob.bg_control_active(),
                                            ob.border_hairline(),
                                        ))
                                        .when(is_head, |r| {
                                            r.child(badge_pill(
                                                "HEAD",
                                                succ,
                                                Rgba { a: 0.14, ..succ },
                                                Rgba { a: 0.30, ..succ },
                                            ))
                                        })
                                        .when_some(rev.release_version.as_ref(), |r, rv| {
                                            let ch = rev
                                                .release_channel
                                                .map(|c| format!(" · {}", c.as_str()))
                                                .unwrap_or_default();
                                            r.child(badge_pill(
                                                format!("v{rv}{ch}"),
                                                warn,
                                                Rgba { a: 0.14, ..warn },
                                                Rgba { a: 0.30, ..warn },
                                            ))
                                        })
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(ob.text_primary())
                                                .child(if rev.message.trim().is_empty() {
                                                    "(no message)".to_string()
                                                } else {
                                                    rev.message.clone()
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(ob.text_muted())
                                        .child(format!(
                                            "{short_rev} · {} {} · {}",
                                            rev.file_count,
                                            tr_str(lang, "个文件", "files"),
                                            rev.created_at
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .child(
                                    openbot_secondary_btn(
                                        SharedString::from(format!(
                                            "miniapp-rev-diff-{}",
                                            rev.rev_id
                                        )),
                                        tr_str(lang, "查看 Diff", "Diff"),
                                        pal,
                                    )
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .text_size(px(10.5))
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        let aid = aid_diff.clone();
                                        let from = from_diff.clone();
                                        let to = to_diff.clone();
                                        hub_diff.update(cx, |h, hcx| {
                                            h.miniapp_publish_modal.repo_panel.is_loading_diff =
                                                true;
                                            h.miniapp_publish_modal
                                                .repo_panel
                                                .selected_diff_rev_id = Some(to.clone());
                                            hcx.emit(ContentHubEvent::MiniAppStudioLoadRepoDiff {
                                                app_id: aid,
                                                from_rev_id: from,
                                                to_rev_id: to,
                                            });
                                            hcx.notify();
                                        });
                                    }),
                                )
                                .when(!is_head, |row| {
                                    row.child(
                                        openbot_secondary_btn(
                                            SharedString::from(format!(
                                                "miniapp-rev-revert-{}",
                                                rev.rev_id
                                            )),
                                            tr_str(lang, "一键回退", "Revert"),
                                            pal,
                                        )
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .text_size(px(10.5))
                                        .when(is_busy, |el| el.opacity(0.5))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            if is_busy {
                                                return;
                                            }
                                            let aid = aid_rev.clone();
                                            let sl = slug_rev.clone();
                                            let tgt = target_rev.clone();
                                            let exp = expected_head.clone();
                                            hub_rev.update(cx, |h, hcx| {
                                                h.miniapp_publish_modal.repo_panel.busy_action =
                                                    Some("revert".to_string());
                                                h.miniapp_publish_modal.repo_panel.error_message =
                                                    None;
                                                hcx.emit(
                                                    ContentHubEvent::MiniAppStudioRevertRevision {
                                                        app_id: aid,
                                                        slug: sl,
                                                        target_rev_id: tgt,
                                                        expected_parent_rev_id: exp,
                                                    },
                                                );
                                                hcx.notify();
                                            });
                                        }),
                                    )
                                }),
                        )
                })),
        )
        // Active Diff & Permission Diff Card
        .when(rp.is_loading_diff, |col| {
            col.child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(ob.bg_control())
                    .text_size(px(11.5))
                    .text_color(ob.text_muted())
                    .child(tr_str(lang, "正在加载文件与权限 Diff…", "Loading File & Permission Diff…")),
            )
        })
        .when_some(rp.active_diff.as_ref(), |col, diff| {
            col.child(render_diff_viewer_card(diff, pal, lang))
        })
        // Local Git Checkpoints Section
        .when(!rp.local_checkpoints.is_empty(), |col| {
            col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ob.text_secondary())
                            .child(format!(
                                "{} ({})",
                                tr_str(
                                    lang,
                                    "本地 Git 检查点 (预览自动备份)",
                                    "Local Git Checkpoints (Auto-Saved on Preview)"
                                ),
                                rp.local_checkpoints.len()
                            )),
                    )
                    .children(rp.local_checkpoints.iter().take(8).enumerate().map(
                        |(idx, cp)| {
                            let hub_git = hub.clone();
                            let aid_git = item.app_id.clone();
                            let slug_git = item.slug.clone();
                            let cid = cp.commit_id.clone();
                            div()
                                .px(px(9.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .bg(ob.bg_control())
                                .border_1()
                                .border_color(ob.border_hairline())
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(180.0))
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(badge_pill(
                                            cp.short_id.clone(),
                                            ob.text_secondary(),
                                            ob.bg_control_active(),
                                            ob.border_hairline(),
                                        ))
                                        .children(cp.tags.iter().map(|t| {
                                            badge_pill(
                                                t.clone(),
                                                succ,
                                                Rgba { a: 0.14, ..succ },
                                                Rgba { a: 0.28, ..succ },
                                            )
                                        }))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(ob.text_primary())
                                                .child(cp.message.clone()),
                                        ),
                                )
                                .when(idx > 0, |row| {
                                    row.child(
                                        openbot_secondary_btn(
                                            SharedString::from(format!(
                                                "miniapp-git-revert-{}",
                                                cp.short_id
                                            )),
                                            tr_str(lang, "回退本地", "Restore Local"),
                                            pal,
                                        )
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .text_size(px(10.5))
                                        .when(is_busy, |el| el.opacity(0.5))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            if is_busy {
                                                return;
                                            }
                                            let aid = aid_git.clone();
                                            let sl = slug_git.clone();
                                            let c = cid.clone();
                                            hub_git.update(cx, |h, hcx| {
                                                h.miniapp_publish_modal.repo_panel.busy_action =
                                                    Some("git-revert".to_string());
                                                hcx.emit(
                                                    ContentHubEvent::MiniAppStudioRevertLocalCheckpoint {
                                                        app_id: aid,
                                                        slug: sl,
                                                        commit_id: c,
                                                    },
                                                );
                                                hcx.notify();
                                            });
                                        }),
                                    )
                                })
                        },
                    )),
            )
        })
        .into_any_element()
}

fn render_diff_viewer_card(
    diff: &MiniAppDiffResponse,
    pal: TdesktopThemePalette,
    lang: &str,
) -> Div {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let danger = ob.danger();
    let has_perm_changes = diff.requires_permission_approval
        || !diff.added_capabilities.is_empty()
        || !diff.removed_capabilities.is_empty()
        || !diff.added_hosts.is_empty();

    div()
        .p(px(11.0))
        .rounded(px(9.0))
        .bg(ob.bg_control())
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
                            "{} ({} {})",
                            tr_str(lang, "文件与权限 Diff", "File & Permission Diff"),
                            diff.files.len(),
                            tr_str(lang, "个变更文件", "files changed")
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(badge_pill(
                            format!("+{}", diff.total_added),
                            succ,
                            Rgba { a: 0.14, ..succ },
                            Rgba { a: 0.28, ..succ },
                        ))
                        .child(badge_pill(
                            format!("-{}", diff.total_removed),
                            danger,
                            Rgba { a: 0.14, ..danger },
                            Rgba { a: 0.28, ..danger },
                        )),
                ),
        )
        // Permission Diff Banner
        .when(has_perm_changes, |col| {
            col.child(
                div()
                    .p(px(9.0))
                    .rounded(px(8.0))
                    .bg(Rgba { a: 0.12, ..warn })
                    .border_1()
                    .border_color(Rgba { a: 0.30, ..warn })
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(warn)
                            .child(if diff.requires_permission_approval {
                                tr_str(
                                    lang,
                                    "⚠ 权限变更提醒：用户升级此版本时将弹出权限确认弹窗",
                                    "⚠ Permission Diff: Users will see an upgrade permission gate",
                                )
                            } else {
                                tr_str(lang, "权限变更摘要", "Permission Diff Summary")
                            }),
                    )
                    .when(!diff.added_capabilities.is_empty(), |inner| {
                        inner.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "+ {}: {}",
                                    tr_str(lang, "新增能力", "Added capabilities"),
                                    diff.added_capabilities.join(", ")
                                )),
                        )
                    })
                    .when(!diff.removed_capabilities.is_empty(), |inner| {
                        inner.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_secondary())
                                .child(format!(
                                    "- {}: {}",
                                    tr_str(lang, "移除能力", "Removed capabilities"),
                                    diff.removed_capabilities.join(", ")
                                )),
                        )
                    })
                    .when(!diff.added_hosts.is_empty(), |inner| {
                        inner.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(ob.text_primary())
                                .child(format!(
                                    "+ {}: {}",
                                    tr_str(lang, "新增联网白名单", "Added network hosts"),
                                    diff.added_hosts.join(", ")
                                )),
                        )
                    }),
            )
        })
        // Per-file diffs
        .children(diff.files.iter().take(12).map(|f| {
            let (kind_lbl, kind_col) = match f.kind {
                MiniAppFileChangeKind::Added => ("A", succ),
                MiniAppFileChangeKind::Modified => ("M", warn),
                MiniAppFileChangeKind::Removed => ("D", danger),
            };
            let diff_lines: Vec<String> = f
                .unified_diff
                .as_deref()
                .map(|raw| {
                    raw.lines()
                        .take(MAX_DIFF_PREVIEW_LINES_PER_FILE)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            div()
                .p(px(8.0))
                .rounded(px(7.0))
                .bg(ob.bg_surface())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(badge_pill(
                                    kind_lbl,
                                    kind_col,
                                    Rgba { a: 0.14, ..kind_col },
                                    Rgba { a: 0.28, ..kind_col },
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(ob.text_primary())
                                        .child(f.path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(ob.text_muted())
                                .child(if f.is_binary {
                                    tr_str(lang, "二进制文件", "binary").to_string()
                                } else {
                                    format!("+{} / -{}", f.lines_added, f.lines_removed)
                                }),
                        ),
                )
                .when(!diff_lines.is_empty(), |card| {
                    card.child(
                        div()
                            .p(px(6.0))
                            .rounded(px(6.0))
                            .bg(ob.bg_canvas())
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .children(diff_lines.into_iter().map(|line| {
                                let col = match classify_unified_diff_line(&line) {
                                    DiffLineKind::Added => succ,
                                    DiffLineKind::Removed => danger,
                                    DiffLineKind::Hunk => warn,
                                    DiffLineKind::Context => ob.text_muted(),
                                };
                                div()
                                    .text_size(px(10.5))
                                    .text_color(col)
                                    .child(line)
                            })),
                    )
                })
        }))
}

fn render_release_bump_subtab(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    item: &MyAppSubmissionItemDto,
    stable_ver: Option<&str>,
    head_rev: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let rp = &modal.repo_panel;
    let base_ver = stable_ver.unwrap_or(item.version.as_str());
    let next_patch = preview_next_semver(base_ver, ProtoBumpKind::Patch);
    let next_minor = preview_next_semver(base_ver, ProtoBumpKind::Minor);
    let next_major = preview_next_semver(base_ver, ProtoBumpKind::Major);
    let is_busy = rp.busy_action.is_some();
    let target_channel = rp.target_channel;

    let hub_ch_stable = hub.clone();
    let hub_ch_beta = hub.clone();
    let hub_use_suggested = hub.clone();
    let hub_prepare = hub.clone();
    let suggested_notes = rp
        .active_diff
        .as_ref()
        .map(|d| d.suggested_release_notes.clone())
        .filter(|s| !s.trim().is_empty());

    let bump_specs: [(ProtoBumpKind, &'static str, String); 3] = [
        (ProtoBumpKind::Patch, "Patch", next_patch),
        (ProtoBumpKind::Minor, "Minor", next_minor),
        (ProtoBumpKind::Major, "Major", next_major),
    ];

    let aid_prep = item.app_id.clone();
    let slug_prep = item.slug.clone();
    let ver_prep = Some(base_ver.to_string());
    let rev_prep = head_rev.map(str::to_string);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(ob.text_secondary())
                .child(format!(
                    "{}: v{}  ·  {}",
                    tr_str(lang, "当前基准版本", "Current Base Version"),
                    base_ver,
                    tr_str(
                        lang,
                        "选择目标通道与 SemVer 升版幅度，系统会自动更新 manifest.json 并写入更新日志",
                        "Pick target channel & SemVer bump to auto-update manifest.json and releaseNotes"
                    )
                )),
        )
        // Channel selector (Stable vs Beta)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ob.text_secondary())
                        .child(tr_str(lang, "发布目标通道：", "Release Channel:")),
                )
                .child(
                    filter_pill(
                        "miniapp-repo-ch-stable",
                        tr_str(lang, "Stable · 正式通道", "Stable"),
                        target_channel == MiniAppReleaseChannel::Stable,
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_ch_stable.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.repo_panel.target_channel =
                                MiniAppReleaseChannel::Stable;
                            h.miniapp_publish_modal.pending_publish_channel =
                                MiniAppReleaseChannel::Stable;
                            hcx.notify();
                        });
                    }),
                )
                .child(
                    filter_pill(
                        "miniapp-repo-ch-beta",
                        tr_str(lang, "Beta · 公测通道（不影响线上稳定版）", "Beta (Non-Breaking)"),
                        target_channel == MiniAppReleaseChannel::Beta,
                        pal,
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        hub_ch_beta.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.repo_panel.target_channel =
                                MiniAppReleaseChannel::Beta;
                            h.miniapp_publish_modal.pending_publish_channel =
                                MiniAppReleaseChannel::Beta;
                            hcx.notify();
                        });
                    }),
                ),
        )
        // Release notes field + suggested draft filler
        .child(render_studio_field(
            "miniapp-repo-release-notes",
            tr_str(
                lang,
                "版本更新日志 (releaseNotes，留空将根据 Diff 自动起草)",
                "Release Notes (leave blank to auto-draft from Diff)",
            ),
            tr_str(
                lang,
                "例如：优化 UI 响应速度，修复离线缓存同步问题",
                "e.g. Improved UI responsiveness and fixed offline storage sync",
            ),
            MiniAppPublishField::RepoReleaseNotes,
            true,
            modal,
            hub.clone(),
            pal,
        ))
        .when_some(suggested_notes, |col, notes| {
            col.child(
                div().flex().justify_end().child(
                    openbot_secondary_btn(
                        "miniapp-repo-apply-suggested-notes",
                        tr_str(lang, "填入 Diff 自动起草日志", "Use Diff Suggested Notes"),
                        pal,
                    )
                    .px(px(9.0))
                    .py(px(3.5))
                    .text_size(px(11.0))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let n = notes.clone();
                        hub_use_suggested.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.repo_panel.release_notes.set_text(n);
                            hcx.notify();
                        });
                    }),
                ),
            )
        })
        // 1-Click Patch / Minor / Major Bump buttons
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .children(bump_specs.iter().map(|(kind, label, next_v)| {
                    let bump_kind = *kind;
                    let hub_b = hub.clone();
                    let aid_b = item.app_id.clone();
                    let slug_b = item.slug.clone();
                    let exp_b = head_rev.map(str::to_string);
                    let ch_b = target_channel;
                    openbot_secondary_btn(
                        SharedString::from(format!("miniapp-repo-bump-{}", bump_kind.as_str())),
                        format!("{label} → v{next_v}"),
                        pal,
                    )
                    .px(px(11.0))
                    .py(px(5.0))
                    .text_size(px(11.5))
                    .when(is_busy, |el| el.opacity(0.5))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if is_busy {
                            return;
                        }
                        let aid = aid_b.clone();
                        let sl = slug_b.clone();
                        let exp = exp_b.clone();
                        hub_b.update(cx, |h, hcx| {
                            let notes_txt = h
                                .miniapp_publish_modal
                                .repo_panel
                                .release_notes
                                .text
                                .trim()
                                .to_string();
                            let notes_opt = (!notes_txt.is_empty()).then_some(notes_txt);
                            h.miniapp_publish_modal.repo_panel.busy_action =
                                Some(format!("bump-{}", bump_kind.as_str()));
                            h.miniapp_publish_modal.repo_panel.error_message = None;
                            hcx.emit(ContentHubEvent::MiniAppStudioBumpVersion {
                                app_id: aid,
                                slug: sl,
                                bump: bump_kind,
                                release_notes: notes_opt,
                                channel: ch_b,
                                expected_parent_rev_id: exp,
                            });
                            hcx.notify();
                        });
                    })
                }))
                .child(
                    openbot_primary_cta_btn(
                        "miniapp-repo-prepare-release-btn",
                        if target_channel == MiniAppReleaseChannel::Beta {
                            tr_str(lang, "打包预检并发布到 Beta", "Pack, Review & Publish to Beta")
                        } else {
                            tr_str(
                                lang,
                                "打包预检并发布到 Stable",
                                "Pack, Review & Publish to Stable",
                            )
                        },
                        pal,
                    )
                    .px(px(12.0))
                    .py(px(5.0))
                    .text_size(px(11.5))
                    .when(is_busy, |el| el.opacity(0.5))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        if is_busy {
                            return;
                        }
                        let aid = aid_prep.clone();
                        let sl = slug_prep.clone();
                        let fv = ver_prep.clone();
                        let sr = rev_prep.clone();
                        hub_prepare.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.pending_publish_channel = target_channel;
                            h.miniapp_publish_modal.pending_source_rev_id = sr.clone();
                            h.miniapp_publish_modal.repo_panel.busy_action =
                                Some("prepare-release".to_string());
                            hcx.emit(ContentHubEvent::MiniAppStudioPrepareRepoRelease {
                                app_id: aid,
                                slug: sl,
                                fallback_version: fv,
                                channel: target_channel,
                                source_rev_id: sr,
                            });
                            hcx.notify();
                        });
                    }),
                ),
        )
        .into_any_element()
}

fn render_channels_rollback_subtab(
    hub: Entity<ContentHubWorkspace>,
    rp: &MiniAppRepoPanelState,
    item: &MyAppSubmissionItemDto,
    stable_ver: Option<&str>,
    beta_ver: Option<&str>,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let warn = ob.warning();
    let is_busy = rp.busy_action.is_some();
    let versions = rp.all_published_versions(item);

    let can_promote_beta = beta_ver.is_some() && beta_ver != stable_ver;
    let hub_promote = hub.clone();
    let aid_promote = item.app_id.clone();
    let beta_promote = beta_ver.map(str::to_string);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.0))
        // Channel Summary Strip
        .child(
            div()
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
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(badge_pill(
                            format!("stable: v{}", stable_ver.unwrap_or("—")),
                            succ,
                            Rgba { a: 0.14, ..succ },
                            Rgba { a: 0.30, ..succ },
                        ))
                        .child(badge_pill(
                            format!("beta: v{}", beta_ver.unwrap_or("—")),
                            warn,
                            Rgba { a: 0.14, ..warn },
                            Rgba { a: 0.30, ..warn },
                        )),
                )
                .when(can_promote_beta, |row| {
                    let target_beta = beta_promote.clone().unwrap_or_default();
                    let label = if lang.starts_with("zh") {
                        format!("一键将 Beta (v{target_beta}) 提升为 Stable")
                    } else {
                        format!("Promote Beta (v{target_beta}) → Stable")
                    };
                    row.child(
                        openbot_primary_cta_btn("miniapp-repo-promote-beta-btn", label, pal)
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.0))
                            .when(is_busy, |el| el.opacity(0.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if is_busy {
                                    return;
                                }
                                let aid = aid_promote.clone();
                                let ver = target_beta.clone();
                                hub_promote.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("promote-beta".to_string());
                                    hcx.emit(ContentHubEvent::MiniAppStudioUpdateChannel {
                                        app_id: aid,
                                        channel: MiniAppReleaseChannel::Stable,
                                        version: ver,
                                        reason: Some("Promote beta channel to stable".to_string()),
                                    });
                                    hcx.notify();
                                });
                            }),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(ob.text_muted())
                .child(tr_str(
                    lang,
                    "所有已过审的不可变历史版本均支持秒级切换 Stable 通道（零重新审核、即刻回滚）。",
                    "All immutable reviewed versions support instant zero-re-review Stable channel switching and rollback.",
                )),
        )
        // Published versions list
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(versions.into_iter().map(|ver| {
                    let is_stable = stable_ver == Some(ver.as_str());
                    let is_beta = beta_ver == Some(ver.as_str());
                    let hub_st = hub.clone();
                    let hub_bt = hub.clone();
                    let aid_st = item.app_id.clone();
                    let aid_bt = item.app_id.clone();
                    let v_st = ver.clone();
                    let v_bt = ver.clone();
                    div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(ob.bg_control())
                        .border_1()
                        .border_color(ob.border_hairline())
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
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(ob.text_primary())
                                        .child(format!("v{ver}")),
                                )
                                .when(is_stable, |r| {
                                    r.child(badge_pill(
                                        "STABLE",
                                        succ,
                                        Rgba { a: 0.14, ..succ },
                                        Rgba { a: 0.30, ..succ },
                                    ))
                                })
                                .when(is_beta, |r| {
                                    r.child(badge_pill(
                                        "BETA",
                                        warn,
                                        Rgba { a: 0.14, ..warn },
                                        Rgba { a: 0.30, ..warn },
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .when(!is_stable, |row| {
                                    row.child(
                                        openbot_secondary_btn(
                                            SharedString::from(format!(
                                                "miniapp-ch-set-stable-{ver}"
                                            )),
                                            tr_str(lang, "秒级切为 Stable", "Set Stable"),
                                            pal,
                                        )
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .text_size(px(11.0))
                                        .when(is_busy, |el| el.opacity(0.5))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            if is_busy {
                                                return;
                                            }
                                            let aid = aid_st.clone();
                                            let v = v_st.clone();
                                            hub_st.update(cx, |h, hcx| {
                                                h.miniapp_publish_modal.repo_panel.busy_action =
                                                    Some("channel-stable".to_string());
                                                hcx.emit(
                                                    ContentHubEvent::MiniAppStudioUpdateChannel {
                                                        app_id: aid,
                                                        channel: MiniAppReleaseChannel::Stable,
                                                        version: v,
                                                        reason: Some(
                                                            "Instant stable channel rollback/switch from Desktop Studio"
                                                                .to_string(),
                                                        ),
                                                    },
                                                );
                                                hcx.notify();
                                            });
                                        }),
                                    )
                                })
                                .when(!is_beta, |row| {
                                    row.child(
                                        openbot_secondary_btn(
                                            SharedString::from(format!(
                                                "miniapp-ch-set-beta-{ver}"
                                            )),
                                            tr_str(lang, "设为 Beta", "Set Beta"),
                                            pal,
                                        )
                                        .px(px(9.0))
                                        .py(px(3.5))
                                        .text_size(px(11.0))
                                        .when(is_busy, |el| el.opacity(0.5))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            if is_busy {
                                                return;
                                            }
                                            let aid = aid_bt.clone();
                                            let v = v_bt.clone();
                                            hub_bt.update(cx, |h, hcx| {
                                                h.miniapp_publish_modal.repo_panel.busy_action =
                                                    Some("channel-beta".to_string());
                                                hcx.emit(
                                                    ContentHubEvent::MiniAppStudioUpdateChannel {
                                                        app_id: aid,
                                                        channel: MiniAppReleaseChannel::Beta,
                                                        version: v,
                                                        reason: Some(
                                                            "Beta channel update from Desktop Studio"
                                                                .to_string(),
                                                        ),
                                                    },
                                                );
                                                hcx.notify();
                                            });
                                        }),
                                    )
                                }),
                        )
                })),
        )
        .into_any_element()
}

fn render_github_remix_key_subtab(
    hub: Entity<ContentHubWorkspace>,
    modal: &MiniAppPublishModalState,
    item: &MyAppSubmissionItemDto,
    pal: TdesktopThemePalette,
    lang: &str,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let succ = ob.success();
    let rp = &modal.repo_panel;
    let is_busy = rp.busy_action.is_some();

    let hub_remix = hub.clone();
    let hub_save = hub.clone();
    let hub_wf_only = hub.clone();
    let hub_wf_push = hub.clone();
    let hub_copy_wf = hub.clone();
    let hub_key_push = hub.clone();
    let hub_key_pull = hub.clone();

    let aid_save = item.app_id.clone();
    let aid_wf_only = item.app_id.clone();
    let slug_wf_only = item.slug.clone();
    let aid_wf_push = item.app_id.clone();
    let slug_wf_push = item.slug.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        // GitHub & Remix Settings
        .child(
            div()
                .p(px(11.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(9.0))
                .child(render_studio_field(
                    "miniapp-repo-github-url",
                    tr_str(lang, "GitHub 仓库地址 (repositoryUrl)", "GitHub Repository URL"),
                    "https://github.com/your-org/your-miniapp",
                    MiniAppPublishField::RepoGitHubUrl,
                    false,
                    modal,
                    hub.clone(),
                    pal,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            filter_pill(
                                "miniapp-repo-allow-remix-toggle",
                                if rp.allow_remix {
                                    tr_str(
                                        lang,
                                        "✓ 允许社区二创 / Remix（商店将展示 Fork 按钮）",
                                        "✓ Allow Community Remix / Fork",
                                    )
                                } else {
                                    tr_str(
                                        lang,
                                        "允许社区二创 / Remix（当前关闭）",
                                        "Allow Community Remix / Fork (Off)",
                                    )
                                },
                                rp.allow_remix,
                                pal,
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                hub_remix.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.allow_remix =
                                        !h.miniapp_publish_modal.repo_panel.allow_remix;
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-repo-save-github-btn",
                                tr_str(lang, "保存设置", "Save Settings"),
                                pal,
                            )
                            .px(px(10.0))
                            .py(px(4.5))
                            .text_size(px(11.5))
                            .when(is_busy, |el| el.opacity(0.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if is_busy {
                                    return;
                                }
                                let aid = aid_save.clone();
                                hub_save.update(cx, |h, hcx| {
                                    let raw_url = h
                                        .miniapp_publish_modal
                                        .repo_panel
                                        .github_url
                                        .text
                                        .trim()
                                        .to_string();
                                    let repo_url = (!raw_url.is_empty()).then_some(raw_url);
                                    let allow_remix =
                                        h.miniapp_publish_modal.repo_panel.allow_remix;
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("save-github".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioSaveGitHubSettings {
                                        app_id: aid,
                                        repository_url: repo_url,
                                        allow_remix,
                                    });
                                    hcx.notify();
                                });
                            }),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            openbot_primary_cta_btn(
                                "miniapp-repo-gen-push-github-btn",
                                tr_str(
                                    lang,
                                    "一键生成 Actions CI 并推送到 GitHub",
                                    "Generate Actions Workflow & Push to GitHub",
                                ),
                                pal,
                            )
                            .px(px(11.0))
                            .py(px(5.0))
                            .text_size(px(11.5))
                            .when(is_busy, |el| el.opacity(0.5))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if is_busy {
                                    return;
                                }
                                let aid = aid_wf_push.clone();
                                let sl = slug_wf_push.clone();
                                hub_wf_push.update(cx, |h, hcx| {
                                    let raw_url = h
                                        .miniapp_publish_modal
                                        .repo_panel
                                        .github_url
                                        .text
                                        .trim()
                                        .to_string();
                                    let repo_url = (!raw_url.is_empty()).then_some(raw_url);
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("github-push".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioSetupGitHubWorkflow {
                                        app_id: aid,
                                        slug: sl,
                                        repository_url: repo_url,
                                        push: true,
                                    });
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-repo-gen-workflow-only-btn",
                                tr_str(
                                    lang,
                                    "仅生成 .github/workflows/fabushi-publish.yml",
                                    "Generate Workflow YAML Only",
                                ),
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
                                let aid = aid_wf_only.clone();
                                let sl = slug_wf_only.clone();
                                hub_wf_only.update(cx, |h, hcx| {
                                    let raw_url = h
                                        .miniapp_publish_modal
                                        .repo_panel
                                        .github_url
                                        .text
                                        .trim()
                                        .to_string();
                                    let repo_url = (!raw_url.is_empty()).then_some(raw_url);
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("github-workflow".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioSetupGitHubWorkflow {
                                        app_id: aid,
                                        slug: sl,
                                        repository_url: repo_url,
                                        push: false,
                                    });
                                    hcx.notify();
                                });
                            }),
                        ),
                )
                .when_some(rp.generated_workflow_preview.clone(), |col, yaml| {
                    let yaml_copy = yaml.clone();
                    col.child(
                        div()
                            .p(px(8.0))
                            .rounded(px(7.0))
                            .bg(ob.bg_surface())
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
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ob.text_primary())
                                            .child(".github/workflows/fabushi-publish.yml"),
                                    )
                                    .child(
                                        openbot_secondary_btn(
                                            "miniapp-repo-copy-workflow-btn",
                                            tr_str(lang, "复制 YAML", "Copy YAML"),
                                            pal,
                                        )
                                        .px(px(8.0))
                                        .py(px(2.5))
                                        .text_size(px(10.5))
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            let y = yaml_copy.clone();
                                            hub_copy_wf.update(cx, |_h, hcx| {
                                                hcx.emit(ContentHubEvent::MiniAppStudioCopyText {
                                                    text: y,
                                                    label: "fabushi-publish.yml".to_string(),
                                                });
                                            });
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(ob.text_secondary())
                                    .child(yaml),
                            ),
                    )
                }),
        )
        // E2EE Developer Ed25519 Signing Key Sync Card
        .child(
            div()
                .p(px(11.0))
                .rounded(px(9.0))
                .bg(ob.bg_control())
                .border_1()
                .border_color(ob.border_hairline())
                .flex()
                .flex_col()
                .gap(px(7.0))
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
                                .child(tr_str(
                                    lang,
                                    "开发者 Ed25519 签名密钥 · 端到端加密同步 (E2EE UserVault)",
                                    "Developer Ed25519 Signing Key · E2EE UserVault Sync",
                                )),
                        )
                        .when_some(rp.dev_key_id.as_ref(), |row, kid| {
                            row.child(badge_pill(
                                kid.clone(),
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
                        .child(tr_str(
                            lang,
                            "换机更新已发布小程序时需保持相同发布者签名密钥。密钥严格在本地经 UserVault 端到端加密后备份，服务器永不可见明文。",
                            "Updating published MiniApps across machines requires the same publisher Ed25519 key. Synced strictly as client-side E2EE UserVault ciphertext — zero server plaintext.",
                        )),
                )
                .when_some(rp.dev_key_sync_notice.clone(), |col, note| {
                    col.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(succ)
                            .child(note),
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
                                "miniapp-repo-key-sync-push-btn",
                                tr_str(
                                    lang,
                                    "端到端备份密钥到云端保险库",
                                    "Backup Key to E2EE Vault",
                                ),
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
                                hub_key_push.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("key-push".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioSyncDeveloperKey {
                                        direction: "push".to_string(),
                                    });
                                    hcx.notify();
                                });
                            }),
                        )
                        .child(
                            openbot_secondary_btn(
                                "miniapp-repo-key-sync-pull-btn",
                                tr_str(
                                    lang,
                                    "从云端保险库恢复密钥",
                                    "Restore Key from E2EE Vault",
                                ),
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
                                hub_key_pull.update(cx, |h, hcx| {
                                    h.miniapp_publish_modal.repo_panel.busy_action =
                                        Some("key-pull".to_string());
                                    h.miniapp_publish_modal.repo_panel.error_message = None;
                                    hcx.emit(ContentHubEvent::MiniAppStudioSyncDeveloperKey {
                                        direction: "pull".to_string(),
                                    });
                                    hcx.notify();
                                });
                            }),
                        ),
                ),
        )
        .into_any_element()
}
