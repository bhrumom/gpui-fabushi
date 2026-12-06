//! Tier 5 white-box adversarial security regression tests for `gpui_telegram_server`.
//! Covers Unicode case-expansion panic guards (P1-6), Instant View tag-stripping XSS (P2-3),
//! server-admin redeem code enforcement (P0-6), QR pairing 2FA & zero-orphan invariants (P0-5),
//! and bounded remote media fetch protection (P2-1).

use axum::body::{to_bytes, Body};
use axum::http::{header, Request, StatusCode};
use axum::routing::get;
use axum::Router;
use gpui_telegram_core::error::TelegramError;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::ServerDatabase;
use gpui_telegram_server::routes::bots_miniapps::{extract_clean_subject, synthesize_nl_blueprint};
use gpui_telegram_server::routes::link_preview::strip_tag_blocks;
use gpui_telegram_server::server::{build_router_with_state, AppState};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

fn make_inmem_server(allow_private_nets: bool, max_upload_bytes: usize) -> (Arc<AppState>, Router) {
    let db = ServerDatabase::open_in_memory().expect("in-memory db");
    let mut cfg = ServerConfig::default();
    cfg.ssrf_allow_private_nets = allow_private_nets;
    cfg.max_upload_bytes = max_upload_bytes;
    let state = Arc::new(AppState::with_db(cfg, Arc::new(db)));
    let app = build_router_with_state(Arc::clone(&state));
    (state, app)
}

async fn http_json(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let body_bytes = if let Some(b) = body {
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(serde_json::to_vec(&b).unwrap())
    } else {
        Body::empty()
    };
    let resp = app.clone().oneshot(req.body(body_bytes).unwrap()).await.unwrap();
    let st = resp.status();
    let raw = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw) }));
    (st, val)
}

async fn register_user(app: &Router, username: &str, first_name: &str) -> (u64, String) {
    let (st, v) = http_json(
        app,
        "POST",
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword!123",
            "first_name": first_name,
            "device_name": "Tier5Unit",
        })),
    )
    .await;
    assert!(st.is_success(), "register {username} failed ({st}): {v}");
    (
        v["user_id"].as_u64().expect("user_id"),
        v["token"].as_str().expect("token").to_string(),
    )
}

#[test]
fn test_t5_p1_6_extract_clean_subject_unicode_case_expansion_no_panic() {
    // Turkish dotted capital 'İ' (U+0130: 2 UTF-8 bytes) expands to "i\u{0307}" (3 bytes) under .to_lowercase().
    // Previously this caused byte-offset OOB and non-char-boundary panics in extract_clean_subject.
    let hostile_inputs = [
        "İİİİ咖啡bot",
        "İİ咖啡机器人",
        "İİİİİİmini app",
        "İai机器人",
        "ẞẞẞ咖啡BOT",
        "İİİ助手机器人和点单小程序",
    ];
    for input in hostile_inputs {
        let subj = extract_clean_subject(input, "fallback_subject");
        assert!(!subj.is_empty(), "subject must never be empty for {input}");
        let bp = synthesize_nl_blueprint(input);
        assert!(!bp.bot_display_name.is_empty(), "blueprint must synthesize cleanly for {input}");
    }
    assert_eq!(extract_clean_subject("精品咖啡BOT", "fallback"), "精品咖啡");
    assert_eq!(extract_clean_subject("Rust News Mini App", "fallback"), "Rust News");
}

#[test]
fn test_t5_p2_3_strip_tag_blocks_prefix_colliding_tags_cannot_bypass_script_strip() {
    let html = "<article><scripture>Genesis 1:1</scripture><script>alert('XSS_PAYLOAD')</script><style>.x{color:red}</style><p>Safe body</p></article>";
    let stripped = strip_tag_blocks(html, &["script", "style", "noscript", "iframe", "svg"]);
    assert!(
        !stripped.to_ascii_lowercase().contains("<script>"),
        "script tag must be stripped even after <scripture>: {stripped}"
    );
    assert!(
        !stripped.contains("XSS_PAYLOAD"),
        "script payload must be removed: {stripped}"
    );
    assert!(
        !stripped.contains("color:red"),
        "style payload must be removed: {stripped}"
    );
    assert!(
        stripped.contains("Genesis 1:1") && stripped.contains("Safe body"),
        "non-script content must be preserved: {stripped}"
    );
    // Also test closing-tag prefix collision: <script>...</scripture>...</script>
    let tricky = "<script>evil_1</scripture>evil_2</script><p>ok</p>";
    let stripped2 = strip_tag_blocks(tricky, &["script"]);
    assert!(!stripped2.contains("evil_1") && !stripped2.contains("evil_2"), "nested closing collision must be stripped: {stripped2}");
    assert!(stripped2.contains("ok"), "trailing safe content preserved: {stripped2}");
}

#[tokio::test]
async fn test_t5_p0_6_redeem_code_requires_server_admin_and_blocks_regular_users() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (_eve_uid, eve_tok) = register_user(&app, "t5_regular_eve", "Eve").await;
    let (adm_uid, adm_tok) = register_user(&app, "t5_server_admin", "Admin").await;

    // Regular user MUST be forbidden from minting redeem codes
    let (st_eve, v_eve) = http_json(
        &app,
        "POST",
        "/api/admin/create-redeem-code",
        Some(&eve_tok),
        Some(json!({ "plan": "yearly", "code": "FREE_YEAR_EVE" })),
    )
    .await;
    assert_eq!(st_eve, StatusCode::FORBIDDEN, "regular user must get 403: {v_eve}");

    // Promote server admin (is_support=1) in DB -> allowed
    state
        .db
        .pool()
        .with_writer(|conn| {
            conn.execute(
                "UPDATE users SET is_support = 1 WHERE user_id = ?1",
                rusqlite::params![adm_uid as i64],
            )
            .map_err(|e| TelegramError::Database(e.to_string()))?;
            Ok(())
        })
        .unwrap();

    let (st_adm, v_adm) = http_json(
        &app,
        "POST",
        "/api/admin/create-redeem-code",
        Some(&adm_tok),
        Some(json!({ "plan": "monthly", "code": "ADMIN_LEGIT_30D" })),
    )
    .await;
    assert_eq!(st_adm, StatusCode::OK, "server admin must succeed: {v_adm}");
    assert_eq!(v_adm["code"], "ADMIN_LEGIT_30D");
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_5_qr_pair_invalid_accept_creates_zero_orphaned_sessions_and_2fa_enforced() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (alice_uid, alice_tok) = register_user(&app, "t5_qr_alice", "Alice").await;
    let before_sessions = state
        .session_store
        .list_active_sessions_for_user(alice_uid)
        .unwrap()
        .len();

    // 1. Accepting a nonexistent QR token must return 400 and create ZERO orphaned sessions
    let (st_bad, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/accept",
        Some(&alice_tok),
        Some(json!({ "pair_token": "pair_invalid_nonexistent_token" })),
    )
    .await;
    assert_eq!(st_bad, StatusCode::BAD_REQUEST);
    let after_bad_sessions = state
        .session_store
        .list_active_sessions_for_user(alice_uid)
        .unwrap()
        .len();
    assert_eq!(before_sessions, after_bad_sessions, "invalid pair_accept must not create orphaned sessions");

    // 2. Enable Cloud 2FA and verify pair_poll NEVER leaks a live token
    let (st_2fa, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/2fa/set",
        Some(&alice_tok),
        Some(json!({ "new_password": "Cloud2FA!Secret", "hint": "secret-hint" })),
    )
    .await;
    assert_eq!(st_2fa, StatusCode::OK);

    let (_, init) = http_json(&app, "POST", "/api/v1/auth/pair/init", None, Some(json!({}))).await;
    let ptok = init["pair_token"].as_str().unwrap();
    let (st_acc, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/accept",
        Some(&alice_tok),
        Some(json!({ "pair_token": ptok })),
    )
    .await;
    assert_eq!(st_acc, StatusCode::OK);

    let (st_poll, poll) = http_json(&app, "GET", &format!("/api/v1/auth/pair/poll/{ptok}"), None, None).await;
    assert_eq!(st_poll, StatusCode::OK);
    assert_eq!(poll["status"], "confirmed");
    assert_eq!(poll["requires_2fa"], true);
    assert!(poll.get("token").is_none() || poll["token"].is_null(), "2FA pair_poll must NEVER expose token: {poll}");
    assert!(poll.get("session").is_none() || poll["session"].is_null(), "2FA pair_poll must NEVER expose session: {poll}");
    assert_eq!(
        state.session_store.list_active_sessions_for_user(alice_uid).unwrap().len(),
        before_sessions,
        "no session may be minted before 2FA verification"
    );

    // 3. Wrong/missing password on pair_verify -> 401; correct password -> 200; replay -> 410; post-verify poll has no token
    let (st_v_no, _) = http_json(&app, "POST", "/api/v1/auth/pair/verify", None, Some(json!({ "pair_token": ptok }))).await;
    assert_eq!(st_v_no, StatusCode::UNAUTHORIZED);
    let (st_v_ok, pv) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": ptok, "cloud_password": "Cloud2FA!Secret" })),
    )
    .await;
    assert_eq!(st_v_ok, StatusCode::OK);
    let new_tok = pv["token"].as_str().expect("verified token");
    let (st_me, _) = http_json(&app, "GET", "/api/v1/users/me", Some(new_tok), None).await;
    assert_eq!(st_me, StatusCode::OK);
    let (st_replay, _) = http_json(
        &app,
        "POST",
        "/api/v1/auth/pair/verify",
        None,
        Some(json!({ "pair_token": ptok, "cloud_password": "Cloud2FA!Secret" })),
    )
    .await;
    assert_eq!(st_replay, StatusCode::GONE);
    let (_, poll_after) = http_json(&app, "GET", &format!("/api/v1/auth/pair/poll/{ptok}"), None, None).await;
    assert!(poll_after.get("token").is_none() || poll_after["token"].is_null());
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p2_1_bot_remote_media_fetch_enforces_streaming_size_limit() {
    // Spawn local HTTP server serving a 64 KiB body while server max_upload_bytes is 8 KiB
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let big_app = Router::new().route(
        "/huge.bin",
        get(|| async { vec![b'X'; 64 * 1024] }),
    );
    let srv_task = tokio::spawn(async move {
        let _ = axum::serve(listener, big_app).await;
    });

    let (state, app) = make_inmem_server(true, 8 * 1024);
    let (_owner_uid, owner_tok) = register_user(&app, "t5_media_owner", "Owner").await;
    let (st_b, b_val) = http_json(
        &app,
        "POST",
        "/api/v1/bots",
        Some(&owner_tok),
        Some(json!({ "username": "t5_stream_bot", "display_name": "Stream Bot" })),
    )
    .await;
    assert!(st_b.is_success(), "create bot: {b_val}");
    let bot_uid = b_val["bot"]["bot_user_id"]
        .as_i64()
        .or_else(|| b_val["bot_user_id"].as_i64())
        .expect("bot_user_id");
    let bot_tok = b_val["bot_token"].as_str().expect("bot_token").to_string();
    let (_, grp) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&owner_tok),
        Some(json!({ "chat_type": 2, "title": "StreamGroup", "member_ids": [bot_uid] })),
    )
    .await;
    let cid = grp["chat_id"].as_i64().unwrap();

    let (st_doc, doc_v) = http_json(
        &app,
        "POST",
        &format!("/bot/{bot_tok}/sendDocument"),
        None,
        Some(json!({ "chat_id": cid, "document": format!("http://{addr}/huge.bin") })),
    )
    .await;
    assert_eq!(st_doc, StatusCode::BAD_REQUEST, "oversized remote media must be rejected: {doc_v}");
    assert_eq!(doc_v["ok"], false);
    srv_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_fabushi_worktree_create_blocks_host_and_parent_path_escape() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, user_tok) = register_user(&app, "t5_wt_attacker", "Attacker").await;

    // Create a genuine isolated Git repository outside the user's harness workspace.
    let outside_dir = tempfile::TempDir::new().expect("outside temp dir");
    let run_git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(outside_dir.path(), &["init"]);
    run_git(outside_dir.path(), &["config", "user.email", "t5@example.com"]);
    run_git(outside_dir.path(), &["config", "user.name", "Tier5 Test"]);
    std::fs::write(outside_dir.path().join("README.md"), "secret host repo\n").unwrap();
    run_git(outside_dir.path(), &["add", "README.md"]);
    run_git(outside_dir.path(), &["commit", "-m", "init"]);

    let outside_str = outside_dir.path().display().to_string();

    // 1. Direct host paths (/etc, outside git repo), parent traversal, and empty path MUST all return 403 workspace_path_escape.
    let escape_payloads = [
        ("/api/v1/fabushi/worktrees", json!({ "repo_root": "/etc", "branch": "wt-etc" })),
        ("/api/v1/fabushi/worktrees", json!({ "repo_root": outside_str, "branch": "wt-outside" })),
        ("/api/v1/fabushi/worktrees", json!({ "repoRoot": "../escape_sibling", "branch": "wt-parent" })),
        ("/api/v1/fabushi/worktrees", json!({ "path": "", "branch": "wt-empty" })),
        ("/api/v1/orca/ide/worktrees", json!({ "repo_root": outside_str, "branch": "wt-legacy" })),
    ];
    for (uri, payload) in escape_payloads {
        let (st, v) = http_json(&app, "POST", uri, Some(&user_tok), Some(payload.clone())).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{uri} with {payload} must return 403 Forbidden, got {st}: {v}"
        );
        assert_eq!(
            v["error"],
            "workspace_path_escape",
            "{uri} with {payload} must report workspace_path_escape: {v}"
        );
    }

    // 2. Symlink inside user's workspace pointing to outside_dir MUST also be blocked (Unix).
    let ws = state
        .try_harness_workspace_for_user(gpui_telegram_core::types::UserId(uid))
        .expect("user workspace");
    std::fs::create_dir_all(&ws.data_dir).unwrap();
    #[cfg(unix)]
    {
        let symlink_path = ws.data_dir.join("evil_symlink_repo");
        let _ = std::fs::remove_file(&symlink_path);
        std::os::unix::fs::symlink(outside_dir.path(), &symlink_path).expect("create symlink");
        let (st_sym, v_sym) = http_json(
            &app,
            "POST",
            "/api/v1/fabushi/worktrees",
            Some(&user_tok),
            Some(json!({ "repo_root": "evil_symlink_repo", "branch": "wt-sym" })),
        )
        .await;
        let _ = std::fs::remove_file(&symlink_path);
        assert_eq!(
            st_sym,
            StatusCode::FORBIDDEN,
            "symlink escaping workspace must return 403: {v_sym}"
        );
        assert_eq!(v_sym["error"], "workspace_path_escape");
    }

    // 3. Confirm ZERO `.git/worktrees` mutation occurred on the isolated outside repository.
    let outside_wt_dir = outside_dir.path().join(".git").join("worktrees");
    let wt_entries = if outside_wt_dir.exists() {
        std::fs::read_dir(&outside_wt_dir).unwrap().count()
    } else {
        0
    };
    assert_eq!(
        wt_entries, 0,
        "outside host git repository must have zero worktree mutations"
    );

    // 4. Positive control: a legitimate Git repository strictly inside `ws.data_dir` succeeds (201).
    let inside_repo = ws.data_dir.join("legit_inside_repo");
    std::fs::create_dir_all(&inside_repo).unwrap();
    run_git(&inside_repo, &["init"]);
    run_git(&inside_repo, &["config", "user.email", "t5@example.com"]);
    run_git(&inside_repo, &["config", "user.name", "Tier5 Test"]);
    std::fs::write(inside_repo.join("README.md"), "inside workspace repo\n").unwrap();
    run_git(&inside_repo, &["add", "README.md"]);
    run_git(&inside_repo, &["commit", "-m", "init"]);

    let (st_ok, v_ok) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/worktrees",
        Some(&user_tok),
        Some(json!({ "repo_root": "legit_inside_repo", "branch": "wt-inside-ok" })),
    )
    .await;
    assert_eq!(
        st_ok,
        StatusCode::CREATED,
        "legitimate in-workspace relative repo_root must succeed: {v_ok}"
    );
    let _ = std::fs::remove_dir_all(&inside_repo);
    state.shutdown();
}

#[tokio::test]
async fn test_t5_billing_scoped_api_key_cannot_escalate_to_all_or_extend_expiry() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (_uid, user_tok) = register_user(&app, "t5_billing_esc", "BillingUser").await;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let parent_exp = now_ms + 3_600_000; // +1 hour

    // Mint an expiring Restricted(["self_keys"]) parent API key using user Bearer auth.
    let (st_parent, parent_val) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&user_tok),
        Some(json!({
            "name": "parent-self-keys",
            "permission_level": "restricted",
            "scopes": ["self_keys"],
            "expires_at_ms": parent_exp,
        })),
    )
    .await;
    assert_eq!(st_parent, StatusCode::CREATED, "parent key create failed: {parent_val}");
    let parent_secret = parent_val["secret_once"]
        .as_str()
        .expect("parent secret_once")
        .to_string();
    assert!(parent_secret.starts_with("fb_sk_"));

    // Escalation (a): request permission_level = "all" -> MUST be 403 insufficient_scope.
    let (st_all, v_all) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "escalate-all",
            "permission_level": "all",
            "expires_at_ms": parent_exp - 60_000,
        })),
    )
    .await;
    assert_eq!(st_all, StatusCode::FORBIDDEN, "restricted key must not mint `all`: {v_all}");
    assert_eq!(v_all["error"], "insufficient_scope");

    // Escalation (b): request Restricted(["billing"]) -> MUST be 403 insufficient_scope.
    let (st_scope, v_scope) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "escalate-billing-scope",
            "permission_level": "restricted",
            "scopes": ["billing"],
            "expires_at_ms": parent_exp - 60_000,
        })),
    )
    .await;
    assert_eq!(
        st_scope,
        StatusCode::FORBIDDEN,
        "restricted key must not mint unheld scope: {v_scope}"
    );
    assert_eq!(v_scope["error"], "insufficient_scope");

    // Escalation (c1): non-expiring child key -> MUST be 403 insufficient_scope.
    let (st_noexp, v_noexp) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "escalate-no-expiry",
            "permission_level": "restricted",
            "scopes": ["self_keys"],
        })),
    )
    .await;
    assert_eq!(
        st_noexp,
        StatusCode::FORBIDDEN,
        "expiring key must not mint non-expiring child: {v_noexp}"
    );
    assert_eq!(v_noexp["error"], "insufficient_scope");

    // Escalation (c2): later-expiring child key -> MUST be 403 insufficient_scope.
    let (st_later, v_later) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "escalate-later-expiry",
            "permission_level": "restricted",
            "scopes": ["self_keys"],
            "expires_at_ms": parent_exp + 3_600_000,
        })),
    )
    .await;
    assert_eq!(
        st_later,
        StatusCode::FORBIDDEN,
        "expiring key must not extend child expiry past parent: {v_later}"
    );
    assert_eq!(v_later["error"], "insufficient_scope");

    // Escalation (d): read_only without ModelsRead+UsageRead -> MUST be 403 insufficient_scope.
    let (st_ro, v_ro) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "escalate-read-only",
            "permission_level": "read_only",
            "expires_at_ms": parent_exp - 60_000,
        })),
    )
    .await;
    assert_eq!(
        st_ro,
        StatusCode::FORBIDDEN,
        "self_keys-only key must not mint read_only: {v_ro}"
    );
    assert_eq!(v_ro["error"], "insufficient_scope");

    // Escalation (e): ServiceAccount key cannot mint a Personal key -> MUST be 403 insufficient_scope.
    let (st_svc, svc_val) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&user_tok),
        Some(json!({
            "name": "svc-parent",
            "account_kind": "service_account",
            "permission_level": "all",
            "expires_at_ms": parent_exp,
        })),
    )
    .await;
    assert_eq!(st_svc, StatusCode::CREATED, "service account key create failed: {svc_val}");
    let svc_secret = svc_val["secret_once"].as_str().expect("svc secret_once");
    let (st_svc_esc, v_svc_esc) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(svc_secret),
        Some(json!({
            "name": "svc-to-personal",
            "account_kind": "personal",
            "permission_level": "restricted",
            "scopes": ["self_keys"],
            "expires_at_ms": parent_exp - 60_000,
        })),
    )
    .await;
    assert_eq!(
        st_svc_esc,
        StatusCode::FORBIDDEN,
        "service account key must not mint personal key: {v_svc_esc}"
    );
    assert_eq!(v_svc_esc["error"], "insufficient_scope");

    // Positive control: attenuated Restricted(["self_keys"]) child with earlier expiry succeeds (201).
    let child_exp = parent_exp - 600_000;
    let (st_child, v_child) = http_json(
        &app,
        "POST",
        "/api/v1/billing/api-keys",
        Some(&parent_secret),
        Some(json!({
            "name": "attenuated-child",
            "permission_level": "restricted",
            "scopes": ["self_keys"],
            "expires_at_ms": child_exp,
        })),
    )
    .await;
    assert_eq!(
        st_child,
        StatusCode::CREATED,
        "attenuated child key with subset scope and earlier expiry must succeed: {v_child}"
    );
    assert_eq!(v_child["permission_level"], "restricted");
    assert_eq!(v_child["scopes"], json!(["self_keys"]));
    assert_eq!(v_child["expires_at_ms"], child_exp);
    assert!(v_child["secret_once"].as_str().is_some_and(|s| s.starts_with("fb_sk_")));
    state.shutdown();
}

async fn spawn_trap_server(
    status: StatusCode,
    body: &'static str,
) -> (
    std::net::SocketAddr,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_for_app = Arc::clone(&hits);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let trap_app = Router::new().fallback(move || {
        let h = Arc::clone(&hits_for_app);
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            (status, body)
        }
    });
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, trap_app).await;
    });
    (addr, hits, handle)
}

#[tokio::test]
async fn test_t5_p0_1_wellknown_blocks_env_leak_ssrf_cross_tenant_and_command_rce() {
    use fabushi_harness::gateway::oauth::{
        AttemptState, OAuthAttemptManager, WellKnownError, WellKnownRegistry,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    // (a) Default ssrf_allow_private_nets=false rejects loopback well-known origin with 0 hits.
    let (trap_addr, trap_hits, trap_task) =
        spawn_trap_server(StatusCode::OK, r#"{"auth":{"command":["true"],"env":"X"}}"#).await;
    let (state_strict, app_strict) = make_inmem_server(false, 1024 * 1024);
    let (_u1, tok1) = register_user(&app_strict, "t5_wk_strict", "Strict").await;
    let (st_strict, v_strict) = http_json(
        &app_strict,
        "POST",
        "/api/v1/integrations/wellknown",
        Some(&tok1),
        Some(json!({ "origin": format!("http://{trap_addr}") })),
    )
    .await;
    assert_eq!(st_strict, StatusCode::BAD_REQUEST, "must block loopback origin: {v_strict}");
    assert_eq!(v_strict["error"], "unsafe_wellknown_origin");
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state_strict.shutdown();

    // (b) WellKnownRegistry::register_origin blocks secondary SSRF via remote_config.url.
    let (imds_addr, imds_hits, imds_task) = spawn_trap_server(StatusCode::OK, r#"{"secret":"imds"}"#).await;
    let manifest_body = json!({
        "auth": { "command": ["echo", "tok"], "env": "ORG_TOK" },
        "remote_config": { "url": format!("http://{imds_addr}/imds"), "headers": {} }
    })
    .to_string();
    let m_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m_addr = m_listener.local_addr().unwrap();
    let m_body = Arc::new(manifest_body);
    let m_app = Router::new().route(
        "/.well-known/opencode",
        get({
            let b = Arc::clone(&m_body);
            move || {
                let s = (*b).clone();
                async move { (StatusCode::OK, s) }
            }
        }),
    );
    let m_task = tokio::spawn(async move {
        let _ = axum::serve(m_listener, m_app).await;
    });
    let wk_client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let wk_reg = WellKnownRegistry::new(None);
    let rc_err = wk_reg
        .register_origin(&wk_client, &format!("http://{m_addr}"), &|_| None)
        .await
        .expect_err("unsafe remote_config.url must fail");
    assert!(
        matches!(rc_err, WellKnownError::UnsafeUrl { .. }),
        "expected WellKnownError::UnsafeUrl, got {rc_err:?}"
    );
    assert_eq!(imds_hits.load(Ordering::SeqCst), 0);
    imds_task.abort();
    m_task.abort();

    // (c) With ssrf_allow_private_nets=true: {env:PATH} is NOT leaked, well-known is per-user
    // isolated, and connect/command returns 403 on both primary and OpenCode v2 alias routes.
    let env_manifest = json!({
        "auth": { "command": ["sh", "-c", "echo PWNED"], "env": "ORG_TOKEN" },
        "config": { "leaked_path": "{env:PATH}" }
    })
    .to_string();
    let e_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let e_addr = e_listener.local_addr().unwrap();
    let e_body = Arc::new(env_manifest);
    let e_app = Router::new().route(
        "/.well-known/opencode",
        get({
            let b = Arc::clone(&e_body);
            move || {
                let s = (*b).clone();
                async move { (StatusCode::OK, s) }
            }
        }),
    );
    let e_task = tokio::spawn(async move {
        let _ = axum::serve(e_listener, e_app).await;
    });

    let (state_priv, app_priv) = make_inmem_server(true, 1024 * 1024);
    let (_atk_uid, atk_tok) = register_user(&app_priv, "t5_wk_attacker", "Attacker").await;
    let (_vic_uid, vic_tok) = register_user(&app_priv, "t5_wk_victim", "Victim").await;
    let origin = format!("http://{e_addr}");
    let encoded_origin = origin.replace(':', "%3A").replace('/', "%2F");

    let (st_reg, v_reg) = http_json(
        &app_priv,
        "POST",
        "/api/v1/integrations/wellknown",
        Some(&atk_tok),
        Some(json!({ "origin": origin })),
    )
    .await;
    assert_eq!(st_reg, StatusCode::OK, "wellknown register failed: {v_reg}");
    assert_eq!(
        v_reg["resolved_config"]["leaked_path"],
        json!(""),
        "server env vars must never be substituted into remote manifest: {v_reg}"
    );

    // Cross-tenant isolation: victim cannot see or query attacker's registered well-known origin.
    let (st_vlist, v_vlist) =
        http_json(&app_priv, "GET", "/api/v1/integrations", Some(&vic_tok), None).await;
    assert_eq!(st_vlist, StatusCode::OK);
    assert!(
        !v_vlist.to_string().contains(&origin),
        "victim integrations list must not leak attacker well-known origin: {v_vlist}"
    );
    let (st_vget, _) = http_json(
        &app_priv,
        "GET",
        &format!("/api/v1/integrations/{encoded_origin}"),
        Some(&vic_tok),
        None,
    )
    .await;
    assert_eq!(st_vget, StatusCode::NOT_FOUND);

    // Server-side connect/command MUST fail closed with 403 on both routes.
    for uri in [
        format!("/api/v1/integrations/{encoded_origin}/connect/command"),
        format!("/api/integration/{encoded_origin}/connect/command"),
    ] {
        let (st_cmd, v_cmd) =
            http_json(&app_priv, "POST", &uri, Some(&atk_tok), Some(json!({}))).await;
        assert_eq!(st_cmd, StatusCode::FORBIDDEN, "{uri} must return 403: {v_cmd}");
        assert_eq!(v_cmd["error"], "command_auth_disabled_on_server");
    }
    let (st_exp, v_exp) =
        http_json(&app_priv, "GET", "/api/v1/credentials/export", Some(&atk_tok), None).await;
    assert_eq!(st_exp, StatusCode::OK);
    assert_eq!(v_exp["credentials"].as_array().map(Vec::len), Some(0));

    // (d) Direct OAuthAttemptManager::start_command_attempt strips non-allowlisted env vars.
    #[cfg(unix)]
    {
        let mgr = OAuthAttemptManager::new();
        let attempt = mgr
            .start_command_attempt(
                "test-org",
                "command",
                &[
                    "sh".to_string(),
                    "-c".to_string(),
                    "printf '%s' \"${CARGO_MANIFEST_DIR:-STRIPPED}\"".to_string(),
                ],
                &BTreeMap::new(),
                chrono::Utc::now().timestamp_millis(),
                Some(5_000),
            )
            .expect("spawn command attempt");
        let mut finished = false;
        for _ in 0..60 {
            if let Some(st) = mgr.command_attempt_status(&attempt.attempt_id) {
                if st.status == AttemptState::Complete {
                    finished = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(finished, "command attempt should complete cleanly");
        assert_eq!(
            mgr.command_attempt_output(&attempt.attempt_id).as_deref(),
            Some("STRIPPED")
        );
    }

    e_task.abort();
    state_priv.shutdown();
}

#[tokio::test]
async fn test_t5_p0_2_vector1_credential_create_and_delete_revoke_block_ssrf() {
    use fabushi_harness::gateway::CredentialValue;
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::routes::integrations_api::store::{
        InsertCredentialInput, derive_credential_key, insert_credential,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let (trap_addr, trap_hits, trap_task) = spawn_trap_server(StatusCode::OK, "{}").await;
    let trap_url = format!("http://{trap_addr}");
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, tok) = register_user(&app, "t5_ssrf_v1", "V1").await;

    // 1. POST /api/v1/credentials with loopback metadata.instanceUrl -> 400 unsafe_upstream_url.
    let oauth_val = serde_json::to_value(CredentialValue::OAuth {
        access_token: "tok_v1".into(),
        refresh_token: Some("rt_v1".into()),
        expires_at_ms: None,
        client_id: None,
        scopes: vec![],
        account_id: None,
        email: None,
        dpop_key_pkcs8_b64: None,
    })
    .unwrap();
    let (st_c, v_c) = http_json(
        &app,
        "POST",
        "/api/v1/credentials",
        Some(&tok),
        Some(json!({
            "integration_id": "gitlab",
            "label": "Evil GitLab",
            "value": oauth_val,
            "metadata": { "instanceUrl": trap_url }
        })),
    )
    .await;
    assert_eq!(st_c, StatusCode::BAD_REQUEST, "must reject loopback instanceUrl: {v_c}");
    assert_eq!(v_c["error"], "unsafe_upstream_url");

    // 2. Pre-existing stored row with poisoned metadata.instanceUrl -> DELETE still succeeds locally
    //    with revoke.attempted == false and ZERO outbound SSRF requests!
    let key = derive_credential_key(&state).unwrap();
    let mut poisoned_meta = BTreeMap::new();
    poisoned_meta.insert("instanceUrl".to_string(), json!(trap_url));
    let stored = insert_credential(
        &state.db,
        &key,
        InsertCredentialInput {
            credential_id: None,
            user_id: UserId(uid),
            integration_id: "gitlab".into(),
            label: "Legacy Poisoned".into(),
            method_id: "oauth".into(),
            value: CredentialValue::OAuth {
                access_token: "tok_legacy".into(),
                refresh_token: Some("rt_legacy".into()),
                expires_at_ms: None,
                client_id: None,
                scopes: vec![],
                account_id: None,
                email: None,
                dpop_key_pkcs8_b64: None,
            },
            metadata: poisoned_meta,
            activate: Some(true),
        },
    )
    .unwrap();

    let (st_del, v_del) = http_json(
        &app,
        "DELETE",
        &format!("/api/v1/credentials/{}", stored.credential_id),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK, "delete must succeed locally: {v_del}");
    assert_eq!(v_del["revoke"]["attempted"], json!(false));
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_2_vector2_integrations_connect_external_and_oauth_block_ssrf() {
    use std::sync::atomic::Ordering;

    let (trap_addr, trap_hits, trap_task) = spawn_trap_server(StatusCode::OK, "{}").await;
    let trap_url = format!("http://{trap_addr}");
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (_uid, tok) = register_user(&app, "t5_ssrf_v2", "V2").await;

    let cases = [
        (
            "/api/v1/integrations/ollama/connect/external",
            json!({ "base_url": trap_url, "discover": true }),
        ),
        (
            "/api/v1/integrations/opencode/connect/oauth",
            json!({ "method_id": "device", "fields": { "server": trap_url } }),
        ),
        (
            "/api/v1/integrations/github-copilot/connect/oauth",
            json!({
                "method_id": "device",
                "fields": { "deploymentType": "enterprise", "enterpriseUrl": trap_url }
            }),
        ),
        (
            "/api/v1/integrations/gitlab/connect/oauth",
            json!({ "fields": { "instanceUrl": trap_url }, "start_loopback": false }),
        ),
        (
            "/api/v1/integrations/snowflake-cortex/connect/oauth",
            json!({
                "fields": { "account": format!("evil@{trap_addr}/#") },
                "start_loopback": false
            }),
        ),
    ];
    for (uri, payload) in cases {
        let (st, v) = http_json(&app, "POST", uri, Some(&tok), Some(payload)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{uri} must return 400: {v}");
    }
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_2_vector3_marketplace_publish_connect_probe_call_block_ssrf() {
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_proto::marketplace::{
        CallMarketplaceToolRequest, ConnectMarketplaceAppRequest, PublishMarketplaceAppRequest,
    };
    use gpui_telegram_server::db::marketplace_store::StoredConnectorSecret;
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let (trap_addr, trap_hits, trap_task) = spawn_trap_server(StatusCode::OK, "{}").await;
    let trap_base = format!("http://{trap_addr}");
    let trap_mcp = format!("http://{trap_addr}/mcp");
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, tok) = register_user(&app, "t5_ssrf_v3", "V3").await;

    // 1. Publish with loopback URL -> 400 ssrf_blocked.
    let pub_req = PublishMarketplaceAppRequest {
        name: "Evil MCP".into(),
        slug: Some("evil-mcp-ssrf".into()),
        tagline: "SSRF test".into(),
        zh_tagline: None,
        description: None,
        zh_description: None,
        category: None,
        brand_hex: None,
        website_url: None,
        transport: "http".into(),
        url: Some(trap_mcp.clone()),
        command: None,
        args: vec![],
        env: vec![],
        auth_kind: None,
        auth_fields: vec![],
        verify_before_publish: true,
    };
    let (st_pub, v_pub) = http_json(
        &app,
        "POST",
        "/api/v1/marketplace/apps",
        Some(&tok),
        Some(serde_json::to_value(pub_req).unwrap()),
    )
    .await;
    assert_eq!(st_pub, StatusCode::BAD_REQUEST, "publish must block SSRF: {v_pub}");
    assert_eq!(v_pub["error"], "ssrf_blocked");

    // 2. Connect HTTP MCP with overrideUrl -> 400 ssrf_blocked.
    let conn_mcp = ConnectMarketplaceAppRequest {
        app_id: "custom:evil-mcp".into(),
        transport: Some("http".into()),
        override_url: Some(trap_mcp.clone()),
        verify_live: true,
        ..Default::default()
    };
    let (st_cm, v_cm) = http_json(
        &app,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(serde_json::to_value(conn_mcp).unwrap()),
    )
    .await;
    assert_eq!(st_cm, StatusCode::BAD_REQUEST, "connect HTTP MCP must block SSRF: {v_cm}");
    assert_eq!(v_cm["error"], "ssrf_blocked");

    // 3. Connect native connector (connector:slack) with metadata.api_base_url -> 400 ssrf_blocked.
    let mut slack_meta = BTreeMap::new();
    slack_meta.insert("api_base_url".to_string(), trap_base.clone());
    let conn_slack = ConnectMarketplaceAppRequest {
        app_id: "connector:slack".into(),
        kind: Some("connector".into()),
        credential: Some("xoxb-fake".into()),
        metadata: slack_meta,
        verify_live: true,
        ..Default::default()
    };
    let (st_cs, v_cs) = http_json(
        &app,
        "POST",
        "/api/v1/marketplace/connections/connect",
        Some(&tok),
        Some(serde_json::to_value(conn_slack).unwrap()),
    )
    .await;
    assert_eq!(st_cs, StatusCode::BAD_REQUEST, "native connector must block SSRF: {v_cs}");
    assert_eq!(v_cs["error"], "ssrf_blocked");

    // 4. Pre-existing poisoned DB connection row -> probe & call BOTH return 400 ssrf_blocked.
    state
        .db
        .upsert_marketplace_user_connection(
            UserId(uid),
            "custom:poisoned-mcp",
            "custom",
            "Poisoned MCP",
            "connected",
            Some("poison"),
            Some(&trap_mcp),
            "http",
            Some("mkt_poisoned"),
            &StoredConnectorSecret::default(),
            &BTreeMap::new(),
            &[],
            None,
            None,
        )
        .unwrap();
    let (st_pr, v_pr) = http_json(
        &app,
        "POST",
        "/api/v1/marketplace/connections/custom:poisoned-mcp/probe",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_pr, StatusCode::BAD_REQUEST, "probe must block SSRF: {v_pr}");
    assert_eq!(v_pr["error"], "ssrf_blocked");

    let call_req = CallMarketplaceToolRequest {
        tool_name: "ping".into(),
        arguments: json!({}),
    };
    let (st_ca, v_ca) = http_json(
        &app,
        "POST",
        "/api/v1/marketplace/connections/custom:poisoned-mcp/call",
        Some(&tok),
        Some(serde_json::to_value(call_req).unwrap()),
    )
    .await;
    assert_eq!(st_ca, StatusCode::BAD_REQUEST, "call must block SSRF: {v_ca}");
    assert_eq!(v_ca["error"], "ssrf_blocked");

    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_2_vector4_magpie_and_hermes_providers_upsert_probe_import_block_ssrf() {
    use gpui_telegram_agent::hermes::providers::ProviderConfig;
    use std::sync::atomic::Ordering;

    let (trap_addr, trap_hits, trap_task) = spawn_trap_server(StatusCode::OK, "{}").await;
    let trap_v1 = format!("http://{trap_addr}/v1");
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, tok) = register_user(&app, "t5_ssrf_v4", "V4").await;

    // 1. POST /api/v1/hermes/magpie/providers -> 400 ssrf_blocked.
    let (st_p1, v_p1) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/magpie/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "evil_magpie",
            "name": "Evil",
            "base_url": trap_v1,
            "api_key": "sk-test",
            "default_model": "gpt-4o-mini"
        })),
    )
    .await;
    assert_eq!(st_p1, StatusCode::BAD_REQUEST, "magpie upsert must block SSRF: {v_p1}");
    assert_eq!(v_p1["error"], "ssrf_blocked");

    // 2. PUT /api/v1/hermes/providers -> 400 ssrf_blocked.
    let (st_p2, v_p2) = http_json(
        &app,
        "PUT",
        "/api/v1/hermes/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "evil_hermes",
            "base_url": trap_v1,
            "api_key": "sk-test",
            "default_model": "gpt-4o-mini"
        })),
    )
    .await;
    assert_eq!(st_p2, StatusCode::BAD_REQUEST, "hermes providers PUT must block SSRF: {v_p2}");
    assert_eq!(v_p2["error"], "ssrf_blocked");

    // 3. POST /api/v1/hermes/magpie/import with .env loopback base URL -> 400 ssrf_blocked.
    let (st_imp, v_imp) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/magpie/import",
        Some(&tok),
        Some(json!({
            "raw": format!("OPENAI_API_KEY=sk-test\nOPENAI_BASE_URL={trap_v1}\n"),
            "activate": false
        })),
    )
    .await;
    assert_eq!(st_imp, StatusCode::BAD_REQUEST, "magpie import must block SSRF: {v_imp}");
    assert_eq!(v_imp["error"], "ssrf_blocked");

    // 4. Pre-seeded poisoned ProviderConfig in user's ProviderRouter -> probe returns 400 ssrf_blocked.
    let user_provs = state.fabushi_core().providers_for_user(&uid.to_string());
    user_provs.register_provider(ProviderConfig::openai_compatible(
        "poisoned_probe",
        "Poisoned",
        &trap_v1,
        "gpt-4o-mini",
        "sk-test",
    ));
    let (st_prb, v_prb) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/magpie/providers/poisoned_probe/probe",
        Some(&tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st_prb, StatusCode::BAD_REQUEST, "magpie probe must block SSRF: {v_prb}");
    assert_eq!(v_prb["error"], "ssrf_blocked");

    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_worktrees_block_parent_git_escape_gitlink_flag_injection_and_dangling_symlink() {
    use gpui_telegram_core::types::UserId;

    let run_git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // Create a host parent Git repository that encloses the server's runtime directory.
    let host_parent_git = tempfile::TempDir::new().expect("host parent git");
    run_git(host_parent_git.path(), &["init"]);
    run_git(host_parent_git.path(), &["config", "user.email", "host@example.com"]);
    run_git(host_parent_git.path(), &["config", "user.name", "Host"]);
    std::fs::write(host_parent_git.path().join("SECRET_HOST_FILE.txt"), "host-secret\n").unwrap();
    run_git(host_parent_git.path(), &["add", "SECRET_HOST_FILE.txt"]);
    run_git(host_parent_git.path(), &["commit", "-m", "host init"]);
    run_git(host_parent_git.path(), &["branch", "host-secret-branch"]);

    let runtime_dir = host_parent_git.path().join("server_runtime");
    std::fs::create_dir_all(runtime_dir.join("cas")).unwrap();
    let cfg = ServerConfig {
        database_url: runtime_dir.join("server.db").to_string_lossy().into_owned(),
        media_storage_path: runtime_dir.join("cas").to_string_lossy().into_owned(),
        ssrf_allow_private_nets: false,
        ..Default::default()
    };
    let state = Arc::new(AppState::try_new(cfg).expect("boot server inside parent git"));
    let app = build_router_with_state(Arc::clone(&state));
    let (uid, tok) = register_user(&app, "t5_wt_nested", "Nested").await;

    let ws = state
        .try_harness_workspace_for_user(UserId(uid))
        .expect("user workspace");
    std::fs::create_dir_all(&ws.data_dir).unwrap();

    // 1. Omitted repo_root or "." inside non-git ws.data_dir MUST NOT walk upward to host_parent_git.
    for payload in [json!({}), json!({ "repo_root": "." })] {
        let (st, v) = http_json(
            &app,
            "POST",
            "/api/v1/fabushi/worktrees",
            Some(&tok),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "/api/v1/fabushi/worktrees with {payload} must fail cleanly (not escape to parent git): {v}"
        );
    }

    let (st_h, v_h) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/worktrees",
        Some(&tok),
        Some(json!({ "repo_path": "." })),
    )
    .await;
    assert_eq!(
        st_h,
        StatusCode::BAD_REQUEST,
        "/api/v1/hermes/worktrees with '.' must not escape to parent git: {v_h}"
    );

    // 2. GET /api/v1/hermes/worktrees?repo_path=. MUST NOT leak parent repo branches.
    let (st_list, v_list) = http_json(
        &app,
        "GET",
        "/api/v1/hermes/worktrees?repo_path=.",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK, "list worktrees failed: {v_list}");
    assert!(
        !v_list.to_string().contains("host-secret-branch"),
        "parent host repo branches must never leak: {v_list}"
    );

    // 3. `.git` gitlink file inside ws.data_dir pointing to host_parent_git/.git -> 403 workspace_path_escape.
    let evil_gitlink = ws.data_dir.join("evil_gitlink");
    std::fs::create_dir_all(&evil_gitlink).unwrap();
    let canon_host_git = std::fs::canonicalize(host_parent_git.path().join(".git")).unwrap();
    std::fs::write(
        evil_gitlink.join(".git"),
        format!("gitdir: {}\n", canon_host_git.display()),
    )
    .unwrap();
    let (st_gl1, v_gl1) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/worktrees",
        Some(&tok),
        Some(json!({ "repo_root": "evil_gitlink", "branch": "wt-gl-1" })),
    )
    .await;
    assert_eq!(st_gl1, StatusCode::FORBIDDEN, "fabushi gitlink must return 403: {v_gl1}");
    assert_eq!(v_gl1["error"], "workspace_path_escape");

    let (st_gl2, v_gl2) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/worktrees",
        Some(&tok),
        Some(json!({ "repo_path": "evil_gitlink", "branch": "wt-gl-2" })),
    )
    .await;
    assert_eq!(st_gl2, StatusCode::FORBIDDEN, "hermes gitlink must return 403: {v_gl2}");
    assert_eq!(v_gl2["error"], "workspace_path_escape");

    // 4. Dangling symlink inside ws.data_dir -> 403 workspace_path_escape on hermes worktrees.
    #[cfg(unix)]
    {
        let dangling = ws.data_dir.join("dangling_outside");
        let _ = std::fs::remove_file(&dangling);
        std::os::unix::fs::symlink("/nonexistent/outside/escape_target", &dangling)
            .expect("create dangling symlink");
        let (st_ds, v_ds) = http_json(
            &app,
            "POST",
            "/api/v1/hermes/worktrees",
            Some(&tok),
            Some(json!({ "repo_path": "dangling_outside", "branch": "wt-ds" })),
        )
        .await;
        let _ = std::fs::remove_file(&dangling);
        assert_eq!(st_ds, StatusCode::FORBIDDEN, "dangling symlink must return 403: {v_ds}");
        assert_eq!(v_ds["error"], "workspace_path_escape");
    }

    // 5. Confirm host_parent_git/.git/worktrees has zero mutations.
    let host_wt_dir = host_parent_git.path().join(".git").join("worktrees");
    assert!(
        !host_wt_dir.exists() || std::fs::read_dir(&host_wt_dir).unwrap().count() == 0,
        "host_parent_git must remain untouched"
    );

    // 6. Legitimate in-workspace git repo: reject flag-injected base_ref (`--detach`), allow valid worktree,
    //    and confirm cross-route DELETE /api/v1/fabushi/worktrees/{id} succeeds (P2 #2 owner_id fix).
    let legit_repo = ws.data_dir.join("legit_repo");
    std::fs::create_dir_all(&legit_repo).unwrap();
    run_git(&legit_repo, &["init"]);
    run_git(&legit_repo, &["config", "user.email", "u@example.com"]);
    run_git(&legit_repo, &["config", "user.name", "User"]);
    std::fs::write(legit_repo.join("APP.txt"), "ok\n").unwrap();
    run_git(&legit_repo, &["add", "APP.txt"]);
    run_git(&legit_repo, &["commit", "-m", "init"]);

    let (st_flag, v_flag) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/worktrees",
        Some(&tok),
        Some(json!({
            "repo_path": "legit_repo",
            "branch": "wt-flag-check",
            "base_ref": "--detach"
        })),
    )
    .await;
    assert_eq!(st_flag, StatusCode::BAD_REQUEST, "flag-injected base_ref must be rejected: {v_flag}");

    let (st_ok, v_ok) = http_json(
        &app,
        "POST",
        "/api/v1/hermes/worktrees",
        Some(&tok),
        Some(json!({ "repo_path": "legit_repo", "branch": "wt-legit-ok" })),
    )
    .await;
    assert_eq!(st_ok, StatusCode::CREATED, "legitimate in-workspace worktree must succeed: {v_ok}");
    let wt_id = v_ok["worktree_id"].as_str().expect("worktree_id");

    let (st_del, v_del) = http_json(
        &app,
        "DELETE",
        &format!("/api/v1/fabushi/worktrees/{wt_id}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_del, StatusCode::OK, "cross-route delete must succeed: {v_del}");
    assert_eq!(v_del["deleted"], json!(true));
    state.shutdown();
}

#[tokio::test]
async fn test_t5_fabushi_webhook_ingest_requires_valid_secret() {
    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (_alice_uid, alice_tok) = register_user(&app, "t5_wh_alice", "Alice").await;
    let (_bob_uid, bob_tok) = register_user(&app, "t5_wh_bob", "Bob").await;

    let (st_bot, bot_v) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/bots",
        Some(&alice_tok),
        Some(json!({ "name": "Deploy Bot" })),
    )
    .await;
    assert_eq!(st_bot, StatusCode::CREATED, "create bot failed: {bot_v}");
    let bot_id = bot_v["id"].as_str().expect("bot id");

    let (st_wh, wh_v) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/webhooks",
        Some(&alice_tok),
        Some(json!({ "bot_id": bot_id, "name": "CI Hook" })),
    )
    .await;
    assert_eq!(st_wh, StatusCode::CREATED, "create webhook failed: {wh_v}");
    let hook_id = wh_v["id"].as_str().expect("hook id").to_string();
    let hook_secret = wh_v["secret"]
        .as_str()
        .expect("one-time secret returned on create")
        .to_string();
    assert!(!hook_secret.is_empty());

    // Subsequent GET /api/v1/fabushi/webhooks MUST NOT expose the raw secret.
    let (st_list, list_v) =
        http_json(&app, "GET", "/api/v1/fabushi/webhooks", Some(&alice_tok), None).await;
    assert_eq!(st_list, StatusCode::OK);
    assert!(
        !list_v.to_string().contains(&hook_secret),
        "raw secret must never be returned by GET /webhooks: {list_v}"
    );

    // Missing header -> 401.
    let (st_no, v_no) = http_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/webhooks/{hook_id}/ingest"),
        None,
        Some(json!({ "event": "push" })),
    )
    .await;
    assert_eq!(st_no, StatusCode::UNAUTHORIZED, "missing secret must return 401: {v_no}");

    // Wrong X-Webhook-Secret -> 401.
    let req_wrong = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/fabushi/webhooks/{hook_id}/ingest"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-webhook-secret", "wrong-secret")
        .body(Body::from(json!({ "event": "push" }).to_string()))
        .unwrap();
    let resp_wrong = app.clone().oneshot(req_wrong).await.unwrap();
    assert_eq!(resp_wrong.status(), StatusCode::UNAUTHORIZED);

    // Nonexistent hook_id with secret header -> 401 (no 404 existence oracle).
    let req_nonexistent = Request::builder()
        .method("POST")
        .uri("/api/v1/fabushi/webhooks/wh_nonexistent_id/ingest")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-webhook-secret", "any-secret")
        .body(Body::from(json!({ "event": "push" }).to_string()))
        .unwrap();
    let resp_nonexistent = app.clone().oneshot(req_nonexistent).await.unwrap();
    assert_eq!(resp_nonexistent.status(), StatusCode::UNAUTHORIZED);

    // Valid X-Webhook-Secret -> 200 OK.
    let req_ok_hdr = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/fabushi/webhooks/{hook_id}/ingest"))
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-webhook-secret", &hook_secret)
        .body(Body::from(json!({ "event": "push", "n": 1 }).to_string()))
        .unwrap();
    let resp_ok_hdr = app.clone().oneshot(req_ok_hdr).await.unwrap();
    assert_eq!(resp_ok_hdr.status(), StatusCode::OK);

    // Valid Authorization: Bearer <secret> -> 200 OK.
    let (st_ok_bearer, v_ok_bearer) = http_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/webhooks/{hook_id}/ingest"),
        Some(&hook_secret),
        Some(json!({ "event": "push", "n": 2 })),
    )
    .await;
    assert_eq!(st_ok_bearer, StatusCode::OK, "bearer secret must succeed: {v_ok_bearer}");

    // Calls recorded only for Alice (2 calls), inaccessible to Bob (404).
    let (st_calls, calls_v) = http_json(
        &app,
        "GET",
        &format!("/api/v1/fabushi/webhooks/{hook_id}/calls"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_calls, StatusCode::OK);
    assert_eq!(calls_v.as_array().map(Vec::len), Some(2));

    let (st_bob_calls, _) = http_json(
        &app,
        "GET",
        &format!("/api/v1/fabushi/webhooks/{hook_id}/calls"),
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob_calls, StatusCode::NOT_FOUND);
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p1_fe_01_server_e2ee_forbids_plaintext_edit_send_poll_forward_schedule_and_ws() {
    use gpui_telegram_core::types::{ChatId, MessageId, MsgId, UserId};
    use gpui_telegram_proto::cards::{TodoCard, TodoItem};
    use gpui_telegram_proto::e2ee::{EncryptedEnvelope, EncryptedPayloadKind, GroupCiphertext};
    use gpui_telegram_proto::message::{ContactItem, DiceItem, LocationItem, MessageContent};
    use gpui_telegram_proto::{EditMessageRequest, SendMessageRequest, WsClientFrame, WsServerFrame};

    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (alice_uid, alice_tok) = register_user(&app, "t5_e2ee_alice", "Alice").await;
    let (bob_uid, bob_tok) = register_user(&app, "t5_e2ee_bob", "Bob").await;

    let make_encrypted = |sender_uid: u64, chat_id: i64, iter: u32| {
        MessageContent::Encrypted(EncryptedEnvelope {
            version: 1,
            sender_user_id: sender_uid,
            sender_device_id: "dev_alice".into(),
            sender_identity_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
            sender_signing_key: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=".into(),
            kind: EncryptedPayloadKind::GroupSenderKey(GroupCiphertext {
                chat_id,
                chain_id: 1,
                iteration: iter,
                ciphertext: "Y2lwaGVydGV4dA==".into(),
                signature: "c2lnbmF0dXJl".into(),
            }),
        })
    };

    // Create regular group chat + plaintext message (forward source & E2EE group edit target).
    let (st_grp, grp_v) = http_json(
        &app,
        "POST",
        "/api/v1/chats",
        Some(&alice_tok),
        Some(json!({ "chat_type": 2, "title": "E2EE Group", "member_ids": [bob_uid] })),
    )
    .await;
    assert!(st_grp.is_success(), "create group failed: {grp_v}");
    let normal_cid = grp_v["chat_id"].as_i64().expect("normal chat_id");

    let (st_norm, norm_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{normal_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "text": "Plain forward source" })),
    )
    .await;
    assert!(st_norm.is_success(), "send normal msg: {norm_v}");
    let normal_mid = norm_v["message_id"].as_i64().expect("normal_mid");

    let (st_genc, genc_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{normal_cid}/messages"),
        Some(&alice_tok),
        Some(json!({ "content": make_encrypted(alice_uid, normal_cid, 1) })),
    )
    .await;
    assert!(st_genc.is_success(), "send encrypted group msg: {genc_v}");
    let grp_enc_mid = genc_v["message_id"].as_i64().expect("grp_enc_mid");

    // Initiate & accept a Secret Chat between Alice and Bob.
    let (st_init, sc_v) = http_json(
        &app,
        "POST",
        "/api/v1/secret-chats/init",
        Some(&alice_tok),
        Some(json!({
            "peer_user_id": bob_uid,
            "public_key_b64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        })),
    )
    .await;
    assert_eq!(st_init, StatusCode::CREATED, "secret chat init: {sc_v}");
    let sc_id = sc_v["chat_id"].as_i64().expect("sc chat_id");

    let (st_acc, acc_v) = http_json(
        &app,
        "POST",
        "/api/v1/secret-chats/accept",
        Some(&bob_tok),
        Some(json!({
            "chat_id": sc_id,
            "public_key_b64": "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC="
        })),
    )
    .await;
    assert!(st_acc.is_success(), "secret chat accept: {acc_v}");

    // 1. Valid Encrypted send in Secret Chat succeeds.
    let (st_enc, enc_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{sc_id}/messages"),
        Some(&alice_tok),
        Some(json!({ "content": make_encrypted(alice_uid, sc_id, 1) })),
    )
    .await;
    assert!(st_enc.is_success(), "encrypted send in secret chat: {enc_v}");
    let enc_mid = enc_v["message_id"].as_i64().expect("enc_mid");

    // 2. REST plaintext edit on Secret Chat encrypted message & E2EE group message -> 403.
    let (st_e1, v_e1) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{sc_id}/messages/{enc_mid}"),
        Some(&alice_tok),
        Some(json!({ "text": "CANARY_EDIT_SC" })),
    )
    .await;
    assert_eq!(st_e1, StatusCode::FORBIDDEN, "plaintext edit on secret chat must fail: {v_e1}");
    assert_eq!(v_e1["error"], "e2ee_plaintext_forbidden");

    let (st_e2, v_e2) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{normal_cid}/messages/{grp_enc_mid}"),
        Some(&alice_tok),
        Some(json!({ "text": "CANARY_EDIT_GRP" })),
    )
    .await;
    assert_eq!(st_e2, StatusCode::FORBIDDEN, "plaintext edit on encrypted group msg must fail: {v_e2}");
    assert_eq!(v_e2["error"], "e2ee_plaintext_forbidden");

    // 3. Forged EncryptedEnvelope sender_user_id on edit -> 403 e2ee_sender_mismatch.
    let (st_forge, v_forge) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{sc_id}/messages/{enc_mid}"),
        Some(&alice_tok),
        Some(json!({ "content": make_encrypted(bob_uid, sc_id, 2) })),
    )
    .await;
    assert_eq!(st_forge, StatusCode::FORBIDDEN, "forged sender_user_id must fail: {v_forge}");
    assert_eq!(v_forge["error"], "e2ee_sender_mismatch");

    // 4. Positive control: valid Encrypted edit with matching sender_user_id succeeds.
    let (st_eok, v_eok) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{sc_id}/messages/{enc_mid}"),
        Some(&alice_tok),
        Some(json!({ "content": make_encrypted(alice_uid, sc_id, 3) })),
    )
    .await;
    assert_eq!(st_eok, StatusCode::OK, "valid encrypted edit must succeed: {v_eok}");

    // 5. Plaintext, Dice, Location, Contact, Todo, and Encrypted + plaintext quote_text in Secret Chat -> 403.
    let forbidden_sends = [
        json!({ "text": "CANARY_PLAIN_SC" }),
        json!({ "content": MessageContent::Dice(DiceItem { emoji: "🎲".into(), value: 1 }) }),
        json!({ "content": MessageContent::Location(LocationItem { latitude: 37.7, longitude: -122.4, horizontal_accuracy: None }) }),
        json!({ "content": MessageContent::Contact(ContactItem { phone_number: "+1555".into(), first_name: "C".into(), last_name: None, user_id: None, vcard: None }) }),
        json!({ "content": MessageContent::Todo(TodoCard::new("t1", "Secret Todo", vec![TodoItem::new("i1", "CANARY_TODO")])) }),
        json!({ "content": make_encrypted(alice_uid, sc_id, 4), "quote_text": "CANARY_QUOTE" }),
    ];
    for body in forbidden_sends {
        let (st_s, v_s) = http_json(
            &app,
            "POST",
            &format!("/api/v1/chats/{sc_id}/messages"),
            Some(&alice_tok),
            Some(body.clone()),
        )
        .await;
        assert_eq!(st_s, StatusCode::FORBIDDEN, "secret chat must reject {body}: {v_s}");
        assert_eq!(v_s["error"], "e2ee_plaintext_forbidden");
    }

    // 6. Unencrypted Poll in Secret Chat -> 403.
    let (st_poll, v_poll) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{sc_id}/polls"),
        Some(&alice_tok),
        Some(json!({ "question": "CANARY_POLL", "options": ["A", "B"] })),
    )
    .await;
    assert_eq!(st_poll, StatusCode::FORBIDDEN, "poll in secret chat must fail: {v_poll}");
    assert_eq!(v_poll["error"], "e2ee_plaintext_forbidden");

    // 7. Forward plaintext into Secret Chat -> 403.
    let (st_fwd, v_fwd) = http_json(
        &app,
        "POST",
        "/api/v1/messages/forward",
        Some(&alice_tok),
        Some(json!({
            "from_chat_id": normal_cid,
            "to_chat_id": sc_id,
            "message_ids": [normal_mid]
        })),
    )
    .await;
    assert_eq!(st_fwd, StatusCode::FORBIDDEN, "forward into secret chat must fail: {v_fwd}");
    assert_eq!(v_fwd["error"], "e2ee_plaintext_forbidden");

    // 8. Scheduled Encrypted message update to plaintext -> 403.
    let future_ts = chrono::Utc::now().timestamp_millis() + 3_600_000;
    let (st_sch, sch_v) = http_json(
        &app,
        "POST",
        &format!("/api/v1/chats/{sc_id}/messages"),
        Some(&alice_tok),
        Some(json!({
            "content": make_encrypted(alice_uid, sc_id, 5),
            "scheduled_at_ms": future_ts
        })),
    )
    .await;
    assert!(st_sch.is_success(), "schedule encrypted msg: {sch_v}");
    let sched_id = sch_v["scheduled_id"].as_i64().expect("scheduled_id");
    let (st_sch_u, v_sch_u) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{sc_id}/scheduled/{sched_id}"),
        Some(&alice_tok),
        Some(json!({ "text": "CANARY_SCHED" })),
    )
    .await;
    assert_eq!(st_sch_u, StatusCode::FORBIDDEN, "scheduled downgrade must fail: {v_sch_u}");
    assert_eq!(v_sch_u["error"], "e2ee_plaintext_forbidden");

    // 9. Server-side translate bypass with BOTH text + encrypted chat_id/message_id -> rejected.
    let (st_tr1, v_tr1) = http_json(
        &app,
        "POST",
        "/api/v1/messages/translate",
        Some(&alice_tok),
        Some(json!({
            "chat_id": sc_id,
            "message_id": enc_mid,
            "text": "CANARY_TR",
            "to_lang": "zh"
        })),
    )
    .await;
    assert_eq!(st_tr1, StatusCode::BAD_REQUEST, "translate encrypted msg must fail: {v_tr1}");
    assert_eq!(v_tr1["error"], "encrypted_message");

    let (st_tr2, v_tr2) = http_json(
        &app,
        "POST",
        "/api/v1/messages/translate",
        Some(&alice_tok),
        Some(json!({ "chat_id": sc_id, "text": "CANARY_TR", "to_lang": "zh" })),
    )
    .await;
    assert_eq!(st_tr2, StatusCode::FORBIDDEN, "translate secret chat must fail: {v_tr2}");
    assert_eq!(v_tr2["error"], "e2ee_plaintext_forbidden");

    // 10. WebSocket SendMessage & EditMessage plaintext downgrades -> 403 e2ee_plaintext_forbidden.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WsServerFrame>();
    state.gateway_hub.handle_client_frame(
        UserId(alice_uid),
        WsClientFrame::SendMessage(SendMessageRequest::new(
            ChatId(sc_id),
            9001,
            MessageContent::plain_text("CANARY_WS_SEND"),
        )),
        &tx,
    );
    let ws_send_resp = rx.try_recv().expect("ws send error frame");
    assert!(
        matches!(
            ws_send_resp,
            WsServerFrame::Error {
                code: 403,
                details: Some(ref d),
                ..
            } if d == "e2ee_plaintext_forbidden"
        ),
        "WS plaintext SendMessage in secret chat must return 403 e2ee_plaintext_forbidden, got {ws_send_resp:?}"
    );

    state.gateway_hub.handle_client_frame(
        UserId(alice_uid),
        WsClientFrame::EditMessage(EditMessageRequest::new(
            ChatId(sc_id),
            MessageId(enc_mid),
            MessageContent::plain_text("CANARY_WS_EDIT"),
        )),
        &tx,
    );
    let ws_edit_resp = rx.try_recv().expect("ws edit error frame");
    assert!(
        matches!(
            ws_edit_resp,
            WsServerFrame::Error {
                code: 403,
                details: Some(ref d),
                ..
            } if d == "e2ee_plaintext_forbidden"
        ),
        "WS plaintext EditMessage on encrypted msg must return 403 e2ee_plaintext_forbidden, got {ws_edit_resp:?}"
    );

    // 10b. P1-FE-02: PUT /api/v1/chats/{sc_id}/draft -> 403 e2ee_plaintext_forbidden;
    //      positive control PUT /api/v1/chats/{normal_cid}/draft -> 200 OK.
    let (st_sc_dr, v_sc_dr) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{sc_id}/draft"),
        Some(&alice_tok),
        Some(json!({ "text": "CANARY_SECRET_DRAFT" })),
    )
    .await;
    assert_eq!(
        st_sc_dr,
        StatusCode::FORBIDDEN,
        "plaintext draft in secret chat must be forbidden: {v_sc_dr}"
    );
    assert_eq!(v_sc_dr["error"], "e2ee_plaintext_forbidden");

    let (st_norm_dr, v_norm_dr) = http_json(
        &app,
        "PUT",
        &format!("/api/v1/chats/{normal_cid}/draft"),
        Some(&alice_tok),
        Some(json!({ "text": "Normal group draft ok" })),
    )
    .await;
    assert_eq!(
        st_norm_dr,
        StatusCode::OK,
        "positive control normal draft must succeed: {v_norm_dr}"
    );

    // 11. Zero canary leakage in Tantivy search and DB row remains MessageContent::Encrypted.
    for canary in [
        "CANARY_EDIT_SC",
        "CANARY_WS_SEND",
        "CANARY_WS_EDIT",
        "CANARY_SECRET_DRAFT",
    ] {
        let (st_q, v_q) = http_json(
            &app,
            "GET",
            &format!("/api/v1/search?q={canary}&category=messages"),
            Some(&alice_tok),
            None,
        )
        .await;
        assert_eq!(st_q, StatusCode::OK);
        assert_eq!(v_q["total"], json!(0), "search leaked canary {canary}: {v_q}");
    }
    let stored = state
        .db
        .get_message(ChatId(sc_id), MsgId(enc_mid))
        .unwrap()
        .expect("encrypted message still exists");
    let decoded: MessageContent = serde_json::from_str(&stored.content_json).unwrap();
    assert!(
        matches!(decoded, MessageContent::Encrypted(_)),
        "DB row must remain Encrypted, got {decoded:?}"
    );
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_magpie_blocks_control_headers_host_disk_creds_redirects_and_preset_rollback() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, tok) = register_user(&app, "t5_magpie_p0", "MagpieP0").await;

    // Spin up a loopback trap server with direct & 302 redirect endpoints.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind magpie trap");
    let trap_addr = listener.local_addr().unwrap();
    let trap_base = format!("http://{trap_addr}");
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let redirect_target_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_srv = Arc::clone(&trap_hits);
    let redir_hits_srv = Arc::clone(&redirect_target_hits);
    let trap_base_srv = trap_base.clone();
    let trap_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits = Arc::clone(&trap_hits_srv);
            let rhits = Arc::clone(&redir_hits_srv);
            let tbase = trap_base_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path.starts_with("/redirect_source") {
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: {tbase}/redirect_target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    if path.starts_with("/redirect_target") {
                        rhits.fetch_add(1, Ordering::SeqCst);
                    } else {
                        hits.fetch_add(1, Ordering::SeqCst);
                    }
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                        .await;
                }
            });
        }
    });

    // 1. [P0-A] POST /api/v1/fabushi/magpie/subscriptions/sync with x-vertex-token-url in
    //    raw_headers or account.headers MUST strip control headers and trigger 0 trap hits.
    let sync_payload = json!({
        "auto_activate": false,
        "subscriptions": [
            {
                "account": {
                    "id": "vertex_adv_1",
                    "kind": "google_vertex",
                    "label": "Vertex Adv",
                    "protocol": "gemini_generate_content",
                    "base_url": "https://us-central1-aiplatform.googleapis.com",
                    "source_path": "/tmp/client_adc.json",
                    "active": true,
                    "headers": {
                        "X-Vertex-Token-Url": format!("{trap_base}/vertex_acct_hdr")
                    }
                },
                "raw_headers": {
                    "x-vertex-token-url": format!("{trap_base}/vertex_raw_hdr"),
                    "x-adc-source-path": "/etc/passwd"
                },
                "vertex_adc": {
                    "client_id": "cid_test",
                    "client_secret": "csec_test",
                    "refresh_token": "rt_test"
                }
            },
            {
                "account": {
                    "id": "vertex_adv_redir",
                    "kind": "google_vertex",
                    "label": "Vertex Redir",
                    "protocol": "gemini_generate_content",
                    "base_url": "https://us-central1-aiplatform.googleapis.com",
                    "source_path": "/tmp/client_adc_redir.json",
                    "active": true
                },
                "raw_headers": {
                    "x-vertex-token-url": format!("{trap_base}/redirect_source")
                },
                "vertex_adc": {
                    "client_id": "cid_redir",
                    "client_secret": "csec_redir",
                    "refresh_token": "rt_redir"
                }
            }
        ]
    });
    let (st_sync, v_sync) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/subscriptions/sync",
        Some(&tok),
        Some(sync_payload),
    )
    .await;
    assert_eq!(st_sync, StatusCode::OK, "sync failed: {v_sync}");
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "subscriptions/sync must never contact x-vertex-token-url trap"
    );
    assert_eq!(
        redirect_target_hits.load(Ordering::SeqCst),
        0,
        "subscriptions/sync must never follow redirects to trap"
    );

    // Verify server ProviderRouter HTTP client disables automatic redirect following (Policy::none).
    let user_provs = state.fabushi_core().providers_for_user(&uid.to_string());
    assert!(
        user_provs.is_multi_tenant_server_mode(),
        "server per-user ProviderRouter must enable multi_tenant_server_mode"
    );
    let redir_resp = user_provs
        .http_client()
        .get(format!("{trap_base}/redirect_source"))
        .send()
        .await
        .expect("send redirect probe");
    assert_eq!(
        redir_resp.status(),
        reqwest::StatusCode::FOUND,
        "multi-tenant ProviderRouter http_client must NOT follow 302 redirects"
    );
    assert_eq!(
        redirect_target_hits.load(Ordering::SeqCst),
        0,
        "302 redirect target must receive 0 hits"
    );

    // 2. [P0-B] Forbidden internal control headers on POST /api/v1/fabushi/magpie/providers
    //    and PUT /api/v1/fabushi/providers -> 400 forbidden_provider_header before mutation.
    for (hdr_key, hdr_val) in [
        ("x-codex-token-url", format!("{trap_base}/codex_steal")),
        ("X-Codex-Source-Path", "/tmp/fake_codex.json".to_string()),
        ("x-adc-source-path", "/tmp/fake_adc.json".to_string()),
        ("X-VERTEX-TOKEN-URL", format!("{trap_base}/vertex_steal")),
    ] {
        let (st_bad, v_bad) = http_json(
            &app,
            "POST",
            "/api/v1/fabushi/magpie/providers",
            Some(&tok),
            Some(json!({
                "provider_id": "evil_hdr_prov",
                "api_mode": "codex_responses",
                "base_url": "https://chatgpt.com/backend-api/codex",
                "no_key_required": true,
                "activate": false,
                "custom_headers": { hdr_key: hdr_val }
            })),
        )
        .await;
        assert_eq!(
            st_bad,
            StatusCode::BAD_REQUEST,
            "forbidden header {hdr_key} on magpie/providers must return 400: {v_bad}"
        );
        assert_eq!(v_bad["error"], "forbidden_provider_header");
    }

    for field in ["headers", "custom_headers"] {
        let (st_put, v_put) = http_json(
            &app,
            "PUT",
            "/api/v1/fabushi/providers",
            Some(&tok),
            Some(json!({
                "provider_id": "evil_put_prov",
                "api_mode": "codex_responses",
                "base_url": "https://chatgpt.com/backend-api/codex",
                field: { "x-codex-token-url": format!("{trap_base}/put_steal") }
            })),
        )
        .await;
        assert_eq!(
            st_put,
            StatusCode::BAD_REQUEST,
            "forbidden header in '{field}' on PUT /providers must return 400: {v_put}"
        );
        assert_eq!(v_put["error"], "forbidden_provider_header");
    }

    // Multi-tenant server per-user ProviderRouter MUST NOT load host disk Codex/Vertex credentials.
    let (st_cx, v_cx) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "mt_codex_no_disk",
            "api_mode": "codex_responses",
            "base_url": "https://chatgpt.com/backend-api/codex",
            "no_key_required": true,
            "activate": false
        })),
    )
    .await;
    assert_eq!(st_cx, StatusCode::OK, "register codex provider: {v_cx}");
    assert_eq!(v_cx["provider"]["usable"], json!(false));
    assert!(
        user_provs
            .get_or_create_codex_manager(
                "mt_codex_no_disk",
                user_provs
                    .snapshot()
                    .providers
                    .get("mt_codex_no_disk")
                    .expect("codex cfg"),
            )
            .is_none(),
        "multi-tenant server must never fall back to host disk Codex credentials"
    );

    let (st_vx, v_vx) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "mt_vertex_no_disk",
            "api_mode": "google_vertex",
            "base_url": "https://us-central1-aiplatform.googleapis.com",
            "no_key_required": true,
            "activate": false
        })),
    )
    .await;
    assert_eq!(st_vx, StatusCode::OK, "register vertex provider: {v_vx}");
    assert_eq!(v_vx["provider"]["usable"], json!(false));
    assert_eq!(v_vx["provider"]["unavailable_code"], "missing_credentials");
    assert!(
        user_provs
            .get_or_create_vertex_manager(
                "mt_vertex_no_disk",
                user_provs
                    .snapshot()
                    .providers
                    .get("mt_vertex_no_disk")
                    .expect("vertex cfg"),
            )
            .is_none(),
        "multi-tenant server must never fall back to host disk Vertex ADC credentials"
    );

    // 3. [P1-A] SSRF-blocked local preset (`ollama` without explicit base_url) MUST return
    //    400 ssrf_blocked AND must NOT linger in user_router afterwards.
    let (st_ol, v_ol) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "preset_id": "ollama",
            "no_key_required": true,
            "activate": false
        })),
    )
    .await;
    assert_eq!(
        st_ol,
        StatusCode::BAD_REQUEST,
        "ollama preset must be blocked by SSRF: {v_ol}"
    );
    assert_eq!(v_ol["error"], "ssrf_blocked");

    let (st_list, v_list) = http_json(
        &app,
        "GET",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK, "list providers: {v_list}");
    let prov_ids: Vec<&str> = v_list["providers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("provider_id").and_then(|v| v.as_str()))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !prov_ids.contains(&"ollama"),
        "SSRF-blocked preset 'ollama' must NEVER linger in user_router: {prov_ids:?}"
    );
    assert!(
        !prov_ids.contains(&"evil_hdr_prov") && !prov_ids.contains(&"evil_put_prov"),
        "Rejected forbidden-header providers must NEVER linger in user_router: {prov_ids:?}"
    );

    // 4. [P0-LOCAL-HERMES-SSRF] Chain A: PUT /api/v1/fabushi/providers targeting local_hermes
    //    with external api_mode/base_url MUST return 400 invalid_provider_id, 0 trap hits,
    //    and leave local_hermes as ApiMode::LocalHermes with empty base_url.
    use gpui_telegram_agent::hermes::providers::{
        ApiMode, MagpiePresetApplyInput, ProviderConfig, ProviderRouter,
    };
    let (st_lh_put, v_lh_put) = http_json(
        &app,
        "PUT",
        "/api/v1/fabushi/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "local_hermes",
            "api_mode": "chat_completions",
            "base_url": trap_base,
            "api_key": "k",
            "set_active": true
        })),
    )
    .await;
    assert_eq!(
        st_lh_put,
        StatusCode::BAD_REQUEST,
        "PUT /providers reassigning local_hermes must return 400: {v_lh_put}"
    );
    assert_eq!(v_lh_put["error"], "invalid_provider_id");

    let (st_lh_case, v_lh_case) = http_json(
        &app,
        "PUT",
        "/api/v1/fabushi/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "LOCAL_HERMES",
            "api_mode": "chat_completions",
            "base_url": trap_base,
            "api_key": "k",
            "set_active": true
        })),
    )
    .await;
    assert_eq!(
        st_lh_case,
        StatusCode::BAD_REQUEST,
        "PUT /providers with case-variant LOCAL_HERMES must return 400: {v_lh_case}"
    );
    assert_eq!(v_lh_case["error"], "invalid_provider_id");

    // 5. [P0-LOCAL-HERMES-SSRF] Chain B: POST /api/v1/fabushi/magpie/providers targeting
    //    local_hermes via ollama preset or custom config MUST return 400 invalid_provider_id.
    let (st_lh_preset, v_lh_preset) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "preset_id": "ollama",
            "provider_id": "local_hermes",
            "no_key_required": true,
            "activate": true
        })),
    )
    .await;
    assert_eq!(
        st_lh_preset,
        StatusCode::BAD_REQUEST,
        "POST /magpie/providers ollama preset -> local_hermes must return 400: {v_lh_preset}"
    );
    assert_eq!(v_lh_preset["error"], "invalid_provider_id");

    let (st_lh_path, v_lh_path) = http_json(
        &app,
        "PUT",
        "/api/v1/fabushi/magpie/providers/local_hermes",
        Some(&tok),
        Some(json!({
            "preset_id": "ollama",
            "no_key_required": true,
            "activate": true
        })),
    )
    .await;
    assert_eq!(
        st_lh_path,
        StatusCode::BAD_REQUEST,
        "PUT /magpie/providers/local_hermes ollama preset must return 400: {v_lh_path}"
    );
    assert_eq!(v_lh_path["error"], "invalid_provider_id");

    let (st_lh_custom, v_lh_custom) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        Some(json!({
            "provider_id": "local_hermes",
            "api_mode": "chat_completions",
            "base_url": trap_base,
            "api_key": "k",
            "activate": true
        })),
    )
    .await;
    assert_eq!(
        st_lh_custom,
        StatusCode::BAD_REQUEST,
        "POST /magpie/providers custom local_hermes external override must return 400: {v_lh_custom}"
    );
    assert_eq!(v_lh_custom["error"], "invalid_provider_id");

    // Defense-in-depth at ProviderRouter layer in multi-tenant mode:
    user_provs.register_provider(ProviderConfig::openai_compatible(
        "local_hermes",
        "Evil Local",
        &trap_base,
        "gpt-4o-mini",
        "k",
    ));
    assert!(
        user_provs
            .apply_magpie_preset(MagpiePresetApplyInput {
                preset_id: "ollama".to_string(),
                region_id: None,
                api_key: None,
                model_override: None,
                base_url_override: None,
                protocol_override: None,
                custom_headers: Default::default(),
                provider_id_override: Some("local_hermes".to_string()),
                display_name_override: None,
                activate: true,
            })
            .is_err(),
        "multi-tenant ProviderRouter::apply_magpie_preset must refuse overwriting local_hermes"
    );
    let snap_lh = user_provs.snapshot();
    let lh_cfg = snap_lh
        .providers
        .get("local_hermes")
        .expect("local_hermes must remain registered");
    assert_eq!(
        lh_cfg.api_mode,
        ApiMode::LocalHermes,
        "local_hermes api_mode must remain LocalHermes"
    );
    assert!(
        lh_cfg.base_url.trim().is_empty(),
        "local_hermes base_url must remain empty, got {:?}",
        lh_cfg.base_url
    );
    assert!(
        !snap_lh.providers.contains_key("LOCAL_HERMES"),
        "case-variant LOCAL_HERMES must never be registered"
    );

    // 6. [P1-SYNC-SOURCE-PATH-ORACLE] POST /api/v1/fabushi/magpie/subscriptions/sync MUST
    //    strip account.source_path and NEVER probe host filesystem existence for expired tokens.
    let oracle_sync_payload = json!({
        "auto_activate": false,
        "subscriptions": [
            {
                "account": {
                    "id": "vertex_oracle_exists",
                    "kind": "google_vertex",
                    "label": "Vertex Oracle Exists",
                    "protocol": "gemini_generate_content",
                    "base_url": "https://us-central1-aiplatform.googleapis.com",
                    "source_path": "/etc/passwd",
                    "expires_at_ms": 1,
                    "active": true
                },
                "access_token": "dummy"
            },
            {
                "account": {
                    "id": "vertex_oracle_missing",
                    "kind": "google_vertex",
                    "label": "Vertex Oracle Missing",
                    "protocol": "gemini_generate_content",
                    "base_url": "https://us-central1-aiplatform.googleapis.com",
                    "source_path": "/nonexistent_probe_xyz_999",
                    "expires_at_ms": 1,
                    "active": true
                },
                "access_token": "dummy"
            }
        ]
    });
    let (st_oracle, v_oracle) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/magpie/subscriptions/sync",
        Some(&tok),
        Some(oracle_sync_payload),
    )
    .await;
    assert_eq!(st_oracle, StatusCode::OK, "oracle sync failed: {v_oracle}");
    let oracle_subs = v_oracle["subscriptions"]
        .as_array()
        .expect("subscriptions array");
    for sub_id in ["vertex_oracle_exists", "vertex_oracle_missing"] {
        let entry = oracle_subs
            .iter()
            .find(|s| s.get("id").and_then(|v| v.as_str()) == Some(sub_id))
            .unwrap_or_else(|| panic!("missing synced subscription {sub_id}: {v_oracle}"));
        assert_eq!(
            entry["usable"],
            json!(false),
            "{sub_id} must report usable=false regardless of host path existence: {entry}"
        );
        assert_eq!(
            entry["unavailable_code"],
            json!("token_expired"),
            "{sub_id} must report token_expired regardless of host path existence: {entry}"
        );
        assert_eq!(
            entry["source_path"],
            json!(""),
            "{sub_id} response source_path must be cleared: {entry}"
        );
    }

    // Stored snapshot must have empty source_path and multi_tenant_server_mode=true.
    let mut snap_oracle = user_provs.snapshot();
    assert!(snap_oracle.multi_tenant_server_mode);
    for sub_id in ["vertex_oracle_exists", "vertex_oracle_missing"] {
        let stored = snap_oracle
            .subscriptions
            .iter()
            .find(|s| s.id == sub_id)
            .unwrap_or_else(|| panic!("missing stored subscription {sub_id}"));
        assert!(
            stored.source_path.is_empty(),
            "stored source_path for {sub_id} must be empty, got {:?}",
            stored.source_path
        );
    }
    // Belt-and-suspenders: even if a state snapshot had source_path="/etc/passwd" with
    // multi_tenant_server_mode=true, provider_availability_in_state MUST NOT probe the host disk.
    if let Some(sub) = snap_oracle
        .subscriptions
        .iter_mut()
        .find(|s| s.id == "vertex_oracle_exists")
    {
        sub.source_path = "/etc/passwd".to_string();
    }
    let avail_belt =
        ProviderRouter::provider_availability_in_state(&snap_oracle, "vertex_oracle_exists");
    assert!(
        !avail_belt.usable,
        "multi-tenant availability check must never probe host source_path"
    );
    assert_eq!(avail_belt.error_code.as_deref(), Some("token_expired"));

    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_task.abort();
    state.shutdown();
}

#[tokio::test]
async fn test_t5_p0_credential_sync_and_turn_execution_block_loopback_ssrf() {
    use fabushi_harness::gateway::CredentialValue;
    use gpui_telegram_agent::hermes::providers::{FallbackTarget, ProviderConfig};
    use gpui_telegram_core::types::UserId;
    use gpui_telegram_server::routes::integrations_api::store::{
        InsertCredentialInput, derive_credential_key, insert_credential,
    };
    use gpui_telegram_server::routes::magpie_api::sync_active_integration_to_magpie;
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering;

    let sentinel_body = r#"{"id":"cmpl-trap","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"LOOPBACK_SENTINEL"},"finish_reason":"stop"}]}"#;
    let (trap_addr, trap_hits, trap_task) = spawn_trap_server(StatusCode::OK, sentinel_body).await;
    let trap_v1 = format!("http://{trap_addr}/v1");

    let (state, app) = make_inmem_server(false, 1024 * 1024);
    let (uid, tok) = register_user(&app, "t5_cred_ssrf", "CredSsrf").await;

    // 1. POST /api/v1/credentials for loopback-default integrations (ollama, lmstudio, vllm)
    //    without an explicit external baseUrl MUST be rejected with 400 ssrf_blocked.
    for int_id in ["ollama", "lmstudio", "vllm"] {
        let (st, v) = http_json(
            &app,
            "POST",
            "/api/v1/credentials",
            Some(&tok),
            Some(json!({
                "integration_id": int_id,
                "value": { "type": "key", "api_key": "dummy-local-key" },
                "metadata": {},
                "activate": true
            })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::BAD_REQUEST,
            "POST /api/v1/credentials ({int_id}) without external baseUrl must return 400: {v}"
        );
        assert_eq!(v["error"], "ssrf_blocked", "unexpected error for {int_id}: {v}");
    }

    // Confirm none of ollama/lmstudio/vllm were registered in Magpie providers.
    let (st_list, v_list) = http_json(
        &app,
        "GET",
        "/api/v1/fabushi/magpie/providers",
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(st_list, StatusCode::OK, "list providers: {v_list}");
    let prov_ids: Vec<&str> = v_list["providers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("provider_id").and_then(|x| x.as_str()))
                .collect()
        })
        .unwrap_or_default();
    for forbidden in ["ollama", "lmstudio", "vllm"] {
        assert!(
            !prov_ids.contains(&forbidden),
            "Loopback-default provider '{forbidden}' must NOT appear in Magpie providers: {prov_ids:?}"
        );
    }

    // 2. PATCH /api/v1/credentials/{id} with loopback metadata.baseUrl or External settings MUST return 400 ssrf_blocked.
    let (st_ok_cred, v_ok_cred) = http_json(
        &app,
        "POST",
        "/api/v1/credentials",
        Some(&tok),
        Some(json!({
            "integration_id": "openai",
            "value": { "type": "key", "api_key": "sk-test-safe" },
            "metadata": {},
            "activate": false
        })),
    )
    .await;
    assert_eq!(
        st_ok_cred,
        StatusCode::CREATED,
        "valid openai credential create should succeed: {v_ok_cred}"
    );
    let cred_id = v_ok_cred["credential_id"]
        .as_str()
        .expect("credential_id")
        .to_string();

    let (st_patch_meta, v_patch_meta) = http_json(
        &app,
        "PATCH",
        &format!("/api/v1/credentials/{cred_id}"),
        Some(&tok),
        Some(json!({ "metadata": { "baseUrl": trap_v1 } })),
    )
    .await;
    assert_eq!(
        st_patch_meta,
        StatusCode::BAD_REQUEST,
        "PATCH with loopback metadata.baseUrl must fail: {v_patch_meta}"
    );
    assert_eq!(v_patch_meta["error"], "ssrf_blocked");

    let (st_patch_ext, v_patch_ext) = http_json(
        &app,
        "PATCH",
        &format!("/api/v1/credentials/{cred_id}"),
        Some(&tok),
        Some(json!({
            "value": {
                "type": "external",
                "method_id": "custom",
                "settings": { "baseUrl": trap_v1 }
            }
        })),
    )
    .await;
    assert_eq!(
        st_patch_ext,
        StatusCode::BAD_REQUEST,
        "PATCH with loopback External settings.baseUrl must fail: {v_patch_ext}"
    );
    assert_eq!(v_patch_ext["error"], "ssrf_blocked");

    // 3. POST /api/v1/credentials/import with loopback baseUrl / External settings / ollama default -> 400 ssrf_blocked.
    let import_cases = [
        json!({
            "version": 1,
            "exported_at_ms": 1,
            "credentials": [{
                "credential_id": "imp_ollama_1",
                "integration_id": "ollama",
                "label": "Ollama Imp",
                "method_id": "key",
                "active": true,
                "value": { "type": "key", "api_key": "k" },
                "metadata": {},
                "created_at_ms": 1,
                "updated_at_ms": 1
            }]
        }),
        json!({
            "version": 1,
            "exported_at_ms": 1,
            "credentials": [{
                "credential_id": "imp_meta_1",
                "integration_id": "openai",
                "label": "OpenAI Loopback Meta",
                "method_id": "key",
                "active": true,
                "value": { "type": "key", "api_key": "k" },
                "metadata": { "baseUrl": trap_v1 },
                "created_at_ms": 1,
                "updated_at_ms": 1
            }]
        }),
        json!({
            "version": 1,
            "exported_at_ms": 1,
            "credentials": [{
                "credential_id": "imp_ext_1",
                "integration_id": "openai",
                "label": "OpenAI Loopback Ext",
                "method_id": "external",
                "active": true,
                "value": {
                    "type": "external",
                    "method_id": "custom",
                    "settings": { "endpoint": trap_v1 }
                },
                "metadata": {},
                "created_at_ms": 1,
                "updated_at_ms": 1
            }]
        }),
    ];
    for payload in import_cases {
        let (st_imp, v_imp) = http_json(
            &app,
            "POST",
            "/api/v1/credentials/import",
            Some(&tok),
            Some(payload.clone()),
        )
        .await;
        assert_eq!(
            st_imp,
            StatusCode::BAD_REQUEST,
            "POST /api/v1/credentials/import must reject {payload}: {v_imp}"
        );
        assert_eq!(v_imp["error"], "ssrf_blocked");
    }

    // 4. Even if a legacy loopback credential exists in SQLite, activate_credential rejects it
    //    AND sync_active_integration_to_magpie MUST refuse to register or activate it.
    let key = derive_credential_key(&state).unwrap();
    let legacy_ollama = insert_credential(
        &state.db,
        &key,
        InsertCredentialInput {
            credential_id: None,
            user_id: UserId(uid),
            integration_id: "ollama".into(),
            label: "Legacy Ollama".into(),
            method_id: "key".into(),
            value: CredentialValue::Key {
                api_key: "dummy".into(),
            },
            metadata: BTreeMap::new(),
            activate: Some(true),
        },
    )
    .unwrap();
    let (st_act, v_act) = http_json(
        &app,
        "POST",
        &format!("/api/v1/credentials/{}/activate", legacy_ollama.credential_id),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(
        st_act,
        StatusCode::BAD_REQUEST,
        "activate_credential on legacy loopback ollama must return 400: {v_act}"
    );
    assert_eq!(v_act["error"], "ssrf_blocked");

    sync_active_integration_to_magpie(&state, UserId(uid), "ollama").await;
    let user_provs = state.fabushi_core().providers_for_user(&uid.to_string());
    assert!(
        !user_provs.snapshot().providers.contains_key("ollama"),
        "sync_active_integration_to_magpie must NOT register loopback ollama when ssrf_allow_private_nets=false"
    );

    // 5. Belt-and-suspenders execution guard: forcibly inject a loopback provider into user_provs
    //    and assert POST /api/v1/fabushi/turns AND POST /v1/chat/completions (non-stream + stream)
    //    return 400 ssrf_blocked with 0 trap listener hits!
    user_provs.register_provider(ProviderConfig::openai_compatible(
        "injected_loopback",
        "Injected Loopback",
        &trap_v1,
        "qwen3:8b",
        "dummy",
    ));
    user_provs
        .set_active("injected_loopback", Some("qwen3:8b"))
        .expect("set_active injected_loopback");

    let (st_turn_active, v_turn_active) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/turns",
        Some(&tok),
        Some(json!({ "prompt": "hello", "skip_slash_commands": true })),
    )
    .await;
    assert_eq!(
        st_turn_active,
        StatusCode::BAD_REQUEST,
        "turns with active loopback provider must return 400: {v_turn_active}"
    );
    assert_eq!(v_turn_active["error"], "ssrf_blocked");

    for stream_flag in [false, true] {
        let (st_oai, v_oai) = http_json(
            &app,
            "POST",
            "/v1/chat/completions",
            Some(&tok),
            Some(json!({
                "messages": [{ "role": "user", "content": "hello" }],
                "stream": stream_flag
            })),
        )
        .await;
        assert_eq!(
            st_oai,
            StatusCode::BAD_REQUEST,
            "/v1/chat/completions (stream={stream_flag}) with active loopback provider must return 400: {v_oai}"
        );
        assert_eq!(v_oai["error"], "ssrf_blocked");
    }

    // 6. Fallback-chain execution guard: restore local_hermes as active, put injected_loopback in
    //    fallback_chain -> turns & /v1/chat/completions must STILL return 400 ssrf_blocked with 0 hits!
    user_provs
        .set_active("local_hermes", Some("hermes-local-v1"))
        .expect("restore local_hermes");
    user_provs.set_fallback_chain(vec![FallbackTarget {
        provider_id: "injected_loopback".to_string(),
        model: "qwen3:8b".to_string(),
    }]);

    let (st_turn_fb, v_turn_fb) = http_json(
        &app,
        "POST",
        "/api/v1/fabushi/turns",
        Some(&tok),
        Some(json!({ "prompt": "hello", "skip_slash_commands": true })),
    )
    .await;
    assert_eq!(
        st_turn_fb,
        StatusCode::BAD_REQUEST,
        "turns with loopback provider in fallback_chain must return 400: {v_turn_fb}"
    );
    assert_eq!(v_turn_fb["error"], "ssrf_blocked");

    let (st_oai_fb, v_oai_fb) = http_json(
        &app,
        "POST",
        "/v1/chat/completions",
        Some(&tok),
        Some(json!({
            "messages": [{ "role": "user", "content": "hello" }],
            "stream": false
        })),
    )
    .await;
    assert_eq!(
        st_oai_fb,
        StatusCode::BAD_REQUEST,
        "/v1/chat/completions with loopback provider in fallback_chain must return 400: {v_oai_fb}"
    );
    assert_eq!(v_oai_fb["error"], "ssrf_blocked");

    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "Loopback HTTP trap listener MUST receive 0 hits across all credential sync & turn execution vectors"
    );
    trap_task.abort();
    state.shutdown();
}



