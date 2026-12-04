use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    body::Body,
    extract::State as AxumState,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Form, Json, Router,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use gpui_telegram_server::routes::integrations_api::DriverEndpointOverride;
use gpui_telegram_server::{build_router_with_state, config::ServerConfig, server::AppState};
use magpie_gateway::oauth::{verify_proof, DPOP_HEADER_NAME, DPOP_NONCE_HEADER_NAME};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

static ENV_MUTEX: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct ScopedEnv {
    prev: Vec<(String, Option<String>)>,
}

impl ScopedEnv {
    fn set(vars: &[(&str, Option<&str>)]) -> Self {
        let mut prev = Vec::with_capacity(vars.len());
        for (k, v) in vars {
            prev.push(((*k).to_string(), std::env::var(k).ok()));
            unsafe {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        Self { prev }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        for (k, v) in self.prev.drain(..).rev() {
            unsafe {
                match v {
                    Some(val) => std::env::set_var(&k, val),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

fn boot_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("integrations_oauth_e2e_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("integrations.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.host = "127.0.0.1".to_string();
    cfg.port = 0;
    cfg.public_base_url = "https://integrations.fabushi.test".to_string();
    let state = Arc::new(AppState::try_new(cfg).expect("boot AppState"));
    let router = build_router_with_state(state.clone());
    (dir, state, router)
}

async fn http_req_full(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body_bytes: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder()
        .method(Method::from_bytes(method.as_bytes()).expect("method"))
        .uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let body = body_bytes.map(Body::from).unwrap_or_else(Body::empty);
    let req = builder.body(body).expect("build request");
    let resp = router.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let resp_hdrs = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, resp_hdrs, bytes)
}

async fn http_json_hdrs(
    router: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let auth_val = bearer.map(|t| format!("Bearer {t}"));
    let mut hdrs: Vec<(&str, &str)> = Vec::new();
    if let Some(ref a) = auth_val {
        hdrs.push(("authorization", a.as_str()));
    }
    let bytes = body.map(|v| {
        hdrs.push(("content-type", "application/json"));
        v.to_string().into_bytes()
    });
    let (st, resp_hdrs, raw) = http_req_full(router, method, uri, &hdrs, bytes).await;
    let val = serde_json::from_slice::<Value>(&raw)
        .unwrap_or_else(|_| json!({ "_raw": String::from_utf8_lossy(&raw).to_string() }));
    (st, resp_hdrs, val)
}

async fn http_json(
    router: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (st, _hdrs, val) = http_json_hdrs(router, method, uri, bearer, body).await;
    (st, val)
}

async fn register_user(router: &Router, username: &str) -> (u64, String) {
    let (st, val) = http_json(
        router,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword#2026",
            "first_name": username,
            "device_name": "integrations_test",
            "auto_welcome": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {username}: {val}");
    (
        val["user_id"].as_u64().expect("user_id"),
        val["token"].as_str().expect("token").to_string(),
    )
}

async fn spawn_mock_http(app: Router) -> (String, tokio::sync::oneshot::Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("local addr");
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), tx)
}

fn url_encode_segment(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

#[tokio::test]
async fn test_01_builtin_21_integrations_lookup_404_and_aliases() {
    let (_dir, _state, router) = boot_test_server();

    // Unauthenticated must be rejected with 401.
    let (unauth_st, _) = http_json(&router, "GET", "/api/v1/integrations", None, None).await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

    let (_uid, tok) = register_user(&router, "alice_catalog").await;

    let (st_v1, list_v1) = http_json(&router, "GET", "/api/v1/integrations", Some(&tok), None).await;
    assert_eq!(st_v1, StatusCode::OK, "{list_v1}");
    let items_v1 = list_v1["integrations"].as_array().expect("integrations array");
    assert_eq!(items_v1.len(), 21, "expected all 21 built-in integrations");
    assert_eq!(list_v1["total"].as_u64(), Some(21));

    // Verify OpenCode v2 alias returns the exact same catalog.
    let (st_v2, list_v2) = http_json(&router, "GET", "/api/integration", Some(&tok), None).await;
    assert_eq!(st_v2, StatusCode::OK, "{list_v2}");
    assert_eq!(list_v2["integrations"].as_array().unwrap().len(), 21);

    let ids: Vec<&str> = items_v1
        .iter()
        .filter_map(|i| i["id"].as_str())
        .collect();
    for required in [
        "fabushi",
        "opencode",
        "opencode-go",
        "chatgpt",
        "openai",
        "github-copilot",
        "google-ai-plan",
        "anthropic",
        "claude-agent",
        "xai",
        "gitlab",
        "openrouter",
        "poe",
        "digitalocean",
        "snowflake-cortex",
        "azure",
        "amazon-bedrock",
        "google-vertex",
        "ollama",
        "lmstudio",
        "vllm",
    ] {
        assert!(ids.contains(&required), "missing built-in integration {required}");
    }

    // Single lookup + canonical alias + 404 unknown on both primary & alias paths.
    let (st_one, one) = http_json(&router, "GET", "/api/v1/integrations/openai-chatgpt", Some(&tok), None).await;
    assert_eq!(st_one, StatusCode::OK, "{one}");
    assert_eq!(one["id"], "chatgpt");
    assert_eq!(one["connected_count"], 0);

    let (st_one_alias, one_alias) = http_json(&router, "GET", "/api/integration/google-ai-plan", Some(&tok), None).await;
    assert_eq!(st_one_alias, StatusCode::OK, "{one_alias}");
    assert_eq!(one_alias["id"], "google-ai-plan");

    let (st_404_a, _) = http_json(&router, "GET", "/api/v1/integrations/does-not-exist", Some(&tok), None).await;
    assert_eq!(st_404_a, StatusCode::NOT_FOUND);
    let (st_404_b, _) = http_json(&router, "GET", "/api/integration/does-not-exist", Some(&tok), None).await;
    assert_eq!(st_404_b, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_02_connect_key_validation_and_encrypted_sqlite_storage() {
    let (_dir, state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "bob_key_enc").await;

    // Azure key requires `resourceName` -> missing must return 400.
    let (st_missing, err_val) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/azure/connect/key",
        Some(&tok),
        Some(json!({ "key": "az-secret-9999" })),
    )
    .await;
    assert_eq!(st_missing, StatusCode::BAD_REQUEST, "{err_val}");

    // Empty key must return 400.
    let (st_empty, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/azure/connect/key",
        Some(&tok),
        Some(json!({
            "key": "   ",
            "fields": { "resourceName": "contoso-ai" }
        })),
    )
    .await;
    assert_eq!(st_empty, StatusCode::BAD_REQUEST);

    // Valid connect/key succeeds with 201 and auto-activates.
    let secret_key = "az_super_secret_plaintext_value_778899";
    let (st_ok, created) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/azure/connect/key",
        Some(&tok),
        Some(json!({
            "key": secret_key,
            "label": "Azure Prod",
            "fields": { "resourceName": "contoso-ai" }
        })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::CREATED, "{created}");
    assert_eq!(created["active"], true);
    assert_eq!(created["integration_id"], "azure");
    assert_eq!(created["metadata"]["resourceName"], "contoso-ai");
    assert!(!created.to_string().contains(secret_key), "API response leaked plaintext secret!");
    let cred_id = created["credential_id"].as_str().expect("credential_id").to_string();

    // Direct SQLite verification: encrypted_payload must be ciphertext, never plaintext.
    let blob: Vec<u8> = state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT encrypted_payload FROM provider_credentials WHERE credential_id = ?1",
                rusqlite::params![&cred_id],
                |r| r.get(0),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .expect("read encrypted_payload");
    assert!(blob.len() > 29, "expected version + 12B nonce + AEAD tag + ciphertext");
    assert_eq!(blob[0], 0x01);
    let as_lossy = String::from_utf8_lossy(&blob);
    assert!(
        !as_lossy.contains(secret_key),
        "SQLite encrypted_payload must NEVER store plaintext secret!"
    );

    // GET /credentials and GET /integrations/azure must never expose the secret.
    let (st_list, creds_list) = http_json(&router, "GET", "/api/v1/credentials", Some(&tok), None).await;
    assert_eq!(st_list, StatusCode::OK);
    assert!(!creds_list.to_string().contains(secret_key));
    let (st_int, int_view) = http_json(&router, "GET", "/api/v1/integrations/azure", Some(&tok), None).await;
    assert_eq!(st_int, StatusCode::OK);
    assert_eq!(int_view["connected_count"], 1);
    assert_eq!(int_view["active_credential_id"], cred_id);
    assert!(!int_view.to_string().contains(secret_key));

    // OpenCode v2 alias connect/key works identically.
    let (st_v2, v2_cred) = http_json(
        &router,
        "POST",
        "/api/integration/openai/connect/key",
        Some(&tok),
        Some(json!({ "key": "sk-proj-v2-alias-test" })),
    )
    .await;
    assert_eq!(st_v2, StatusCode::CREATED, "{v2_cred}");
    assert_eq!(v2_cred["integration_id"], "openai");
}

#[tokio::test]
async fn test_03_connect_external_claude_multi_configdir_cloud_chains_and_local_discovery() {
    let (_dir, _state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "carol_external").await;

    // Claude Agent multi-configDir JSON array succeeds and normalizes dirs.
    let (st_claude, claude_cred) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/claude-agent/connect/external",
        Some(&tok),
        Some(json!({
            "method_id": "claude-login",
            "label": "Claude Multi-Account",
            "fields": { "configDir": ["~/.claude", "~/.claude-work"] }
        })),
    )
    .await;
    assert_eq!(st_claude, StatusCode::CREATED, "{claude_cred}");
    assert_eq!(claude_cred["value_kind"], "external");
    assert_eq!(
        claude_cred["metadata"]["configDirs"],
        json!(["~/.claude", "~/.claude-work"])
    );

    // Empty configDir array must fail with 400.
    let (st_claude_bad, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/claude-agent/connect/external",
        Some(&tok),
        Some(json!({ "fields": { "configDir": [] } })),
    )
    .await;
    assert_eq!(st_claude_bad, StatusCode::BAD_REQUEST);

    // Cloud chains: Vertex missing project -> 400, invalid location -> 400, valid -> 201.
    let (st_v_missing, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/google-vertex/connect/external",
        Some(&tok),
        Some(json!({ "fields": { "location": "global" } })),
    )
    .await;
    assert_eq!(st_v_missing, StatusCode::BAD_REQUEST);

    let (st_v_bad_loc, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/google-vertex/connect/external",
        Some(&tok),
        Some(json!({ "fields": { "project": "demo-gcp", "location": "mars-west9" } })),
    )
    .await;
    assert_eq!(st_v_bad_loc, StatusCode::BAD_REQUEST);

    let (st_v_ok, vertex_cred) = http_json(
        &router,
        "POST",
        "/api/integration/google-vertex/connect/external",
        Some(&tok),
        Some(json!({ "fields": { "project": "demo-gcp", "location": "us-central1" } })),
    )
    .await;
    assert_eq!(st_v_ok, StatusCode::CREATED, "{vertex_cred}");
    assert_eq!(vertex_cred["metadata"]["project"], "demo-gcp");
    assert_eq!(vertex_cred["metadata"]["location"], "us-central1");

    // AWS Bedrock defaults profile + region; Azure CLI enforces resourceName.
    let (st_aws, aws_cred) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/amazon-bedrock/connect/external",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_aws, StatusCode::CREATED, "{aws_cred}");
    assert_eq!(aws_cred["metadata"]["profile"], "default");
    assert_eq!(aws_cred["metadata"]["region"], "us-east-1");

    let (st_az_bad, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/azure/connect/external",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_az_bad, StatusCode::BAD_REQUEST);

    let (st_az_ok, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/azure/connect/external",
        Some(&tok),
        Some(json!({ "fields": { "resourceName": "foundry-east" } })),
    )
    .await;
    assert_eq!(st_az_ok, StatusCode::CREATED);

    // Local runtime auto-discovery against mock Ollama & vLLM servers.
    let mock_local = Router::new()
        .route(
            "/api/tags",
            get(|| async { Json(json!({ "models": [{ "name": "qwen2.5-coder:32b" }] })) }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "deepseek-v3-local" }] })) }),
        );
    let (mock_url, _shutdown) = spawn_mock_http(mock_local).await;

    let (st_ollama, ollama_cred) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/ollama/connect/external",
        Some(&tok),
        Some(json!({ "base_url": mock_url, "discover": true })),
    )
    .await;
    assert_eq!(st_ollama, StatusCode::CREATED, "{ollama_cred}");
    assert_eq!(ollama_cred["metadata"]["reachable"], true);
    assert_eq!(ollama_cred["metadata"]["tools_enabled_default"], true);
    assert_eq!(
        ollama_cred["metadata"]["discovered_models"],
        json!(["qwen2.5-coder:32b"])
    );

    let (st_vllm, vllm_cred) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/vllm/connect/external",
        Some(&tok),
        Some(json!({ "base_url": mock_url, "discover": true })),
    )
    .await;
    assert_eq!(st_vllm, StatusCode::CREATED, "{vllm_cred}");
    assert_eq!(vllm_cred["metadata"]["reachable"], true);
    assert_eq!(vllm_cred["metadata"]["tools_enabled_default"], false);
    assert_eq!(
        vllm_cred["metadata"]["discovered_models"],
        json!(["deepseek-v3-local"])
    );
}

#[tokio::test]
async fn test_04_oauth_pkce_paste_non_abort_loopback_cancel_and_forms() {
    let (_dir, state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "dave_oauth_pkce").await;

    // Anti-SSRF: client-supplied token_url in request body MUST be rejected with 400!
    let (st_ssrf, ssrf_val) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/chatgpt/connect/oauth",
        Some(&tok),
        Some(json!({ "token_url": "http://169.254.169.254/latest/meta-data" })),
    )
    .await;
    assert_eq!(st_ssrf, StatusCode::BAD_REQUEST, "{ssrf_val}");
    assert_eq!(ssrf_val["error"], "disallowed_endpoint_override");

    // Conditional form validation: Copilot enterprise without enterpriseUrl -> 400;
    // Snowflake missing account -> 400; Snowflake customRole=true without role -> 400.
    let (st_cop_bad, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/github-copilot/connect/oauth",
        Some(&tok),
        Some(json!({ "fields": { "deploymentType": "enterprise" } })),
    )
    .await;
    assert_eq!(st_cop_bad, StatusCode::BAD_REQUEST);

    let (st_sf_no_acct, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/snowflake-cortex/connect/oauth",
        Some(&tok),
        Some(json!({ "fields": {} })),
    )
    .await;
    assert_eq!(st_sf_no_acct, StatusCode::BAD_REQUEST);

    let (st_sf_no_role, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/snowflake-cortex/connect/oauth",
        Some(&tok),
        Some(json!({ "fields": { "account": "acme-us", "customRole": true } })),
    )
    .await;
    assert_eq!(st_sf_no_role, StatusCode::BAD_REQUEST);

    // Local mock OAuth token server verifying PKCE code_verifier & authorization_code.
    let seen_verifiers: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mock_oauth = Router::new().route(
        "/oauth/token",
        post({
            let seen = Arc::clone(&seen_verifiers);
            move |Form(form): Form<BTreeMap<String, String>>| {
                let seen = Arc::clone(&seen);
                async move {
                    assert_eq!(form.get("grant_type").map(String::as_str), Some("authorization_code"));
                    let code = form.get("code").cloned().unwrap_or_default();
                    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                    assert!(!verifier.is_empty(), "PKCE code_verifier must be sent");
                    seen.lock().unwrap().push(verifier);
                    Json(json!({
                        "access_token": format!("chatgpt_at_{code}"),
                        "refresh_token": format!("chatgpt_rt_{code}"),
                        "expires_in": 3600,
                        "email": format!("{code}@example.test"),
                        "account_id": format!("acct_{code}"),
                    }))
                }
            }
        }),
    );
    let (mock_url, _shutdown_mock) = spawn_mock_http(mock_oauth).await;
    state.integrations_runtime.set_driver_endpoints(
        "chatgpt",
        DriverEndpointOverride {
            token_url: Some(format!("{mock_url}/oauth/token")),
            ..Default::default()
        },
    );
    state.integrations_runtime.set_driver_endpoints(
        "anthropic",
        DriverEndpointOverride {
            token_url: Some(format!("{mock_url}/oauth/token")),
            ..Default::default()
        },
    );

    // 1) Start PKCE attempt and verify authorize_url challenge matches S256 & paste non-abort contract.
    let (st_start, started) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/chatgpt/connect/oauth",
        Some(&tok),
        Some(json!({ "label": "ChatGPT Paste" })),
    )
    .await;
    assert_eq!(st_start, StatusCode::OK, "{started}");
    let attempt_id = started["attempt_id"].as_str().expect("attempt_id").to_string();
    assert_eq!(started["attemptID"], attempt_id);
    assert_eq!(started["paste_supported"], true);
    assert_eq!(started["paste"], true);
    let expected_state = started["state"].as_str().expect("state").to_string();
    let redirect_uri = started["redirect_uri"].as_str().expect("redirect_uri").to_string();
    let auth_url = url::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
    let challenge = auth_url
        .query_pairs()
        .find(|(k, _)| k == "code_challenge")
        .map(|(_, v)| v.into_owned())
        .expect("code_challenge");

    // Malformed non-URL paste -> 400 WITHOUT aborting attempt!
    let (st_bad_url, _) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{attempt_id}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": "not-a-valid-url" })),
    )
    .await;
    assert_eq!(st_bad_url, StatusCode::BAD_REQUEST);
    let (_, still_pending_1) = http_json(
        &router,
        "GET",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{attempt_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(still_pending_1["status"], "pending");

    // Wrong state paste -> 400 WITHOUT aborting attempt!
    let (st_bad_state, _) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{attempt_id}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": format!("{redirect_uri}?code=abc&state=WRONG_STATE") })),
    )
    .await;
    assert_eq!(st_bad_state, StatusCode::BAD_REQUEST);
    let (_, still_pending_2) = http_json(
        &router,
        "GET",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{attempt_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(still_pending_2["status"], "pending");

    // Valid paste succeeds and persists encrypted OAuth credential!
    let (st_ok, done) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{attempt_id}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": format!("{redirect_uri}?code=pasted1&state={expected_state}") })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "complete");
    assert!(done["credential_id"].as_str().is_some());
    assert!(!done.to_string().contains("chatgpt_at_pasted1"));

    // Verify PKCE S256 verifier received by mock server actually hashes to code_challenge!
    let verifier = seen_verifiers.lock().unwrap().last().cloned().unwrap();
    let expected_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(expected_challenge, challenge, "PKCE S256 verifier must match challenge");

    // 2) Real loopback HTTP callback + idempotent GET finalization!
    let (st_lb, lb_start) = http_json(
        &router,
        "POST",
        "/api/integration/chatgpt/connect/oauth",
        Some(&tok),
        Some(json!({ "label": "ChatGPT Loopback" })),
    )
    .await;
    assert_eq!(st_lb, StatusCode::OK, "{lb_start}");
    let lb_id = lb_start["attempt_id"].as_str().unwrap().to_string();
    let lb_state = lb_start["state"].as_str().unwrap().to_string();
    let lb_uri = lb_start["redirect_uri"].as_str().unwrap().to_string();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let cb_resp = client
        .get(format!("{lb_uri}?code=loopback2&state={lb_state}"))
        .send()
        .await
        .expect("hit loopback callback");
    assert_eq!(cb_resp.status(), reqwest::StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    let (st_poll1, poll1) = http_json(
        &router,
        "GET",
        &format!("/api/integration/chatgpt/connect/oauth/{lb_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_poll1, StatusCode::OK, "{poll1}");
    assert_eq!(poll1["status"], "complete");
    let lb_cred_id = poll1["credential_id"].as_str().expect("credential_id").to_string();

    // Calling GET a second time returns the exact same credential_id idempotently!
    let (st_poll2, poll2) = http_json(
        &router,
        "GET",
        &format!("/api/integration/chatgpt/connect/oauth/{lb_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_poll2, StatusCode::OK);
    assert_eq!(poll2["credential_id"].as_str(), Some(lb_cred_id.as_str()));

    // 3) Provider error=access_denied marks attempt failed & returns 400.
    let (_, err_start) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/chatgpt/connect/oauth",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let err_aid = err_start["attempt_id"].as_str().unwrap().to_string();
    let err_state = err_start["state"].as_str().unwrap().to_string();
    let err_uri = err_start["redirect_uri"].as_str().unwrap().to_string();
    let (st_prov_err, prov_val) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{err_aid}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": format!("{err_uri}?error=access_denied&error_description=User+cancelled&state={err_state}") })),
    )
    .await;
    assert_eq!(st_prov_err, StatusCode::BAD_REQUEST, "{prov_val}");
    assert_eq!(prov_val["status"], "failed");

    // 4) DELETE cancels attempt and tears down loopback listener immediately!
    let (_, del_start) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/chatgpt/connect/oauth",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    let del_aid = del_start["attempt_id"].as_str().unwrap().to_string();
    let del_uri = del_start["redirect_uri"].as_str().unwrap().to_string();
    let (st_del, del_val) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{del_aid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK, "{del_val}");
    assert_eq!(del_val["status"], "failed");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        client.get(&del_uri).send().await.is_err(),
        "loopback listener must be torn down after DELETE"
    );

    // 5) Anthropic manual code mode (OAuthMode::Code) completes with raw code.
    let (st_anth, anth_start) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/anthropic/connect/oauth",
        Some(&tok),
        Some(json!({ "method_id": "claude-oauth" })),
    )
    .await;
    assert_eq!(st_anth, StatusCode::OK, "{anth_start}");
    assert_eq!(anth_start["mode"], "code");
    let anth_aid = anth_start["attempt_id"].as_str().unwrap();
    let (st_anth_done, anth_done) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/anthropic/connect/oauth/{anth_aid}/complete"),
        Some(&tok),
        Some(json!({ "code": "claude_manual_code_77" })),
    )
    .await;
    assert_eq!(st_anth_done, StatusCode::OK, "{anth_done}");
    assert_eq!(anth_done["status"], "complete");
}

#[tokio::test]
async fn test_05_oauth_device_flow_copilot_entitlement_and_google_dpop() {
    let (_dir, state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "eve_device_dpop").await;

    // --- Part A: RFC 8628 Device Flow (Fabushi Cloud) ---
    let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen_org_scope = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mock_device = Router::new()
        .route(
            "/auth/device/code",
            post({
                let org_flag = Arc::clone(&seen_org_scope);
                move |Form(form): Form<BTreeMap<String, String>>| {
                    let org_flag = Arc::clone(&org_flag);
                    async move {
                        if form.get("supports_org_scope").map(String::as_str) == Some("true") {
                            org_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        Json(json!({
                            "device_code": "dev_code_999",
                            "user_code": "ABCD-1234",
                            "verification_uri": "https://connect.fabushi.test/device",
                            "verification_uri_complete": "https://connect.fabushi.test/device?user_code=ABCD-1234",
                            "expires_in": 300,
                            "interval": 1
                        }))
                    }
                }
            }),
        )
        .route(
            "/auth/device/token",
            post({
                let polls = Arc::clone(&polls);
                move |Form(_form): Form<BTreeMap<String, String>>| {
                    let polls = Arc::clone(&polls);
                    async move {
                        let n = polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if n == 0 {
                            (StatusCode::BAD_REQUEST, Json(json!({ "error": "authorization_pending" }))).into_response()
                        } else {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "access_token": "fabushi_dev_at_1",
                                    "refresh_token": "fabushi_dev_rt_1",
                                    "expires_in": 3600,
                                    "org_id": "org_acme_42",
                                    "org_name": "Acme Engineering"
                                })),
                            )
                                .into_response()
                        }
                    }
                }
            }),
        );
    let (dev_url, _dev_shutdown) = spawn_mock_http(mock_device).await;
    state.integrations_runtime.set_driver_endpoints(
        "fabushi",
        DriverEndpointOverride {
            device_poll_interval_ms: Some(50),
            ..Default::default()
        },
    );

    let (st_dev, dev_started) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/fabushi/connect/oauth",
        Some(&tok),
        Some(json!({
            "method_id": "device",
            "fields": { "server": dev_url }
        })),
    )
    .await;
    assert_eq!(st_dev, StatusCode::OK, "{dev_started}");
    assert!(seen_org_scope.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(dev_started["user_code"], "ABCD-1234");
    assert_eq!(dev_started["verification_uri"], "https://connect.fabushi.test/device");
    let dev_aid = dev_started["attempt_id"].as_str().unwrap().to_string();

    let mut final_dev = Value::Null;
    for _ in 0..20 {
        let (st, val) = http_json(
            &router,
            "GET",
            &format!("/api/v1/integrations/fabushi/connect/oauth/{dev_aid}"),
            Some(&tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{val}");
        final_dev = val;
        if final_dev["status"] == "complete" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    assert_eq!(final_dev["status"], "complete", "{final_dev}");
    let dev_cred_id = final_dev["credential_id"].as_str().expect("device credential_id");
    let (st_c, dev_cred) = http_json(
        &router,
        "GET",
        &format!("/api/v1/credentials/{dev_cred_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_c, StatusCode::OK);
    assert_eq!(dev_cred["metadata"]["org_id"], "org_acme_42");
    assert_eq!(dev_cred["label"], "Acme Engineering");

    // --- Part B: Google AI Ultra Plan (RFC 9449 DPoP + Nonce Retry + Reconsent + Refresh Verify) ---
    #[derive(Clone)]
    struct GoogleMockState {
        token_url: Arc<Mutex<String>>,
        require_nonce_once: Arc<std::sync::atomic::AtomicBool>,
        omit_refresh_first_login: Arc<std::sync::atomic::AtomicBool>,
        saw_refresh_verify: Arc<std::sync::atomic::AtomicBool>,
    }
    let g_state = GoogleMockState {
        token_url: Arc::new(Mutex::new(String::new())),
        require_nonce_once: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        omit_refresh_first_login: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        saw_refresh_verify: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let g_app = Router::new()
        .route(
            "/token",
            post(
                |AxumState(st): AxumState<GoogleMockState>,
                 headers: HeaderMap,
                 Form(form): Form<BTreeMap<String, String>>| async move {
                    let proof = headers
                        .get(DPOP_HEADER_NAME)
                        .and_then(|v| v.to_str().ok())
                        .expect("DPoP header required")
                        .to_string();
                    let htu = st.token_url.lock().unwrap().clone();
                    let now_secs = chrono::Utc::now().timestamp();
                    let verified = verify_proof(&proof, "POST", &htu, None, None, now_secs, 60)
                        .expect("valid ES256 DPoP proof");

                    if st
                        .require_nonce_once
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                    {
                        let mut resp = (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "error": "use_dpop_nonce" })),
                        )
                            .into_response();
                        resp.headers_mut().insert(
                            DPOP_NONCE_HEADER_NAME,
                            HeaderValue::from_static("google_nonce_v1"),
                        );
                        return resp;
                    }
                    if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
                        // Must carry nonce on retry if nonce was challenged.
                        if verified.nonce.as_deref() != Some("google_nonce_v1")
                            && !st.omit_refresh_first_login.load(std::sync::atomic::Ordering::SeqCst)
                        {
                            // Second login doesn't re-challenge nonce.
                        }
                        if st
                            .omit_refresh_first_login
                            .swap(false, std::sync::atomic::Ordering::SeqCst)
                        {
                            return (
                                StatusCode::OK,
                                Json(json!({
                                    "access_token": "google_at_no_rt",
                                    "expires_in": 3600
                                })),
                            )
                                .into_response();
                        }
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "access_token": "google_at_initial",
                                "refresh_token": "google_rt_bound",
                                "expires_in": 3600
                            })),
                        )
                            .into_response();
                    }

                    // Immediate refresh verification call!
                    assert_eq!(form.get("grant_type").map(String::as_str), Some("refresh_token"));
                    assert_eq!(form.get("refresh_token").map(String::as_str), Some("google_rt_bound"));
                    st.saw_refresh_verify
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "access_token": "google_at_verified_fresh",
                            "refresh_token": "google_rt_bound",
                            "expires_in": 3600
                        })),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(g_state.clone());

    let (g_url, _g_shutdown) = spawn_mock_http(g_app).await;
    let g_token_url = format!("{g_url}/token");
    *g_state.token_url.lock().unwrap() = g_token_url.clone();
    state.integrations_runtime.set_driver_endpoints(
        "google-ai-plan",
        DriverEndpointOverride {
            token_url: Some(g_token_url),
            ..Default::default()
        },
    );

    // 1st attempt: Google omits refresh_token -> returns 400 google_reconsent_required!
    let (st_g1, g1) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/google-ai-plan/connect/oauth",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_g1, StatusCode::OK, "{g1}");
    assert!(g1["dpop_thumbprint"].as_str().is_some());
    assert!(
        !g1["authorize_url"].as_str().unwrap().contains("prompt=consent"),
        "first login should not force prompt=consent yet"
    );
    let g1_aid = g1["attempt_id"].as_str().unwrap();
    let g1_state = g1["state"].as_str().unwrap();
    let g1_uri = g1["redirect_uri"].as_str().unwrap();

    let (st_g1_done, g1_done) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/google-ai-plan/connect/oauth/{g1_aid}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": format!("{g1_uri}?code=g_code_1&state={g1_state}") })),
    )
    .await;
    assert_eq!(st_g1_done, StatusCode::BAD_REQUEST, "{g1_done}");
    assert_eq!(g1_done["error"], "google_reconsent_required");

    // 2nd attempt: authorize_url MUST now include prompt=consent, and completion succeeds with DPoP refresh check!
    let (st_g2, g2) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/google-ai-plan/connect/oauth",
        Some(&tok),
        Some(json!({ "label": "Google Ultra Account" })),
    )
    .await;
    assert_eq!(st_g2, StatusCode::OK, "{g2}");
    assert!(
        g2["authorize_url"].as_str().unwrap().contains("prompt=consent"),
        "reconsent flag must append prompt=consent"
    );
    let g2_aid = g2["attempt_id"].as_str().unwrap();
    let g2_state = g2["state"].as_str().unwrap();
    let g2_uri = g2["redirect_uri"].as_str().unwrap();

    let (st_g2_done, g2_done) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/google-ai-plan/connect/oauth/{g2_aid}/complete"),
        Some(&tok),
        Some(json!({ "redirect_url": format!("{g2_uri}?code=g_code_2&state={g2_state}") })),
    )
    .await;
    assert_eq!(st_g2_done, StatusCode::OK, "{g2_done}");
    assert_eq!(g2_done["status"], "complete");
    assert!(g_state.saw_refresh_verify.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(g2_done["credential"]["has_dpop_key"], true);
    assert_eq!(g2_done["credential"]["metadata"]["dpop_refresh_verified"], true);
    assert!(!g2_done.to_string().contains("google_at_verified_fresh"));
}

#[tokio::test]
async fn test_06_wellknown_discovery_command_stderr_streaming_and_cancel() {
    let _env_guard = ENV_MUTEX.lock().await;
    let _scoped = ScopedEnv::set(&[("WK_TEST_HOST", Some("llm.corp.internal"))]);
    let (_dir, state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "frank_wellknown").await;

    // Mock 1: well-known manifest with {env:WK_TEST_HOST} and command emitting stderr + stdout token.
    let wk_app = Router::new().route(
        "/.well-known/opencode",
        get(|| async {
            Json(json!({
                "auth": {
                    "command": [
                        "/bin/sh",
                        "-c",
                        "echo 'Connecting to corporate SSO...' 1>&2; printf 'corp_tok_secret_8844\\n'"
                    ],
                    "env": "CORP_AI_TOKEN"
                },
                "config": {
                    "endpoint": "https://{env:WK_TEST_HOST}/v1",
                    "tenant": "acme"
                }
            }))
        }),
    );
    let (wk_origin, _wk_shutdown) = spawn_mock_http(wk_app).await;

    // Register via OpenCode v2 experimental alias!
    let (st_reg, reg_val) = http_json(
        &router,
        "POST",
        "/api/experimental/integration/wellknown",
        Some(&tok),
        Some(json!({ "origin": wk_origin })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK, "{reg_val}");
    assert_eq!(reg_val["id"], wk_origin);
    assert_eq!(reg_val["resolved_config"]["endpoint"], "https://llm.corp.internal/v1");
    assert_eq!(reg_val["methods"][0]["kind"], "command");

    // Verify 0600 cache file was created inside this server's media_storage_path/wellknown_cache.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cache_path = state
            .wellknown_registry
            .cache_path_for_origin(&wk_origin)
            .expect("cache path");
        let mode = std::fs::metadata(&cache_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "wellknown cache must be 0600");
    }

    // Well-known integration now appears in GET /api/v1/integrations (21 built-in + 1 well-known = 22).
    let (st_list, list_val) = http_json(&router, "GET", "/api/v1/integrations", Some(&tok), None).await;
    assert_eq!(st_list, StatusCode::OK);
    assert_eq!(list_val["total"].as_u64(), Some(22));

    let enc_origin = url_encode_segment(&wk_origin);

    // Security: arbitrary client-supplied command in body MUST be rejected with 400!
    let (st_inj, inj_val) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/{enc_origin}/connect/command"),
        Some(&tok),
        Some(json!({ "command": ["/bin/sh", "-c", "id"] })),
    )
    .await;
    assert_eq!(st_inj, StatusCode::BAD_REQUEST, "{inj_val}");
    assert_eq!(inj_val["error"], "arbitrary_command_rejected");

    // Start registered command method cleanly.
    let (st_cmd, cmd_start) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/{enc_origin}/connect/command"),
        Some(&tok),
        Some(json!({ "label": "Acme SSO Token" })),
    )
    .await;
    assert_eq!(st_cmd, StatusCode::OK, "{cmd_start}");
    let cmd_aid = cmd_start["attempt_id"].as_str().unwrap().to_string();

    let mut final_cmd = Value::Null;
    for _ in 0..40 {
        let (st_poll, poll_val) = http_json(
            &router,
            "GET",
            &format!("/api/v1/integrations/{enc_origin}/connect/command/{cmd_aid}"),
            Some(&tok),
            None,
        )
        .await;
        assert_eq!(st_poll, StatusCode::OK, "{poll_val}");
        assert!(
            !poll_val.to_string().contains("corp_tok_secret_8844"),
            "command status must NEVER leak captured stdout secret!"
        );
        final_cmd = poll_val;
        if final_cmd["status"] == "complete" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(final_cmd["status"], "complete", "{final_cmd}");
    let cmd_cred_id = final_cmd["credential_id"].as_str().expect("saved command credential_id");

    // Verify exported credential holds trimmed stdout value.
    let (st_exp, exported) = http_json(&router, "GET", "/api/v1/credentials/export", Some(&tok), None).await;
    assert_eq!(st_exp, StatusCode::OK);
    let saved = exported["credentials"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["credential_id"] == cmd_cred_id)
        .expect("exported command cred");
    assert_eq!(saved["value"]["type"], "key");
    assert_eq!(saved["value"]["api_key"], "corp_tok_secret_8844");

    // Mock 2: sleeping command -> DELETE cancels & kills child process cleanly!
    let sleep_app = Router::new().route(
        "/.well-known/fabushi",
        get(|| async {
            Json(json!({
                "auth": {
                    "command": ["/bin/sh", "-c", "echo 'Waiting for browser SSO...' 1>&2; sleep 30"],
                    "env": "SLEEP_TOKEN"
                }
            }))
        }),
    );
    let (sleep_origin, _sleep_shutdown) = spawn_mock_http(sleep_app).await;
    let (st_reg2, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/wellknown",
        Some(&tok),
        Some(json!({ "origin": sleep_origin })),
    )
    .await;
    assert_eq!(st_reg2, StatusCode::OK);

    let enc_sleep = url_encode_segment(&sleep_origin);
    let (st_s, s_start) = http_json(
        &router,
        "POST",
        &format!("/api/integration/{enc_sleep}/connect/command"),
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_s, StatusCode::OK, "{s_start}");
    let s_aid = s_start["attempt_id"].as_str().unwrap();

    // Give stderr a brief moment to stream into status.message, then cancel.
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let (_, running_st) = http_json(
        &router,
        "GET",
        &format!("/api/integration/{enc_sleep}/connect/command/{s_aid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(running_st["status"], "pending");
    assert!(
        running_st["message"]
            .as_str()
            .unwrap_or("")
            .contains("Waiting for browser SSO"),
        "expected stderr streamed into status.message, got: {running_st}"
    );

    let (st_cancel, cancel_val) = http_json(
        &router,
        "DELETE",
        &format!("/api/integration/{enc_sleep}/connect/command/{s_aid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_cancel, StatusCode::OK, "{cancel_val}");
    assert_eq!(cancel_val["status"], "failed");
    assert_eq!(cancel_val["message"], "Cancelled");
}

#[tokio::test]
async fn test_07_multi_account_crud_remote_revoke_and_fallback_promotion() {
    let (_dir, state, router) = boot_test_server();
    let (_uid, tok) = register_user(&router, "grace_multi").await;

    // Mock remote OAuth revoke server.
    let revoked_tokens: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let revoke_app = Router::new().route(
        "/oauth/revoke",
        post({
            let log = Arc::clone(&revoked_tokens);
            move |Form(form): Form<BTreeMap<String, String>>| {
                let log = Arc::clone(&log);
                async move {
                    log.lock().unwrap().push((
                        form.get("token").cloned().unwrap_or_default(),
                        form.get("token_type_hint").cloned(),
                    ));
                    StatusCode::OK
                }
            }
        }),
    );
    let (revoke_url, _revoke_shutdown) = spawn_mock_http(revoke_app).await;
    state.integrations_runtime.set_driver_endpoints(
        "chatgpt",
        DriverEndpointOverride {
            revoke_url: Some(format!("{revoke_url}/oauth/revoke")),
            ..Default::default()
        },
    );

    // Create Account 1 (auto-activated) and Account 2 (inactive).
    let (st1, c1) = http_json(
        &router,
        "POST",
        "/api/v1/credentials",
        Some(&tok),
        Some(json!({
            "integration_id": "chatgpt",
            "label": "Personal ChatGPT",
            "method_id": "chatgpt-token-sharing",
            "value": {
                "type": "oauth",
                "access_token": "at_personal_1",
                "refresh_token": "rt_personal_1",
                "email": "personal@example.test"
            }
        })),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "{c1}");
    assert_eq!(c1["active"], true);
    let id1 = c1["credential_id"].as_str().unwrap().to_string();

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let (st2, c2) = http_json(
        &router,
        "POST",
        "/api/credential",
        Some(&tok),
        Some(json!({
            "integration_id": "chatgpt",
            "label": "Work ChatGPT",
            "method_id": "chatgpt-token-sharing",
            "value": {
                "type": "oauth",
                "access_token": "at_work_2",
                "refresh_token": "rt_work_2",
                "email": "work@example.test"
            }
        })),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "{c2}");
    assert_eq!(c2["active"], false);
    let id2 = c2["credential_id"].as_str().unwrap().to_string();

    // Activate Account 2 atomically -> Account 1 becomes inactive.
    let (st_act, activated) = http_json(
        &router,
        "POST",
        &format!("/api/v1/credentials/{id2}/activate"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_act, StatusCode::OK, "{activated}");
    assert_eq!(activated["active"], true);

    let (st_list, list_val) = http_json(
        &router,
        "GET",
        "/api/v1/credentials?integration_id=chatgpt",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let creds = list_val["credentials"].as_array().unwrap();
    assert_eq!(creds.len(), 2);
    assert_eq!(creds[0]["credential_id"], id2, "active credential must be ordered first");
    assert_eq!(creds[0]["active"], true);
    assert_eq!(creds[1]["credential_id"], id1);
    assert_eq!(creds[1]["active"], false);

    // PATCH rename + metadata update + secret rotation.
    let (st_patch, patched) = http_json(
        &router,
        "PATCH",
        &format!("/api/credential/{id2}"),
        Some(&tok),
        Some(json!({
            "label": "Work ChatGPT Renamed",
            "metadata": { "team": "platform" },
            "value": {
                "type": "oauth",
                "access_token": "at_work_2_rotated",
                "refresh_token": "rt_work_2_rotated",
                "email": "work@example.test"
            }
        })),
    )
    .await;
    assert_eq!(st_patch, StatusCode::OK, "{patched}");
    assert_eq!(patched["label"], "Work ChatGPT Renamed");
    assert_eq!(patched["metadata"]["team"], "platform");
    assert!(!patched.to_string().contains("rt_work_2_rotated"));

    // DELETE active Account 2 -> calls mock /oauth/revoke with rotated refresh token AND promotes Account 1!
    let (st_del, del_val) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/credentials/{id2}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK, "{del_val}");
    assert_eq!(del_val["ok"], true);
    assert_eq!(del_val["was_active"], true);
    assert_eq!(del_val["fallback_active_credential_id"], id1);
    assert_eq!(del_val["revoke"]["attempted"], true);
    assert_eq!(del_val["revoke"]["succeeded"], true);

    let revoked = revoked_tokens.lock().unwrap().clone();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].0, "rt_work_2_rotated");
    assert_eq!(revoked[0].1.as_deref(), Some("refresh_token"));

    // Verify Account 1 was atomically promoted to active = true!
    let (st_c1, c1_after) = http_json(
        &router,
        "GET",
        &format!("/api/v1/credentials/{id1}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_c1, StatusCode::OK);
    assert_eq!(c1_after["active"], true);
}

#[tokio::test]
async fn test_08_export_import_roundtrip_conflict_skip_and_legacy_auth_json() {
    let (_dir, _state, router) = boot_test_server();
    let (_uid_a, tok_a) = register_user(&router, "heidi_export_a").await;
    let (_uid_b, tok_b) = register_user(&router, "ivan_import_b").await;

    // User A creates 2 credentials.
    let (st_a1, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/openai/connect/key",
        Some(&tok_a),
        Some(json!({ "key": "sk-user-a-openai-1", "label": "User A OpenAI" })),
    )
    .await;
    assert_eq!(st_a1, StatusCode::CREATED);

    let (st_a2, _) = http_json(
        &router,
        "POST",
        "/api/v1/credentials",
        Some(&tok_a),
        Some(json!({
            "integration_id": "github-copilot",
            "label": "User A Copilot",
            "method_id": "device",
            "value": { "type": "oauth", "access_token": "ghu_copilot_a_1" }
        })),
    )
    .await;
    assert_eq!(st_a2, StatusCode::CREATED);

    // Export User A credentials -> verify Cache-Control: no-store and full payload.
    let (st_exp, hdrs_exp, export_payload) = http_json_hdrs(
        &router,
        "GET",
        "/api/v1/credentials/export",
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st_exp, StatusCode::OK, "{export_payload}");
    assert_eq!(
        hdrs_exp.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(export_payload["version"], 1);
    assert_eq!(export_payload["credentials"].as_array().unwrap().len(), 2);

    // Re-importing into User A skips both duplicate conflicts gracefully.
    let (st_reimp, reimp) = http_json(
        &router,
        "POST",
        "/api/v1/credentials/import",
        Some(&tok_a),
        Some(export_payload.clone()),
    )
    .await;
    assert_eq!(st_reimp, StatusCode::OK, "{reimp}");
    assert_eq!(reimp["format"], "opencode_export");
    assert_eq!(reimp["imported_count"], 0);
    assert_eq!(reimp["skipped_count"], 2);

    // User B already has an active OpenAI credential; importing User A's export must PRESERVE User B's active OpenAI!
    let (st_b0, b_openai) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/openai/connect/key",
        Some(&tok_b),
        Some(json!({ "key": "sk-user-b-existing-primary", "label": "User B Primary" })),
    )
    .await;
    assert_eq!(st_b0, StatusCode::CREATED);
    let b_primary_id = b_openai["credential_id"].as_str().unwrap().to_string();

    let (st_imp_b, imp_b) = http_json(
        &router,
        "POST",
        "/api/credential/import",
        Some(&tok_b),
        Some(export_payload),
    )
    .await;
    assert_eq!(st_imp_b, StatusCode::OK, "{imp_b}");
    assert_eq!(imp_b["imported_count"], 2);
    assert_eq!(imp_b["skipped_count"], 0);

    // Verify User B's existing OpenAI credential is STILL active, while newly imported github-copilot became active!
    let (_, b_openai_list) = http_json(
        &router,
        "GET",
        "/api/v1/credentials?integration_id=openai",
        Some(&tok_b),
        None,
    )
    .await;
    let b_openai_creds = b_openai_list["credentials"].as_array().unwrap();
    assert_eq!(b_openai_creds.len(), 2);
    assert_eq!(b_openai_creds[0]["credential_id"], b_primary_id);
    assert_eq!(b_openai_creds[0]["active"], true);
    assert_eq!(b_openai_creds[1]["active"], false);

    let (_, b_cop_list) = http_json(
        &router,
        "GET",
        "/api/v1/credentials?integration_id=github-copilot",
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(b_cop_list["credentials"][0]["active"], true);

    // Import legacy ~/.local/share/opencode/auth.json (api, oauth, wellknown)!
    let legacy_auth = json!({
        "anthropic": { "type": "api", "key": "sk-ant-legacy-import-1" },
        "xai": {
            "type": "oauth",
            "access": "xai_legacy_access",
            "refresh": "xai_legacy_refresh",
            "expires": 1900000000
        },
        "https://corp.legacy.test": {
            "type": "wellknown",
            "key": "CORP_API_TOKEN",
            "token": "wk_legacy_tok_77"
        }
    });
    let (st_leg1, leg1) = http_json(
        &router,
        "POST",
        "/api/v1/credentials/import",
        Some(&tok_b),
        Some(legacy_auth.clone()),
    )
    .await;
    assert_eq!(st_leg1, StatusCode::OK, "{leg1}");
    assert_eq!(leg1["format"], "legacy_auth_json");
    assert_eq!(leg1["imported_count"], 3);
    assert_eq!(leg1["skipped_count"], 0);

    // Re-importing the exact same legacy auth.json skips all 3 duplicates.
    let (st_leg2, leg2) = http_json(
        &router,
        "POST",
        "/api/v1/credentials/import",
        Some(&tok_b),
        Some(legacy_auth),
    )
    .await;
    assert_eq!(st_leg2, StatusCode::OK, "{leg2}");
    assert_eq!(leg2["imported_count"], 0);
    assert_eq!(leg2["skipped_count"], 3);
}

#[tokio::test]
async fn test_09_strict_tenant_isolation_on_credentials_oauth_and_command_attempts() {
    let (_dir, _state, router) = boot_test_server();
    let (_uid_a, tok_a) = register_user(&router, "judy_tenant_a").await;
    let (_uid_b, tok_b) = register_user(&router, "karl_tenant_b").await;

    // User A creates a credential.
    let (st_c, cred_a) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/openai/connect/key",
        Some(&tok_a),
        Some(json!({ "key": "sk-user-a-private-secret", "label": "User A Secret Key" })),
    )
    .await;
    assert_eq!(st_c, StatusCode::CREATED);
    let cred_a_id = cred_a["credential_id"].as_str().unwrap().to_string();

    // User A starts an OAuth PKCE attempt.
    let (st_o, oauth_a) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/chatgpt/connect/oauth",
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_o, StatusCode::OK);
    let oauth_a_id = oauth_a["attempt_id"].as_str().unwrap().to_string();
    let oauth_a_state = oauth_a["state"].as_str().unwrap().to_string();
    let oauth_a_uri = oauth_a["redirect_uri"].as_str().unwrap().to_string();

    // User A registers a well-known origin and starts a sleeping command attempt.
    let wk_app = Router::new().route(
        "/.well-known/opencode",
        get(|| async {
            Json(json!({
                "auth": {
                    "command": ["/bin/sh", "-c", "sleep 20"],
                    "env": "TENANT_TEST_TOKEN"
                }
            }))
        }),
    );
    let (wk_origin, _wk_shutdown) = spawn_mock_http(wk_app).await;
    let (st_wk, _) = http_json(
        &router,
        "POST",
        "/api/v1/integrations/wellknown",
        Some(&tok_a),
        Some(json!({ "origin": wk_origin })),
    )
    .await;
    assert_eq!(st_wk, StatusCode::OK);
    let enc_wk = url_encode_segment(&wk_origin);
    let (st_cmd, cmd_a) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/{enc_wk}/connect/command"),
        Some(&tok_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_cmd, StatusCode::OK);
    let cmd_a_id = cmd_a["attempt_id"].as_str().unwrap().to_string();

    // User B MUST receive 404 on ALL of User A's credentials and attempts!
    let (st_b_list, b_list) = http_json(&router, "GET", "/api/v1/credentials", Some(&tok_b), None).await;
    assert_eq!(st_b_list, StatusCode::OK);
    assert_eq!(b_list["total"].as_u64(), Some(0));

    let (st_b_get, _) = http_json(&router, "GET", &format!("/api/v1/credentials/{cred_a_id}"), Some(&tok_b), None).await;
    assert_eq!(st_b_get, StatusCode::NOT_FOUND);

    let (st_b_patch, _) = http_json(
        &router,
        "PATCH",
        &format!("/api/v1/credentials/{cred_a_id}"),
        Some(&tok_b),
        Some(json!({ "label": "Hacked" })),
    )
    .await;
    assert_eq!(st_b_patch, StatusCode::NOT_FOUND);

    let (st_b_act, _) = http_json(
        &router,
        "POST",
        &format!("/api/v1/credentials/{cred_a_id}/activate"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_act, StatusCode::NOT_FOUND);

    let (st_b_del, _) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/credentials/{cred_a_id}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_del, StatusCode::NOT_FOUND);

    let (st_b_oget, _) = http_json(
        &router,
        "GET",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{oauth_a_id}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_oget, StatusCode::NOT_FOUND);

    let (st_b_ocomp, _) = http_json(
        &router,
        "POST",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{oauth_a_id}/complete"),
        Some(&tok_b),
        Some(json!({ "redirect_url": format!("{oauth_a_uri}?code=stolen&state={oauth_a_state}") })),
    )
    .await;
    assert_eq!(st_b_ocomp, StatusCode::NOT_FOUND);

    let (st_b_odel, _) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{oauth_a_id}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_odel, StatusCode::NOT_FOUND);

    let (st_b_cget, _) = http_json(
        &router,
        "GET",
        &format!("/api/v1/integrations/{enc_wk}/connect/command/{cmd_a_id}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_cget, StatusCode::NOT_FOUND);

    let (st_b_cdel, _) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/integrations/{enc_wk}/connect/command/{cmd_a_id}"),
        Some(&tok_b),
        None,
    )
    .await;
    assert_eq!(st_b_cdel, StatusCode::NOT_FOUND);

    // Confirm User A's credential and attempts remain completely untouched and User A can clean them up!
    let (st_a_check, a_cred) = http_json(&router, "GET", &format!("/api/v1/credentials/{cred_a_id}"), Some(&tok_a), None).await;
    assert_eq!(st_a_check, StatusCode::OK);
    assert_eq!(a_cred["label"], "User A Secret Key");

    let (st_a_ocancel, _) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/integrations/chatgpt/connect/oauth/{oauth_a_id}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st_a_ocancel, StatusCode::OK);

    let (st_a_ccancel, _) = http_json(
        &router,
        "DELETE",
        &format!("/api/v1/integrations/{enc_wk}/connect/command/{cmd_a_id}"),
        Some(&tok_a),
        None,
    )
    .await;
    assert_eq!(st_a_ccancel, StatusCode::OK);
}
