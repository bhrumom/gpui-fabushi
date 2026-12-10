//! Cloud-native [`MiniAppStudioHostBridge`] implementation (`CloudMiniAppStudioBridge`)
//! backed directly by [`ServerDatabase`] and Layer-1 `fabushi_harness::apps::{MiniAppRevisionTree, SubmissionService}`.
//!
//! Enables Mobile (iOS/Android), Web, and Chrome MV3 Extension Bot chats to inspect, author,
//! diff, commit, non-destructively revert, bump SemVer, preview `.fapp` drafts, manage
//! `stable`/`beta` release channels (instant rollback), link GitHub metadata, fork/remix,
//! and submit verified MiniApps to the Fabushi App Store with ZERO Desktop required.
//!
//! Security invariants:
//! - Strictly scoped to a single authenticated [`UserId`] (never uses fallback user IDs).
//! - `request_user_review_consent` is strictly **fail-closed**: never self-approves AI review
//!   quota consent on the server; returns an explicit `consent_required` error for interactive
//!   human UI confirmation.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use fabushi_harness::apps::{
    AppReviewAiDriver, MiniAppRevisionTree, ReviewProgressEvent, SubmissionDraft,
    SubmissionService, is_valid_app_id,
};
use gpui_telegram_agent::hermes::providers::ProviderRouter;
use gpui_telegram_agent::hermes::{
    HermesAppReviewAiDriver, MiniAppPreviewOutcome, MiniAppStudioHostBridge,
    ReviewQuotaProviderInfo, inspect_review_provider_info,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest,
    MiniAppChannelUpdateResponse, MiniAppCommitRequest, MiniAppCommitResponse,
    MiniAppDiffResponse, MiniAppFileUpsertDto, MiniAppForkRequest, MiniAppForkResponse,
    MiniAppGitHubLinkRequest, MiniAppRepoAuthorKind, MiniAppRepoInfoDto, MiniAppRevertRequest,
    MiniAppRevisionsResponse, MiniAppTreeResponse,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    DomainChallengeDto, ManageSubmissionStatusResponse, MyAppSubmissionsResponse,
    MyVerifiedDomainsResponse, SubmitStoreAppRequest, SubmitStoreAppResponse,
    VerifyDomainChallengeResponse,
};

use crate::db::ServerDatabase;
use crate::db::fapp_repo_store::preview_fapp_url;
use crate::db::fapp_store::{APP_STATUS_PUBLISHED, APP_STATUS_UNPUBLISHED};
use crate::routes::fapp_apps::execute_store_submission;
use crate::routes::fapp_moderation::{
    execute_create_domain_challenge, execute_verify_domain_challenge, load_domain_verify_hmac_key,
    resolve_server_domain_verify_key_path,
};
use crate::server::AppState;

/// Server-side Cloud MiniApp Studio host bridge scoped to a single authenticated user.
pub struct CloudMiniAppStudioBridge {
    db: Arc<ServerDatabase>,
    submission_service: Arc<SubmissionService>,
    user_id: UserId,
    is_admin: bool,
    providers: ProviderRouter,
    public_base_url: String,
    allowed_workspace_root: Option<PathBuf>,
    domain_verify_key_path: Option<PathBuf>,
    state_weak: Option<std::sync::Weak<AppState>>,
}

impl std::fmt::Debug for CloudMiniAppStudioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudMiniAppStudioBridge")
            .field("user_id", &self.user_id.0)
            .field("is_admin", &self.is_admin)
            .field("public_base_url", &self.public_base_url)
            .field("has_workspace_root", &self.allowed_workspace_root.is_some())
            .finish()
    }
}

impl CloudMiniAppStudioBridge {
    /// Creates a new user-scoped [`CloudMiniAppStudioBridge`] (filesystem reads disabled by default
    /// until [`Self::with_allowed_workspace_root`] binds an isolated per-user root).
    pub fn new(
        db: Arc<ServerDatabase>,
        submission_service: Arc<SubmissionService>,
        user_id: UserId,
        is_admin: bool,
        providers: ProviderRouter,
        public_base_url: impl Into<String>,
    ) -> Self {
        Self {
            db,
            submission_service,
            user_id,
            is_admin,
            providers,
            public_base_url: public_base_url.into().trim().trim_end_matches('/').to_string(),
            allowed_workspace_root: None,
            domain_verify_key_path: None,
            state_weak: None,
        }
    }

    /// Confines any local directory preview reads strictly inside `root` (fail-closed).
    pub fn with_allowed_workspace_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.allowed_workspace_root = Some(root.into());
        self
    }

    /// Configures an explicit `0600` keyfile path for domain verification HMAC tokens.
    pub fn with_domain_verify_key_path(mut self, key_path: Option<PathBuf>) -> Self {
        self.domain_verify_key_path = key_path;
        self
    }

    /// Constructs a user-scoped [`CloudMiniAppStudioBridge`] from live server [`AppState`],
    /// strictly confining optional directory previews to `state.harness.user_workspace_root(user_id)`.
    pub fn from_app_state(
        state: &AppState,
        user_id: UserId,
        providers: ProviderRouter,
    ) -> Self {
        let submission_service = Arc::new(SubmissionService::new(
            Arc::clone(state.harness.state_db()),
            Arc::clone(state.harness.approvals()),
        ));
        let is_admin = crate::routes::hermes::caller_is_admin(state, user_id);
        let mut bridge = Self::new(
            Arc::clone(&state.db),
            submission_service,
            user_id,
            is_admin,
            providers,
            state.config.normalized_public_base_url(),
        )
        .with_allowed_workspace_root(state.harness.user_workspace_root(user_id))
        .with_domain_verify_key_path(resolve_server_domain_verify_key_path(&state.config));
        bridge.state_weak = state.self_weak.get().cloned();
        bridge
    }

    fn actor_uid(&self) -> i64 {
        self.user_id.0 as i64
    }

    fn format_launch_url(&self, rel_path: &str) -> String {
        if self.public_base_url.is_empty() {
            rel_path.to_string()
        } else {
            format!("{}{}", self.public_base_url, rel_path)
        }
    }
}

/// Strictly confines `raw_target` inside `allowed_root` without leaking existence of out-of-root
/// paths and rejecting parent traversal (`..`), control/NUL chars, and symlinks along the path.
fn resolve_confined_user_project_dir(raw_target: &str, allowed_root: &Path) -> Result<PathBuf, String> {
    if raw_target.is_empty()
        || raw_target.chars().any(|c| c == '\0' || c.is_control())
        || raw_target.contains('\\')
    {
        return Err("workspace confinement violation: invalid characters in project path".to_string());
    }
    let raw_path = Path::new(raw_target);
    for comp in raw_path.components() {
        if matches!(comp, Component::ParentDir | Component::Prefix(_)) {
            return Err("workspace confinement violation: parent traversal is forbidden".to_string());
        }
    }

    let canonical_root = std::fs::canonicalize(allowed_root).map_err(|_| {
        "workspace confinement violation: isolated user workspace root is unavailable".to_string()
    })?;

    // Check lexical containment BEFORE touching the target path on disk to prevent probing
    // arbitrary server paths (e.g. `/etc` or another tenant's workspace).
    let candidate = if raw_path.is_absolute() {
        if !raw_path.starts_with(allowed_root) && !raw_path.starts_with(&canonical_root) {
            return Err(
                "workspace confinement violation: project_dir must stay strictly within the caller's isolated workspace"
                    .to_string(),
            );
        }
        raw_path.to_path_buf()
    } else {
        canonical_root.join(raw_path)
    };

    // Walk every intermediate component beneath `canonical_root` and reject symlinks fail-closed.
    let rel = candidate
        .strip_prefix(&canonical_root)
        .or_else(|_| candidate.strip_prefix(allowed_root))
        .map_err(|_| {
            "workspace confinement violation: project_dir escapes isolated user workspace"
                .to_string()
        })?;
    let mut cursor = canonical_root.clone();
    for comp in rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                cursor.push(seg);
                let meta = std::fs::symlink_metadata(&cursor).map_err(|_| {
                    "workspace confinement violation: confined project directory does not exist"
                        .to_string()
                })?;
                if meta.file_type().is_symlink() {
                    return Err(
                        "workspace confinement violation: symlinks are forbidden inside user workspaces"
                            .to_string(),
                    );
                }
            }
            _ => {
                return Err(
                    "workspace confinement violation: unsupported path component".to_string()
                );
            }
        }
    }

    let canonical_target = std::fs::canonicalize(&cursor).map_err(|_| {
        "workspace confinement violation: confined project directory is unreadable".to_string()
    })?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(
            "workspace confinement violation: resolved path escapes isolated user workspace"
                .to_string(),
        );
    }
    if !canonical_target.is_dir() {
        return Err(
            "workspace confinement violation: confined target is not a directory".to_string(),
        );
    }
    Ok(canonical_target)
}

#[async_trait]
impl MiniAppStudioHostBridge for CloudMiniAppStudioBridge {
    fn current_user_id(&self) -> String {
        self.user_id.0.to_string()
    }

    fn client_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    fn submission_service(&self) -> Arc<SubmissionService> {
        Arc::clone(&self.submission_service)
    }

    fn review_provider_info(&self) -> ReviewQuotaProviderInfo {
        inspect_review_provider_info(&self.providers)
    }

    fn build_review_ai_driver(&self) -> Result<Arc<dyn AppReviewAiDriver>, String> {
        let info = inspect_review_provider_info(&self.providers);
        if !info.ready {
            return Err(info.message.unwrap_or_else(|| {
                "No usable real LLM provider is configured for Official AI Review. Configure a real AI provider in Settings first."
                    .to_string()
            }));
        }
        Ok(Arc::new(HermesAppReviewAiDriver::new(
            self.providers.clone(),
        )))
    }

    /// Strictly fail-closed: server-side Bot turns MUST NEVER self-approve user AI review quota.
    /// Returns an explicit `consent_required` error instructing interactive UI confirmation.
    async fn request_user_review_consent(
        &self,
        draft: &SubmissionDraft,
        provider: &ReviewQuotaProviderInfo,
    ) -> Result<bool, String> {
        Err(format!(
            "consent_required: explicit human ApproveOnce confirmation in the interactive Mobile, Web, Extension, or Desktop UI is required before spending AI review quota (~{} input / ~{} output tokens on {}:{}) for draft `{}` (app `{}`). Zero AI tokens were spent.",
            draft.preflight_report.estimated_input_tokens,
            draft.preflight_report.estimated_output_tokens,
            provider.provider_name,
            provider.model_id,
            draft.draft_id,
            draft.app_id,
        ))
    }

    fn notify_review_progress(&self, draft_id: &str, event: &ReviewProgressEvent) {
        tracing::info!(
            user_id = self.user_id.0,
            draft_id = %draft_id,
            event = ?event,
            "CloudMiniAppStudioBridge review progress update"
        );
    }

    async fn preview_install_fapp_project(
        &self,
        project_dir: &str,
    ) -> Result<MiniAppPreviewOutcome, String> {
        let trimmed = project_dir.trim();
        if trimmed.is_empty() {
            return Err("project_dir or app_id must not be empty".to_string());
        }

        // 1. Cloud-native preview by reverse-DNS `app_id` (enforces strict DB owner check; zero FS access).
        if is_valid_app_id(trimmed) {
            let (repo, rev_id, _, tree) = self
                .db
                .load_miniapp_revision_tree(
                    trimmed,
                    None,
                    Some(self.actor_uid()),
                    self.is_admin,
                    true,
                )
                .map_err(|e| format!("failed loading cloud repo `{trimmed}`: {e}"))?;
            let (packed_bytes, manifest) = tree
                .pack_preview_fapp()
                .map_err(|e| format!("failed packing cloud preview .fapp: {e}"))?;
            let rel_url = preview_fapp_url(&repo.app_id, &rev_id);
            let launch_url = self.format_launch_url(&rel_url);
            return Ok(MiniAppPreviewOutcome {
                app_id: manifest.id,
                slug: manifest.slug,
                version: manifest.version,
                launch_url: launch_url.clone(),
                opened_in_desktop: false,
                diagnostics: vec![
                    format!(
                        "Verified cloud preview .fapp ({} bytes) for revision `{rev_id}`",
                        packed_bytes.len()
                    ),
                    format!("Cloud preview download URL: {launch_url}"),
                ],
            });
        }

        // 2. Filesystem preview is strictly confined inside the caller's isolated per-user workspace root.
        let Some(ref allowed_root) = self.allowed_workspace_root else {
            return Err(
                "workspace confinement violation: filesystem preview is disabled; pass a reverse-DNS app_id instead"
                    .to_string(),
            );
        };
        let confined_dir = resolve_confined_user_project_dir(trimmed, allowed_root)?;
        let tree = MiniAppRevisionTree::from_directory(&confined_dir)
            .map_err(|e| format!("failed reading confined MiniApp directory: {e}"))?;
        let (packed_bytes, manifest) = tree
            .pack_preview_fapp()
            .map_err(|e| format!("failed packing cloud preview .fapp: {e}"))?;

        // Sync directory snapshot into the user's cloud repo so Mobile/Web can download `preview.fapp`.
        let existing_head = self.db.get_miniapp_repo_head_rev_id(&manifest.id);
        let mut upserts = Vec::with_capacity(tree.files.len());
        for entry in tree.entries() {
            let (text_content, base64_content) = if entry.is_binary {
                (
                    None,
                    Some(base64::engine::Engine::encode(
                        &base64::engine::general_purpose::STANDARD,
                        &entry.bytes,
                    )),
                )
            } else {
                match String::from_utf8(entry.bytes) {
                    Ok(s) => (Some(s), None),
                    Err(err) => (
                        None,
                        Some(base64::engine::Engine::encode(
                            &base64::engine::general_purpose::STANDARD,
                            err.as_bytes(),
                        )),
                    ),
                }
            };
            upserts.push(MiniAppFileUpsertDto {
                path: entry.path,
                text_content,
                base64_content,
            });
        }
        let commit_req = MiniAppCommitRequest {
            expected_parent_rev_id: existing_head,
            branch: None,
            message: format!("Cloud preview snapshot v{}", manifest.version),
            author_kind: MiniAppRepoAuthorKind::Bot,
            upserts,
            deletes: Vec::new(),
        };
        let committed = self
            .db
            .commit_miniapp_revision(&manifest.id, self.actor_uid(), self.is_admin, &commit_req)
            .map_err(|e| format!("failed syncing preview snapshot to cloud repo: {e}"))?;

        let launch_url = self.format_launch_url(&committed.preview_url);
        Ok(MiniAppPreviewOutcome {
            app_id: manifest.id,
            slug: manifest.slug,
            version: manifest.version,
            launch_url: launch_url.clone(),
            opened_in_desktop: false,
            diagnostics: vec![
                format!(
                    "Packed deterministic localDev preview .fapp ({} bytes)",
                    packed_bytes.len()
                ),
                format!("Synced cloud revision `{}`", committed.revision.rev_id),
                format!("Cloud preview download URL: {launch_url}"),
            ],
        })
    }

    async fn submit_to_official_store(
        &self,
        req: &SubmitStoreAppRequest,
    ) -> Result<SubmitStoreAppResponse, String> {
        let state_arc = self.state_weak.as_ref().and_then(|w| w.upgrade());
        match execute_store_submission(
            state_arc.as_ref(),
            &self.db,
            self.user_id,
            self.is_admin,
            req.clone(),
        )
        .await
        {
            Ok(resp) => Ok(resp),
            Err(resp) => {
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                    .await
                    .unwrap_or_default();
                let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|v| {
                        v.get("message")
                            .and_then(|m| m.as_str())
                            .map(ToOwned::to_owned)
                    })
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_string());
                Err(format!(
                    "Official App Store submission rejected ({status}): {detail}"
                ))
            }
        }
    }

    async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String> {
        let items = self
            .db
            .list_submissions_by_publisher(self.actor_uid())
            .map_err(|e| format!("failed listing store submissions: {e}"))?;
        Ok(MyAppSubmissionsResponse { items })
    }

    async fn manage_store_submission(
        &self,
        app_id: &str,
        action: &str,
        reason: Option<&str>,
    ) -> Result<ManageSubmissionStatusResponse, String> {
        let target_status = match action.trim().to_ascii_lowercase().as_str() {
            "unpublish" => APP_STATUS_UNPUBLISHED,
            "republish" => APP_STATUS_PUBLISHED,
            other => {
                return Err(format!(
                    "unsupported manage action `{other}` (expected `unpublish` or `republish`)"
                ));
            }
        };
        let updated = self
            .db
            .set_app_status(app_id, self.actor_uid(), self.is_admin, target_status)
            .map_err(|e| e.to_string())?;
        let message = match (target_status, reason.map(str::trim).filter(|s| !s.is_empty())) {
            (APP_STATUS_UNPUBLISHED, Some(r)) => {
                format!("App `{}` unpublished ({r})", updated.app_id)
            }
            (APP_STATUS_UNPUBLISHED, None) => {
                format!("App `{}` unpublished from the Fabushi App Store", updated.app_id)
            }
            _ => format!("App `{}` republished to the Fabushi App Store", updated.app_id),
        };
        Ok(ManageSubmissionStatusResponse {
            app_id: updated.app_id,
            status: updated.status,
            message,
        })
    }

    // --- Cloud MiniApp Repo, Versioning, Channels, GitHub Sync & Fork ---

    async fn get_repo_info(&self, app_id: &str) -> Result<MiniAppRepoInfoDto, String> {
        self.db
            .get_or_hydrate_miniapp_repo(app_id, Some(self.actor_uid()), self.is_admin)
            .map_err(|e| e.to_string())
    }

    async fn list_repo_revisions(&self, app_id: &str) -> Result<MiniAppRevisionsResponse, String> {
        self.db
            .list_miniapp_revisions(app_id, Some(self.actor_uid()), self.is_admin, None, None)
            .map_err(|e| e.to_string())
    }

    async fn get_repo_tree(
        &self,
        app_id: &str,
        rev_id: Option<&str>,
    ) -> Result<MiniAppTreeResponse, String> {
        self.db
            .get_miniapp_tree_response(app_id, rev_id, true, Some(self.actor_uid()), self.is_admin)
            .map_err(|e| e.to_string())
    }

    async fn get_repo_diff(
        &self,
        app_id: &str,
        from_rev_id: Option<&str>,
        to_rev_id: Option<&str>,
    ) -> Result<MiniAppDiffResponse, String> {
        self.db
            .diff_miniapp_revisions(
                app_id,
                from_rev_id,
                to_rev_id,
                Some(self.actor_uid()),
                self.is_admin,
            )
            .map_err(|e| e.to_string())
    }

    async fn commit_repo_changes(
        &self,
        app_id: &str,
        req: &MiniAppCommitRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        self.db
            .commit_miniapp_revision(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn revert_repo_revision(
        &self,
        app_id: &str,
        req: &MiniAppRevertRequest,
    ) -> Result<MiniAppCommitResponse, String> {
        self.db
            .revert_miniapp_revision(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn bump_repo_version(
        &self,
        app_id: &str,
        req: &MiniAppBumpVersionRequest,
    ) -> Result<MiniAppBumpVersionResponse, String> {
        self.db
            .bump_miniapp_version(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn update_app_channel(
        &self,
        app_id: &str,
        req: &MiniAppChannelUpdateRequest,
    ) -> Result<MiniAppChannelUpdateResponse, String> {
        self.db
            .set_miniapp_channel(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn update_repo_github_settings(
        &self,
        app_id: &str,
        req: &MiniAppGitHubLinkRequest,
    ) -> Result<MiniAppRepoInfoDto, String> {
        self.db
            .update_miniapp_github_settings(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn fork_store_app(
        &self,
        app_id: &str,
        req: &MiniAppForkRequest,
    ) -> Result<MiniAppForkResponse, String> {
        self.db
            .fork_miniapp_repo(app_id, self.actor_uid(), self.is_admin, req)
            .map_err(|e| e.to_string())
    }

    async fn create_domain_challenge(
        &self,
        host_or_url: &str,
    ) -> Result<DomainChallengeDto, String> {
        let key = load_domain_verify_hmac_key(self.domain_verify_key_path.as_deref())
            .map_err(|e| e.to_string())?;
        match execute_create_domain_challenge(&self.db, &key, self.user_id, self.is_admin, host_or_url)
        {
            Ok(dto) => Ok(dto),
            Err(resp) => {
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                    .await
                    .unwrap_or_default();
                let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(ToOwned::to_owned))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_string());
                Err(format!("Failed creating domain verification challenge ({status}): {detail}"))
            }
        }
    }

    async fn verify_domain_challenge(
        &self,
        challenge_id: &str,
        method: Option<&str>,
    ) -> Result<VerifyDomainChallengeResponse, String> {
        let key = load_domain_verify_hmac_key(self.domain_verify_key_path.as_deref())
            .map_err(|e| e.to_string())?;
        match execute_verify_domain_challenge(&self.db, &key, self.user_id, challenge_id, method)
            .await
        {
            Ok(resp) => Ok(resp),
            Err(resp) => {
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
                    .await
                    .unwrap_or_default();
                let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                    .ok()
                    .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(ToOwned::to_owned))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_string());
                Err(format!("Domain ownership verification failed ({status}): {detail}"))
            }
        }
    }

    async fn list_my_verified_domains(&self) -> Result<MyVerifiedDomainsResponse, String> {
        let domains = self
            .db
            .list_verified_domains_by_owner(self.actor_uid())
            .map_err(|e| format!("failed listing verified domains: {e}"))?;
        Ok(MyVerifiedDomainsResponse { domains })
    }
}
