#![forbid(unsafe_code)]

//! `AppShell` orchestration for the Fabushi Store Publishing & Official AI Review Studio modal
//! (`MiniAppPublishModal`), connecting Desktop UI directly to the single Layer-1
//! `SubmissionService`, `DesktopFappHost`, `DesktopMiniAppStudioBridge`, and authenticated
//! `TelegramClient` `/api/v1/fabushi/apps/*` routes.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::apps::{
    AppDistributionKind as HarnessDistributionKind, AppSourceTrack, DeveloperSigningKeyStore,
    DeveloperSigningKeyVaultRecord, FappVerificationPolicy, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, OFFICIAL_REVIEW_RUBRIC_VERSION, ReviewDecision,
    ReviewProgressEvent, SubmissionDraft, SubmissionStatus, configure_and_push_github_remote,
    create_git_checkpoint, default_miniapp_studio_root, export_developer_key_for_vault,
    generate_github_publish_workflow, import_developer_key_from_vault, init_miniapp_git_repo,
    inspect_website_url, list_git_checkpoints, pack_miniapp_project_for_preview,
    pack_miniapp_project_for_store, revert_git_to_checkpoint, sha256_hex,
    validate_github_https_repo_url,
};
use gpui::{
    AnyElement, AsyncApp, ClipboardItem, Context, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Styled, WeakEntity, div, px,
};
use gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
use gpui_telegram_agent::hermes::{
    HermesAppReviewAiDriver, MiniAppStudioHostBridge, ReviewQuotaProviderInfo,
    approved_payload_to_submit_request, inspect_review_provider_info, review_consent_session_id,
};
use gpui_telegram_client::net::FappCatalogQuery;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind as ProtoDistributionKind, AppPlatform,
};
use gpui_telegram_proto::miniapp_repo_contracts::{
    DeveloperKeyVaultPayloadDto, MiniAppBumpVersionRequest, MiniAppChannelUpdateRequest,
    MiniAppForkRequest, MiniAppGitHubLinkRequest, MiniAppReleaseChannel, MiniAppRevertRequest,
    SemVerBumpKind,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    ReportAppRequest, SubmitStoreAppResponse,
};

use crate::i18n::tr_str;
use crate::views::app_shell::desktop_miniapp_studio_bridge::{
    pull_app_to_local_workspace_with_client, record_preview_git_checkpoint,
    tag_published_git_release,
};
use crate::views::app_shell::modal_container::{macos_modal_backdrop_rgba, macos_modal_card};
use crate::views::content_hub::{
    ContentHubSection, MiniAppStudioTab, build_bot_iterate_prompt, build_bot_remix_prompt,
    default_bot_cocreate_prompt, derive_fork_slug, render_miniapp_publish_modal_body,
    scan_local_miniapp_studio_projects,
};
use crate::views::nav_rail::NavDestination;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

fn resolve_user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/") {
        if let Some(home) = resolve_user_home_dir() {
            return home.join(rest);
        }
    } else if trimmed == "~" {
        if let Some(home) = resolve_user_home_dir() {
            return home;
        }
    }
    PathBuf::from(trimmed)
}

/// Reads a `.fapp` archive strictly from a regular non-symlink file bounded to
/// `MAX_FAPP_COMPRESSED_BYTES` to prevent symlink traversal and OOM DoS.
pub(crate) fn read_bounded_fapp_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("无法检查 .fapp 文件 '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "拒绝读取非普通文件或符号链接 .fapp 路径 '{}'",
            path.display()
        ));
    }
    if meta.len() > MAX_FAPP_COMPRESSED_BYTES as u64 {
        return Err(format!(
            ".fapp 文件 '{}' 超出最大允许体积 ({} > {} bytes)",
            path.display(),
            meta.len(),
            MAX_FAPP_COMPRESSED_BYTES
        ));
    }
    fs::read(path).map_err(|e| format!("读取 .fapp 文件 '{}' 失败: {e}", path.display()))
}

/// Stages a packed `.fapp` archive inside `<studio_root>/.staged/<slug>-<sha12>.fapp` so it
/// NEVER pollutes the user's project directory or gets recursively bundled on re-pack.
pub(crate) fn write_staged_fapp_artifact_in(
    studio_root: &Path,
    slug: &str,
    fapp_bytes: &[u8],
) -> Result<PathBuf, String> {
    let staged_dir = studio_root.join(".staged");
    fs::create_dir_all(&staged_dir).map_err(|e| {
        format!(
            "创建 .staged 目录 '{}' 失败: {e}",
            staged_dir.display()
        )
    })?;
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(48)
        .collect();
    let slug_part = if safe_slug.is_empty() {
        "miniapp"
    } else {
        safe_slug.as_str()
    };
    let digest = sha256_hex(fapp_bytes);
    let staged_path = staged_dir.join(format!("{slug_part}-{}.fapp", &digest[..12]));
    fs::write(&staged_path, fapp_bytes)
        .map_err(|e| format!("写入打包文件 '{}' 失败: {e}", staged_path.display()))?;
    Ok(staged_path)
}

pub(crate) fn write_staged_fapp_artifact(slug: &str, fapp_bytes: &[u8]) -> Result<PathBuf, String> {
    let studio_root = default_miniapp_studio_root()
        .map_err(|e| format!("无法解析 ~/.fabushi/miniapp-studio 目录: {e}"))?;
    write_staged_fapp_artifact_in(&studio_root, slug, fapp_bytes)
}

impl AppShell {
    /// Returns `true` when the MiniApp Publishing & Official AI Review Studio modal is open.
    pub fn is_miniapp_publish_modal_active(&self, cx: &gpui::App) -> bool {
        self.content_hub.read(cx).is_miniapp_publish_modal_open()
    }

    /// Returns `true` when the MiniApp Publishing Studio modal is open with a focused input field.
    pub fn is_miniapp_publish_modal_input_active(&self, cx: &gpui::App) -> bool {
        self.content_hub
            .read(cx)
            .miniapp_publish_modal
            .has_focused_field()
    }

    /// Resolves the active user's local LLM provider readiness for Official Local AI Review.
    pub fn resolve_miniapp_review_provider_info(&mut self) -> ReviewQuotaProviderInfo {
        if let Some(ref bridge) = self.bot_browser.miniapp_studio_bridge {
            bridge.set_current_user_id(self.session_sync.user_id);
            return MiniAppStudioHostBridge::review_provider_info(bridge.as_ref());
        }
        if let Some(ref host) = self.bot_browser.local_fabushi {
            let uid_str = self.session_sync.user_id.map(|u| u.to_string());
            let router = host.core_engine().resolve_providers(uid_str.as_deref());
            return inspect_review_provider_info(&router);
        }
        ReviewQuotaProviderInfo {
            provider_name: String::new(),
            model_id: String::new(),
            ready: false,
            message: Some(
                "No configured local LLM provider detected yet. Configure an AI provider in Settings -> AI Providers before starting Official Local AI Review."
                    .to_string(),
            ),
        }
    }

    /// Opens the 3-tab Fabushi Store Publishing & Official AI Review Studio modal.
    pub fn open_miniapp_publish_modal(
        &mut self,
        initial_tab: MiniAppStudioTab,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.is_passcode_locked {
            return;
        }
        if self.is_publish_review_modal_active(cx) {
            self.close_publish_review_modal(cx);
        }
        self.dismiss_transient_popovers_for_hub(cx);
        let projects = scan_local_miniapp_studio_projects();
        let provider_info = self.resolve_miniapp_review_provider_info();
        let local_drafts = self
            .ensure_miniapp_submission_service()
            .store()
            .list(None)
            .unwrap_or_default();

        self.content_hub.update(cx, |h, hcx| {
            h.blur_input();
            h.miniapp_publish_modal.studio_projects = projects;
            h.miniapp_publish_modal.provider_info = Some(provider_info);
            h.miniapp_publish_modal.local_drafts = local_drafts;
            h.miniapp_publish_modal.open(initial_tab);
            hcx.notify();
        });
        if initial_tab == MiniAppStudioTab::MySubmissions || self.bot_browser.miniapp_studio_submissions_dirty {
            self.miniapp_studio_refresh_submissions(cx);
        }
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        cx.notify();
    }

    /// Opens the MiniApp Publishing Studio pre-filled for an explicit Bot `ConsentRequested` event.
    pub fn open_miniapp_publish_modal_for_bot_consent(
        &mut self,
        draft: SubmissionDraft,
        provider: ReviewQuotaProviderInfo,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.is_passcode_locked {
            return;
        }
        if self.is_publish_review_modal_active(cx) {
            self.close_publish_review_modal(cx);
        }
        self.dismiss_transient_popovers_for_hub(cx);
        let projects = scan_local_miniapp_studio_projects();
        let local_drafts = self
            .ensure_miniapp_submission_service()
            .store()
            .list(None)
            .unwrap_or_default();
        self.content_hub.update(cx, |h, hcx| {
            h.blur_input();
            h.miniapp_publish_modal.studio_projects = projects;
            h.miniapp_publish_modal.local_drafts = local_drafts;
            h.miniapp_publish_modal.open_for_bot_consent(draft, provider);
            hcx.notify();
        });
        cx.notify();
    }

    /// Closes the MiniApp Publishing Studio modal, gracefully declining any unresolved Bot consent.
    pub fn close_miniapp_publish_modal(&mut self, cx: &mut Context<Self>) {
        if self.bot_browser.miniapp_studio_pending_consent.is_some() {
            let _ = self.resolve_pending_miniapp_review_consent(false, cx);
        }
        let was_open = self.content_hub.update(cx, |h, hcx| {
            let open = h.miniapp_publish_modal.is_open;
            if open {
                h.miniapp_publish_modal.close();
                hcx.notify();
            }
            open
        });
        if was_open {
            if self.overlays.computer_overlay.is_none() {
                self.clear_all_ime_preedits(cx);
            }
            if self.active_panel == ActiveWorkspacePanel::Browser {
                let occluded = self.has_browser_visual_occlusion_overlay(cx);
                if let Some(ref bw) = self.browser_workspace {
                    if bw.read(cx).is_externally_occluded() != occluded {
                        bw.update(cx, |w, wcx| w.set_occluded(occluded, wcx));
                    }
                }
            }
            cx.notify();
        }
    }

    /// Renders the centered `MiniAppPublishModal` overlay using `macos_modal_card`.
    pub fn render_miniapp_publish_modal_overlay(&self, cx: &mut Context<Self>) -> AnyElement {
        let pal = self.theme_state.palette;
        let modal_w = pal.scaled_px(760.0).min(860.0);
        let modal_h = pal.scaled_px(730.0).min(820.0);
        div()
            .id("miniapp-publish-studio-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(16.0))
            .occlude()
            .bg(macos_modal_backdrop_rgba(pal))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close_miniapp_publish_modal(cx)),
            )
            .child(
                macos_modal_card("miniapp-publish-studio-modal-box", pal)
                    .w(px(modal_w))
                    .h(px(modal_h))
                    .max_w_full()
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(render_miniapp_publish_modal_body(
                        self.content_hub.clone(),
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// Streams a live [`ReviewProgressEvent`] from `DesktopMiniAppStudioBridge` into the modal
    /// and refreshes the draft's 6-dimension scorecard upon verdict/attestation completion.
    pub fn apply_miniapp_review_progress_to_modal(
        &mut self,
        draft_id: &str,
        event: ReviewProgressEvent,
        cx: &mut Context<Self>,
    ) {
        let should_reload_draft = matches!(
            event,
            ReviewProgressEvent::VerdictEnforced { .. }
                | ReviewProgressEvent::AttestationSigned { .. }
                | ReviewProgressEvent::ReviewFailed { .. }
        );
        let finished = matches!(
            event,
            ReviewProgressEvent::AttestationSigned { .. }
                | ReviewProgressEvent::ReviewFailed { .. }
        );
        let updated_draft = if should_reload_draft {
            self.ensure_miniapp_submission_service()
                .store()
                .get(draft_id)
                .ok()
                .flatten()
        } else {
            None
        };
        let failure_note = match &event {
            ReviewProgressEvent::ReviewFailed { reason } => Some(reason.clone()),
            _ => None,
        };
        let local_drafts = if should_reload_draft {
            self.ensure_miniapp_submission_service()
                .store()
                .list(None)
                .ok()
        } else {
            None
        };

        self.content_hub.update(cx, |h, hcx| {
            let m = &mut h.miniapp_publish_modal;
            let matches_active = m
                .active_draft
                .as_ref()
                .is_some_and(|d| d.draft_id == draft_id)
                || m.pending_bot_consent_draft_id.as_deref() == Some(draft_id);
            if matches_active {
                if m.review_progress_log.len() >= 32 {
                    m.review_progress_log.remove(0);
                }
                m.review_progress_log.push(event);
                if let Some(d) = updated_draft {
                    m.active_draft = Some(d);
                }
                if finished {
                    m.is_reviewing = false;
                    m.pending_bot_consent_draft_id = None;
                }
                if let Some(err) = failure_note {
                    m.error_message = Some(err);
                }
            }
            if let Some(drafts) = local_drafts {
                m.local_drafts = drafts;
            }
            hcx.notify();
        });
    }

    /// Reflects a successful `SubmitStoreAppResponse` in the modal (showing celebratory deep-link card).
    pub fn apply_miniapp_store_published_to_modal(
        &mut self,
        response: SubmitStoreAppResponse,
        cx: &mut Context<Self>,
    ) {
        let local_drafts = self
            .ensure_miniapp_submission_service()
            .store()
            .list(None)
            .unwrap_or_default();
        self.content_hub.update(cx, |h, hcx| {
            let m = &mut h.miniapp_publish_modal;
            m.is_reviewing = false;
            m.is_submitting_store = false;
            m.pending_bot_consent_draft_id = None;
            m.error_message = None;
            m.last_published = Some(response);
            m.local_drafts = local_drafts;
            hcx.notify();
        });
        if self.is_miniapp_publish_modal_active(cx) {
            self.miniapp_studio_refresh_submissions(cx);
        }
    }

    /// Tab 1: Runs SSRF-checked public HTTPS website inspection (`inspect_website_url`) asynchronously.
    pub fn miniapp_studio_inspect_website(&mut self, url: String, cx: &mut Context<Self>) {
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let task_res = tokio_handle
                .spawn(async move { inspect_website_url(&url).await.map_err(|e| e.to_string()) })
                .await;
            let outcome = match task_res {
                Ok(inner) => inner,
                Err(join_err) => Err(format!("Website inspection task failed: {join_err}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let provider_info = shell.resolve_miniapp_review_provider_info();
                shell.content_hub.update(cx, |h, hcx| {
                    let m = &mut h.miniapp_publish_modal;
                    m.provider_info = Some(provider_info);
                    match outcome {
                        Ok(report) => m.apply_website_inspection(report),
                        Err(err) => {
                            m.is_inspecting_site = false;
                            m.inspect_error = Some(err);
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 1: Prepares a Track A (`hostedUrl`) draft with user metadata edits and runs Stage-1 Preflight.
    pub fn miniapp_studio_prepare_website_draft(&mut self, cx: &mut Context<Self>) {
        let (mut report, overrides, icon_override, attr_override) = {
            let m = &self.content_hub.read(cx).miniapp_publish_modal;
            let Some(rep) = m.inspected_report.clone() else {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_preparing_draft = false;
                    h.miniapp_publish_modal.error_message = Some(
                        tr_str(
                            &h.language_id,
                            "请先输入网址并点击「自动识别网站」。",
                            "Inspect a website URL first before running preflight.",
                        )
                        .to_string(),
                    );
                    hcx.notify();
                });
                return;
            };
            (
                rep,
                m.build_website_overrides(),
                m.site_icon_url.text.trim().to_string(),
                m.site_attribution.text.trim().to_string(),
            )
        };
        if let Some(ref mut hw) = report.suggested_manifest.hosted_web {
            if !icon_override.is_empty() {
                hw.icon_url = Some(icon_override);
            }
            if !attr_override.is_empty() {
                hw.attribution_text = attr_override;
            }
        }
        let svc = self.ensure_miniapp_submission_service();
        let res = svc.prepare_website_draft(&report, Some(overrides));
        let provider_info = self.resolve_miniapp_review_provider_info();
        let local_drafts = svc.store().list(None).unwrap_or_default();
        self.content_hub.update(cx, |h, hcx| {
            let m = &mut h.miniapp_publish_modal;
            m.is_preparing_draft = false;
            m.provider_info = Some(provider_info);
            m.local_drafts = local_drafts;
            m.last_published = None;
            m.review_progress_log.clear();
            match res {
                Ok(draft) => {
                    m.review_progress_log.push(ReviewProgressEvent::Stage1Completed {
                        passed: draft.preflight_report.passed,
                        blocker_count: draft.preflight_report.blockers.len(),
                        warning_count: draft.preflight_report.warnings.len(),
                    });
                    m.active_draft = Some(draft);
                    m.error_message = None;
                }
                Err(err) => {
                    m.error_message = Some(err.to_string());
                }
            }
            hcx.notify();
        });
        cx.notify();
    }

    /// Tab 2: Rescans `~/.fabushi/miniapp-studio/*` for local Bot-created or SDK projects.
    pub fn miniapp_studio_scan_local_projects(&mut self, cx: &mut Context<Self>) {
        let projects = scan_local_miniapp_studio_projects();
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_publish_modal.studio_projects = projects;
            hcx.notify();
        });
    }

    /// Tab 2: Packs/installs a local project or `.fapp` into `DesktopFappHost` preview slot and
    /// opens it live in the right-sidebar MiniApp pane!
    pub fn miniapp_studio_preview_project(&mut self, path_raw: String, cx: &mut Context<Self>) {
        let target = expand_user_path(&path_raw);
        let host = self.ensure_fapp_host();
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn_blocking(move || -> Result<(String, String), String> {
                    let bytes = if target.is_dir() {
                        let (b, manifest) = pack_miniapp_project_for_preview(&target)
                            .map_err(|e| format!("打包预览失败: {e}"))?;
                        let _ = record_preview_git_checkpoint(
                            &target,
                            &manifest.slug,
                            &manifest.version,
                        );
                        b
                    } else if target.exists() {
                        read_bounded_fapp_bytes(&target)?
                    } else {
                        return Err(format!("路径不存在: {}", target.display()));
                    };
                    let outcome = host
                        .install_local_dev_preview_package(&bytes, false)
                        .map_err(|e| format!("安装本地预览失败: {e}"))?;
                    Ok((outcome.record.app_id, outcome.record.name))
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("本地预览任务失败: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_previewing = false;
                    match &outcome {
                        Ok((app_id, name)) => {
                            h.miniapp_publish_modal.preview_notice = Some(format!(
                                "已加载实时预览：{name} ({app_id})"
                            ));
                            h.miniapp_publish_modal.error_message = None;
                        }
                        Err(err) => {
                            h.miniapp_publish_modal.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if let Ok((app_id, name)) = outcome {
                    shell.sync_fapp_contributions(cx);
                    // Close modal so native WKWebView preview is immediately visible in right sidebar
                    // (draft & path state stay preserved for when the user re-opens Publish Studio).
                    shell.close_miniapp_publish_modal(cx);
                    let _ = shell.launch_installed_fapp_offline_with_reload(&app_id, true, cx);
                    shell.show_toast(
                        format!("已在右侧面板打开「{name}」本地预览，可随时回到应用商店继续提交审核"),
                        3_800,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 2: Packs (with persistent Ed25519 developer key) or loads a `.fapp` bundle and runs Stage-1 Preflight.
    pub fn miniapp_studio_prepare_fapp_draft(&mut self, path_raw: String, cx: &mut Context<Self>) {
        let target = expand_user_path(&path_raw);
        let svc = self.ensure_miniapp_submission_service();
        let uid = self
            .session_sync
            .user_id
            .filter(|&u| u > 0)
            .map(|u| u.to_string())
            .unwrap_or_else(|| "desktop-local".to_string());
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn_blocking(move || -> Result<SubmissionDraft, String> {
                    let (fapp_bytes, project_dir, fapp_path, source_track) = if target.is_dir() {
                        let key_store = DeveloperSigningKeyStore::open_default()
                            .map_err(|e| format!("无法初始化开发者签名密钥库: {e}"))?;
                        let dev_key = key_store
                            .load_or_create_signing_key(&uid)
                            .map_err(|e| format!("无法加载开发者 Ed25519 密钥: {e}"))?;
                        let (bytes, manifest) = pack_miniapp_project_for_store(
                            &target,
                            dev_key.signing_key(),
                            Some(&dev_key.key_id),
                        )
                        .map_err(|e| format!("打包签名 .fapp 失败: {e}"))?;
                        let out_file = write_staged_fapp_artifact(&manifest.slug, &bytes)?;
                        (bytes, Some(target), Some(out_file), AppSourceTrack::BotCoCreated)
                    } else if target.exists() {
                        let bytes = read_bounded_fapp_bytes(&target)?;
                        (bytes, None, Some(target), AppSourceTrack::SdkUploaded)
                    } else {
                        return Err(format!("路径不存在: {}", target.display()));
                    };
                    let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
                    svc.prepare_fapp_draft(
                        &fapp_bytes,
                        project_dir,
                        fapp_path,
                        source_track,
                        &policy,
                    )
                    .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("打包与安全预检任务失败: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let provider_info = shell.resolve_miniapp_review_provider_info();
                let local_drafts = shell
                    .ensure_miniapp_submission_service()
                    .store()
                    .list(None)
                    .unwrap_or_default();
                shell.content_hub.update(cx, |h, hcx| {
                    let m = &mut h.miniapp_publish_modal;
                    m.is_preparing_draft = false;
                    m.provider_info = Some(provider_info);
                    m.local_drafts = local_drafts;
                    m.last_published = None;
                    m.review_progress_log.clear();
                    match outcome {
                        Ok(draft) => {
                            m.review_progress_log.push(ReviewProgressEvent::Stage1Completed {
                                passed: draft.preflight_report.passed,
                                blocker_count: draft.preflight_report.blockers.len(),
                                warning_count: draft.preflight_report.warnings.len(),
                            });
                            m.active_draft = Some(draft);
                            m.error_message = None;
                        }
                        Err(err) => {
                            m.error_message = Some(err);
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Explicit Human Consent CTA handler (`确认使用本人 AI 额度启动官方审核并上架`):
    /// - If triggered by a Bot `ConsentRequested` event: records value-bound `ApproveOnce` and
    ///   resolves the oneshot so the Bot's `miniapp_request_official_review` runs & streams live!
    /// - If initiated directly in Store Studio UI: records value-bound `ApproveOnce`, runs isolated
    ///   Official Local AI Review via `SubmissionService::run_official_review_for_draft`, and upon
    ///   `Approve` automatically uploads to `/api/v1/fabushi/apps/submissions` & refreshes Store!
    pub fn miniapp_studio_confirm_official_review(
        &mut self,
        draft_id: String,
        cx: &mut Context<Self>,
    ) {
        // Path A: Pending Bot-triggered consent — unblock the awaiting Bot tool call!
        let matches_pending_bot = self
            .bot_browser
            .miniapp_studio_pending_consent
            .as_ref()
            .is_some_and(|p| p.draft_id == draft_id);
        if matches_pending_bot {
            match self.resolve_pending_miniapp_review_consent(true, cx) {
                Ok(true) => {
                    self.content_hub.update(cx, |h, hcx| {
                        let m = &mut h.miniapp_publish_modal;
                        m.is_reviewing = true;
                        m.pending_bot_consent_draft_id = None;
                        m.status_notice = Some(
                            tr_str(
                                &h.language_id,
                                "已确认使用本人 AI 额度，官方 AI 审核官正在独立审查…",
                                "Local AI quota confirmed — Official AI Reviewer is running…",
                            )
                            .to_string(),
                        );
                        hcx.notify();
                    });
                }
                Ok(false) => {
                    self.content_hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.is_reviewing = false;
                        h.miniapp_publish_modal.pending_bot_consent_draft_id = None;
                        h.miniapp_publish_modal.error_message = Some(
                            tr_str(
                                &h.language_id,
                                "审核确认请求已过期，请重新触发审核。",
                                "Consent request expired; please start review again.",
                            )
                            .to_string(),
                        );
                        hcx.notify();
                    });
                }
                Err(err) => {
                    self.content_hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.is_reviewing = false;
                        h.miniapp_publish_modal.error_message = Some(err);
                        hcx.notify();
                    });
                }
            }
            cx.notify();
            return;
        }

        // Path B: Direct Desktop Store Studio UI review & automatic publish!
        let svc = self.ensure_miniapp_submission_service();
        let draft = match svc.store().get(&draft_id) {
            Ok(Some(d)) => d,
            Ok(None) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_reviewing = false;
                    h.miniapp_publish_modal.error_message =
                        Some(format!("Submission draft `{draft_id}` not found."));
                    hcx.notify();
                });
                return;
            }
            Err(err) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_reviewing = false;
                    h.miniapp_publish_modal.error_message = Some(err.to_string());
                    hcx.notify();
                });
                return;
            }
        };

        // 1. Build real fail-closed isolated AppReviewAiDriver on user's configured LLM provider.
        let driver_res: Result<Arc<dyn fabushi_harness::apps::AppReviewAiDriver>, String> =
            if let Some(ref bridge) = self.bot_browser.miniapp_studio_bridge {
                bridge.set_current_user_id(self.session_sync.user_id);
                MiniAppStudioHostBridge::build_review_ai_driver(bridge.as_ref())
            } else if let Some(ref host) = self.bot_browser.local_fabushi {
                let uid_str = self.session_sync.user_id.map(|u| u.to_string());
                let router = host.core_engine().resolve_providers(uid_str.as_deref());
                let info = inspect_review_provider_info(&router);
                if !info.ready {
                    Err(info.message.unwrap_or_else(|| {
                        "No configured LLM provider available. Configure an AI provider in Settings first."
                            .to_string()
                    }))
                } else {
                    Ok(Arc::new(HermesAppReviewAiDriver::new(router)))
                }
            } else {
                Err(
                    "Local AI assistant is not initialized yet. Configure an AI provider in Settings first."
                        .to_string(),
                )
            };

        let driver = match driver_res {
            Ok(d) => d,
            Err(err) => {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.is_reviewing = false;
                    h.miniapp_publish_modal.error_message = Some(err);
                    hcx.notify();
                });
                return;
            }
        };

        // 2. Record strict single-use value-bound `ApproveOnce` consent for this exact click.
        let consent_session = review_consent_session_id(&draft.draft_id);
        if let Err(err) =
            svc.confirm_review_consent(&consent_session, &draft.draft_id, &draft.content_sha256)
        {
            self.content_hub.update(cx, |h, hcx| {
                h.miniapp_publish_modal.is_reviewing = false;
                h.miniapp_publish_modal.error_message = Some(err.to_string());
                hcx.notify();
            });
            return;
        }

        let (live_inspection, target_channel, source_rev_id) = {
            let m = &self.content_hub.read(cx).miniapp_publish_modal;
            (
                m.inspected_report.clone(),
                m.pending_publish_channel,
                m.pending_source_rev_id.clone(),
            )
        };
        let uid = self
            .session_sync
            .user_id
            .filter(|&u| u > 0)
            .map(|u| u.to_string())
            .unwrap_or_else(|| "desktop-local".to_string());
        let client = Arc::clone(&self.client);
        let bridge_opt = self.bot_browser.miniapp_studio_bridge.clone();
        let tokio_handle = self.client.runtime().handle().clone();

        self.content_hub.update(cx, |h, hcx| {
            let m = &mut h.miniapp_publish_modal;
            m.is_reviewing = true;
            m.is_submitting_store = false;
            m.error_message = None;
            m.last_published = None;
            m.review_progress_log.push(ReviewProgressEvent::AiReviewStarted {
                rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
                content_sha256: draft.content_sha256.clone(),
            });
            hcx.notify();
        });

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let draft_id_inner = draft.draft_id.clone();
            let draft_for_review = draft.clone();
            let svc_review = Arc::clone(&svc);
            let review_join = tokio_handle
                .spawn(async move {
                    let key_store = DeveloperSigningKeyStore::open_default()
                        .map_err(|e| format!("Developer signing key store unavailable: {e}"))?;
                    let dev_key = key_store
                        .load_or_create_signing_key(&uid)
                        .map_err(|e| format!("Developer Ed25519 signing key unavailable: {e}"))?;
                    let fapp_bytes: Option<Vec<u8>> =
                        if draft_for_review.distribution_kind == HarnessDistributionKind::FappBundle
                        {
                            let path = draft_for_review.fapp_path.as_ref().ok_or_else(|| {
                                "Packed .fapp file path missing from draft; re-run Pack & Preflight."
                                    .to_string()
                            })?;
                            Some(read_bounded_fapp_bytes(path)?)
                        } else {
                            None
                        };
                    let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
                    svc_review
                        .run_official_review_for_draft(
                            &consent_session,
                            &draft_id_inner,
                            driver.as_ref(),
                            dev_key.signing_key(),
                            env!("CARGO_PKG_VERSION"),
                            fapp_bytes.as_deref(),
                            Some(&policy),
                            live_inspection.as_ref(),
                        )
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;

            let reviewed_res = match review_join {
                Ok(inner) => inner,
                Err(e) => Err(format!("Official review task panicked/cancelled: {e}")),
            };

            let reviewed_draft = match reviewed_res {
                Ok(d) => d,
                Err(err) => {
                    let _ = weak.update(app, |shell, cx| {
                        shell.content_hub.update(cx, |h, hcx| {
                            let m = &mut h.miniapp_publish_modal;
                            m.is_reviewing = false;
                            m.error_message = Some(err.clone());
                            m.review_progress_log
                                .push(ReviewProgressEvent::ReviewFailed { reason: err });
                            hcx.notify();
                        });
                        cx.notify();
                    });
                    return;
                }
            };

            let is_approved = reviewed_draft
                .attestation
                .as_ref()
                .is_some_and(|a| a.verdict.decision == ReviewDecision::Approve);

            // Surface 6-Dimension Scorecard immediately on UI thread!
            let _ = weak.update(app, |shell, cx| {
                let local_drafts = svc.store().list(None).unwrap_or_default();
                shell.content_hub.update(cx, |h, hcx| {
                    let m = &mut h.miniapp_publish_modal;
                    if let Some(ref att) = reviewed_draft.attestation {
                        m.review_progress_log.push(ReviewProgressEvent::VerdictEnforced {
                            decision: att.verdict.decision,
                            overall_score: att.verdict.overall_score,
                            blocking_issues: att.verdict.blocking_issues.len(),
                        });
                        m.review_progress_log.push(ReviewProgressEvent::AttestationSigned {
                            publisher_public_key_hex: att.publisher_public_key_hex.clone(),
                            reviewed_at: att.reviewed_at.clone(),
                        });
                    }
                    m.active_draft = Some(reviewed_draft.clone());
                    m.local_drafts = local_drafts;
                    if is_approved {
                        m.is_reviewing = false;
                        m.is_submitting_store = true;
                    } else {
                        m.is_reviewing = false;
                        m.is_submitting_store = false;
                    }
                    hcx.notify();
                });
                cx.notify();
            });

            if !is_approved {
                return;
            }

            // 3. Auto-publish approved payload to Official Fabushi App Store Server!
            let svc_submit = Arc::clone(&svc);
            let draft_id_sub = reviewed_draft.draft_id.clone();
            let draft_project_dir = reviewed_draft.project_dir.clone();
            let submit_join = tokio_handle
                .spawn(async move {
                    let payload = svc_submit
                        .get_approved_submission_payload(&draft_id_sub)
                        .map_err(|e| format!("Verification of approved draft failed: {e}"))?;
                    let mut req = approved_payload_to_submit_request(&payload)?;
                    req.channel = Some(target_channel.as_str().to_string());
                    if req.source_rev_id.is_none() {
                        req.source_rev_id = source_rev_id;
                    }
                    let resp = if let Some(ref bridge) = bridge_opt {
                        MiniAppStudioHostBridge::submit_to_official_store(bridge.as_ref(), &req)
                            .await?
                    } else {
                        let r = client
                            .submit_fapp_store_submission(&req)
                            .await
                            .map_err(|e| format!("Official App Store submission failed: {e}"))?;
                        if let Some(dir) = draft_project_dir {
                            let slug = r.slug.clone();
                            let ver = r.version.clone();
                            let notes = req
                                .manifest
                                .listing
                                .as_ref()
                                .and_then(|l| l.release_notes.clone());
                            let _ = tokio::task::spawn_blocking(move || {
                                tag_published_git_release(&dir, &slug, &ver, notes.as_deref())
                            })
                            .await;
                        }
                        r
                    };
                    let next_status = if resp.status.eq_ignore_ascii_case("published") {
                        SubmissionStatus::Published
                    } else {
                        SubmissionStatus::PendingAdminReview
                    };
                    let _ = svc_submit.mark_submission_outcome(
                        &draft_id_sub,
                        next_status,
                        Some(resp.audit_id.clone()),
                        None,
                    );
                    Ok::<SubmitStoreAppResponse, String>(resp)
                })
                .await;

            let submit_res = match submit_join {
                Ok(inner) => inner,
                Err(e) => Err(format!("Store submission task failed: {e}")),
            };

            let _ = weak.update(app, |shell, cx| {
                match submit_res {
                    Ok(resp) => {
                        let is_zh = shell.active_lang_id().starts_with("zh");
                        let msg = if is_zh {
                            format!(
                                "已上架 Fabushi 官方应用商店：{} ({})",
                                resp.app_id, resp.status
                            )
                        } else {
                            format!(
                                "Published to Fabushi Official App Store: {} ({})",
                                resp.app_id, resp.status
                            )
                        };
                        shell.apply_miniapp_store_published_to_modal(resp, cx);
                        shell.sync_fapp_contributions(cx);
                        shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                        shell.show_non_chat_toast(msg, 4_000, cx);
                    }
                    Err(err) => {
                        let _ = svc.mark_submission_outcome(
                            &reviewed_draft.draft_id,
                            SubmissionStatus::ServerRejected,
                            None,
                            Some(err.clone()),
                        );
                        let local_drafts = svc.store().list(None).unwrap_or_default();
                        shell.content_hub.update(cx, |h, hcx| {
                            let m = &mut h.miniapp_publish_modal;
                            m.is_reviewing = false;
                            m.is_submitting_store = false;
                            m.local_drafts = local_drafts;
                            m.error_message = Some(err);
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Declines a pending Bot-triggered Official AI Review consent request cleanly.
    pub fn miniapp_studio_decline_bot_consent(&mut self, cx: &mut Context<Self>) {
        let _ = self.resolve_pending_miniapp_review_consent(false, cx);
        self.content_hub.update(cx, |h, hcx| {
            let m = &mut h.miniapp_publish_modal;
            m.pending_bot_consent_draft_id = None;
            m.is_reviewing = false;
            m.status_notice = Some(
                tr_str(
                    &h.language_id,
                    "已取消本次本地 AI 审核，未消耗任何模型额度。",
                    "Official AI Review declined — zero AI tokens spent.",
                )
                .to_string(),
            );
            hcx.notify();
        });
        cx.notify();
    }

    /// Tab 3: Refreshes both local SQLite drafts and remote `/api/v1/fabushi/apps/submissions/mine`.
    pub fn miniapp_studio_refresh_submissions(&mut self, cx: &mut Context<Self>) {
        let local_drafts = self
            .ensure_miniapp_submission_service()
            .store()
            .list(None)
            .unwrap_or_default();
        self.bot_browser.miniapp_studio_submissions_dirty = false;
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_publish_modal.local_drafts = local_drafts;
            h.miniapp_publish_modal.is_loading_submissions = true;
            h.miniapp_publish_modal.submissions_error = None;
            hcx.notify();
        });
        if !self.is_authenticated {
            self.content_hub.update(cx, |h, hcx| {
                h.miniapp_publish_modal.is_loading_submissions = false;
                hcx.notify();
            });
            return;
        }
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .list_my_fapp_submissions()
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Failed listing submissions: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let m = &mut h.miniapp_publish_modal;
                    m.is_loading_submissions = false;
                    match outcome {
                        Ok(resp) => {
                            m.remote_submissions = resp.items;
                            m.submissions_error = None;
                        }
                        Err(err) => {
                            m.submissions_error = Some(err);
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Unpublishes or republishes an existing store submission owned by the user.
    pub fn miniapp_studio_manage_submission(
        &mut self,
        app_id: String,
        action: String,
        cx: &mut Context<Self>,
    ) {
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_publish_modal.managing_app_id = Some(app_id.clone());
            h.miniapp_publish_modal.submissions_error = None;
            hcx.notify();
        });
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let app_id_req = app_id.clone();
        let action_req = action.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    match action_req.as_str() {
                        "unpublish" => client
                            .unpublish_fapp_app(&app_id_req, None)
                            .await
                            .map_err(|e| e.to_string()),
                        "republish" => client
                            .republish_fapp_app(&app_id_req)
                            .await
                            .map_err(|e| e.to_string()),
                        other => Err(format!("Unsupported action `{other}`")),
                    }
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Submission management task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.managing_app_id = None;
                    if let Err(ref err) = outcome {
                        h.miniapp_publish_modal.submissions_error = Some(err.clone());
                    }
                    hcx.notify();
                });
                match outcome {
                    Ok(resp) => {
                        let msg = if resp.status.eq_ignore_ascii_case("unpublished") {
                            format!("已下架 {}", resp.app_id)
                        } else {
                            format!("已重新上架 {}", resp.app_id)
                        };
                        shell.show_non_chat_toast(msg, 3_200, cx);
                        shell.miniapp_studio_refresh_submissions(cx);
                        shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(format!("操作失败: {err}"), 3_800, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Reports a published Store MiniApp (`POST /api/v1/fabushi/apps/{app_id}/report`).
    pub fn miniapp_studio_report_app(
        &mut self,
        app_id: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let req = ReportAppRequest {
            reason: "user_reported_from_app_store".to_string(),
            detail: Some(format!("Reported `{name}` (`{app_id}`) from Desktop App Store")),
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .report_fapp_app(&app_id, &req)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Report request failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok(resp) => {
                        let msg = if resp.quarantined {
                            format!("已提交对「{name}」的举报，系统已自动触发隔离审查")
                        } else {
                            format!("已提交对「{name}」的举报，感谢反馈")
                        };
                        shell.show_non_chat_toast(msg, 3_500, cx);
                        if resp.quarantined {
                            shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                        }
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(format!("提交举报失败: {err}"), 4_000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Closes the studio modal and switches to the user's Fabushi Bot chat with a pre-filled
    /// composer prompt (for 1-click「和 Bot 共创小程序」or「发给 Bot 自动修复」).
    pub fn miniapp_studio_open_bot_chat_with_prompt(
        &mut self,
        prompt: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let text = prompt.unwrap_or_else(|| default_bot_cocreate_prompt(is_zh));
        self.close_miniapp_publish_modal(cx);
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);

        // Locate primary Fabushi Bot DM chat (preferring OFFICIAL_DEFAULT_BOT_USER_ID or any owned Fabushi Bot).
        let default_bot_uid = OFFICIAL_DEFAULT_BOT_USER_ID as u64;
        let target_chat_id = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID)
            .and_then(|b| b.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64))
            .or_else(|| {
                self.session_sync
                    .rich_chats_by_id
                    .values()
                    .find(|rc| {
                        !rc.is_group
                            && !rc.is_channel
                            && !matches!(rc.chat_type, 1 | 2 | 3)
                            && rc.peer_user_id == Some(default_bot_uid)
                    })
                    .filter(|rc| rc.chat_id > 0)
                    .map(|rc| rc.chat_id as u64)
            })
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find_map(|b| b.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64))
            });

        if let Some(cid) = target_chat_id {
            self.open_or_select_chat(cid, None, true, cx);
        } else {
            self.active_panel = ActiveWorkspacePanel::Chats;
            self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
        }
        self.sync_apple_sidebar_to_active_panel(cx);
        let focus_composer = self.can_focus_chat_composer(cx);
        self.composer.update(cx, |c, ccx| {
            c.set_text(text);
            c.sync_autocomplete();
            c.is_input_focused = focus_composer;
            ccx.notify();
        });
        cx.notify();
    }

    /// Closes the studio modal and navigates directly to Settings -> AI Providers.
    pub fn miniapp_studio_open_settings_providers(&mut self, cx: &mut Context<Self>) {
        self.close_miniapp_publish_modal(cx);
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
    }

    /// Copies text (e.g. `fabushi://apps/<slug>` deep link) to clipboard with toast confirmation.
    pub fn miniapp_studio_copy_text(&mut self, text: String, label: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let msg = if self.active_lang_id().starts_with("zh") {
            "已复制到剪贴板".to_string()
        } else {
            format!("Copied {label}")
        };
        self.show_non_chat_toast(msg, 2_000, cx);
    }

    /// Launches a newly published or My-Submissions Store MiniApp directly into the right-sidebar
    /// `SidePanelMiniAppTab` (fetches latest catalog item if not yet cached).
    pub fn miniapp_studio_open_published_app(
        &mut self,
        app_id: String,
        slug: String,
        cx: &mut Context<Self>,
    ) {
        self.close_miniapp_publish_modal(cx);
        if let Some(item) = self
            .content_hub
            .read(cx)
            .remote_fapp_catalog
            .iter()
            .find(|i| i.id == app_id || (!slug.is_empty() && i.slug == slug))
            .cloned()
        {
            self.launch_store_miniapp_item(&item, cx);
            return;
        }
        let host = self.ensure_fapp_host();
        if host.get_installed(&app_id).is_some() || host.get_hosted_installed(&app_id).is_some() {
            let _ = self.launch_installed_fapp_offline(&app_id, cx);
            return;
        }
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let query = FappCatalogQuery {
                q: None,
                category: None,
                platform: Some(AppPlatform::Desktop),
                trust_tier: None,
            };
            let res = tokio_handle
                .spawn(async move { client.list_fapp_catalog(&query).await.map_err(|e| e.to_string()) })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Ok(Ok(catalog)) = res {
                    let found = catalog
                        .items
                        .iter()
                        .find(|i| i.id == app_id || (!slug.is_empty() && i.slug == slug))
                        .cloned();
                    shell.content_hub.update(cx, |h, hcx| {
                        h.remote_fapp_catalog = catalog.items;
                        hcx.notify();
                    });
                    if let Some(item) = found {
                        shell.launch_store_miniapp_item(&item, cx);
                    } else {
                        shell.show_toast(
                            format!("应用 {app_id} 尚未在公开商店目录中就绪"),
                            3_500,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3:「继续和 Bot 修改」— verifies `~/.fabushi/miniapp-studio/<slug>`, auto-pulls from
    /// cloud repo (or latest store `.fapp`) when missing cross-machine, and opens Bot chat with a
    /// rich iteration prompt!
    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_studio_continue_with_bot(
        &mut self,
        app_id: String,
        slug: String,
        name: String,
        version: String,
        distribution_kind: ProtoDistributionKind,
        head_rev_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        if distribution_kind == ProtoDistributionKind::HostedUrl {
            let prompt = build_bot_iterate_prompt(
                &name,
                &app_id,
                &slug,
                &version,
                None,
                None,
                false,
                is_zh,
            );
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), cx);
            return;
        }

        if let Some(existing_dir) = resolve_existing_local_workspace(&slug) {
            let dir_str = existing_dir.to_string_lossy().into_owned();
            let changelog = read_local_recent_changelog(&existing_dir);
            let prompt = build_bot_iterate_prompt(
                &name,
                &app_id,
                &slug,
                &version,
                Some(&dir_str),
                changelog.as_deref(),
                false,
                is_zh,
            );
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), cx);
            return;
        }

        // Cross-machine pull: local workspace does not exist yet -> pull from cloud repo or store .fapp!
        let pulling_msg = if is_zh {
            format!("本机暂无「{name}」源码，正在从云端仓库自动拉取…")
        } else {
            format!("Pulling '{name}' from cloud repository into local workspace…")
        };
        self.show_non_chat_toast(pulling_msg, 3_500, cx);
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let ver = version.clone();
            let rev = head_rev_id.clone();
            let pull_res = tokio_handle
                .spawn(async move {
                    pull_app_to_local_workspace_with_client(
                        &client,
                        &aid,
                        &sl,
                        Some(&ver),
                        rev.as_deref(),
                    )
                    .await
                })
                .await;
            let outcome = match pull_res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Cloud pull task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok((project_dir, source)) => {
                        let projects = scan_local_miniapp_studio_projects();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.studio_projects = projects;
                            hcx.notify();
                        });
                        let dir_str = project_dir.to_string_lossy().into_owned();
                        let changelog = read_local_recent_changelog(&project_dir);
                        let toast = if is_zh {
                            format!("已从云端拉取「{name}」（{source}），可直接在对话中继续修改")
                        } else {
                            format!("Pulled '{name}' ({source}) into local workspace")
                        };
                        shell.show_non_chat_toast(toast, 3_800, cx);
                        let prompt = build_bot_iterate_prompt(
                            &name,
                            &app_id,
                            &slug,
                            &version,
                            Some(&dir_str),
                            changelog.as_deref(),
                            true,
                            is_zh,
                        );
                        shell.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), cx);
                    }
                    Err(err) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.submissions_error = Some(err.clone());
                            hcx.notify();
                        });
                        shell.show_non_chat_toast(format!("云端拉取失败: {err}"), 4_500, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Loads cloud repo metadata, revision timeline, local Git checkpoints, and local
    /// Ed25519 developer key ID into the expandable「版本与发布管理」panel.
    pub fn miniapp_studio_load_repo_panel(
        &mut self,
        app_id: String,
        slug: String,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let is_auth = self.is_authenticated;
        let uid = self
            .session_sync
            .user_id
            .filter(|&u| u > 0)
            .map(|u| u.to_string())
            .unwrap_or_else(|| "desktop-local".to_string());

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid_task = app_id.clone();
            let slug_task = slug.clone();
            let res = tokio_handle
                .spawn(async move {
                    let (repo_res, rev_res) = if is_auth {
                        let r = client.get_fapp_repo(&aid_task).await;
                        let v = client.list_fapp_repo_revisions(&aid_task).await;
                        (r.ok(), v.ok().map(|x| x.revisions).unwrap_or_default())
                    } else {
                        (None, Vec::new())
                    };
                    let (local_checkpoints, workspace_path, dev_key_id) =
                        tokio::task::spawn_blocking(move || {
                            let local_dir = resolve_existing_local_workspace(&slug_task);
                            let checkpoints = local_dir
                                .as_deref()
                                .and_then(|d| list_git_checkpoints(d, 20).ok())
                                .unwrap_or_default();
                            let ws_str = local_dir.map(|d| d.to_string_lossy().into_owned());
                            let key_id = DeveloperSigningKeyStore::open_default()
                                .ok()
                                .and_then(|st| st.load_or_create_signing_key(&uid).ok())
                                .map(|k| k.key_id);
                            (checkpoints, ws_str, key_id)
                        })
                        .await
                        .unwrap_or_else(|_| (Vec::new(), None, None));
                    (repo_res, rev_res, local_checkpoints, workspace_path, dev_key_id)
                })
                .await;

            if let Ok((repo_opt, revisions, local_checkpoints, workspace_path, dev_key_id)) = res {
                let _ = weak.update(app, |shell, cx| {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.repo_panel.apply_loaded_bundle(
                            &app_id,
                            repo_opt,
                            revisions,
                            local_checkpoints,
                            workspace_path,
                            dev_key_id,
                        );
                        hcx.notify();
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Tab 3: Pulls cloud repo (or fallback store `.fapp`) into `~/.fabushi/miniapp-studio/<slug>`.
    pub fn miniapp_studio_pull_repo_to_local(
        &mut self,
        app_id: String,
        slug: String,
        fallback_version: Option<String>,
        rev_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let fv = fallback_version.clone();
            let rv = rev_id.clone();
            let res = tokio_handle
                .spawn(async move {
                    pull_app_to_local_workspace_with_client(
                        &client,
                        &aid,
                        &sl,
                        fv.as_deref(),
                        rv.as_deref(),
                    )
                    .await
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Pull task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let projects = scan_local_miniapp_studio_projects();
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.studio_projects = projects;
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok((dir, src)) => {
                            let dir_s = dir.to_string_lossy().into_owned();
                            rp.local_workspace_path = Some(dir_s.clone());
                            rp.status_notice = Some(format!("已拉取至 {dir_s} ({src})"));
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Fetches File Diff + Permission Diff between `from_rev_id` and `to_rev_id`.
    pub fn miniapp_studio_load_repo_diff(
        &mut self,
        app_id: String,
        from_rev_id: Option<String>,
        to_rev_id: String,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let from = from_rev_id.clone();
            let to = to_rev_id.clone();
            let res = tokio_handle
                .spawn(async move {
                    client
                        .get_fapp_repo_diff(&aid, from.as_deref(), Some(&to))
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Diff task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.is_loading_diff = false;
                    match outcome {
                        Ok(diff) => {
                            rp.apply_diff(&app_id, to_rev_id, diff);
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err);
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Non-destructively reverts a cloud MiniApp repo to `target_rev_id` and syncs local
    /// workspace if present.
    pub fn miniapp_studio_revert_revision(
        &mut self,
        app_id: String,
        slug: String,
        target_rev_id: String,
        expected_parent_rev_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let short_tgt: String = target_rev_id.chars().take(10).collect();
            let req = MiniAppRevertRequest {
                target_rev_id: target_rev_id.clone(),
                expected_parent_rev_id,
                message: Some(format!("revert: restore revision {short_tgt}")),
            };
            let res = tokio_handle
                .spawn(async move {
                    let resp = client
                        .revert_fapp_repo(&aid, &req)
                        .await
                        .map_err(|e| e.to_string())?;
                    if resolve_existing_local_workspace(&sl).is_some() {
                        let _ = pull_app_to_local_workspace_with_client(
                            &client,
                            &aid,
                            &sl,
                            None,
                            Some(&resp.revision.rev_id),
                        )
                        .await;
                    }
                    Ok::<_, String>(resp)
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Revert task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok(resp) => {
                            let new_short: String = resp.revision.rev_id.chars().take(10).collect();
                            rp.status_notice = Some(format!(
                                "已非破坏性回退至修订 {short_tgt}（新 HEAD: {new_short}）"
                            ));
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                    shell.miniapp_studio_refresh_submissions(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Restores the local `~/.fabushi/miniapp-studio/<slug>` Git working tree to an
    /// earlier auto-saved preview checkpoint commit (non-destructive forward commit).
    pub fn miniapp_studio_revert_local_checkpoint(
        &mut self,
        app_id: String,
        slug: String,
        commit_id: String,
        cx: &mut Context<Self>,
    ) {
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let sl = slug.clone();
            let cid = commit_id.clone();
            let res = tokio_handle
                .spawn_blocking(move || -> Result<String, String> {
                    let dir = resolve_existing_local_workspace(&sl)
                        .ok_or_else(|| format!("本地工作区 `{sl}` 不存在"))?;
                    let cp = revert_git_to_checkpoint(&dir, &cid).map_err(|e| e.to_string())?;
                    Ok(format!(
                        "已恢复本地工作区至检查点 {}（新提交 {}）",
                        &cid.chars().take(7).collect::<String>(),
                        cp.short_id
                    ))
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Local checkpoint revert failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok(msg) => {
                            rp.status_notice = Some(msg.clone());
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Runs cloud SemVer auto-bump (`Patch`/`Minor`/`Major`) + auto-drafted `releaseNotes`,
    /// syncs local workspace if present, and primes target release channel (`stable`/`beta`).
    #[allow(clippy::too_many_arguments)]
    pub fn miniapp_studio_bump_version(
        &mut self,
        app_id: String,
        slug: String,
        bump: SemVerBumpKind,
        release_notes: Option<String>,
        channel: MiniAppReleaseChannel,
        expected_parent_rev_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let req = MiniAppBumpVersionRequest {
                expected_parent_rev_id,
                bump,
                explicit_version: None,
                release_notes,
            };
            let res = tokio_handle
                .spawn(async move {
                    let resp = client
                        .bump_fapp_repo_version(&aid, &req)
                        .await
                        .map_err(|e| e.to_string())?;
                    if resolve_existing_local_workspace(&sl).is_some() {
                        let _ = pull_app_to_local_workspace_with_client(
                            &client,
                            &aid,
                            &sl,
                            None,
                            Some(&resp.revision.rev_id),
                        )
                        .await;
                    }
                    Ok::<_, String>(resp)
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Auto-bump task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let m = &mut h.miniapp_publish_modal;
                    m.repo_panel.busy_action = None;
                    match &outcome {
                        Ok(resp) => {
                            m.pending_publish_channel = channel;
                            m.pending_source_rev_id = Some(resp.revision.rev_id.clone());
                            m.repo_panel.selected_version = resp.new_version.clone();
                            if !resp.release_notes.trim().is_empty() {
                                m.repo_panel
                                    .release_notes
                                    .set_text(resp.release_notes.clone());
                            }
                            m.repo_panel.status_notice = Some(format!(
                                "已升版 v{} → v{}（目标通道: {}），可点击「打包预检并发布」完成审核上架",
                                resp.previous_version,
                                resp.new_version,
                                channel.as_str()
                            ));
                            m.repo_panel.error_message = None;
                        }
                        Err(err) => {
                            m.repo_panel.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                    shell.miniapp_studio_refresh_submissions(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3 -> Tab 2: Ensures local workspace is synced (pulling if absent), sets the target
    /// publish channel (`stable`/`beta`) and `source_rev_id`, switches to Tab 2 (`FappPackage`),
    /// and starts Pack & Stage-1 Preflight!
    pub fn miniapp_studio_prepare_repo_release(
        &mut self,
        app_id: String,
        slug: String,
        fallback_version: Option<String>,
        channel: MiniAppReleaseChannel,
        source_rev_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(local_dir) = resolve_existing_local_workspace(&slug) {
            let path_str = local_dir.to_string_lossy().into_owned();
            self.content_hub.update(cx, |h, hcx| {
                let m = &mut h.miniapp_publish_modal;
                m.repo_panel.busy_action = None;
                m.pending_publish_channel = channel;
                m.pending_source_rev_id = source_rev_id.clone();
                m.active_tab = MiniAppStudioTab::FappPackage;
                m.package_path.set_text(path_str.clone());
                m.is_preparing_draft = true;
                m.error_message = None;
                hcx.notify();
            });
            self.miniapp_studio_prepare_fapp_draft(path_str, cx);
            return;
        }

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let fv = fallback_version.clone();
            let rv = source_rev_id.clone();
            let res = tokio_handle
                .spawn(async move {
                    pull_app_to_local_workspace_with_client(
                        &client,
                        &aid,
                        &sl,
                        fv.as_deref(),
                        rv.as_deref(),
                    )
                    .await
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Pull before release failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok((dir, _)) => {
                        let path_str = dir.to_string_lossy().into_owned();
                        shell.content_hub.update(cx, |h, hcx| {
                            let m = &mut h.miniapp_publish_modal;
                            m.repo_panel.busy_action = None;
                            m.pending_publish_channel = channel;
                            m.pending_source_rev_id = source_rev_id.clone();
                            m.active_tab = MiniAppStudioTab::FappPackage;
                            m.package_path.set_text(path_str.clone());
                            m.is_preparing_draft = true;
                            m.error_message = None;
                            hcx.notify();
                        });
                        shell.miniapp_studio_prepare_fapp_draft(path_str, cx);
                    }
                    Err(err) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.repo_panel.busy_action = None;
                            h.miniapp_publish_modal.repo_panel.error_message = Some(err);
                            hcx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Instant zero-re-review channel switch / rollback (`PUT /api/v1/fabushi/apps/{id}/channels`).
    pub fn miniapp_studio_update_channel(
        &mut self,
        app_id: String,
        channel: MiniAppReleaseChannel,
        version: String,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let req = MiniAppChannelUpdateRequest {
                channel,
                version: version.clone(),
                reason,
            };
            let res = tokio_handle
                .spawn(async move {
                    client
                        .update_fapp_channel(&aid, &req)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Channel update task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let slug = shell
                    .content_hub
                    .read(cx)
                    .miniapp_publish_modal
                    .repo_panel
                    .selected_slug
                    .clone();
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok(resp) => {
                            rp.status_notice = Some(format!(
                                "已秒级切换 {} 通道至 v{}（免重审即时生效）",
                                resp.channel.as_str(),
                                resp.active_version
                            ));
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                match outcome {
                    Ok(resp) => {
                        shell.show_non_chat_toast(
                            format!(
                                "{} 通道已切换至 v{}",
                                resp.channel.as_str(),
                                resp.active_version
                            ),
                            3_200,
                            cx,
                        );
                        shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                        shell.miniapp_studio_refresh_submissions(cx);
                        shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(format!("切换通道失败: {err}"), 4_000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Saves `repositoryUrl` and `allowRemix` settings on the server.
    pub fn miniapp_studio_save_github_settings(
        &mut self,
        app_id: String,
        repository_url: Option<String>,
        allow_remix: bool,
        cx: &mut Context<Self>,
    ) {
        let validated_url = match repository_url {
            Some(ref raw) if !raw.trim().is_empty() => match validate_github_https_repo_url(raw) {
                Ok(clean) => Some(clean),
                Err(err) => {
                    self.content_hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.repo_panel.busy_action = None;
                        h.miniapp_publish_modal.repo_panel.error_message =
                            Some(format!("GitHub 仓库地址校验失败: {err}"));
                        hcx.notify();
                    });
                    return;
                }
            },
            _ => None,
        };

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let req = MiniAppGitHubLinkRequest {
                repository_url: validated_url,
                allow_remix: Some(allow_remix),
            };
            let res = tokio_handle
                .spawn(async move {
                    client
                        .update_fapp_github_settings(&aid, &req)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("GitHub settings task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let slug = shell
                    .content_hub
                    .read(cx)
                    .miniapp_publish_modal
                    .repo_panel
                    .selected_slug
                    .clone();
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok(info) => {
                            rp.repo_info = Some(info.clone());
                            rp.allow_remix = info.allow_remix;
                            rp.status_notice =
                                Some("已保存 GitHub 仓库与二创 (Remix) 设置".to_string());
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                    shell.miniapp_studio_refresh_submissions(cx);
                    shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: Generates `.github/workflows/fabushi-publish.yml` into the local workspace, commits a
    /// Git checkpoint, and when `push == true` pushes to the validated GitHub remote + saves URL!
    pub fn miniapp_studio_setup_github_workflow(
        &mut self,
        app_id: String,
        slug: String,
        repository_url: Option<String>,
        push: bool,
        cx: &mut Context<Self>,
    ) {
        let validated_url = if push {
            let raw = repository_url.as_deref().unwrap_or("").trim();
            if raw.is_empty() {
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_publish_modal.repo_panel.busy_action = None;
                    h.miniapp_publish_modal.repo_panel.error_message = Some(
                        "请先填写 https://github.com/<owner>/<repo> 仓库地址后再推送。".to_string(),
                    );
                    hcx.notify();
                });
                return;
            }
            match validate_github_https_repo_url(raw) {
                Ok(clean) => Some(clean),
                Err(err) => {
                    self.content_hub.update(cx, |h, hcx| {
                        h.miniapp_publish_modal.repo_panel.busy_action = None;
                        h.miniapp_publish_modal.repo_panel.error_message =
                            Some(format!("GitHub 仓库地址无效: {err}"));
                        hcx.notify();
                    });
                    return;
                }
            }
        } else {
            repository_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| validate_github_https_repo_url(s).ok())
        };

        let workflow_yaml = generate_github_publish_workflow(&slug, &app_id);
        let fallback_ver = self
            .content_hub
            .read(cx)
            .miniapp_publish_modal
            .repo_panel
            .selected_version
            .clone();
        let allow_remix = self
            .content_hub
            .read(cx)
            .miniapp_publish_modal
            .repo_panel
            .allow_remix;
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid = app_id.clone();
            let sl = slug.clone();
            let yaml_for_task = workflow_yaml.clone();
            let url_for_task = validated_url.clone();
            let res = tokio_handle
                .spawn(async move {
                    let local_dir = if let Some(existing) = resolve_existing_local_workspace(&sl) {
                        existing
                    } else {
                        let (pulled_dir, _) = pull_app_to_local_workspace_with_client(
                            &client,
                            &aid,
                            &sl,
                            (!fallback_ver.trim().is_empty()).then_some(fallback_ver.as_str()),
                            None,
                        )
                        .await?;
                        pulled_dir
                    };

                    let dir_write = local_dir.clone();
                    let yaml_write = yaml_for_task.clone();
                    let url_push = url_for_task.clone();
                    let git_summary = tokio::task::spawn_blocking(move || -> Result<String, String> {
                        write_github_workflow_safely(&dir_write, &yaml_write)?;
                        if !dir_write.join(".git").exists() {
                            let _ = init_miniapp_git_repo(&dir_write, "0.1.0");
                        }
                        let _ = create_git_checkpoint(
                            &dir_write,
                            "chore: add Fabushi GitHub publish workflow",
                        );
                        if push {
                            let url = url_push
                                .as_deref()
                                .ok_or_else(|| "Missing validated GitHub URL".to_string())?;
                            let push_msg = configure_and_push_github_remote(&dir_write, url, true)
                                .map_err(|e| format!("推送到 GitHub 失败: {e}"))?;
                            Ok(format!(
                                "已生成 .github/workflows/fabushi-publish.yml 并推送至 {url} ({push_msg})"
                            ))
                        } else {
                            Ok(format!(
                                "已写入 {}/.github/workflows/fabushi-publish.yml 并保存本地 Git 检查点",
                                dir_write.display()
                            ))
                        }
                    })
                    .await
                    .map_err(|e| format!("GitHub workflow task failed: {e}"))??;

                    if let Some(ref url) = url_for_task {
                        let _ = client
                            .update_fapp_github_settings(
                                &aid,
                                &MiniAppGitHubLinkRequest {
                                    repository_url: Some(url.clone()),
                                    allow_remix: Some(allow_remix),
                                },
                            )
                            .await;
                    }
                    Ok::<String, String>(git_summary)
                })
                .await;

            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("GitHub setup task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    rp.generated_workflow_preview = Some(workflow_yaml);
                    match &outcome {
                        Ok(msg) => {
                            rp.status_notice = Some(msg.clone());
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if outcome.is_ok() {
                    shell.miniapp_studio_load_repo_panel(app_id, slug, cx);
                    shell.miniapp_studio_refresh_submissions(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// App Store「Fork 并用 Bot 改造」: calls `fork_fapp_app`, unpacks forked repo into local
    /// `~/.fabushi/miniapp-studio/<new_slug>`, and launches Bot co-creation chat!
    pub fn miniapp_studio_fork_store_app(
        &mut self,
        source_app_id: String,
        source_slug: String,
        source_name: String,
        source_version: String,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        if !self.is_authenticated {
            self.show_non_chat_toast(
                tr_str(
                    self.active_lang_id(),
                    "请先登录后再 Fork 并二创商店小程序。",
                    "Sign in first to Fork & Remix store MiniApps.",
                )
                .to_string(),
                3_500,
                cx,
            );
            return;
        }
        let existing_slugs: Vec<String> = scan_local_miniapp_studio_projects()
            .into_iter()
            .map(|p| p.folder_name)
            .collect();
        let new_slug = derive_fork_slug(&source_slug, &existing_slugs);
        let new_name = format!("{source_name} Remix");
        self.show_non_chat_toast(
            if is_zh {
                format!("正在 Fork「{source_name}」并拉取到本地工作区…")
            } else {
                format!("Forking '{source_name}' into local workspace…")
            },
            3_500,
            cx,
        );

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let src_id = source_app_id.clone();
            let req = MiniAppForkRequest {
                new_slug: new_slug.clone(),
                new_name: Some(new_name.clone()),
                description: None,
            };
            let res = tokio_handle
                .spawn(async move {
                    let fork_resp = client
                        .fork_fapp_app(&src_id, &req)
                        .await
                        .map_err(|e| format!("Fork 失败: {e}"))?;
                    let (project_dir, _) = pull_app_to_local_workspace_with_client(
                        &client,
                        &fork_resp.new_app_id,
                        &fork_resp.new_slug,
                        None,
                        Some(&fork_resp.head_rev_id),
                    )
                    .await?;
                    Ok::<_, String>((fork_resp, project_dir))
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Fork task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok((fork_resp, project_dir)) => {
                        let projects = scan_local_miniapp_studio_projects();
                        shell.content_hub.update(cx, |h, hcx| {
                            h.miniapp_publish_modal.studio_projects = projects;
                            hcx.notify();
                        });
                        shell.bot_browser.miniapp_studio_submissions_dirty = true;
                        let dir_str = project_dir.to_string_lossy().into_owned();
                        let toast = if is_zh {
                            format!(
                                "已 Fork 为「{new_name}」({}), 已准备 Bot 二创对话",
                                fork_resp.new_app_id
                            )
                        } else {
                            format!(
                                "Forked as '{new_name}' ({}) — opening Bot co-creation chat",
                                fork_resp.new_app_id
                            )
                        };
                        shell.show_non_chat_toast(toast, 4_000, cx);
                        let prompt = build_bot_remix_prompt(
                            &new_name,
                            &fork_resp.new_app_id,
                            &fork_resp.new_slug,
                            &source_app_id,
                            &source_version,
                            &dir_str,
                            is_zh,
                        );
                        shell.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(format!("Fork 改造失败: {err}"), 4_500, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Tab 3: E2EE Developer Ed25519 Signing Key Sync via `UserVault` (`developer_keys` /
    /// `fabushi_miniapp_ed25519_v1`). Strictly fail-closed when UserVault is locked — zero server
    /// plaintext ever leaves the device.
    pub fn miniapp_studio_sync_developer_key(
        &mut self,
        direction: String,
        cx: &mut Context<Self>,
    ) {
        let Some(uid) = self.session_sync.user_id.filter(|&u| u > 0) else {
            self.content_hub.update(cx, |h, hcx| {
                h.miniapp_publish_modal.repo_panel.busy_action = None;
                h.miniapp_publish_modal.repo_panel.error_message =
                    Some("请先登录账号后再同步开发者签名密钥。".to_string());
                hcx.notify();
            });
            return;
        };
        let Some(unlocked_key) = self.bot_browser.unlocked_vault_key.clone() else {
            self.content_hub.update(cx, |h, hcx| {
                h.miniapp_publish_modal.repo_panel.busy_action = None;
                h.miniapp_publish_modal.repo_panel.error_message = Some(
                    "云端端到端保险库 (UserVault) 尚未解锁，请先在「设置 → 隐私与安全」解锁保险库后再执行签名密钥同步。"
                        .to_string(),
                );
                hcx.notify();
            });
            return;
        };

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let dir_lower = direction.trim().to_ascii_lowercase();
        let uid_str = uid.to_string();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    match dir_lower.as_str() {
                        "push" | "backup" => {
                            let uid_exp = uid_str.clone();
                            let record = tokio::task::spawn_blocking(move || {
                                let store = DeveloperSigningKeyStore::open_default()
                                    .map_err(|e| format!("开发者密钥库不可用: {e}"))?;
                                export_developer_key_for_vault(&store, &uid_exp)
                                    .map_err(|e| format!("导出开发者签名密钥失败: {e}"))
                            })
                            .await
                            .map_err(|e| format!("Key export task failed: {e}"))??;
                            let mut dto = DeveloperKeyVaultPayloadDto {
                                schema_version: record.schema_version,
                                key_id: record.key_id.clone(),
                                public_key_hex: record.public_key_hex.clone(),
                                signing_key_hex: record.signing_key_hex.clone(),
                                created_at: record.created_at.clone(),
                            };
                            let resp = client
                                .backup_developer_signing_key_to_vault(
                                    uid,
                                    unlocked_key.as_bytes(),
                                    &dto,
                                )
                                .await;
                            use zeroize::Zeroize as _;
                            dto.signing_key_hex.zeroize();
                            let upserted = resp
                                .map_err(|e| format!("端到端备份开发者签名密钥失败: {e}"))?;
                            Ok::<(String, String), String>((
                                record.key_id.clone(),
                                format!(
                                    "已端到端加密备份密钥 {} 至云端保险库 (rev {})",
                                    record.key_id, upserted.revision
                                ),
                            ))
                        }
                        "pull" | "restore" => {
                            let pulled = client
                                .restore_developer_signing_key_from_vault(
                                    uid,
                                    unlocked_key.as_bytes(),
                                )
                                .await
                                .map_err(|e| format!("从云端保险库恢复密钥失败: {e}"))?;
                            let Some(mut dto) = pulled else {
                                return Err(
                                    "云端保险库中尚未找到开发者签名密钥备份，请先在原设备点击「端到端备份密钥」。"
                                        .to_string(),
                                );
                            };
                            let record = DeveloperSigningKeyVaultRecord {
                                schema_version: dto.schema_version,
                                key_id: dto.key_id.clone(),
                                public_key_hex: dto.public_key_hex.clone(),
                                signing_key_hex: std::mem::take(&mut dto.signing_key_hex),
                                created_at: dto.created_at.clone(),
                            };
                            let uid_imp = uid_str.clone();
                            let imported = tokio::task::spawn_blocking(move || {
                                let store = DeveloperSigningKeyStore::open_default()
                                    .map_err(|e| format!("开发者密钥库不可用: {e}"))?;
                                import_developer_key_from_vault(&store, &uid_imp, &record)
                                    .map_err(|e| format!("写入本地安全密钥库失败: {e}"))
                            })
                            .await
                            .map_err(|e| format!("Key import task failed: {e}"))??;
                            Ok((
                                imported.key_id.clone(),
                                format!(
                                    "已从端到端保险库恢复并写入开发者签名密钥 {}（本地 OS Keyring / 0600 安全存储）",
                                    imported.key_id
                                ),
                            ))
                        }
                        other => Err(format!("Unsupported developer key sync direction `{other}`")),
                    }
                })
                .await;

            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Developer key sync task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    let rp = &mut h.miniapp_publish_modal.repo_panel;
                    rp.busy_action = None;
                    match &outcome {
                        Ok((key_id, msg)) => {
                            rp.dev_key_id = Some(key_id.clone());
                            rp.dev_key_sync_notice = Some(msg.clone());
                            rp.status_notice = Some(msg.clone());
                            rp.error_message = None;
                        }
                        Err(err) => {
                            rp.error_message = Some(err.clone());
                        }
                    }
                    hcx.notify();
                });
                if let Ok((_, msg)) = outcome {
                    shell.show_non_chat_toast(msg, 3_800, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn resolve_existing_local_workspace(slug: &str) -> Option<PathBuf> {
    let clean = slug.trim();
    if clean.is_empty() || clean.contains('/') || clean.contains('\\') || clean.contains("..") {
        return None;
    }
    let root = default_miniapp_studio_root().ok()?;
    let candidate = root.join(clean);
    if candidate.is_dir() && candidate.join(MANIFEST_PATH).is_file() {
        Some(candidate)
    } else {
        None
    }
}

fn read_local_recent_changelog(project_dir: &Path) -> Option<String> {
    if let Ok(raw) = fs::read_to_string(project_dir.join(MANIFEST_PATH)) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(notes) = val
                .get("listing")
                .and_then(|l| l.get("releaseNotes"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(notes.to_string());
            }
        }
    }
    list_git_checkpoints(project_dir, 1)
        .ok()
        .and_then(|mut cps| cps.pop())
        .map(|cp| format!("{} ({})", cp.message, cp.short_id))
}

fn write_github_workflow_safely(project_dir: &Path, yaml: &str) -> Result<PathBuf, String> {
    let gh_dir = project_dir.join(".github");
    let wf_dir = gh_dir.join("workflows");
    if let Ok(meta) = fs::symlink_metadata(&gh_dir) {
        if meta.file_type().is_symlink() {
            return Err("拒绝写入符号链接目录 .github".to_string());
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&wf_dir) {
        if meta.file_type().is_symlink() {
            return Err("拒绝写入符号链接目录 .github/workflows".to_string());
        }
    }
    fs::create_dir_all(&wf_dir)
        .map_err(|e| format!("创建 .github/workflows 目录失败: {e}"))?;
    let wf_path = wf_dir.join("fabushi-publish.yml");
    if let Ok(meta) = fs::symlink_metadata(&wf_path) {
        if meta.file_type().is_symlink() {
            return Err("拒绝覆盖符号链接文件 fabushi-publish.yml".to_string());
        }
    }
    fs::write(&wf_path, yaml).map_err(|e| format!("写入 fabushi-publish.yml 失败: {e}"))?;
    Ok(wf_path)
}

