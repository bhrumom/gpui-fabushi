#![forbid(unsafe_code)]

//! Desktop `MiniAppStudioHostBridge` (`DesktopMiniAppStudioBridge`) wiring local in-process
//! `FabushiBotHost` instances AND Desktop App Store Studio UI to ONE Layer-1 `SubmissionService`
//! (`FabushiStateDb` + `ApprovalLedger`), `DesktopFappHost` (`.fapp` preview & `hostedUrl`),
//! authenticated `TelegramClient`, and the user's own local `ProviderRouter` quota.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use fabushi_harness::apps::{
    AppReviewAiDriver, ReviewProgressEvent, SubmissionDraft, SubmissionService,
    pack_miniapp_project_for_preview,
};
use gpui_telegram_agent::fabushi_bot::FabushiBotHost;
use gpui_telegram_agent::hermes::providers::ProviderRouter;
use gpui_telegram_agent::hermes::{
    HermesAppReviewAiDriver, MiniAppPreviewOutcome, MiniAppStudioHostBridge,
    ReviewQuotaProviderInfo, inspect_review_provider_info, review_consent_session_id,
};
use gpui_telegram_client::TelegramClient;
use gpui_telegram_proto::miniapp_submission_contracts::{
    ManageSubmissionStatusResponse, MyAppSubmissionsResponse, SubmitStoreAppRequest,
    SubmitStoreAppResponse,
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::components::bots::fapp_host::DesktopFappHost;

type StudioBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default human confirmation wait timeout before declining a pending AI review quota consent.
pub const DEFAULT_REVIEW_CONSENT_TIMEOUT_SECS: u64 = 300;

/// Pending human confirmation request emitted when a Bot calls `miniapp_request_official_review`.
///
/// Stored on `AppShell.bot_browser.miniapp_studio_pending_consent` so Desktop's Publish Studio
/// modal opens pre-filled for `draft_id`, lets the user click「确认使用本人额度开始官方审核」,
/// records `ApproveOnce` via `SubmissionService::confirm_review_consent`, and resolves `reply`.
#[derive(Clone)]
pub struct PendingMiniAppReviewConsent {
    pub draft_id: String,
    pub draft: SubmissionDraft,
    pub provider: ReviewQuotaProviderInfo,
    pub reply: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
}

impl std::fmt::Debug for PendingMiniAppReviewConsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingMiniAppReviewConsent")
            .field("draft_id", &self.draft_id)
            .field("app_id", &self.draft.app_id)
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
        reply: Arc<Mutex<Option<oneshot::Sender<bool>>>>,
    },
    /// Live Official Local AI Reviewer Bot progress event streamed into Desktop UI.
    ReviewProgress {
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
    /// User's submissions list or App Store catalog changed (publish/unpublish/republish).
    SubmissionsChanged,
}

impl std::fmt::Debug for DesktopMiniAppStudioEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConsentRequested {
                draft_id, provider, ..
            } => f
                .debug_struct("ConsentRequested")
                .field("draft_id", draft_id)
                .field("provider", provider)
                .finish(),
            Self::ReviewProgress { draft_id, event } => f
                .debug_struct("ReviewProgress")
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
/// and the user's own active local [`ProviderRouter`].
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

    /// Records value-bound `ApproveOnce` consent (when `approved == true`) and resolves a pending
    /// human consent prompt initiated by a Bot turn. Designed for 1-click UI confirmation in the
    /// Desktop Publish Studio modal.
    pub fn confirm_and_resolve_consent(
        &self,
        pending: &PendingMiniAppReviewConsent,
        approved: bool,
    ) -> Result<bool, String> {
        if approved {
            let consent_session = review_consent_session_id(&pending.draft_id);
            self.submission_service
                .confirm_review_consent(
                    &consent_session,
                    &pending.draft_id,
                    &pending.draft.content_sha256,
                )
                .map_err(|e| e.to_string())?;
            self.confirmed_consent_keys.lock().insert((
                pending.draft_id.clone(),
                pending.draft.content_sha256.clone(),
            ));
        }
        Ok(pending.resolve(approved))
    }
}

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

    fn request_user_review_consent<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        draft: &'life1 SubmissionDraft,
        provider: &'life2 ReviewQuotaProviderInfo,
    ) -> StudioBoxFuture<'async_trait, Result<bool, String>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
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
                    reply,
                });
            if send_res.is_err() {
                // Fail closed: never auto-approve if Desktop UI receiver is detached.
                return Ok(false);
            }
            match tokio::time::timeout(self.consent_timeout, rx).await {
                Ok(Ok(true)) => {
                    // Record value-bound `ApproveOnce` strictly once even if the modal resolved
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

    fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent) {
        let _ = self
            .event_tx
            .send(DesktopMiniAppStudioEvent::ReviewProgress {
                draft_id: draft_id.to_string(),
                event: event.clone(),
            });
    }

    fn preview_install_fapp_project<'life0, 'life1, 'async_trait>(
        &'life0 self,
        project_dir: &'life1 str,
    ) -> StudioBoxFuture<'async_trait, Result<MiniAppPreviewOutcome, String>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let dir_owned = project_dir.trim().to_string();
        Box::pin(async move {
            if dir_owned.is_empty() {
                return Err("project_dir must not be empty".to_string());
            }
            let (packed_bytes, _manifest) = pack_miniapp_project_for_preview(Path::new(&dir_owned))
                .map_err(|e| format!("failed packing localDev preview .fapp: {e}"))?;
            let outcome = self
                .fapp_host
                .install_local_dev_preview_package(&packed_bytes, false)
                .map_err(|e| format!("failed installing localDev preview .fapp: {e}"))?;
            let spec = self
                .fapp_host
                .prepare_offline_launch(&outcome.record.app_id)
                .map_err(|e| format!("failed verifying extracted preview entrypoint: {e}"))?;
            let diagnostics = vec![
                format!("Packed localDev archive ({} bytes)", packed_bytes.len()),
                format!(
                    "Installed into local preview slot for `{}` v{}",
                    spec.app_id, spec.version
                ),
                format!("Verified entry URI: {}", spec.entry_uri),
            ];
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
        })
    }

    fn submit_to_official_store<'life0, 'life1, 'async_trait>(
        &'life0 self,
        req: &'life1 SubmitStoreAppRequest,
    ) -> StudioBoxFuture<'async_trait, Result<SubmitStoreAppResponse, String>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let req_owned = req.clone();
        Box::pin(async move {
            let resp = self
                .client
                .submit_fapp_store_submission(&req_owned)
                .await
                .map_err(|e| format!("Official App Store submission failed: {e}"))?;
            let _ = self
                .event_tx
                .send(DesktopMiniAppStudioEvent::StorePublished {
                    response: resp.clone(),
                });
            let _ = self
                .event_tx
                .send(DesktopMiniAppStudioEvent::SubmissionsChanged);
            Ok(resp)
        })
    }

    fn list_my_store_submissions<'life0, 'async_trait>(
        &'life0 self,
    ) -> StudioBoxFuture<'async_trait, Result<MyAppSubmissionsResponse, String>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.client
                .list_my_fapp_submissions()
                .await
                .map_err(|e| format!("Failed listing store submissions: {e}"))
        })
    }

    fn manage_store_submission<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        app_id: &'life1 str,
        action: &'life2 str,
        reason: Option<&'life3 str>,
    ) -> StudioBoxFuture<'async_trait, Result<ManageSubmissionStatusResponse, String>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        let app_id_owned = app_id.trim().to_string();
        let action_owned = action.trim().to_ascii_lowercase();
        let reason_owned = reason.map(str::to_string);
        Box::pin(async move {
            let resp = match action_owned.as_str() {
                "unpublish" => self
                    .client
                    .unpublish_fapp_app(&app_id_owned, reason_owned.as_deref())
                    .await
                    .map_err(|e| format!("Failed unpublishing app `{app_id_owned}`: {e}"))?,
                "republish" => self
                    .client
                    .republish_fapp_app(&app_id_owned)
                    .await
                    .map_err(|e| format!("Failed republishing app `{app_id_owned}`: {e}"))?,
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
        })
    }
}
