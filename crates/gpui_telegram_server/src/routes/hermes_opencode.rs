//! OpenCode Agentic Runtime HTTP Routes (`OC-F20`..`OC-F27`).
//!
//! Mounts authenticated endpoints under `/api/v1/hermes/sessions/{id}/{fork,revert,unrevert,
//! take-back,export,import,share,mode,diff,btw,goal,permission-reply}` and
//! `/api/v1/hermes/worktrees[/{id}]`, plus the public read-only redacted share viewer
//! `GET /api/v1/hermes/shares/{token}` (and `/api/v1/fabushi/*` mirrors).

use crate::routes::err_resp;
use crate::server::{AppState, AuthBearer};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use gpui_telegram_agent::hermes::state_db::SessionRecord;
use gpui_telegram_agent::opencode::agents_config::{
    AgentMode, Delivery, SessionAgentModeState,
};
use gpui_telegram_agent::opencode::permissions::{
    PermissionPolicyEngine, PermissionReplyDecision, PermissionReplyRequest,
};
use gpui_telegram_agent::opencode::session_ops::{
    EXPORT_PAGE_LIMITS, ForkSessionRequest, MAX_INLINE_EXPORT_BYTES, SessionOpsError,
    ensure_session_record, export_session, fork_session, get_shared_snapshot,
    import_session_json_str, share_session, unshare_session,
};
use gpui_telegram_agent::opencode::snapshot::{SnapshotEngineRegistry, SnapshotError};
use gpui_telegram_agent::opencode::workflows::{
    BtwContextMessage, BtwEngine, BtwRequest, GoalCommand, GoalError, GoalLoopManager,
    MAX_ROUNDS, MAX_STALLS, WorktreeError, WorktreeManager,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

const MAX_OPENCODE_SESSION_MAP_ENTRIES: usize = 4_096;

/// Shared per-server runtime state backing all OpenCode agentic HTTP endpoints.
pub struct OpenCodeHttpRuntime {
    pub snapshots: SnapshotEngineRegistry,
    pub worktrees: WorktreeManager,
    pub goals: GoalLoopManager,
    pub btw: BtwEngine,
    pub session_modes: RwLock<HashMap<String, SessionAgentModeState>>,
    pub permissions: RwLock<HashMap<u64, PermissionPolicyEngine>>,
    pub session_workspaces: RwLock<HashMap<String, PathBuf>>,
    pub session_prompts: RwLock<HashMap<String, String>>,
    pub share_token_owners: RwLock<HashMap<String, u64>>,
    /// Server process boot UUID for `/goal` crash-pause guard (`processBoot`).
    pub process_boot: String,
}

impl OpenCodeHttpRuntime {
    pub fn new(data_root: PathBuf) -> Self {
        let goals = GoalLoopManager::new();
        let process_boot = goals.process_boot().to_string();
        Self {
            snapshots: SnapshotEngineRegistry::new(data_root.join("opencode_snapshots")),
            worktrees: WorktreeManager::new(data_root.join("opencode_worktrees")),
            goals,
            btw: BtwEngine::new(),
            session_modes: RwLock::new(HashMap::new()),
            permissions: RwLock::new(HashMap::new()),
            session_workspaces: RwLock::new(HashMap::new()),
            session_prompts: RwLock::new(HashMap::new()),
            share_token_owners: RwLock::new(HashMap::new()),
            process_boot,
        }
    }

    pub fn remember_workspace(&self, session_id: &str, workspace_dir: &Path) {
        if let Ok(mut guard) = self.session_workspaces.write() {
            if guard.len() >= MAX_OPENCODE_SESSION_MAP_ENTRIES && !guard.contains_key(session_id) {
                if let Some(evict) = guard.keys().next().cloned() {
                    guard.remove(&evict);
                }
            }
            guard.insert(session_id.to_string(), workspace_dir.to_path_buf());
        }
    }

    pub fn remember_prompt(&self, session_id: &str, prompt: &str) {
        if let Ok(mut guard) = self.session_prompts.write() {
            if guard.len() >= MAX_OPENCODE_SESSION_MAP_ENTRIES && !guard.contains_key(session_id) {
                if let Some(evict) = guard.keys().next().cloned() {
                    guard.remove(&evict);
                }
            }
            guard.insert(session_id.to_string(), prompt.to_string());
        }
    }

    fn remember_mode(&self, session_id: &str, mode_state: SessionAgentModeState) {
        if let Ok(mut guard) = self.session_modes.write() {
            if guard.len() >= MAX_OPENCODE_SESSION_MAP_ENTRIES && !guard.contains_key(session_id) {
                if let Some(evict) = guard.keys().next().cloned() {
                    guard.remove(&evict);
                }
            }
            guard.insert(session_id.to_string(), mode_state);
        }
    }

    fn remember_share_owner(&self, token: &str, user_id: u64) {
        if let Ok(mut guard) = self.share_token_owners.write() {
            if guard.len() >= MAX_OPENCODE_SESSION_MAP_ENTRIES && !guard.contains_key(token) {
                if let Some(evict) = guard.keys().next().cloned() {
                    guard.remove(&evict);
                }
            }
            guard.insert(token.to_string(), user_id);
        }
    }
}

/// Builds the router for all OpenCode session and worktree endpoints.
///
/// Note: `/api/v1/hermes/sessions/{id}/export` and `/api/v1/fabushi/sessions/{id}/export` already
/// mount `POST` in `server.rs`; their `GET` handler (`session_export_get`) is attached on the
/// existing route in `server.rs` to prevent duplicate-route panics in Axum. Likewise, canonical
/// `/api/v1/fabushi/worktrees` (`GET`/`POST`) and `/api/v1/fabushi/worktrees/{id}`
/// (`PATCH` + `DELETE`) are owned by `fabushi_harness::canonical_router()` so that merging both
/// routers never registers duplicate paths in Axum.
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // --- /api/v1/hermes/* OpenCode Session & Worktree Endpoints ---
        .route("/api/v1/hermes/sessions/import", post(session_import_post))
        .route("/api/v1/hermes/sessions/{id}/fork", post(session_fork_post))
        .route("/api/v1/hermes/sessions/{id}/diff", post(session_diff_post))
        .route("/api/v1/hermes/sessions/{id}/revert", post(session_revert_post))
        .route("/api/v1/hermes/sessions/{id}/unrevert", post(session_unrevert_post))
        .route("/api/v1/hermes/sessions/{id}/take-back", post(session_take_back_post))
        .route(
            "/api/v1/hermes/sessions/{id}/share",
            post(session_share_post).delete(session_share_delete),
        )
        .route("/api/v1/hermes/shares/{token}", get(shared_session_public_get))
        .route("/api/v1/hermes/sessions/{id}/mode", post(session_mode_post))
        .route(
            "/api/v1/hermes/sessions/{id}/permission-reply",
            post(session_permission_reply_post),
        )
        .route("/api/v1/hermes/sessions/{id}/btw", post(session_btw_post))
        .route("/api/v1/hermes/sessions/{id}/goal", post(session_goal_post))
        .route(
            "/api/v1/hermes/worktrees",
            get(worktrees_list_get).post(worktrees_create_post),
        )
        .route("/api/v1/hermes/worktrees/{id}", delete(worktree_delete))
        // --- /api/v1/fabushi/* Canonical Mirrors ---
        // (Canonical `/api/v1/fabushi/worktrees[/{id}]` routes are registered in
        // `fabushi_harness::canonical_router()` to avoid duplicate Axum routes.)
        .route("/api/v1/fabushi/sessions/import", post(session_import_post))
        .route("/api/v1/fabushi/sessions/{id}/fork", post(session_fork_post))
        .route("/api/v1/fabushi/sessions/{id}/diff", post(session_diff_post))
        .route("/api/v1/fabushi/sessions/{id}/revert", post(session_revert_post))
        .route("/api/v1/fabushi/sessions/{id}/unrevert", post(session_unrevert_post))
        .route("/api/v1/fabushi/sessions/{id}/take-back", post(session_take_back_post))
        .route(
            "/api/v1/fabushi/sessions/{id}/share",
            post(session_share_post).delete(session_share_delete),
        )
        .route("/api/v1/fabushi/shares/{token}", get(shared_session_public_get))
        .route("/api/v1/fabushi/sessions/{id}/mode", post(session_mode_post))
        .route(
            "/api/v1/fabushi/sessions/{id}/permission-reply",
            post(session_permission_reply_post),
        )
        .route("/api/v1/fabushi/sessions/{id}/btw", post(session_btw_post))
        .route("/api/v1/fabushi/sessions/{id}/goal", post(session_goal_post))
}

// ============================================================================
// Authorization & Store Helpers
// ============================================================================

fn authorize_opencode_session(
    state: &AppState,
    auth: &AuthBearer,
    sess: &SessionRecord,
) -> Result<(), Response> {
    if crate::routes::hermes::caller_is_admin(state, auth.user_id) {
        return Ok(());
    }
    if let Some(cid) = sess.chat_id {
        crate::routes::check_active_membership(
            state,
            gpui_telegram_core::types::ChatId(cid),
            auth.user_id,
        )?;
        return Ok(());
    }
    let caller_str = auth.user_id.0.to_string();
    let meta: Value = serde_json::from_str(&sess.metadata_json).unwrap_or_else(|_| json!({}));
    let is_owner = match meta.get("owner_user_id") {
        Some(Value::String(s)) => s == &caller_str,
        Some(Value::Number(n)) => n.to_string() == caller_str,
        _ => false,
    };
    if !is_owner {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Caller is not authorized to access this session",
        ));
    }
    Ok(())
}

fn ensure_authorized_session(
    state: &AppState,
    auth: &AuthBearer,
    session_id: &str,
) -> Result<(Arc<gpui_telegram_agent::hermes::HermesEngine>, SessionRecord), Response> {
    let engine = state.try_harness_agent_for_user(auth.user_id)?;
    let store = engine.store().clone();
    match store.get_session(session_id) {
        Ok(Some(sess)) => {
            authorize_opencode_session(state, auth, &sess)?;
            Ok((engine, sess))
        }
        Ok(None) => {
            let sess =
                ensure_session_record(&store, session_id, Some(&auth.user_id.0.to_string()))
                    .map_err(map_session_ops_err)?;
            Ok((engine, sess))
        }
        Err(err) => Err(err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_error",
            &err.to_string(),
        )),
    }
}

/// Strictly confines a caller-supplied path inside `auth.user_id`'s isolated workspace root
/// (`<harness_workspace_root>/users/u_<uid>`), rejecting `..` traversal, symlinks escaping
/// the root, and arbitrary host filesystem paths.
fn confine_user_workspace_path(
    state: &AppState,
    user_id: gpui_telegram_core::types::UserId,
    raw_path: &str,
) -> Result<PathBuf, Response> {
    use std::path::Component;
    let user_root = state.harness.user_workspace_root(user_id);
    std::fs::create_dir_all(&user_root).map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workspace_error",
            &format!("Failed to prepare user workspace root: {e}"),
        )
    })?;
    let canon_root = std::fs::canonicalize(&user_root).map_err(|e| {
        err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workspace_error",
            &format!("Failed to canonicalize user workspace root: {e}"),
        )
    })?;

    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_workspace_path",
            "Workspace path must be non-empty and contain no NUL bytes",
        ));
    }
    let input = Path::new(trimmed);
    for comp in input.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(err_resp(
                StatusCode::FORBIDDEN,
                "workspace_path_escape",
                "Parent directory traversal (`..`) is forbidden",
            ));
        }
    }
    let candidate = if input.is_absolute() {
        input.to_path_buf()
    } else {
        canon_root.join(input)
    };
    let resolved = if candidate.exists() {
        std::fs::canonicalize(&candidate).map_err(|e| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_workspace_path",
                &format!("Failed to resolve workspace path: {e}"),
            )
        })?
    } else {
        // Canonicalize the nearest existing ancestor so symlink escapes cannot bypass containment.
        let mut ancestor = candidate.as_path();
        let mut tail = Vec::new();
        while !ancestor.exists() {
            let Some(name) = ancestor.file_name() else {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Requested path escapes user workspace root",
                ));
            };
            tail.push(name.to_os_string());
            ancestor = ancestor.parent().unwrap_or_else(|| Path::new(""));
            if ancestor.as_os_str().is_empty() {
                return Err(err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Requested path escapes user workspace root",
                ));
            }
        }
        let mut rebuilt = std::fs::canonicalize(ancestor).map_err(|e| {
            err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_workspace_path",
                &format!("Failed to resolve workspace ancestor: {e}"),
            )
        })?;
        for seg in tail.into_iter().rev() {
            rebuilt.push(seg);
        }
        rebuilt
    };

    if !resolved.starts_with(&canon_root) {
        return Err(err_resp(
            StatusCode::FORBIDDEN,
            "workspace_path_escape",
            "Requested workspace/repository path is outside the caller's isolated workspace root",
        ));
    }
    Ok(resolved)
}

fn resolve_workspace_dir(
    state: &AppState,
    user_id: gpui_telegram_core::types::UserId,
    session_id: &str,
    payload: &Value,
) -> Result<PathBuf, Response> {
    let raw = payload
        .get("workspace_dir")
        .or_else(|| payload.get("directory"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(dir_str) = raw {
        let confined = confine_user_workspace_path(state, user_id, dir_str)?;
        state.opencode_runtime.remember_workspace(session_id, &confined);
        return Ok(confined);
    }

    if let Ok(guard) = state.opencode_runtime.session_workspaces.read() {
        if let Some(cached) = guard.get(session_id) {
            if let Ok(confined) =
                confine_user_workspace_path(state, user_id, &cached.to_string_lossy())
            {
                return Ok(confined);
            }
        }
    }

    let user_root = state.harness.user_workspace_root(user_id);
    let _ = std::fs::create_dir_all(&user_root);
    Ok(user_root)
}

fn map_snapshot_err(err: SnapshotError) -> Response {
    match err {
        SnapshotError::InvalidPath { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_path", &err.to_string())
        }
        SnapshotError::NoStagedRevert { .. } => {
            err_resp(StatusCode::CONFLICT, "no_staged_revert", &err.to_string())
        }
        other => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "snapshot_error",
            &other.to_string(),
        ),
    }
}

fn map_session_ops_err(err: SessionOpsError) -> Response {
    match err {
        SessionOpsError::SessionNotFound { .. } => {
            err_resp(StatusCode::NOT_FOUND, "session_not_found", &err.to_string())
        }
        SessionOpsError::MessageNotFound { .. } => {
            err_resp(StatusCode::NOT_FOUND, "message_not_found", &err.to_string())
        }
        SessionOpsError::ShareNotFound { .. } => err_resp(
            StatusCode::NOT_FOUND,
            "share_not_found",
            "Shared session snapshot not found or revoked",
        ),
        SessionOpsError::InvalidImport { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_import", &err.to_string())
        }
        SessionOpsError::PayloadTooLarge { .. } => err_resp(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            &err.to_string(),
        ),
        SessionOpsError::StorageError { .. } => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "storage_error",
            &err.to_string(),
        ),
    }
}

fn map_goal_err(err: GoalError) -> Response {
    match err {
        GoalError::EmptyObjective => {
            err_resp(StatusCode::BAD_REQUEST, "empty_objective", &err.to_string())
        }
        GoalError::NotFound(_) => err_resp(StatusCode::NOT_FOUND, "goal_not_found", &err.to_string()),
        GoalError::InvalidTransition { .. } => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_transition", &err.to_string())
        }
        GoalError::RevisionConflict { .. } => {
            err_resp(StatusCode::CONFLICT, "revision_conflict", &err.to_string())
        }
    }
}

fn map_worktree_err(err: WorktreeError) -> Response {
    match err {
        WorktreeError::InvalidRepo(_) | WorktreeError::InvalidBranch(_) => {
            err_resp(StatusCode::BAD_REQUEST, "invalid_worktree_request", &err.to_string())
        }
        WorktreeError::NotFound(_) => {
            err_resp(StatusCode::NOT_FOUND, "worktree_not_found", &err.to_string())
        }
        WorktreeError::DirtyWorktree { .. } => {
            err_resp(StatusCode::CONFLICT, "dirty_worktree", &err.to_string())
        }
        WorktreeError::GitCommandFailed(_) => err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "git_worktree_failed",
            &err.to_string(),
        ),
    }
}

// ============================================================================
// OC-F20: Shadow Git Snapshot Diff / Staged Revert / Unrevert / Take-Back
// ============================================================================

/// `POST /api/v1/hermes/sessions/{id}/diff`
pub async fn session_diff_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Option<Json<Value>>,
) -> Response {
    if let Err(resp) = ensure_authorized_session(&state, &auth, &session_id) {
        return resp;
    }
    let body = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let ws_dir = match resolve_workspace_dir(&state, auth.user_id, &session_id, &body) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let context_lines = body
        .get("context_lines")
        .and_then(Value::as_u64)
        .unwrap_or(3) as usize;
    let paths: Option<Vec<String>> = body
        .get("paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        });

    let project_id = format!("user_{}", auth.user_id.0);
    let snap_engine = state
        .opencode_runtime
        .snapshots
        .engine_for_workspace(&project_id, &ws_dir);

    let baseline = match snap_engine.ensure_session_baseline(&session_id) {
        Ok(Some(tree)) => tree,
        Ok(None) => {
            return (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "session_id": session_id,
                    "noop": true,
                    "diffs": [],
                    "files": [],
                    "changes": [],
                })),
            )
                .into_response();
        }
        Err(err) => return map_snapshot_err(err),
    };

    match snap_engine.diff(&baseline, None, context_lines, paths.as_deref()) {
        Ok(diffs) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "session_id": session_id,
                "baseline_tree": baseline,
                "diffs": diffs,
                "files": diffs,
                "changes": diffs,
            })),
        )
            .into_response(),
        Err(err) => map_snapshot_err(err),
    }
}

/// `POST /api/v1/hermes/sessions/{id}/revert`
pub async fn session_revert_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Option<Json<Value>>,
) -> Response {
    if let Err(resp) = ensure_authorized_session(&state, &auth, &session_id) {
        return resp;
    }
    let body = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let ws_dir = match resolve_workspace_dir(&state, auth.user_id, &session_id, &body) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let apply_files = body.get("files").and_then(Value::as_bool).unwrap_or(true);
    let message_id = body
        .get("message_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let paths: Option<Vec<String>> = body
        .get("paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        });

    let project_id = format!("user_{}", auth.user_id.0);
    let snap_engine = state
        .opencode_runtime
        .snapshots
        .engine_for_workspace(&project_id, &ws_dir);

    match snap_engine.stage_revert(&session_id, message_id, None, apply_files, paths) {
        Ok(outcome) => (StatusCode::OK, Json(outcome)).into_response(),
        Err(err) => map_snapshot_err(err),
    }
}

/// `POST /api/v1/hermes/sessions/{id}/unrevert`
pub async fn session_unrevert_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Option<Json<Value>>,
) -> Response {
    if let Err(resp) = ensure_authorized_session(&state, &auth, &session_id) {
        return resp;
    }
    let body = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let ws_dir = match resolve_workspace_dir(&state, auth.user_id, &session_id, &body) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let project_id = format!("user_{}", auth.user_id.0);
    let snap_engine = state
        .opencode_runtime
        .snapshots
        .engine_for_workspace(&project_id, &ws_dir);

    match snap_engine.unrevert(&session_id) {
        Ok(outcome) => (StatusCode::OK, Json(outcome)).into_response(),
        Err(err) => map_snapshot_err(err),
    }
}

/// `POST /api/v1/hermes/sessions/{id}/take-back`
pub async fn session_take_back_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Option<Json<Value>>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let body = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let ws_dir = match resolve_workspace_dir(&state, auth.user_id, &session_id, &body) {
        Ok(dir) => dir,
        Err(resp) => return resp,
    };
    let files = body.get("files").and_then(Value::as_bool).unwrap_or(false);
    let message_id = body
        .get("message_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let prompt_text = body
        .get("prompt")
        .or_else(|| body.get("draft"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            state
                .opencode_runtime
                .session_prompts
                .read()
                .ok()
                .and_then(|g| g.get(&session_id).cloned())
        })
        .or_else(|| {
            engine
                .store()
                .get_messages(&session_id, None)
                .ok()
                .and_then(|msgs| {
                    msgs.into_iter()
                        .rev()
                        .find(|m| m.role.eq_ignore_ascii_case("user"))
                        .map(|m| m.content)
                })
        })
        .unwrap_or_default();

    let project_id = format!("user_{}", auth.user_id.0);
    let snap_engine = state
        .opencode_runtime
        .snapshots
        .engine_for_workspace(&project_id, &ws_dir);

    match snap_engine.take_back(&session_id, message_id, prompt_text, files) {
        Ok(outcome) => (StatusCode::OK, Json(outcome)).into_response(),
        Err(err) => map_snapshot_err(err),
    }
}

// ============================================================================
// OC-F21: Session Fork, Adaptive Export/Import & Redacted Share/Unshare
// ============================================================================

/// `POST /api/v1/hermes/sessions/{id}/fork`
pub async fn session_fork_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Option<Json<Value>>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let body = payload.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let before_message_id = body
        .get("before_message_id")
        .or_else(|| body.get("before"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let store = engine.store().clone();
    let req = ForkSessionRequest {
        source_session_id: session_id,
        before_message_id,
        title,
        owner_user_id: Some(auth.user_id.0.to_string()),
    };
    match fork_session(&store, &req) {
        Ok(res) => (StatusCode::CREATED, Json(res)).into_response(),
        Err(err) => map_session_ops_err(err),
    }
}

/// `GET /api/v1/hermes/sessions/{id}/export`
///
/// Exports `{info, messages}` JSON using adaptive page shrinking (`200 -> 50 -> 10 -> 1`)
/// bounded by `MAX_INLINE_EXPORT_BYTES` (32 MiB).
pub async fn session_export_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let _export_ladder = (EXPORT_PAGE_LIMITS, MAX_INLINE_EXPORT_BYTES);
    let store = engine.store().clone();
    match export_session(&store, &session_id) {
        Ok(doc) => (StatusCode::OK, Json(doc)).into_response(),
        Err(err) => map_session_ops_err(err),
    }
}

/// `POST /api/v1/hermes/sessions/import`
pub async fn session_import_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let Ok(raw_str) = std::str::from_utf8(&body) else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_utf8",
            "Session import payload must be valid UTF-8 JSON",
        );
    };
    let engine = match state.try_harness_agent_for_user(auth.user_id) {
        Ok(eng) => eng,
        Err(resp) => return resp,
    };
    let store = engine.store().clone();
    match import_session_json_str(&store, raw_str, Some(&auth.user_id.0.to_string())) {
        Ok(res) => (StatusCode::CREATED, Json(res)).into_response(),
        Err(err) => map_session_ops_err(err),
    }
}

/// `POST /api/v1/hermes/sessions/{id}/share`
pub async fn session_share_post(
    auth: AuthBearer,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    _payload: Option<Json<Value>>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let mut extra_secrets = Vec::new();
    if let Some(auth_hdr) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let raw_tok = auth_hdr
            .trim()
            .strip_prefix("Bearer ")
            .or_else(|| auth_hdr.trim().strip_prefix("bearer "))
            .unwrap_or(auth_hdr.trim())
            .trim();
        if raw_tok.len() >= 8 {
            extra_secrets.push(raw_tok.to_string());
        }
    }
    let store = engine.store().clone();
    match share_session(&store, &session_id, &extra_secrets) {
        Ok(res) => {
            state
                .opencode_runtime
                .remember_share_owner(&res.share_token, auth.user_id.0);
            (StatusCode::CREATED, Json(res)).into_response()
        }
        Err(err) => map_session_ops_err(err),
    }
}

/// `DELETE /api/v1/hermes/sessions/{id}/share`
pub async fn session_share_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let store = engine.store().clone();
    match unshare_session(&store, &session_id) {
        Ok(res) => (StatusCode::OK, Json(res)).into_response(),
        Err(err) => map_session_ops_err(err),
    }
}

/// `GET /api/v1/hermes/shares/{token}` (public read-only redacted snapshot viewer).
pub async fn shared_session_public_get(
    State(state): State<Arc<AppState>>,
    AxumPath(token): AxumPath<String>,
) -> Response {
    let owner_uid = state
        .opencode_runtime
        .share_token_owners
        .read()
        .ok()
        .and_then(|g| g.get(&token).copied());
    if let Some(uid) = owner_uid {
        if let Ok(eng) = state.try_harness_agent_for_user(gpui_telegram_core::types::UserId(uid)) {
            if let Ok(snapshot) = get_shared_snapshot(eng.store(), &token) {
                return (StatusCode::OK, Json(snapshot)).into_response();
            }
        }
    }
    let cached_engines: Vec<Arc<gpui_telegram_agent::hermes::HermesEngine>> = state
        .harness
        .user_agents()
        .read()
        .values()
        .cloned()
        .collect();
    for eng in cached_engines {
        if let Ok(snapshot) = get_shared_snapshot(eng.store(), &token) {
            return (StatusCode::OK, Json(snapshot)).into_response();
        }
    }
    let store = state.fabushi_core().store().clone();
    match get_shared_snapshot(&store, &token) {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => map_session_ops_err(err),
    }
}

// ============================================================================
// OC-F22 & OC-F23: Agent Mode Switch & Permission Reply
// ============================================================================

/// `POST /api/v1/hermes/sessions/{id}/mode`
pub async fn session_mode_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let raw_mode = body
        .get("mode")
        .or_else(|| body.get("agent"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let next_mode = match AgentMode::parse(raw_mode) {
        Ok(mode) => mode,
        Err(err) => {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_agent_mode", &err.to_string());
        }
    };
    let delivery = match body
        .get("delivery")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("queue") => Delivery::Queue,
        _ => Delivery::Steer,
    };

    let result = engine.set_session_agent_mode(&session_id, next_mode, delivery);
    let synced_state = engine.session_agent_mode_state(&session_id);
    state
        .opencode_runtime
        .remember_mode(&session_id, synced_state);
    (StatusCode::OK, Json(result)).into_response()
}

/// `POST /api/v1/hermes/sessions/{id}/permission-reply`
pub async fn session_permission_reply_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = ensure_authorized_session(&state, &auth, &session_id) {
        return resp;
    }
    let request_id = body
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("perm_req")
        .to_string();
    let raw_decision = body
        .get("decision")
        .or_else(|| body.get("reply"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let decision = match PermissionReplyDecision::parse(raw_decision) {
        Ok(d) => d,
        Err(err) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_permission_decision",
                &err.to_string(),
            );
        }
    };
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let pattern = body
        .get("pattern")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let guidance = body
        .get("guidance")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let Ok(mut perms_map) = state.opencode_runtime.permissions.write() else {
        return err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "lock_error",
            "permission engine lock unavailable",
        );
    };
    if perms_map.len() >= MAX_OPENCODE_SESSION_MAP_ENTRIES
        && !perms_map.contains_key(&auth.user_id.0)
    {
        if let Some(evict) = perms_map.keys().next().copied() {
            perms_map.remove(&evict);
        }
    }
    let user_perms = perms_map
        .entry(auth.user_id.0)
        .or_insert_with(PermissionPolicyEngine::new);
    let outcome = user_perms.apply_reply(
        &session_id,
        PermissionReplyRequest {
            request_id,
            decision,
            action,
            pattern,
            guidance,
        },
    );
    (StatusCode::OK, Json(outcome)).into_response()
}

// ============================================================================
// OC-F26: Isolated `/btw`, Autonomous `/goal` Loop & Managed Git Worktrees
// ============================================================================

/// `POST /api/v1/hermes/sessions/{id}/btw`
pub async fn session_btw_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let (engine, _sess) = match ensure_authorized_session(&state, &auth, &session_id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let question = body
        .get("question")
        .or_else(|| body.get("prompt"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if question.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_question",
            "question or prompt is required for /btw",
        );
    }

    // Read-only snapshot of main session messages; `/btw` NEVER appends to main transcript.
    let context_snapshot: Vec<BtwContextMessage> = engine
        .store()
        .get_messages(&session_id, None)
        .unwrap_or_default()
        .into_iter()
        .map(|m| BtwContextMessage {
            role: m.role,
            content: m.content,
        })
        .collect();

    match state.opencode_runtime.btw.answer_side_question(
        BtwRequest {
            session_id,
            question,
            context_snapshot,
        },
        None,
    ) {
        Ok(resp) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "btw_id": resp.btw_id,
                "session_id": resp.session_id,
                "question": resp.question,
                "answer": resp.answer,
                "reply": resp.answer,
                "isolated": resp.isolated,
                "main_transcript_mutated": resp.main_transcript_mutated,
                "context_messages_read": resp.context_messages_read,
                "created_at_ms": resp.created_at_ms,
            })),
        )
            .into_response(),
        Err(msg) => err_resp(StatusCode::BAD_REQUEST, "btw_error", &msg),
    }
}

/// `POST /api/v1/hermes/sessions/{id}/goal`
pub async fn session_goal_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = ensure_authorized_session(&state, &auth, &session_id) {
        return resp;
    }
    let action_raw = body
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());
    let objective = body
        .get("objective")
        .or_else(|| body.get("goal"))
        .or_else(|| body.get("prompt"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let cmd = match action_raw.as_deref() {
        Some("start") | Some("set") | Some("arm") => GoalCommand::Start { objective },
        Some("pause") => GoalCommand::Pause,
        Some("resume") => GoalCommand::Resume,
        Some("clear") | Some("stop") => GoalCommand::Clear,
        Some("status") => GoalCommand::Status,
        None if !objective.is_empty() => GoalCommand::Start { objective },
        None => GoalCommand::Status,
        Some(other) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_goal_action",
                &format!("Unsupported /goal action '{other}'"),
            );
        }
    };

    match state.opencode_runtime.goals.execute(&session_id, cmd) {
        Ok(goal_state) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "session_id": goal_state.session_id,
                "status": goal_state.status.as_str(),
                "state": goal_state.status.as_str(),
                "objective": goal_state.objective,
                "round": goal_state.round,
                "max_rounds": MAX_ROUNDS,
                "stalls": goal_state.stalls,
                "max_stalls": MAX_STALLS,
                "revision": goal_state.revision,
                "processBoot": state.opencode_runtime.process_boot,
                "pause_reason": goal_state.pause_reason,
                "goal": goal_state,
            })),
        )
            .into_response(),
        Err(err) => map_goal_err(err),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct WorktreeListQuery {
    pub repo_path: Option<String>,
    pub directory: Option<String>,
    pub branch: Option<String>,
    pub q: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct WorktreeDeleteQuery {
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/v1/hermes/worktrees`
pub async fn worktrees_create_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let repo_raw = body
        .get("repo_path")
        .or_else(|| body.get("directory"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(repo_str) = repo_raw else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "missing_repo_path",
            "repo_path or directory is required",
        );
    };
    let confined_repo = match confine_user_workspace_path(&state, auth.user_id, repo_str) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let branch = body.get("branch").and_then(Value::as_str);
    let base_ref = body.get("base_ref").and_then(Value::as_str);
    let owner_id = auth.user_id.0.to_string();

    match state
        .opencode_runtime
        .worktrees
        .create_worktree(&owner_id, &confined_repo, branch, base_ref)
    {
        Ok(rec) => (
            StatusCode::CREATED,
            Json(json!({
                "ok": true,
                "worktree_id": rec.worktree_id,
                "id": rec.id,
                "path": rec.path.display().to_string(),
                "worktree_path": rec.path.display().to_string(),
                "directory": rec.path.display().to_string(),
                "repo_path": rec.repo_path.display().to_string(),
                "branch": rec.branch,
                "head_sha": rec.head_sha,
                "created_at_ms": rec.created_at_ms,
            })),
        )
            .into_response(),
        Err(err) => map_worktree_err(err),
    }
}

/// `GET /api/v1/hermes/worktrees`
pub async fn worktrees_list_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorktreeListQuery>,
) -> Response {
    let owner_id = auth.user_id.0.to_string();
    let repo_filter = match q
        .repo_path
        .as_deref()
        .or(q.directory.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match confine_user_workspace_path(&state, auth.user_id, raw) {
            Ok(p) => Some(p),
            Err(resp) => return resp,
        },
        None => None,
    };
    let branch_query = q.branch.as_deref().or(q.q.as_deref());

    let items = state.opencode_runtime.worktrees.list_worktrees(
        &owner_id,
        repo_filter.as_deref(),
        branch_query,
    );
    let branches = repo_filter
        .as_deref()
        .and_then(|repo| {
            state
                .opencode_runtime
                .worktrees
                .search_branches(repo, branch_query)
                .ok()
        })
        .unwrap_or_default();

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "worktrees": items,
            "items": items,
            "branches": branches,
        })),
    )
        .into_response()
}

/// `DELETE /api/v1/hermes/worktrees/{id}`
pub async fn worktree_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    AxumPath(worktree_id): AxumPath<String>,
    Query(q): Query<WorktreeDeleteQuery>,
) -> Response {
    let owner_id = auth.user_id.0.to_string();
    match state
        .opencode_runtime
        .worktrees
        .delete_worktree(&owner_id, &worktree_id, q.force)
    {
        Ok(rec) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "deleted": true,
                "worktree_id": rec.worktree_id,
                "id": rec.id,
                "branch": rec.branch,
            })),
        )
            .into_response(),
        Err(err) => map_worktree_err(err),
    }
}
