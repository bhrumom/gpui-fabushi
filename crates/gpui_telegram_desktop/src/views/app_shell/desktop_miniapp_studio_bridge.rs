#![forbid(unsafe_code)]

//! Desktop `MiniAppStudioHostBridge` (`DesktopMiniAppStudioBridge`) wiring local in-process
//! `FabushiBotHost` instances AND Desktop App Store Studio UI to ONE Layer-1 `SubmissionService`
//! (`FabushiStateDb` + `ApprovalLedger`), `DesktopFappHost` (`.fapp` preview & `hostedUrl`),
//! authenticated `TelegramClient`, and the user's own local `ProviderRouter` quota.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use fabushi_harness::apps::{
    AppReviewAiDriver, MANIFEST_PATH, MiniAppRevisionTree, ReviewProgressEvent, SubmissionDraft,
    SubmissionService, create_git_checkpoint, default_miniapp_studio_root, init_miniapp_git_repo,
    pack_miniapp_project_for_preview, tag_git_release, unpack_tree_to_workspace,
};
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::providers::ProviderRouter;
use gpui_telegram_agent::hermes::{
    HermesAppReviewAiDriver, MiniAppPreviewOutcome, MiniAppStudioHostBridge, ReviewConsentContext,
    ReviewQuotaProviderInfo, inspect_review_provider_info, review_consent_session_id,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest,
    MiniAppChannelUpdateResponse, MiniAppCommitRequest, MiniAppCommitResponse, MiniAppDiffResponse,
    MiniAppForkRequest, MiniAppForkResponse, MiniAppGitHubLinkRequest, MiniAppRepoInfoDto,
    MiniAppRepoPreflightResponse, MiniAppRevertRequest, MiniAppRevisionsResponse,
    MiniAppTreeResponse,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    ManageSubmissionStatusResponse, MyAppSubmissionsResponse, SubmitStoreAppRequest,
    SubmitStoreAppResponse,
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::components::bots::fapp_host::DesktopFappHost;

/// Default human confirmation wait timeout before declining a pending AI review quota consent.
pub const DEFAULT_REVIEW_CONSENT_TIMEOUT_SECS: u64 = 300;

/// Converts a wire [`MiniAppTreeResponse`] into a validated Layer-1 [`MiniAppRevisionTree`].
pub fn tree_response_to_revision_tree(
    tree_resp: &MiniAppTreeResponse,
) -> Result<MiniAppRevisionTree, String> {
    let mut raw_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for file in &tree_resp.files {
        let bytes = if let Some(ref text) = file.text_content {
            text.as_bytes().to_vec()
        } else if let Some(ref b64) = file.base64_content {
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| format!("invalid base64 payload for `{}`: {e}", file.path))?
        } else if file.size_bytes == 0 {
            Vec::new()
        } else {
            return Err(format!(
                "missing file payload for `{}` (size_bytes={})",
                file.path, file.size_bytes
            ));
        };
        raw_files.insert(file.path.clone(), bytes);
    }
    if !raw_files.contains_key(MANIFEST_PATH) {
        if let Some(ref manifest_json) = tree_resp.manifest_json {
            raw_files.insert(MANIFEST_PATH.to_string(), manifest_json.as_bytes().to_vec());
        }
    }
    MiniAppRevisionTree::new(raw_files).map_err(|e| e.to_string())
}

/// Pulls a MiniApp's cloud revision tree (or falls back to the latest published `.fapp` archive
/// when the cloud repo is not yet hydrated) and unpacks it into `~/.fabushi/miniapp-studio/<slug>`
/// with local Git initialization and a checkpoint commit.
pub async fn pull_app_to_local_workspace_with_client(
    client: &TelegramClient,
    app_id: &str,
    slug: &str,
    fallback_version: Option<&str>,
    rev_id: Option<&str>,
) -> Result<(PathBuf, String), String> {
    let clean_app_id = app_id.trim();
    let clean_slug = slug.trim();
    if clean_app_id.is_empty() || clean_slug.is_empty() {
        return Err("app_id and slug must not be empty".to_string());
    }

    let (tree, source_desc) = match client.get_fapp_repo_tree(clean_app_id, rev_id).await {
        Ok(tree_resp) if !tree_resp.files.is_empty() || tree_resp.manifest_json.is_some() => {
            let parsed = tree_response_to_revision_tree(&tree_resp)?;
            let short_rev: String = tree_resp.rev_id.chars().take(12).collect();
            (parsed, format!("cloud revision {short_rev}"))
        }
        tree_outcome => {
            let tree_err = match tree_outcome {
                Ok(_) => "cloud repo tree is empty".to_string(),
                Err(err) => err.to_string(),
            };
            let ver = fallback_version
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    format!("Failed fetching cloud repo tree for `{clean_app_id}`: {tree_err}")
                })?;
            let downloaded = client
                .download_fapp_package(clean_app_id, ver)
                .await
                .map_err(|e| {
                    format!(
                        "Failed fetching cloud repo ({tree_err}) and fallback .fapp v{ver}: {e}"
                    )
                })?;
            let parsed = MiniAppRevisionTree::from_fapp_bytes(&downloaded.bytes)
                .map_err(|e| format!("Failed unpacking store .fapp v{ver}: {e}"))?;
            (parsed, format!("store package v{ver}"))
        }
    };

    let studio_root = default_miniapp_studio_root()
        .map_err(|e| format!("Failed resolving ~/.fabushi/miniapp-studio: {e}"))?;
    let slug_owned = clean_slug.to_string();
    let commit_msg = format!("chore: pull {clean_app_id} ({source_desc})");
    let project_dir = tokio::task::spawn_blocking(move || {
        unpack_tree_to_workspace(&tree, &studio_root, &slug_owned, &commit_msg)
            .map_err(|e| format!("Failed unpacking MiniApp workspace: {e}"))
    })
    .await
    .map_err(|e| format!("Workspace unpack task failed: {e}"))??;

    Ok((project_dir, source_desc))
}

/// Best-effort local Git checkpoint created whenever a MiniApp project is previewed locally so
/// creators can always roll back broken edits.
pub(crate) fn record_preview_git_checkpoint(
    project_dir: &Path,
    slug: &str,
    version: &str,
) -> Option<String> {
    if !project_dir.is_dir() {
        return None;
    }
    if !project_dir.join(".git").exists() {
        let _ = init_miniapp_git_repo(project_dir, version);
    }
    let msg = format!("preview: {slug} v{version}");
    match create_git_checkpoint(project_dir, &msg) {
        Ok(Some(cp)) => Some(format!(
            "Saved local Git checkpoint {} ({})",
            cp.short_id, cp.message
        )),
        _ => None,
    }
}

/// Best-effort local Git release tag (`v{version}`) recorded on successful store publication.
pub(crate) fn tag_published_git_release(
    project_dir: &Path,
    slug: &str,
    version: &str,
    release_notes: Option<&str>,
) -> Option<String> {
    if !project_dir.is_dir() {
        return None;
    }
    if !project_dir.join(".git").exists() {
        let _ = init_miniapp_git_repo(project_dir, version);
    }
    let _ = create_git_checkpoint(project_dir, &format!("release: {slug} v{version}"));
    tag_git_release(project_dir, version, release_notes).ok()
}

/// Pending human confirmation request emitted when a Bot calls `miniapp_request_official_review`.
///
/// Stored on `AppShell.bot_browser.miniapp_studio_pending_consent` so Desktop renders an inline
/// chat authorization card directly in the active conversation (`BotAssistCard::MiniAppReviewAuth`),
/// lets the user click「授权本机 AI 额度并自动审核上架」, records `ApproveOnce` via
/// `SubmissionService::confirm_review_consent`, and resolves `reply`.
#[derive(Clone)]
pub struct PendingMiniAppReviewConsent {
    pub draft_id: String,
    pub draft: SubmissionDraft,
    pub provider: ReviewQuotaProviderInfo,
    pub chat_id: Option<u64>,
    pub auto_publish: bool,
    pub reply: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
}

impl std::fmt::Debug for PendingMiniAppReviewConsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingMiniAppReviewConsent")
            .field("draft_id", &self.draft_id)
            .field("app_id", &self.draft.app_id)
            .field("chat_id", &self.chat_id)
            .field("auto_publish", &self.auto_publish)
            .field("provider", &self.provider)
            .field("pending", &self.reply.lock().is_some())
            .finish()
    }
}

impl PendingMiniAppReviewConsent {
    /// Atomically resolves the awaiting `request_user_review_consent` future once.
    /// Returns `true` if a waiting caller received the decision.
    pub fn resolve(&self, approved: bool) -> bool {
        if let Some(tx) = self.reply.lock().take() {
            tx.send(approved).is_ok()
        } else {
            false
        }
    }
}

/// UI-bound lifecycle events emitted by [`DesktopMiniAppStudioBridge`] to `AppShell`.
pub enum DesktopMiniAppStudioEvent {
    /// Explicit human confirmation requested before spending local user AI quota for `draft_id`.
    ConsentRequested {
        draft_id: String,
        draft: SubmissionDraft,
        provider: ReviewQuotaProviderInfo,
        chat_id: Option<u64>,
        auto_publish: bool,
        reply: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
    },
    /// Live Official Local AI Reviewer Bot progress event streamed into Desktop chat card UI.
    ReviewProgress {
        chat_id: Option<u64>,
        draft_id: String,
        event: ReviewProgressEvent,
    },
    /// Local `.fapp` project was packed (`localDev`) and installed for live Desktop preview.
    PreviewLaunched {
        app_id: String,
        slug: String,
        launch_url: String,
    },
    /// Submission succeeded against Official Fabushi App Store Server.
    StorePublished {
        response: SubmitStoreAppResponse,
    },
    /// User's submissions list or App Store catalog changed (publish/unpublish/republish/channel/fork).
    SubmissionsChanged,
}

impl std::fmt::Debug for DesktopMiniAppStudioEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConsentRequested {
                draft_id,
                provider,
                chat_id,
                auto_publish,
                ..
            } => f
                .debug_struct("ConsentRequested")
                .field("draft_id", draft_id)
                .field("chat_id", chat_id)
                .field("auto_publish", auto_publish)
                .field("provider", provider)
                .finish(),
            Self::ReviewProgress {
                chat_id,
                draft_id,
                event,
            } => f
                .debug_struct("ReviewProgress")
                .field("chat_id", chat_id)
                .field("draft_id", draft_id)
                .field("event", event)
                .finish(),
            Self::PreviewLaunched {
                app_id,
                slug,
                launch_url,
            } => f
                .debug_struct("PreviewLaunched")
                .field("app_id", app_id)
                .field("slug", slug)
                .field("launch_url", launch_url)
                .finish(),
            Self::StorePublished { response } => f
                .debug_struct("StorePublished")
                .field("app_id", &response.app_id)
                .field("status", &response.status)
                .finish(),
            Self::SubmissionsChanged => f.write_str("SubmissionsChanged"),
        }
    }
}

/// Desktop implementation of [`MiniAppStudioHostBridge`].
///
/// Connects local Bots and the Desktop Publish Studio UI to the single Layer-1
/// [`SubmissionService`], [`DesktopFappHost`], authenticated [`TelegramClient`],
/// local Git checkpoints (`fabushi_harness::apps::repo_git`), and the user's own active local
/// [`ProviderRouter`].
pub struct DesktopMiniAppStudioBridge {
    submission_service: Arc<SubmissionService>,
    fapp_host: Arc<DesktopFappHost>,
    client: Arc<TelegramClient>,
    local_fabushi: Arc<FabushiBotHost>,
    user_id: Arc<RwLock<Option<u64>>>,
    event_tx: UnboundedSender<DesktopMiniAppStudioEvent>,
    consent_timeout: Duration,
    /// Tracks `(draft_id, content_sha256)` already recorded by `confirm_and_resolve_consent`
    /// so `request_user_review_consent` never double-grants a second single-use `ApproveOnce`.
    confirmed_consent_keys: Mutex<std::collections::HashSet<(String, String)>>,
}

impl std::fmt::Debug for DesktopMiniAppStudioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopMiniAppStudioBridge")
            .field("user_id", &*self.user_id.read())
            .field("apps_root", &self.fapp_host.apps_root())
            .field("consent_timeout_secs", &self.consent_timeout.as_secs())
            .finish()
    }
}

impl DesktopMiniAppStudioBridge {
    pub fn new(
        submission_service: Arc<SubmissionService>,
        fapp_host: Arc<DesktopFappHost>,
        client: Arc<TelegramClient>,
        local_fabushi: Arc<FabushiBotHost>,
        user_id: Option<u64>,
        event_tx: UnboundedSender<DesktopMiniAppStudioEvent>,
    ) -> Self {
        Self {
            submission_service,
            fapp_host,
            client,
            local_fabushi,
            user_id: Arc::new(RwLock::new(user_id)),
            event_tx,
            consent_timeout: Duration::from_secs(DEFAULT_REVIEW_CONSENT_TIMEOUT_SECS),
            confirmed_consent_keys: Mutex::new(std::collections::HashSet::new()),
        }
    }

    pub fn with_consent_timeout(mut self, timeout: Duration) -> Self {
        self.consent_timeout = timeout;
        self
    }

    pub fn set_current_user_id(&self, user_id: Option<u64>) {
        *self.user_id.write() = user_id;
    }

    pub fn current_user_id_opt(&self) -> Option<u64> {
        *self.user_id.read()
    }

    pub fn fapp_host(&self) -> Arc<DesktopFappHost> {
        Arc::clone(&self.fapp_host)
    }

    pub fn client(&self) -> Arc<TelegramClient> {
        Arc::clone(&self.client)
    }

    pub fn local_fabushi(&self) -> Arc<FabushiBotHost> {
        Arc::clone(&self.local_fabushi)
    }

    pub fn emit_event(&self, event: DesktopMiniAppStudioEvent) {
        let _ = self.event_tx.send(event);
    }

    /// Resolves the active user's local [`ProviderRouter`] inside `local_fabushi` so Official
    /// Local AI Review runs strictly on the user's own configured AI provider & quota.
    pub fn resolve_user_provider_router(&self) -> ProviderRouter {
        let uid_str = self.user_id.read().map(|u| u.to_string());
        self.local_fabushi
            .core_engine()
            .resolve_providers(uid_str.as_deref())
    }

    /// Locates the local project workspace directory for `(app_id, slug)` when present on disk.
    pub fn resolve_local_project_dir(&self, app_id: &str, slug: &str) -> Option<PathBuf> {
        let clean_app_id = app_id.trim();
        if !clean_app_id.is_empty() {
            if let Ok(drafts) = self.submission_service.store().list(None) {
                if let Some(dir) = drafts
                    .into_iter()
                    .filter(|d| d.app_id == clean_app_id)
                    .filter_map(|d| d.project_dir)
                    .find(|p| p.is_dir() && p.join(MANIFEST_PATH).is_file())
                {
                    return Some(dir);
                }
            }
        }
        let clean_slug = slug.trim();
        if !clean_slug.is_empty() {
            if let Ok(root) = default_miniapp_studio_root() {
                let candidate = root.join(clean_slug);
                if candidate.is_dir() && candidate.join(MANIFEST_PATH).is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Pulls `app_id`'s cloud revision tree (or fallback store `.fapp`) into
    /// `~/.fabushi/miniapp-studio/<slug>` with local Git initialization.
    pub async fn pull_app_to_local_workspace(
        &self,
        app_id: &str,
        slug: &str,
        fallback_version: Option<&str>,
        rev_id: Option<&str>,
    ) -> Result<(PathBuf, String), String> {
        pull_app_to_local_workspace_with_client(
            &self.client,
            app_id,
            slug,
            fallback_version,
            rev_id,
        )
        .await
    }

    /// Runs server-side Stage-1 preflight + upgrade diff on a cloud repository revision.
    pub async fn preflight_repo(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppRepoPreflightResponse, String> {
        self.client
            .preflight_fapp_repo(app_id.trim(), rev_id)
            .await
            .map_err(|e| format!("Failed preflighting repo `{}`: {e}", app_id.trim()))
    }

    /// Downloads an on-the-fly deterministic `localDev` `.fapp` preview archive from the cloud repo.
    pub async fn download_repo_preview(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        self.client
            .download_fapp_repo_preview(app_id.trim(), rev_id)
            .await
            .map_err(|e| format!("Failed downloading preview .fapp for `{}`: {e}", app_id.trim()))
    }

    /// Records value-bound `ApproveOnce` consent (when `approved == true`) and resolves a pending
    /// human consent prompt initiated by a Bot turn. Designed for 1-click UI confirmation in the
    /// in-chat MiniApp Official AI Review authorization card (`BotAssistCard::MiniAppReviewAuth`).
    ///
    /// Atomically checks that the awaiting `oneshot::Receiver` is still open BEFORE recording
    /// `ApproveOnce` or inserting into `confirmed_consent_keys`, so expired/cancelled 300s waits
    /// never leak stray `ApproveOnce` entries.
    pub fn confirm_and_resolve_consent(
        &self,
        pending: &PendingMiniAppReviewConsent,
        approved: bool,
    ) -> Result<bool, String> {
        let Some(tx) = pending.reply.lock().take() else {
            return Ok(false);
        };
        if tx.is_closed() {
            return Ok(false);
        }
        if approved {
            let consent_session = review_consent_session_id(&pending.draft_id);
            self.submission_service
                .confirm_review_consent(
                    &consent_session,
                    &pending.draft_id,
                    &pending.draft.content_sha256,
                )
                .map_err(|e| e.to_string())?;
            let key = (
                pending.draft_id.clone(),
                pending.draft.content_sha256.clone(),
            );
            self.confirmed_consent_keys.lock().insert(key.clone());
            if tx.send(true).is_err() {
                self.confirmed_consent_keys.lock().remove(&key);
                return Ok(false);
            }
            return Ok(true);
        }
        Ok(tx.send(false).is_ok())
    }

    fn request_consent_with_context<'a>(
        &'a self,
        draft: &'a SubmissionDraft,
        provider: &'a ReviewQuotaProviderInfo,
        chat_id: Option<u64>,
        auto_publish: bool,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        let draft_owned = draft.clone();
        let provider_owned = provider.clone();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel::<bool>();
            let reply = Arc::new(Mutex::new(Some(tx)));
            let send_res = self
                .event_tx
                .send(DesktopMiniAppStudioEvent::ConsentRequested {
                    draft_id: draft_owned.draft_id.clone(),
                    draft: draft_owned.clone(),
                    provider: provider_owned,
                    chat_id,
                    auto_publish,
                    reply,
                });
            if send_res.is_err() {
                // Fail closed: never auto-approve if Desktop UI receiver is detached.
                return Ok(false);
            }
            match tokio::time::timeout(self.consent_timeout, rx).await {
                Ok(Ok(true)) => {
                    // Record value-bound `ApproveOnce` strictly once even if a caller resolved
                    // the oneshot directly without going through `confirm_and_resolve_consent`.
                    let already_recorded = self.confirmed_consent_keys.lock().remove(&(
                        draft_owned.draft_id.clone(),
                        draft_owned.content_sha256.clone(),
                    ));
                    if !already_recorded {
                        let consent_session = review_consent_session_id(&draft_owned.draft_id);
                        self.submission_service
                            .confirm_review_consent(
                                &consent_session,
                                &draft_owned.draft_id,
                                &draft_owned.content_sha256,
                            )
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(true)
                }
                Ok(Ok(false)) | Ok(Err(_)) | Err(_) => Ok(false),
            }
        })
    }
}

#[async_trait]
impl MiniAppStudioHostBridge for DesktopMiniAppStudioBridge {
    fn current_user_id(&self) -> String {
        self.user_id
            .read()
            .filter(|&u| u > 0)
            .map(|u| u.to_string())
            .unwrap_or_else(|| "desktop-local".to_string())
    }

    fn client_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    fn submission_service(&self) -> Arc<SubmissionService> {
        Arc::clone(&self.submission_service)
    }

    fn review_provider_info(&self) -> ReviewQuotaProviderInfo {
        let router = self.resolve_user_provider_router();
        inspect_review_provider_info(&router)
    }

    fn build_review_ai_driver(&self) -> Result<Arc<dyn AppReviewAiDriver>, String> {
        let router = self.resolve_user_provider_router();
        let info = inspect_review_provider_info(&router);
        if !info.ready {
            return Err(info.message.unwrap_or_else(|| {
                "No real configured LLM provider available for Official Local AI Review. Configure an AI provider in Settings first."
                    .to_string()
            }));
        }
        Ok(Arc::new(HermesAppReviewAiDriver::new(router)))
    }

    async fn request_user_review_consent(
        &self,
        draft: &SubmissionDraft,
        provider: &ReviewQuotaProviderInfo,
    ) -> Result<bool, String> {
        self.request_consent_with_context(draft, provider, None, false)
            .await
    }

    fn request_user_review_consent_in_chat<'a>(
        &'a self,
        draft: &'a SubmissionDraft,
        provider: &'a ReviewQuotaProviderInfo,
        consent_ctx: &'a ReviewConsentContext,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>> {
        let chat_id = consent_ctx.chat_id.filter(|&c| c > 0).map(|c| c as u64);
        self.request_consent_with_context(draft, provider, chat_id, consent_ctx.auto_publish)
    }

    fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent) {
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::ReviewProgress {
                chat_id: None,
                draft_id: draft_id.to_string(),
                event: event.clone(),
            });
    }

    fn notify_review_progress_in_chat(
        &self,
        chat_id: Option<i64>,
        draft_id: &str,
        event: &ReviewProgressEvent,
    ) {
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::ReviewProgress {
                chat_id: chat_id.filter(|&c| c > 0).map(|c| c as u64),
                draft_id: draft_id.to_string(),
                event: event.clone(),
            });
    }

    async fn preview_install_fapp_project(
        &self,
        project_dir: &str,
    ) -> Result<MiniAppPreviewOutcome, String> {
        let dir_owned = project_dir.trim().to_string();
        if dir_owned.is_empty() {
            return Err("project_dir must not be empty".to_string());
        }
        let (packed_bytes, manifest) = pack_miniapp_project_for_preview(Path::new(&dir_owned))
            .map_err(|e| format!("failed packing localDev preview .fapp: {e}"))?;

        // Automatically capture a local Git checkpoint on every preview so creators can always
        // undo broken edits without losing prior working states.
        let cp_dir = PathBuf::from(&dir_owned);
        let cp_slug = manifest.slug.clone();
        let cp_ver = manifest.version.clone();
        let checkpoint_note = tokio::task::spawn_blocking(move || {
            record_preview_git_checkpoint(&cp_dir, &cp_slug, &cp_ver)
        })
        .await
        .ok()
        .flatten();

        let outcome = self
            .fapp_host
            .install_local_dev_preview_package(&packed_bytes, false)
            .map_err(|e| format!("failed installing localDev preview .fapp: {e}"))?;
        let spec = self
            .fapp_host
            .prepare_offline_launch(&outcome.record.app_id)
            .map_err(|e| format!("failed verifying extracted preview entrypoint: {e}"))?;
        let mut diagnostics = vec![
            format!("Packed localDev archive ({} bytes)", packed_bytes.len()),
            format!(
                "Installed into local preview slot for `{}` v{}",
                spec.app_id, spec.version
            ),
            format!("Verified entry URI: {}", spec.entry_uri),
        ];
        if let Some(note) = checkpoint_note {
            diagnostics.push(note);
        }
        let opened_in_desktop = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::PreviewLaunched {
                app_id: spec.app_id.clone(),
                slug: spec.slug.clone(),
                launch_url: spec.entry_uri.clone(),
            })
            .is_ok();
        Ok(MiniAppPreviewOutcome {
            app_id: spec.app_id,
            slug: spec.slug,
            version: spec.version,
            launch_url: spec.entry_uri,
            opened_in_desktop,
            diagnostics,
        })
    }

    async fn submit_to_official_store(
        &self,
        req: &SubmitStoreAppRequest,
    ) -> Result<SubmitStoreAppResponse, String> {
        let resp = self
            .client
            .submit_fapp_store_submission(req)
            .await
            .map_err(|e| format!("Official App Store submission failed: {e}"))?;

        if let Some(local_dir) = self.resolve_local_project_dir(&resp.app_id, &resp.slug) {
            let slug = resp.slug.clone();
            let version = resp.version.clone();
            let notes = req
                .manifest
                .listing
                .as_ref()
                .and_then(|l| l.release_notes.clone());
            let _ = tokio::task::spawn_blocking(move || {
                tag_published_git_release(&local_dir, &slug, &version, notes.as_deref())
            })
            .await;
        }

        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::StorePublished {
                response: resp.clone(),
            });
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String> {
        self.client
            .list_my_fapp_submissions()
            .await
            .map_err(|e| format!("Failed listing store submissions: {e}"))
    }

    async fn manage_store_submission(
        &self,
        app_id: &str,
        action: &str,
        reason: Option<&str>,
    ) -> Result<ManageSubmissionStatusResponse, String> {
        let app_id_clean = app_id.trim();
        let action_lower = action.trim().to_ascii_lowercase();
        let resp = match action_lower.as_str() {
            "unpublish" => self
                .client
                .unpublish_fapp_app(app_id_clean, reason)
                .await
                .map_err(|e| format!("Failed unpublishing app `{app_id_clean}`: {e}"))?,
            "republish" => self
                .client
                .republish_fapp_app(app_id_clean)
                .await
                .map_err(|e| format!("Failed republishing app `{app_id_clean}`: {e}"))?,
            other => {
                return Err(format!(
                    "unsupported store management action `{other}` (expected `unpublish` or `republish`)"
                ));
            }
        };
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn get_repo_info(&self, app_id: &str) -> Result<MiniAppRepoInfoDto, String> {
        let clean = app_id.trim();
        self.client
            .get_fapp_repo(clean)
            .await
            .map_err(|e| format!("Failed fetching MiniApp repo `{clean}`: {e}"))
    }

    async fn list_repo_revisions(&self, app_id: &str) -> Result<MiniAppRevisionsResponse, String> {
        let clean = app_id.trim();
        self.client
            .list_fapp_repo_revisions(clean)
            .await
            .map_err(|e| format!("Failed listing revisions for `{clean}`: {e}"))
    }

    async fn get_repo_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppTreeResponse, String> {
        let clean = app_id.trim();
        self.client
            .get_fapp_repo_tree(clean, rev_id)
            .await
            .map_err(|e| format!("Failed fetching revision tree for `{clean}`: {e}"))
    }

    async fn get_repo_diff(
        &self,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<MiniAppDiffResponse, String> {
        let clean = app_id.trim();
        self.client
            .get_fapp_repo_diff(clean, from_rev_id, to_rev_id)
            .await
            .map_err(|e| format!("Failed computing repo diff for `{clean}`: {e}"))
    }

    async fn commit_repo_changes(
        &self,
        app_id: &str,
        req: &MiniAppCommitRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .commit_fapp_repo(clean, req)
            .await
            .map_err(|e| format!("Failed committing changes to `{clean}`: {e}"))?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn revert_repo_revision(
        &self,
        app_id: &str,
        req: &MiniAppRevertRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .revert_fapp_repo(clean, req)
            .await
            .map_err(|e| format!("Failed reverting `{clean}` to `{}`: {e}", req.target_rev_id))?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn bump_repo_version(
        &self,
        app_id: &str,
        req: &MiniAppBumpVersionRequest,
    ) -> Result<MiniAppBumpVersionResponse, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .bump_fapp_repo_version(clean, req)
            .await
            .map_err(|e| format!("Failed bumping version for `{clean}`: {e}"))?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn update_app_channel(
        &self,
        app_id: &str,
        req: &MiniAppChannelUpdateRequest,
    ) -> Result<MiniAppChannelUpdateResponse, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .update_fapp_channel(clean, req)
            .await
            .map_err(|e| {
                format!(
                    "Failed updating `{}` channel for `{clean}` to v{}: {e}",
                    req.channel, req.version
                )
            })?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn update_repo_github_settings(
        &self,
        app_id: &str,
        req: &MiniAppGitHubLinkRequest,
    ) -> Result<MiniAppRepoInfoDto, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .update_fapp_github_settings(clean, req)
            .await
            .map_err(|e| format!("Failed updating GitHub/Remix settings for `{clean}`: {e}"))?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn fork_store_app(
        &self,
        app_id: &str,
        req: &MiniAppForkRequest,
    ) -> Result<MiniAppForkResponse, String> {
        let clean = app_id.trim();
        let resp = self
            .client
            .fork_fapp_app(clean, req)
            .await
            .map_err(|e| format!("Failed forking MiniApp `{clean}`: {e}"))?;
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        Ok(resp)
    }

    async fn create_domain_challenge(
        &self,
        host_or_url: &str,
    ) -> Result<gpui_telegram_proto::miniapp_submission_contracts::DomainChallengeDto, String> {
        let clean = host_or_url.trim();
        self.client
            .create_fapp_domain_challenge(clean)
            .await
            .map_err(|e| format!("Failed creating domain ownership challenge for `{clean}`: {e}"))
    }

    async fn verify_domain_challenge(
        &self,
        challenge_id: &str,
        method: Option<&str>,
    ) -> Result<
        gpui_telegram_proto::miniapp_submission_contracts::VerifyDomainChallengeResponse,
        String,
    > {
        let clean = challenge_id.trim();
        let resp = self
            .client
            .verify_fapp_domain_challenge(clean, method)
            .await
            .map_err(|e| format!("Failed verifying domain challenge `{clean}`: {e}"))?;
        if resp.verified {
            let _ = self
                .event_tx
                .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
        }
        Ok(resp)
    }

    async fn list_my_verified_domains(
        &self,
    ) -> Result<gpui_telegram_proto::miniapp_submission_contracts::MyVerifiedDomainsResponse, String>
    {
        self.client
            .list_my_fapp_verified_domains()
            .await
            .map_err(|e| format!("Failed listing verified domains: {e}"))
    }
}
