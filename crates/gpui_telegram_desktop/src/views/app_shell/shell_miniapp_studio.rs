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
    FappVerificationPolicy, MAX_FAPP_COMPRESSED_BYTES, OFFICIAL_REVIEW_RUBRIC_VERSION,
    ReviewDecision, ReviewProgressEvent, SubmissionDraft, SubmissionStatus,
    default_miniapp_studio_root, inspect_website_url, pack_miniapp_project_for_preview,
    pack_miniapp_project_for_store, sha256_hex,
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
use gpui_telegram_proto::miniapp_package_contracts::AppPlatform;
use gpui_telegram_proto::miniapp_submission_contracts::{
    ReportAppRequest, SubmitStoreAppResponse,
};

use crate::i18n::tr_str;
use crate::views::app_shell::modal_container::{macos_modal_backdrop_rgba, macos_modal_card};
use crate::views::content_hub::{
    ContentHubSection, MiniAppStudioTab, default_bot_cocreate_prompt,
    render_miniapp_publish_modal_body, scan_local_miniapp_studio_projects,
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
                        let (b, _) = pack_miniapp_project_for_preview(&target)
                            .map_err(|e| format!("打包预览失败: {e}"))?;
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

        let live_inspection = self
            .content_hub
            .read(cx)
            .miniapp_publish_modal
            .inspected_report
            .clone();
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
            let submit_join = tokio_handle
                .spawn(async move {
                    let payload = svc_submit
                        .get_approved_submission_payload(&draft_id_sub)
                        .map_err(|e| format!("Verification of approved draft failed: {e}"))?;
                    let req = approved_payload_to_submit_request(&payload)?;
                    let resp = if let Some(ref bridge) = bridge_opt {
                        MiniAppStudioHostBridge::submit_to_official_store(bridge.as_ref(), &req)
                            .await?
                    } else {
                        client
                            .submit_fapp_store_submission(&req)
                            .await
                            .map_err(|e| format!("Official App Store submission failed: {e}"))?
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
}
