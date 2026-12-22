//! Canonical `/api/v1/fabushi/*` Unified Agent Harness HTTP routes, Unified RPC v3,
//! multi-agent orchestration, worktrees, artifacts, diff review, vault search, webhooks,
//! automations, agent fleet, relay, and Tower legacy prefix-rewrite compatibility layer.
//!
//! Backed strictly by `fabushi_harness::server_ops::FabushiServerOps` on a single per-user
//! `FabushiStateDb` (zero `orca_core`, `orca_bots`, or `orca_ide` dependencies).

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderName, HeaderValue, Request, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Json, Response},
    routing::{delete, get, patch, post, put},
};
use fabushi_harness::feed::{
    CreateFeedPostInput, FabushiFeedService, FeedActionKind, FeedAttachmentCard,
    FeedAuthorIdentity, FeedBrief, FeedCardTone, FeedChecklistItem, FeedDriverError, FeedError,
    FeedGenerationOutcome, FeedIconKind, FeedPost, FeedPreviewCard, FeedRankedItem,
    FeedScheduleState, FeedSeverity, FeedSignalKind, FeedSnapshot, FeedSourceLink,
    FeedTasteProfile, FeedTriggerKind, UpdateFeedPostPatch,
};
use fabushi_harness::mcp::{BotRelayGrant, RelayToolAuth, RelayToolRegistration};
use fabushi_harness::memory::MemoryAddOutcome;
use fabushi_harness::server_ops::{CreateBotInput, PatchBotInput, ServerOpsError};
use gpui_telegram_core::types::{ChatId, UserId};
use gpui_telegram_proto::fabushi_harness_contracts::{
    FABUSHI_CANONICAL_API_PREFIX, FABUSHI_CANONICAL_PREFIX_HEADER, FABUSHI_DEPRECATED_API_PREFIXES,
    FabushiErrorDetail, FabushiFeedAttachmentCardDto, FabushiFeedBriefDto,
    FabushiFeedChecklistItemDto, FabushiFeedCreatePostRequest, FabushiFeedDeleteResponse,
    FabushiFeedGenerateRequest, FabushiFeedGenerateResponse, FabushiFeedMarkReadRequest,
    FabushiFeedPostDto, FabushiFeedPreviewCardDto, FabushiFeedRankedItemDto,
    FabushiFeedReorderRequest, FabushiFeedReorderResponse, FabushiFeedScheduleDto,
    FabushiFeedSnapshotResponse, FabushiFeedSourceLinkDto, FabushiFeedTasteProfileDto,
    FabushiFeedUpdateBriefRequest, FabushiFeedUpdateBriefResponse, FabushiFeedUpdatePostRequest,
    FabushiProviderUnavailableDto, FabushiRpcRequest, FabushiRpcResponse,
};
use gpui_telegram_proto::miniapp_contracts::{ChatCallbackRequest, PeerBotActionResult};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::routes::{fabushi_federation, fabushi_tasks, fabushi_workflows, magpie_api};
use crate::server::{AppState, AuthBearer};

#[derive(Debug, Default, Deserialize)]
pub struct HarnessToolsQuery {
    pub q: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct OptionalQueryFilter {
    pub q: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    pub worktree_id: Option<String>,
    pub run_id: Option<String>,
    pub recipient: Option<String>,
}

/// Returns `true` when `path` targets a deprecated legacy prefix (`/api/v1/hermes/*`,
/// `/api/v1/orca/*`, `/api/v1/magpie/*`, `/api/v1/openbot/*`) rather than canonical `/api/v1/fabushi/*`.
pub fn is_deprecated_legacy_prefix(path: &str) -> bool {
    FABUSHI_DEPRECATED_API_PREFIXES.iter().any(|prefix| {
        path == *prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Rewrites a deprecated legacy API path (`/api/v1/{hermes,orca,magpie,openbot}/*`) into its
/// canonical `/api/v1/fabushi/*` path so legacy clients stay 100% compatible without registering
/// hundreds of duplicated Axum `.route(...)` entries.
pub fn rewrite_legacy_api_path(path: &str) -> Option<String> {
    if let Some(rest) = path.strip_prefix("/api/v1/magpie/v1/") {
        return Some(format!("/api/v1/fabushi/gateway/v1/{rest}"));
    }
    if let Some(rest) = path.strip_prefix("/api/v1/magpie/") {
        return Some(format!("/api/v1/fabushi/magpie/{rest}"));
    }
    if let Some(rest) = path.strip_prefix("/api/v1/hermes/") {
        if rest == "worktrees" || rest.starts_with("worktrees/") {
            return None;
        }
        return Some(format!("/api/v1/fabushi/{rest}"));
    }
    if let Some(rest) = path.strip_prefix("/api/v1/openbot/") {
        return Some(format!("/api/v1/fabushi/{rest}"));
    }
    if let Some(rest) = path.strip_prefix("/api/v1/orca/") {
        if rest == "ide/orca-yaml/parse" {
            return Some("/api/v1/fabushi/ide/config/parse".to_string());
        }
        for ide_top in [
            "ide/worktrees",
            "ide/artifacts",
            "ide/diff-annotations",
            "ide/vault",
            "ide/plugins",
        ] {
            if rest == ide_top || rest.starts_with(&format!("{ide_top}/")) {
                let stripped = rest.strip_prefix("ide/").unwrap_or(rest);
                return Some(format!("/api/v1/fabushi/{stripped}"));
            }
        }
        if let Some(after_bots) = rest.strip_prefix("bots/") {
            if let Some(bot_id) = after_bots.strip_suffix("/telegram/link") {
                return Some(format!("/api/v1/fabushi/bots/{bot_id}/im/link"));
            }
            if let Some(bot_id) = after_bots.strip_suffix("/telegram/card") {
                return Some(format!("/api/v1/fabushi/bots/{bot_id}/im/card"));
            }
        }
        return Some(format!("/api/v1/fabushi/{rest}"));
    }
    None
}

/// Attaches a Tower fallback dispatcher rewriting deprecated legacy prefix requests onto
/// canonical `/api/v1/fabushi/*` with `Deprecation: true` and `X-Fabushi-Canonical-Prefix`.
pub fn attach_legacy_prefix_rewrite_fallback(router: Router) -> Router {
    let canonical_target = router.clone();
    router.fallback(move |mut req: Request<Body>| {
        let target = canonical_target.clone();
        async move {
            let orig_path = req.uri().path().to_string();
            let Some(new_path) = rewrite_legacy_api_path(&orig_path) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let path_and_query = match req.uri().query() {
                Some(q) => format!("{new_path}?{q}"),
                None => new_path,
            };
            let new_uri = match path_and_query.parse::<Uri>() {
                Ok(uri) => uri,
                Err(err) => {
                    tracing::warn!(
                        phase = "legacy_prefix_rewrite",
                        error_code = "invalid_rewritten_uri",
                        error = %err,
                        "Rejected legacy API request whose rewritten URI failed to parse"
                    );
                    return crate::routes::err_resp_with_hint(
                        StatusCode::BAD_REQUEST,
                        "invalid_uri",
                        "Invalid request path or query encoding",
                        "Use the canonical `/api/v1/fabushi/*` URL with valid URL encoding.",
                    );
                }
            };
            *req.uri_mut() = new_uri;
            let mut resp = match target.oneshot(req).await {
                Ok(r) => r,
                Err(err) => {
                    tracing::error!(
                        phase = "legacy_prefix_rewrite",
                        error_code = "legacy_rewrite_dispatch_failed",
                        error = %err,
                        "Failed dispatching rewritten legacy API request"
                    );
                    return crate::routes::err_resp_with_hint(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "internal_error",
                        "Failed dispatching rewritten legacy API request",
                        "Retry using the canonical `/api/v1/fabushi/*` endpoint directly.",
                    );
                }
            };
            let headers = resp.headers_mut();
            headers.insert(
                HeaderName::from_static("deprecation"),
                HeaderValue::from_static("true"),
            );
            headers.insert(
                HeaderName::from_static(FABUSHI_CANONICAL_PREFIX_HEADER),
                HeaderValue::from_static(FABUSHI_CANONICAL_API_PREFIX),
            );
            resp
        }
    })
}

/// Axum middleware attaching deprecation headers to directly-mounted legacy routes.
pub async fn legacy_prefix_deprecation_middleware(req: Request<Body>, next: Next) -> Response {
    let deprecated = is_deprecated_legacy_prefix(req.uri().path());
    let mut resp = next.run(req).await;
    if deprecated {
        let headers = resp.headers_mut();
        headers.insert(
            HeaderName::from_static("deprecation"),
            HeaderValue::from_static("true"),
        );
        headers.insert(
            HeaderName::from_static(FABUSHI_CANONICAL_PREFIX_HEADER),
            HeaderValue::from_static(FABUSHI_CANONICAL_API_PREFIX),
        );
    }
    resp
}

fn ops_err(err: ServerOpsError) -> Response {
    let status =
        StatusCode::from_u16(err.http_status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let safe_msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512);
    if status.is_server_error() {
        tracing::error!(
            status = status.as_u16(),
            error_code = err.code(),
            phase = "fabushi_harness_route",
            error = %safe_msg,
            "Fabushi harness route returned 5xx error"
        );
    } else {
        tracing::debug!(
            status = status.as_u16(),
            error_code = err.code(),
            phase = "fabushi_harness_route",
            error = %safe_msg,
            "Fabushi harness route returned client error"
        );
    }
    (
        status,
        Json(json!({
            "error": {
                "code": err.code(),
                "message": safe_msg,
                "hint": err.hint(),
            }
        })),
    )
        .into_response()
}

fn ok_json<T: serde::Serialize>(val: T) -> Response {
    (StatusCode::OK, Json(val)).into_response()
}

fn created_json<T: serde::Serialize>(val: T) -> Response {
    (StatusCode::CREATED, Json(val)).into_response()
}

fn str_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// 1. Unified Harness Diagnostics, Tool Catalog & RPC v3
// ---------------------------------------------------------------------------

pub async fn harness_status(_auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let dto = state.harness.health_dto();
    let status = if dto.healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(dto)).into_response()
}

pub async fn harness_overview(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let user_engine = match state.try_harness_agent_for_user(auth.user_id) {
        Ok(eng) => eng,
        Err(resp) => return resp,
    };
    let pending_db = user_engine
        .store()
        .list_approvals(None, true)
        .map(|v| v.len())
        .unwrap_or(0);
    let pending_mem = user_engine
        .security()
        .read()
        .map(|s| s.approvals.pending.len())
        .unwrap_or(0);
    let gate_pending = state.approval_gates.read().await.len();
    let dto = state
        .harness
        .overview_dto(pending_db.max(pending_mem).saturating_add(gate_pending));
    ok_json(dto)
}

pub async fn harness_tools_list(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HarnessToolsQuery>,
) -> Response {
    ok_json(
        state
            .harness
            .tool_catalog_response(query.q.as_deref(), query.limit.unwrap_or(10)),
    )
}

/// Ensures `ws.ops` has a per-user Layer 1 [`fabushi_harness::browser_service::LiveBrowserRpcService`]
/// attached, wired to `state.extension_hub` (plus an optional local/headless `BotBrowserOrchestrator`
/// when `FABUSHI_SERVER_ENABLE_HEADLESS_BROWSER=1` is explicitly configured).
pub(crate) fn ensure_user_browser_rpc(
    state: &AppState,
    ws: &crate::harness_service::FabushiUserWorkspace,
) -> Arc<dyn fabushi_harness::browser_service::FabushiBrowserRpcHandler> {
    let member_id = ws.user_id.raw().to_string();
    let browser_dir = ws.data_dir.join("browser_service");
    let extension_hub = Arc::clone(&state.extension_hub);

    ws.ops.ensure_browser_rpc_with(move || {
        let mut service = fabushi_harness::browser_service::LiveBrowserRpcService::new(
            fabushi_harness::browser_service::LiveBrowserRpcConfig::new(browser_dir.clone())
                .with_default_member_id(member_id.clone()),
        )
        .with_extension_hub(extension_hub);

        let enable_headless = std::env::var("FABUSHI_SERVER_ENABLE_HEADLESS_BROWSER")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            });
        if enable_headless {
            let key_store = bot_browser::FileMasterKeyStore::new(
                browser_dir.join("vault_master.key"),
            );
            match bot_browser::CredentialVault::open(
                browser_dir.join("credential_vault.db"),
                &key_store,
            ) {
                Ok(vault) => {
                    let vault = Arc::new(vault);
                    let orch = Arc::new(bot_browser::orchestrator::BotBrowserOrchestrator::new(
                        bot_browser::orchestrator::OrchestratorConfig::new(
                            browser_dir.join("orchestrator"),
                        ),
                        Arc::clone(&vault),
                    ));
                    if let Ok(profile_mgr) =
                        bot_browser::FingerprintProfileManager::open(&browser_dir, Arc::clone(&vault))
                    {
                        let profile_mgr = Arc::new(profile_mgr);
                        let bridges = Arc::new(bot_browser::ProxyBridgeManager::new());
                        let pool = Arc::new(bot_browser::CefEngineHostPool::new(
                            &browser_dir,
                            bot_browser::engine::engine_root_dir(&browser_dir),
                        ));
                        orch.attach_fingerprint_runtime(
                            Arc::clone(&profile_mgr),
                            Arc::clone(&bridges),
                            Arc::clone(&pool),
                        );
                    }
                    service = service.with_orchestrator(orch);
                }
                Err(err) => {
                    tracing::warn!(
                        member_id = %member_id,
                        phase = "server_browser_rpc_init",
                        error = %err,
                        "Headless BotBrowserOrchestrator vault init failed (fail-closed); serving extension-backed browser RPC only"
                    );
                }
            }
        }
        Arc::new(service)
    })
}

pub async fn handle_rpc(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<FabushiRpcRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let _ = ensure_user_browser_rpc(&state, &ws);
    let browser_ctx = fabushi_harness::browser_service::BrowserRpcContext::new(
        auth.user_id.raw().to_string(),
        "http_rpc",
    );
    match ws
        .ops
        .dispatch_rpc_with_context(&req.method, req.params, Some(&browser_ctx))
        .await
    {
        Ok(result) => ok_json(FabushiRpcResponse::ok(result)),
        Err(err) => {
            let status =
                StatusCode::from_u16(err.http_status_code()).unwrap_or(StatusCode::BAD_REQUEST);
            (
                status,
                Json(FabushiRpcResponse::err(err.code(), err.to_string())),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct BrowserProfilesListQuery {
    os_family: Option<String>,
    bot_id: Option<String>,
    only_bot_accessible: Option<bool>,
    include_templates: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct BrowserProfileDeleteQuery {
    remove_storage: Option<bool>,
}

fn parse_optional_json_object(body: &Bytes) -> Result<serde_json::Map<String, Value>, Response> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(serde_json::Map::new());
    }
    let val: Value = serde_json::from_slice(body).map_err(|err| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {
                    "code": "invalid_json",
                    "message": format!("Invalid JSON body: {err}"),
                }
            })),
        )
            .into_response()
    })?;
    match val {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(serde_json::Map::new()),
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {
                    "code": "invalid_argument",
                    "message": "Request body must be a JSON object",
                }
            })),
        )
            .into_response()),
    }
}

async fn dispatch_browser_profiles_rest(
    auth: AuthBearer,
    state: &AppState,
    params: Value,
    success_status: StatusCode,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(resp) => return resp,
    };
    let handler = ensure_user_browser_rpc(state, &ws);
    let browser_ctx = fabushi_harness::browser_service::BrowserRpcContext::new(
        auth.user_id.raw().to_string(),
        "http_rest",
    );
    match handler
        .handle_browser_rpc(&browser_ctx, "browser.profiles", params)
        .await
    {
        Ok(result) => (success_status, Json(result)).into_response(),
        Err(err) => {
            let status = StatusCode::from_u16(err.http_status_code())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            (
                status,
                Json(json!({
                    "error": {
                        "code": err.code(),
                        "message": fabushi_harness::engine::p0::bounded_diag_snippet(&err.to_string(), 512),
                        "remediation": err.remediation(),
                    }
                })),
            )
                .into_response()
        }
    }
}

async fn browser_profiles_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<BrowserProfilesListQuery>,
) -> Response {
    let mut map = serde_json::Map::new();
    map.insert("action".to_string(), json!("list"));
    if let Some(os) = query.os_family {
        map.insert("os_family".to_string(), json!(os));
    }
    if let Some(bid) = query.bot_id {
        map.insert("bot_id".to_string(), json!(bid));
    }
    if let Some(only) = query.only_bot_accessible {
        map.insert("only_bot_accessible".to_string(), json!(only));
    }
    if let Some(inc) = query.include_templates {
        map.insert("include_templates".to_string(), json!(inc));
    }
    dispatch_browser_profiles_rest(auth, &state, Value::Object(map), StatusCode::OK).await
}

async fn browser_profiles_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let mut map = match parse_optional_json_object(&body) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    map.insert("action".to_string(), json!("create"));
    dispatch_browser_profiles_rest(auth, &state, Value::Object(map), StatusCode::CREATED).await
}

async fn browser_profiles_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(profile_id): Path<String>,
) -> Response {
    dispatch_browser_profiles_rest(
        auth,
        &state,
        json!({ "action": "get", "profile_id": profile_id }),
        StatusCode::OK,
    )
    .await
}

async fn browser_profiles_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(profile_id): Path<String>,
    body: Bytes,
) -> Response {
    let mut map = match parse_optional_json_object(&body) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    map.insert("action".to_string(), json!("update"));
    map.insert("profile_id".to_string(), json!(profile_id));
    dispatch_browser_profiles_rest(auth, &state, Value::Object(map), StatusCode::OK).await
}

async fn browser_profiles_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(profile_id): Path<String>,
    Query(query): Query<BrowserProfileDeleteQuery>,
) -> Response {
    dispatch_browser_profiles_rest(
        auth,
        &state,
        json!({
            "action": "delete",
            "profile_id": profile_id,
            "remove_storage": query.remove_storage.unwrap_or(false),
        }),
        StatusCode::OK,
    )
    .await
}

async fn browser_profiles_test_proxy(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(profile_id): Path<String>,
    body: Bytes,
) -> Response {
    let mut map = match parse_optional_json_object(&body) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    map.insert("action".to_string(), json!("test_proxy"));
    map.insert("profile_id".to_string(), json!(profile_id));
    dispatch_browser_profiles_rest(auth, &state, Value::Object(map), StatusCode::OK).await
}

async fn browser_profiles_audit(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(profile_id): Path<String>,
    body: Bytes,
) -> Response {
    let mut map = match parse_optional_json_object(&body) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    map.insert("action".to_string(), json!("audit"));
    map.insert("profile_id".to_string(), json!(profile_id));
    dispatch_browser_profiles_rest(auth, &state, Value::Object(map), StatusCode::OK).await
}

// ---------------------------------------------------------------------------
// 2. Agent Fleet, Memory, Tidy-Up, Items, Groups & Packages
// ---------------------------------------------------------------------------

async fn bots_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_bots() {
        Ok(list) => ok_json(list),
        Err(e) => ops_err(e),
    }
}

async fn bots_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let input = CreateBotInput {
        id: str_field(&body, &["id", "bot_id"]).map(str::to_string),
        name: str_field(&body, &["name"]).unwrap_or("").to_string(),
        agent: str_field(&body, &["agent"]).map(str::to_string),
        soul_md: str_field(&body, &["soul_md", "soulMd"]).map(str::to_string),
        avatar: str_field(&body, &["avatar"]).map(str::to_string),
        avatar_color: str_field(&body, &["avatar_color", "avatarColor"]).map(str::to_string),
        skill_projects: Vec::new(),
        metadata: BTreeMap::new(),
    };
    match ws.ops.bots().create_bot(input) {
        Ok(bot) => created_json(bot),
        Err(e) => ops_err(e),
    }
}

async fn bots_templates() -> Response {
    ok_json(json!([
        { "id": "coding", "name": "Coding Agent", "agent": "fabushi" },
        { "id": "research", "name": "Research Assistant", "agent": "fabushi" },
        { "id": "ops", "name": "Ops Monitor", "agent": "fabushi" }
    ]))
}

async fn bots_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().get_bot(&bot_id) {
        Ok(bot) => ok_json(bot),
        Err(e) => ops_err(e),
    }
}

async fn bots_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let patch = PatchBotInput {
        name: str_field(&body, &["name"]).map(str::to_string),
        agent: str_field(&body, &["agent"]).map(str::to_string),
        soul_md: str_field(&body, &["soul_md", "soulMd"]).map(str::to_string),
        avatar: str_field(&body, &["avatar"]).map(str::to_string),
        avatar_color: str_field(&body, &["avatar_color", "avatarColor"]).map(str::to_string),
        ..Default::default()
    };
    match ws.ops.bots().patch_bot(&bot_id, patch) {
        Ok(bot) => ok_json(bot),
        Err(e) => ops_err(e),
    }
}

async fn bots_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().delete_bot(&bot_id) {
        Ok(deleted) => ok_json(json!({ "deleted": deleted, "bot_id": bot_id })),
        Err(e) => ops_err(e),
    }
}

async fn bots_memory_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Query(q): Query<OptionalQueryFilter>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    if let Err(e) = ws.ops.bots().get_bot(&bot_id) {
        return ops_err(e);
    }
    let query = q.q.or(q.query).unwrap_or_default();
    match ws
        .ops
        .bots()
        .search_memory(&query, Some(&bot_id), q.limit.unwrap_or(25))
    {
        Ok(hits) => ok_json(json!({ "bot_id": bot_id, "hits": hits })),
        Err(e) => ops_err(e),
    }
}

async fn bots_memory_write(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    if let Err(e) = ws.ops.bots().get_bot(&bot_id) {
        return ops_err(e);
    }
    let content = str_field(&body, &["content", "text", "fact"]).unwrap_or("");
    if content.is_empty() {
        return ops_err(ServerOpsError::InvalidArgument("missing `content`".into()));
    }
    match ws
        .ops
        .bots()
        .add_memory_fact(&bot_id, content, Vec::new(), true)
    {
        Ok(MemoryAddOutcome::Added { fact_id }) => {
            ok_json(json!({ "outcome": "added", "fact_id": fact_id }))
        }
        Ok(MemoryAddOutcome::BlockedByReaddGuard {
            fact_preview,
            forgotten_at_ms,
            expires_at_ms,
        }) => ok_json(json!({
            "outcome": "blocked_by_readd_guard",
            "fact_preview": fact_preview,
            "forgotten_at_ms": forgotten_at_ms,
            "expires_at_ms": expires_at_ms,
        })),
        Err(e) => ops_err(e),
    }
}

async fn bots_memory_forget(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    if let Err(e) = ws.ops.bots().get_bot(&bot_id) {
        return ops_err(e);
    }
    let text = str_field(&body, &["fact", "query", "content", "text"]).unwrap_or("");
    match ws.ops.bots().forget_memory_fact(text) {
        Ok(removed) => ok_json(json!({ "removed": removed })),
        Err(e) => ops_err(e),
    }
}

async fn bots_tidy_up(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    if let Err(e) = ws.ops.bots().get_bot(&bot_id) {
        return ops_err(e);
    }
    if let Some(draft) = body.get("draft") {
        let mut applied = 0usize;
        let mut blocked_by_readd_guard = 0usize;
        let mut failed = 0usize;
        if let Some(learned) = draft.get("learned").and_then(Value::as_array) {
            for item in learned {
                if let Some(line) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    match ws
                        .ops
                        .bots()
                        .add_memory_fact(&bot_id, line, vec!["tidy_up".into()], false)
                    {
                        Ok(fabushi_harness::memory::MemoryAddOutcome::Added { .. }) => {
                            applied += 1;
                        }
                        Ok(fabushi_harness::memory::MemoryAddOutcome::BlockedByReaddGuard { .. }) => {
                            blocked_by_readd_guard += 1;
                        }
                        Err(err) => {
                            failed += 1;
                            tracing::warn!(
                                bot_id = %bot_id,
                                phase = "bots_tidy_up_apply",
                                error_code = err.code(),
                                error = %err,
                                "Failed applying tidy-up memory fact"
                            );
                        }
                    }
                }
            }
        }
        return ok_json(json!({
            "outcome": "applied",
            "bot_id": bot_id,
            "facts_applied": applied,
            "facts_blocked_by_readd_guard": blocked_by_readd_guard,
            "facts_failed": failed,
        }));
    }
    // Honest fail-closed unavailable when no real LLM provider or explicit draft is supplied.
    let dto = FabushiProviderUnavailableDto {
        error: FabushiErrorDetail {
            code: "tidy_up_provider_unavailable".to_string(),
            message: "No configured LLM provider available for autonomous tidy-up; provide an explicit `draft` or configure a provider.".to_string(),
        },
        outcome: "unavailable".to_string(),
        provider_configured: false,
        memory_service_ready: true,
    };
    (StatusCode::SERVICE_UNAVAILABLE, Json(dto)).into_response()
}

async fn bots_items_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_items(&bot_id) {
        Ok(items) => ok_json(items),
        Err(e) => ops_err(e),
    }
}

async fn bots_items_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let title = str_field(&body, &["title"])
        .unwrap_or("Untitled")
        .to_string();
    let desc = str_field(&body, &["body", "description"])
        .unwrap_or("")
        .to_string();
    let prio = str_field(&body, &["priority"]).map(str::to_string);
    match ws.ops.bots().create_item(&bot_id, title, desc, prio) {
        Ok(item) => created_json(item),
        Err(e) => ops_err(e),
    }
}

async fn bots_up_next_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_up_next(&bot_id) {
        Ok(items) => ok_json(items),
        Err(e) => ops_err(e),
    }
}

async fn bots_up_next_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let prompt = str_field(&body, &["prompt", "text"])
        .unwrap_or("")
        .to_string();
    match ws.ops.bots().enqueue_up_next(&bot_id, prompt) {
        Ok(item) => created_json(item),
        Err(e) => ops_err(e),
    }
}

async fn bots_package_export(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().export_bot_package(&bot_id) {
        Ok(pkg) => ok_json(pkg),
        Err(e) => ops_err(e),
    }
}

async fn bots_package_import(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().import_bot_package(body) {
        Ok(bot) => created_json(bot),
        Err(e) => ops_err(e),
    }
}

async fn groups_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_groups() {
        Ok(g) => ok_json(g),
        Err(e) => ops_err(e),
    }
}

async fn groups_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let name = str_field(&body, &["name"]).unwrap_or("Group").to_string();
    let desc = str_field(&body, &["description"]).unwrap_or("").to_string();
    let members = body
        .get("member_bot_ids")
        .or_else(|| body.get("members"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    match ws.ops.bots().create_group(name, members, desc) {
        Ok(g) => created_json(g),
        Err(e) => ops_err(e),
    }
}

// ---------------------------------------------------------------------------
// 3. Webhooks & Automations (Strict Tenant-Isolated Routing)
// ---------------------------------------------------------------------------

async fn webhooks_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_webhooks() {
        Ok(hooks) => ok_json(hooks),
        Err(e) => ops_err(e),
    }
}

async fn webhooks_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let bot_id = str_field(&body, &["bot_id", "botId"])
        .unwrap_or("")
        .to_string();
    let name = str_field(&body, &["name"]).unwrap_or("Webhook").to_string();
    let raw_secret = match body.get("secret") {
        None | Some(Value::Null) => format!("whsec_{}", uuid::Uuid::new_v4().simple()),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(other) => {
            return ops_err(ServerOpsError::InvalidArgument(
                fabushi_harness::engine::p0::format_actionable_error(
                    "webhook creation failed",
                    "secret",
                    fabushi_harness::engine::p0::json_type_name(other),
                    "non-empty string signing secret (or omit `secret` to auto-generate one)",
                    "omit `secret` or pass a non-empty string",
                ),
            ));
        }
    };
    match ws.ops.bots().create_webhook(bot_id, name, &raw_secret) {
        Ok(rec) => {
            state.register_harness_webhook_owner(rec.id.clone(), auth.user_id);
            let mut out = serde_json::to_value(&rec).unwrap_or_else(|_| json!({}));
            if let Some(obj) = out.as_object_mut() {
                obj.insert("secret".to_string(), Value::String(raw_secret));
            }
            created_json(out)
        }
        Err(e) => ops_err(e),
    }
}

async fn webhooks_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().delete_webhook(&hook_id) {
        Ok(deleted) => ok_json(json!({ "deleted": deleted })),
        Err(e) => ops_err(e),
    }
}

fn extract_webhook_secret(headers: &axum::http::HeaderMap) -> Option<String> {
    for name in ["x-webhook-secret", "x-fabushi-webhook-secret"] {
        if let Some(raw) = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(raw.to_string());
        }
    }
    if let Some(auth_val) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if auth_val.len() > 7 && auth_val[..7].eq_ignore_ascii_case("bearer ") {
            let token = auth_val[7..].trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    None
}

async fn webhooks_ingest(
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // Security: require a non-empty webhook secret header BEFORE scanning user workspaces
    // to block unauthenticated hook_id enumeration and workspace scan DoS.
    let Some(provided_secret) = extract_webhook_secret(&headers) else {
        return ops_err(ServerOpsError::Unauthorized(
            "missing webhook signing secret".into(),
        ));
    };
    let Some(ws) = state.resolve_harness_workspace_for_webhook(&hook_id, None) else {
        return ops_err(ServerOpsError::Unauthorized(
            "invalid webhook credentials".into(),
        ));
    };
    let event = str_field(&body, &["event", "type"])
        .unwrap_or("webhook")
        .to_string();
    match ws
        .ops
        .bots()
        .ingest_webhook(&hook_id, Some(&provided_secret), event, body)
    {
        Ok(call) => ok_json(call),
        Err(e) => ops_err(e),
    }
}

async fn webhooks_calls(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(hook_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    // Enforce strict tenant isolation: webhook must exist in caller's own workspace.
    let owns = ws
        .ops
        .bots()
        .list_webhooks()
        .map(|list| list.iter().any(|h| h.id == hook_id))
        .unwrap_or(false);
    if !owns {
        return ops_err(ServerOpsError::NotFound(format!("webhook `{hook_id}`")));
    }
    match ws.ops.bots().list_webhook_calls(&hook_id) {
        Ok(calls) => ok_json(calls),
        Err(e) => ops_err(e),
    }
}

async fn automations_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().list_automations() {
        Ok(list) => ok_json(list),
        Err(e) => ops_err(e),
    }
}

async fn automations_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let bot_id = str_field(&body, &["bot_id", "botId"])
        .unwrap_or("")
        .to_string();
    let kind = str_field(&body, &["kind"])
        .unwrap_or("watch_pr")
        .to_string();
    let target = str_field(&body, &["target", "pr_url", "repo"])
        .unwrap_or("")
        .to_string();
    match ws.ops.bots().create_automation(bot_id, kind, target, body) {
        Ok(rec) => created_json(rec),
        Err(e) => ops_err(e),
    }
}

async fn automations_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(watch_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().get_automation(&watch_id) {
        Ok(rec) => ok_json(rec),
        Err(e) => ops_err(e),
    }
}

async fn automations_wake(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(watch_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().wake_automation(&watch_id) {
        Ok(rec) => ok_json(rec),
        Err(e) => ops_err(e),
    }
}

// ---------------------------------------------------------------------------
// 4. Orchestration, Worktrees, Artifacts, Diff Review, Vault, Relay & IDE
// ---------------------------------------------------------------------------

async fn orch_runs_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().list_runs() {
        Ok(runs) => ok_json(runs),
        Err(e) => ops_err(e),
    }
}

async fn orch_runs_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let title = str_field(&body, &["title", "name"])
        .unwrap_or("Orchestration Run")
        .to_string();
    let host_id = str_field(&body, &["host_id"]).map(str::to_string);
    match ws.ops.workspace().create_run(title, host_id, body) {
        Ok(run) => created_json(run),
        Err(e) => ops_err(e),
    }
}

async fn orch_run_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().get_run(&run_id) {
        Ok(run) => ok_json(run),
        Err(e) => ops_err(e),
    }
}

async fn orch_tasks_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = str_field(&body, &["run_id"]).unwrap_or("default");
    let title = str_field(&body, &["title"]).unwrap_or("Task").to_string();
    let assignee = str_field(&body, &["assignee"]).map(str::to_string);
    let deps = body
        .get("dependencies")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    match ws
        .ops
        .workspace()
        .create_task(run_id, title, assignee, deps)
    {
        Ok(t) => created_json(t),
        Err(e) => ops_err(e),
    }
}

async fn orch_task_transition(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(task_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = str_field(&body, &["run_id"]).unwrap_or("default");
    let status = str_field(&body, &["status"]).unwrap_or("completed");
    let output = body.get("output").cloned();
    match ws
        .ops
        .workspace()
        .transition_task(run_id, &task_id, status, output)
    {
        Ok(t) => ok_json(t),
        Err(e) => ops_err(e),
    }
}

async fn orch_mailbox_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<OptionalQueryFilter>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = q.run_id.as_deref().unwrap_or("default");
    match ws
        .ops
        .workspace()
        .check_mailbox(run_id, q.recipient.as_deref())
    {
        Ok(msgs) => ok_json(msgs),
        Err(e) => ops_err(e),
    }
}

async fn orch_messages_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = str_field(&body, &["run_id"]).unwrap_or("default");
    let from = str_field(&body, &["from"]).unwrap_or("agent").to_string();
    let to = str_field(&body, &["to"]).unwrap_or("all").to_string();
    let kind = str_field(&body, &["kind"]).unwrap_or("note").to_string();
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    match ws
        .ops
        .workspace()
        .send_mailbox_message(run_id, from, to, kind, payload)
    {
        Ok(msg) => created_json(msg),
        Err(e) => ops_err(e),
    }
}

async fn orch_gates_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = str_field(&body, &["run_id"]).unwrap_or("default");
    let title = str_field(&body, &["title"])
        .unwrap_or("Approval Gate")
        .to_string();
    match ws.ops.workspace().create_gate(run_id, title) {
        Ok(g) => created_json(g),
        Err(e) => ops_err(e),
    }
}

async fn orch_gate_resolve(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(gate_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let run_id = str_field(&body, &["run_id"]).unwrap_or("default");
    let status = str_field(&body, &["status", "decision"]).unwrap_or("approved");
    let resolution = body.get("resolution").cloned();
    match ws
        .ops
        .workspace()
        .resolve_gate(run_id, &gate_id, status, resolution)
    {
        Ok(g) => ok_json(g),
        Err(e) => ops_err(e),
    }
}

async fn orch_hosts_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().list_hosts() {
        Ok(h) => ok_json(h),
        Err(e) => ops_err(e),
    }
}

async fn orch_hosts_register(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let host_id = str_field(&body, &["host_id", "id"])
        .unwrap_or("remote")
        .to_string();
    let display = str_field(&body, &["display_name", "name"])
        .unwrap_or(&host_id)
        .to_string();
    let endpoint = str_field(&body, &["endpoint"]).map(str::to_string);
    match ws.ops.workspace().register_host(host_id, display, endpoint) {
        Ok(h) => created_json(h),
        Err(e) => ops_err(e),
    }
}

async fn orch_hosts_select(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let host_id = str_field(&body, &["host_id", "id"]).unwrap_or("local");
    match ws.ops.workspace().select_host(host_id) {
        Ok(h) => ok_json(h),
        Err(e) => ops_err(e),
    }
}

async fn worktrees_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().list_worktrees() {
        Ok(list) => ok_json(list),
        Err(e) => ops_err(e),
    }
}

/// Strictly confines a caller-supplied repository path inside the caller's isolated harness
/// workspace directory (`ws.data_dir`), blocking empty/NUL strings, `..` traversal, symlinks
/// (including dangling symlinks) pointing outside the workspace, and arbitrary host paths.
fn confine_workspace_repo_path(
    ws_root: &std::path::Path,
    raw_path: &str,
) -> Result<PathBuf, Response> {
    use std::path::{Component, Path as FsPath};

    std::fs::create_dir_all(ws_root).map_err(|e| {
        crate::routes::err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workspace_error",
            &format!("Failed to prepare user workspace root: {e}"),
        )
    })?;
    let canon_ws_dir = std::fs::canonicalize(ws_root).map_err(|e| {
        crate::routes::err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "workspace_error",
            &format!("Failed to canonicalize user workspace root: {e}"),
        )
    })?;

    let trimmed = raw_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(crate::routes::err_resp(
            StatusCode::FORBIDDEN,
            "workspace_path_escape",
            "Repository path must be non-empty and contain no NUL bytes",
        ));
    }

    let input = FsPath::new(trimmed);
    for comp in input.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "workspace_path_escape",
                "Parent directory traversal (`..`) is forbidden",
            ));
        }
    }

    let candidate = if input.is_absolute() {
        input.to_path_buf()
    } else {
        canon_ws_dir.join(input)
    };

    let resolved = if candidate.exists() {
        std::fs::canonicalize(&candidate).map_err(|_| {
            crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "workspace_path_escape",
                "Requested repository path is outside the caller's isolated workspace root",
            )
        })?
    } else {
        // Canonicalize the nearest existing ancestor so symlinks (including dangling ones)
        // cannot escape the isolated workspace root.
        let mut ancestor = candidate.as_path();
        let mut tail = Vec::new();
        while !ancestor.exists() {
            if std::fs::symlink_metadata(ancestor).is_ok() {
                return Err(crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Symlink targets outside the caller's isolated workspace root are forbidden",
                ));
            }
            let Some(name) = ancestor.file_name() else {
                return Err(crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Requested repository path escapes user workspace root",
                ));
            };
            tail.push(name.to_os_string());
            ancestor = ancestor.parent().unwrap_or_else(|| FsPath::new(""));
            if ancestor.as_os_str().is_empty() {
                return Err(crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Requested repository path escapes user workspace root",
                ));
            }
        }
        let mut rebuilt = std::fs::canonicalize(ancestor).map_err(|_| {
            crate::routes::err_resp(
                StatusCode::FORBIDDEN,
                "workspace_path_escape",
                "Requested repository path is outside the caller's isolated workspace root",
            )
        })?;
        for seg in tail.into_iter().rev() {
            rebuilt.push(seg);
        }
        rebuilt
    };

    if !resolved.starts_with(&canon_ws_dir) {
        return Err(crate::routes::err_resp(
            StatusCode::FORBIDDEN,
            "workspace_path_escape",
            "Requested repository path is outside the caller's isolated workspace root",
        ));
    }
    Ok(resolved)
}

async fn worktrees_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let canon_ws_dir = match confine_workspace_repo_path(&ws.data_dir, ".") {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let explicit_repo_root = ["repo_root", "repoRoot", "path"]
        .iter()
        .find_map(|k| body.get(*k).filter(|v| !v.is_null()));
    let repo_root = match explicit_repo_root {
        Some(raw_val) => {
            let Some(raw_str) = raw_val.as_str() else {
                return crate::routes::err_resp(
                    StatusCode::FORBIDDEN,
                    "workspace_path_escape",
                    "Repository path must be a valid string inside the caller's isolated workspace",
                );
            };
            match confine_workspace_repo_path(&ws.data_dir, raw_str) {
                Ok(confined) => confined,
                Err(resp) => return resp,
            }
        }
        None => canon_ws_dir.clone(),
    };
    let branch = str_field(&body, &["branch"]);
    let label = str_field(&body, &["label"]).map(str::to_string);
    match ws
        .ops
        .workspace()
        .create_worktree_confined(&repo_root, &canon_ws_dir, branch, label)
    {
        Ok(wt) => created_json(wt),
        Err(ServerOpsError::Workspace(
            fabushi_harness::workspace::WorkspaceError::PathEscape { .. },
        )) => crate::routes::err_resp(
            StatusCode::FORBIDDEN,
            "workspace_path_escape",
            "Resolved git repository escapes the caller's isolated workspace root",
        ),
        Err(e) => ops_err(e),
    }
}

async fn worktrees_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let label = str_field(&body, &["label"]).map(str::to_string);
    let port = match body.get("proxy_port") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64().and_then(|p| u16::try_from(p).ok()) {
            Some(p) if p >= 1 => Some(p),
            _ => {
                return ops_err(ServerOpsError::InvalidArgument(
                    fabushi_harness::engine::p0::format_actionable_error(
                        "worktree patch failed",
                        "proxy_port",
                        &v.to_string(),
                        "integer TCP port in 1..=65535",
                        "pass a valid port such as {\"proxy_port\": 3000} or omit `proxy_port`",
                    ),
                ));
            }
        },
    };
    match ws.ops.workspace().patch_worktree(&id, label, port) {
        Ok(wt) => ok_json(wt),
        Err(e) => ops_err(e),
    }
}

async fn worktrees_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().delete_worktree(&id) {
        Ok(true) => ok_json(json!({ "deleted": true, "id": id })),
        Ok(false) => {
            let owner_id = auth.user_id.0.to_string();
            let removed = state
                .opencode_runtime
                .worktrees
                .delete_worktree(&owner_id, &id, false)
                .is_ok();
            if removed {
                ok_json(json!({ "deleted": true, "id": id }))
            } else {
                ops_err(ServerOpsError::NotFound(format!("worktree `{id}`")))
            }
        }
        Err(e) => ops_err(e),
    }
}

async fn worktrees_ports(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().registered_worktree_ports() {
        Ok(ports) => ok_json(ports),
        Err(e) => ops_err(e),
    }
}

async fn artifacts_list(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().list_artifacts() {
        Ok(list) => ok_json(list),
        Err(e) => ops_err(e),
    }
}

async fn artifacts_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let kind = str_field(&body, &["kind"])
        .unwrap_or("markdown")
        .to_string();
    let title = str_field(&body, &["title"])
        .unwrap_or("Artifact")
        .to_string();
    let content_type = str_field(&body, &["content_type"])
        .unwrap_or("text/markdown")
        .to_string();
    let text = str_field(&body, &["body", "content"])
        .unwrap_or("")
        .to_string();
    match ws
        .ops
        .workspace()
        .create_artifact(kind, title, content_type, text, BTreeMap::new())
    {
        Ok(art) => created_json(art),
        Err(e) => ops_err(e),
    }
}

async fn artifacts_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().get_artifact(&id) {
        Ok(art) => ok_json(art),
        Err(e) => ops_err(e),
    }
}

async fn artifacts_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().delete_artifact(&id) {
        Ok(deleted) => ok_json(json!({ "deleted": deleted })),
        Err(e) => ops_err(e),
    }
}

async fn diff_annotations_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<OptionalQueryFilter>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws
        .ops
        .workspace()
        .list_diff_annotations(q.worktree_id.as_deref())
    {
        Ok(list) => ok_json(list),
        Err(e) => ops_err(e),
    }
}

async fn diff_annotations_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let wt_id = str_field(&body, &["worktree_id"]).map(str::to_string);
    let file_path = str_field(&body, &["file_path", "path"])
        .unwrap_or("")
        .to_string();
    let line = match body.get("line") {
        None | Some(Value::Null) => 1u32,
        Some(v) => match v.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if n >= 1 => n,
            _ => {
                return ops_err(ServerOpsError::InvalidArgument(
                    fabushi_harness::engine::p0::format_actionable_error(
                        "diff annotation creation failed",
                        "line",
                        &v.to_string(),
                        "1-indexed positive integer (1..=4294967295)",
                        "pass e.g. {\"file_path\": \"src/lib.rs\", \"line\": 12, \"comment\": \"...\"}",
                    ),
                ));
            }
        },
    };
    let comment = str_field(&body, &["comment", "body"])
        .unwrap_or("")
        .to_string();
    let author = str_field(&body, &["author"]).unwrap_or("user").to_string();
    match ws
        .ops
        .workspace()
        .create_diff_annotation(wt_id, file_path, line, comment, author)
    {
        Ok(rec) => created_json(rec),
        Err(e) => ops_err(e),
    }
}

async fn vault_search(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(q): Query<OptionalQueryFilter>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let query = q.q.or(q.query).unwrap_or_default();
    match ws
        .ops
        .workspace()
        .search_vault(&query, q.limit.unwrap_or(20))
    {
        Ok(hits) => ok_json(hits),
        Err(e) => ops_err(e),
    }
}

async fn vault_index(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let doc_id = str_field(&body, &["doc_id", "id"]).map(str::to_string);
    let title = str_field(&body, &["title"])
        .unwrap_or("Document")
        .to_string();
    let path = str_field(&body, &["path"]).unwrap_or("").to_string();
    let text = str_field(&body, &["body", "content"])
        .unwrap_or("")
        .to_string();
    match ws
        .ops
        .workspace()
        .index_vault_doc(doc_id, title, path, text)
    {
        Ok(doc) => created_json(doc),
        Err(e) => ops_err(e),
    }
}

async fn plugins_list() -> Response {
    ok_json(json!({ "plugins": [], "status": "disabled_in_unified_harness" }))
}

async fn ide_usage(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.summary() {
        Ok(sum) => ok_json(sum),
        Err(e) => ops_err(e),
    }
}

async fn ide_profile_state_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().get_profile_state() {
        Ok(v) => ok_json(v),
        Err(e) => ops_err(e),
    }
}

async fn ide_profile_state_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.workspace().set_profile_state(body) {
        Ok(v) => ok_json(v),
        Err(e) => ops_err(e),
    }
}

async fn relay_start(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.ops.bots().ensure_tool_relay().await {
        Ok(relay) => {
            ok_json(json!({ "running": true, "endpoint": format!("http://{}", relay.addr()) }))
        }
        Err(e) => ops_err(e),
    }
}

async fn relay_status(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let ep = ws
        .ops
        .bots()
        .tool_relay()
        .map(|r| format!("http://{}", r.addr()));
    ok_json(json!({ "running": ep.is_some(), "endpoint": ep }))
}

async fn relay_register_tool(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let tool_handle = str_field(&body, &["tool_handle", "handle", "name"])
        .unwrap_or("")
        .to_string();
    let upstream_url = str_field(&body, &["upstream_url", "url"])
        .unwrap_or("")
        .to_string();
    let allowed_folders: HashSet<String> = body
        .get("allowed_folders")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let allow_all_folders = body
        .get("allow_all_folders")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    if let Some(raw_headers) = body.get("headers") {
        let Some(obj) = raw_headers.as_object() else {
            return ops_err(ServerOpsError::InvalidArgument(
                fabushi_harness::engine::p0::format_actionable_error(
                    "relay tool registration failed",
                    "headers",
                    fabushi_harness::engine::p0::json_type_name(raw_headers),
                    "JSON object mapping header names to string values",
                    "pass {\"headers\": {\"X-Api-Version\": \"2025-01\"}}",
                ),
            ));
        };
        for (k, v) in obj {
            let Some(s) = v.as_str() else {
                return ops_err(ServerOpsError::InvalidArgument(
                    fabushi_harness::engine::p0::format_actionable_error(
                        "relay tool registration failed",
                        &format!("headers.{k}"),
                        fabushi_harness::engine::p0::json_type_name(v),
                        "string header value",
                        "ensure every value in `headers` is a JSON string",
                    ),
                ));
            };
            headers.insert(k.clone(), s.to_string());
        }
    }
    let auth_cfg = if headers.is_empty() {
        RelayToolAuth::None
    } else {
        RelayToolAuth::StaticHeaders(headers)
    };
    let reg = RelayToolRegistration {
        tool_handle,
        upstream_url,
        allowed_folders,
        allow_all_folders,
        auth: auth_cfg,
    };
    match ws.ops.bots().register_relay_tool(reg).await {
        Ok(()) => ok_json(json!({ "registered": true })),
        Err(e) => ops_err(e),
    }
}

async fn relay_register_grant(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let bot_id = str_field(&body, &["bot_id", "botId"])
        .unwrap_or("")
        .to_string();
    let token = str_field(&body, &["token"]).unwrap_or("").to_string();
    let folder = str_field(&body, &["folder"])
        .unwrap_or("default")
        .to_string();
    let allowed_tools: HashSet<String> = body
        .get("allowed_tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let allow_all_tools = body
        .get("allow_all_tools")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let grant = BotRelayGrant {
        bot_id,
        owner_id: format!("user_{}", auth.user_id.0),
        token,
        folder,
        allowed_tools,
        allow_all_tools,
    };
    match ws.ops.bots().register_relay_grant(grant).await {
        Ok(()) => ok_json(json!({ "granted": true })),
        Err(e) => ops_err(e),
    }
}

async fn relay_revoke(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let Some(bot_id) = str_field(&body, &["bot_id", "botId"]) else {
        return ops_err(ServerOpsError::InvalidArgument(
            fabushi_harness::engine::p0::format_actionable_error(
                "relay revoke failed",
                "bot_id",
                "<missing>",
                "non-empty bot_id string",
                "pass {\"bot_id\": \"bot_<id>\"}",
            ),
        ));
    };
    ok_json(json!({ "revoked": ws.ops.bots().revoke_relay_bot(bot_id) }))
}

async fn im_link_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let chat_id = ws.im_links.read().get(&bot_id).copied();
    ok_json(json!({ "bot_id": bot_id, "chat_id": chat_id }))
}

async fn im_link_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(bot_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let Some(chat_id) = body.get("chat_id").and_then(Value::as_i64).filter(|&id| id > 0) else {
        return ops_err(ServerOpsError::InvalidArgument(
            fabushi_harness::engine::p0::format_actionable_error(
                "IM chat link failed",
                "chat_id",
                &body
                    .get("chat_id")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "<missing>".to_string()),
                "positive integer chat_id (> 0)",
                "pass {\"chat_id\": 1001}",
            ),
        ));
    };
    ws.im_links.write().insert(bot_id.clone(), chat_id);
    ok_json(json!({ "bot_id": bot_id, "chat_id": chat_id, "linked": true }))
}

/// Handles inline keyboard callbacks prefixed with `fabushi:` / legacy `orca:` from IM chats.
pub async fn handle_harness_chat_callback(
    _state: &Arc<AppState>,
    chat_id: ChatId,
    _user_id: UserId,
    _req: &ChatCallbackRequest,
    rest: &str,
) -> Response {
    ok_json(PeerBotActionResult {
        ok: true,
        companion_chat_id: Some(chat_id.0),
        toast: Some(format!("Fabushi action acknowledged: {rest}")),
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// 7. Personal Editorial Feed ("动态") Routes (`/api/v1/fabushi/feed/*`)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct FeedListQuery {
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
struct FeedDeleteQuery {
    pub reason: Option<String>,
}

fn feed_unavailable_response(message: String) -> Response {
    let dto = FabushiProviderUnavailableDto {
        error: FabushiErrorDetail {
            code: "feed_provider_unavailable".to_string(),
            message,
        },
        outcome: "unavailable".to_string(),
        provider_configured: false,
        memory_service_ready: true,
    };
    (StatusCode::SERVICE_UNAVAILABLE, Json(dto)).into_response()
}

fn feed_err(err: FeedError) -> Response {
    match err {
        FeedError::NotFound(msg) => crate::routes::err_resp(StatusCode::NOT_FOUND, "not_found", &msg),
        FeedError::InvalidArgument(msg) => {
            crate::routes::err_resp(StatusCode::BAD_REQUEST, "invalid_argument", &msg)
        }
        FeedError::QualityRejected(msg) => crate::routes::err_resp(
            StatusCode::UNPROCESSABLE_ENTITY,
            "moment_quality_rejected",
            &msg,
        ),
        FeedError::RateLimited(msg) => {
            crate::routes::err_resp(StatusCode::TOO_MANY_REQUESTS, "moment_rate_limited", &msg)
        }
        FeedError::Driver(FeedDriverError::Unavailable(msg)) => feed_unavailable_response(msg),
        FeedError::Driver(FeedDriverError::Failed(msg)) => {
            crate::routes::err_resp(StatusCode::BAD_GATEWAY, "feed_generation_failed", &msg)
        }
        other => {
            let safe_msg = fabushi_harness::engine::p0::bounded_diag_snippet(&other.to_string(), 512);
            tracing::error!(
                phase = "fabushi_feed_route",
                error_code = "feed_internal_error",
                error = %safe_msg,
                "Personal editorial feed route returned 500 error"
            );
            crate::routes::err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "feed_internal_error",
                &safe_msg,
            )
        }
    }
}

pub(crate) fn bot_record_to_feed_author(
    bot: &crate::db::miniapp_store::BotRegistryRecord,
) -> FeedAuthorIdentity {
    let agent_id = if bot.agent_id.trim().is_empty() {
        gpui_telegram_proto::miniapp_contracts::derive_safe_agent_id(
            None,
            &bot.username,
            bot.bot_user_id,
        )
    } else {
        bot.agent_id.trim().to_string()
    };
    let handle = bot.username.trim().trim_start_matches('@').to_string();
    let display_name = if !bot.display_name.trim().is_empty() {
        bot.display_name.trim().to_string()
    } else if !handle.is_empty() {
        handle.clone()
    } else {
        "Fabushi".to_string()
    };
    let avatar_shape = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_shape(
        &bot.avatar_shape,
        &agent_id,
    );
    let avatar_color = gpui_telegram_proto::miniapp_contracts::normalize_fabushi_avatar_color(
        &bot.avatar_color,
        &agent_id,
    );
    FeedAuthorIdentity {
        bot_id: (bot.bot_user_id > 0).then_some(bot.bot_user_id),
        agent_id: (!agent_id.is_empty()).then_some(agent_id),
        display_name,
        handle: (!handle.is_empty()).then_some(handle),
        avatar_shape: (!avatar_shape.is_empty()).then_some(avatar_shape),
        avatar_color: (!avatar_color.is_empty()).then_some(avatar_color),
        avatar_url: None,
    }
}

pub(crate) fn sync_bot_record_to_harness_feeds(
    state: &AppState,
    bot: &crate::db::miniapp_store::BotRegistryRecord,
) {
    if bot.bot_user_id <= 0
        || bot.bot_user_id == gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID as i64
    {
        return;
    }
    let identity = bot_record_to_feed_author(bot);
    let claim_official =
        bot.bot_user_id == gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
    let owner_scope = if bot.is_official {
        None
    } else if bot.owner_user_id > 0 {
        Some(UserId(bot.owner_user_id as u64))
    } else {
        return;
    };
    let _ = state.harness.sync_bot_identity_across_feeds(
        &identity,
        claim_official,
        owner_scope,
    );
}

fn resolve_server_feed_author(
    state: &AppState,
    user_id: UserId,
    requested_bot_id: Option<i64>,
) -> Option<FeedAuthorIdentity> {
    let botfather_id = gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID as i64;
    if let Some(bid) = requested_bot_id.filter(|&id| id > 0 && id != botfather_id) {
        if let Ok(Some(bot)) = state.db.get_bot_by_user_id(bid) {
            if bot.is_official || bot.owner_user_id == user_id.0 as i64 {
                return Some(bot_record_to_feed_author(&bot));
            }
        }
    }
    let official_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
    if let Ok(Some(bot)) = state.db.get_bot_by_user_id(official_id) {
        return Some(bot_record_to_feed_author(&bot));
    }
    if let Ok(bots) = state.db.list_bots_by_owner(user_id.0 as i64) {
        if let Some(bot) = bots
            .into_iter()
            .find(|b| b.bot_user_id > 0 && b.bot_user_id != botfather_id)
        {
            return Some(bot_record_to_feed_author(&bot));
        }
    }
    None
}

fn hydrate_feed_post_with_live_bot(
    state: &AppState,
    user_id: UserId,
    mut post: FeedPost,
) -> FeedPost {
    let botfather_id = gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID as i64;
    if let Some(bid) = post.author_bot_id.filter(|&id| id > 0 && id != botfather_id) {
        if let Ok(Some(bot)) = state.db.get_bot_by_user_id(bid) {
            if bot.is_official || bot.owner_user_id == user_id.0 as i64 {
                let live = bot_record_to_feed_author(&bot);
                fabushi_harness::feed::author::apply_author_identity_to_post(&mut post, &live);
            }
        }
    } else if post.trigger_kind != FeedTriggerKind::UserCreated {
        if let Some(default_author) = resolve_server_feed_author(state, user_id, None) {
            fabushi_harness::feed::author::apply_author_identity_to_post(
                &mut post,
                &default_author,
            );
        }
    }
    post
}

fn feed_attachment_card_to_dto(card: FeedAttachmentCard) -> FabushiFeedAttachmentCardDto {
    match card {
        FeedAttachmentCard::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone,
            action_url,
        } => FabushiFeedAttachmentCardDto::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone: tone.as_str().to_string(),
            action_url,
        },
        FeedAttachmentCard::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone,
            action_url,
        } => FabushiFeedAttachmentCardDto::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone: tone.as_str().to_string(),
            action_url,
        },
        FeedAttachmentCard::Checklist {
            title,
            items,
            action_url,
        } => FabushiFeedAttachmentCardDto::Checklist {
            title,
            items: items
                .into_iter()
                .map(|i| FabushiFeedChecklistItemDto {
                    label: i.label,
                    done: i.done,
                })
                .collect(),
            action_url,
        },
    }
}

fn feed_attachment_card_from_dto(dto: FabushiFeedAttachmentCardDto) -> FeedAttachmentCard {
    match dto {
        FabushiFeedAttachmentCardDto::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone,
            action_url,
        } => FeedAttachmentCard::Deadline {
            title,
            subtitle,
            due_at_ms,
            month_label,
            day_number,
            weekday_label,
            time_label,
            tone: FeedCardTone::from_str_lossy(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone,
            action_url,
        } => FeedAttachmentCard::Status {
            badge_label,
            title,
            subtitle,
            meta_left,
            meta_right,
            tone: FeedCardTone::from_str_lossy(&tone),
            action_url,
        },
        FabushiFeedAttachmentCardDto::Checklist {
            title,
            items,
            action_url,
        } => FeedAttachmentCard::Checklist {
            title,
            items: items
                .into_iter()
                .map(|i| FeedChecklistItem {
                    label: i.label,
                    done: i.done,
                })
                .collect(),
            action_url,
        },
    }
}

fn feed_post_to_dto(post: FeedPost) -> FabushiFeedPostDto {
    FabushiFeedPostDto {
        id: post.id,
        title: post.title,
        body: post.body,
        icon: post.icon,
        category: post.category,
        why_shown: post.why_shown,
        source_links: post
            .source_links
            .into_iter()
            .map(|l| FabushiFeedSourceLinkDto {
                label: l.label,
                url: l.url,
                domain: l.domain,
            })
            .collect(),
        preview_cards: post
            .preview_cards
            .into_iter()
            .map(|c| FabushiFeedPreviewCardDto {
                title: c.title,
                excerpt: c.excerpt,
                url: c.url,
                site_name: c.site_name,
                domain: c.domain,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: post.action_kind.as_str().to_string(),
        action_label: post.action_label,
        action_prompt: post.action_prompt,
        deadline_at_ms: post.deadline_at_ms,
        is_read: post.is_read,
        is_liked: post.is_liked,
        is_bookmarked: post.is_bookmarked,
        is_reposted: post.is_reposted,
        like_count: post.like_count,
        reply_count: post.reply_count,
        repost_count: post.repost_count,
        manual_rank: post.manual_rank,
        author_bot_id: post.author_bot_id,
        author_agent_id: post.author_agent_id,
        author_name: post.author_name,
        author_handle: post.author_handle,
        author_avatar_shape: post.author_avatar_shape,
        author_avatar_color: post.author_avatar_color,
        author_avatar_url: post.author_avatar_url,
        trigger_kind: post.trigger_kind.as_str().to_string(),
        created_at_ms: post.created_at_ms,
        updated_at_ms: post.updated_at_ms,
        signal_kind: post.signal_kind.as_str().to_string(),
        severity: post.severity.as_str().to_string(),
        icon_kind: post.icon_kind.as_str().to_string(),
        attachment_cards: post
            .attachment_cards
            .into_iter()
            .map(feed_attachment_card_to_dto)
            .collect(),
        source_origin: post.source_origin,
        dedup_key: post.dedup_key,
        dismissed: post.dismissed,
        target_chat_hint: post.target_chat_hint,
    }
}

fn feed_ranked_to_dto_live(
    state: &AppState,
    user_id: UserId,
    item: FeedRankedItem,
) -> FabushiFeedRankedItemDto {
    let hydrated = hydrate_feed_post_with_live_bot(state, user_id, item.post);
    FabushiFeedRankedItemDto {
        post: feed_post_to_dto(hydrated),
        usefulness_score: item.usefulness_score,
        is_recent_bucket: item.is_recent_bucket,
    }
}

fn feed_brief_to_dto(brief: FeedBrief) -> FabushiFeedBriefDto {
    FabushiFeedBriefDto {
        id: brief.id,
        brief_text: brief.brief_text,
        updated_at_ms: brief.updated_at_ms,
        updated_by: brief.updated_by,
        revision: brief.revision,
    }
}

fn feed_taste_to_dto(taste: FeedTasteProfile) -> FabushiFeedTasteProfileDto {
    FabushiFeedTasteProfileDto {
        id: taste.id,
        summary_text: taste.summary_text,
        preferred_topics: taste.preferred_topics,
        avoid_topics: taste.avoid_topics,
        reaction_signals: taste.reaction_signals,
        main_chat_signals: taste.main_chat_signals,
        activity_score: taste.activity_score,
        updated_at_ms: taste.updated_at_ms,
    }
}

fn feed_schedule_to_dto(schedule: FeedScheduleState) -> FabushiFeedScheduleDto {
    FabushiFeedScheduleDto {
        id: schedule.id,
        last_run_at_ms: schedule.last_run_at_ms,
        next_run_at_ms: schedule.next_run_at_ms,
        last_window: schedule.last_window,
        last_status: schedule.last_status,
        last_error: schedule.last_error,
        consecutive_empty: schedule.consecutive_empty,
        activity_score: schedule.activity_score,
        runs_today: schedule.runs_today,
        updated_at_ms: schedule.updated_at_ms,
    }
}

fn feed_snapshot_to_dto(
    state: &AppState,
    user_id: UserId,
    snap: FeedSnapshot,
) -> FabushiFeedSnapshotResponse {
    FabushiFeedSnapshotResponse {
        items: snap
            .items
            .into_iter()
            .map(|item| feed_ranked_to_dto_live(state, user_id, item))
            .collect(),
        brief: feed_brief_to_dto(snap.brief),
        taste: feed_taste_to_dto(snap.taste),
        schedule: feed_schedule_to_dto(snap.schedule),
        unread_count: snap.unread_count,
        is_generating: snap.is_generating,
    }
}

fn ensure_user_feed_driver(
    state: &Arc<AppState>,
    user_id: UserId,
    feed: &Arc<FabushiFeedService>,
    preferred_language: Option<&str>,
    author_override: Option<FeedAuthorIdentity>,
) -> Result<(), Response> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        feed.set_runtime_handle(handle);
    }
    let engine = state.try_harness_agent_for_user(user_id)?;
    engine.set_feed_service(Arc::clone(feed));
    let lang_override = preferred_language
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let resolved_author =
        author_override.or_else(|| resolve_server_feed_author(state, user_id, None));
    if !feed.has_driver() || lang_override.is_some() || resolved_author.is_some() {
        let wf = state.harness.workflow_service();
        let mut driver = gpui_telegram_agent::FabushiFeedDriverImpl::new(engine)
            .with_user_id(user_id.0.to_string())
            .with_workflow_service(Arc::clone(wf))
            .with_scheduler(Arc::clone(wf.scheduler()));
        if let Some(lang) = lang_override {
            driver = driver.with_preferred_language(lang);
        }
        if let Some(author) = resolved_author {
            driver = driver.with_author_identity(author);
        }
        feed.set_driver(driver.into_arc());
    }
    Ok(())
}

fn parse_optional_json_body<T: serde::de::DeserializeOwned + Default>(
    bytes: &Bytes,
) -> Result<T, Response> {
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        crate::routes::err_resp_with_hint(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            &format!("Malformed JSON payload: {err}"),
            "Send a valid JSON object body or omit the body.",
        )
    })
}

async fn feed_snapshot_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<FeedListQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    match ws.feed.snapshot(limit) {
        Ok(snap) => ok_json(feed_snapshot_to_dto(&state, auth.user_id, snap)),
        Err(err) => feed_err(err),
    }
}

async fn feed_generate_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let req: FabushiFeedGenerateRequest = match parse_optional_json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let author = resolve_server_feed_author(&state, auth.user_id, req.bot_id);
    if let Err(r) = ensure_user_feed_driver(
        &state,
        auth.user_id,
        &ws.feed,
        req.preferred_language.as_deref(),
        author,
    ) {
        return r;
    }
    if let Some(brief_text) = req
        .brief_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = ws
            .feed
            .store()
            .save_brief(brief_text, "desktop_sync", chrono::Utc::now().timestamp_millis());
    }
    let topic = req
        .topic_instruction
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match ws.feed.generate_now(topic, FeedTriggerKind::OnDemand).await {
        Ok(FeedGenerationOutcome::Created { post }) => {
            let hydrated = hydrate_feed_post_with_live_bot(&state, auth.user_id, post);
            crate::routes::fabushi_moments::persist_harness_feed_post_to_server_moments_with_feed(
                &state.db,
                Some(auth.user_id.0 as i64),
                Some(ws.feed.as_ref()),
                &hydrated,
            );
            created_json(FabushiFeedGenerateResponse {
                outcome: "created".to_string(),
                post: Some(feed_post_to_dto(hydrated)),
                reason: None,
            })
        }
        Ok(FeedGenerationOutcome::SkippedDuplicate { reason }) => {
            ok_json(FabushiFeedGenerateResponse {
                outcome: "skipped_duplicate".to_string(),
                post: None,
                reason: Some(reason),
            })
        }
        Err(FeedDriverError::Unavailable(msg)) => feed_unavailable_response(msg),
        Err(FeedDriverError::Failed(msg)) => {
            crate::routes::err_resp(StatusCode::BAD_GATEWAY, "feed_generation_failed", &msg)
        }
    }
}

async fn feed_posts_create(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<FabushiFeedCreatePostRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let resolved_bot = req
        .author_bot_id
        .filter(|&id| id > 0)
        .and_then(|bid| {
            state.db.get_bot_by_user_id(bid).ok().flatten().filter(|b| {
                b.bot_user_id != gpui_telegram_proto::miniapp_contracts::BOTFATHER_USER_ID as i64
                    && (b.is_official || b.owner_user_id == auth.user_id.0 as i64)
            })
        })
        .map(|bot| bot_record_to_feed_author(&bot));
    let (
        author_bot_id,
        author_agent_id,
        author_name,
        author_handle,
        author_avatar_shape,
        author_avatar_color,
        author_avatar_url,
    ) = if let Some(bot) = resolved_bot {
        (
            bot.bot_id,
            bot.agent_id,
            Some(bot.display_name),
            bot.handle,
            bot.avatar_shape,
            bot.avatar_color,
            req.author_avatar_url.or(bot.avatar_url),
        )
    } else {
        (
            None,
            req.author_agent_id,
            req.author_name,
            req.author_handle,
            req.author_avatar_shape,
            req.author_avatar_color,
            req.author_avatar_url,
        )
    };
    let input = CreateFeedPostInput {
        title: req.title,
        body: req.body,
        icon: req.icon,
        category: req.category,
        why_shown: req.why_shown,
        source_links: req
            .source_links
            .into_iter()
            .map(|l| FeedSourceLink {
                label: l.label,
                url: l.url,
                domain: l.domain,
            })
            .collect(),
        preview_cards: req
            .preview_cards
            .into_iter()
            .map(|c| FeedPreviewCard {
                title: c.title,
                excerpt: c.excerpt,
                url: c.url,
                site_name: c.site_name,
                domain: c.domain,
                image_url: c.image_url,
            })
            .collect(),
        action_kind: req
            .action_kind
            .as_deref()
            .map(FeedActionKind::parse)
            .unwrap_or(FeedActionKind::Discuss),
        action_label: req.action_label,
        action_prompt: req.action_prompt,
        deadline_at_ms: req.deadline_at_ms,
        author_bot_id,
        author_agent_id,
        author_name,
        author_handle,
        author_avatar_shape,
        author_avatar_color,
        author_avatar_url,
        trigger_kind: Some(FeedTriggerKind::UserCreated),
        manual_rank: req.manual_rank,
        signal_kind: req
            .signal_kind
            .as_deref()
            .map(FeedSignalKind::from_str_lossy),
        severity: req.severity.as_deref().map(FeedSeverity::from_str_lossy),
        icon_kind: req.icon_kind.as_deref().map(FeedIconKind::from_str_lossy),
        attachment_cards: req
            .attachment_cards
            .into_iter()
            .map(feed_attachment_card_from_dto)
            .collect(),
        source_origin: req.source_origin,
        dedup_key: req.dedup_key,
        dismissed: req.dismissed,
        target_chat_hint: req.target_chat_hint,
    };
    match ws.feed.create_post(input) {
        Ok(post) => created_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_patch(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
    Json(req): Json<FabushiFeedUpdatePostRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let patch = UpdateFeedPostPatch {
        title: req.title,
        body: req.body,
        icon: req.icon,
        category: req.category,
        why_shown: req.why_shown,
        source_links: req.source_links.map(|links| {
            links
                .into_iter()
                .map(|l| FeedSourceLink {
                    label: l.label,
                    url: l.url,
                    domain: l.domain,
                })
                .collect()
        }),
        preview_cards: req.preview_cards.map(|cards| {
            cards
                .into_iter()
                .map(|c| FeedPreviewCard {
                    title: c.title,
                    excerpt: c.excerpt,
                    url: c.url,
                    site_name: c.site_name,
                    domain: c.domain,
                    image_url: c.image_url,
                })
                .collect()
        }),
        action_kind: req.action_kind.as_deref().map(FeedActionKind::parse),
        action_label: req.action_label,
        action_prompt: if req.clear_action_prompt {
            Some(None)
        } else {
            req.action_prompt.map(Some)
        },
        deadline_at_ms: if req.clear_deadline {
            Some(None)
        } else {
            req.deadline_at_ms.map(Some)
        },
        is_read: req.is_read,
        is_liked: req.is_liked,
        is_bookmarked: req.is_bookmarked,
        is_reposted: req.is_reposted,
        manual_rank: if req.clear_manual_rank {
            Some(None)
        } else {
            req.manual_rank.map(Some)
        },
        signal_kind: req
            .signal_kind
            .as_deref()
            .map(FeedSignalKind::from_str_lossy),
        severity: req.severity.as_deref().map(FeedSeverity::from_str_lossy),
        icon_kind: req.icon_kind.as_deref().map(FeedIconKind::from_str_lossy),
        attachment_cards: req.attachment_cards.map(|cards| {
            cards
                .into_iter()
                .map(feed_attachment_card_from_dto)
                .collect()
        }),
        source_origin: if req.clear_source_origin {
            Some(None)
        } else {
            req.source_origin.map(Some)
        },
        dedup_key: if req.clear_dedup_key {
            Some(None)
        } else {
            req.dedup_key.map(Some)
        },
        dismissed: req.dismissed,
        target_chat_hint: if req.clear_target_chat_hint {
            Some(None)
        } else {
            req.target_chat_hint.map(Some)
        },
    };
    match ws.feed.update_post(&post_id, patch) {
        Ok(post) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_delete(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
    Query(query): Query<FeedDeleteQuery>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.delete_post(&post_id, query.reason.as_deref()) {
        Ok(deleted) => ok_json(FabushiFeedDeleteResponse { post_id, deleted }),
        Err(err) => feed_err(err),
    }
}

async fn feed_reorder_post(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<FabushiFeedReorderRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let count = req.ordered_post_ids.len();
    match ws.feed.reorder_posts(&req.ordered_post_ids) {
        Ok(items) => ok_json(FabushiFeedReorderResponse {
            reordered_count: count,
            items: items
                .into_iter()
                .map(|item| feed_ranked_to_dto_live(&state, auth.user_id, item))
                .collect(),
        }),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_like(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.toggle_like(&post_id) {
        Ok(post) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_bookmark(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.toggle_bookmark(&post_id) {
        Ok(post) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_repost(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.toggle_repost(&post_id) {
        Ok(post) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_read(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
    body: Bytes,
) -> Response {
    let req: FabushiFeedMarkReadRequest = match parse_optional_json_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let is_read = req.is_read.unwrap_or(true);
    match ws.feed.mark_read(&post_id, is_read) {
        Ok(post) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Err(err) => feed_err(err),
    }
}

async fn feed_posts_dismiss(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(post_id): Path<String>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.dismiss_post(&post_id) {
        Ok(Some(post)) => ok_json(feed_post_to_dto(hydrate_feed_post_with_live_bot(
            &state,
            auth.user_id,
            post,
        ))),
        Ok(None) => crate::routes::err_resp(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("Feed post `{post_id}` not found"),
        ),
        Err(err) => {
            let safe_msg = fabushi_harness::engine::p0::bounded_diag_snippet(&err, 512);
            tracing::error!(
                phase = "fabushi_feed_dismiss",
                error_code = "feed_internal_error",
                error = %safe_msg,
                "Personal editorial feed dismiss route returned 500 error"
            );
            crate::routes::err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "feed_internal_error",
                &safe_msg,
            )
        }
    }
}

async fn feed_brief_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.get_brief() {
        Ok(brief) => ok_json(feed_brief_to_dto(brief)),
        Err(err) => feed_err(err),
    }
}

async fn feed_brief_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<FabushiFeedUpdateBriefRequest>,
) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    let _ = ensure_user_feed_driver(&state, auth.user_id, &ws.feed, None, None);
    match ws.feed.update_brief(&req.brief_text, "user") {
        Ok(result) => ok_json(FabushiFeedUpdateBriefResponse {
            brief: feed_brief_to_dto(result.brief),
            changed: result.changed,
            triggered_generation: result.triggered_generation,
        }),
        Err(err) => feed_err(err),
    }
}

async fn feed_taste_get(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let ws = match state.try_harness_workspace_for_user(auth.user_id) {
        Ok(ws) => ws,
        Err(r) => return r,
    };
    match ws.feed.get_taste_profile() {
        Ok(taste) => ok_json(feed_taste_to_dto(taste)),
        Err(err) => feed_err(err),
    }
}

/// Canonical `/api/v1/fabushi/*` router backed exclusively by `fabushi_harness::server_ops`.
pub fn canonical_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/fabushi/harness/status", get(harness_status))
        .route("/api/v1/fabushi/harness/overview", get(harness_overview))
        .route("/api/v1/fabushi/harness/tools", get(harness_tools_list))
        .route("/api/v1/fabushi/rpc", post(handle_rpc))
        // Fingerprint Browser Profiles (AuthBearer-gated thin aliases over browser.profiles RPC)
        .route(
            "/api/v1/fabushi/browser/profiles",
            get(browser_profiles_list).post(browser_profiles_create),
        )
        .route(
            "/api/v1/fabushi/browser/profiles/{profile_id}",
            get(browser_profiles_get)
                .patch(browser_profiles_patch)
                .delete(browser_profiles_delete),
        )
        .route(
            "/api/v1/fabushi/browser/profiles/{profile_id}/test-proxy",
            post(browser_profiles_test_proxy),
        )
        .route(
            "/api/v1/fabushi/browser/profiles/{profile_id}/audit",
            post(browser_profiles_audit),
        )
        // Personal Editorial Feed ("动态")
        .route("/api/v1/fabushi/feed", get(feed_snapshot_get))
        .route("/api/v1/fabushi/feed/generate", post(feed_generate_post))
        .route("/api/v1/fabushi/feed/posts", post(feed_posts_create))
        .route(
            "/api/v1/fabushi/feed/posts/{id}",
            patch(feed_posts_patch).delete(feed_posts_delete),
        )
        .route("/api/v1/fabushi/feed/reorder", post(feed_reorder_post))
        .route("/api/v1/fabushi/feed/posts/{id}/like", post(feed_posts_like))
        .route(
            "/api/v1/fabushi/feed/posts/{id}/bookmark",
            post(feed_posts_bookmark),
        )
        .route(
            "/api/v1/fabushi/feed/posts/{id}/repost",
            post(feed_posts_repost),
        )
        .route("/api/v1/fabushi/feed/posts/{id}/read", post(feed_posts_read))
        .route(
            "/api/v1/fabushi/feed/posts/{id}/dismiss",
            post(feed_posts_dismiss),
        )
        .route(
            "/api/v1/fabushi/feed/brief",
            get(feed_brief_get).put(feed_brief_put),
        )
        .route("/api/v1/fabushi/feed/taste", get(feed_taste_get))
        .route(
            "/api/v1/fabushi/gateway/v1/models",
            get(magpie_api::magpie_gateway_models),
        )
        .route(
            "/api/v1/fabushi/gateway/v1/chat/completions",
            post(magpie_api::magpie_gateway_chat_completions),
        )
        .route(
            "/api/v1/fabushi/gateway/v1/responses",
            post(magpie_api::magpie_gateway_responses),
        )
        .route(
            "/api/v1/fabushi/gateway/v1/messages",
            post(magpie_api::magpie_gateway_messages),
        )
        // Orchestration
        .route(
            "/api/v1/fabushi/orchestration/runs",
            get(orch_runs_list).post(orch_runs_create),
        )
        .route(
            "/api/v1/fabushi/orchestration/runs/{run_id}",
            get(orch_run_get),
        )
        .route(
            "/api/v1/fabushi/orchestration/tasks",
            post(orch_tasks_create),
        )
        .route(
            "/api/v1/fabushi/orchestration/tasks/{task_id}",
            patch(orch_task_transition),
        )
        .route(
            "/api/v1/fabushi/orchestration/messages",
            post(orch_messages_post),
        )
        .route(
            "/api/v1/fabushi/orchestration/mailbox",
            get(orch_mailbox_get),
        )
        .route(
            "/api/v1/fabushi/orchestration/gates",
            post(orch_gates_create),
        )
        .route(
            "/api/v1/fabushi/orchestration/gates/{id}/resolve",
            post(orch_gate_resolve),
        )
        .route(
            "/api/v1/fabushi/orchestration/hosts",
            get(orch_hosts_list).post(orch_hosts_register),
        )
        .route(
            "/api/v1/fabushi/orchestration/hosts/select",
            post(orch_hosts_select),
        )
        // Worktrees, Artifacts, Diff Review, Vault, Plugins & IDE
        .route(
            "/api/v1/fabushi/worktrees",
            get(worktrees_list).post(worktrees_create),
        )
        .route(
            "/api/v1/fabushi/worktrees/{id}",
            patch(worktrees_patch).delete(worktrees_delete),
        )
        .route("/api/v1/fabushi/worktrees/ports", get(worktrees_ports))
        .route(
            "/api/v1/fabushi/artifacts",
            get(artifacts_list).post(artifacts_create),
        )
        .route(
            "/api/v1/fabushi/artifacts/{artifact_id}",
            get(artifacts_get).delete(artifacts_delete),
        )
        .route(
            "/api/v1/fabushi/diff-annotations",
            get(diff_annotations_list).post(diff_annotations_create),
        )
        .route("/api/v1/fabushi/vault/search", get(vault_search))
        .route("/api/v1/fabushi/vault/index", post(vault_index))
        .route("/api/v1/fabushi/plugins", get(plugins_list))
        .route("/api/v1/fabushi/ide/usage", get(ide_usage))
        .route(
            "/api/v1/fabushi/ide/profile-state",
            get(ide_profile_state_get)
                .put(ide_profile_state_put)
                .post(ide_profile_state_put),
        )
        // Agent Fleet, Memory, Tidy-Up, Items, Groups, Webhooks, Automations, Relay & IM Link
        .route("/api/v1/fabushi/bots", get(bots_list).post(bots_create))
        .route("/api/v1/fabushi/bots/templates", get(bots_templates))
        .route(
            "/api/v1/fabushi/bots/{bot_id}",
            get(bots_get).patch(bots_patch).delete(bots_delete),
        )
        .route(
            "/api/v1/fabushi/bots/{bot_id}/memory",
            get(bots_memory_get).post(bots_memory_write),
        )
        .route(
            "/api/v1/fabushi/bots/{bot_id}/memory/forget",
            post(bots_memory_forget),
        )
        .route("/api/v1/fabushi/bots/{bot_id}/tidy-up", post(bots_tidy_up))
        .route(
            "/api/v1/fabushi/bots/{bot_id}/items",
            get(bots_items_list).post(bots_items_create),
        )
        .route(
            "/api/v1/fabushi/bots/{bot_id}/up-next",
            get(bots_up_next_get).post(bots_up_next_post),
        )
        .route(
            "/api/v1/fabushi/bots/{bot_id}/package/export",
            post(bots_package_export),
        )
        .route(
            "/api/v1/fabushi/bots/package/import",
            post(bots_package_import),
        )
        .route(
            "/api/v1/fabushi/bots/{bot_id}/im/link",
            get(im_link_get).post(im_link_post),
        )
        .route(
            "/api/v1/fabushi/groups",
            get(groups_list).post(groups_create),
        )
        .route(
            "/api/v1/fabushi/webhooks",
            get(webhooks_list).post(webhooks_create),
        )
        .route(
            "/api/v1/fabushi/webhooks/{hook_id}",
            delete(webhooks_delete),
        )
        .route(
            "/api/v1/fabushi/webhooks/{hook_id}/ingest",
            post(webhooks_ingest),
        )
        .route(
            "/api/v1/fabushi/webhooks/{hook_id}/calls",
            get(webhooks_calls),
        )
        .route(
            "/api/v1/fabushi/automations",
            get(automations_list).post(automations_create),
        )
        .route(
            "/api/v1/fabushi/automations/watch-pr",
            post(automations_create),
        )
        .route(
            "/api/v1/fabushi/automations/watch-pr/{watch_id}",
            get(automations_get),
        )
        .route(
            "/api/v1/fabushi/automations/watch-pr/{watch_id}/wake",
            post(automations_wake),
        )
        // Durable Workflows & Reactive Schedules (Layer-1 FabushiWorkflowService)
        .route(
            "/api/v1/fabushi/workflows",
            get(fabushi_workflows::workflows_list).post(fabushi_workflows::workflows_create),
        )
        .route(
            "/api/v1/fabushi/workflows/validate",
            post(fabushi_workflows::workflows_validate),
        )
        .route(
            "/api/v1/fabushi/workflows/distill",
            post(fabushi_workflows::workflows_distill),
        )
        .route(
            "/api/v1/fabushi/workflows/runs/{run_id}",
            get(fabushi_workflows::workflows_run_get),
        )
        .route(
            "/api/v1/fabushi/workflows/runs/{run_id}/resume",
            post(fabushi_workflows::workflows_run_resume),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}",
            get(fabushi_workflows::workflows_get)
                .put(fabushi_workflows::workflows_update)
                .patch(fabushi_workflows::workflows_update)
                .delete(fabushi_workflows::workflows_delete),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/run",
            post(fabushi_workflows::workflows_run),
        )
        // Decentralized Site-as-a-Bot Federation & Open Swipe Ecosystem (Layer-1 FabushiFederationService)
        .route(
            "/api/v1/fabushi/federation/discover",
            post(fabushi_federation::federation_discover),
        )
        .route(
            "/api/v1/fabushi/federation/sites",
            get(fabushi_federation::federation_sites_list)
                .post(fabushi_federation::federation_sites_connect),
        )
        .route(
            "/api/v1/fabushi/federation/sites/{domain}",
            get(fabushi_federation::federation_sites_get)
                .delete(fabushi_federation::federation_sites_delete),
        )
        .route(
            "/api/v1/fabushi/federation/sites/{domain}/sync",
            post(fabushi_federation::federation_sites_sync),
        )
        .route(
            "/api/v1/fabushi/federation/sites/{domain}/skills/{slug}/invoke",
            post(fabushi_federation::federation_skill_invoke),
        )
        .route(
            "/api/v1/fabushi/federation/feed",
            get(fabushi_federation::federation_feed_list),
        )
        .route(
            "/api/v1/fabushi/federation/apps",
            get(fabushi_federation::federation_apps_list),
        )
        // Evidence-Grounded Durable Task Orchestrator, Lite Direct-Control Mode & Fail-Closed Guardrails
        .route(
            "/api/v1/fabushi/tasks/start",
            post(fabushi_tasks::tasks_start),
        )
        .route(
            "/api/v1/fabushi/tasks",
            get(fabushi_tasks::tasks_list),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}",
            get(fabushi_tasks::tasks_get),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/plan",
            post(fabushi_tasks::tasks_activate_plan),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/schedule",
            post(fabushi_tasks::tasks_schedule_batch),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/step-result",
            post(fabushi_tasks::tasks_record_step_result),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/assess",
            post(fabushi_tasks::tasks_submit_assessment),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/pause",
            post(fabushi_tasks::tasks_pause),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/resume",
            post(fabushi_tasks::tasks_resume),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/stop",
            post(fabushi_tasks::tasks_stop),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/respond",
            post(fabushi_tasks::tasks_respond),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/whiteboard",
            get(fabushi_tasks::tasks_whiteboard),
        )
        .route(
            "/api/v1/fabushi/tasks/{task_id}/step-details",
            get(fabushi_tasks::tasks_step_details),
        )
        .route(
            "/api/v1/fabushi/computer/lite/tools",
            get(fabushi_tasks::lite_tools),
        )
        .route(
            "/api/v1/fabushi/computer/lite/sessions/start",
            post(fabushi_tasks::lite_session_start),
        )
        .route(
            "/api/v1/fabushi/computer/lite/sessions/status",
            get(fabushi_tasks::lite_session_status),
        )
        .route(
            "/api/v1/fabushi/computer/lite/sessions/terminate",
            post(fabushi_tasks::lite_session_terminate),
        )
        .route(
            "/api/v1/fabushi/computer/lite/send",
            post(fabushi_tasks::lite_send),
        )
        .route(
            "/api/v1/fabushi/gateway/guardrails/status",
            get(fabushi_tasks::guardrails_status),
        )
        .route(
            "/api/v1/fabushi/gateway/guardrails/configure",
            post(fabushi_tasks::guardrails_configure),
        )
        .route(
            "/api/v1/fabushi/gateway/guardrails/stop",
            post(fabushi_tasks::guardrails_stop),
        )
        .route(
            "/api/v1/fabushi/gateway/guardrails/disable",
            post(fabushi_tasks::guardrails_disable),
        )
        .route(
            "/api/v1/fabushi/gateway/guardrails/check",
            post(fabushi_tasks::guardrails_check),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/pause",
            post(fabushi_workflows::workflows_pause),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/resume",
            post(fabushi_workflows::workflows_resume),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/runs",
            get(fabushi_workflows::workflows_runs_list),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/package",
            post(fabushi_workflows::workflows_package),
        )
        .route(
            "/api/v1/fabushi/workflows/{id}/kv/{key}",
            get(fabushi_workflows::workflows_kv_get).put(fabushi_workflows::workflows_kv_set),
        )
        .route(
            "/api/v1/fabushi/schedules/preview",
            post(fabushi_workflows::schedules_preview),
        )
        .route("/api/v1/fabushi/relay/start", post(relay_start))
        .route("/api/v1/fabushi/relay/status", get(relay_status))
        .route("/api/v1/fabushi/relay/tools", post(relay_register_tool))
        .route("/api/v1/fabushi/relay/grants", post(relay_register_grant))
        .route("/api/v1/fabushi/relay/revoke", post(relay_revoke))
        // Canonical FAMAP v1 Mini-App Registry & Capability Manifest APIs
        .route("/api/v1/fabushi/miniapps", get(fabushi_miniapps_list))
        .route(
            "/api/v1/fabushi/miniapps/{bot}/{short}/manifest",
            get(fabushi_miniapp_manifest_get).put(fabushi_miniapp_manifest_put),
        )
}

#[derive(Debug, Default, Deserialize)]
struct FabushiMiniAppsListQuery {
    q: Option<String>,
    category: Option<String>,
}

/// GET /api/v1/fabushi/miniapps
async fn fabushi_miniapps_list(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<FabushiMiniAppsListQuery>,
) -> Response {
    let q = query.q.as_deref().unwrap_or("");
    let cat = query.category.as_deref();
    let uid = auth.user_id.0 as i64;
    let installed_map: std::collections::HashMap<String, (i64, bool)> = state
        .db
        .list_user_installed_mini_apps(uid)
        .unwrap_or_default()
        .into_iter()
        .map(|(app, install, _)| (app.app_id, (install.companion_chat_id, install.allow_write_access)))
        .collect();
    match state.db.search_published_mini_apps(q, cat) {
        Ok(list) => {
            let apps: Vec<gpui_telegram_proto::MiniAppEntry> = list
                .iter()
                .map(|a| {
                    crate::routes::bots_miniapps::miniapp_record_to_entry(
                        &state,
                        a,
                        uid,
                        Some(&installed_map),
                    )
                })
                .collect();
            ok_json(json!({
                "apps": apps,
                "count": apps.len(),
                "total": apps.len(),
            }))
        }
        Err(e) => crate::routes::err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "miniapps_list_failed",
            &e.to_string(),
        ),
    }
}

/// GET /api/v1/fabushi/miniapps/{bot}/{short}/manifest
async fn fabushi_miniapp_manifest_get(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((bot, short)): Path<(String, String)>,
) -> Response {
    let Some(app) = state.db.get_mini_app(&bot, &short).ok().flatten() else {
        return crate::routes::err_resp(
            StatusCode::NOT_FOUND,
            "miniapp_not_found",
            "Mini App not found",
        );
    };
    if !app.is_published
        && crate::routes::hermes::caller_owns_bot_or_admin(
            &state,
            auth.user_id,
            app.bot_user_id.max(0) as u64,
        )
        .is_err()
    {
        return crate::routes::err_resp(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Only the bot owner or server admin can view an unpublished Mini App manifest",
        );
    }
    ok_json(crate::miniapp_famap::build_merged_manifest_response(&app))
}

/// PUT /api/v1/fabushi/miniapps/{bot}/{short}/manifest
async fn fabushi_miniapp_manifest_put(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((bot, short)): Path<(String, String)>,
    Json(req): Json<gpui_telegram_proto::UpdateMiniAppManifestRequest>,
) -> Response {
    let Some(app) = state.db.get_mini_app(&bot, &short).ok().flatten() else {
        return crate::routes::err_resp(
            StatusCode::NOT_FOUND,
            "miniapp_not_found",
            "Mini App not found",
        );
    };
    if let Err(resp) = crate::routes::hermes::caller_owns_bot_or_admin(
        &state,
        auth.user_id,
        app.bot_user_id.max(0) as u64,
    ) {
        return resp;
    }

    let now_ms = chrono::Utc::now().timestamp_millis();

    if req.refresh_from_origin {
        let fetch_url = req
            .manifest_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                let existing = app.manifest_url.trim();
                (!existing.is_empty()).then(|| existing.to_string())
            })
            .or_else(|| crate::miniapp_famap::derive_well_known_manifest_url(&app.web_url));

        let Some(target_url) = fetch_url else {
            return crate::routes::err_resp(
                StatusCode::BAD_REQUEST,
                "missing_manifest_url",
                "Cannot refresh manifest: Mini App has no manifest_url or public HTTP(S) web_url",
            );
        };
        let (sanitized, resolved_url) =
            match crate::miniapp_famap::fetch_remote_manifest_ssrf_safe(&target_url).await {
                Ok(v) => v,
                Err(err) => {
                    return crate::routes::err_resp(
                        StatusCode::BAD_REQUEST,
                        "manifest_fetch_failed",
                        &err,
                    );
                }
            };
        let manifest_json = match serde_json::to_string(&sanitized) {
            Ok(s) => s,
            Err(e) => {
                return crate::routes::err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "manifest_serialize_failed",
                    &e.to_string(),
                );
            }
        };
        return match state
            .db
            .update_mini_app_manifest(&app.app_id, &manifest_json, &resolved_url, now_ms)
        {
            Ok(updated) => ok_json(crate::miniapp_famap::build_merged_manifest_response(&updated)),
            Err(e) => crate::routes::err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                "manifest_save_failed",
                &e.to_string(),
            ),
        };
    }

    let next_manifest_url = if let Some(ref raw_url) = req.manifest_url {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            String::new()
        } else {
            if let Err(err) = fabushi_harness::miniapp::validate_manifest_fetch_url(trimmed) {
                return crate::routes::err_resp(
                    StatusCode::BAD_REQUEST,
                    "invalid_manifest_url",
                    &err.to_string(),
                );
            }
            trimmed.to_string()
        }
    } else {
        app.manifest_url.clone()
    };

    let next_manifest_json = if let Some(ref raw_manifest) = req.capability_manifest {
        let sanitized = crate::miniapp_famap::sanitize_proto_manifest(raw_manifest);
        match serde_json::to_string(&sanitized) {
            Ok(s) => s,
            Err(e) => {
                return crate::routes::err_resp(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "manifest_serialize_failed",
                    &e.to_string(),
                );
            }
        }
    } else {
        app.capability_manifest_json.clone()
    };

    match state
        .db
        .update_mini_app_manifest(&app.app_id, &next_manifest_json, &next_manifest_url, now_ms)
    {
        Ok(updated) => ok_json(crate::miniapp_famap::build_merged_manifest_response(&updated)),
        Err(e) => crate::routes::err_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            "manifest_save_failed",
            &e.to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;
    use gpui_telegram_proto::fabushi_harness_contracts::{
        FabushiCallerScope, FabushiHarnessHealthDto, FabushiHarnessOverviewDto,
        FabushiHarnessToolCatalogResponse, FabushiProviderUnavailableDto, FabushiRpcRequest,
    };
    use gpui_telegram_proto::orca_contracts::RUNTIME_PROTOCOL_VERSION;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::config::ServerConfig;
    use crate::server::{AppState, build_router_with_state};

    async fn send_req(
        app: &Router,
        method: Method,
        uri: &str,
        auth_hdr: Option<&str>,
        json_body: Option<&str>,
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(auth) = auth_hdr {
            builder = builder.header("authorization", auth);
        }
        let body = if let Some(raw) = json_body {
            builder = builder.header("content-type", "application/json");
            Body::from(raw.to_string())
        } else {
            Body::empty()
        };
        app.clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn read_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn issue_test_bearer(app: &Router, username: &str) -> String {
        let payload = json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": "Fabushi",
            "device_name": "harness-unit-test",
            "auto_welcome": false
        })
        .to_string();
        let resp = send_req(
            app,
            Method::POST,
            "/api/v1/auth/register",
            None,
            Some(&payload),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        read_json(resp).await["token"]
            .as_str()
            .expect("bearer token")
            .to_string()
    }

    #[test]
    fn deprecated_prefix_matcher_is_exact_and_safe() {
        assert!(is_deprecated_legacy_prefix("/api/v1/hermes"));
        assert!(is_deprecated_legacy_prefix("/api/v1/hermes/status"));
        assert!(is_deprecated_legacy_prefix("/api/v1/orca/bots"));
        assert!(is_deprecated_legacy_prefix("/api/v1/orca/rpc"));
        assert!(is_deprecated_legacy_prefix("/api/v1/magpie/v1/models"));
        assert!(is_deprecated_legacy_prefix("/api/v1/openbot/status"));

        assert!(!is_deprecated_legacy_prefix("/api/v1/fabushi/status"));
        assert!(!is_deprecated_legacy_prefix(
            "/api/v1/fabushi/harness/status"
        ));
        assert!(!is_deprecated_legacy_prefix("/api/v1/fabushi/rpc"));
        assert!(!is_deprecated_legacy_prefix("/api/v1/orcas/other"));
        assert!(!is_deprecated_legacy_prefix("/health"));

        assert_eq!(
            rewrite_legacy_api_path("/api/v1/orca/rpc").as_deref(),
            Some("/api/v1/fabushi/rpc")
        );
        assert_eq!(
            rewrite_legacy_api_path("/api/v1/orca/ide/worktrees").as_deref(),
            Some("/api/v1/fabushi/worktrees")
        );
        assert_eq!(
            rewrite_legacy_api_path("/api/v1/magpie/v1/models").as_deref(),
            Some("/api/v1/fabushi/gateway/v1/models")
        );
        assert_eq!(
            rewrite_legacy_api_path("/api/v1/openbot/status").as_deref(),
            Some("/api/v1/fabushi/status")
        );
        assert_eq!(rewrite_legacy_api_path("/api/v1/hermes/worktrees"), None);
    }

    #[tokio::test]
    async fn canonical_fabushi_harness_routes_and_legacy_deprecation_headers() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));
        let auth_hdr = format!(
            "Bearer {}",
            issue_test_bearer(&app, "harness_unify_user").await
        );

        let status_resp = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/harness/status",
            Some(&auth_hdr),
            None,
        )
        .await;
        assert_eq!(status_resp.status(), StatusCode::OK);
        assert!(status_resp.headers().get("deprecation").is_none());
        let health: FabushiHarnessHealthDto =
            serde_json::from_value(read_json(status_resp).await).unwrap();
        assert!(health.healthy && health.state_db_ok && health.memory_service_ok);
        assert_eq!(health.brand, "Fabushi");
        assert_eq!(health.canonical_api_prefix, "/api/v1/fabushi");

        let ov_resp = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/harness/overview",
            Some(&auth_hdr),
            None,
        )
        .await;
        assert_eq!(ov_resp.status(), StatusCode::OK);
        let overview: FabushiHarnessOverviewDto =
            serde_json::from_value(read_json(ov_resp).await).unwrap();
        assert!(overview.approvals.single_use_policy_enforced);
        assert!(overview.tools.deferred_directory_count > 0);

        let tools_resp = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/harness/tools?q=terminal&limit=5",
            Some(&auth_hdr),
            None,
        )
        .await;
        assert_eq!(tools_resp.status(), StatusCode::OK);
        let tools_dto: FabushiHarnessToolCatalogResponse =
            serde_json::from_value(read_json(tools_resp).await).unwrap();
        assert!(!tools_dto.search_hits.is_empty());

        for canonical_uri in [
            "/api/v1/fabushi/orchestration/runs",
            "/api/v1/fabushi/worktrees",
            "/api/v1/fabushi/webhooks",
            "/api/v1/fabushi/automations",
            "/api/v1/fabushi/artifacts",
        ] {
            let resp = send_req(&app, Method::GET, canonical_uri, Some(&auth_hdr), None).await;
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "canonical route {canonical_uri} failed"
            );
            assert!(resp.headers().get("deprecation").is_none());
        }

        let rpc_payload = serde_json::to_string(&FabushiRpcRequest {
            method: "bots.list".to_string(),
            params: json!({}),
            protocol_version: RUNTIME_PROTOCOL_VERSION,
            caller_scope: FabushiCallerScope::Desktop,
            operation_id: None,
        })
        .unwrap();
        let canon_rpc = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/rpc",
            Some(&auth_hdr),
            Some(&rpc_payload),
        )
        .await;
        assert_eq!(canon_rpc.status(), StatusCode::OK);
        assert!(canon_rpc.headers().get("deprecation").is_none());

        let legacy_rpc = send_req(
            &app,
            Method::POST,
            "/api/v1/orca/rpc",
            Some(&auth_hdr),
            Some(&rpc_payload),
        )
        .await;
        assert_eq!(legacy_rpc.status(), StatusCode::OK);
        assert_eq!(
            legacy_rpc
                .headers()
                .get("deprecation")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );

        for legacy_uri in [
            "/api/v1/hermes/status",
            "/api/v1/orca/bots",
            "/api/v1/orca/orchestration/runs",
            "/api/v1/magpie/v1/models",
            "/api/v1/openbot/status",
        ] {
            let resp = send_req(&app, Method::GET, legacy_uri, Some(&auth_hdr), None).await;
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "legacy route {legacy_uri} failed"
            );
            assert_eq!(
                resp.headers()
                    .get("deprecation")
                    .and_then(|v| v.to_str().ok()),
                Some("true")
            );
            assert_eq!(
                resp.headers()
                    .get(FABUSHI_CANONICAL_PREFIX_HEADER)
                    .and_then(|v| v.to_str().ok()),
                Some(FABUSHI_CANONICAL_API_PREFIX)
            );
        }

        // Honest 503 tidy-up without real LLM provider, and clean explicit draft application.
        let create_body = json!({"name": "HonestTidyBot", "agent": "claude"}).to_string();
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/bots",
            Some(&auth_hdr),
            Some(&create_body),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let bot_id = read_json(created).await["id"]
            .as_str()
            .expect("bot id")
            .to_string();

        let tidy_uri = format!("/api/v1/fabushi/bots/{bot_id}/tidy-up");
        let forced = send_req(
            &app,
            Method::POST,
            &tidy_uri,
            Some(&auth_hdr),
            Some(r#"{"force":true}"#),
        )
        .await;
        assert_eq!(forced.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unavailable: FabushiProviderUnavailableDto =
            serde_json::from_value(read_json(forced).await).unwrap();
        assert_eq!(unavailable.error.code, "tidy_up_provider_unavailable");
        assert_eq!(unavailable.outcome, "unavailable");

        let draft_body =
            json!({"draft": {"learned": ["- 2026-12-04 Fact: Fabushi harness unified."]}})
                .to_string();
        let applied = send_req(
            &app,
            Method::POST,
            &tidy_uri,
            Some(&auth_hdr),
            Some(&draft_body),
        )
        .await;
        assert_eq!(applied.status(), StatusCode::OK);
        let applied_json = read_json(applied).await;
        assert_eq!(applied_json["outcome"], "applied");
        assert_eq!(applied_json["facts_applied"], 1);
        assert_eq!(applied_json["facts_failed"], 0);
    }

    #[tokio::test]
    async fn p0_request_id_fail_fast_validation_and_acp_malformed_json_fail_closed() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));
        let auth_hdr = format!(
            "Bearer {}",
            issue_test_bearer(&app, "p0_validation_user").await
        );

        // 1. Auto-generated x-request-id and inbound x-request-id propagation.
        let r1 = send_req(&app, Method::GET, "/health", None, None).await;
        assert_eq!(r1.status(), StatusCode::OK);
        let auto_id = r1
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .expect("auto x-request-id header");
        assert!(auto_id.starts_with("req_"));

        let custom_req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/fabushi/harness/status")
            .header("authorization", &auth_hdr)
            .header("x-request-id", "trace-3am-p0-99")
            .body(Body::empty())
            .unwrap();
        let r2 = app.clone().oneshot(custom_req).await.unwrap();
        assert_eq!(r2.status(), StatusCode::OK);
        assert_eq!(
            r2.headers()
                .get("x-request-id")
                .and_then(|v| v.to_str().ok()),
            Some("trace-3am-p0-99")
        );

        // 2. Fail-fast 400 validation with actionable `hint` on invalid worktree port & diff line=0.
        let bad_port = send_req(
            &app,
            Method::PATCH,
            "/api/v1/fabushi/worktrees/wt_fake",
            Some(&auth_hdr),
            Some(r#"{"proxy_port": 99999}"#),
        )
        .await;
        assert_eq!(bad_port.status(), StatusCode::BAD_REQUEST);
        let bp_json = read_json(bad_port).await;
        assert_eq!(bp_json["error"]["code"], "invalid_argument");
        assert!(bp_json["error"]["hint"].as_str().is_some_and(|h| !h.is_empty()));

        let bad_line = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/diff-annotations",
            Some(&auth_hdr),
            Some(r#"{"file_path":"src/lib.rs","line":0,"comment":"bad"}"#),
        )
        .await;
        assert_eq!(bad_line.status(), StatusCode::BAD_REQUEST);
        let bl_json = read_json(bad_line).await;
        assert!(bl_json["error"]["message"].as_str().unwrap_or("").contains("line"));

        let bad_revoke = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/relay/revoke",
            Some(&auth_hdr),
            Some(r#"{}"#),
        )
        .await;
        assert_eq!(bad_revoke.status(), StatusCode::BAD_REQUEST);

        // 3. ACP task approval MUST reject malformed JSON instead of silently approving!
        let bad_approve = send_req(
            &app,
            Method::POST,
            "/api/v1/tasks/task_malformed/approve",
            Some(&auth_hdr),
            Some("{malformed json"),
        )
        .await;
        assert_eq!(bad_approve.status(), StatusCode::BAD_REQUEST);
        let ba_json = read_json(bad_approve).await;
        assert_eq!(ba_json["error"], "invalid_json");
        assert!(ba_json["hint"].as_str().is_some_and(|h| !h.is_empty()));

        // 4. Unauthenticated request returns 401 with actionable `hint` and `x-request-id`.
        let unauth = send_req(&app, Method::GET, "/api/v1/fabushi/bots", None, None).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        assert!(unauth.headers().get("x-request-id").is_some());
        let unauth_json = read_json(unauth).await;
        assert!(unauth_json["hint"].as_str().is_some_and(|h| h.contains("Bearer")));
    }

    #[tokio::test]
    async fn personal_feed_routes_auth_crud_reorder_brief_taste_and_honest_503() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));

        // 1. AuthBearer protection
        let unauth = send_req(&app, Method::GET, "/api/v1/fabushi/feed", None, None).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let auth_a = format!("Bearer {}", issue_test_bearer(&app, "feed_user_a").await);
        let auth_b = format!("Bearer {}", issue_test_bearer(&app, "feed_user_b").await);

        // 2. Initial snapshot returns default brief + schedule + taste
        let init_resp = send_req(&app, Method::GET, "/api/v1/fabushi/feed", Some(&auth_a), None).await;
        assert_eq!(init_resp.status(), StatusCode::OK);
        let init_snap: FabushiFeedSnapshotResponse =
            serde_json::from_value(read_json(init_resp).await).expect("parse init snapshot");
        assert!(init_snap.items.is_empty());
        assert!(!init_snap.brief.brief_text.is_empty());

        // 3. Create two posts (public link kept, private loopback link stripped)
        let create_1 = json!({
            "title": "Rust Compiler Notes",
            "body": "Faster incremental builds worth tracking.",
            "category": "Rust",
            "source_links": [
                { "label": "Rust Blog", "url": "https://blog.rust-lang.org/" },
                { "label": "Internal", "url": "http://127.0.0.1:9000/secret" }
            ]
        })
        .to_string();
        let resp_1 = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/posts",
            Some(&auth_a),
            Some(&create_1),
        )
        .await;
        assert_eq!(resp_1.status(), StatusCode::CREATED);
        let post_1: FabushiFeedPostDto =
            serde_json::from_value(read_json(resp_1).await).expect("parse post 1");
        assert_eq!(post_1.source_links.len(), 1);
        assert!(post_1.source_links[0].url.starts_with("https://blog.rust-lang.org/"));

        let create_2 = json!({
            "title": "GPUI Layout Dispatch",
            "body": "Editorial feed docked sidebar polish.",
            "category": "GPUI",
            "action_kind": "start_now",
            "action_prompt": "Inspect editorial feed layout"
        })
        .to_string();
        let resp_2 = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/posts",
            Some(&auth_a),
            Some(&create_2),
        )
        .await;
        assert_eq!(resp_2.status(), StatusCode::CREATED);
        let post_2: FabushiFeedPostDto =
            serde_json::from_value(read_json(resp_2).await).expect("parse post 2");

        // 4. Patch post 1
        let patch_body = json!({ "title": "Rust Compiler Notes (Updated)" }).to_string();
        let patched = send_req(
            &app,
            Method::PATCH,
            &format!("/api/v1/fabushi/feed/posts/{}", post_1.id),
            Some(&auth_a),
            Some(&patch_body),
        )
        .await;
        assert_eq!(patched.status(), StatusCode::OK);
        let patched_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(patched).await).expect("parse patched");
        assert_eq!(patched_dto.title, "Rust Compiler Notes (Updated)");

        // 5. Reorder posts explicitly (post_2 above post_1)
        let reorder_body = json!({ "ordered_post_ids": [&post_2.id, &post_1.id] }).to_string();
        let reordered = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/reorder",
            Some(&auth_a),
            Some(&reorder_body),
        )
        .await;
        assert_eq!(reordered.status(), StatusCode::OK);
        let reordered_dto: FabushiFeedReorderResponse =
            serde_json::from_value(read_json(reordered).await).expect("parse reorder");
        assert_eq!(reordered_dto.reordered_count, 2);
        assert_eq!(reordered_dto.items[0].post.id, post_2.id);

        // 6. Toggle like, bookmark, repost & mark read
        let liked = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/feed/posts/{}/like", post_1.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(liked.status(), StatusCode::OK);
        let liked_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(liked).await).expect("parse liked");
        assert!(liked_dto.is_liked);
        assert_eq!(liked_dto.like_count, 1);

        let bookmarked = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/feed/posts/{}/bookmark", post_1.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(bookmarked.status(), StatusCode::OK);
        let bookmarked_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(bookmarked).await).expect("parse bookmarked");
        assert!(bookmarked_dto.is_bookmarked);

        let reposted = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/feed/posts/{}/repost", post_1.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(reposted.status(), StatusCode::OK);
        let reposted_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(reposted).await).expect("parse reposted");
        assert!(reposted_dto.is_reposted);
        assert_eq!(reposted_dto.repost_count, 1);

        let read_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/feed/posts/{}/read", post_1.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(read_resp.status(), StatusCode::OK);
        let read_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(read_resp).await).expect("parse read");
        assert!(read_dto.is_read);

        // 6b. Bot attribution + live rename & avatar propagation across GET /api/v1/fabushi/feed
        let bot_create_body = json!({
            "display_name": "晨报助手",
            "username": "morning_feed_bot",
            "description": "Editorial digest bot",
            "avatar_shape": "squircle",
            "avatar_color": "blue"
        })
        .to_string();
        let bot_create_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi-bots",
            Some(&auth_a),
            Some(&bot_create_body),
        )
        .await;
        assert_eq!(bot_create_resp.status(), StatusCode::CREATED);
        let bot_create_json = read_json(bot_create_resp).await;
        let bot_uid = bot_create_json["bot"]["bot_user_id"]
            .as_i64()
            .expect("bot_user_id");

        let bot_post_body = json!({
            "title": "Bot Authored Morning Note",
            "body": "Attributed directly to the user's Fabushi Bot.",
            "author_bot_id": bot_uid
        })
        .to_string();
        let bot_post_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/posts",
            Some(&auth_a),
            Some(&bot_post_body),
        )
        .await;
        assert_eq!(bot_post_resp.status(), StatusCode::CREATED);
        let bot_post_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(bot_post_resp).await).expect("parse bot post");
        assert_eq!(bot_post_dto.author_bot_id, Some(bot_uid));
        assert_eq!(bot_post_dto.author_name, "晨报助手");
        assert_eq!(
            bot_post_dto.author_handle.as_deref(),
            Some("morning_feed_bot")
        );
        assert_eq!(bot_post_dto.author_avatar_shape.as_deref(), Some("squircle"));
        assert_eq!(bot_post_dto.author_avatar_color.as_deref(), Some("blue"));

        let rename_bot_body = json!({
            "display_name": "星澜晨报",
            "avatar_shape": "cloud",
            "avatar_color": "cyan"
        })
        .to_string();
        let rename_bot_resp = send_req(
            &app,
            Method::PATCH,
            &format!("/api/v1/fabushi-bots/{bot_uid}"),
            Some(&auth_a),
            Some(&rename_bot_body),
        )
        .await;
        assert_eq!(rename_bot_resp.status(), StatusCode::OK);

        let snap_after_rename_resp =
            send_req(&app, Method::GET, "/api/v1/fabushi/feed", Some(&auth_a), None).await;
        assert_eq!(snap_after_rename_resp.status(), StatusCode::OK);
        let snap_after_rename: FabushiFeedSnapshotResponse =
            serde_json::from_value(read_json(snap_after_rename_resp).await)
                .expect("parse snap after rename");
        let hydrated_bot_post = snap_after_rename
            .items
            .iter()
            .find(|i| i.post.id == bot_post_dto.id)
            .expect("bot post in feed snapshot");
        assert_eq!(hydrated_bot_post.post.author_name, "星澜晨报");
        assert_eq!(
            hydrated_bot_post.post.author_avatar_shape.as_deref(),
            Some("cloud")
        );
        assert_eq!(
            hydrated_bot_post.post.author_avatar_color.as_deref(),
            Some("cyan")
        );

        // 7. Brief get/put & Taste get
        let brief_get = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/feed/brief",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(brief_get.status(), StatusCode::OK);

        let brief_put_body = json!({
            "brief_text": "Curate deep Rust compiler and GPUI engineering notes only."
        })
        .to_string();
        let brief_put = send_req(
            &app,
            Method::PUT,
            "/api/v1/fabushi/feed/brief",
            Some(&auth_a),
            Some(&brief_put_body),
        )
        .await;
        assert_eq!(brief_put.status(), StatusCode::OK);
        let brief_res: FabushiFeedUpdateBriefResponse =
            serde_json::from_value(read_json(brief_put).await).expect("parse brief update");
        assert!(brief_res.changed);
        assert!(brief_res.triggered_generation);

        let taste_resp = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/feed/taste",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(taste_resp.status(), StatusCode::OK);
        let taste_dto: FabushiFeedTasteProfileDto =
            serde_json::from_value(read_json(taste_resp).await).expect("parse taste");
        assert!(!taste_dto.reaction_signals.is_empty());

        // 8. Honest 503 Service Unavailable when generating with no configured LLM provider
        let gen_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/generate",
            Some(&auth_a),
            Some(r#"{"topic_instruction":"Rust async updates"}"#),
        )
        .await;
        assert_eq!(gen_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unavail: FabushiProviderUnavailableDto =
            serde_json::from_value(read_json(gen_resp).await).expect("parse unavailable");
        assert_eq!(unavail.error.code, "feed_provider_unavailable");
        assert_eq!(unavail.outcome, "unavailable");

        // 9. Strict per-user tenant isolation: user B sees zero posts from user A
        let snap_b_resp = send_req(&app, Method::GET, "/api/v1/fabushi/feed", Some(&auth_b), None).await;
        assert_eq!(snap_b_resp.status(), StatusCode::OK);
        let snap_b: FabushiFeedSnapshotResponse =
            serde_json::from_value(read_json(snap_b_resp).await).expect("parse snap B");
        assert!(snap_b.items.is_empty());

        // 10. Delete post 1
        let del_resp = send_req(
            &app,
            Method::DELETE,
            &format!("/api/v1/fabushi/feed/posts/{}", post_1.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(del_resp.status(), StatusCode::OK);
        let del_dto: FabushiFeedDeleteResponse =
            serde_json::from_value(read_json(del_resp).await).expect("parse delete");
        assert!(del_dto.deleted);

        // 11. Structured attachment_cards + proactive signal fields + dismiss endpoint
        let structured_create = json!({
            "title": "Simular Box main 即将删除",
            "body": "启动一次 main 保住这台 Box。",
            "category": "Cloud",
            "signal_kind": "deadline",
            "severity": "urgent",
            "icon_kind": "cloud_server",
            "source_origin": "session:Simular Box",
            "dedup_key": "simular_box_delete_2026_12_08",
            "target_chat_hint": "simular_ops",
            "attachment_cards": [
                {
                    "kind": "deadline",
                    "title": "Simular Box main 删除",
                    "subtitle": "启动一次 main，保住这台 Box",
                    "due_at_ms": 1796755320000_i64,
                    "month_label": "Dec",
                    "day_number": "8",
                    "weekday_label": "Tue",
                    "time_label": "18:42",
                    "tone": "critical",
                    "action_url": "fabushi://chat/simular_ops"
                }
            ]
        })
        .to_string();
        let structured_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/posts",
            Some(&auth_a),
            Some(&structured_create),
        )
        .await;
        assert_eq!(structured_resp.status(), StatusCode::CREATED);
        let structured_post: FabushiFeedPostDto =
            serde_json::from_value(read_json(structured_resp).await).expect("parse structured post");
        assert_eq!(structured_post.signal_kind, "deadline");
        assert_eq!(structured_post.severity, "urgent");
        assert_eq!(structured_post.icon_kind, "cloud_server");
        assert_eq!(
            structured_post.source_origin.as_deref(),
            Some("session:Simular Box")
        );
        assert_eq!(
            structured_post.target_chat_hint.as_deref(),
            Some("simular_ops")
        );
        assert_eq!(structured_post.attachment_cards.len(), 1);
        assert!(!structured_post.dismissed);

        let dismiss_resp = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/feed/posts/{}/dismiss", structured_post.id),
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(dismiss_resp.status(), StatusCode::OK);
        let dismissed_dto: FabushiFeedPostDto =
            serde_json::from_value(read_json(dismiss_resp).await).expect("parse dismissed post");
        assert!(dismissed_dto.dismissed);

        let after_dismiss_resp =
            send_req(&app, Method::GET, "/api/v1/fabushi/feed", Some(&auth_a), None).await;
        assert_eq!(after_dismiss_resp.status(), StatusCode::OK);
        let after_dismiss_snap: FabushiFeedSnapshotResponse =
            serde_json::from_value(read_json(after_dismiss_resp).await)
                .expect("parse snap after dismiss");
        assert!(
            !after_dismiss_snap
                .items
                .iter()
                .any(|item| item.post.id == structured_post.id),
            "Dismissed post must be excluded from active feed snapshot"
        );

        let missing_dismiss = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/feed/posts/fpost_nonexistent/dismiss",
            Some(&auth_a),
            None,
        )
        .await;
        assert_eq!(missing_dismiss.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn browser_profiles_rest_and_rpc_auth_crud_redaction_and_ssrf() {
        let state = Arc::new(AppState::new(ServerConfig::default()));
        let app = build_router_with_state(Arc::clone(&state));

        // 1. AuthBearer strictly required
        let unauth = send_req(&app, Method::GET, "/api/v1/fabushi/browser/profiles", None, None).await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let auth = format!("Bearer {}", issue_test_bearer(&app, "fp_rest_user").await);

        // 2. Create proxied profile via REST POST /api/v1/fabushi/browser/profiles
        let secret_pass = "RestVaultSecretPass#88";
        let create_body = json!({
            "name": "REST Storefront A",
            "template_id": "macos_15_m3_pro",
            "proxy": {
                "protocol": "socks5",
                "host": "rest-proxy.example.com",
                "port": 1080,
                "username": "rest_user",
                "password": secret_pass
            },
            "timezone": "America/New_York",
            "locale": "en-US"
        })
        .to_string();
        let created = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/browser/profiles",
            Some(&auth),
            Some(&create_body),
        )
        .await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_json = read_json(created).await;
        assert_eq!(created_json["ok"], true);
        assert!(!serde_json::to_string(&created_json).unwrap().contains(secret_pass));
        let pid = created_json["profile"]["profile_id"]
            .as_str()
            .expect("profile_id")
            .to_string();

        // 3. List, Get, Patch, Audit via REST aliases
        let listed = send_req(
            &app,
            Method::GET,
            "/api/v1/fabushi/browser/profiles?include_templates=true",
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(listed.status(), StatusCode::OK);
        let listed_json = read_json(listed).await;
        assert_eq!(listed_json["count"], 1);
        assert_eq!(listed_json["templates"].as_array().map(Vec::len), Some(13));

        let fetched = send_req(
            &app,
            Method::GET,
            &format!("/api/v1/fabushi/browser/profiles/{pid}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(fetched.status(), StatusCode::OK);
        assert_eq!(read_json(fetched).await["profile"]["name"], "REST Storefront A");

        let patched = send_req(
            &app,
            Method::PATCH,
            &format!("/api/v1/fabushi/browser/profiles/{pid}"),
            Some(&auth),
            Some(r#"{"notes":"patched via REST","webrtc_mode":"disabled"}"#),
        )
        .await;
        assert_eq!(patched.status(), StatusCode::OK);
        let patched_json = read_json(patched).await;
        assert_eq!(patched_json["profile"]["notes"], "patched via REST");
        assert_eq!(patched_json["profile"]["webrtc_mode"], "disabled");

        let audited = send_req(
            &app,
            Method::POST,
            &format!("/api/v1/fabushi/browser/profiles/{pid}/audit"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(audited.status(), StatusCode::OK);
        assert!(read_json(audited).await["score"].as_u64().unwrap_or(0) >= 85);

        // 4. Unified RPC /api/v1/fabushi/rpc handles browser.profiles directly
        let rpc_body = json!({
            "method": "browser.profiles",
            "params": { "action": "templates", "os_family": "linux" }
        })
        .to_string();
        let rpc_resp = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/rpc",
            Some(&auth),
            Some(&rpc_body),
        )
        .await;
        assert_eq!(rpc_resp.status(), StatusCode::OK);
        let rpc_json = read_json(rpc_resp).await;
        assert_eq!(rpc_json["ok"], true);
        assert!(rpc_json["result"]["count"].as_u64().unwrap_or(0) >= 2);

        // 5. Reject privilege escalation & private proxy SSRF with 403
        let bad_priv = send_req(
            &app,
            Method::POST,
            "/api/v1/fabushi/browser/profiles",
            Some(&auth),
            Some(r#"{"name":"SSRF","proxy":{"protocol":"socks5","host":"169.254.169.254","port":1080}}"#),
        )
        .await;
        assert_eq!(bad_priv.status(), StatusCode::FORBIDDEN);

        let bad_key = send_req(
            &app,
            Method::PATCH,
            &format!("/api/v1/fabushi/browser/profiles/{pid}"),
            Some(&auth),
            Some(r#"{"bypass_proxy_policy":true}"#),
        )
        .await;
        assert_eq!(bad_key.status(), StatusCode::FORBIDDEN);

        // 6. Delete via REST
        let deleted = send_req(
            &app,
            Method::DELETE,
            &format!("/api/v1/fabushi/browser/profiles/{pid}?remove_storage=true"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(deleted.status(), StatusCode::OK);
        assert_eq!(read_json(deleted).await["deleted"], true);
    }
}
