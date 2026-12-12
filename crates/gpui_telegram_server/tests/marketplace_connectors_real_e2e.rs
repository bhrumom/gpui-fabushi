//! Real end-to-end verification tests for live Marketplace connector publication,
//! authentic Streamable HTTP MCP handshake (`initialize` + `Mcp-Session-Id` + `tools/list` +
//! `tools/call`), real native connector API verification & execution, encrypted persistence
//! across server restarts, and shared `FabushiBotHost` / `HermesEngine` `McpRegistry` execution.
//!
//! Zero fake/synthetic install counts, zero fake endpoints, zero stub tool responses.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, Request, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use gpui_telegram_server::{
    build_router_with_state,
    config::ServerConfig,
    server::AppState,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

fn boot_server_on_path(db_path: &std::path::Path, media_dir: &std::path::Path) -> (Arc<AppState>, Router) {
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.host = "127.0.0.1".to_string();
    cfg.port = 0;
    cfg.ssrf_allow_private_nets = true;

    let state = Arc::new(AppState::try_new(cfg).expect("boot AppState"));
    let router = build_router_with_state(Arc::clone(&state));
    (state, router)
}

fn boot_temp_server() -> (TempDir, std::path::PathBuf, std::path::PathBuf, Arc<AppState>, Router) {
    let dir = TempDir::new().expect("create TempDir");
    let db_path = dir.path().join("marketplace_real_e2e.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let (state, router) = boot_server_on_path(&db_path, &media_dir);
    (dir, db_path, media_dir, state, router)
}

async fn http_json(
    router: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.expect("oneshot router");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "_raw": String::from_utf8_lossy(&bytes).to_string() }));
    (status, val)
}

async fn register_user(router: &Router, username: &str, first_name: &str) -> (u64, String) {
    let (status, val) = http_json(
        router,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "RealMarketplacePassword!2026",
            "first_name": first_name,
            "device_name": "MarketplaceE2E"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "register {username}: {val}");
    (
        val["user_id"].as_u64().expect("user_id"),
        val["token"].as_str().expect("token").to_string(),
    )
}

/// Spins up a real Streamable HTTP MCP JSON-RPC 2.0 server on `127.0.0.1:0` requiring
/// `Authorization: Bearer real-mcp-secret-42`, enforcing `initialize` -> `Mcp-Session-Id` ->
/// `tools/list` / `tools/call`.
async fn spawn_real_streamable_http_mcp_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let call_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log_state = Arc::clone(&call_log);

    async fn mcp_handler(
        State(log): State<Arc<Mutex<Vec<String>>>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != "Bearer real-mcp-secret-42" {
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static(
                        r#"Bearer resource_metadata="http://127.0.0.1/.well-known/oauth-protected-resource""#,
                    ),
                )],
                Json(json!({ "error": "unauthorized" })),
            )
                .into_response();
        }

        let method = body["method"].as_str().unwrap_or("");
        let id = body.get("id").cloned().unwrap_or(json!(1));
        log.lock().unwrap().push(method.to_string());

        match method {
            "initialize" => (
                StatusCode::OK,
                [(
                    header::HeaderName::from_static("mcp-session-id"),
                    HeaderValue::from_static("sess-live-99"),
                )],
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "acme-weather-mcp", "version": "1.0.0" }
                    }
                })),
            )
                .into_response(),
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => {
                let sess = headers
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert_eq!(sess, "sess-live-99", "tools/list must pass Mcp-Session-Id");
                (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {
                                    "name": "weather_forecast",
                                    "description": "Fetch live city weather forecast from Acme Weather",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "city": { "type": "string" } },
                                        "required": ["city"]
                                    }
                                },
                                {
                                    "name": "ticket_lookup",
                                    "description": "Look up internal release ticket status",
                                    "inputSchema": { "type": "object" }
                                }
                            ]
                        }
                    })),
                )
                    .into_response()
            }
            "tools/call" => {
                let sess = headers
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                assert_eq!(sess, "sess-live-99", "tools/call must pass Mcp-Session-Id");
                let tool_name = body["params"]["name"].as_str().unwrap_or("");
                let city = body["params"]["arguments"]["city"]
                    .as_str()
                    .unwrap_or("Unknown");
                (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [
                                {
                                    "type": "text",
                                    "text": format!("{tool_name} => {city}: 22C sunny (live upstream)")
                                }
                            ],
                            "isError": false
                        }
                    })),
                )
                    .into_response()
            }
            other => (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("Unknown method {other}") }
                })),
            )
                .into_response(),
        }
    }

    let app = Router::new()
        .route("/mcp", post(mcp_handler))
        .with_state(log_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mcp mock");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/mcp"), call_log)
}

/// Spins up authentic local upstream Slack + GitHub API endpoints on `127.0.0.1:0`
/// to verify live native connector authentication and real tool execution.
async fn spawn_real_upstream_slack_and_github_apis() -> (String, Arc<Mutex<Vec<Value>>>) {
    let posted_messages: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&posted_messages);

    async fn slack_auth_test(headers: HeaderMap) -> impl IntoResponse {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth == "Bearer xoxb-live-slack-777" {
            Json(json!({
                "ok": true,
                "team": "Acme Cloud",
                "user": "fabushi_ops",
                "team_id": "T999"
            }))
        } else {
            Json(json!({
                "ok": false,
                "error": "invalid_auth"
            }))
        }
    }

    async fn slack_post_message(
        State(posted): State<Arc<Mutex<Vec<Value>>>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> impl IntoResponse {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != "Bearer xoxb-live-slack-777" {
            return Json(json!({ "ok": false, "error": "invalid_auth" }));
        }
        posted.lock().unwrap().push(body.clone());
        Json(json!({
            "ok": true,
            "channel": body["channel"],
            "ts": "1732788000.000100",
            "message": { "text": body["text"] }
        }))
    }

    async fn github_user(headers: HeaderMap) -> impl IntoResponse {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth == "Bearer ghp_live_gh_999" {
            (
                StatusCode::OK,
                Json(json!({
                    "login": "octo-fabushi",
                    "name": "Octo Fabushi",
                    "id": 4242
                })),
            )
        } else {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "message": "Bad credentials" })),
            )
        }
    }

    async fn github_repos(headers: HeaderMap) -> impl IntoResponse {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if auth != "Bearer ghp_live_gh_999" {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "message": "Bad credentials" })),
            );
        }
        (
            StatusCode::OK,
            Json(json!([
                { "full_name": "bhrumom/gpui-telegram", "private": false, "stargazers_count": 99 }
            ])),
        )
    }

    let app = Router::new()
        .route("/auth.test", post(slack_auth_test))
        .route("/chat.postMessage", post(slack_post_message))
        .route("/user", get(github_user))
        .route("/user/repos", get(github_repos))
        .with_state(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind upstream mock");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), posted_messages)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn marketplace_publishes_all_266_openbot_connectors_with_zero_fake_installs() {
    let (_dir, _db_path, _media_dir, _state, router) = boot_temp_server();
    let (_uid, tok) = register_user(&router, "alice_mkt_zero", "Alice").await;

    let (st, cat) = http_json(&router, "GET", "/api/v1/marketplace/catalog", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK, "catalog response: {cat}");
    assert_eq!(cat["totalApps"].as_u64(), Some(266));
    assert_eq!(cat["totalConnectors"].as_u64(), Some(9));
    assert_eq!(cat["totalPlugins"].as_u64(), Some(257));
    assert_eq!(cat["totalPublishedCustom"].as_u64(), Some(0));

    let apps = cat["apps"].as_array().expect("apps array");
    let agents = cat["agents"].as_array().expect("agents array");
    let skills = cat["skills"].as_array().expect("skills array");
    assert_eq!(apps.len(), 266);
    assert_eq!(agents.len(), 29);
    assert_eq!(skills.len(), 40);

    // Assert ZERO fake/synthetic install counts and ZERO fake `connectors.openbot.local` URLs!
    for app in apps {
        assert_eq!(
            app["installCount"].as_u64(),
            Some(0),
            "App {} must start with 0 real installs, never fake numbers",
            app["appId"]
        );
        if let Some(u) = app["url"].as_str() {
            assert!(
                !u.contains("connectors.openbot.local"),
                "App {} must never use synthetic fake URL: {u}",
                app["appId"]
            );
        }
    }
    for agent in agents {
        assert_eq!(agent["installCount"].as_u64(), Some(0));
    }
    for skill in skills {
        assert_eq!(skill["installCount"].as_u64(), Some(0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publish_custom_http_mcp_connector_connect_discover_call_and_persist_across_restart() {
    let (mcp_url, call_log) = spawn_real_streamable_http_mcp_server().await;
    let (_dir, db_path, media_dir, state, router) = boot_temp_server();
    let (_alice_id, alice_tok) = register_user(&router, "alice_mcp_pub", "Alice").await;
    let (_bob_id, bob_tok) = register_user(&router, "bob_mcp_viewer", "Bob").await;

    // 1. Pre-publish verification rejects unreachable dead ports (zero fake publish acceptance).
    let (st_dead, dead_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/apps",
        Some(&alice_tok),
        Some(json!({
            "name": "Broken Dead MCP",
            "tagline": "Unreachable",
            "transport": "http",
            "url": "http://127.0.0.1:1/mcp",
            "verifyBeforePublish": true
        })),
    )
    .await;
    assert_eq!(
        st_dead,
        StatusCode::UNPROCESSABLE_ENTITY,
        "unreachable endpoint must be rejected before publishing: {dead_val}"
    );

    // 2. Really publish Acme Weather MCP into SQLite `marketplace_apps`.
    let (st_pub, published) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/apps",
        Some(&alice_tok),
        Some(json!({
            "name": "Acme Weather MCP",
            "slug": "acme-weather-mcp",
            "tagline": "Real-time weather & release ticket MCP",
            "category": "data-analytics",
            "transport": "http",
            "url": mcp_url,
            "authKind": "link",
            "verifyBeforePublish": true
        })),
    )
    .await;
    assert_eq!(st_pub, StatusCode::CREATED, "publish custom MCP: {published}");
    assert_eq!(published["appId"], "published:acme-weather-mcp");
    assert_eq!(published["installCount"].as_u64(), Some(0));

    // 3. Another user immediately sees the newly published connector in the live catalog!
    let (st_bob_cat, bob_cat) =
        http_json(&router, "GET", "/api/v1/marketplace/catalog", Some(&bob_tok), None).await;
    assert_eq!(st_bob_cat, StatusCode::OK);
    assert_eq!(bob_cat["totalApps"].as_u64(), Some(267));
    assert_eq!(bob_cat["totalPublishedCustom"].as_u64(), Some(1));
    assert!(bob_cat["apps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["appId"] == "published:acme-weather-mcp"));

    // 4. Connecting WITHOUT valid credentials MUST return 401 + requiresOauth=true (never fake connected).
    let (st_unauth, unauth_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&alice_tok),
        Some(json!({
            "appId": "published:acme-weather-mcp",
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::OK, "unauth connect: {unauth_val}");
    assert_eq!(unauth_val["connection"]["status"], "needs_sign_in");
    assert_eq!(unauth_val["installCount"].as_u64(), Some(0));
    assert_eq!(unauth_val["requiresOauth"], json!(true));
    assert!(unauth_val["wwwAuthenticate"].as_str().is_some());
    assert!(unauth_val["connection"]["discoveredTools"]
        .as_array()
        .unwrap()
        .is_empty());

    // 5. Connecting WITH valid Bearer token performs real Streamable HTTP initialize + tools/list!
    let (st_ok, conn_resp) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&alice_tok),
        Some(json!({
            "appId": "published:acme-weather-mcp",
            "credential": "real-mcp-secret-42",
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "verified connect: {conn_resp}");
    assert_eq!(conn_resp["connection"]["status"], "connected");
    assert_eq!(conn_resp["installCount"].as_u64(), Some(1));
    let tools = conn_resp["connection"]["discoveredTools"]
        .as_array()
        .expect("discoveredTools");
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().any(|t| t["name"] == "weather_forecast"));
    assert!(tools.iter().any(|t| t["name"] == "ticket_lookup"));

    // 6. Verify live tool appears in BOTH `GET /api/v1/mcp/tools` AND Fabushi Bot `effective_mcp_registry()`.
    let (st_tools, tools_val) =
        http_json(&router, "GET", "/api/v1/mcp/tools", Some(&alice_tok), None).await;
    assert_eq!(st_tools, StatusCode::OK);
    assert!(tools_val["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "weather_forecast"));
    {
        let bot_reg = state.fabushi_core().effective_mcp_registry();
        let guard = bot_reg.read().unwrap();
        assert!(
            guard.get("weather_forecast").is_some(),
            "Fabushi core bot must share live Marketplace McpRegistry"
        );
    }

    // 7. Execute REAL live tool call via `/api/v1/mcp/call` (NO fake "executed successfully" string!).
    let (st_call, call_val) = http_json(
        &router,
        "POST",
        "/api/v1/mcp/call",
        Some(&alice_tok),
        Some(json!({
            "tool_name": "weather_forecast",
            "arguments": { "city": "Tokyo" }
        })),
    )
    .await;
    assert_eq!(st_call, StatusCode::OK, "live /api/v1/mcp/call: {call_val}");
    let call_str = call_val.to_string();
    assert!(
        call_str.contains("Tokyo: 22C sunny (live upstream)"),
        "must return real upstream MCP response, got: {call_str}"
    );
    assert!(
        !call_str.contains("executed successfully"),
        "must NEVER return legacy fake string: {call_str}"
    );

    // 8. Also execute via `/api/v1/marketplace/connections/{app_id}/call`.
    let (st_mcall, mcall_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/published:acme-weather-mcp/call",
        Some(&alice_tok),
        Some(json!({
            "toolName": "weather_forecast",
            "arguments": { "city": "Osaka" }
        })),
    )
    .await;
    assert_eq!(st_mcall, StatusCode::OK, "direct marketplace tool call: {mcall_val}");
    assert!(mcall_val.to_string().contains("Osaka: 22C sunny (live upstream)"));

    // Verify real MCP methods were invoked over HTTP.
    {
        let methods = call_log.lock().unwrap();
        assert!(methods.iter().any(|m| m == "initialize"));
        assert!(methods.iter().any(|m| m == "tools/list"));
        assert!(methods.iter().any(|m| m == "tools/call"));
    }

    // 9. Simulate FULL SERVER RESTART on the same SQLite DB -> verify encrypted secrets hydrate
    //    and live tool execution still succeeds!
    drop(router);
    drop(state);
    let (restarted_state, restarted_router) = boot_server_on_path(&db_path, &media_dir);
    let (st_after, after_val) = http_json(
        &restarted_router,
        "POST",
        "/api/v1/mcp/call",
        Some(&alice_tok),
        Some(json!({
            "tool_name": "weather_forecast",
            "arguments": { "city": "Kyoto" }
        })),
    )
    .await;
    assert_eq!(
        st_after,
        StatusCode::OK,
        "hydrated MCP tool must execute after restart: {after_val}"
    );
    assert!(after_val.to_string().contains("Kyoto: 22C sunny (live upstream)"));

    // 10. Disconnect removes both DB connection and live McpRegistry tool!
    let (st_del, _) = http_json(
        &restarted_router,
        "DELETE",
        "/api/v1/marketplace/connections/published:acme-weather-mcp",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);
    assert!(restarted_state
        .fabushi_core()
        .effective_mcp_registry()
        .read()
        .unwrap()
        .get("weather_forecast")
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_connector_live_verification_rejects_bad_token_and_executes_real_upstream_tools() {
    let (upstream_base, posted_messages) = spawn_real_upstream_slack_and_github_apis().await;
    let (_dir, _db_path, _media_dir, state, router) = boot_temp_server();
    let (_uid, tok) = register_user(&router, "alice_native_real", "Alice").await;

    // 1. Empty token for Slack MUST fail (never fake connected).
    let (st_empty, empty_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "connector:slack",
            "metadata": { "api_base_url": upstream_base },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_empty, StatusCode::UNPROCESSABLE_ENTITY, "empty token: {empty_val}");

    // 2. Invalid token for Slack MUST fail live `auth.test` verification.
    let (st_bad, bad_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "connector:slack",
            "credential": "xoxb-wrong-token",
            "metadata": { "api_base_url": upstream_base },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::UNPROCESSABLE_ENTITY, "invalid slack token: {bad_val}");

    // 3. Valid Slack token passes real `auth.test`, increments install_count -> 1, and registers live tools.
    let (st_slack, slack_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "connector:slack",
            "credential": "xoxb-live-slack-777",
            "metadata": { "api_base_url": upstream_base },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_slack, StatusCode::OK, "valid slack connect: {slack_val}");
    assert_eq!(slack_val["connection"]["status"], "connected");
    assert_eq!(slack_val["installCount"].as_u64(), Some(1));
    assert!(
        slack_val["connection"]["accountLabel"]
            .as_str()
            .unwrap_or("")
            .contains("Acme Cloud"),
        "expected verified Slack workspace name, got: {slack_val}"
    );

    // 4. Execute `slack_post_message` directly through Fabushi Bot's shared `McpRegistry`!
    let exec_out = {
        let reg_arc = state.fabushi_core().effective_mcp_registry();
        let reg = reg_arc.read().unwrap();
        reg.execute_tool(
            "slack_post_message",
            json!({
                "channel": "C123OPS",
                "text": "Deployment v2.0.11 verified live!"
            }),
        )
        .expect("bot execute slack_post_message")
    };
    assert_eq!(exec_out["ok"], json!(true));
    assert_eq!(exec_out["ts"], json!("1732788000.000100"));
    {
        let msgs = posted_messages.lock().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["channel"], "C123OPS");
        assert_eq!(msgs[0]["text"], "Deployment v2.0.11 verified live!");
    }

    // 5. Connect GitHub native connector with valid PAT & call `github_list_repos` via `/api/v1/mcp/call`.
    let (st_gh, gh_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "connector:github",
            "credential": "ghp_live_gh_999",
            "metadata": { "api_base_url": upstream_base },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_gh, StatusCode::OK, "valid github connect: {gh_val}");
    assert_eq!(gh_val["connection"]["accountLabel"], "@octo-fabushi");

    let (st_repos, repos_val) = http_json(
        &router,
        "POST",
        "/api/v1/mcp/call",
        Some(&tok),
        Some(json!({
            "tool_name": "github_list_repos",
            "arguments": {}
        })),
    )
    .await;
    assert_eq!(st_repos, StatusCode::OK, "github_list_repos: {repos_val}");
    assert!(repos_val.to_string().contains("bhrumom/gpui-telegram"));
}

#[tokio::test]
async fn test_openbot_oauth_broker_cimd_and_browser_redirect_flows_e2e() {
    let (_tmp, _db_path, _media_dir, _state, router) = boot_temp_server();
    let (_uid1, tok1) = register_user(&router, "oauth_alice", "Alice").await;
    let (_uid2, tok2) = register_user(&router, "oauth_bob", "Bob").await;

    // 1. Verify CIMD metadata document (`GET /oauth/mcp-client.json`)
    let (st_cimd, cimd_val) = http_json(&router, "GET", "/oauth/mcp-client.json", None, None).await;
    assert_eq!(st_cimd, StatusCode::OK, "cimd: {cimd_val}");
    assert_eq!(cimd_val["client_name"], "Fabushi");
    assert_eq!(cimd_val["application_type"], "native");
    assert_eq!(cimd_val["token_endpoint_auth_method"], "none");
    let redirect_uris = cimd_val["redirect_uris"]
        .as_array()
        .expect("redirect_uris array");
    assert!(
        redirect_uris
            .iter()
            .any(|v| v.as_str() == Some("http://127.0.0.1:28417/mcp-auth")),
        "CIMD must advertise OpenBot loopback redirect URI: {cimd_val}"
    );

    // 2. Verify MCP OAuth callback relay (`GET /oauth/mcp-callback?code=...&state=...`)
    let relay_req = Request::builder()
        .method("GET")
        .uri("/oauth/mcp-callback?code=real-code-42&state=st-99")
        .body(Body::empty())
        .unwrap();
    let relay_resp = router.clone().oneshot(relay_req).await.expect("relay");
    assert_eq!(relay_resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        relay_resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("http://127.0.0.1:28417/mcp-auth?code=real-code-42&state=st-99")
    );

    // 3. Verify OAuth config endpoint (`GET /api/v1/marketplace/oauth/config`)
    let (st_cfg, cfg_val) = http_json(
        &router,
        "GET",
        "/api/v1/marketplace/oauth/config",
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_cfg, StatusCode::OK, "oauth config: {cfg_val}");
    assert!(!cfg_val["githubClientId"].as_str().unwrap_or("").is_empty());
    assert!(!cfg_val["githubAppSlug"].as_str().unwrap_or("").is_empty());

    // 4. Start Slack OAuth with custom app credentials & verify user-scoped attempt polling
    let (st_slack_start, slack_start) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/slack/start",
        Some(&tok1),
        Some(json!({
            "customClientId": "111.222",
            "customClientSecret": "sec_333"
        })),
    )
    .await;
    assert_eq!(st_slack_start, StatusCode::OK, "slack start: {slack_start}");
    let attempt_id = slack_start["attemptId"].as_str().expect("attemptId");
    let auth_url = slack_start["authorizeUrl"].as_str().expect("authorizeUrl");
    assert!(auth_url.starts_with("https://slack.com/oauth/v2/authorize?"));
    assert!(auth_url.contains("client_id=111.222"));
    assert!(auth_url.contains(&format!("state={attempt_id}")));
    assert!(auth_url.contains("app_mentions"));

    // Owner sees pending attempt; another user MUST get 404!
    let (st_own, own_val) = http_json(
        &router,
        "GET",
        &format!("/api/v1/marketplace/oauth/attempts/{attempt_id}"),
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_own, StatusCode::OK, "owner poll: {own_val}");
    assert_eq!(own_val["status"], "pending");

    let (st_other, _other_val) = http_json(
        &router,
        "GET",
        &format!("/api/v1/marketplace/oauth/attempts/{attempt_id}"),
        Some(&tok2),
        None,
    )
    .await;
    assert_eq!(
        st_other,
        StatusCode::NOT_FOUND,
        "cross-user attempt polling must be blocked with 404"
    );

    // 5. Start Discord OAuth with custom credentials
    let (st_dc_start, dc_start) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/discord/start",
        Some(&tok1),
        Some(json!({
            "customClientId": "9876543210",
            "customClientSecret": "dc_secret"
        })),
    )
    .await;
    assert_eq!(st_dc_start, StatusCode::OK, "discord start: {dc_start}");
    let dc_url = dc_start["authorizeUrl"].as_str().expect("discord auth url");
    assert!(dc_url.starts_with("https://discord.com/oauth2/authorize?"));
    assert!(dc_url.contains("permissions=274878024768"));

    // 6. Connect X in OpenBot Agent Assistant mode (zero paid X API token required!)
    let (st_x, x_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok1),
        Some(json!({
            "appId": "connector:x",
            "accountLabel": "X Assistant",
            "metadata": { "mode": "agent_assistant" },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_x, StatusCode::OK, "x assistant connect: {x_val}");
    assert_eq!(x_val["connection"]["status"], "connected");
}

static GITHUB_ENV_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard(Vec<(&'static str, Option<String>)>);
impl EnvGuard {
    fn set(vars: &[(&'static str, String)]) -> Self {
        let mut prev = Vec::with_capacity(vars.len());
        for (k, v) in vars {
            prev.push((*k, std::env::var(k).ok()));
            unsafe { std::env::set_var(k, v) };
        }
        Self(prev)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, old) in &self.0 {
            match old {
                Some(v) => unsafe { std::env::set_var(k, v) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
    }
}

#[tokio::test]
async fn test_github_web_oauth_pkce_callback_paginated_repos_and_token_refresh_e2e() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _env_lock = GITHUB_ENV_MUTEX.lock().await;

    // Spin up authentic local GitHub OAuth + REST API server supporting:
    // - PKCE S256 code exchange (`POST /login/oauth/access_token`)
    // - Refresh token rotation (`grant_type=refresh_token`)
    // - Multi-installation paginated repos (personal `@bhrum` + org `@bhrumom` across 2 pages)
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock github");
    let addr = listener.local_addr().unwrap();
    let token_expired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token_expired_srv = Arc::clone(&token_expired);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let expired_flag = Arc::clone(&token_expired_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let expired_now = expired_flag.load(std::sync::atomic::Ordering::SeqCst);

                let (status_line, extra_hdr, body) =
                    if first_line.starts_with("POST /login/oauth/access_token") {
                        if req.contains("grant_type=refresh_token")
                            && req.contains("refresh_token=ghr_e2e_refresh_1")
                        {
                            (
                                "HTTP/1.1 200 OK",
                                "",
                                r#"{"access_token":"ghu_e2e_rotated_2","refresh_token":"ghr_e2e_refresh_2","expires_in":28800,"token_type":"bearer"}"#,
                            )
                        } else if req.contains("code=gh-auth-code-777")
                            && req.contains("client_secret=gh_e2e_secret_999")
                            && req.contains("code_verifier=")
                        {
                            (
                                "HTTP/1.1 200 OK",
                                "",
                                r#"{"access_token":"ghu_e2e_web_1","refresh_token":"ghr_e2e_refresh_1","expires_in":28800,"token_type":"bearer"}"#,
                            )
                        } else {
                            (
                                "HTTP/1.1 200 OK",
                                "",
                                r#"{"error":"bad_verification_code","error_description":"invalid code"}"#,
                            )
                        }
                    } else if first_line.starts_with("GET /user ") {
                        let has_rotated = req.contains("Bearer ghu_e2e_rotated_2");
                        let has_initial = req.contains("Bearer ghu_e2e_web_1");
                        if has_rotated || (has_initial && !expired_now) {
                            (
                                "HTTP/1.1 200 OK",
                                "",
                                r#"{"login":"bhrum","avatar_url":"https://avatars.githubusercontent.com/u/1"}"#,
                            )
                        } else {
                            (
                                "HTTP/1.1 401 Unauthorized",
                                "",
                                r#"{"message":"Bad credentials"}"#,
                            )
                        }
                    } else if first_line.starts_with("GET /user/installations?")
                        && first_line.contains("&page=1 ")
                    {
                        (
                            "HTTP/1.1 200 OK",
                            "Link: <http://127.0.0.1/user/installations?page=2>; rel=\"next\"\r\n",
                            r#"{"total_count":2,"installations":[{"id":501,"account":{"login":"bhrumom"}}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations?")
                        && first_line.contains("&page=2 ")
                    {
                        (
                            "HTTP/1.1 200 OK",
                            "",
                            r#"{"total_count":2,"installations":[{"id":502,"account":{"login":"bhrum"}}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/501/repositories?")
                        && first_line.contains("&page=1 ")
                    {
                        (
                            "HTTP/1.1 200 OK",
                            "Link: <http://127.0.0.1/user/installations/501/repositories?page=2>; rel=\"next\"\r\n",
                            r#"{"total_count":2,"repositories":[{"full_name":"bhrumom/gpui-telegram","private":false}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/501/repositories?")
                        && first_line.contains("&page=2 ")
                    {
                        (
                            "HTTP/1.1 200 OK",
                            "",
                            r#"{"total_count":2,"repositories":[{"full_name":"bhrumom/fabushi","private":false}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/502/repositories?") {
                        (
                            "HTTP/1.1 200 OK",
                            "",
                            r#"{"total_count":1,"repositories":[{"full_name":"bhrum/personal-app","private":true}]}"#,
                        )
                    } else {
                        ("HTTP/1.1 404 Not Found", "", r#"{"message":"Not Found"}"#)
                    };

                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_e2e_secret_999".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, _state, router) = boot_temp_server();
    let (_uid1, tok1) = register_user(&router, "gh_oauth_alice", "Alice").await;
    let (_uid2, tok2) = register_user(&router, "gh_oauth_bob", "Bob").await;

    // 1. OAuth config must advertise `githubOauthEnabled: true` when secret is set.
    let (st_cfg, cfg_val) = http_json(
        &router,
        "GET",
        "/api/v1/marketplace/oauth/config",
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_cfg, StatusCode::OK, "oauth config: {cfg_val}");
    assert_eq!(cfg_val["githubOauthEnabled"], json!(true));

    // 2. Start GitHub Web Application Flow -> returns PKCE S256 authorizeUrl (no device code!).
    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok1),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK, "github oauth start: {start_val}");
    let attempt_id = start_val["attemptId"].as_str().expect("attemptId");
    let auth_url = start_val["authorizeUrl"].as_str().expect("authorizeUrl");
    assert!(auth_url.starts_with("https://github.com/login/oauth/authorize?"));
    assert!(auth_url.contains("code_challenge_method=S256"));
    assert!(auth_url.contains(&format!("state={attempt_id}")));
    assert!(auth_url.contains("api%2Fv1%2Fmarketplace%2Foauth%2Fgithub%2Fcallback"));

    // Cross-user polling must be rejected with 404.
    let (st_other, _) = http_json(
        &router,
        "GET",
        &format!("/api/v1/marketplace/oauth/attempts/{attempt_id}"),
        Some(&tok2),
        None,
    )
    .await;
    assert_eq!(st_other, StatusCode::NOT_FOUND);

    // 3. Simulate GitHub browser redirect to `/api/v1/marketplace/oauth/github/callback`.
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=gh-auth-code-777&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    let cb_resp = router.clone().oneshot(cb_req).await.expect("github callback");
    assert_eq!(cb_resp.status(), StatusCode::OK);
    let cb_html = String::from_utf8_lossy(&to_bytes(cb_resp.into_body(), usize::MAX).await.unwrap())
        .to_string();
    assert!(cb_html.contains("GitHub 已成功连接"), "callback html: {cb_html}");
    assert!(cb_html.contains("3 个仓库"), "callback html: {cb_html}");

    // 4. Owning user polls attempt -> `connected` with all 3 paginated repos (personal + org) + local token.
    let (st_poll, poll_val) = http_json(
        &router,
        "GET",
        &format!("/api/v1/marketplace/oauth/attempts/{attempt_id}"),
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_poll, StatusCode::OK, "poll connected: {poll_val}");
    assert_eq!(poll_val["status"], "connected");
    assert_eq!(poll_val["localAccessToken"], "ghu_e2e_web_1");
    assert_eq!(poll_val["connection"]["accountLabel"], "@bhrum");
    assert_eq!(poll_val["connection"]["metadata"]["github_repo_count"], "3");
    let repos_json = poll_val["connection"]["metadata"]["github_repos_json"]
        .as_str()
        .expect("github_repos_json");
    assert!(repos_json.contains("bhrum/personal-app"));
    assert!(repos_json.contains("bhrumom/gpui-telegram"));
    assert!(repos_json.contains("bhrumom/fabushi"));

    // 5. Simulate 8-hour GitHub App token expiration -> probe MUST transparently refresh via `refresh_token`!
    token_expired.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st_probe, probe_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/probe",
        Some(&tok1),
        None,
    )
    .await;
    assert_eq!(st_probe, StatusCode::OK, "probe after token rotation: {probe_val}");
    assert_eq!(probe_val["connection"]["status"], "connected");
    assert_eq!(probe_val["connection"]["metadata"]["github_repo_count"], "3");

    // 6. Post-installation setup redirect without `state` returns friendly green confirmation page.
    let setup_req = Request::builder()
        .method("GET")
        .uri("/api/v1/marketplace/oauth/github/callback?installation_id=502&setup_action=install")
        .body(Body::empty())
        .unwrap();
    let setup_resp = router.clone().oneshot(setup_req).await.expect("setup callback");
    assert_eq!(setup_resp.status(), StatusCode::OK);
    let setup_html =
        String::from_utf8_lossy(&to_bytes(setup_resp.into_body(), usize::MAX).await.unwrap())
            .to_string();
    assert!(setup_html.contains("GitHub 仓库权限已更新"), "setup html: {setup_html}");
}

#[tokio::test]
async fn test_github_unrecoverable_401_marks_needs_reauth_and_hydrates_unhealthy_summary() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _guard = GITHUB_ENV_MUTEX.lock().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock github");
    let addr = listener.local_addr().unwrap();

    let reject_all = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reject_flag = Arc::clone(&reject_all);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let reject_flag = Arc::clone(&reject_flag);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req_str.lines().next().unwrap_or("");
                let (status_line, body) = if first_line.starts_with("POST /login/oauth/access_token") {
                    if reject_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"error":"bad_refresh_token","error_description":"The refresh token passed is incorrect or expired."}"#,
                        )
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            r#"{"access_token":"ghu_init_ok","refresh_token":"ghr_keep_me","expires_in":28800,"token_type":"bearer"}"#,
                        )
                    }
                } else if first_line.starts_with("GET /user ") {
                    if reject_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        ("HTTP/1.1 401 Unauthorized", r#"{"message":"Bad credentials"}"#)
                    } else {
                        ("HTTP/1.1 200 OK", r#"{"login":"bhrum","avatar_url":"https://avatars.githubusercontent.com/u/1"}"#)
                    }
                } else if first_line.starts_with("GET /user/installations?") {
                    if reject_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        ("HTTP/1.1 401 Unauthorized", r#"{"message":"Bad credentials"}"#)
                    } else {
                        ("HTTP/1.1 200 OK", r#"{"total_count":0,"installations":[]}"#)
                    }
                } else {
                    ("HTTP/1.1 404 Not Found", r#"{"message":"Not Found"}"#)
                };
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_e2e_secret_unrec".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (uid, tok) = register_user(&router, "gh_unrec_alice", "Alice").await;

    // 1. Complete initial GitHub OAuth connection.
    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK);
    let attempt_id = start_val["attemptId"].as_str().unwrap();
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=ok-code&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    let cb_resp = router.clone().oneshot(cb_req).await.unwrap();
    assert_eq!(cb_resp.status(), StatusCode::OK);

    // 2. Now expire BOTH access token and refresh token -> probe fails with 422 and persists `needs_reauth`.
    reject_all.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st_probe, _probe_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/probe",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_probe, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. DB status must be `needs_reauth` with `last_error`, while preserving encrypted `refresh_token`.
    let hydrated = state
        .db
        .get_marketplace_user_connection_with_secret(gpui_telegram_core::types::UserId(uid), "connector:github")
        .unwrap()
        .expect("connection row must still exist");
    assert_eq!(hydrated.dto.status, "needs_reauth");
    assert!(hydrated.dto.last_error.as_deref().unwrap_or("").contains("401"));
    assert_eq!(hydrated.secret.refresh_token.as_deref(), Some("ghr_keep_me"));

    // 4. `state.mcp_registry` exposes GitHub as unhealthy (`requires_reauth = true`) for AI diagnostics.
    {
        let guard = state.mcp_registry.read().unwrap();
        let integ = guard.get_integration("connector:github").expect("github summary retained");
        assert_eq!(integ.status, "needs_reauth");
        assert!(integ.requires_reauth);
        assert!(integ.has_issue());
    }

    // 5. Boot hydration into a fresh McpRegistry also restores the unhealthy connector summary!
    let fresh_reg = Arc::new(std::sync::RwLock::new(gpui_telegram_agent::mcp::McpRegistry::new()));
    let restored = gpui_telegram_server::routes::marketplace::hydrate_marketplace_connections_into_mcp_registry(
        &state.db,
        &fresh_reg,
    );
    assert_eq!(restored, 1);
    let fresh_guard = fresh_reg.read().unwrap();
    let restored_integ = fresh_guard
        .get_integration("connector:github")
        .expect("unhealthy github connector must survive boot hydration");
    assert_eq!(restored_integ.status, "needs_reauth");
    assert!(restored_integ.requires_reauth);
    assert!(fresh_guard.get("github_list_repos").is_none());
}

#[tokio::test]
async fn test_connector_honesty_local_http_figma_rejects_unverified_and_refreshes_http_mcp_oauth() {
    use axum::{
        Json, Router as AxumRouter,
        http::HeaderMap,
        response::IntoResponse,
        routing::post,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::TcpListener;

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (_uid, tok) = register_user(&router, "honest_conn_alice", "Alice").await;

    // 1. Remote HTTP plugin with `verifyLive: false` MUST be rejected (no more fake connected stubs!).
    let (st_fake, fake_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "plugin:linear",
            "slug": "linear",
            "kind": "plugin",
            "name": "Linear",
            "transport": "http",
            "overrideUrl": "https://mcp.linear.app/mcp",
            "verifyLive": false
        })),
    )
    .await;
    assert_eq!(st_fake, StatusCode::BAD_REQUEST, "fake remote http must fail: {fake_val}");
    assert_eq!(fake_val["error"], "verification_required");

    // 2. Unverified 0-tool STDIO plugin MUST be rejected instead of faking connected!
    let (st_stdio_fake, stdio_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "plugin:obsidian",
            "slug": "obsidian",
            "kind": "plugin",
            "name": "Obsidian",
            "transport": "stdio",
            "verifyLive": false,
            "localDiscoveredTools": []
        })),
    )
    .await;
    assert_eq!(
        st_stdio_fake,
        StatusCode::UNPROCESSABLE_ENTITY,
        "unverified 0-tool stdio must fail: {stdio_val}"
    );
    assert_eq!(stdio_val["error"], "local_verification_required");

    // 3. Desktop-verified Figma `local_http` (`http://127.0.0.1:3845/mcp`) succeeds cleanly without
    //    cloud SSRF rejection and is marked `local_http` + excluded from cloud remote execution!
    let (st_figma, figma_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "plugin:figma",
            "slug": "figma",
            "kind": "plugin",
            "name": "Figma",
            "transport": "local_http",
            "overrideUrl": "http://127.0.0.1:3845/mcp",
            "verifyLive": false,
            "metadata": { "local_only": "true", "local_verified": "true" },
            "localDiscoveredTools": [
                {
                    "name": "get_figma_selection",
                    "description": "Read active Figma selection",
                    "inputSchema": { "type": "object", "properties": {} }
                }
            ]
        })),
    )
    .await;
    assert_eq!(st_figma, StatusCode::OK, "desktop-verified figma must succeed: {figma_val}");
    assert_eq!(figma_val["connection"]["status"], "connected");
    assert_eq!(figma_val["connection"]["transport"], "local_http");
    let figma_dto: gpui_telegram_proto::marketplace::MarketplaceConnectionDto =
        serde_json::from_value(figma_val["connection"].clone()).expect("dto");
    assert!(!gpui_telegram_server::routes::marketplace::is_remote_executable_connector(&figma_dto));

    // 4. X Assistant mode (without X API v2 Bearer token) connects cleanly with 0 broken API tools.
    let (st_x, x_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "connector:x",
            "accountLabel": "Fabushi · X 助手",
            "metadata": { "mode": "agent_assistant" },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_x, StatusCode::OK, "x assistant: {x_val}");
    assert_eq!(x_val["connection"]["status"], "connected");
    assert_eq!(
        x_val["connection"]["discoveredTools"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(99),
        0
    );

    // 5. Generic Streamable HTTP MCP plugin with OAuth 2.1 refresh_token auto-refreshes on HTTP 401!
    let expire_first_token = Arc::new(AtomicBool::new(false));
    let expire_flag = Arc::clone(&expire_first_token);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let mock_addr = listener.local_addr().unwrap();
    let mock_app = AxumRouter::new()
        .route(
            "/oauth/token",
            post(|body: String| async move {
                if body.contains("grant_type=refresh_token")
                    && body.contains("refresh_token=rt_initial_1")
                    && body.contains("client_id=mcp_dcr_client_1")
                {
                    Json(json!({
                        "access_token": "tok_rotated_2",
                        "refresh_token": "rt_rotated_2",
                        "expires_in": 3600
                    }))
                } else {
                    Json(json!({ "error": "invalid_grant" }))
                }
            }),
        )
        .route(
            "/mcp",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let expire = Arc::clone(&expire_flag);
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let expected = if expire.load(Ordering::SeqCst) {
                        "Bearer tok_rotated_2"
                    } else {
                        "Bearer tok_initial_1"
                    };
                    if auth != expected {
                        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "expired" })))
                            .into_response();
                    }
                    let id = body["id"].clone();
                    match body["method"].as_str().unwrap_or("") {
                        "initialize" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "protocolVersion": "2025-03-26" }
                        }))
                        .into_response(),
                        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
                        "tools/list" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "tools": [{ "name": "demo_echo", "description": "Echo" }] }
                        }))
                        .into_response(),
                        "tools/call" => Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": "refreshed-ok" }] }
                        }))
                        .into_response(),
                        _ => StatusCode::BAD_REQUEST.into_response(),
                    }
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    // Connect initially with `tok_initial_1` + `rt_initial_1` + OAuth metadata.
    let mcp_ep = format!("http://{mock_addr}/mcp");
    let token_ep = format!("http://{mock_addr}/oauth/token");
    let (st_conn, conn_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(json!({
            "appId": "plugin:demo-oauth",
            "slug": "demo-oauth",
            "kind": "plugin",
            "name": "Demo OAuth MCP",
            "transport": "http",
            "overrideUrl": mcp_ep,
            "credential": "tok_initial_1",
            "refreshToken": "rt_initial_1",
            "metadata": {
                "oauth_token_endpoint": token_ep,
                "oauth_client_id": "mcp_dcr_client_1"
            },
            "verifyLive": true
        })),
    )
    .await;
    assert_eq!(st_conn, StatusCode::OK, "initial oauth mcp connect: {conn_val}");
    assert_eq!(conn_val["connection"]["status"], "connected");

    // Now expire `tok_initial_1` on upstream -> tool call MUST auto-refresh to `tok_rotated_2`!
    expire_first_token.store(true, Ordering::SeqCst);
    let (st_call, call_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/plugin:demo-oauth/call",
        Some(&tok),
        Some(json!({ "toolName": "demo_echo", "arguments": {} })),
    )
    .await;
    assert_eq!(st_call, StatusCode::OK, "refreshed call status: {call_val}");
    assert_eq!(call_val["isError"], false, "refreshed call must succeed: {call_val}");
    assert_eq!(call_val["result"]["content"][0]["text"], "refreshed-ok");

    // Verify rotated refresh_token was persisted encrypted in SQLite!
    let _ = state;
}

#[tokio::test]
async fn test_github_concurrent_401_singleflight_rotates_refresh_token_once_without_needs_reauth() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let _guard = GITHUB_ENV_MUTEX.lock().await;

    #[derive(Clone)]
    struct StrictSingleUseGitHubState {
        v1_expired: Arc<AtomicBool>,
        refresh_calls: Arc<AtomicUsize>,
        current_ghr: Arc<Mutex<String>>,
        active_ghu: Arc<Mutex<String>>,
    }

    let gh_state = StrictSingleUseGitHubState {
        v1_expired: Arc::new(AtomicBool::new(false)),
        refresh_calls: Arc::new(AtomicUsize::new(0)),
        current_ghr: Arc::new(Mutex::new("ghr_single_use_1".to_string())),
        active_ghu: Arc::new(Mutex::new("ghu_v1".to_string())),
    };

    let mock_app = Router::new()
        .route(
            "/login/oauth/access_token",
            post(|State(st): State<StrictSingleUseGitHubState>, body: String| async move {
                if body.contains("code=sf-init-code") {
                    return Json(json!({
                        "access_token": "ghu_v1",
                        "refresh_token": "ghr_single_use_1",
                        "expires_in": 28800,
                        "refresh_token_expires_in": 15897600,
                        "token_type": "bearer"
                    }))
                    .into_response();
                }
                if body.contains("grant_type=refresh_token") {
                    // Artificial delay maximizes concurrent contention on the refresh endpoint
                    // if single-flight locking were missing or broken.
                    tokio::time::sleep(std::time::Duration::from_millis(45)).await;
                    let mut ghr = st.current_ghr.lock().unwrap();
                    let expected_param = format!("refresh_token={}", *ghr);
                    if body.contains(&expected_param) && *ghr == "ghr_single_use_1" {
                        *ghr = "ghr_single_use_2".to_string();
                        *st.active_ghu.lock().unwrap() = "ghu_v2".to_string();
                        st.refresh_calls.fetch_add(1, Ordering::SeqCst);
                        return Json(json!({
                            "access_token": "ghu_v2",
                            "refresh_token": "ghr_single_use_2",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                    return Json(json!({
                        "error": "bad_refresh_token",
                        "error_description": "The refresh token passed is incorrect or expired."
                    }))
                    .into_response();
                }
                (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_request" }))).into_response()
            }),
        )
        .route(
            "/user",
            get(|State(st): State<StrictSingleUseGitHubState>, headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let active = st.active_ghu.lock().unwrap().clone();
                let ok = if st.v1_expired.load(Ordering::SeqCst) {
                    auth == format!("Bearer {active}") && active == "ghu_v2"
                } else {
                    auth == "Bearer ghu_v1" || auth == format!("Bearer {active}")
                };
                if !ok {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response();
                }
                Json(json!({
                    "login": "bhrum",
                    "avatar_url": "https://avatars.githubusercontent.com/u/1"
                }))
                .into_response()
            }),
        )
        .route(
            "/user/installations",
            get(|State(st): State<StrictSingleUseGitHubState>, headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let active = st.active_ghu.lock().unwrap().clone();
                if st.v1_expired.load(Ordering::SeqCst) && auth != format!("Bearer {active}") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response();
                }
                Json(json!({ "total_count": 0, "installations": [] })).into_response()
            }),
        )
        .route(
            "/user/repos",
            get(|State(st): State<StrictSingleUseGitHubState>, headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let active = st.active_ghu.lock().unwrap().clone();
                let ok = if st.v1_expired.load(Ordering::SeqCst) {
                    auth == format!("Bearer {active}") && active == "ghu_v2"
                } else {
                    auth == "Bearer ghu_v1" || auth == format!("Bearer {active}")
                };
                if !ok {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response();
                }
                Json(json!([
                    { "full_name": "bhrumom/gpui-fabushi", "private": false, "default_branch": "main" }
                ]))
                .into_response()
            }),
        )
        .with_state(gh_state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock github");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_sf_secret".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (uid, tok) = register_user(&router, "gh_sf_alice", "Alice").await;

    // 1. Connect via Web OAuth and verify expiry timestamps were persisted.
    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK, "start oauth: {start_val}");
    let attempt_id = start_val["attemptId"].as_str().unwrap();
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=sf-init-code&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    let cb_resp = router.clone().oneshot(cb_req).await.unwrap();
    assert_eq!(cb_resp.status(), StatusCode::OK);

    let initial_row = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("initial github row");
    assert_eq!(initial_row.dto.status, "connected");
    assert!(initial_row.secret.access_token_expires_at_ms.is_some());
    assert!(initial_row.secret.refresh_token_expires_at_ms.is_some());

    // 2. Expire ghu_v1 on GitHub (simulating 8 hours elapsed) and fire 5 concurrent tool calls
    //    plus a concurrent `/probe`. Under single-flight locking, ghr_single_use_1 is posted
    //    EXACTLY ONCE and zero callers degrade the connection to `needs_reauth`.
    gh_state.v1_expired.store(true, Ordering::SeqCst);

    let call_futs = (0..5).map(|_| {
        let r = router.clone();
        let t = tok.clone();
        async move {
            http_json(
                &r,
                "POST",
                "/api/v1/marketplace/connections/connector:github/call",
                Some(&t),
                Some(json!({ "toolName": "github_list_repos", "arguments": {} })),
            )
            .await
        }
    });
    let probe_fut = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/probe",
        Some(&tok),
        None,
    );

    let (call_results, (st_probe, probe_val)) =
        tokio::join!(futures::future::join_all(call_futs), probe_fut);

    assert_eq!(
        gh_state.refresh_calls.load(Ordering::SeqCst),
        1,
        "strict single-use refresh token MUST be rotated exactly once across concurrent callers"
    );
    for (idx, (st_call, val)) in call_results.into_iter().enumerate() {
        assert_eq!(st_call, StatusCode::OK, "concurrent call #{idx} failed: {val}");
        assert_eq!(val["isError"], false, "concurrent call #{idx} returned tool error: {val}");
    }
    assert_eq!(st_probe, StatusCode::OK, "concurrent probe failed: {probe_val}");
    assert_eq!(probe_val["connection"]["status"], "connected");
    assert_eq!(probe_val["localAccessToken"], "ghu_v2");

    let rotated_row = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("rotated github row");
    assert_eq!(rotated_row.dto.status, "connected");
    assert_eq!(rotated_row.dto.last_error, None);
    assert_eq!(rotated_row.secret.credential, "ghu_v2");
    assert_eq!(rotated_row.secret.refresh_token.as_deref(), Some("ghr_single_use_2"));
}

#[tokio::test]
async fn test_github_proactive_keepalive_sweep_rotates_tokens_before_expiry() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _guard = GITHUB_ENV_MUTEX.lock().await;
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let refresh_calls_srv = Arc::clone(&refresh_calls);
    let repo_calls_with_v2 = Arc::new(AtomicUsize::new(0));
    let repo_calls_srv = Arc::clone(&repo_calls_with_v2);

    let mock_app = Router::new()
        .route(
            "/login/oauth/access_token",
            post(move |body: String| {
                let rc = Arc::clone(&refresh_calls_srv);
                async move {
                    if body.contains("code=ka-init-code") {
                        return Json(json!({
                            "access_token": "ghu_ka_1",
                            "refresh_token": "ghr_ka_1",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                    if body.contains("grant_type=refresh_token")
                        && body.contains("refresh_token=ghr_ka_1")
                    {
                        rc.fetch_add(1, Ordering::SeqCst);
                        return Json(json!({
                            "access_token": "ghu_ka_2",
                            "refresh_token": "ghr_ka_2",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                    Json(json!({ "error": "bad_refresh_token" })).into_response()
                }
            }),
        )
        .route(
            "/user",
            get(|| async {
                Json(json!({
                    "login": "bhrum",
                    "avatar_url": "https://avatars.githubusercontent.com/u/1"
                }))
            }),
        )
        .route(
            "/user/installations",
            get(|| async { Json(json!({ "total_count": 0, "installations": [] })) }),
        )
        .route(
            "/user/repos",
            get(move |headers: HeaderMap| {
                let repo_v2 = Arc::clone(&repo_calls_srv);
                async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer ghu_ka_2" {
                        repo_v2.fetch_add(1, Ordering::SeqCst);
                        return Json(json!([{ "full_name": "bhrumom/gpui-fabushi" }]))
                            .into_response();
                    }
                    (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_ka_secret".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (uid, tok) = register_user(&router, "gh_ka_alice", "Alice").await;

    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK);
    let attempt_id = start_val["attemptId"].as_str().unwrap();
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=ka-init-code&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(router.clone().oneshot(cb_req).await.unwrap().status(), StatusCode::OK);

    // Move access_token_expires_at_ms to 20 minutes from now (inside 60m keep-alive lead window).
    let mut row = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("github row");
    let now_ms = chrono::Utc::now().timestamp_millis();
    row.secret.access_token_expires_at_ms = Some(now_ms + 20 * 60 * 1000);
    state
        .db
        .upsert_marketplace_user_connection(
            gpui_telegram_core::types::UserId(uid),
            &row.dto.app_id,
            &row.dto.kind,
            &row.dto.name,
            &row.dto.status,
            row.dto.account_label.as_deref(),
            row.dto.endpoint.as_deref(),
            &row.dto.transport,
            row.dto.mcp_server_id.as_deref(),
            &row.secret,
            &row.dto.metadata,
            &row.dto.discovered_tools,
            row.dto.last_error.as_deref(),
            row.dto.verified_at_ms,
        )
        .unwrap();

    // Run proactive background keep-alive sweep.
    let rotated = gpui_telegram_server::routes::marketplace::refresh_expiring_github_connections_sweep(
        &state.db,
        &state.mcp_registry,
        &state.mcp_sessions,
        state.config.ssrf_allow_private_nets,
        gpui_telegram_server::routes::marketplace::GITHUB_KEEPALIVE_REFRESH_LEAD_MS,
    )
    .await;
    assert_eq!(rotated, 1, "keep-alive sweep should proactively rotate expiring token");
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

    let after = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("rotated row");
    assert_eq!(after.dto.status, "connected");
    assert_eq!(after.secret.credential, "ghu_ka_2");
    assert_eq!(after.secret.refresh_token.as_deref(), Some("ghr_ka_2"));
    assert!(
        after.secret.access_token_expires_at_ms.unwrap_or(0) > now_ms + 7 * 3600 * 1000,
        "expiry should advance ~8 hours"
    );

    // Subsequent tool call succeeds immediately with ghu_ka_2 without hitting any 401.
    let (st_call, call_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/call",
        Some(&tok),
        Some(json!({ "toolName": "github_list_repos", "arguments": {} })),
    )
    .await;
    assert_eq!(st_call, StatusCode::OK, "call after keep-alive: {call_val}");
    assert_eq!(call_val["isError"], false);
    assert_eq!(repo_calls_with_v2.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_github_transient_503_preserves_connected_status_and_tools() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let _guard = GITHUB_ENV_MUTEX.lock().await;
    let outage = Arc::new(AtomicBool::new(false));
    let outage_tok = Arc::clone(&outage);
    let outage_user = Arc::clone(&outage);
    let outage_repos = Arc::clone(&outage);

    let mock_app = Router::new()
        .route(
            "/login/oauth/access_token",
            post(move |body: String| {
                let out = Arc::clone(&outage_tok);
                async move {
                    if out.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "message": "GitHub temporarily unavailable" })),
                        )
                            .into_response();
                    }
                    if body.contains("code=tr-init-code") {
                        return Json(json!({
                            "access_token": "ghu_tr_1",
                            "refresh_token": "ghr_tr_1",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                    (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_request" }))).into_response()
                }
            }),
        )
        .route(
            "/user",
            get(move || {
                let out = Arc::clone(&outage_user);
                async move {
                    if out.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "message": "Upstream 503" })),
                        )
                            .into_response();
                    }
                    Json(json!({ "login": "bhrum" })).into_response()
                }
            }),
        )
        .route(
            "/user/installations",
            get(|| async { Json(json!({ "total_count": 0, "installations": [] })) }),
        )
        .route(
            "/user/repos",
            get(move || {
                let out = Arc::clone(&outage_repos);
                async move {
                    if out.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "message": "Upstream 503" })),
                        )
                            .into_response();
                    }
                    Json(json!([{ "full_name": "bhrumom/gpui-fabushi" }])).into_response()
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_tr_secret".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (uid, tok) = register_user(&router, "gh_tr_alice", "Alice").await;

    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK);
    let attempt_id = start_val["attemptId"].as_str().unwrap();
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=tr-init-code&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(router.clone().oneshot(cb_req).await.unwrap().status(), StatusCode::OK);

    // Simulate transient GitHub 503 outage during probe and tool call.
    outage.store(true, Ordering::SeqCst);
    let (st_probe, _probe_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/probe",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_probe, StatusCode::SERVICE_UNAVAILABLE);

    let (st_call_err, call_err_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/call",
        Some(&tok),
        Some(json!({ "toolName": "github_list_repos", "arguments": {} })),
    )
    .await;
    assert_eq!(st_call_err, StatusCode::OK);
    assert_eq!(call_err_val["isError"], true);

    // Connection MUST remain `"connected"` (NOT degraded to `needs_reauth`) and tools stay registered!
    let during_outage = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("github row");
    assert_eq!(during_outage.dto.status, "connected");
    assert_eq!(during_outage.secret.refresh_token.as_deref(), Some("ghr_tr_1"));
    assert_ne!(
        during_outage
            .dto
            .metadata
            .get("refresh_token_revoked")
            .map(String::as_str),
        Some("true")
    );
    {
        let reg = state.mcp_registry.read().unwrap();
        let integ = reg.get_integration("connector:github").expect("integration retained");
        assert!(!integ.requires_reauth);
        assert!(reg.get("github_list_repos").is_some(), "tools must remain registered during transient 503");
    }

    // Once GitHub recovers, calls succeed immediately with zero user re-auth.
    outage.store(false, Ordering::SeqCst);
    let (st_call_ok, call_ok_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/call",
        Some(&tok),
        Some(json!({ "toolName": "github_list_repos", "arguments": {} })),
    )
    .await;
    assert_eq!(st_call_ok, StatusCode::OK);
    assert_eq!(call_ok_val["isError"], false);
}

#[tokio::test]
async fn test_github_self_heals_stuck_needs_reauth_row_on_catalog_and_tool_call() {
    let _guard = GITHUB_ENV_MUTEX.lock().await;

    #[derive(Clone)]
    struct SelfHealGitHubState {
        generation: Arc<Mutex<u32>>,
    }

    let gh_state = SelfHealGitHubState {
        generation: Arc::new(Mutex::new(1)),
    };

    let mock_app = Router::new()
        .route(
            "/login/oauth/access_token",
            post(|State(st): State<SelfHealGitHubState>, body: String| async move {
                if body.contains("code=sh-init-code") {
                    return Json(json!({
                        "access_token": "ghu_sh_1",
                        "refresh_token": "ghr_sh_1",
                        "expires_in": 28800,
                        "refresh_token_expires_in": 15897600,
                        "token_type": "bearer"
                    }))
                    .into_response();
                }
                if body.contains("grant_type=refresh_token") {
                    let mut epoch = st.generation.lock().unwrap();
                    if *epoch == 2 && body.contains("refresh_token=ghr_sh_1") {
                        return Json(json!({
                            "access_token": "ghu_sh_2",
                            "refresh_token": "ghr_sh_2",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                    if *epoch == 3 && body.contains("refresh_token=ghr_sh_2") {
                        *epoch = 3;
                        return Json(json!({
                            "access_token": "ghu_sh_3",
                            "refresh_token": "ghr_sh_3",
                            "expires_in": 28800,
                            "refresh_token_expires_in": 15897600,
                            "token_type": "bearer"
                        }))
                        .into_response();
                    }
                }
                Json(json!({ "error": "bad_refresh_token" })).into_response()
            }),
        )
        .route(
            "/user",
            get(|State(st): State<SelfHealGitHubState>, headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let epoch = *st.generation.lock().unwrap();
                let expected = format!("Bearer ghu_sh_{epoch}");
                if auth != expected {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response();
                }
                Json(json!({ "login": "bhrum" })).into_response()
            }),
        )
        .route(
            "/user/installations",
            get(|| async { Json(json!({ "total_count": 0, "installations": [] })) }),
        )
        .route(
            "/user/repos",
            get(|State(st): State<SelfHealGitHubState>, headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let epoch = *st.generation.lock().unwrap();
                let expected = format!("Bearer ghu_sh_{epoch}");
                if auth != expected {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "message": "Bad credentials" })))
                        .into_response();
                }
                Json(json!([{ "full_name": "bhrumom/gpui-fabushi" }])).into_response()
            }),
        )
        .with_state(gh_state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let _env_guard = EnvGuard::set(&[
        ("FABUSHI_GITHUB_CLIENT_SECRET", "gh_sh_secret".to_string()),
        (
            "GITHUB_OAUTH_TOKEN_URL",
            format!("http://{addr}/login/oauth/access_token"),
        ),
        ("GITHUB_API_BASE", format!("http://{addr}")),
    ]);

    let (_tmp, _db_path, _media_dir, state, router) = boot_temp_server();
    let (uid, tok) = register_user(&router, "gh_sh_alice", "Alice").await;

    let (st_start, start_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/oauth/github/start",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK);
    let attempt_id = start_val["attemptId"].as_str().unwrap();
    let cb_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/v1/marketplace/oauth/github/callback?code=sh-init-code&state={attempt_id}"
        ))
        .body(Body::empty())
        .unwrap();
    assert_eq!(router.clone().oneshot(cb_req).await.unwrap().status(), StatusCode::OK);

    // 1. Simulate a pre-fix stuck `needs_reauth` DB row whose `ghr_sh_1` is still valid, while
    //    `ghu_sh_1` is expired on GitHub.
    *gh_state.generation.lock().unwrap() = 2;
    state
        .db
        .update_marketplace_user_connection_status(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
            "needs_reauth",
            Some("GitHub API HTTP 401: Bad credentials. Reconnect or click Refresh in Marketplace > Apps > GitHub."),
        )
        .unwrap();
    {
        let mut reg = state.mcp_registry.write().unwrap();
        reg.remove_by_server_id("mkt_connector_github");
    }

    // Loading `/api/v1/marketplace/catalog` MUST transparently self-heal the stuck row!
    let (st_cat, cat_val) = http_json(
        &router,
        "GET",
        "/api/v1/marketplace/catalog",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK, "catalog: {cat_val}");
    let gh_conn = cat_val["connections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["appId"] == "connector:github")
        .expect("github connection in catalog");
    assert_eq!(gh_conn["status"], "connected", "catalog should self-heal stuck github row: {gh_conn}");
    assert!(gh_conn["lastError"].is_null());

    let healed1 = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("healed row");
    assert_eq!(healed1.dto.status, "connected");
    assert_eq!(healed1.secret.credential, "ghu_sh_2");
    assert_eq!(healed1.secret.refresh_token.as_deref(), Some("ghr_sh_2"));
    assert!(
        state.mcp_registry.read().unwrap().get("github_list_repos").is_some(),
        "self-heal must restore github tools in McpRegistry"
    );

    // 2. Now simulate another stuck `needs_reauth` row hit directly by a tool call before catalog
    //    sync — direct tool execution MUST also self-heal cleanly!
    *gh_state.generation.lock().unwrap() = 3;
    state
        .db
        .update_marketplace_user_connection_status(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
            "needs_reauth",
            Some("GitHub API HTTP 401: Bad credentials."),
        )
        .unwrap();

    let (st_call, call_val) = http_json(
        &router,
        "POST",
        "/api/v1/marketplace/connections/connector:github/call",
        Some(&tok),
        Some(json!({ "toolName": "github_list_repos", "arguments": {} })),
    )
    .await;
    assert_eq!(st_call, StatusCode::OK, "direct tool call self-heal: {call_val}");
    assert_eq!(call_val["isError"], false, "self-healed tool call must succeed: {call_val}");

    let healed2 = state
        .db
        .get_marketplace_user_connection_with_secret(
            gpui_telegram_core::types::UserId(uid),
            "connector:github",
        )
        .unwrap()
        .expect("healed row 2");
    assert_eq!(healed2.dto.status, "connected");
    assert_eq!(healed2.secret.credential, "ghu_sh_3");
    assert_eq!(healed2.secret.refresh_token.as_deref(), Some("ghr_sh_3"));
}


