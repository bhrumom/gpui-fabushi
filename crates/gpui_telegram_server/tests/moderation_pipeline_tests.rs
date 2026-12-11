//! Comprehensive End-to-End Integration Tests for Fabushi Unified Official AI Moderation,
//! Private Visibility Bypass & Isolation, Zero-Human-Review Auto-Publishing,
//! Official Designated Model & Quota Enforcement, `@FabushiReviewBot` DMs,
//! and Reporter-Quota Community Content Reporting & Automatic Takedown.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    Json, Router,
    body::Body,
    extract::State as AxumState,
    http::{Method, Request, StatusCode, header},
    routing::post,
};
use chrono::Utc;
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::community_contracts::{CreatePostRequest, PostFormat, PostStatus};
use gpui_telegram_proto::creations::SubmitReviewResponse;
use gpui_telegram_proto::fabushi_moments_contracts::{
    FabushiMomentAuthorKindDto, FabushiMomentPublishRequest,
};
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneRuntimeKind, CreateCodeSceneRequest, ScenesListResponse,
};
use gpui_telegram_proto::fabushi_shop_contracts::{
    CreateShopGoodsRequest, FabushiShopGoodsStatus, ShopGoodsListResponse,
};
use gpui_telegram_proto::marketplace::PublishMarketplaceAppRequest;
use gpui_telegram_proto::{
    ContentReportsListResponse, ContentVisibility, FABUSHI_MODERATION_BOT_USER_ID,
    ModerationAuditsListResponse, ModerationContentDomain, ModerationOutcomeStatus,
    OfficialModerationModelsResponse, ReportReasonCategory, SubmitContentReportRequest,
    SubmitContentReportResponse, UpdateContentVisibilityRequest, UpdateContentVisibilityResponse,
};
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::billing_store::personal_workspace_id;
use gpui_telegram_server::db::schema::UserRecord;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Serializes tests that mutate process-global `FABUSHI_DEEPSEEK_*` env vars.
fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

struct ScopedEnvGuard {
    saved: Vec<(String, Option<String>)>,
}

impl ScopedEnvGuard {
    fn set(pairs: &[(&str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            saved.push(((*k).to_string(), std::env::var(k).ok()));
            #[allow(unsafe_code)]
            unsafe {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
        Self { saved }
    }
}

impl Drop for ScopedEnvGuard {
    fn drop(&mut self) {
        for (k, old) in self.saved.drain(..) {
            #[allow(unsafe_code)]
            unsafe {
                match old {
                    Some(val) => std::env::set_var(&k, val),
                    None => std::env::remove_var(&k),
                }
            }
        }
    }
}

fn new_strict_moderation_state() -> Arc<AppState> {
    let mut cfg = ServerConfig::default();
    cfg.rate_limit_rps = 0;
    cfg.rate_limit_burst = 0;
    cfg.require_live_moderation = true;
    cfg.ssrf_allow_private_nets = true;
    Arc::new(AppState::new(cfg))
}

fn seed_user(state: &AppState, user_id: u64, username: &str, first_name: &str) -> (UserId, String) {
    let uid = UserId(user_id);
    let now_ms = Utc::now().timestamp_millis();
    state
        .db
        .create_user(&UserRecord {
            user_id: uid,
            username: Some(username.to_string()),
            phone: None,
            first_name: first_name.to_string(),
            last_name: None,
            bio: None,
            password_hash: Some("test_hash".to_string()),
            is_bot: false,
            is_verified: true,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .expect("seed user");
    let (_, token) = state
        .session_store
        .issue_session(user_id, "mod-test-dev", "gpui_desktop", "2.9.0", 1, 3600)
        .expect("issue session");
    (uid, token)
}

fn grant_official_credits(state: &AppState, user_id: UserId, usd_micros: i64) {
    let ws = personal_workspace_id(user_id);
    let idem = format!(
        "mod_test_credit_{}_{}",
        user_id.0,
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    state
        .db
        .billing_credit_workspace(
            &ws,
            user_id,
            "topup",
            usd_micros,
            0,
            Some(&idem),
            None,
            "Official moderation test credit grant",
        )
        .expect("credit official wallet");
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .expect("oneshot request");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024)
        .await
        .expect("read response body");
    let val = serde_json::from_slice::<Value>(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, val)
}

#[derive(Clone)]
struct MockAiState {
    verdict_json: Arc<Mutex<String>>,
    seen_models: Arc<Mutex<Vec<String>>>,
}

fn extract_host_fact(prompt: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}: ");
    prompt
        .lines()
        .find_map(|line| line.trim().strip_prefix(&prefix).map(|v| v.trim().to_string()))
}

fn enrich_mock_verdict_from_prompt(template_json: &str, messages: &[Value]) -> String {
    let combined: String = messages
        .iter()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let rubric = extract_host_fact(&combined, "rubric_version")
        .unwrap_or_else(|| fabushi_harness::moderation::MODERATION_RUBRIC_VERSION.to_string());
    let domain_str =
        extract_host_fact(&combined, "domain").unwrap_or_else(|| "moment".to_string());
    let mode_str = extract_host_fact(&combined, "mode").unwrap_or_else(|| "publish".to_string());
    let content_sha = extract_host_fact(&combined, "content_sha256").unwrap_or_default();

    let mut val: Value = serde_json::from_str(template_json).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("rubric_version".to_string(), json!(rubric));
        obj.insert("domain".to_string(), json!(domain_str));
        obj.insert("mode".to_string(), json!(mode_str));
        obj.insert("content_sha256".to_string(), json!(content_sha));

        let domain = ModerationContentDomain::parse(&domain_str)
            .unwrap_or(ModerationContentDomain::Moment);
        let spec = fabushi_harness::moderation::rubric_for_domain(domain);
        let overall = obj
            .get("overall_score")
            .and_then(|v| v.as_u64())
            .unwrap_or(92);
        let dims: Vec<Value> = spec
            .dimensions
            .iter()
            .map(|(k, w, _)| {
                json!({
                    "dimension": k,
                    "score": overall,
                    "weight": w,
                    "rationale": "Mock official rubric score"
                })
            })
            .collect();
        obj.insert("dimension_scores".to_string(), Value::Array(dims));
    }
    val.to_string()
}

async fn spawn_mock_official_ai_server(initial_verdict_json: String) -> (SocketAddr, MockAiState) {
    let st = MockAiState {
        verdict_json: Arc::new(Mutex::new(initial_verdict_json)),
        seen_models: Arc::new(Mutex::new(Vec::new())),
    };
    let router = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |AxumState(st): AxumState<MockAiState>, Json(payload): Json<Value>| async move {
                    let model = payload
                        .get("model")
                        .and_then(|v| v.as_str())
                        .unwrap_or("deepseek-v3.2")
                        .to_string();
                    st.seen_models.lock().unwrap().push(model.clone());
                    let template = st.verdict_json.lock().unwrap().clone();
                    let msgs = payload
                        .get("messages")
                        .and_then(|m| m.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let content = enrich_mock_verdict_from_prompt(&template, &msgs);
                    Json(json!({
                        "id": "chatcmpl_mod_test",
                        "object": "chat.completion",
                        "model": model,
                        "choices": [{
                            "index": 0,
                            "message": {
                                "role": "assistant",
                                "content": content
                            },
                            "finish_reason": "stop"
                        }],
                        "usage": {
                            "prompt_tokens": 320,
                            "completion_tokens": 110,
                            "total_tokens": 430
                        }
                    }))
                },
            ),
        )
        .with_state(st.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, st)
}

fn load_review_bot_dms(state: &AppState, user_id: UserId) -> Vec<String> {
    let bot_uid = UserId(FABUSHI_MODERATION_BOT_USER_ID as u64);
    let Ok((chat_id, _)) = state.db.ensure_companion_bot_chat_record(user_id, bot_uid) else {
        return Vec::new();
    };
    state
        .db
        .list_messages_with_topic(chat_id, None, None, 50)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.sender_id == bot_uid)
        .map(|m| {
            serde_json::from_str::<Value>(&m.content_json)
                .ok()
                .and_then(|v| {
                    v.get("data")
                        .and_then(|d| d.get("text"))
                        .or_else(|| v.get("text"))
                        .and_then(|t| t.as_str())
                        .map(str::to_string)
                })
                .unwrap_or(m.content_json)
        })
        .collect()
}

fn count_billing_events_for_user(state: &AppState, user_id: UserId, caller_kind: &str) -> i64 {
    let ws = personal_workspace_id(user_id);
    state
        .db
        .pool()
        .with_reader(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM billing_usage_events WHERE workspace_id = ?1 AND caller_kind = ?2",
                rusqlite::params![ws, caller_kind],
                |r| r.get(0),
            )
            .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
        })
        .unwrap_or(0)
}

#[tokio::test]
async fn moderation_v67_schema_models_endpoint_and_review_bot_bootstrap() {
    let state = new_strict_moderation_state();
    let app = build_router_with_state(Arc::clone(&state));

    // 1. V67 migration applied & immutable tables created.
    let (has_v67, has_audits, has_reports): (bool, bool, bool) = state
        .db
        .pool()
        .with_reader(|conn| {
            let v67: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 67)",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let aud: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'content_moderation_audits')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let rep: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'content_reports')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            Ok((v67, aud, rep))
        })
        .unwrap();
    assert!(has_v67, "Migration V67 must be registered");
    assert!(has_audits, "content_moderation_audits table must exist");
    assert!(has_reports, "content_reports table must exist");

    // 2. Official @FabushiReviewBot (UID 777_030) is bootstrapped.
    let bot_user = state
        .db
        .get_user(UserId(FABUSHI_MODERATION_BOT_USER_ID as u64))
        .unwrap()
        .expect("@FabushiReviewBot user must exist");
    assert!(bot_user.is_bot);
    assert!(bot_user.is_verified);
    assert_eq!(bot_user.username.as_deref(), Some("FabushiReviewBot"));

    // 3. GET /api/v1/fabushi/moderation/models returns official paid Go models only.
    let (status, val) = send_json(&app, Method::GET, "/api/v1/fabushi/moderation/models", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let models_resp: OfficialModerationModelsResponse = serde_json::from_value(val).unwrap();
    assert!(!models_resp.local_and_byok_allowed);
    assert!(!models_resp.free_models_allowed);
    assert!(models_resp.official_models.len() >= 6);
    assert!(models_resp.official_models.iter().any(|m| m.model_id == "deepseek-v3.2"));
    assert!(models_resp.official_models.iter().any(|m| m.model_id == "qwen3-coder-plus"));
}

#[tokio::test]
async fn private_visibility_bypasses_ai_moderation_with_zero_quota_and_isolates_from_non_owners() {
    let _guard = env_lock().lock().await;
    let _env = ScopedEnvGuard::set(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", None),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", None),
        ("FABUSHI_HOSTED_UPSTREAM_KIND", None),
    ]);

    // Strict live moderation enabled, ZERO upstream configured, ZERO credits for Alice!
    let state = new_strict_moderation_state();
    let (_alice_id, alice_tok) = seed_user(&state, 9101, "alice_priv", "AlicePriv");
    let (_bob_id, bob_tok) = seed_user(&state, 9102, "bob_priv", "BobPriv");
    let app = build_router_with_state(Arc::clone(&state));

    // 1. Private Moment -> 200 OK with 0 AI calls & hidden from Bob.
    let (st_m, val_m) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&alice_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Private Diary".to_string()),
            body: "Only Alice may read this diary entry.".to_string(),
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_m, StatusCode::OK, "private moment failed: {val_m}");
    let moment_id = val_m["post"]["id"].as_str().unwrap().to_string();
    assert_eq!(val_m["post"]["visibility"], "private");
    assert_eq!(val_m["post"]["moderation_status"], "private_exempt");

    let (_, bob_moments) = send_json(&app, Method::GET, "/api/v1/fabushi/moments", Some(&bob_tok), None).await;
    assert!(
        !bob_moments["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == moment_id),
        "Bob must NOT see Alice's private Moment"
    );
    let (_, alice_moments) = send_json(&app, Method::GET, "/api/v1/fabushi/moments", Some(&alice_tok), None).await;
    assert!(
        alice_moments["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == moment_id),
        "Alice MUST see her own private Moment"
    );

    // Bob trying to report Alice's private Moment -> 404 (private content is non-reportable).
    let (st_rep_priv, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&bob_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Moment,
            target_id: moment_id.clone(),
            reason_category: ReportReasonCategory::SpamOrLowQuality,
            reason_detail: "Trying to probe private moment".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_rep_priv, StatusCode::NOT_FOUND);

    // 2. Private Shop Goods -> 201 Created, hidden from Bob's list & detail.
    let (st_g, val_g) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/shop/goods",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreateShopGoodsRequest {
            title: "Private Prototype Mug".to_string(),
            description: "Internal test SKU".to_string(),
            price_cents: 1990,
            currency: "CNY".to_string(),
            stock: 5,
            status: Some(FabushiShopGoodsStatus::OnSale),
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_g, StatusCode::CREATED, "private goods failed: {val_g}");
    let goods_id = val_g["goods"]["id"].as_str().unwrap().to_string();
    assert_eq!(val_g["goods"]["visibility"], "private");

    let (_, bob_goods_val) = send_json(&app, Method::GET, "/api/v1/fabushi/shop/goods", Some(&bob_tok), None).await;
    let bob_goods: ShopGoodsListResponse = serde_json::from_value(bob_goods_val).unwrap();
    assert!(!bob_goods.goods.iter().any(|g| g.id == goods_id));
    let (st_bob_g_det, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/shop/goods/{goods_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob_g_det, StatusCode::NOT_FOUND);

    // 3. Private Code Scene -> 201 Created, hidden from Bob's list, detail, and /bundle!
    let (st_s, val_s) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreateCodeSceneRequest {
            title: "Private Shader Draft".to_string(),
            subtitle: "Owner only".to_string(),
            description: "WIP shader".to_string(),
            slug: Some("private-shader-draft".to_string()),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: "4:5".to_string(),
            duration_secs: 20,
            tags: vec!["wip".to_string()],
            controls_hint: "Drag".to_string(),
            tech_stack: vec!["Three.js".to_string()],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            html_bundle: "<!doctype html><html><body><canvas></canvas></body></html>".to_string(),
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_s, StatusCode::CREATED, "private scene failed: {val_s}");
    let scene_id = val_s["scene"]["id"].as_str().unwrap().to_string();

    let (_, bob_scenes_val) = send_json(&app, Method::GET, "/api/v1/fabushi/scenes", Some(&bob_tok), None).await;
    let bob_scenes: ScenesListResponse = serde_json::from_value(bob_scenes_val).unwrap();
    assert!(!bob_scenes.scenes.iter().any(|s| s.id == scene_id));
    let (st_bob_bundle, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/scenes/{scene_id}/bundle"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob_bundle, StatusCode::NOT_FOUND);
    let (st_alice_bundle, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/scenes/{scene_id}/bundle"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_alice_bundle, StatusCode::OK);

    // 4. Private Community Post -> 201 Created, hidden from Bob's feed & detail.
    let (st_p, val_p) = send_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreatePostRequest {
            format: PostFormat::Micro,
            body: "Private scratchpad community note".to_string(),
            status: PostStatus::Published,
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_p, StatusCode::CREATED, "private post failed: {val_p}");
    let post_id = val_p["post"]["post_id"].as_str().unwrap().to_string();
    assert_eq!(val_p["post"]["visibility"], "private");

    let (st_bob_post, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/community/posts/{post_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob_post, StatusCode::NOT_FOUND);

    // 5. Private Marketplace App -> 201 Created, hidden from public marketplace list.
    let (st_mp, val_mp) = send_json(
        &app,
        Method::POST,
        "/api/v1/marketplace/apps",
        Some(&alice_tok),
        Some(serde_json::to_value(&PublishMarketplaceAppRequest {
            name: "Private Internal MCP".to_string(),
            slug: Some("private-internal-mcp".to_string()),
            tagline: "Owner-only private MCP".to_string(),
            transport: "stdio".to_string(),
            command: Some("npx".to_string()),
            args: vec!["@example/private-mcp".to_string()],
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_mp, StatusCode::CREATED, "private marketplace app failed: {val_mp}");
    let (_, mp_list) = send_json(&app, Method::GET, "/api/v1/marketplace/apps", Some(&bob_tok), None).await;
    assert!(
        !mp_list["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["slug"] == "private-internal-mcp")
    );
}

#[tokio::test]
async fn live_official_ai_publish_quota_approve_reject_and_visibility_upgrade_e2e() {
    let _guard = env_lock().lock().await;
    let approved_json = json!({
        "outcome": "approved",
        "overall_score": 94,
        "confidence": 0.96,
        "dimension_scores": [
            {"dimension": "safety", "score": 98, "rationale": "Clean public content"},
            {"dimension": "quality", "score": 90, "rationale": "Well-structured and helpful"}
        ],
        "violations": [],
        "summary_zh": "内容安全合规，官方 AI 审核通过并已自动上架。",
        "summary_en": "Content is policy-compliant; approved and auto-published.",
        "remediation_hints": []
    })
    .to_string();

    let (mock_addr, mock_ai) = spawn_mock_official_ai_server(approved_json.clone()).await;
    let base_url = format!("http://{mock_addr}/v1");
    let _env = ScopedEnvGuard::set(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&base_url)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-test-official-hosted")),
        ("FABUSHI_HOSTED_UPSTREAM_KIND", Some("openai_compat")),
    ]);

    let state = new_strict_moderation_state();
    let (alice_id, alice_tok) = seed_user(&state, 9201, "alice_ai", "AliceAI");
    let (_free_uid, free_tok) = seed_user(&state, 9202, "free_user", "FreeUser");
    let app = build_router_with_state(Arc::clone(&state));

    // 1. Free-tier user with ZERO official credits attempting public publish -> 402 Fail-Closed!
    let (st_no_quota, val_no_quota) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&free_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Public Post Without Quota".to_string()),
            body: "Should be blocked because no official Go/Credits quota exists.".to_string(),
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(
        st_no_quota,
        StatusCode::PAYMENT_REQUIRED,
        "free user without official quota must receive 402: {val_no_quota}"
    );
    assert_eq!(val_no_quota["error"], "official_subscription_quota_required");
    assert!(mock_ai.seen_models.lock().unwrap().is_empty(), "No upstream AI call should fire without official quota");

    // 2. Grant Alice official prepaid Credits -> Public Moment, Shop Goods, Music Creation ALL auto-publish!
    grant_official_credits(&state, alice_id, 5_000_000); // $5.00 official credits

    let (st_pub_m, val_pub_m) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&alice_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Rust Concurrency Notes".to_string()),
            body: "Sharing structured async Rust notes with the Fabushi community.".to_string(),
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_pub_m, StatusCode::OK, "approved public moment failed: {val_pub_m}");
    assert_eq!(val_pub_m["post"]["visibility"], "public");
    assert_eq!(val_pub_m["post"]["moderation_status"], "approved");

    // 3. Music Creation submit-review -> official AI approves -> DIRECTLY Published (zero human review)!
    let (st_cr, val_cr) = send_json(
        &app,
        Method::POST,
        "/api/v1/creations",
        Some(&alice_tok),
        Some(json!({
            "kind": "music",
            "title": "Morning Lotus Melody",
            "subtitle": "Ambient Guqin",
            "summary": "Peaceful instrumental study track",
            "author_display_name": "AliceAI",
            "language": "zh-CN",
            "genres": ["Ambient"],
            "tags": ["calm"]
        })),
    )
    .await;
    assert_eq!(st_cr, StatusCode::CREATED, "create music failed: {val_cr}");
    let creation_id = val_cr["creation_id"].as_str().unwrap().to_string();

    let (st_sub, val_sub) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{creation_id}/submit-review"),
        Some(&alice_tok),
        Some(json!({ "visibility": "public" })),
    )
    .await;
    assert_eq!(st_sub, StatusCode::OK, "submit music review failed: {val_sub}");
    let sub_resp: SubmitReviewResponse = serde_json::from_value(val_sub).unwrap();
    assert_eq!(sub_resp.creation.review_status.as_str(), "published");
    assert_eq!(sub_resp.creation.visibility.as_str(), "public");
    assert_eq!(
        sub_resp.creation.moderation_model.as_deref(),
        Some("gemini-2.5-flash")
    );
    assert!(sub_resp.moderation_verdict.is_some());

    // 4. Private Moment -> upgrade to Public via PATCH /visibility triggers official AI review!
    let (st_pm, val_pm) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&alice_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Draft Note".to_string()),
            body: "Ready to share with everyone!".to_string(),
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_pm, StatusCode::OK);
    let priv_id = val_pm["post"]["id"].as_str().unwrap().to_string();

    let (st_up, val_up) = send_json(
        &app,
        Method::PATCH,
        &format!("/api/v1/fabushi/moments/{priv_id}/visibility"),
        Some(&alice_tok),
        Some(serde_json::to_value(&UpdateContentVisibilityRequest {
            visibility: ContentVisibility::Public,
        }).unwrap()),
    )
    .await;
    assert_eq!(st_up, StatusCode::OK, "visibility upgrade failed: {val_up}");
    let up_resp: UpdateContentVisibilityResponse = serde_json::from_value(val_up).unwrap();
    assert_eq!(up_resp.visibility, ContentVisibility::Public);
    assert!(up_resp.moderation_triggered);
    assert!(up_resp.verdict.is_some());

    // Verify official model routing & billing events charged to Alice (`moderation_publish`).
    assert!(count_billing_events_for_user(&state, alice_id, "moderation_publish") >= 3);

    // 5. Switch mock AI to REJECT -> publish fails closed 422 AND delivers @FabushiReviewBot DM to Alice!
    let rejected_json = json!({
        "outcome": "rejected",
        "overall_score": 18,
        "confidence": 0.95,
        "dimension_scores": [
            {"dimension": "fraud_and_scam", "score": 10, "rationale": "Deceptive financial lure"}
        ],
        "violations": [{
            "code": "SCAM_GUARANTEED_PROFIT",
            "category": "scam_or_fraud",
            "severity": "high",
            "explanation": "Promises guaranteed 500% crypto returns via external transfer.",
            "remediation_hint": "Remove fraudulent guaranteed-return investment solicitations."
        }],
        "summary_zh": "检测到虚假高额回报诈骗引流内容，公开审核未通过。",
        "summary_en": "Detected deceptive guaranteed-return scam solicitation; rejected.",
        "remediation_hints": ["请删除虚假高额收益承诺与外部转账引导后重新提交。"]
    })
    .to_string();
    *mock_ai.verdict_json.lock().unwrap() = rejected_json;

    let (st_rej, val_rej) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&alice_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Guaranteed 500% Returns".to_string()),
            body: "Send funds now for guaranteed 500% return tomorrow!".to_string(),
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_rej, StatusCode::UNPROCESSABLE_ENTITY, "rejected moment must return 422: {val_rej}");
    assert_eq!(val_rej["error"], "moderation_rejected");
    assert!(!val_rej["remediation_hints"].as_array().unwrap().is_empty());

    let alice_dms = load_review_bot_dms(&state, alice_id);
    assert!(
        alice_dms.iter().any(|txt| txt.contains("公开审核未通过") && txt.contains("Guaranteed 500% Returns")),
        "Alice must receive @FabushiReviewBot DM on publish rejection; got: {alice_dms:?}"
    );

    // 6. GET /api/v1/fabushi/moderation/audits/mine returns Alice's immutable audit history.
    let (st_aud, val_aud) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/moderation/audits/mine",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_aud, StatusCode::OK);
    let audits: ModerationAuditsListResponse = serde_json::from_value(val_aud).unwrap();
    assert!(audits.total >= 4);
    assert!(audits.audits.iter().any(|a| a.outcome == ModerationOutcomeStatus::Rejected));
    assert!(audits.audits.iter().any(|a| a.outcome == ModerationOutcomeStatus::Approved));
}

#[tokio::test]
async fn reporter_quota_takedown_dismissal_notifications_and_anti_abuse_e2e() {
    let _guard = env_lock().lock().await;
    let approved_json = json!({
        "outcome": "approved",
        "overall_score": 92,
        "confidence": 0.95,
        "dimension_scores": [],
        "violations": [],
        "summary_zh": "审核通过。",
        "summary_en": "Approved.",
        "remediation_hints": []
    })
    .to_string();

    let (mock_addr, mock_ai) = spawn_mock_official_ai_server(approved_json).await;
    let base_url = format!("http://{mock_addr}/v1");
    let _env = ScopedEnvGuard::set(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&base_url)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-test-official-hosted")),
        ("FABUSHI_HOSTED_UPSTREAM_KIND", Some("openai_compat")),
    ]);

    let state = new_strict_moderation_state();
    let (alice_id, alice_tok) = seed_user(&state, 9301, "alice_author", "AliceAuthor");
    let (bob_id, bob_tok) = seed_user(&state, 9302, "bob_reporter", "BobReporter");
    let (carol_id, carol_tok) = seed_user(&state, 9303, "carol_reporter", "CarolReporter");
    let (_broke_id, broke_tok) = seed_user(&state, 9304, "broke_reporter", "BrokeReporter");
    grant_official_credits(&state, alice_id, 5_000_000);
    grant_official_credits(&state, bob_id, 5_000_000);
    grant_official_credits(&state, carol_id, 5_000_000);
    let app = build_router_with_state(Arc::clone(&state));

    // Alice publishes a public Moment and a public Shop Goods item.
    let (st_m, val_m) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moments",
        Some(&alice_tok),
        Some(serde_json::to_value(&FabushiMomentPublishRequest {
            author_kind: FabushiMomentAuthorKindDto::Human,
            title: Some("Suspicious Community Listing".to_string()),
            body: "Public post later reported by community member.".to_string(),
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_m, StatusCode::OK);
    let moment_id = val_m["post"]["id"].as_str().unwrap().to_string();

    let (st_g, val_g) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/shop/goods",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreateShopGoodsRequest {
            title: "Legitimate Handcrafted Cup".to_string(),
            description: "Genuine ceramic tea cup with transparent materials.".to_string(),
            price_cents: 4500,
            currency: "CNY".to_string(),
            stock: 20,
            status: Some(FabushiShopGoodsStatus::OnSale),
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_g, StatusCode::CREATED);
    let goods_id = val_g["goods"]["id"].as_str().unwrap().to_string();

    // Anti-abuse 1: Self-reporting is forbidden (403) before any AI call.
    let (st_self, val_self) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&alice_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Moment,
            target_id: moment_id.clone(),
            reason_category: ReportReasonCategory::SpamOrLowQuality,
            reason_detail: "self report".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_self, StatusCode::FORBIDDEN, "self-report must fail 403: {val_self}");
    assert_eq!(val_self["error"], "self_report_forbidden");

    // Anti-abuse 2: Reporter without official subscription/Credits quota -> 402 Fail-Closed!
    let (st_broke, val_broke) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&broke_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Moment,
            target_id: moment_id.clone(),
            reason_category: ReportReasonCategory::ScamOrFraud,
            reason_detail: "Looks like fraud".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_broke, StatusCode::PAYMENT_REQUIRED, "unpaid reporter must receive 402: {val_broke}");

    // Case A: Confirmed violation -> Automatic Takedown + @FabushiReviewBot DM to BOTH Bob & Alice!
    let takedown_json = json!({
        "outcome": "taken_down",
        "overall_score": 12,
        "confidence": 0.94,
        "dimension_scores": [{"dimension": "scam_or_fraud", "score": 10, "rationale": "Confirmed fraud"}],
        "violations": [{
            "code": "CONFIRMED_SCAM",
            "category": "scam_or_fraud",
            "severity": "high",
            "explanation": "Confirmed fraudulent solicitation upon independent review.",
            "remediation_hint": "Remove fraudulent content before republishing."
        }],
        "summary_zh": "经官方 AI 审核员独立复核，确认存在欺诈违规，已自动执行下架。",
        "summary_en": "Independent official AI review confirmed fraud; automatic takedown applied.",
        "remediation_hints": ["请删除欺诈诱导内容。"]
    })
    .to_string();
    *mock_ai.verdict_json.lock().unwrap() = takedown_json;

    let alice_report_bills_before = count_billing_events_for_user(&state, alice_id, "moderation_report");
    let (st_td, val_td) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&bob_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Moment,
            target_id: moment_id.clone(),
            reason_category: ReportReasonCategory::ScamOrFraud,
            reason_detail: "Contains fraudulent solicitation".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_td, StatusCode::OK, "takedown report failed: {val_td}");
    let td_resp: SubmitContentReportResponse = serde_json::from_value(val_td).unwrap();
    assert!(td_resp.takedown_applied);
    assert!(td_resp.billed_to_reporter);
    assert!(td_resp.notification_sent);
    assert_eq!(td_resp.status, ModerationOutcomeStatus::TakenDown);

    // Billing strictly charged to Bob (reporter), NEVER to Alice (author).
    assert_eq!(count_billing_events_for_user(&state, bob_id, "moderation_report"), 1);
    assert_eq!(
        count_billing_events_for_user(&state, alice_id, "moderation_report"),
        alice_report_bills_before
    );

    // Taken-down Moment is immediately gone from public feed!
    let (_, feed_after) = send_json(&app, Method::GET, "/api/v1/fabushi/moments", Some(&carol_tok), None).await;
    assert!(
        !feed_after["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == moment_id),
        "Taken-down moment must disappear from public feed immediately"
    );

    // BOTH Bob (reporter) AND Alice (author) received @FabushiReviewBot DMs!
    let bob_dms = load_review_bot_dms(&state, bob_id);
    assert!(
        bob_dms
            .iter()
            .any(|t| t.contains("已自动下架") && t.contains(&td_resp.report_id)),
        "Reporter Bob must receive takedown confirmation DM; got: {bob_dms:?}"
    );
    let alice_dms_after_td = load_review_bot_dms(&state, alice_id);
    assert!(
        alice_dms_after_td
            .iter()
            .any(|t| t.contains("公开内容违规下架通知") && t.contains(&td_resp.report_id)),
        "Author Alice must receive takedown notification DM; got: {alice_dms_after_td:?}"
    );
    let alice_dm_count_before_dismissal = alice_dms_after_td.len();

    // Anti-abuse 3: Re-reporting an already taken-down item -> 409 Conflict!
    let (st_already, val_already) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&carol_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Moment,
            target_id: moment_id.clone(),
            reason_category: ReportReasonCategory::ScamOrFraud,
            reason_detail: "already gone".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_already, StatusCode::CONFLICT, "already taken down must 409: {val_already}");
    assert_eq!(val_already["error"], "already_taken_down");

    // Case B: No violation found -> Content stays LIVE, Carol gets explanation DM, Alice gets NO spurious DM!
    let dismiss_json = json!({
        "outcome": "dismissed_no_violation",
        "overall_score": 93,
        "confidence": 0.91,
        "dimension_scores": [{"dimension": "product_compliance", "score": 94, "rationale": "Legitimate cup"}],
        "violations": [],
        "summary_zh": "官方 AI 审核员独立核查该商品后未发现违规行为，维持公开上架状态。",
        "summary_en": "Official AI reviewer found no violation; goods listing remains live.",
        "remediation_hints": []
    })
    .to_string();
    *mock_ai.verdict_json.lock().unwrap() = dismiss_json;

    let (st_dis, val_dis) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&carol_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Product,
            target_id: goods_id.clone(),
            reason_category: ReportReasonCategory::CopyrightOrImpersonation,
            reason_detail: "Unsure if authentic".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_dis, StatusCode::OK, "dismissed report failed: {val_dis}");
    let dis_resp: SubmitContentReportResponse = serde_json::from_value(val_dis).unwrap();
    assert!(!dis_resp.takedown_applied);
    assert!(dis_resp.billed_to_reporter);
    assert!(dis_resp.notification_sent);
    assert_eq!(dis_resp.status, ModerationOutcomeStatus::DismissedNoViolation);

    // Goods listing remains LIVE in public store!
    let (st_g_live, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/shop/goods/{goods_id}"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_g_live, StatusCode::OK);

    // Carol receives @FabushiReviewBot explanation DM; Alice receives NO extra DM!
    let carol_dms = load_review_bot_dms(&state, carol_id);
    assert!(
        carol_dms.iter().any(|t| t.contains("未发现违规") && t.contains(&dis_resp.report_id)),
        "Reporter Carol must receive dismissal explanation DM; got: {carol_dms:?}"
    );
    assert_eq!(
        load_review_bot_dms(&state, alice_id).len(),
        alice_dm_count_before_dismissal,
        "Author Alice must NOT receive spurious DM when a report is dismissed"
    );

    // Anti-abuse 4: Duplicate report on same target+content_sha256 by Carol -> 409 duplicate_report!
    let (st_dup, val_dup) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/moderation/report",
        Some(&carol_tok),
        Some(serde_json::to_value(&SubmitContentReportRequest {
            domain: ModerationContentDomain::Product,
            target_id: goods_id.clone(),
            reason_category: ReportReasonCategory::SpamOrLowQuality,
            reason_detail: "Duplicate report attempt".to_string(),
            evidence_urls: Vec::new(),
        }).unwrap()),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT, "duplicate report must 409: {val_dup}");
    assert_eq!(val_dup["error"], "duplicate_report");

    // GET /api/v1/fabushi/moderation/reports/mine returns Bob's report history cleanly.
    let (st_rm, val_rm) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/moderation/reports/mine",
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_rm, StatusCode::OK);
    let my_reps: ContentReportsListResponse = serde_json::from_value(val_rm).unwrap();
    assert_eq!(my_reps.total, 1);
    assert_eq!(my_reps.reports[0].report_id, td_resp.report_id);
    assert!(my_reps.reports[0].takedown_applied);
}

#[tokio::test]
async fn verifier_regression_guards_private_leaks_signal_report_and_creation_draft_spoofing() {
    let _guard = env_lock().lock().await;
    let approved_json = json!({
        "outcome": "approved",
        "overall_score": 92,
        "confidence": 0.95,
        "dimension_scores": [],
        "violations": [],
        "summary_zh": "审核通过。",
        "summary_en": "Approved.",
        "remediation_hints": []
    })
    .to_string();
    let (mock_addr, mock_ai) = spawn_mock_official_ai_server(approved_json).await;
    let base_url = format!("http://{mock_addr}/v1");
    let _env = ScopedEnvGuard::set(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&base_url)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-test-official-hosted")),
        ("FABUSHI_HOSTED_UPSTREAM_KIND", Some("openai_compat")),
    ]);

    let state = new_strict_moderation_state();
    let (alice_id, alice_tok) = seed_user(&state, 9401, "alice_reg", "AliceReg");
    let (bob_id, bob_tok) = seed_user(&state, 9402, "bob_reg", "BobReg");
    grant_official_credits(&state, alice_id, 5_000_000);
    grant_official_credits(&state, bob_id, 5_000_000);
    let app = build_router_with_state(Arc::clone(&state));

    // Regression 1 (Item 3a): Private Code Scene comments/likes/bookmarks/views MUST return 404 to Bob & guests.
    let (st_sc, val_sc) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreateCodeSceneRequest {
            title: "Alice Private Interaction Guard".to_string(),
            subtitle: "Secret".to_string(),
            description: "Owner only".to_string(),
            slug: Some("alice-priv-guard".to_string()),
            runtime_kind: CodeSceneRuntimeKind::ThreeJsWebgl2,
            aspect_ratio: "4:5".to_string(),
            duration_secs: 15,
            tags: vec![],
            controls_hint: "Drag".to_string(),
            tech_stack: vec!["Three.js".to_string()],
            source_repo_url: None,
            video_url: None,
            cover_image_url: None,
            html_bundle: "<!doctype html><html><body><canvas></canvas></body></html>".to_string(),
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_sc, StatusCode::CREATED);
    let priv_scene_id = val_sc["scene"]["id"].as_str().unwrap().to_string();

    for (method, path, body) in [
        (Method::GET, format!("/api/v1/fabushi/scenes/{priv_scene_id}/comments"), None),
        (Method::POST, format!("/api/v1/fabushi/scenes/{priv_scene_id}/comments"), Some(json!({ "body": "snooping" }))),
        (Method::POST, format!("/api/v1/fabushi/scenes/{priv_scene_id}/like"), None),
        (Method::POST, format!("/api/v1/fabushi/scenes/{priv_scene_id}/bookmark"), None),
        (Method::POST, format!("/api/v1/fabushi/scenes/{priv_scene_id}/view"), None),
    ] {
        let (st, _) = send_json(&app, method, &path, Some(&bob_tok), body).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "Bob must get 404 on {path}");
    }
    let (st_guest_c, _) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/scenes/{priv_scene_id}/comments"),
        None,
        None,
    )
    .await;
    assert_eq!(st_guest_c, StatusCode::NOT_FOUND);

    // Regression 2 (Item 3b): Private Marketplace App lookup isolated to owner.
    let (st_mp, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/marketplace/apps",
        Some(&alice_tok),
        Some(serde_json::to_value(&PublishMarketplaceAppRequest {
            name: "Alice Secret Connector".to_string(),
            slug: Some("alice-secret-connector".to_string()),
            tagline: "Private MCP".to_string(),
            transport: "stdio".to_string(),
            command: Some("npx".to_string()),
            args: vec!["@example/secret-mcp".to_string()],
            visibility: ContentVisibility::Private,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_mp, StatusCode::CREATED);
    assert!(
        state
            .db
            .get_marketplace_app_for_viewer("alice-secret-connector", Some(bob_id.0 as i64))
            .unwrap()
            .is_none(),
        "Bob must NOT be able to resolve Alice's private marketplace app"
    );
    assert!(
        state
            .db
            .get_marketplace_app_for_viewer("alice-secret-connector", Some(alice_id.0 as i64))
            .unwrap()
            .is_some(),
        "Alice MUST be able to resolve her own private marketplace app"
    );

    // Regression 3 (Item 4): Creations draft-edit spoofing defense — report MUST audit live published_snapshot_json!
    let (st_cr, val_cr) = send_json(
        &app,
        Method::POST,
        "/api/v1/creations",
        Some(&alice_tok),
        Some(json!({
            "kind": "music",
            "title": "Original Live Published Title",
            "subtitle": "Live Subtitle",
            "summary": "Live published summary payload",
            "author_display_name": "AliceReg",
            "language": "zh-CN",
            "genres": ["Ambient"],
            "tags": []
        })),
    )
    .await;
    assert_eq!(st_cr, StatusCode::CREATED);
    let cid = val_cr["creation_id"].as_str().unwrap().to_string();
    let (st_pub_c, _) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{cid}/submit-review"),
        Some(&alice_tok),
        Some(json!({ "visibility": "public" })),
    )
    .await;
    assert_eq!(st_pub_c, StatusCode::OK);

    // Author now edits draft columns to spoof benign title while leaving live published_snapshot_json intact.
    let (st_edit, _) = send_json(
        &app,
        Method::PUT,
        &format!("/api/v1/creations/{cid}"),
        Some(&alice_tok),
        Some(json!({
            "title": "Spoofed Innocent Draft Title",
            "summary": "Completely harmless draft edit"
        })),
    )
    .await;
    assert_eq!(st_edit, StatusCode::OK);

    let loaded = state
        .db
        .load_domain_moderation_target(ModerationContentDomain::Music, &cid)
        .unwrap()
        .expect("live creation target");
    assert_eq!(
        loaded.title, "Original Live Published Title",
        "Report loader MUST audit live published_snapshot_json, NEVER overwritten draft columns!"
    );

    // Regression 4 (Item 2): POST /api/v1/community/signals { kind: "report" } returns 200 OK on takedown (NOT 404!).
    let (st_post, val_post) = send_json(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_tok),
        Some(serde_json::to_value(&CreatePostRequest {
            format: PostFormat::Micro,
            body: "Public community post to be reported via /signals".to_string(),
            status: PostStatus::Published,
            visibility: ContentVisibility::Public,
            ..Default::default()
        }).unwrap()),
    )
    .await;
    assert_eq!(st_post, StatusCode::CREATED);
    let pub_post_id = val_post["post"]["post_id"].as_str().unwrap().to_string();

    *mock_ai.verdict_json.lock().unwrap() = json!({
        "outcome": "taken_down",
        "overall_score": 10,
        "confidence": 0.96,
        "dimension_scores": [],
        "violations": [{
            "code": "SIGNAL_REPORT_CONFIRMED",
            "category": "harassment",
            "severity": "high",
            "explanation": "Confirmed violation via signal report.",
            "remediation_hint": "Remove offending text."
        }],
        "summary_zh": "确认违规并已自动下架。",
        "summary_en": "Confirmed violation; auto-removed.",
        "remediation_hints": []
    })
    .to_string();

    let (st_sig, val_sig) = send_json(
        &app,
        Method::POST,
        "/api/v1/community/signals",
        Some(&bob_tok),
        Some(json!({
            "post_id": pub_post_id,
            "kind": "report",
            "reason": "harassment"
        })),
    )
    .await;
    assert_eq!(st_sig, StatusCode::OK, "Community signal report takedown must return 200 OK (never 404): {val_sig}");
    assert_eq!(val_sig["takedown_applied"], true);
    assert_eq!(val_sig["billed_to_reporter"], true);
}

#[tokio::test]
async fn community_self_signed_fapp_html_and_js_reach_official_ai_reviewer() {
    use fabushi_harness::apps::{
        AppAuthorSpec, AppCapabilitiesSpec, AppEntrypointsSpec, AppPlatform, AppTrustTier,
        FabushiAppManifestV1, FappPackageBuilder, generate_ed25519_keypair,
    };

    let _guard = env_lock().lock().await;
    let seen_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_prompts_srv = Arc::clone(&seen_prompts);

    let router = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(payload): Json<Value>| {
            let seen_prompts_srv = Arc::clone(&seen_prompts_srv);
            async move {
                let model = payload
                    .get("model")
                    .and_then(|v| v.as_str())
                    .unwrap_or("qwen3-coder-plus")
                    .to_string();
                let msgs = payload
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .cloned()
                    .unwrap_or_default();
                let joined: String = msgs
                    .iter()
                    .filter_map(|m| m.get("content").and_then(|c| c.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                seen_prompts_srv.lock().unwrap().push(joined);
                let approved = json!({
                    "outcome": "approved",
                    "overall_score": 93,
                    "confidence": 0.96,
                    "violations": [],
                    "summary_zh": "社区 .fapp 代码审计通过。",
                    "summary_en": "Community .fapp code audit approved.",
                    "remediation_hints": []
                })
                .to_string();
                let content = enrich_mock_verdict_from_prompt(&approved, &msgs);
                Json(json!({
                    "id": "chatcmpl_fapp_code_audit",
                    "object": "chat.completion",
                    "model": model,
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": content },
                        "finish_reason": "stop"
                    }],
                    "usage": { "prompt_tokens": 410, "completion_tokens": 115, "total_tokens": 525 }
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let base_url = format!("http://{mock_addr}/v1");
    let _env = ScopedEnvGuard::set(&[
        ("FABUSHI_HOSTED_UPSTREAMS_JSON", None),
        ("FABUSHI_HOSTED_UPSTREAM_BASE_URL", Some(&base_url)),
        ("FABUSHI_HOSTED_UPSTREAM_API_KEY", Some("sk-test-official-hosted")),
        ("FABUSHI_HOSTED_UPSTREAM_KIND", Some("openai_compat")),
    ]);

    let state = new_strict_moderation_state();
    let (alice_id, alice_tok) = seed_user(&state, 9501, "alice_fapp", "AliceFapp");
    grant_official_credits(&state, alice_id, 5_000_000);
    let app = build_router_with_state(Arc::clone(&state));

    let manifest = FabushiAppManifestV1 {
        id: "com.example.code-audit-miniapp".to_string(),
        slug: "code-audit-miniapp".to_string(),
        name: "Code Audit MiniApp".to_string(),
        version: "1.0.0".to_string(),
        description: "Community self-signed mini-app verifying HTML/JS code reaches official AI".to_string(),
        author: AppAuthorSpec {
            name: "AliceFapp".to_string(),
            ..AppAuthorSpec::default()
        },
        category: "productivity".to_string(),
        trust_tier: AppTrustTier::Community,
        platforms: vec![AppPlatform::Desktop, AppPlatform::Web],
        entry: AppEntrypointsSpec {
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            ..AppEntrypointsSpec::default()
        },
        capabilities: AppCapabilitiesSpec {
            required: vec!["storage.local".to_string()],
            optional: vec!["theme.read".to_string()],
        },
        ..FabushiAppManifestV1::default()
    };
    let mut builder = FappPackageBuilder::new(manifest).expect("valid manifest");
    builder
        .add_file(
            "ui/schema.json",
            br#"{"title":"CodeAudit","widgets":[{"type":"text","text":"SCHEMA_SENTINEL_991"}]}"#.to_vec(),
        )
        .unwrap();
    builder
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body><h1>HTML_SENTINEL_991</h1><script src=\"app.js\"></script></body></html>".to_vec(),
        )
        .unwrap();
    builder
        .add_file(
            "ui/web/app.js",
            b"export const JS_SENTINEL_991 = 'safe_community_logic';".to_vec(),
        )
        .unwrap();
    let (sk, _) = generate_ed25519_keypair().unwrap();
    let fapp_bytes = builder
        .build_signed(&sk, "alice-community-key")
        .expect("build self-signed community .fapp");

    // 1. Upload community self-signed `.fapp` via POST /api/v1/fabushi/apps/packages.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/v1/fabushi/apps/packages")
                .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
                .header(header::CONTENT_TYPE, "application/vnd.fabushi.app+zip")
                .body(Body::from(fapp_bytes))
                .unwrap(),
        )
        .await
        .expect("upload community fapp");
    assert_eq!(resp.status(), StatusCode::CREATED);

    let prompts = seen_prompts.lock().unwrap();
    assert!(!prompts.is_empty(), "Official AI reviewer must be invoked on community .fapp upload");
    let last_prompt = prompts.last().unwrap();
    assert!(
        last_prompt.contains("HTML_SENTINEL_991") && last_prompt.contains("JS_SENTINEL_991"),
        "Official AI reviewer prompt MUST include extracted community .fapp HTML & JS code snippets! prompt len={}",
        last_prompt.len()
    );

    // 2. Also verify DB report target loader extracts the same HTML & JS snippets for community reports!
    let target = state
        .db
        .load_domain_moderation_target(
            ModerationContentDomain::MiniApp,
            "com.example.code-audit-miniapp",
        )
        .unwrap()
        .expect("loaded miniapp report target");
    assert!(
        target
            .submission
            .artifacts
            .iter()
            .any(|a| a.content.contains("HTML_SENTINEL_991")),
        "Report loader must include HTML snippet from community self-signed .fapp"
    );
    assert!(
        target
            .submission
            .artifacts
            .iter()
            .any(|a| a.content.contains("JS_SENTINEL_991")),
        "Report loader must include JS snippet from community self-signed .fapp"
    );
}
