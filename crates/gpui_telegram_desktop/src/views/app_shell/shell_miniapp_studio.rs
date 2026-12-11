#![forbid(unsafe_code)]

//! `AppShell` orchestration for chat-native Fabushi MiniApp / Hosted-Website publishing and
//! Official Local AI Review (`BotAssistCard::MiniAppReviewAuth`).
//!
//! Zero modal popups: Bot review consent requests, live review progress, auto-publish completion,
//! headless retries, and 1-click AI auto-fix all execute directly inside the active chat stream.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::apps::{
    AppDistributionKind as HarnessDistributionKind, AppSourceTrack, DeveloperSigningKeyStore,
    DeveloperSigningKeyVaultRecord, FappVerificationPolicy, MANIFEST_PATH,
    MAX_FAPP_COMPRESSED_BYTES, OFFICIAL_REVIEW_RUBRIC_VERSION, ReviewDecision,
    ReviewProgressEvent, SubmissionDraft, SubmissionStatus, configure_and_push_github_remote,
    create_git_checkpoint, default_miniapp_studio_root, export_developer_key_for_vault,
    format_review_error_message_friendly, generate_github_publish_workflow,
    import_developer_key_from_vault, init_miniapp_git_repo, list_git_checkpoints,
    pack_miniapp_project_for_preview, pack_miniapp_project_for_store, revert_git_to_checkpoint,
    sha256_hex, validate_github_https_repo_url,
};
use gpui::{AsyncApp, ClipboardItem, Context, WeakEntity};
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
use gpui_telegram_proto::miniapp_submission_contracts::SubmitStoreAppResponse;
use gpui_telegram_proto::moderation_contracts::ModerationContentDomain;
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::views::app_shell::desktop_miniapp_studio_bridge::{
    PendingMiniAppReviewConsent, pull_app_to_local_workspace_with_client,
    record_preview_git_checkpoint, tag_published_git_release,
};
use crate::views::app_shell::shell_truth::format_authoritative_timestamp;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::content_hub::{
    ContentHubSection, MiniAppStudioTab, build_bot_fix_prompt_for_draft, build_bot_iterate_prompt,
    build_bot_remix_prompt, default_bot_cocreate_prompt, default_bot_my_submissions_prompt,
    default_bot_publish_prompt, derive_fork_slug, scan_local_miniapp_studio_projects,
};
use crate::views::nav_rail::NavDestination;
use crate::views::settings::settings_type::SettingsSectionType;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};
use crate::views::stage::cards::{BotAssistCard, MiniAppReviewAuthCard, MiniAppReviewCardPhase};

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

/// Reads a plugin archive (`.zip`, `.tar.gz`, `.tgz`, `.tar`, or legacy `.fapp`) strictly from a
/// regular non-symlink file bounded to `MAX_FAPP_COMPRESSED_BYTES` to prevent symlink traversal
/// and OOM DoS.
pub(crate) fn read_bounded_fapp_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("无法检查插件压缩包 '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "拒绝读取非普通文件或符号链接路径 '{}'",
            path.display()
        ));
    }
    if meta.len() > MAX_FAPP_COMPRESSED_BYTES as u64 {
        return Err(format!(
            "插件压缩包 '{}' 超出最大允许体积 ({} > {} bytes)",
            path.display(),
            meta.len(),
            MAX_FAPP_COMPRESSED_BYTES
        ));
    }
    fs::read(path).map_err(|e| format!("读取插件压缩包 '{}' 失败: {e}", path.display()))
}

/// Builds a [`SubmitStoreAppRequest`] for a **Private** (`仅自己可见 · 免审核`) Mini-App draft
/// directly from Stage-1 preflight + bounded `.fapp` bytes without running local AI review or
/// requiring a configured AI provider.
fn build_private_exempt_submit_request(
    draft: &SubmissionDraft,
    target_channel: MiniAppReleaseChannel,
    source_rev_id: Option<String>,
) -> Result<gpui_telegram_proto::miniapp_submission_contracts::SubmitStoreAppRequest, String> {
    use base64::Engine as _;
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppSourceTrack as ProtoSourceTrack, FabushiAppManifestV1 as ProtoManifestV1,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::{
        LocalAiReviewAttestationDto, PreflightReportDto, ReviewDecisionDto,
        ReviewDimensionScoresDto, ReviewTokenUsageDto, ReviewVerdictDto, SubmitStoreAppRequest,
    };
    use gpui_telegram_proto::moderation_contracts::ContentVisibility;

    let distribution_kind: ProtoDistributionKind = serde_json::from_value(
        serde_json::to_value(draft.distribution_kind)
            .map_err(|e| format!("序列化分发类型失败: {e}"))?,
    )
    .map_err(|e| format!("转换分发类型失败: {e}"))?;
    let source_track: ProtoSourceTrack = serde_json::from_value(
        serde_json::to_value(draft.source_track)
            .map_err(|e| format!("序列化来源通道失败: {e}"))?,
    )
    .map_err(|e| format!("转换来源通道失败: {e}"))?;
    let manifest: ProtoManifestV1 = serde_json::from_value(
        serde_json::to_value(&draft.manifest)
            .map_err(|e| format!("序列化应用清单失败: {e}"))?,
    )
    .map_err(|e| format!("转换应用清单失败: {e}"))?;
    let preflight_report: PreflightReportDto = serde_json::from_value(
        serde_json::to_value(&draft.preflight_report)
            .map_err(|e| format!("序列化预检报告失败: {e}"))?,
    )
    .map_err(|e| format!("转换预检报告失败: {e}"))?;

    let fapp_package_base64 = match draft.distribution_kind {
        HarnessDistributionKind::HostedUrl => None,
        HarnessDistributionKind::FappBundle => {
            let fapp_path = draft.fapp_path.as_ref().ok_or_else(|| {
                "草稿缺少已打包的 .fapp 文件路径，请重新打包预检。".to_string()
            })?;
            let bytes = read_bounded_fapp_bytes(fapp_path)?;
            let actual_sha = sha256_hex(&bytes);
            if !actual_sha.eq_ignore_ascii_case(&draft.content_sha256) {
                return Err(format!(
                    ".fapp 文件 '{}' 内容与预检摘要不一致，请重新预检后再私密保存。",
                    fapp_path.display()
                ));
            }
            Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
        }
    };

    let review_attestation = LocalAiReviewAttestationDto {
        rubric_version: "private_exempt".to_string(),
        rubric_prompt_sha256: String::new(),
        content_sha256: draft.content_sha256.clone(),
        provider_name: "private_exempt".to_string(),
        model_id: "private_exempt".to_string(),
        token_usage: ReviewTokenUsageDto::default(),
        stage1_report_hash: String::new(),
        verdict: ReviewVerdictDto {
            decision: ReviewDecisionDto::Approve,
            rubric_version: "private_exempt".to_string(),
            content_sha256: draft.content_sha256.clone(),
            dimensions: ReviewDimensionScoresDto::default(),
            overall_score: 0,
            blocking_issues: Vec::new(),
            warnings: Vec::new(),
            summary: "Private publish (only visible to owner, exempt from AI review)".to_string(),
            fix_hints: Vec::new(),
        },
        reviewed_at: chrono::Utc::now().to_rfc3339(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        publisher_public_key_hex: String::new(),
        attestation_signature_hex: String::new(),
    };

    Ok(SubmitStoreAppRequest {
        distribution_kind,
        manifest,
        fapp_package_base64,
        preflight_report,
        review_attestation,
        source_track,
        source_rev_id,
        channel: Some(target_channel.as_str().to_string()),
        upgrade_diff_summary: None,
        visibility: ContentVisibility::Private,
    })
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
    let staged_path = staged_dir.join(format!("{slug_part}-{}.zip", &digest[..12]));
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
                "尚未配置可用本机 AI 模型，请先前往「设置 -> AI 模型服务商」配置后再启动官方审核。"
                    .to_string(),
            ),
        }
    }

    /// Resolves the user's primary Fabushi AI Bot 1:1 chat ID for chat-native publishing flows.
    pub fn resolve_primary_fabushi_bot_chat_id(&self, cx: &gpui::App) -> Option<u64> {
        let default_bot_uid = OFFICIAL_DEFAULT_BOT_USER_ID as u64;
        let is_dm = |cid: u64| -> bool {
            self.session_sync.rich_chats_by_id.get(&cid).is_none_or(|rc| {
                !rc.is_group && !rc.is_channel && !matches!(rc.chat_type, 1 | 2 | 3)
            })
        };

        self.miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.bot_user_id == OFFICIAL_DEFAULT_BOT_USER_ID)
            .and_then(|b| b.companion_chat_id.filter(|&c| c > 0).map(|c| c as u64))
            .or_else(|| {
                self.session_sync
                    .chat_peer_user_ids
                    .iter()
                    .find(|(cid, pid)| **pid == default_bot_uid && is_dm(**cid))
                    .map(|(cid, _)| *cid)
            })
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
            })
            .or_else(|| {
                self.sidebar
                    .read(cx)
                    .dialogs
                    .iter()
                    .find(|d| self.is_chat_bot(d.id, cx) && is_dm(d.id))
                    .map(|d| d.id)
            })
    }

    /// Resolves the exact target chat where an inline MiniApp review card should appear:
    /// explicit `chat_id` -> running local turn chat -> active stage/sidebar chat -> primary Bot chat.
    pub fn resolve_miniapp_review_target_chat_id(
        &self,
        explicit_chat_id: Option<u64>,
        cx: &gpui::App,
    ) -> Option<u64> {
        if let Some(cid) = explicit_chat_id.filter(|&c| c > 0) {
            return Some(cid);
        }
        let active_cid = self
            .stage
            .read(cx)
            .active_chat_id
            .or_else(|| self.sidebar.read(cx).active_chat_id);
        {
            let turns = self.bot_browser.active_local_turns.lock();
            if let Some(cid) = active_cid {
                if turns.keys().any(|(turn_cid, _)| *turn_cid == cid) {
                    return Some(cid);
                }
            }
            let distinct_cids: Vec<u64> = turns
                .keys()
                .map(|(turn_cid, _)| *turn_cid)
                .filter(|&cid| cid > 0)
                .collect::<std::collections::HashSet<_>>()
                .into_iter()
                .collect();
            if distinct_cids.len() == 1 {
                return Some(distinct_cids[0]);
            }
        }
        if let Some(cid) = active_cid.filter(|&c| c > 0) {
            if self.is_chat_bot(cid, cx) {
                return Some(cid);
            }
        }
        self.resolve_primary_fabushi_bot_chat_id(cx)
            .or_else(|| active_cid.filter(|&c| c > 0))
    }

    /// Inserts or updates a single [`MiniAppReviewAuthCard`] inline in `chat_id` and persists
    /// its latest snapshot locally to SQLite (strictly local, never synced to MTProto/cloud).
    pub fn upsert_miniapp_review_auth_card(
        &mut self,
        chat_id: u64,
        card: MiniAppReviewAuthCard,
        cx: &mut Context<Self>,
    ) {
        let card_id = card.card_id.clone();
        let draft_id = card.draft_id.clone();
        let ts = format_authoritative_timestamp(Some(card.created_at_ms));
        self.bot_browser
            .miniapp_review_cards
            .insert(draft_id, (chat_id, card.clone()));
        let local_msg_id = self.bot_browser.allocate_local_msg_id(&card_id, chat_id);
        self.stage.update(cx, |st, st_cx| {
            st.upsert_subagent_card(
                chat_id,
                local_msg_id,
                BotAssistCard::MiniAppReviewAuth(card),
                ts,
            );
            st_cx.notify();
        });
        self.persist_bot_assist_card_by_id(Some(chat_id), &card_id, cx);
        cx.notify();
    }

    /// Handles `DesktopMiniAppStudioEvent::ConsentRequested` by rendering an inline authorization
    /// card directly inside the chat timeline (NEVER popping up a modal window).
    #[allow(clippy::too_many_arguments)]
    pub fn handle_miniapp_consent_requested_in_chat(
        &mut self,
        draft_id: String,
        draft: SubmissionDraft,
        provider: ReviewQuotaProviderInfo,
        chat_id: Option<u64>,
        auto_publish: bool,
        reply: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
        cx: &mut Context<Self>,
    ) {
        // Decline any stale superseded pending consent so its awaiting future never hangs.
        if let Some(prev) = self.bot_browser.miniapp_studio_pending_consent.take() {
            prev.resolve(false);
        }
        let target_chat_id = self.resolve_miniapp_review_target_chat_id(chat_id, cx);
        let app_name = draft.manifest.name.clone();
        let card = MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider, auto_publish);

        self.bot_browser.miniapp_studio_pending_consent = Some(PendingMiniAppReviewConsent {
            draft_id,
            draft,
            provider,
            chat_id: target_chat_id,
            auto_publish,
            reply,
        });

        let is_zh = self.active_lang_id().starts_with("zh");
        if let Some(cid) = target_chat_id {
            self.upsert_miniapp_review_auth_card(cid, card, cx);
            let viewing_target_chat = self.active_panel == ActiveWorkspacePanel::Chats
                && self.stage.read(cx).active_chat_id == Some(cid);
            if !viewing_target_chat {
                let msg = if is_zh {
                    format!("「{app_name}」审核授权卡片已发至对话，点击授权即可自动审核上架")
                } else {
                    format!(
                        "Official Review card for '{app_name}' is ready in chat — tap Authorize to review & publish"
                    )
                };
                self.show_non_chat_toast(msg, 4_200, cx);
            }
        } else {
            let msg = if is_zh {
                format!("「{app_name}」等待确认本机 AI 额度，请打开 Fabushi 助手对话查看授权卡片")
            } else {
                format!("Open your Fabushi Bot chat to authorize Official Review for '{app_name}'")
            };
            self.show_non_chat_toast(msg, 4_500, cx);
        }
        cx.notify();
    }

    /// Streams one live [`ReviewProgressEvent`] into the matching inline chat review card.
    pub fn handle_miniapp_review_progress_in_chat(
        &mut self,
        chat_id_hint: Option<u64>,
        draft_id: &str,
        event: ReviewProgressEvent,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let should_reload_draft = matches!(
            event,
            ReviewProgressEvent::VerdictEnforced { .. }
                | ReviewProgressEvent::AttestationSigned { .. }
                | ReviewProgressEvent::Published { .. }
                | ReviewProgressEvent::ReviewFailed { .. }
        );
        let loaded_draft = self
            .ensure_miniapp_submission_service()
            .store()
            .get(draft_id)
            .ok()
            .flatten();

        let existing = self.bot_browser.miniapp_review_cards.get(draft_id).cloned();
        let (target_chat_id, mut card) = match existing {
            Some((cid, c)) => (cid, c),
            None => {
                // Only materialize a brand-new card on consent/active review/publish/failure events
                // (never spam cards for intermediate Stage-1 preflight passes before consent).
                let should_create = matches!(
                    event,
                    ReviewProgressEvent::AwaitingUserConsent { .. }
                        | ReviewProgressEvent::AiReviewStarted { .. }
                        | ReviewProgressEvent::PublishingStarted { .. }
                        | ReviewProgressEvent::Published { .. }
                        | ReviewProgressEvent::ReviewFailed { .. }
                );
                if !should_create {
                    return;
                }
                let Some(ref draft) = loaded_draft else {
                    return;
                };
                let Some(cid) = self.resolve_miniapp_review_target_chat_id(chat_id_hint, cx) else {
                    return;
                };
                let provider = self.resolve_miniapp_review_provider_info();
                let auto_publish = self
                    .bot_browser
                    .miniapp_studio_pending_consent
                    .as_ref()
                    .filter(|p| p.draft_id == draft_id)
                    .map(|p| p.auto_publish)
                    .unwrap_or(true);
                (
                    cid,
                    MiniAppReviewAuthCard::from_draft_for_consent(draft, &provider, auto_publish),
                )
            }
        };

        card.apply_progress(&event, is_zh);
        if should_reload_draft {
            if let Some(ref draft) = loaded_draft {
                card.apply_draft_snapshot(draft);
            }
        }
        self.upsert_miniapp_review_auth_card(target_chat_id, card, cx);
    }

    /// Updates the matching inline chat card to `Published` when Official App Store submission succeeds.
    pub fn handle_miniapp_store_published_in_chat(
        &mut self,
        response: &SubmitStoreAppResponse,
        cx: &mut Context<Self>,
    ) {
        let matched_key = self
            .bot_browser
            .miniapp_review_cards
            .iter()
            .filter(|(_, (_, c))| {
                c.app_id == response.app_id
                    || (!response.slug.is_empty() && c.slug == response.slug)
            })
            .max_by_key(|(_, (_, c))| {
                (
                    matches!(c.phase, MiniAppReviewCardPhase::Reviewing),
                    c.created_at_ms,
                )
            })
            .map(|(k, _)| k.clone());

        if let Some(key) = matched_key {
            if let Some((cid, mut card)) = self.bot_browser.miniapp_review_cards.get(&key).cloned()
            {
                card.apply_store_published(response);
                self.upsert_miniapp_review_auth_card(cid, card, cx);
            }
        }
    }

    /// Resolves a direct GPUI click on the inline authorization card (`授权` or `取消`).
    ///
    /// Security boundary: ONLY invoked from direct user GPUI button click handlers, never from LLM
    /// tool arguments. If the awaiting Bot oneshot is still live, records value-bound `ApproveOnce`
    /// and unblocks the Bot turn; if the Bot turn timed out or app restarted, seamlessly runs the
    /// headless review + auto-publish pipeline into the exact same inline card.
    pub fn handle_miniapp_review_card_consent(
        &mut self,
        card_id: String,
        draft_id: String,
        approved: bool,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let existing = self.find_miniapp_review_card(&draft_id, &card_id, cx);

        let matches_pending_bot = self
            .bot_browser
            .miniapp_studio_pending_consent
            .as_ref()
            .is_some_and(|p| p.draft_id == draft_id);

        if !approved {
            if matches_pending_bot {
                let _ = self.resolve_pending_miniapp_review_consent(false, cx);
            }
            if let Some((cid, mut card)) = existing {
                card.mark_cancelled(is_zh);
                self.upsert_miniapp_review_auth_card(cid, card, cx);
            }
            cx.notify();
            return;
        }

        // Prevent duplicate clicks while already actively reviewing/published.
        if let Some((_, ref card)) = existing {
            if matches!(
                card.phase,
                MiniAppReviewCardPhase::Reviewing | MiniAppReviewCardPhase::Published
            ) {
                return;
            }
        }

        if matches_pending_bot {
            if let Some((cid, mut card)) = existing.clone() {
                card.mark_review_authorized(is_zh);
                self.upsert_miniapp_review_auth_card(cid, card, cx);
            }
            match self.resolve_pending_miniapp_review_consent(true, cx) {
                Ok(true) => {
                    cx.notify();
                    return;
                }
                Ok(false) => {
                    // Bot tool's 300s wait expired right before the user clicked — gracefully run
                    // headless review + auto-publish so the click still succeeds seamlessly!
                    let chat_hint = existing.as_ref().map(|(cid, _)| *cid);
                    self.run_headless_miniapp_review_and_publish(draft_id, chat_hint, cx);
                    return;
                }
                Err(err) => {
                    if let Some((cid, mut card)) = existing {
                        card.phase = MiniAppReviewCardPhase::Failed;
                        card.error_message = Some(format_review_error_message_friendly(&err));
                        self.upsert_miniapp_review_auth_card(cid, card, cx);
                    }
                    cx.notify();
                    return;
                }
            }
        }

        // No active Bot oneshot (e.g., after timeout or restart) — run headless review + publish!
        let chat_hint = existing.as_ref().map(|(cid, _)| *cid);
        self.run_headless_miniapp_review_and_publish(draft_id, chat_hint, cx);
    }

    /// Rescans `~/.fabushi/miniapp-studio/*` for local Bot-created or SDK projects.
    pub fn miniapp_studio_scan_local_projects(&mut self, cx: &mut Context<Self>) {
        let projects = scan_local_miniapp_studio_projects();
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_publish_modal.studio_projects = projects;
            hcx.notify();
        });
    }

    /// Packs/installs a local project or `.fapp` into `DesktopFappHost` preview slot and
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
                    let _ = shell.launch_installed_fapp_offline_with_reload(&app_id, true, cx);
                    shell.show_toast(
                        format!("已在右侧面板打开「{name}」本地预览，可随时在聊天中继续提交审核"),
                        3_800,
                        cx,
                    );
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Packs (with persistent Ed25519 developer key) or loads a `.fapp` bundle and runs Stage-1 Preflight.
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
                        let raw_bytes = read_bounded_fapp_bytes(&target)?;
                        let hint = target.file_name().and_then(|n| n.to_str());
                        let is_plain = fabushi_harness::apps::extract_standard_archive(&raw_bytes, hint)
                            .map(|ex| !ex.had_integrity_or_signature)
                            .unwrap_or(false);
                        if is_plain {
                            let key_store = DeveloperSigningKeyStore::open_default()
                                .map_err(|e| format!("无法初始化开发者签名密钥库: {e}"))?;
                            let dev_key = key_store
                                .load_or_create_signing_key(&uid)
                                .map_err(|e| format!("无法加载开发者 Ed25519 密钥: {e}"))?;
                            let store_policy =
                                FappVerificationPolicy::default().allow_self_signed_community(true);
                            let normalized =
                                fabushi_harness::apps::normalize_plugin_archive_for_store_publish(
                                    &raw_bytes,
                                    hint,
                                    Some((dev_key.signing_key(), dev_key.key_id.as_str())),
                                    &store_policy,
                                )
                                .map_err(|e| format!("规范化插件压缩包失败: {e}"))?;
                            let out_file = write_staged_fapp_artifact(
                                &normalized.verified.manifest.slug,
                                &normalized.canonical_zip_bytes,
                            )?;
                            (
                                normalized.canonical_zip_bytes,
                                None,
                                Some(out_file),
                                AppSourceTrack::SdkUploaded,
                            )
                        } else {
                            (raw_bytes, None, Some(target), AppSourceTrack::SdkUploaded)
                        }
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

    /// Opens the native OS file picker to select ANY standard plugin archive (`.zip`, `.tar.gz`,
    /// `.tgz`, `.tar`, or legacy `.fapp`), inspects & validates it safely on a blocking thread,
    /// and stages a [`crate::views::content_hub::PendingPluginArchiveImport`] preview card.
    pub fn pick_and_inspect_plugin_archive(&mut self, cx: &mut Context<Self>) {
        if self.overlays.is_passcode_locked {
            return;
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        let prompt_title = if is_zh {
            "选择插件压缩包 (.zip / .tar.gz / .tgz / .tar)"
        } else {
            "Choose Plugin Archive (.zip / .tar.gz / .tgz / .tar)"
        };
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(gpui::SharedString::from(prompt_title)),
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = weak.update(app, |shell, cx| {
                        shell.inspect_plugin_archive_from_path(path, cx);
                    });
                }
            }
        })
        .detach();
    }

    /// Reads and inspects a selected plugin archive path without mutating disk, then displays an
    /// interactive preview & confirm card inside Marketplace → Plugins.
    pub fn inspect_plugin_archive_from_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        let tokio_handle = self.client.runtime().handle().clone();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("plugin.zip")
            .to_string();
        let source_path = path.to_string_lossy().into_owned();
        let is_zh = self.active_lang_id().starts_with("zh");

        // Navigate user to Marketplace -> Plugins so the preview card is immediately visible.
        self.content_hub.update(cx, |h, hcx| {
            h.plugin_archive_import_error = None;
            if h.active_section != ContentHubSection::Marketplace
                || h.marketplace.active_tab
                    != crate::views::content_hub::MarketplaceNavTab::Plugins
            {
                h.active_section = ContentHubSection::Marketplace;
                h.marketplace
                    .select_tab(crate::views::content_hub::MarketplaceNavTab::Plugins);
            }
            hcx.notify();
        });
        self.active_panel = ActiveWorkspacePanel::ContentHub(ContentHubSection::Marketplace);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let file_name_bg = file_name.clone();
            let res = tokio_handle
                .spawn_blocking(move || {
                    let bytes = read_bounded_fapp_bytes(&path)?;
                    let (_normalized, preview) = host
                        .inspect_standard_plugin_archive(&bytes, Some(&file_name_bg))
                        .map_err(|e| format!("{e}"))?;
                    Ok::<fabushi_harness::apps::PluginArchivePreviewReport, String>(preview)
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("解析插件压缩包任务异常: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok(preview) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.plugin_archive_import_error = None;
                            h.pending_plugin_archive_import = Some(
                                crate::views::content_hub::PendingPluginArchiveImport {
                                    source_path,
                                    file_name,
                                    preview,
                                    is_installing: false,
                                    error: None,
                                },
                            );
                            hcx.notify();
                        });
                    }
                    Err(err) => {
                        let friendly = if is_zh {
                            format!("无法解析插件压缩包「{file_name}」: {err}")
                        } else {
                            format!("Could not inspect plugin archive '{file_name}': {err}")
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            h.pending_plugin_archive_import = None;
                            h.plugin_archive_import_error = Some(friendly.clone());
                            hcx.notify();
                        });
                        shell.show_non_chat_toast(friendly, 3_600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Confirms installation (or store submission) of the currently staged
    /// [`crate::views::content_hub::PendingPluginArchiveImport`].
    pub fn confirm_import_plugin_archive(
        &mut self,
        publish_to_store: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(staged) = self
            .content_hub
            .read(cx)
            .pending_plugin_archive_import
            .clone()
        else {
            return;
        };
        if staged.is_installing {
            return;
        }
        let is_zh = self.active_lang_id().starts_with("zh");

        if publish_to_store {
            if !self.is_authenticated {
                let msg = if is_zh {
                    "请先登录 Fabushi 账号后再提交插件到商店（本地安装使用无需登录）"
                } else {
                    "Sign in to your Fabushi account to publish to the store (local install works offline)."
                };
                self.show_non_chat_toast(msg.to_string(), 3_200, cx);
                return;
            }
            self.content_hub.update(cx, |h, hcx| {
                h.pending_plugin_archive_import = None;
                h.plugin_archive_import_error = None;
                hcx.notify();
            });
            let prompt = if is_zh {
                format!(
                    "请帮我把本地插件压缩包 `{}`（{} v{}）完成预检并提交发布到 Fabushi 商店（支持私密发布免审核，或通过官方 AI 审核自动上架）。",
                    staged.source_path, staged.preview.name, staged.preview.version
                )
            } else {
                format!(
                    "Please run preflight and publish my local plugin archive `{}` ({} v{}) to the Fabushi Store (supports private publish or Official AI Review auto-publish).",
                    staged.source_path, staged.preview.name, staged.preview.version
                )
            };
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), true, cx);
            return;
        }

        // Local installation flow: mark busy, run transactional A/B install, activate bundled
        // Skills + MCP servers, sync contributions, and open the plugin tab immediately.
        self.content_hub.update(cx, |h, hcx| {
            if let Some(ref mut pending) = h.pending_plugin_archive_import {
                pending.is_installing = true;
                pending.error = None;
            }
            hcx.notify();
        });

        let host = self.ensure_fapp_host();
        let tokio_handle = self.client.runtime().handle().clone();
        let path = PathBuf::from(&staged.source_path);
        let file_name = staged.file_name.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn_blocking(move || {
                    let bytes = read_bounded_fapp_bytes(&path)?;
                    host.install_standard_plugin_archive_with_gate(
                        &bytes,
                        Some(&file_name),
                        true,
                    )
                    .map_err(|e| format!("{e}"))
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("安装插件压缩包任务异常: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    Ok(
                        crate::components::bots::fapp_host::DesktopStandardPluginInstallResult::PendingPermissionDiff(
                            gate,
                        ),
                    ) => {
                        shell.content_hub.update(cx, |h, hcx| {
                            h.pending_plugin_archive_import = None;
                            hcx.notify();
                        });
                        let msg = if is_zh {
                            format!("插件「{}」升级新增了权限，请在弹窗中确认后完成安装", gate.app_name)
                        } else {
                            format!(
                                "Plugin '{}' upgrade requests new permissions — review the prompt to approve.",
                                gate.app_name
                            )
                        };
                        shell.show_non_chat_toast(msg, 3_200, cx);
                    }
                    Ok(
                        crate::components::bots::fapp_host::DesktopStandardPluginInstallResult::Installed {
                            outcome,
                            normalized,
                        },
                    ) => {
                        let app_id = outcome.record.app_id.clone();
                        let app_name = outcome.record.name.clone();
                        let plugin_slug = normalized.verified.manifest.slug.clone();

                        // 1. Install all discovered SKILL.md assets into ~/.fabushi/skills and active bot.
                        let mut skills_installed = 0usize;
                        for sk in &normalized.discovered_skills {
                            if shell.bot_fusion_install_skill_markdown(
                                sk.slug.clone(),
                                sk.title.clone(),
                                sk.description.clone(),
                                sk.content.clone(),
                                cx,
                            ) {
                                skills_installed += 1;
                            }
                        }

                        // 2. Register all discovered MCP servers into local Fabushi runtime.
                        let mut mcp_installed = 0usize;
                        if !normalized.discovered_mcp_servers.is_empty() {
                            if let Some(rt) = shell.ensure_native_openbot_runtime() {
                                for mcp_spec in &normalized.discovered_mcp_servers {
                                    let cfg = mcp_spec.to_marketplace_config(&plugin_slug);
                                    if rt.save_server(cfg.clone()).is_ok() {
                                        mcp_installed += 1;
                                        let now_ms = chrono::Utc::now().timestamp_millis();
                                        let is_local = matches!(
                                            cfg.transport,
                                            fabushi_harness::marketplace::McpTransport::Stdio
                                        ) || mcp_spec.requires_local_execution;
                                        let mut meta = std::collections::BTreeMap::new();
                                        meta.insert("plugin_app_id".to_string(), app_id.clone());
                                        meta.insert("plugin_slug".to_string(), plugin_slug.clone());
                                        if is_local {
                                            meta.insert(
                                                "local_only".to_string(),
                                                "true".to_string(),
                                            );
                                        }
                                        let transport_str = match cfg.transport {
                                            fabushi_harness::marketplace::McpTransport::Stdio => {
                                                "stdio"
                                            }
                                            fabushi_harness::marketplace::McpTransport::Http
                                            | fabushi_harness::marketplace::McpTransport::Sse
                                                if is_local =>
                                            {
                                                "local_http"
                                            }
                                            fabushi_harness::marketplace::McpTransport::Sse => {
                                                "sse"
                                            }
                                            fabushi_harness::marketplace::McpTransport::Http => {
                                                "http"
                                            }
                                        };
                                        let dto = gpui_telegram_proto::marketplace::MarketplaceConnectionDto {
                                            app_id: format!(
                                                "plugin-mcp:{plugin_slug}:{}",
                                                mcp_spec.name
                                            ),
                                            kind: "custom".to_string(),
                                            name: cfg.name.clone(),
                                            status: "connected".to_string(),
                                            account_label: cfg
                                                .url
                                                .clone()
                                                .or_else(|| cfg.command.clone()),
                                            endpoint: cfg
                                                .url
                                                .clone()
                                                .or_else(|| cfg.command.clone()),
                                            transport: transport_str.to_string(),
                                            mcp_server_id: Some(format!("custom_mcp_{}", cfg.id)),
                                            discovered_tools: Vec::new(),
                                            last_error: None,
                                            metadata: meta,
                                            connected_at_ms: now_ms,
                                            verified_at_ms: Some(now_ms),
                                        };
                                        let _ = rt.upsert_local_connection(dto);
                                    }
                                }
                            }
                            if mcp_installed > 0 {
                                shell.sync_marketplace_connections_to_local_fabushi(cx);
                            }
                        }

                        shell.content_hub.update(cx, |h, hcx| {
                            h.pending_plugin_archive_import = None;
                            h.plugin_archive_import_error = None;
                            hcx.notify();
                        });
                        shell.sync_fapp_contributions(cx);
                        let _ = shell.launch_installed_fapp_offline_with_reload(&app_id, true, cx);

                        let summary = if is_zh {
                            match (skills_installed, mcp_installed) {
                                (0, 0) => format!("已安装并启动插件「{app_name}」"),
                                (s, 0) => format!("已安装插件「{app_name}」（已自动导入 {s} 个技能）"),
                                (0, m) => format!("已安装插件「{app_name}」（已自动接入 {m} 个 MCP 服务）"),
                                (s, m) => format!(
                                    "已安装插件「{app_name}」（已导入 {s} 个技能 + {m} 个 MCP 服务）"
                                ),
                            }
                        } else {
                            match (skills_installed, mcp_installed) {
                                (0, 0) => format!("Installed & launched plugin '{app_name}'"),
                                (s, 0) => format!(
                                    "Installed plugin '{app_name}' (+ {s} skill(s) activated)"
                                ),
                                (0, m) => format!(
                                    "Installed plugin '{app_name}' (+ {m} MCP server(s) registered)"
                                ),
                                (s, m) => format!(
                                    "Installed plugin '{app_name}' (+ {s} skill(s), {m} MCP server(s))"
                                ),
                            }
                        };
                        shell.show_non_chat_toast(summary, 3_600, cx);
                    }
                    Err(err) => {
                        let friendly = if is_zh {
                            format!("安装插件失败: {err}")
                        } else {
                            format!("Failed to install plugin: {err}")
                        };
                        shell.content_hub.update(cx, |h, hcx| {
                            if let Some(ref mut pending) = h.pending_plugin_archive_import {
                                pending.is_installing = false;
                                pending.error = Some(friendly.clone());
                            } else {
                                h.plugin_archive_import_error = Some(friendly.clone());
                            }
                            hcx.notify();
                        });
                        shell.show_non_chat_toast(friendly, 3_600, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles「重试审核」/「重试上架」/「重新审核上架」on an inline chat review card.
    pub fn handle_miniapp_review_card_retry(
        &mut self,
        card_id: String,
        draft_id: String,
        cx: &mut Context<Self>,
    ) {
        let existing = self.find_miniapp_review_card(&draft_id, &card_id, cx);
        // Prevent rapid double-click while already actively reviewing or published.
        if let Some((_, ref card)) = existing {
            if matches!(
                card.phase,
                MiniAppReviewCardPhase::Reviewing | MiniAppReviewCardPhase::Published
            ) {
                return;
            }
        }
        let matches_pending_bot = self
            .bot_browser
            .miniapp_studio_pending_consent
            .as_ref()
            .is_some_and(|p| p.draft_id == draft_id);
        if matches_pending_bot {
            self.handle_miniapp_review_card_consent(card_id, draft_id, true, cx);
            return;
        }
        let chat_hint = existing.map(|(cid, _)| cid);
        self.run_headless_miniapp_review_and_publish(draft_id, chat_hint, cx);
    }

    /// Headless Official Local AI Review + Auto-Publish pipeline invoked strictly on direct GPUI
    /// user click when no live Bot oneshot is awaiting (retry / post-timeout / post-restart).
    /// Streams every step & final outcome directly into the inline chat card — zero modals!
    pub fn run_headless_miniapp_review_and_publish(
        &mut self,
        draft_id: String,
        chat_id_hint: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let svc = self.ensure_miniapp_submission_service();
        let target_chat_id = self.resolve_miniapp_review_target_chat_id(chat_id_hint, cx);

        // Recover stale AiReviewing status if a prior review task was interrupted.
        let mut draft = match svc.store().get(&draft_id) {
            Ok(Some(d)) => d,
            Ok(None) => {
                let err = if is_zh {
                    "未找到对应的审核草稿，请重新让 AI 助手发起提交审核。".to_string()
                } else {
                    "Submission draft not found; ask the AI assistant to prepare it again."
                        .to_string()
                };
                self.mark_miniapp_card_failed(&draft_id, target_chat_id, err, None, cx);
                return;
            }
            Err(err) => {
                self.mark_miniapp_card_failed(
                    &draft_id,
                    target_chat_id,
                    format_review_error_message_friendly(&err.to_string()),
                    None,
                    cx,
                );
                return;
            }
        };

        let provider_info = self.resolve_miniapp_review_provider_info();
        if matches!(
            draft.status,
            SubmissionStatus::Published | SubmissionStatus::PendingAdminReview
        ) {
            if let Some(cid) = target_chat_id {
                let mut card = self
                    .bot_browser
                    .miniapp_review_cards
                    .get(&draft_id)
                    .map(|(_, c)| c.clone())
                    .unwrap_or_else(|| {
                        MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider_info, true)
                    });
                card.update_provider(&provider_info);
                card.apply_draft_snapshot(&draft);
                self.upsert_miniapp_review_auth_card(cid, card, cx);
            }
            return;
        }

        if draft.status == SubmissionStatus::AiReviewing {
            if let Ok(recovered) = svc.recover_interrupted_review(&draft_id) {
                draft = recovered;
            }
        }

        let (target_channel, target_visibility, source_rev_id) = {
            let m = &self.content_hub.read(cx).miniapp_publish_modal;
            (
                m.pending_publish_channel,
                m.pending_publish_visibility,
                m.pending_source_rev_id.clone(),
            )
        };
        let is_private_publish = target_visibility.is_private();

        let already_approved = draft.status == SubmissionStatus::ReviewApproved
            && draft
                .attestation
                .as_ref()
                .is_some_and(|a| a.verdict.decision == ReviewDecision::Approve);

        // Ensure card exists in chat and reflects latest provider info.
        if let Some(cid) = target_chat_id {
            let mut card = self
                .bot_browser
                .miniapp_review_cards
                .get(&draft_id)
                .map(|(_, c)| c.clone())
                .unwrap_or_else(|| {
                    MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider_info, true)
                });
            card.update_provider(&provider_info);
            card.auto_publish = true;
            if already_approved || is_private_publish {
                card.apply_progress(
                    &ReviewProgressEvent::PublishingStarted {
                        draft_id: draft.draft_id.clone(),
                    },
                    is_zh,
                );
            } else {
                card.mark_review_authorized(is_zh);
            }
            self.upsert_miniapp_review_auth_card(cid, card, cx);
        }

        let client = Arc::clone(&self.client);
        let bridge_opt = self.bot_browser.miniapp_studio_bridge.clone();
        let tokio_handle = self.client.runtime().handle().clone();

        // Fast-path A: Private publish (`仅自己可见 · 免审核`) bypasses local AI review &
        // AI provider configuration completely while preserving manifest/SSRF/package checks.
        if is_private_publish {
            let draft_for_private = draft.clone();
            let draft_id_sub = draft.draft_id.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let submit_join = tokio_handle
                    .spawn(async move {
                        let req = build_private_exempt_submit_request(
                            &draft_for_private,
                            target_channel,
                            source_rev_id,
                        )?;
                        let resp = if let Some(ref bridge) = bridge_opt {
                            MiniAppStudioHostBridge::submit_to_official_store(bridge.as_ref(), &req)
                                .await?
                        } else {
                            client
                                .submit_fapp_store_submission(&req)
                                .await
                                .map_err(|e| format!("私密保存小程序失败: {e}"))?
                        };
                        let next_status = if resp.status.eq_ignore_ascii_case("published")
                            || resp.status.eq_ignore_ascii_case("approved")
                            || resp.status.eq_ignore_ascii_case("private")
                            || resp.status.eq_ignore_ascii_case("private_exempt")
                        {
                            SubmissionStatus::Published
                        } else {
                            SubmissionStatus::ReviewChangesRequested
                        };
                        let _ = svc.mark_submission_outcome(
                            &draft_id_sub,
                            next_status,
                            Some(resp.audit_id.clone()),
                            None,
                        );
                        Ok::<SubmitStoreAppResponse, String>(resp)
                    })
                    .await;
                let outcome = match submit_join {
                    Ok(inner) => inner,
                    Err(e) => Err(format!("私密发布任务异常中断: {e}")),
                };
                let _ = weak.update(app, |shell, cx| {
                    match outcome {
                        Ok(resp) => {
                            shell.handle_miniapp_store_published_in_chat(&resp, cx);
                            shell.sync_fapp_contributions(cx);
                            shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                        }
                        Err(err) => {
                            shell.mark_miniapp_card_failed(
                                &draft_id,
                                target_chat_id,
                                format_review_error_message_friendly(&err),
                                Some(true),
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        // Fast-path B: already passed Official AI Review & signed attestation; only retry store upload
        // with ZERO additional AI quota spent!
        if already_approved {
            let draft_id_sub = draft.draft_id.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let submit_join = tokio_handle
                    .spawn(async move {
                        let payload = svc
                            .get_approved_submission_payload(&draft_id_sub)
                            .map_err(|e| format!("审核证明校验失败: {e}"))?;
                        let mut req = approved_payload_to_submit_request(&payload)?;
                        req.visibility = target_visibility;
                        let resp = if let Some(ref bridge) = bridge_opt {
                            MiniAppStudioHostBridge::submit_to_official_store(bridge.as_ref(), &req)
                                .await?
                        } else {
                            client
                                .submit_fapp_store_submission(&req)
                                .await
                                .map_err(|e| format!("提交官方应用商店失败: {e}"))?
                        };
                        let next_status = if resp.status.eq_ignore_ascii_case("published")
                            || resp.status.eq_ignore_ascii_case("approved")
                            || resp.status.eq_ignore_ascii_case("private")
                            || resp.status.eq_ignore_ascii_case("private_exempt")
                        {
                            SubmissionStatus::Published
                        } else {
                            SubmissionStatus::ReviewChangesRequested
                        };
                        let _ = svc.mark_submission_outcome(
                            &draft_id_sub,
                            next_status,
                            Some(resp.audit_id.clone()),
                            None,
                        );
                        Ok::<SubmitStoreAppResponse, String>(resp)
                    })
                    .await;
                let outcome = match submit_join {
                    Ok(inner) => inner,
                    Err(e) => Err(format!("上架任务异常中断: {e}")),
                };
                let _ = weak.update(app, |shell, cx| {
                    match outcome {
                        Ok(resp) => {
                            shell.handle_miniapp_store_published_in_chat(&resp, cx);
                            shell.sync_fapp_contributions(cx);
                            shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                        }
                        Err(err) => {
                            shell.mark_miniapp_card_failed(
                                &draft_id,
                                target_chat_id,
                                format_review_error_message_friendly(&err),
                                Some(true),
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        // Full headless review + auto-publish path (requires real local AI provider).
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
                        "尚未配置可用的本机 AI 模型，请先前往设置配置。".to_string()
                    }))
                } else {
                    Ok(Arc::new(HermesAppReviewAiDriver::new(router)))
                }
            } else {
                Err("本机 AI 助手尚未初始化，请先在设置中配置 AI 模型。".to_string())
            };

        let driver = match driver_res {
            Ok(d) => d,
            Err(err) => {
                self.mark_miniapp_card_failed(
                    &draft_id,
                    target_chat_id,
                    format_review_error_message_friendly(&err),
                    Some(false),
                    cx,
                );
                return;
            }
        };

        // Record strict single-use value-bound `ApproveOnce` consent for this exact user click.
        let consent_session = review_consent_session_id(&draft.draft_id);
        if let Err(err) = svc.issue_review_consent_request(&consent_session, &draft.draft_id) {
            self.mark_miniapp_card_failed(
                &draft_id,
                target_chat_id,
                format_review_error_message_friendly(&err.to_string()),
                Some(false),
                cx,
            );
            return;
        }
        if let Err(err) =
            svc.confirm_review_consent(&consent_session, &draft.draft_id, &draft.content_sha256)
        {
            self.mark_miniapp_card_failed(
                &draft_id,
                target_chat_id,
                format_review_error_message_friendly(&err.to_string()),
                Some(false),
                cx,
            );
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

        self.handle_miniapp_review_progress_in_chat(
            target_chat_id,
            &draft.draft_id,
            ReviewProgressEvent::AiReviewStarted {
                rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
                content_sha256: draft.content_sha256.clone(),
            },
            cx,
        );

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let draft_id_inner = draft.draft_id.clone();
            let draft_for_review = draft.clone();
            let svc_review = Arc::clone(&svc);
            let bridge_progress = bridge_opt.clone();
            let progress_chat_id = target_chat_id.map(|c| c as i64);
            let review_join = tokio_handle
                .spawn(async move {
                    let key_store = DeveloperSigningKeyStore::open_default()
                        .map_err(|e| format!("开发者签名密钥库不可用: {e}"))?;
                    let dev_key = key_store
                        .load_or_create_signing_key(&uid)
                        .map_err(|e| format!("无法加载开发者 Ed25519 密钥: {e}"))?;
                    let fapp_bytes: Option<Vec<u8>> =
                        if draft_for_review.distribution_kind == HarnessDistributionKind::FappBundle
                        {
                            let path = draft_for_review.fapp_path.as_ref().ok_or_else(|| {
                                "草稿缺少已打包的 .fapp 文件路径，请让 AI 重新打包预检。"
                                    .to_string()
                            })?;
                            Some(read_bounded_fapp_bytes(path)?)
                        } else {
                            None
                        };
                    let policy = FappVerificationPolicy::default().allow_self_signed_community(true);
                    let progress_draft_id = draft_id_inner.clone();
                    svc_review
                        .run_official_review_for_draft_with_progress(
                            &consent_session,
                            &draft_id_inner,
                            driver.as_ref(),
                            dev_key.signing_key(),
                            env!("CARGO_PKG_VERSION"),
                            fapp_bytes.as_deref(),
                            Some(&policy),
                            live_inspection.as_ref(),
                            move |ev| {
                                if let Some(ref bridge) = bridge_progress {
                                    MiniAppStudioHostBridge::notify_review_progress_in_chat(
                                        bridge.as_ref(),
                                        progress_chat_id,
                                        &progress_draft_id,
                                        &ev,
                                    );
                                }
                            },
                        )
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;

            let reviewed_draft = match review_join {
                Ok(Ok(d)) => d,
                Ok(Err(err)) => {
                    let _ = weak.update(app, |shell, cx| {
                        shell.mark_miniapp_card_failed(
                            &draft_id,
                            target_chat_id,
                            format_review_error_message_friendly(&err),
                            Some(false),
                            cx,
                        );
                    });
                    return;
                }
                Err(e) => {
                    let _ = weak.update(app, |shell, cx| {
                        shell.mark_miniapp_card_failed(
                            &draft_id,
                            target_chat_id,
                            format_review_error_message_friendly(&e.to_string()),
                            Some(false),
                            cx,
                        );
                    });
                    return;
                }
            };

            let is_approved = reviewed_draft
                .attestation
                .as_ref()
                .is_some_and(|a| a.verdict.decision == ReviewDecision::Approve);

            let _ = weak.update(app, |shell, cx| {
                if let Some(ref att) = reviewed_draft.attestation {
                    shell.handle_miniapp_review_progress_in_chat(
                        target_chat_id,
                        &reviewed_draft.draft_id,
                        ReviewProgressEvent::VerdictEnforced {
                            decision: att.verdict.decision,
                            overall_score: att.verdict.overall_score,
                            blocking_issues: att.verdict.blocking_issues.len(),
                        },
                        cx,
                    );
                    shell.handle_miniapp_review_progress_in_chat(
                        target_chat_id,
                        &reviewed_draft.draft_id,
                        ReviewProgressEvent::AttestationSigned {
                            publisher_public_key_hex: att.publisher_public_key_hex.clone(),
                            reviewed_at: att.reviewed_at.clone(),
                        },
                        cx,
                    );
                }
                if is_approved {
                    shell.handle_miniapp_review_progress_in_chat(
                        target_chat_id,
                        &reviewed_draft.draft_id,
                        ReviewProgressEvent::PublishingStarted {
                            draft_id: reviewed_draft.draft_id.clone(),
                        },
                        cx,
                    );
                }
            });

            if !is_approved {
                return;
            }

            // Auto-publish approved payload to Official Fabushi App Store Server.
            let svc_submit = Arc::clone(&svc);
            let draft_id_sub = reviewed_draft.draft_id.clone();
            let draft_project_dir = reviewed_draft.project_dir.clone();
            let submit_join = tokio_handle
                .spawn(async move {
                    let payload = svc_submit
                        .get_approved_submission_payload(&draft_id_sub)
                        .map_err(|e| format!("审核证明校验失败: {e}"))?;
                    let mut req = approved_payload_to_submit_request(&payload)?;
                    req.channel = Some(target_channel.as_str().to_string());
                    req.visibility = target_visibility;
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
                            .map_err(|e| format!("提交官方应用商店失败: {e}"))?;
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
                    let next_status = if resp.status.eq_ignore_ascii_case("published")
                        || resp.status.eq_ignore_ascii_case("approved")
                        || resp.status.eq_ignore_ascii_case("private")
                        || resp.status.eq_ignore_ascii_case("private_exempt")
                    {
                        SubmissionStatus::Published
                    } else {
                        SubmissionStatus::ReviewChangesRequested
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
                Err(e) => Err(format!("上架任务异常中断: {e}")),
            };

            let _ = weak.update(app, |shell, cx| {
                match submit_res {
                    Ok(resp) => {
                        shell.handle_miniapp_store_published_in_chat(&resp, cx);
                        shell.sync_fapp_contributions(cx);
                        shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                    }
                    Err(err) => {
                        let _ = svc.mark_submission_outcome(
                            &reviewed_draft.draft_id,
                            SubmissionStatus::ReviewApproved,
                            None,
                            Some(err.clone()),
                        );
                        shell.mark_miniapp_card_failed(
                            &reviewed_draft.draft_id,
                            target_chat_id,
                            format_review_error_message_friendly(&err),
                            Some(true),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Sends a structured 1-click auto-fix request directly into the card's chat so the Bot fixes
    /// findings and re-submits without any manual copy/paste or form editing.
    pub fn handle_miniapp_review_card_ask_bot_fix(
        &mut self,
        card_id: String,
        draft_id: String,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let target_chat_id = self
            .find_miniapp_review_card(&draft_id, &card_id, cx)
            .map(|(cid, _)| cid)
            .or_else(|| self.resolve_miniapp_review_target_chat_id(None, cx));

        let prompt = if let Ok(Some(draft)) =
            self.ensure_miniapp_submission_service().store().get(&draft_id)
        {
            build_bot_fix_prompt_for_draft(&draft, is_zh)
        } else if is_zh {
            format!("请帮我修复审核草稿 `{draft_id}` 遇到的问题，修复后重新发起官方 AI 审核并上架。")
        } else {
            format!(
                "Please fix the review issues for draft `{draft_id}` and re-run Official AI Review + auto-publish."
            )
        };

        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);
        if let Some(cid) = target_chat_id {
            if self.active_panel != ActiveWorkspacePanel::Chats
                || self.stage.read(cx).active_chat_id != Some(cid)
            {
                self.open_or_select_chat(cid, None, true, cx);
            }
            self.sync_apple_sidebar_to_active_panel(cx);
            self.send_rich_text_options(prompt, false, None, cx);
        } else {
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
        }
        cx.notify();
    }

    /// Routes App Store & Marketplace「+ 发布小程序」/「我的发布」buttons directly into
    /// the Fabushi Bot chat (zero popup modals!).
    pub fn miniapp_studio_open_chat_publish_flow(
        &mut self,
        initial_tab: MiniAppStudioTab,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.is_passcode_locked {
            return;
        }
        let is_zh = self.active_lang_id().starts_with("zh");
        match initial_tab {
            MiniAppStudioTab::MySubmissions => {
                let prompt = default_bot_my_submissions_prompt(is_zh);
                self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), true, cx);
            }
            MiniAppStudioTab::FappPackage => {
                let prompt = default_bot_cocreate_prompt(is_zh);
                self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
            }
            MiniAppStudioTab::Website => {
                let prompt = default_bot_publish_prompt(is_zh);
                self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
                let hint = if is_zh {
                    "在聊天中输入网址或想法，AI 将全程帮你完成打包、审核与上架"
                } else {
                    "Send a website URL or app idea in chat — AI handles preflight, review & publishing"
                };
                self.show_non_chat_toast(hint.to_string(), 3_400, cx);
            }
        }
    }

    /// Opens the MiniApp creation flow pre-configured with `category = "game"` so users and Bots
    /// author playable HTML5 Canvas games as first-class Fabushi MiniApps (`动态 -> 游戏`).
    pub fn miniapp_studio_open_game_creation_flow(&mut self, cx: &mut Context<Self>) {
        if self.overlays.is_passcode_locked {
            return;
        }
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_publish_modal.select_quick_category("game");
            hcx.notify();
        });
        let is_zh = self.active_lang_id().starts_with("zh");
        let prompt = if is_zh {
            "帮我创建一个分类为 game（游戏）的 Fabushi 游戏小程序：先用 miniapp_scaffold_project(category=\"game\") 初始化 HTML5 Canvas 游戏项目，再帮我完善可玩的游戏玩法并通过 miniapp_preview_install 安装预览，让我可以在「动态 -> 游戏」中直接游玩。"
                .to_string()
        } else {
            "Help me create a Fabushi Game MiniApp with category=\"game\": scaffold an HTML5 Canvas game via miniapp_scaffold_project(category=\"game\"), customize the gameplay, and install a live preview via miniapp_preview_install so it appears in Moments -> Games."
                .to_string()
        };
        self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
    }

    /// Switches to the primary Fabushi Bot chat and either sends `prompt` immediately (`auto_send`)
    /// or pre-fills & focuses the composer for 1-step conversational publishing.
    pub fn miniapp_studio_open_bot_chat_with_prompt(
        &mut self,
        prompt: Option<String>,
        auto_send: bool,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let text = prompt.unwrap_or_else(|| default_bot_publish_prompt(is_zh));
        self.leave_workspace_modal_panel_for_hub(cx);
        self.dismiss_transient_popovers_for_hub(cx);

        let target_chat_id = self.resolve_primary_fabushi_bot_chat_id(cx);
        if let Some(cid) = target_chat_id {
            self.open_or_select_chat(cid, None, true, cx);
            self.sync_apple_sidebar_to_active_panel(cx);
            if auto_send {
                self.send_rich_text_options(text, false, None, cx);
                cx.notify();
                return;
            }
        } else {
            self.active_panel = ActiveWorkspacePanel::Chats;
            self.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
            self.sync_apple_sidebar_to_active_panel(cx);
        }

        let focus_composer = self.can_focus_chat_composer(cx);
        self.composer.update(cx, |c, ccx| {
            c.set_text(text);
            c.sync_autocomplete();
            c.is_input_focused = focus_composer;
            ccx.notify();
        });
        cx.notify();
    }

    /// Navigates straight to the App Store catalog and refreshes latest published MiniApps.
    pub fn miniapp_studio_open_app_store(&mut self, cx: &mut Context<Self>) {
        self.select_apple_sidebar_section(
            AppleSidebarSection::from_content_hub_section(ContentHubSection::AppStore),
            cx,
        );
        self.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
    }

    /// Navigates directly to Settings -> AI Providers so the user can configure a real model.
    pub fn miniapp_studio_open_settings_providers(&mut self, cx: &mut Context<Self>) {
        self.navigate_settings_to(SettingsSectionType::AiProviders, cx);
    }

    pub fn miniapp_studio_copy_text(&mut self, text: String, label: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let msg = if self.active_lang_id().starts_with("zh") {
            "已复制到剪贴板".to_string()
        } else {
            format!("Copied {label}")
        };
        self.show_non_chat_toast(msg, 2_000, cx);
    }

    /// Refreshes local drafts and authenticated user's Official App Store submissions.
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

    /// Unpublishes or republishes an existing store submission owned by the user.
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

    /// Launches a newly published Store MiniApp directly into the right-sidebar `SidePanelMiniAppTab`
    /// (fetches latest catalog item if not yet cached).
    pub fn miniapp_studio_open_published_app(
        &mut self,
        app_id: String,
        slug: String,
        cx: &mut Context<Self>,
    ) {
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
                .spawn(async move {
                    client
                        .list_fapp_catalog(&query)
                        .await
                        .map_err(|e| e.to_string())
                })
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

    /// Opens the unified Reporter-Quota Content Reporting modal for a published Store MiniApp.
    pub fn miniapp_studio_report_app(
        &mut self,
        app_id: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        self.open_content_report_modal(ModerationContentDomain::MiniApp, app_id, name, cx);
    }

    fn find_miniapp_review_card(
        &self,
        draft_id: &str,
        card_id: &str,
        cx: &gpui::App,
    ) -> Option<(u64, MiniAppReviewAuthCard)> {
        if let Some(entry) = self.bot_browser.miniapp_review_cards.get(draft_id) {
            return Some(entry.clone());
        }
        let (cid, msg) = self.stage.read(cx).find_bot_assist_card_message(None, card_id)?;
        if let crate::views::stage::cards::MessageContent::LocalBotAssistCard(ref model) =
            msg.content
        {
            if let Some(BotAssistCard::MiniAppReviewAuth(ref card)) = model.subagent_card {
                return Some((cid, card.clone()));
            }
        }
        None
    }

    fn mark_miniapp_card_failed(
        &mut self,
        draft_id: &str,
        chat_id_hint: Option<u64>,
        friendly_error: String,
        approved_awaiting_upload: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let provider_info = self.resolve_miniapp_review_provider_info();
        let card_id = MiniAppReviewAuthCard::card_id_for_draft(draft_id);
        let existing = self.find_miniapp_review_card(draft_id, &card_id, cx);
        let Some((cid, mut card)) = existing.or_else(|| {
            let cid = self.resolve_miniapp_review_target_chat_id(chat_id_hint, cx)?;
            let draft = self
                .ensure_miniapp_submission_service()
                .store()
                .get(draft_id)
                .ok()
                .flatten()?;
            Some((
                cid,
                MiniAppReviewAuthCard::from_draft_for_consent(&draft, &provider_info, true),
            ))
        }) else {
            self.show_non_chat_toast(friendly_error, 4_000, cx);
            return;
        };
        card.update_provider(&provider_info);
        card.phase = MiniAppReviewCardPhase::Failed;
        card.is_publishing_step = false;
        card.error_message = Some(friendly_error);
        if let Some(flag) = approved_awaiting_upload {
            card.approved_awaiting_upload = flag;
        }
        self.upsert_miniapp_review_auth_card(cid, card, cx);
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
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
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
            self.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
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
                        shell.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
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
        if !self.require_auth_or_prompt_login(
            "登录后即可 Fork 并二创商店小程序",
            "Sign in to Fork & Remix store MiniApps",
            cx,
        ) {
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
                        shell.miniapp_studio_open_bot_chat_with_prompt(Some(prompt), false, cx);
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

    /// Saves a private Personal Web Shortcut locally via Layer-1 `FabushiHostedAppInstaller`
    /// (and syncs to server `PUT /api/v1/fabushi/apps/shortcuts/{id}` when authenticated).
    /// Private shortcuts NEVER enter the public Fabushi App Store.
    pub fn miniapp_studio_save_personal_web_shortcut(
        &mut self,
        url: String,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_zh = self.active_lang_id().starts_with("zh");
        let normalized = match fabushi_harness::apps::normalize_public_https_url(&url) {
            Ok(n) => n,
            Err(err) => {
                let msg = if is_zh {
                    format!("请输入有效的公开 HTTPS 网址: {err}")
                } else {
                    format!("Please enter a valid public HTTPS URL: {err}")
                };
                self.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.shortcut_saving = false;
                    h.miniapp_gov.shortcut_error = Some(msg);
                    hcx.notify();
                });
                cx.notify();
                return;
            }
        };

        let (app_id, slug) = fabushi_harness::apps::derive_third_party_app_id(&normalized.host);
        let clean_title = title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| normalized.host.clone());
        let attribution = if is_zh {
            format!("个人网页快捷方式 · {} · 仅自己可见", normalized.host)
        } else {
            format!("Personal Web Shortcut · {} · Private", normalized.host)
        };
        let manifest = fabushi_harness::apps::FabushiAppManifestV1 {
            schema: fabushi_harness::apps::FABUSHI_APP_SCHEMA_V1.to_string(),
            id: app_id.clone(),
            slug: slug.clone(),
            name: clean_title.clone(),
            version: "1.0.0".to_string(),
            description: attribution.clone(),
            author: fabushi_harness::apps::AppAuthorSpec {
                name: normalized.host.clone(),
                url: Some(normalized.canonical_origin.clone()),
                public_key_id: None,
                creator_bot_user_id: None,
            },
            icon_emoji: Some("🌐".to_string()),
            category: "tool".to_string(),
            trust_tier: fabushi_harness::apps::AppTrustTier::Community,
            platforms: vec![
                fabushi_harness::apps::AppPlatform::Desktop,
                fabushi_harness::apps::AppPlatform::Web,
            ],
            distribution_kind: HarnessDistributionKind::HostedUrl,
            hosted_web: Some(fabushi_harness::apps::HostedWebAppSpec {
                launch_url: normalized.normalized_url.clone(),
                canonical_origin: normalized.canonical_origin.clone(),
                allowed_nav_origins: vec![normalized.canonical_origin.clone()],
                ownership_mode: fabushi_harness::apps::HostedWebOwnershipMode::ThirdPartyDirectory,
                attribution_text: attribution.clone(),
                bridge_injection: fabushi_harness::apps::HostedWebBridgeMode::None,
                ..Default::default()
            }),
            ..Default::default()
        };

        let host = self.ensure_fapp_host();
        if let Err(err) = host.install_hosted_url_app(&manifest) {
            let msg = if is_zh {
                format!("保存个人快捷方式失败: {err}")
            } else {
                format!("Failed to save personal shortcut: {err}")
            };
            self.content_hub.update(cx, |h, hcx| {
                h.miniapp_gov.shortcut_saving = false;
                h.miniapp_gov.shortcut_error = Some(msg);
                hcx.notify();
            });
            cx.notify();
            return;
        }

        self.sync_fapp_contributions(cx);
        let ok_msg = if is_zh {
            format!("已保存个人网页快捷方式「{clean_title}」（仅自己可见）")
        } else {
            format!("Saved personal web shortcut '{clean_title}' (private)")
        };
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_gov.shortcut_saving = false;
            h.miniapp_gov.shortcut_error = None;
            h.miniapp_gov.shortcut_notice = Some(ok_msg.clone());
            h.miniapp_gov.shortcut_url.clear();
            h.miniapp_gov.shortcut_title.clear();
            hcx.notify();
        });
        self.show_non_chat_toast(ok_msg, 3_000, cx);

        // Best-effort private cloud sync when authenticated.
        if self.is_authenticated {
            let client = Arc::clone(&self.client);
            let tokio_handle = self.client.runtime().handle().clone();
            let shortcut_id = slug;
            let req = gpui_telegram_proto::miniapp_package_contracts::UpsertPersonalWebShortcutRequest {
                shortcut_id: Some(shortcut_id.clone()),
                title: clean_title,
                url: normalized.normalized_url,
                icon_url: None,
                icon_emoji: Some("🌐".to_string()),
                category: Some("tool".to_string()),
                description: Some(attribution),
                pinned: Some(false),
            };
            cx.spawn(async move |_weak: WeakEntity<Self>, _app: &mut AsyncApp| {
                let _ = tokio_handle
                    .spawn(async move {
                        let _ = client.upsert_personal_web_shortcut(&shortcut_id, &req).await;
                    })
                    .await;
            })
            .detach();
        }
        cx.notify();
    }

    /// Refreshes both My Submissions and My Verified Domains for the inline governance panel.
    pub fn miniapp_studio_refresh_submissions_and_domains(&mut self, cx: &mut Context<Self>) {
        self.miniapp_studio_refresh_submissions(cx);
        if !self.is_authenticated {
            return;
        }
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_gov.is_loading_domains = true;
            hcx.notify();
        });
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .list_my_fapp_verified_domains()
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Failed listing verified domains: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.is_loading_domains = false;
                    if let Ok(resp) = outcome {
                        h.miniapp_gov.verified_domains = resp.domains;
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Issues a cryptographic domain-ownership challenge (`POST /api/v1/fabushi/apps/domain-challenges`).
    pub fn miniapp_studio_create_domain_challenge(
        &mut self,
        host_or_url: String,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let is_zh = self.active_lang_id().starts_with("zh");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .create_fapp_domain_challenge(&host_or_url)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Challenge request failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.is_creating_challenge = false;
                    match outcome {
                        Ok(chg) => {
                            let host = chg.normalized_host.clone();
                            h.miniapp_gov.active_challenge = Some(chg);
                            h.miniapp_gov.domain_verify_error = None;
                            h.miniapp_gov.domain_verify_notice = Some(if is_zh {
                                format!("已为 {host} 生成验证令牌，请按下方任一方式部署后点击「立即验证域名」")
                            } else {
                                format!("Generated verification token for {host} — deploy using any method below, then click Verify Domain Now")
                            });
                        }
                        Err(err) => {
                            h.miniapp_gov.domain_verify_error = Some(err);
                            h.miniapp_gov.domain_verify_notice = None;
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Verifies a domain-ownership challenge via live `.well-known` / DNS TXT / HTML `<meta>` probe.
    pub fn miniapp_studio_verify_domain_challenge(
        &mut self,
        challenge_id: String,
        method: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let is_zh = self.active_lang_id().starts_with("zh");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .verify_fapp_domain_challenge(&challenge_id, method.as_deref())
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Verification request failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let mut verified_ok = false;
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.is_verifying_domain = false;
                    match outcome {
                        Ok(resp) if resp.verified => {
                            verified_ok = true;
                            h.miniapp_gov.active_challenge = None;
                            h.miniapp_gov.domain_host_input.clear();
                            h.miniapp_gov.domain_verify_error = None;
                            h.miniapp_gov.domain_verify_notice = Some(if is_zh {
                                format!(
                                    "✓ 域名 {} 所有权验证成功（{}），现在可以提交公开发布审核！",
                                    resp.normalized_host, resp.method
                                )
                            } else {
                                format!(
                                    "✓ Domain {} verified via {} — ready for public store submission!",
                                    resp.normalized_host, resp.method
                                )
                            });
                        }
                        Ok(resp) => {
                            h.miniapp_gov.domain_verify_error = Some(if resp.message.trim().is_empty() {
                                if is_zh {
                                    "未检测到匹配的验证令牌，请确认已部署并稍后重试".to_string()
                                } else {
                                    "Matching verification token not detected yet — check placement and retry".to_string()
                                }
                            } else {
                                resp.message
                            });
                            h.miniapp_gov.domain_verify_notice = None;
                        }
                        Err(err) => {
                            h.miniapp_gov.domain_verify_error = Some(err);
                            h.miniapp_gov.domain_verify_notice = None;
                        }
                    }
                    hcx.notify();
                });
                if verified_ok {
                    shell.miniapp_studio_refresh_submissions_and_domains(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Probes or refreshes the role-gated Fabushi Mini App Admin Review Queue.
    pub fn miniapp_studio_refresh_admin_queue(
        &mut self,
        status: Option<String>,
        user_initiated: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated {
            return;
        }
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_gov.is_loading_admin_queue = true;
            if user_initiated {
                h.miniapp_gov.admin_queue_error = None;
            }
            hcx.notify();
        });
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .list_fapp_admin_review_queue(status.as_deref())
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.is_loading_admin_queue = false;
                    match res {
                        Ok(Ok(queue)) => {
                            h.miniapp_gov.admin_access =
                                crate::views::content_hub::ReviewerAccessState::Allowed;
                            h.miniapp_gov.admin_queue_items = queue.items;
                            h.miniapp_gov.admin_queue_error = None;
                        }
                        Ok(Err(gpui_telegram_client::net::HttpClientError::Api {
                            status: 401 | 403,
                            ..
                        })) => {
                            h.miniapp_gov.admin_access =
                                crate::views::content_hub::ReviewerAccessState::Forbidden;
                            h.miniapp_gov.admin_queue_items.clear();
                            h.miniapp_gov.admin_queue_open = false;
                            if user_initiated {
                                h.miniapp_gov.admin_queue_error = Some(
                                    "当前账号没有管理员审核权限 (HTTP 403)".to_string(),
                                );
                            }
                        }
                        Ok(Err(err)) => {
                            if user_initiated {
                                h.miniapp_gov.admin_queue_error = Some(err.to_string());
                            }
                        }
                        Err(e) => {
                            if user_initiated {
                                h.miniapp_gov.admin_queue_error =
                                    Some(format!("加载审核队列失败: {e}"));
                            }
                        }
                    }
                    hcx.notify();
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Submits an explicit moderator review decision (`approve | request_changes | reject | suspend | revoke`).
    pub fn miniapp_studio_submit_admin_decision(
        &mut self,
        app_id: String,
        version: Option<String>,
        decision: String,
        reason_codes: Vec<String>,
        notes: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.content_hub.update(cx, |h, hcx| {
            h.miniapp_gov.admin_busy_app_id = Some(app_id.clone());
            h.miniapp_gov.admin_queue_error = None;
            hcx.notify();
        });
        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let req = gpui_telegram_proto::miniapp_submission_contracts::AdminReviewDecisionRequest {
            decision: decision.clone(),
            reason_codes,
            notes,
            version,
        };
        let app_id_req = app_id.clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .submit_fapp_admin_review_decision(&app_id_req, &req)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Moderation decision task failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                let next_filter = shell.content_hub.update(cx, |h, hcx| {
                    h.miniapp_gov.admin_busy_app_id = None;
                    if let Err(ref err) = outcome {
                        h.miniapp_gov.admin_queue_error = Some(err.clone());
                    } else {
                        h.miniapp_gov.admin_review_notes.clear();
                    }
                    hcx.notify();
                    (h.miniapp_gov.admin_status_filter != "all")
                        .then(|| h.miniapp_gov.admin_status_filter.clone())
                });
                match outcome {
                    Ok(resp) => {
                        let msg = if !resp.message.trim().is_empty() {
                            resp.message
                        } else {
                            format!("审核操作已完成: {} -> {}", resp.app_id, resp.status)
                        };
                        shell.show_non_chat_toast(msg, 3_400, cx);
                        shell.miniapp_studio_refresh_admin_queue(next_filter, false, cx);
                        shell.miniapp_studio_refresh_submissions_and_domains(cx);
                        shell.refresh_content_hub_catalog(ContentHubSection::AppStore, cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(format!("审核操作失败: {err}"), 4_000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Handles 1-click "Verify Domain Now" on an inline chat [`MiniAppReviewAuthCard`].
    pub fn handle_miniapp_review_card_verify_domain(
        &mut self,
        card_id: String,
        draft_id: String,
        challenge_id: String,
        method: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((cid, mut card)) = self.find_miniapp_review_card(&draft_id, &card_id, cx) else {
            return;
        };
        card.is_verifying_domain = true;
        card.domain_verify_error = None;
        self.upsert_miniapp_review_auth_card(cid, card, cx);

        let client = Arc::clone(&self.client);
        let tokio_handle = self.client.runtime().handle().clone();
        let is_zh = self.active_lang_id().starts_with("zh");
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = tokio_handle
                .spawn(async move {
                    client
                        .verify_fapp_domain_challenge(&challenge_id, method.as_deref())
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let outcome = match res {
                Ok(inner) => inner,
                Err(e) => Err(format!("Domain verification failed: {e}")),
            };
            let _ = weak.update(app, |shell, cx| {
                if let Some((chat_id, mut updated_card)) =
                    shell.find_miniapp_review_card(&draft_id, &card_id, cx)
                {
                    updated_card.is_verifying_domain = false;
                    match outcome {
                        Ok(resp) if resp.verified => {
                            updated_card.domain_verified = true;
                            updated_card.domain_verify_method = Some(resp.method.clone());
                            updated_card.domain_verify_error = None;
                            updated_card.phase = MiniAppReviewCardPhase::AwaitingConsent;
                            updated_card.live_step_label = if is_zh {
                                format!(
                                    "✓ 域名 {} 所有权验证成功，请继续确认提交 Fabushi 官方订阅模型 AI 审核并自动上架",
                                    resp.normalized_host
                                )
                            } else {
                                format!(
                                    "✓ Domain {} verified — submit for Official Subscription AI Review & auto-publish",
                                    resp.normalized_host
                                )
                            };
                            shell.upsert_miniapp_review_auth_card(chat_id, updated_card, cx);
                            shell.miniapp_studio_refresh_submissions_and_domains(cx);
                        }
                        Ok(resp) => {
                            updated_card.domain_verify_error = Some(if resp.message.trim().is_empty() {
                                if is_zh {
                                    "尚未检测到匹配的验证令牌，请确认已正确部署后再试".to_string()
                                } else {
                                    "Verification token not yet detected — check deployment and retry".to_string()
                                }
                            } else {
                                resp.message
                            });
                            shell.upsert_miniapp_review_auth_card(chat_id, updated_card, cx);
                        }
                        Err(err) => {
                            updated_card.domain_verify_error = Some(err);
                            shell.upsert_miniapp_review_auth_card(chat_id, updated_card, cx);
                        }
                    }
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

