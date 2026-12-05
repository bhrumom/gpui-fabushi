//! Canonical `/api/v1/fabushi/*` Harness API routes and thin legacy-prefix `Deprecation`
//! compatibility layer for `/api/v1/hermes/*`, `/api/v1/orca/*`, and `/api/v1/magpie/*`.
//!
//! All canonical routes reuse the exact same handler logic backed by `state.harness`
//! (`FabushiHarnessService`) while keeping legacy routes 100% backward compatible with
//! `Deprecation: true` and `X-Fabushi-Canonical-Prefix: /api/v1/fabushi` headers.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Query, State},
    http::{HeaderName, HeaderValue, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Json, Response},
    routing::{get, patch, post},
    Router,
};
use gpui_telegram_proto::fabushi_harness_contracts::{
    FABUSHI_CANONICAL_API_PREFIX, FABUSHI_CANONICAL_PREFIX_HEADER,
    FABUSHI_DEPRECATED_API_PREFIXES,
};
use serde::Deserialize;

use crate::routes::{
    magpie_api, orca_bots, orca_bots_groups, orca_bots_items, orca_ide, orca_orchestration,
    orca_rpc, orca_share_wake, orca_telegram_bridge, orca_webhooks,
};
use crate::server::{AppState, AuthBearer};

/// Query parameters for `GET /api/v1/fabushi/harness/tools`.
#[derive(Debug, Default, Deserialize)]
pub struct HarnessToolsQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Returns true when `path` falls under one of the deprecated legacy API prefixes
/// (`/api/v1/hermes/*`, `/api/v1/orca/*`, `/api/v1/magpie/*`).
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
        // Legacy `/api/v1/hermes/worktrees*` has its own dedicated handler on `opencode_runtime`.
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

/// Attaches a Tower fallback dispatcher that transparently rewrites deprecated legacy prefix
/// requests (`/api/v1/{hermes,orca,magpie,openbot}/*`) onto the canonical `/api/v1/fabushi/*`
/// router while preserving methods, query strings, bodies, headers, and WebSocket upgrades,
/// and attaching `Deprecation: true` + `X-Fabushi-Canonical-Prefix: /api/v1/fabushi`.
pub fn attach_legacy_prefix_rewrite_fallback(router: Router) -> Router {
    use axum::http::Uri;
    use tower::ServiceExt;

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
            if let Ok(new_uri) = path_and_query.parse::<Uri>() {
                *req.uri_mut() = new_uri;
            }
            let mut resp = match target.oneshot(req).await {
                Ok(r) => r,
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
            let headers = resp.headers_mut();
            headers.insert(HeaderName::from_static("deprecation"), HeaderValue::from_static("true"));
            headers.insert(
                HeaderName::from_static(FABUSHI_CANONICAL_PREFIX_HEADER),
                HeaderValue::from_static(FABUSHI_CANONICAL_API_PREFIX),
            );
            resp
        }
    })
}

/// Lightweight Axum middleware attaching `Deprecation: true` and
/// `X-Fabushi-Canonical-Prefix: /api/v1/fabushi` headers to legacy compatibility routes
/// without altering response payloads or HTTP status codes.
pub async fn legacy_prefix_deprecation_middleware(req: Request<Body>, next: Next) -> Response {
    let deprecated = is_deprecated_legacy_prefix(req.uri().path());
    let mut resp = next.run(req).await;
    if deprecated {
        let headers = resp.headers_mut();
        headers.insert(HeaderName::from_static("deprecation"), HeaderValue::from_static("true"));
        headers.insert(
            HeaderName::from_static(FABUSHI_CANONICAL_PREFIX_HEADER),
            HeaderValue::from_static(FABUSHI_CANONICAL_API_PREFIX),
        );
    }
    resp
}

/// `GET /api/v1/fabushi/harness/status` — real-time health of the unified `FabushiHarnessService`.
pub async fn harness_status(_auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let dto = state.harness.health_dto();
    let status = if dto.healthy { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(dto)).into_response()
}

/// `GET /api/v1/fabushi/harness/overview` — full capability, brand path, progressive tool
/// catalog, MCP health, and approval-policy overview of the unified `FabushiHarnessService`.
pub async fn harness_overview(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let user_engine = match state.try_harness_agent_for_user(auth.user_id) {
        Ok(eng) => eng,
        Err(resp) => return resp,
    };
    let pending_db = user_engine.store().list_approvals(None, true).map(|v| v.len()).unwrap_or(0);
    let pending_mem = user_engine.security().read().map(|s| s.approvals.pending.len()).unwrap_or(0);
    let gate_pending = state.approval_gates.read().await.len();
    let dto = state.harness.overview_dto(pending_db.max(pending_mem).saturating_add(gate_pending));
    (StatusCode::OK, Json(dto)).into_response()
}

/// `GET /api/v1/fabushi/harness/tools` — inspects the two-tier progressive `FabushiToolCatalog`
/// and runs Okapi BM25 discovery when `?q=<query>` is supplied.
pub async fn harness_tools_list(
    _auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HarnessToolsQuery>,
) -> Response {
    let dto = state.harness.tool_catalog_response(query.q.as_deref(), query.limit.unwrap_or(10));
    (StatusCode::OK, Json(dto)).into_response()
}

/// Canonical `/api/v1/fabushi/*` router consolidating unified Harness diagnostics, RPC v3,
/// Orchestration, Worktrees, Artifacts, Webhooks, Automations, Agent Fleet, Groups, Items,
/// Relay, IDE services, and OpenAI/Anthropic gateway endpoints.
pub fn canonical_router() -> Router<Arc<AppState>> {
    Router::new()
        // Unified Harness Diagnostics & Progressive Tool Catalog
        .route("/api/v1/fabushi/harness/status", get(harness_status))
        .route("/api/v1/fabushi/harness/overview", get(harness_overview))
        .route("/api/v1/fabushi/harness/tools", get(harness_tools_list))
        // Canonical Unified RPC v3 & OpenAI/Anthropic Gateway
        .route("/api/v1/fabushi/rpc", post(orca_rpc::handle_orca_rpc))
        .route("/api/v1/fabushi/gateway/v1/models", get(magpie_api::magpie_gateway_models))
        .route("/api/v1/fabushi/gateway/v1/chat/completions", post(magpie_api::magpie_gateway_chat_completions))
        .route("/api/v1/fabushi/gateway/v1/responses", post(magpie_api::magpie_gateway_responses))
        .route("/api/v1/fabushi/gateway/v1/messages", post(magpie_api::magpie_gateway_messages))
        // Canonical Multi-Agent Orchestration
        .route("/api/v1/fabushi/orchestration/runs", get(orca_orchestration::list_runs).post(orca_orchestration::create_run))
        .route("/api/v1/fabushi/orchestration/runs/{run_id}", get(orca_orchestration::get_run))
        .route("/api/v1/fabushi/orchestration/tasks", post(orca_orchestration::create_task))
        .route("/api/v1/fabushi/orchestration/tasks/{task_id}", patch(orca_orchestration::transition_task))
        .route("/api/v1/fabushi/orchestration/workers/start", post(orca_orchestration::start_worker))
        .route("/api/v1/fabushi/orchestration/workers/done", post(orca_orchestration::complete_worker))
        .route("/api/v1/fabushi/orchestration/workers/{dispatch_id}/archive", get(orca_orchestration::read_worker_archive))
        .route("/api/v1/fabushi/orchestration/workers/{dispatch_id}/release", post(orca_orchestration::release_worker))
        .route("/api/v1/fabushi/orchestration/messages", post(orca_orchestration::send_message))
        .route("/api/v1/fabushi/orchestration/mailbox", get(orca_orchestration::check_mailbox))
        .route("/api/v1/fabushi/orchestration/questions", post(orca_orchestration::ask_question))
        .route("/api/v1/fabushi/orchestration/gates", post(orca_orchestration::create_gate))
        .route("/api/v1/fabushi/orchestration/gates/{id}/resolve", post(orca_orchestration::resolve_gate))
        .route("/api/v1/fabushi/orchestration/hosts", get(orca_orchestration::list_hosts).post(orca_orchestration::register_host))
        .route("/api/v1/fabushi/orchestration/hosts/select", post(orca_orchestration::select_host))
        // Canonical Git Worktrees & Artifacts (CRUD unified on per-user `orca_ide::worktrees`)
        .route("/api/v1/fabushi/worktrees", get(orca_ide::list_worktrees).post(orca_ide::create_worktree))
        .route(
            "/api/v1/fabushi/worktrees/{id}",
            patch(orca_ide::patch_worktree).delete(orca_ide::delete_worktree),
        )
        .route("/api/v1/fabushi/worktrees/include-copy", post(orca_ide::worktree_include_copy))
        .route("/api/v1/fabushi/worktrees/ports", get(orca_ide::worktree_ports))
        .route("/api/v1/fabushi/worktrees/cleanup", post(orca_ide::cleanup_worktree))
        .route("/api/v1/fabushi/artifacts", get(orca_ide::list_artifacts).post(orca_ide::publish_artifact))
        .route("/api/v1/fabushi/artifacts/{artifact_id}", get(orca_ide::get_artifact_by_id).patch(orca_ide::update_artifact_by_id).delete(orca_ide::delete_artifact_by_id))
        // Canonical Webhooks & Automations
        .route("/api/v1/fabushi/webhooks", get(orca_webhooks::list_webhooks).post(orca_webhooks::create_webhook))
        .route("/api/v1/fabushi/webhooks/{hook_id}", get(orca_webhooks::show_webhook).patch(orca_webhooks::patch_webhook))
        .route("/api/v1/fabushi/webhooks/{hook_id}/rotate-secret", post(orca_webhooks::rotate_webhook_secret))
        .route("/api/v1/fabushi/webhooks/{hook_id}/ingest", post(orca_webhooks::ingest_webhook))
        .route("/api/v1/fabushi/webhooks/{hook_id}/calls", get(orca_webhooks::list_webhook_calls))
        .route("/api/v1/fabushi/automations", get(orca_webhooks::list_automations).post(orca_webhooks::create_automation))
        .route("/api/v1/fabushi/automations/{id}", patch(orca_webhooks::patch_automation).delete(orca_webhooks::delete_automation))
        .route("/api/v1/fabushi/automations/watch-pr", post(orca_webhooks::start_watch_pr))
        .route("/api/v1/fabushi/automations/watch-pr/{watch_id}", get(orca_webhooks::get_watch_pr))
        .route("/api/v1/fabushi/automations/watch-pr/{watch_id}/wake", post(orca_webhooks::wake_watch_pr))
        // Canonical Diff Review, Vault Search, Plugins & IDE Helpers
        .route("/api/v1/fabushi/diff-annotations", get(orca_ide::list_diff_annotations).post(orca_ide::create_diff_annotation))
        .route("/api/v1/fabushi/diff-annotations/batch", get(orca_ide::diff_annotations_batch))
        .route("/api/v1/fabushi/vault/search", get(orca_ide::vault_search_get).post(orca_ide::vault_search_post))
        .route("/api/v1/fabushi/vault/index", post(orca_ide::vault_index_post))
        .route("/api/v1/fabushi/plugins", get(orca_ide::list_plugins).post(orca_ide::manage_plugins))
        .route("/api/v1/fabushi/ide/config/parse", post(orca_ide::parse_orca_yaml))
        .route("/api/v1/fabushi/ide/computer/guard", post(orca_ide::computer_guard))
        .route("/api/v1/fabushi/ide/usage", get(orca_ide::usage_roster_get).post(orca_ide::usage_roster_post))
        .route("/api/v1/fabushi/ide/hibernation/check", get(orca_ide::hibernation_check_get).post(orca_ide::hibernation_check_post))
        .route("/api/v1/fabushi/ide/e2ee/handshake", post(orca_ide::e2ee_handshake))
        .route("/api/v1/fabushi/ide/profile-state", get(orca_ide::profile_state_get).put(orca_ide::profile_state_put).post(orca_ide::profile_state_put))
        // Canonical Agent Fleet, Memory, Tidy-Up, Items, Groups, Access, Share & Relay
        .route("/api/v1/fabushi/bots", get(orca_bots::list_bots).post(orca_bots::create_bot))
        .route("/api/v1/fabushi/bots/templates", get(orca_bots::list_templates))
        .route("/api/v1/fabushi/bots/from-template", post(orca_bots::from_template))
        .route("/api/v1/fabushi/bots/{bot_id}", get(orca_bots::get_bot).patch(orca_bots::update_bot).delete(orca_bots::delete_bot))
        .route("/api/v1/fabushi/bots/{bot_id}/memory", get(orca_bots::memory_get).post(orca_bots::memory_write))
        .route("/api/v1/fabushi/bots/{bot_id}/memory/forget", post(orca_bots::memory_forget))
        .route("/api/v1/fabushi/bots/{bot_id}/memory/undo", post(orca_bots::memory_undo))
        .route("/api/v1/fabushi/bots/{bot_id}/tidy-up", post(orca_bots::tidy_up_run))
        .route("/api/v1/fabushi/bots/{bot_id}/tidy-up/undo", post(orca_bots::tidy_up_undo))
        .route("/api/v1/fabushi/bots/{bot_id}/items", get(orca_bots_items::list_bot_items).post(orca_bots_items::create_bot_item))
        .route("/api/v1/fabushi/items/{item_num}", get(orca_bots_items::get_item).patch(orca_bots_items::patch_item))
        .route("/api/v1/fabushi/items/{item_num}/comment", post(orca_bots_items::comment_item))
        .route("/api/v1/fabushi/items/{item_num}/snooze", post(orca_bots_items::snooze_item))
        .route("/api/v1/fabushi/needs-you", get(orca_bots_items::needs_you))
        .route("/api/v1/fabushi/bots/{bot_id}/look-around", get(orca_bots_items::look_around_get).post(orca_bots_items::look_around_post))
        .route("/api/v1/fabushi/bots/{bot_id}/up-next", get(orca_bots_items::up_next_get).post(orca_bots_items::up_next_post))
        .route("/api/v1/fabushi/groups", get(orca_bots_groups::list_groups).post(orca_bots_groups::create_group))
        .route("/api/v1/fabushi/groups/{group_id}", get(orca_bots_groups::get_group))
        .route("/api/v1/fabushi/groups/{group_id}/threads", post(orca_bots_groups::create_group_thread))
        .route("/api/v1/fabushi/groups/{group_id}/send", post(orca_bots_groups::send_group_message))
        .route("/api/v1/fabushi/groups/{group_id}/messages", get(orca_bots_groups::list_group_messages))
        .route("/api/v1/fabushi/access", get(orca_bots_groups::access_list_all))
        .route("/api/v1/fabushi/bots/{bot_id}/access", get(orca_bots_groups::access_list).post(orca_bots_groups::access_create))
        .route("/api/v1/fabushi/bots/{bot_id}/access/decide", post(orca_bots_groups::access_decide))
        .route("/api/v1/fabushi/bots/{bot_id}/hand-over", post(orca_bots_groups::hand_over))
        .route("/api/v1/fabushi/bots/{bot_id}/chat-tree", get(orca_bots_groups::chat_tree_get).post(orca_bots_groups::chat_tree_post))
        .route("/api/v1/fabushi/bots/{bot_id}/chats", get(orca_bots_groups::bot_chats_list).post(orca_bots_groups::bot_chats_create))
        .route("/api/v1/fabushi/bots/{bot_id}/reply", post(orca_bots_groups::bot_reply))
        .route("/api/v1/fabushi/wake", get(orca_share_wake::orca_wake_ws))
        .route("/api/v1/fabushi/bots/{bot_id}/package/export", post(orca_share_wake::package_export))
        .route("/api/v1/fabushi/bots/package/import", post(orca_share_wake::package_import))
        .route("/api/v1/fabushi/bots/share/identity", get(orca_share_wake::share_identity))
        .route("/api/v1/fabushi/bots/{bot_id}/share/seal", post(orca_share_wake::share_seal))
        .route("/api/v1/fabushi/bots/share/open", post(orca_share_wake::share_open))
        .route("/api/v1/fabushi/bots/import/discover", get(orca_share_wake::import_discover_get).post(orca_share_wake::import_discover_post))
        .route("/api/v1/fabushi/relay/start", post(orca_share_wake::relay_start))
        .route("/api/v1/fabushi/relay/status", get(orca_share_wake::relay_status))
        .route("/api/v1/fabushi/relay/tools", post(orca_share_wake::relay_register_tool))
        .route("/api/v1/fabushi/relay/grants", post(orca_share_wake::relay_register_grant))
        .route("/api/v1/fabushi/relay/revoke", post(orca_share_wake::relay_revoke))
        .route("/api/v1/fabushi/bots/{bot_id}/im/link", get(orca_telegram_bridge::get_telegram_link).post(orca_telegram_bridge::link_telegram_chat))
        .route("/api/v1/fabushi/bots/{bot_id}/im/card", post(orca_telegram_bridge::post_telegram_card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;
    use gpui_telegram_proto::fabushi_harness_contracts::{
        FabushiCallerScope, FabushiHarnessHealthDto, FabushiHarnessOverviewDto,
        FabushiHarnessToolCatalogResponse, FabushiProviderUnavailableDto, FabushiRpcRequest,
    };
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
        app.clone().oneshot(builder.body(body).unwrap()).await.unwrap()
    }

    async fn read_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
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
        let resp = send_req(app, Method::POST, "/api/v1/auth/register", None, Some(&payload)).await;
        assert_eq!(resp.status(), StatusCode::CREATED, "register user must return 201 Created");
        read_json(resp).await["token"].as_str().expect("bearer token").to_string()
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
        assert!(!is_deprecated_legacy_prefix("/api/v1/fabushi/harness/status"));
        assert!(!is_deprecated_legacy_prefix("/api/v1/fabushi/rpc"));
        assert!(!is_deprecated_legacy_prefix("/api/v1/fabushi/magpie/state"));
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
            rewrite_legacy_api_path("/api/v1/orca/ide/orca-yaml/parse").as_deref(),
            Some("/api/v1/fabushi/ide/config/parse")
        );
        assert_eq!(
            rewrite_legacy_api_path("/api/v1/orca/bots/b1/telegram/link").as_deref(),
            Some("/api/v1/fabushi/bots/b1/im/link")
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
        let auth_hdr = format!("Bearer {}", issue_test_bearer(&app, "harness_unify_user").await);

        // 1. Canonical `/api/v1/fabushi/harness/status` succeeds with NO Deprecation header.
        let status_resp = send_req(&app, Method::GET, "/api/v1/fabushi/harness/status", Some(&auth_hdr), None).await;
        assert_eq!(status_resp.status(), StatusCode::OK);
        assert!(status_resp.headers().get("deprecation").is_none());
        let health: FabushiHarnessHealthDto = serde_json::from_value(read_json(status_resp).await).unwrap();
        assert!(health.healthy && health.state_db_ok && health.memory_service_ok);
        assert_eq!(health.brand, "Fabushi");
        assert_eq!(health.canonical_api_prefix, "/api/v1/fabushi");

        // 2. Canonical `/api/v1/fabushi/harness/overview` & `/tools?q=terminal`.
        let ov_resp = send_req(&app, Method::GET, "/api/v1/fabushi/harness/overview", Some(&auth_hdr), None).await;
        assert_eq!(ov_resp.status(), StatusCode::OK);
        let overview: FabushiHarnessOverviewDto = serde_json::from_value(read_json(ov_resp).await).unwrap();
        assert!(overview.approvals.single_use_policy_enforced);
        assert!(overview.approvals.shell_prefix_generalization_blocked);
        assert!(overview.tools.deferred_directory_count > 0);

        let tools_resp = send_req(&app, Method::GET, "/api/v1/fabushi/harness/tools?q=terminal&limit=5", Some(&auth_hdr), None).await;
        assert_eq!(tools_resp.status(), StatusCode::OK);
        let tools_dto: FabushiHarnessToolCatalogResponse = serde_json::from_value(read_json(tools_resp).await).unwrap();
        assert!(!tools_dto.search_hits.is_empty());

        // 3. Canonical core capability routes return 200 OK without Deprecation headers.
        for canonical_uri in [
            "/api/v1/fabushi/orchestration/runs",
            "/api/v1/fabushi/worktrees",
            "/api/v1/fabushi/webhooks",
            "/api/v1/fabushi/automations",
            "/api/v1/fabushi/artifacts",
        ] {
            let resp = send_req(&app, Method::GET, canonical_uri, Some(&auth_hdr), None).await;
            assert_eq!(resp.status(), StatusCode::OK, "canonical route {canonical_uri} failed");
            assert!(resp.headers().get("deprecation").is_none());
        }

        // 4. Canonical `/api/v1/fabushi/rpc` vs deprecated `/api/v1/orca/rpc`.
        let rpc_payload = serde_json::to_string(&FabushiRpcRequest {
            method: "bots.list".to_string(),
            params: json!({}),
            protocol_version: orca_core::RUNTIME_PROTOCOL_VERSION,
            caller_scope: FabushiCallerScope::Desktop,
            operation_id: None,
        })
        .unwrap();
        let canon_rpc = send_req(&app, Method::POST, "/api/v1/fabushi/rpc", Some(&auth_hdr), Some(&rpc_payload)).await;
        assert_eq!(canon_rpc.status(), StatusCode::OK);
        assert!(canon_rpc.headers().get("deprecation").is_none());

        let legacy_rpc = send_req(&app, Method::POST, "/api/v1/orca/rpc", Some(&auth_hdr), Some(&rpc_payload)).await;
        assert_eq!(legacy_rpc.status(), StatusCode::OK);
        assert_eq!(legacy_rpc.headers().get("deprecation").and_then(|v| v.to_str().ok()), Some("true"));
        assert_eq!(
            legacy_rpc.headers().get(FABUSHI_CANONICAL_PREFIX_HEADER).and_then(|v| v.to_str().ok()),
            Some(FABUSHI_CANONICAL_API_PREFIX)
        );

        // 5. Legacy prefixes `/api/v1/hermes/*`, `/api/v1/orca/*`, `/api/v1/magpie/*`
        //    stay backward-compatible while emitting Deprecation + Canonical-Prefix headers.
        for legacy_uri in [
            "/api/v1/hermes/status",
            "/api/v1/orca/bots",
            "/api/v1/orca/orchestration/runs",
            "/api/v1/magpie/v1/models",
        ] {
            let resp = send_req(&app, Method::GET, legacy_uri, Some(&auth_hdr), None).await;
            assert_eq!(resp.status(), StatusCode::OK, "legacy route {legacy_uri} failed");
            assert_eq!(resp.headers().get("deprecation").and_then(|v| v.to_str().ok()), Some("true"));
            assert_eq!(
                resp.headers().get(FABUSHI_CANONICAL_PREFIX_HEADER).and_then(|v| v.to_str().ok()),
                Some(FABUSHI_CANONICAL_API_PREFIX)
            );
        }

        // 6. Forced tidy-up without real LLM provider or explicit draft returns honest 503 unavailable.
        let create_body = json!({"name": "HonestTidyBot", "agent": "claude"}).to_string();
        let created = send_req(&app, Method::POST, "/api/v1/fabushi/bots", Some(&auth_hdr), Some(&create_body)).await;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created_json = read_json(created).await;
        let bot_id = created_json["id"]
            .as_str()
            .or_else(|| created_json["bot"]["id"].as_str())
            .expect("created bot id");

        let tidy_uri = format!("/api/v1/fabushi/bots/{bot_id}/tidy-up");
        let forced = send_req(&app, Method::POST, &tidy_uri, Some(&auth_hdr), Some(r#"{"force":true}"#)).await;
        assert_eq!(forced.status(), StatusCode::SERVICE_UNAVAILABLE);
        let unavailable: FabushiProviderUnavailableDto = serde_json::from_value(read_json(forced).await).unwrap();
        assert_eq!(unavailable.error.code, "tidy_up_provider_unavailable");
        assert_eq!(unavailable.outcome, "unavailable");
        assert!(!unavailable.provider_configured && unavailable.memory_service_ready);

        // 7. Explicit draft still runs full 16-validator consolidation and applies cleanly.
        let draft_body = json!({"draft": {"learned": ["- 2026-12-04 Fact: Fabushi harness unified."]}}).to_string();
        let applied = send_req(&app, Method::POST, &tidy_uri, Some(&auth_hdr), Some(&draft_body)).await;
        assert_eq!(applied.status(), StatusCode::OK);
        assert_eq!(read_json(applied).await["outcome"], "applied");
    }
}
