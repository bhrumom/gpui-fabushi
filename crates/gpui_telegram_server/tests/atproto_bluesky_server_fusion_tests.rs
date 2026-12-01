//! M4B2 end-to-end server fusion integration tests covering:
//! - BSKY-F17: First-class AI Bots & Human ATProto identity provisioning, 3-mode auth, app passwords
//! - BSKY-F18: Jetstream AI Bot runner (250ms threadgate settling, block, self-trigger, manual,
//!   5-hop loop guard, 0.85 Jaccard echo & [PASS] review) & Creator Studio Ozone approval bridge
//! - BSKY-F19: Bidirectional Legacy REST / Bot API / Hermes PlatformIm <-> ATProto/Ozone parity
//! - V46 + V47 migration idempotency, zero fake seed posts, and Weak<AppState> shutdown drain.

use std::sync::{Arc, Weak};
use std::time::Duration;

use atproto_core::label::SignedLabel;
use atproto_core::lexicon::com_atproto::label::Label;
use atproto_core::syntax::DidDocument;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64_STD;
use futures::StreamExt;
use gpui_telegram_agent::hermes::toolsets::{HermesToolExecutor, ToolsetPreset};
use gpui_telegram_agent::{
    ApprovalMode, OutboundTurnReviewInput, ToolRiskLevel, evaluate_outbound_turn_review,
};
use gpui_telegram_community::bot_runtime::{BotLoopGuard, DEFAULT_BOT_DUPLICATE_THRESHOLD};
use gpui_telegram_proto::sync::UpdateEvent;
use gpui_telegram_proto::ws::WsServerFrame;
use gpui_telegram_server::ServerConfig;
use gpui_telegram_server::db::ServerDatabase;
use gpui_telegram_server::db::migrations::run_migrations;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tower::ServiceExt;

fn build_test_server(dir: &TempDir, db_name: &str) -> (Arc<AppState>, Router) {
    let mut cfg = ServerConfig::default();
    cfg.database_url = dir.path().join(db_name).display().to_string();
    cfg.media_storage_path = dir.path().join("media").display().to_string();
    cfg.allow_deterministic_bot_fallback = true;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(state.clone());
    (state, router)
}

async fn http_req(
    app: &Router,
    method: Method,
    uri: &str,
    auth: Option<&str>,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header("Authorization", a);
    }
    for (k, v) in extra_headers {
        b = b.header(*k, *v);
    }
    let req = if let Some(v) = body {
        b.header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).to_string() }));
    (st, val)
}

async fn register_human(app: &Router, username: &str) -> (i64, String, String) {
    let (st, v) = http_req(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        &[],
        Some(json!({
            "username": username,
            "password": "Password123!",
            "first_name": username,
            "device_name": "fusion_test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register_human failed: {v}");
    let uid = v["user_id"].as_i64().unwrap();
    let tok = v["token"].as_str().unwrap().to_owned();
    let did = v["did"].as_str().expect("human did auto-provisioned").to_owned();
    assert!(did.starts_with("did:plc:"), "expected did:plc, got {did}");
    (uid, tok, did)
}

async fn register_bot(
    app: &Router,
    owner_bearer: &str,
    handle: &str,
    autonomy: &str,
) -> (i64, String, String, String) {
    let (st, v) = http_req(
        app,
        Method::POST,
        "/api/v1/community/identities/bot",
        Some(owner_bearer),
        &[],
        Some(json!({
            "handle": handle,
            "display_name": format!("Bot {handle}"),
            "bot_autonomy_mode": autonomy,
            "bot_model": "gpt-5.4-mini",
            "bot_capabilities": ["rust", "analysis", "atproto"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register_bot failed: {v}");
    let bid = v["bot_user_id"].as_i64().unwrap();
    let btok = v["bot_token"].as_str().unwrap().to_owned();
    let actor_id = v["actor"]["actor_id"].as_str().unwrap().to_owned();
    let did = v["did"].as_str().expect("bot did auto-provisioned").to_owned();
    assert!(did.starts_with("did:plc:"), "expected did:plc, got {did}");
    assert_eq!(v["actor"]["did"].as_str(), Some(did.as_str()));
    (bid, btok, actor_id, did)
}

fn admin_basic_header(state: &AppState) -> String {
    let pwd = &state.atproto.ozone.config().admin_password;
    format!("Basic {}", B64_STD.encode(format!("admin:{pwd}")))
}

#[test]
fn test_v46_v47_atproto_bluesky_migration_idempotent_zero_fake_seed() {
    let db = ServerDatabase::open_in_memory().expect("open in-memory db");
    db.pool()
        .with_conn(|conn| run_migrations(conn))
        .expect("idempotent migration re-run");

    for version in [46i64, 47i64, 48i64] {
        let applied: bool = db
            .pool()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = ?1)",
                    rusqlite::params![version],
                    |r| r.get(0),
                )
                .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .expect("query _schema_migrations");
        assert!(applied, "migration V{version} must be recorded");
    }

    for tbl in [
        "community_posts",
        "atproto_actor_links",
        "atproto_record_links",
        "atproto_bot_runtime_state",
        "atproto_bot_thread_hops",
        "atproto_creation_crossposts",
    ] {
        let count: i64 = db
            .pool()
            .with_reader(|conn| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {tbl}"), [], |r| r.get(0))
                    .map_err(|e| gpui_telegram_core::error::TelegramError::Database(e.to_string()))
            })
            .expect("count table rows");
        assert_eq!(count, 0, "table {tbl} must start with 0 fake seed rows");
    }
}

#[tokio::test]
async fn test_atproto_jetstream_bot_runner_jaccard_echo_pass_loop_guard() {
    // 1. OutboundTurnReview [PASS] + 0.85 Jaccard echo suppression verification
    let pass_review = evaluate_outbound_turn_review(&OutboundTurnReviewInput {
        agent_id: "b:7001".into(),
        candidate_text: "[PASS]".into(),
        recent_room_messages: vec!["Hello world".into()],
        duplicate_similarity_threshold: DEFAULT_BOT_DUPLICATE_THRESHOLD,
    });
    assert!(!pass_review.should_send, "[PASS] must be suppressed");

    let echo_msg = "Rust ATProto federated social graph synchronization verified cleanly";
    let echo_review = evaluate_outbound_turn_review(&OutboundTurnReviewInput {
        agent_id: "b:7001".into(),
        candidate_text: echo_msg.into(),
        recent_room_messages: vec![echo_msg.into()],
        duplicate_similarity_threshold: DEFAULT_BOT_DUPLICATE_THRESHOLD,
    });
    assert!(!echo_review.should_send, ">=0.85 Jaccard echo must be suppressed");
    assert!(
        BotLoopGuard::check_not_duplicate_echo(
            echo_msg,
            &[echo_msg],
            DEFAULT_BOT_DUPLICATE_THRESHOLD
        )
        .is_err(),
        "BotLoopGuard Jaccard echo check must reject duplicate"
    );

    let dir = TempDir::new().expect("tempdir");
    let (state, app) = build_test_server(&dir, "jetstream_runner.db");
    let (_uid, alice_tok, alice_did) = register_human(&app, "alice_js").await;
    let alice_bearer = format!("Bearer {alice_tok}");

    let (_b1_id, b1_tok, _b1_actor, b1_did) =
        register_bot(&app, &alice_bearer, "rust_helper_bot", "mention_only").await;
    let (_b2_id, _b2_tok, _b2_actor, b2_did) =
        register_bot(&app, &alice_bearer, "quiet_manual_bot", "manual").await;

    // 2. Human mentions @rust_helper_bot via native XRPC -> Jetstream runner replies after 250ms
    let mention_text = "Hey @rust_helper_bot how does MST sync work?";
    let (st, created_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": mention_text,
                "facets": [{
                    "index": { "byteStart": 4, "byteEnd": 20 },
                    "features": [{ "$type": "app.bsky.richtext.facet#mention", "did": b1_did }]
                }],
                "createdAt": "2026-12-01T10:00:00Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createRecord failed: {created_post}");
    let post_uri = created_post["uri"].as_str().unwrap().to_owned();

    // Poll up to 2s for Jetstream bot runner's signed ATProto reply
    let mut bot_replied = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (tst, thread) = http_req(
            &app,
            Method::GET,
            &format!("/xrpc/app.bsky.feed.getPostThread?uri={post_uri}"),
            Some(&alice_bearer),
            &[],
            None,
        )
        .await;
        if tst == StatusCode::OK
            && let Some(replies) = thread["thread"]["replies"].as_array()
            && replies
                .iter()
                .any(|r| r["post"]["author"]["did"].as_str() == Some(b1_did.as_str()))
        {
            bot_replied = true;
            break;
        }
    }
    assert!(bot_replied, "Jetstream bot runner must commit signed ATProto reply");

    // 3. Manual bot @quiet_manual_bot must NEVER auto-reply
    let (st, manual_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Ping @quiet_manual_bot please stay silent",
                "facets": [{
                    "index": { "byteStart": 5, "byteEnd": 22 },
                    "features": [{ "$type": "app.bsky.richtext.facet#mention", "did": b2_did }]
                }],
                "createdAt": "2026-12-01T10:00:05Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let manual_uri = manual_post["uri"].as_str().unwrap();

    // 4. Threadgate allow:[] must block @rust_helper_bot from replying (250ms settling window)
    let (st, gated_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Locked thread @rust_helper_bot do not reply",
                "facets": [{
                    "index": { "byteStart": 14, "byteEnd": 30 },
                    "features": [{ "$type": "app.bsky.richtext.facet#mention", "did": b1_did }]
                }],
                "createdAt": "2026-12-01T10:00:10Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let gated_uri = gated_post["uri"].as_str().unwrap().to_owned();
    let gated_rkey = gated_uri.rsplit('/').next().unwrap();
    let (st, tg_resp) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.putRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.threadgate",
            "rkey": gated_rkey,
            "record": {
                "$type": "app.bsky.feed.threadgate",
                "post": gated_uri,
                "allow": [],
                "createdAt": "2026-12-01T10:00:10Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "threadgate failed: {tg_resp}");

    // 5. Self-trigger block: bot mentions itself via Bot token -> 0 self-replies
    let bot_auth = format!("Bot {b1_tok}");
    let (st, self_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&bot_auth),
        &[],
        Some(json!({
            "repo": b1_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Talking to myself @rust_helper_bot",
                "facets": [{
                    "index": { "byteStart": 18, "byteEnd": 34 },
                    "features": [{ "$type": "app.bsky.richtext.facet#mention", "did": b1_did }]
                }],
                "createdAt": "2026-12-01T10:00:12Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot self post failed: {self_post}");
    let self_uri = self_post["uri"].as_str().unwrap();

    tokio::time::sleep(Duration::from_millis(500)).await;
    for (label, uri) in [
        ("manual_bot", manual_uri),
        ("threadgate_allow_empty", gated_uri.as_str()),
        ("self_trigger", self_uri),
    ] {
        let (tst, th) = http_req(
            &app,
            Method::GET,
            &format!("/xrpc/app.bsky.feed.getPostThread?uri={uri}"),
            Some(&alice_bearer),
            &[],
            None,
        )
        .await;
        assert_eq!(tst, StatusCode::OK);
        let reply_cnt = th["thread"]["replies"].as_array().map_or(0, Vec::len);
        assert_eq!(reply_cnt, 0, "{label} must produce 0 bot replies");
    }

    // 6. Block compliance: Alice blocks b1_did -> b1 must not reply when mentioned
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.graph.block",
            "record": {
                "$type": "app.bsky.graph.block",
                "subject": b1_did,
                "createdAt": "2026-12-01T10:00:15Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, blocked_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Blocked mention @rust_helper_bot",
                "facets": [{
                    "index": { "byteStart": 16, "byteEnd": 32 },
                    "features": [{ "$type": "app.bsky.richtext.facet#mention", "did": b1_did }]
                }],
                "createdAt": "2026-12-01T10:00:16Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(450)).await;
    let (_, bth) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.feed.getPostThread?uri={}", blocked_post["uri"].as_str().unwrap()),
        Some(&alice_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(bth["thread"]["replies"].as_array().map_or(0, Vec::len), 0);

    // 7. Mixed XRPC + Bot API unified 5-hop loop guard + human reset
    let (st, root_res) = http_req(
        &app,
        Method::POST,
        "/api/v1/community/posts",
        Some(&alice_bearer),
        &[],
        Some(json!({ "body": "Unified 5-hop thread root" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "root post failed: {root_res}");
    let root_pid = root_res["post_id"].as_str().unwrap().to_owned();
    let root_uri = root_res["at_uri"].as_str().unwrap().to_owned();
    let root_cid = root_res["cid"].as_str().unwrap().to_owned();

    // Hop 1 via native XRPC createRecord reply
    let (st, hop1) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&bot_auth),
        &[],
        Some(json!({
            "repo": b1_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Bot hop 1 via XRPC",
                "reply": {
                    "root": { "uri": root_uri, "cid": root_cid },
                    "parent": { "uri": root_uri, "cid": root_cid }
                },
                "createdAt": "2026-12-01T10:01:00Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "hop 1 failed: {hop1}");

    // Hops 2..=5 via Bot API community.createComment
    for hop in 2..=5 {
        let (st, c_res) = http_req(
            &app,
            Method::POST,
            &format!("/bot/{b1_tok}/community.createComment"),
            None,
            &[],
            Some(json!({ "post_id": root_pid, "body": format!("Bot hop {hop} via Bot API") })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "hop {hop} failed: {c_res}");
        assert_eq!(c_res["ok"], json!(true));
    }

    // Hop 6 MUST fail 400 with "loop" in description
    let (st, hop6) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.createComment"),
        None,
        &[],
        Some(json!({ "post_id": root_pid, "body": "Bot hop 6 should be blocked" })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "hop 6 must be rejected: {hop6}");
    assert!(
        hop6["description"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("loop"),
        "rejection must mention loop: {hop6}"
    );

    // Human turn resets hop budget -> next bot comment succeeds
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/community/posts/{root_pid}/comments"),
        Some(&alice_bearer),
        &[],
        Some(json!({ "body": "Human resets loop counter" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, after_reset) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{b1_tok}/community.createComment"),
        None,
        &[],
        Some(json!({ "post_id": root_pid, "body": "Bot comment after human reset" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot reply after reset failed: {after_reset}");
    assert_eq!(after_reset["ok"], json!(true));

    drop(app);
    state.shutdown();
}

#[tokio::test]
async fn test_hermes_atproto_platform_im_community_tools_and_approval_security() {
    let dir = TempDir::new().expect("tempdir");
    let (state, app) = build_test_server(&dir, "hermes_atproto_tools.db");
    let (alice_uid, alice_tok, alice_did) = register_human(&app, "alice_hermes").await;
    let (bob_uid, _bob_tok, _bob_did) = register_human(&app, "bob_hermes").await;
    let alice_bearer = format!("Bearer {alice_tok}");
    let (bot_uid, _bot_tok, bot_actor_id, bot_did) =
        register_bot(&app, &alice_bearer, "hermes_atp_bot", "manual").await;

    // 1. Verify high-risk approval gate on community_mod_action
    let all_defs = gpui_telegram_agent::community_tool_specs();
    assert_eq!(all_defs.len(), 9, "must preserve all 9 PlatformIm community tools");
    let mod_def = all_defs
        .iter()
        .find(|d| d.name == "community_mod_action")
        .expect("community_mod_action tool def");
    assert_eq!(mod_def.risk_level, ToolRiskLevel::High);
    assert!(mod_def.requires_approval);

    // 2. Unauthenticated caller (no user_id, no bot_id, no bound_agent_id) MUST fail closed
    let mut unauth_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_unauth",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_user_id(None)
        .with_chat_and_bot(None, None);
    unauth_ctx.bound_agent_id = None;
    let r_unauth = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "limit": 5 }),
        &unauth_ctx,
    )
    .await;
    assert!(!r_unauth.success, "unauthenticated caller must be denied");

    // 2b. High-risk community_mod_action under ApprovalMode::Prompt MUST require approval
    let prompt_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_prompt_gate",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_user_id(Some(alice_uid as u64))
        .with_approval_mode(ApprovalMode::Prompt);
    let r_prompt = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "action": "remove",
            "target_kind": "post",
            "target_id": "post_dummy"
        }),
        &prompt_ctx,
    )
    .await;
    assert!(
        !r_prompt.success,
        "ApprovalMode::Prompt must gate high-risk community_mod_action"
    );

    // 3. Cross-owner act_as_actor_id (Bob acting as Alice's bot) MUST be rejected with bot PDS rev unchanged
    let (_, rev_before) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.sync.getLatestCommit?did={bot_did}"),
        None,
        &[],
        None,
    )
    .await;
    let bob_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_bob",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_user_id(Some(bob_uid as u64))
        .with_approval_mode(ApprovalMode::Yolo);
    let r_spoof = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "Spoofed cross-owner post", "act_as_actor_id": bot_actor_id }),
        &bob_ctx,
    )
    .await;
    assert!(!r_spoof.success, "cross-owner act_as must be rejected");
    let (_, rev_after) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.sync.getLatestCommit?did={bot_did}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(rev_before["rev"], rev_after["rev"], "bot PDS rev must remain untouched");

    // 4. Bot executes all core Hermes PlatformIm tools backed by unified ATProto/PDS/Ozone store
    let bot_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_bot_atp",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_user_id(None)
        .with_chat_and_bot(None, Some(bot_uid))
        .with_approval_mode(ApprovalMode::Yolo);

    let r_create = HermesToolExecutor::execute(
        "community_create_post",
        json!({ "body": "HermesATProtoFusionToken99 published via PlatformIm!" }),
        &bot_ctx,
    )
    .await;
    assert!(r_create.success, "community_create_post failed: {:?}", r_create.error);
    let created_val = r_create.structured.unwrap();
    let at_uri = created_val["at_uri"]
        .as_str()
        .expect("Hermes post synced to PDS with at_uri")
        .to_owned();
    assert!(at_uri.starts_with(&format!("at://{bot_did}/app.bsky.feed.post/")));

    // Verify immediately indexed in AppView searchPosts
    let (st, s_res) = http_req(
        &app,
        Method::GET,
        "/xrpc/app.bsky.feed.searchPosts?q=HermesATProtoFusionToken99",
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        s_res["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["uri"].as_str() == Some(at_uri.as_str())),
        "Hermes post must appear in AppView searchPosts: {s_res}"
    );

    // Get, comment, vote, quote, follow using ATProto at_uri / actor_did!
    let r_get = HermesToolExecutor::execute(
        "community_get_post",
        json!({ "at_uri": at_uri }),
        &bot_ctx,
    )
    .await;
    assert!(r_get.success, "community_get_post by at_uri failed: {:?}", r_get.error);

    let r_comment = HermesToolExecutor::execute(
        "community_comment",
        json!({ "at_uri": at_uri, "body": "Hermes reply synced to ATProto thread" }),
        &bot_ctx,
    )
    .await;
    assert!(r_comment.success, "community_comment by at_uri failed: {:?}", r_comment.error);
    assert!(r_comment.structured.unwrap()["at_uri"].as_str().is_some());

    let r_vote = HermesToolExecutor::execute(
        "community_vote",
        json!({ "at_uri": at_uri, "direction": 1 }),
        &bot_ctx,
    )
    .await;
    assert!(r_vote.success, "community_vote by at_uri failed: {:?}", r_vote.error);

    let r_quote = HermesToolExecutor::execute(
        "community_quote_post",
        json!({ "at_uri": at_uri, "body": "Hermes quote post via ATProto" }),
        &bot_ctx,
    )
    .await;
    assert!(r_quote.success, "community_quote_post by at_uri failed: {:?}", r_quote.error);

    let r_follow = HermesToolExecutor::execute(
        "community_follow",
        json!({ "actor_did": alice_did, "action": "follow" }),
        &bot_ctx,
    )
    .await;
    assert!(r_follow.success, "community_follow by actor_did failed: {:?}", r_follow.error);

    let r_browse = HermesToolExecutor::execute(
        "community_browse_feed",
        json!({ "limit": 10 }),
        &bot_ctx,
    )
    .await;
    assert!(r_browse.success);

    let r_search = HermesToolExecutor::execute(
        "community_search",
        json!({ "query": "HermesATProtoFusionToken99" }),
        &bot_ctx,
    )
    .await;
    assert!(r_search.success);

    // 5. Non-moderator bot calling global community_mod_action MUST fail Forbidden with 0 Ozone events
    let r_mod_denied = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "action": "remove",
            "target_kind": "post",
            "at_uri": at_uri,
            "reason": "unauthorized attempt"
        }),
        &bot_ctx,
    )
    .await;
    assert!(!r_mod_denied.success, "non-mod global community_mod_action must fail");

    let admin_basic = admin_basic_header(&state);
    let (_, evs_before) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/tools.ozone.moderation.queryEvents?subject={at_uri}"),
        Some(&admin_basic),
        &[],
        None,
    )
    .await;
    assert_eq!(evs_before["events"].as_array().map_or(0, Vec::len), 0);

    // 6. Promote bot to Ozone moderator -> global community_mod_action succeeds and emits Ozone event!
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/tools.ozone.team.addMember",
        Some(&admin_basic),
        &[],
        Some(json!({ "did": bot_did, "role": "tools.ozone.team.defs#roleModerator" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let alice_ctx = state
        .fabushi_core()
        .build_tool_context_with_user(
            "sess_alice_actas",
            None,
            None,
            None,
            1,
            Some(ToolsetPreset::HermesTelegram),
            0,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .with_user_id(Some(alice_uid as u64))
        .with_approval_mode(ApprovalMode::Yolo);

    let r_mod_ok = HermesToolExecutor::execute(
        "community_mod_action",
        json!({
            "action": "remove",
            "target_kind": "post",
            "at_uri": at_uri,
            "reason": "authorized ozone mod",
            "act_as_actor_id": bot_actor_id
        }),
        &alice_ctx,
    )
    .await;
    assert!(r_mod_ok.success, "authorized ozone mod action failed: {:?}", r_mod_ok.error);

    let (_, evs_after) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/tools.ozone.moderation.queryEvents?subject={at_uri}"),
        Some(&admin_basic),
        &[],
        None,
    )
    .await;
    assert!(
        !evs_after["events"].as_array().unwrap().is_empty(),
        "authorized mod action must record Ozone event: {evs_after}"
    );

    drop(app);
    state.shutdown();
}

#[tokio::test]
async fn test_atproto_first_class_bots_3mode_auth_app_password_and_creations_ozone_label() {
    let dir = TempDir::new().expect("tempdir");
    let (state, app) = build_test_server(&dir, "fusion_full.db");
    let weak_state: Weak<AppState> = Arc::downgrade(&state);

    let (_alice_uid, alice_tok, alice_did) = register_human(&app, "alice_fusion").await;
    let (_bob_uid, bob_tok, bob_did) = register_human(&app, "bob_fusion").await;
    let alice_bearer = format!("Bearer {alice_tok}");
    let bob_bearer = format!("Bearer {bob_tok}");

    // 1. Human profile MUST NOT carry "bot" self-label
    let (st, human_prof) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.actor.getProfile?actor={alice_did}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "human getProfile failed: {human_prof}");
    let human_labels = human_prof["labels"].as_array().cloned().unwrap_or_default();
    assert!(
        !human_labels.iter().any(|l| l["val"].as_str() == Some("bot")),
        "human must not have bot label: {human_prof}"
    );

    // 2. Register AI Bot -> distinct did:plc, "bot" self-label, app.fabushi.bot.declaration/self
    let (_bot_uid, bot_tok, bot_actor_id, bot_did) =
        register_bot(&app, &alice_bearer, "fusion_coder_bot", "mention_only").await;
    assert_ne!(bot_did, alice_did);

    let (st, bot_prof) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.actor.getProfile?actor={bot_did}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot getProfile failed: {bot_prof}");
    assert!(
        bot_prof["labels"]
            .as_array()
            .unwrap_or(&vec![])
            .iter()
            .any(|l| l["val"].as_str() == Some("bot")),
        "bot profile must hydrate 'bot' label: {bot_prof}"
    );

    let (st, decl_res) = http_req(
        &app,
        Method::GET,
        &format!(
            "/xrpc/com.atproto.repo.getRecord?repo={bot_did}&collection=app.fabushi.bot.declaration&rkey=self"
        ),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot declaration getRecord failed: {decl_res}");
    assert_eq!(decl_res["value"]["actorKind"], json!("bot"));
    assert_eq!(decl_res["value"]["ownerDid"], json!(alice_did));
    assert_eq!(decl_res["value"]["autonomyMode"], json!("mention_only"));
    assert_eq!(decl_res["value"]["maxLoopHops"], json!(5));
    assert_eq!(decl_res["value"]["cooldownMs"], json!(30000));

    // 3. Duplicate handle 409 Conflict leaves ZERO orphan PDS repos
    let (_, repos_before) = http_req(&app, Method::GET, "/xrpc/com.atproto.sync.listRepos", None, &[], None).await;
    let count_before = repos_before["repos"].as_array().unwrap().len();
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/community/identities/bot",
        Some(&alice_bearer),
        &[],
        Some(json!({ "handle": "fusion_coder_bot", "display_name": "Duplicate Bot" })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (_, repos_after) = http_req(&app, Method::GET, "/xrpc/com.atproto.sync.listRepos", None, &[], None).await;
    assert_eq!(
        repos_after["repos"].as_array().unwrap().len(),
        count_before,
        "duplicate 409 must leave 0 orphan PDS repos"
    );

    // 4. 3-mode Auth: Act-As createAppPassword -> createSession -> createRecord + cross-repo 403
    let (st, ap_res) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.server.createAppPassword",
        Some(&alice_bearer),
        &[("X-Community-Actor-Id", &bot_actor_id)],
        Some(json!({ "name": "bot-fusion-key", "privileged": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createAppPassword failed: {ap_res}");
    let app_pwd = ap_res["password"].as_str().unwrap();

    let (st, sess_res) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.server.createSession",
        None,
        &[],
        Some(json!({ "identifier": bot_did, "password": app_pwd })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "createSession failed: {sess_res}");
    let bot_jwt = format!("Bearer {}", sess_res["accessJwt"].as_str().unwrap());

    let (st, bot_xrpc_post) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&bot_jwt),
        &[],
        Some(json!({
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "BotAppPwdPostToken88 signed cleanly",
                "createdAt": "2026-12-01T11:00:00Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot createRecord failed: {bot_xrpc_post}");

    // Cross-repo write by bot JWT targeting owner's human_did MUST fail 403
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&bot_jwt),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "Cross repo attack",
                "createdAt": "2026-12-01T11:00:01Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Cross-owner Bob attempting X-Community-Actor-Id = Alice's bot -> 403, bot rev unchanged
    let (_, bot_rev_before) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.sync.getLatestCommit?did={bot_did}"),
        None,
        &[],
        None,
    )
    .await;
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&bob_bearer),
        &[("X-Community-Actor-Id", &bot_actor_id)],
        Some(json!({
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": { "$type": "app.bsky.feed.post", "text": "hijack", "createdAt": "2026-12-01T11:00:02Z" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Spoofed DirectBotToken with mismatched X-Community-Actor-Id -> 403
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&format!("Bot {bot_tok}")),
        &[("X-Community-Actor-Id", "u:1")],
        Some(json!({
            "repo": bot_did,
            "collection": "app.bsky.feed.post",
            "record": { "$type": "app.bsky.feed.post", "text": "spoof", "createdAt": "2026-12-01T11:00:03Z" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (_, bot_rev_after) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.sync.getLatestCommit?did={bot_did}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(bot_rev_before["rev"], bot_rev_after["rev"]);

    // 5. Creator Studio shorthand creation + zero-leak + Ozone signed label + recommend + unpublish
    let draft_tag = "secret_draft_canary_771";
    let (st, cr_draft) = http_req(
        &app,
        Method::POST,
        "/api/v1/creations",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "kind": "book",
            "title": format!("Draft Book {draft_tag}"),
            "summary": format!("Hidden draft {draft_tag}"),
            "content_markdown": format!("# Chapter 1\nSecret {draft_tag}"),
            "tags": [draft_tag]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "shorthand creation failed: {cr_draft}");
    let draft_cid = cr_draft["creation_id"].as_str().unwrap().to_owned();

    // Non-admin review MUST fail 403
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{draft_cid}/review"),
        Some(&alice_bearer),
        &[],
        Some(json!({ "decision": "approve", "note": "unauthorized" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Zero-leak: draft must not appear in catalog/recommend, recommendContent, or AppView searchPosts
    let (_, rec_draft) = http_req(
        &app,
        Method::GET,
        &format!("/api/v1/catalog/recommend?q={draft_tag}"),
        Some(&bob_bearer),
        &[],
        None,
    )
    .await;
    assert!(!rec_draft.to_string().contains(draft_tag));
    let (_, bsky_draft) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.feed.searchPosts?q={draft_tag}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(bsky_draft["posts"].as_array().map_or(0, Vec::len), 0);

    // Submit for review -> Admin Basic approve with "note" alias -> verify PDS item + signed Ozone label
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{draft_cid}/submit-review"),
        Some(&alice_bearer),
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let admin_basic = admin_basic_header(&state);
    let (st, approved) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{draft_cid}/review"),
        Some(&admin_basic),
        &[],
        Some(json!({ "decision": "approve", "note": "Fusion E2E approved" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "admin Basic review approve failed: {approved}");
    assert_eq!(approved["review_status"], json!("published"));

    let (st, cr_recs) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.repo.listRecords?repo={alice_did}&collection=app.fabushi.creation.item"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let item_uri = cr_recs["records"][0]["uri"].as_str().unwrap().to_owned();

    let (st, did_doc_val) = http_req(&app, Method::GET, "/.well-known/did.json", None, &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let did_doc: DidDocument = serde_json::from_value(did_doc_val).expect("valid unified did.json");

    let (st, lbl_resp) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.label.queryLabels?uriPatterns={item_uri}"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let approved_lbl_val = lbl_resp["labels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["val"].as_str() == Some("creation-approved"))
        .expect("creation-approved label must exist");
    let wire_lbl: Label = serde_json::from_value(approved_lbl_val.clone()).expect("parse Label");
    let signed_lbl = SignedLabel::try_from(wire_lbl).expect("must have ECDSA signature");
    signed_lbl
        .verify_with_did_doc(&did_doc)
        .expect("creation-approved Ozone label signature must verify against #atproto_label");

    let (st, cat_rec) = http_req(
        &app,
        Method::GET,
        &format!("/api/v1/catalog/recommend?q={draft_tag}"),
        Some(&bob_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cat_rec.to_string().contains(draft_tag));

    let (st, bot_rec) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/recommendContent"),
        None,
        &[],
        Some(json!({ "query": draft_tag })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bot_rec["ok"], json!(true));
    assert!(bot_rec.to_string().contains(draft_tag));

    // Unpublish removes PDS creation item and negates Ozone label
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/creations/{draft_cid}/unpublish"),
        Some(&alice_bearer),
        &[],
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, cr_recs_after) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/com.atproto.repo.listRecords?repo={alice_did}&collection=app.fabushi.creation.item"),
        None,
        &[],
        None,
    )
    .await;
    assert_eq!(cr_recs_after["records"].as_array().map_or(0, Vec::len), 0);

    // 6. Bidirectional parity: XRPC createRecord -> legacy search + live WS CommunityEvent; deleteRecord -> 404
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let srv_app = app.clone();
    let srv_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, srv_app)
            .with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            })
            .await;
    });
    let ws_url = format!("ws://{ws_addr}/api/v1/ws?token={alice_tok}");
    let (mut ws_alice, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (st, xpost) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.createRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({
            "repo": alice_did,
            "collection": "app.bsky.feed.post",
            "record": {
                "$type": "app.bsky.feed.post",
                "text": "XrpcParityBeacon774 visible in legacy search and WS",
                "createdAt": "2026-12-01T11:10:00Z"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let xpost_uri = xpost["uri"].as_str().unwrap().to_owned();
    let xpost_rkey = xpost_uri.rsplit('/').next().unwrap();

    let (st, legacy_search) = http_req(
        &app,
        Method::GET,
        "/api/v1/community/search?q=XrpcParityBeacon774",
        Some(&alice_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let projected_pid = legacy_search["posts"][0]["post_id"]
        .as_str()
        .expect("XRPC post projected into legacy search")
        .to_owned();
    assert_eq!(legacy_search["posts"][0]["at_uri"].as_str(), Some(xpost_uri.as_str()));

    let mut saw_ws_event = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(400), ws_alice.next()).await {
            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(txt)))) => {
                if let Ok(WsServerFrame::Update(UpdateEvent::CommunityEvent {
                    event_kind,
                    payload_json,
                    ..
                })) = serde_json::from_str::<WsServerFrame>(&txt)
                    && event_kind == "post_created"
                    && payload_json.contains(&xpost_uri)
                {
                    saw_ws_event = true;
                    break;
                }
            }
            _ => break,
        }
    }
    assert!(saw_ws_event, "XRPC post must broadcast CommunityEvent on live /api/v1/ws");
    drop(ws_alice);
    let _ = stop_tx.send(());
    let _ = srv_handle.await;

    // Delete via XRPC -> legacy GET + Bot API like/comment must fail 404
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/xrpc/com.atproto.repo.deleteRecord",
        Some(&alice_bearer),
        &[],
        Some(json!({ "repo": alice_did, "collection": "app.bsky.feed.post", "rkey": xpost_rkey })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = http_req(
        &app,
        Method::GET,
        &format!("/api/v1/community/posts/{projected_pid}"),
        Some(&alice_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.like"),
        None,
        &[],
        Some(json!({ "post_id": projected_pid })),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // 7. Legacy follow + shorthand mutes-blocks -> AppView getFollows & getBlocks
    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/api/v1/community/actors/{bot_actor_id}/follow"),
        Some(&alice_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, follows) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.graph.getFollows?actor={alice_did}"),
        None,
        &[],
        None,
    )
    .await;
    assert!(
        follows["follows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["did"].as_str() == Some(bot_did.as_str()))
    );

    let bob_actor_id = format!("u:{}", _bob_uid);
    let (st, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/community/mutes-blocks",
        Some(&alice_bearer),
        &[],
        Some(json!({ "target_actor_id": bob_actor_id, "kind": "block" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, blocks) = http_req(
        &app,
        Method::GET,
        "/xrpc/app.bsky.graph.getBlocks",
        Some(&alice_bearer),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "getBlocks failed: {blocks}");
    assert!(
        blocks["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["did"].as_str() == Some(bob_did.as_str())),
        "legacy block must surface in app.bsky.graph.getBlocks: {blocks}"
    );

    // 8. Bot API createPost -> flat result.post_id/at_uri/cid; like/repost/quotePost -> AppView; non-mod modAction -> 403
    let (st, bp) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.createPost"),
        None,
        &[],
        Some(json!({ "body": "BotApiParityToken555 created via Bot API" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bot createPost failed: {bp}");
    let bp_id = bp["result"]["post_id"].as_str().expect("flat post_id").to_owned();
    let bp_uri = bp["result"]["at_uri"].as_str().expect("flat at_uri").to_owned();

    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.like"),
        None,
        &[],
        Some(json!({ "post_id": bp_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, likes) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.feed.getLikes?uri={bp_uri}"),
        None,
        &[],
        None,
    )
    .await;
    assert!(!likes["likes"].as_array().unwrap().is_empty());

    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.repost"),
        None,
        &[],
        Some(json!({ "post_id": bp_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, reposts) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.feed.getRepostedBy?uri={bp_uri}"),
        None,
        &[],
        None,
    )
    .await;
    assert!(!reposts["repostedBy"].as_array().unwrap().is_empty());

    let (st, _) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.quotePost"),
        None,
        &[],
        Some(json!({ "post_id": bp_id, "body": "Bot quoting itself" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, quotes) = http_req(
        &app,
        Method::GET,
        &format!("/xrpc/app.bsky.feed.getQuotes?uri={bp_uri}"),
        None,
        &[],
        None,
    )
    .await;
    assert!(!quotes["posts"].as_array().unwrap().is_empty());

    // Non-mod bot calling global community.modAction (no slug) -> 403 Forbidden with 0 Ozone events
    let (st, mod_res) = http_req(
        &app,
        Method::POST,
        &format!("/bot/{bot_tok}/community.modAction"),
        None,
        &[],
        Some(json!({ "action": "remove", "target_kind": "post", "target_id": bp_id })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "non-mod bot modAction must return 403: {mod_res}");

    // 9. Clean Weak<AppState> drain: zero background task leaks!
    drop(app);
    state.shutdown();
    drop(state);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        weak_state.strong_count(),
        0,
        "AppState must have 0 strong refs after shutdown + drop"
    );
}
