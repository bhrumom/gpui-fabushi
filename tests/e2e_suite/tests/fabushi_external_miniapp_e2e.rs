//! End-to-End Integration Test for v1.5.0 Two-Server + In-Process MiniApp Architecture:
//!
//! Server A (`gpui_telegram_server`) on ephemeral port A + own SQLite DB (`im_server.db`):
//!   - Has ZERO `fabushi_%` tables in `im_server.db` (mounted miniapp storage uses its own DB)
//!   - Serves `/.well-known/jwks.json`, ES256 `auth/init-data`, Dual-Rail Stars/Fiat payments,
//!     legacy HMAC `initData` launch, Bot HTTP API (`/bot{token}/...`), and mounted
//!     `/api/v1/fabushi-miniapp/*` routes
//!
//! Server B (standalone `fabushi_miniapp::web_server`) on ephemeral port B + own SQLite DB:
//!   - Serves HTML/WASM/assets + `/js/telegram-web-app.js` proxy
//!   - Verifies ES256 `init_data` over HTTP against Server A's `/.well-known/jwks.json`
//!     and verified legacy `X-Telegram-Init-Data` via `HttpFabushiPlatformBridge`
//!   - Streams real multi-chunk binary payloads (`POST /broadcast/sessions` -> `PUT /chunks/{idx}`
//!     -> `POST /commit`) with SHA-256 verification and disables legacy fake `/transfer` (410),
//!     free-VIP `/membership` (403), and canned `/ai-chat` (503 when unconfigured)
//!   - Delivers Bot API DM receipts to the verified `host_user_id`.

use fabushi_miniapp::storage;
use fabushi_miniapp::web_server::{build_router, FabushiServerConfig, FabushiServerState};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_contracts::{AllowSendMessageResponse, MiniAppLaunchContext};
use gpui_telegram_server::{build_router_with_state, config::ServerConfig, server::AppState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn sha256_lower_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn resolve_publish_cli_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let bin_name = if cfg!(windows) {
        "publish_fabushi_miniapp.exe"
    } else {
        "publish_fabushi_miniapp"
    };
    let mut searched = Vec::new();
    for ancestor in exe.ancestors().skip(1).take(6) {
        let cand = ancestor.join(bin_name);
        if cand.is_file() {
            return cand;
        }
        searched.push(cand);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace_root) = manifest_dir.parent().and_then(|p| p.parent()) {
        for profile in ["debug", "release"] {
            let cand = workspace_root.join("target").join(profile).join(bin_name);
            if cand.is_file() {
                return cand;
            }
            searched.push(cand);
        }
    }
    panic!(
        "publish_fabushi_miniapp binary not found (checked {:?}); run `cargo build -p fabushi_miniapp --features server --bin publish_fabushi_miniapp` first",
        searched
    );
}

fn count_fabushi_tables_in_im_db(state: &AppState) -> i64 {
    state
        .db
        .pool()
        .with_reader(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name LIKE 'fabushi_%'",
                    [],
                    |row| row.get(0),
                )
                .expect("query sqlite_master");
            Ok(count)
        })
        .expect("with_reader")
}

async fn fetch_chat_messages(
    client: &reqwest::Client,
    im_base_url: &str,
    token: &str,
    chat_id: i64,
) -> Vec<Value> {
    let resp = client
        .get(format!("{im_base_url}/api/v1/chats/{chat_id}/messages?limit=100"))
        .bearer_auth(token)
        .send()
        .await
        .expect("GET chat messages");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let val: Value = resp.json().await.expect("parse chat messages json");
    val["messages"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn external_fabushi_miniapp_e2e_with_two_servers_and_bot_api_receipts() {
    // 1. Boot clean IM server (Server A) on ephemeral TCP port
    let im_dir = TempDir::new().expect("create IM temp dir");
    let im_db_path = im_dir.path().join("im_server.db");
    let media_dir = im_dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");

    let mut im_cfg = ServerConfig::default();
    im_cfg.database_url = format!("sqlite://{}", im_db_path.display());
    im_cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    im_cfg.host = "127.0.0.1".to_string();
    im_cfg.port = 0;

    let im_state = Arc::new(AppState::try_new(im_cfg).expect("boot AppState"));
    assert_eq!(
        count_fabushi_tables_in_im_db(&im_state),
        0,
        "clean IM server SQLite DB must contain zero fabushi_* tables"
    );

    let im_router = build_router_with_state(im_state.clone());
    let im_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind IM listener");
    let im_addr = im_listener.local_addr().expect("IM local_addr");
    let im_base_url = format!("http://{im_addr}");
    let _im_handle = tokio::spawn(async move {
        axum::serve(im_listener, im_router)
            .await
            .expect("serve IM router");
    });

    // 2. Bind external Mini App server port (Server B) so publisher CLI knows exact URL
    let ext_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind external miniapp listener");
    let ext_addr = ext_listener.local_addr().expect("ext local_addr");
    let ext_base_url = format!("http://{ext_addr}");

    // 3. Invoke `publish_fabushi_miniapp` CLI (--skip-miniapp-health-check initially) to register bot & extract bot_token
    let ext_dir = TempDir::new().expect("create external fabushi temp dir");
    let token_path = ext_dir.path().join("fabushi_bot_token.txt");
    let cli_bin = resolve_publish_cli_binary();

    let pub1 = tokio::process::Command::new(&cli_bin)
        .arg("--server-url")
        .arg(&im_base_url)
        .arg("--miniapp-url")
        .arg(&ext_base_url)
        .arg("--write-bot-token")
        .arg(&token_path)
        .arg("--skip-miniapp-health-check")
        .output()
        .await
        .expect("spawn publish_fabushi_miniapp (pass 1)");
    assert!(
        pub1.status.success(),
        "publish_fabushi_miniapp pass 1 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&pub1.stdout),
        String::from_utf8_lossy(&pub1.stderr)
    );

    let bot_token = std::fs::read_to_string(&token_path)
        .expect("read written bot_token")
        .trim()
        .to_string();
    assert!(
        bot_token.contains(':'),
        "expected standard Bot API token format, got: {bot_token}"
    );

    // 4. Boot standalone external `fabushi_miniapp_server` (Server B) with its own SQLite DB
    let ext_db_path = ext_dir.path().join("fabushi.db");
    let ext_state = Arc::new(
        FabushiServerState::open(FabushiServerConfig {
            im_server_url: im_base_url.clone(),
            bot_token: bot_token.clone(),
            bot_username: "fabushi_bot".to_string(),
            short_name: "fabushi".to_string(),
            db_path: ext_db_path,
            app_secret: None,
            session_secret: None,
            relay_nodes_json: None,
            ai_base_url: None,
            ai_api_key: None,
            ai_model: None,
        })
        .expect("open FabushiServerState"),
    );
    let ext_router = build_router(ext_state.clone());
    let _ext_handle = tokio::spawn(async move {
        axum::serve(ext_listener, ext_router)
            .await
            .expect("serve external fabushi miniapp");
    });

    // 5. Re-run `publish_fabushi_miniapp` WITHOUT `--skip-miniapp-health-check` to test idempotency + live health checks
    let pub2 = tokio::process::Command::new(&cli_bin)
        .arg("--server-url")
        .arg(&im_base_url)
        .arg("--miniapp-url")
        .arg(&ext_base_url)
        .output()
        .await
        .expect("spawn publish_fabushi_miniapp (pass 2)");
    assert!(
        pub2.status.success(),
        "publish_fabushi_miniapp pass 2 failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&pub2.stdout),
        String::from_utf8_lossy(&pub2.stderr)
    );

    // 6. Verify static, proxy & node endpoints on external Mini App server
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .expect("build reqwest client");

    let health_resp = client
        .get(format!("{ext_base_url}/health"))
        .send()
        .await
        .expect("GET /health");
    assert_eq!(health_resp.status(), reqwest::StatusCode::OK);
    let health_val: Value = health_resp.json().await.unwrap();
    assert_eq!(health_val["ok"], true);
    assert_eq!(health_val["service"], "fabushi_miniapp_server");

    let nodes_resp = client
        .get(format!("{ext_base_url}/api/v1/fabushi-miniapp/nodes"))
        .send()
        .await
        .expect("GET /nodes");
    assert_eq!(nodes_resp.status(), reqwest::StatusCode::OK);
    let nodes_val: Value = nodes_resp.json().await.unwrap();
    assert_eq!(nodes_val["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(nodes_val["nodes"][0]["id"], "primary");

    let index_resp = client
        .get(format!("{ext_base_url}/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(index_resp.status(), reqwest::StatusCode::OK);
    let index_html = index_resp.text().await.unwrap();
    assert!(index_html.contains("navigator.modelContext"));

    let sdk_resp = client
        .get(format!("{ext_base_url}/js/telegram-web-app.js"))
        .send()
        .await
        .expect("GET /js/telegram-web-app.js");
    assert_eq!(sdk_resp.status(), reqwest::StatusCode::OK);
    let sdk_js = sdk_resp.text().await.unwrap();
    assert!(sdk_js.contains("Telegram.WebApp"));
    assert!(sdk_js.contains("navigator.modelContext"));

    let wasm_resp = client
        .get(format!("{ext_base_url}/api/v1/fabushi-miniapp/app.wasm"))
        .send()
        .await
        .expect("GET app.wasm");
    assert_eq!(wasm_resp.status(), reqwest::StatusCode::OK);
    let wasm_bytes = wasm_resp.bytes().await.unwrap();
    assert!(wasm_bytes.starts_with(b"\0asm"));

    let asset_resp = client
        .get(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/assets/earth_texture.jpg"
        ))
        .send()
        .await
        .expect("GET earth_texture.jpg");
    assert_eq!(asset_resp.status(), reqwest::StatusCode::OK);
    assert!(!asset_resp.bytes().await.unwrap().is_empty());

    // 7. Register end user on IM server, discover `@fabushi_bot/fabushi`, and launch to get signed initData
    let reg_resp = client
        .post(format!("{im_base_url}/api/v1/auth/register"))
        .json(&json!({
            "username": "dharma_seeker",
            "password": "SeekerStrongPassword!2026",
            "first_name": "Dharma",
            "last_name": "Seeker",
            "device_name": "ExternalE2ETest"
        }))
        .send()
        .await
        .expect("register end user");
    assert_eq!(reg_resp.status(), reqwest::StatusCode::CREATED);
    let reg_val: Value = reg_resp.json().await.unwrap();
    let end_uid = reg_val["user_id"].as_u64().expect("end_uid");
    let end_token = reg_val["token"].as_str().expect("end_token").to_string();

    let catalog_resp = client
        .get(format!("{im_base_url}/api/v1/miniapps?q=fabushi"))
        .bearer_auth(&end_token)
        .send()
        .await
        .expect("GET /api/v1/miniapps");
    assert_eq!(catalog_resp.status(), reqwest::StatusCode::OK);
    let catalog_val: Value = catalog_resp.json().await.unwrap();
    let apps = catalog_val["apps"].as_array().expect("apps array");
    let fabushi_entry = apps
        .iter()
        .find(|a| {
            a["bot_username"].as_str() == Some("fabushi_bot")
                && a["short_name"].as_str() == Some("fabushi")
        })
        .expect("@fabushi_bot/fabushi in catalog");
    assert_eq!(
        fabushi_entry["web_url"].as_str(),
        Some(ext_base_url.as_str()),
        "IM catalog must point to external fabushi_miniapp_server URL"
    );

    let launch_resp = client
        .post(format!(
            "{im_base_url}/api/v1/miniapps/fabushi_bot/fabushi/launch"
        ))
        .bearer_auth(&end_token)
        .json(&json!({}))
        .send()
        .await
        .expect("launch miniapp");
    assert_eq!(launch_resp.status(), reqwest::StatusCode::OK);
    let launch_ctx: MiniAppLaunchContext = launch_resp.json().await.expect("parse launch context");
    let init_data = launch_ctx.init_data.raw_query_string.clone();
    let bot_id = launch_ctx.companion_bot.bot_user_id;
    assert_eq!(launch_ctx.app.web_url, ext_base_url);
    assert!(!init_data.is_empty());

    // 8. Unauthenticated /bootstrap is honest (authenticated=false, zero fake seeds);
    //    protected endpoints reject missing/tampered credentials with 401.
    let unauth_boot = client
        .get(format!("{ext_base_url}/api/v1/fabushi-miniapp/bootstrap"))
        .send()
        .await
        .expect("unauthenticated bootstrap");
    assert_eq!(unauth_boot.status(), reqwest::StatusCode::OK);
    let unauth_boot_val: Value = unauth_boot.json().await.unwrap();
    assert_eq!(unauth_boot_val["authenticated"], false);
    assert_eq!(unauth_boot_val["leaderboard"].as_array().unwrap().len(), 0);
    assert_eq!(unauth_boot_val["online_global_sending_count"], 0);

    let unauth_profile = client
        .get(format!("{ext_base_url}/api/v1/fabushi-miniapp/profile"))
        .send()
        .await
        .expect("profile without auth");
    assert_eq!(unauth_profile.status(), reqwest::StatusCode::UNAUTHORIZED);

    let tampered_init = format!("{init_data}&tamper=1");
    let bad_auth_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/auth/session"))
        .json(&json!({ "legacy_webapp_init_data": tampered_init }))
        .send()
        .await
        .expect("auth/session with tampered initData");
    assert_eq!(bad_auth_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 8b. Two-server ES256 JWKS auth: Server A mints ES256 init_data -> Server B verifies against Server A's /.well-known/jwks.json!
    let es256_mint = client
        .post(format!(
            "{im_base_url}/api/v1/fabushi/apps/com.fabushi.global-dharma/auth/init-data"
        ))
        .bearer_auth(&end_token)
        .json(&json!({}))
        .send()
        .await
        .expect("mint ES256 init_data on Server A");
    assert_eq!(es256_mint.status(), reqwest::StatusCode::OK);
    let es256_mint_val: Value = es256_mint.json().await.unwrap();
    let es256_init_data = es256_mint_val["init_data"]
        .as_str()
        .expect("ES256 init_data")
        .to_string();

    let es256_sess_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/auth/session"))
        .json(&json!({ "init_data": &es256_init_data }))
        .send()
        .await
        .expect("exchange ES256 init_data on Server B");
    assert_eq!(es256_sess_resp.status(), reqwest::StatusCode::OK);
    let es256_sess_val: Value = es256_sess_resp.json().await.unwrap();
    assert_eq!(es256_sess_val["authenticated"], true);
    let es256_token = es256_sess_val["session_token"]
        .as_str()
        .expect("fbms_ session token")
        .to_string();
    assert!(es256_token.starts_with("fbms_"));

    // 9. Authenticated calls with valid signed X-Telegram-Init-Data (delegated through bridge)
    let boot_resp = client
        .get(format!("{ext_base_url}/api/v1/fabushi-miniapp/bootstrap"))
        .header("X-Telegram-Init-Data", &init_data)
        .send()
        .await
        .expect("GET bootstrap");
    assert_eq!(boot_resp.status(), reqwest::StatusCode::OK);
    let boot_val: Value = boot_resp.json().await.unwrap();
    assert_eq!(boot_val["authenticated"], true);
    assert_eq!(boot_val["payload"]["type"], "bootstrap");
    assert_eq!(boot_val["profile"]["username"], "dharma_seeker");
    let local_ext_uid = boot_val["profile"]["user_id"].as_i64().expect("local ext user_id");

    // Grant DM write permission via IM server
    let allow_resp_raw = client
        .post(format!(
            "{im_base_url}/api/v1/bots/{bot_id}/allow-send-message"
        ))
        .bearer_auth(&end_token)
        .json(&json!({}))
        .send()
        .await
        .expect("POST allow-send-message");
    assert_eq!(allow_resp_raw.status(), reqwest::StatusCode::OK);
    let allow_resp: AllowSendMessageResponse = allow_resp_raw.json().await.unwrap();
    let dm_chat_id = allow_resp.chat_id;
    let baseline_msgs = fetch_chat_messages(&client, &im_base_url, &end_token, dm_chat_id).await;
    let baseline_count = baseline_msgs.len();

    // 9a. Legacy blind POST /transfer is disabled (410 Gone)
    let legacy_tx_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/transfer"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "content_title": "心经",
            "bytes_sent": 999_999
        }))
        .send()
        .await
        .expect("POST legacy transfer");
    assert_eq!(legacy_tx_resp.status(), reqwest::StatusCode::GONE);

    // 9b. Real multi-chunk binary streaming broadcast with SHA-256 verification
    let chunk0 = vec![0x31u8; 512 * 1024];
    let chunk1 = vec![0x77u8; 64 * 1024];
    let mut full_bytes = Vec::with_capacity(chunk0.len() + chunk1.len());
    full_bytes.extend_from_slice(&chunk0);
    full_bytes.extend_from_slice(&chunk1);
    let full_sha = sha256_lower_hex(&full_bytes);
    let total_bytes = full_bytes.len() as u64;

    let start_bc = client
        .post(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/broadcast/sessions"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "content_title": "demo_dharma_video.mp4",
            "content_kind": "本机文件",
            "target_countries": ["CN", "JP"],
            "total_bytes": total_bytes,
            "expected_sha256": &full_sha,
            "mime_type": "video/mp4"
        }))
        .send()
        .await
        .expect("POST broadcast/sessions");
    assert_eq!(start_bc.status(), reqwest::StatusCode::OK);
    let start_bc_val: Value = start_bc.json().await.unwrap();
    let session_id = start_bc_val["session_id"].as_str().unwrap().to_string();
    assert_eq!(start_bc_val["total_chunks"], 2);

    // Bad chunk SHA-256 is rejected with 400
    let bad_chunk_resp = client
        .put(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/0"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .header("X-Chunk-Sha256", "0".repeat(64))
        .body(chunk0.clone())
        .send()
        .await
        .expect("PUT bad chunk");
    assert_eq!(bad_chunk_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // Valid chunks 0 & 1
    let c0_resp = client
        .put(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/0"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .header("X-Chunk-Sha256", sha256_lower_hex(&chunk0))
        .body(chunk0)
        .send()
        .await
        .expect("PUT chunk 0");
    assert_eq!(c0_resp.status(), reqwest::StatusCode::OK);

    let c1_resp = client
        .put(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/chunks/1"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .header("X-Chunk-Sha256", sha256_lower_hex(&chunk1))
        .body(chunk1)
        .send()
        .await
        .expect("PUT chunk 1");
    assert_eq!(c1_resp.status(), reqwest::StatusCode::OK);

    let commit_resp = client
        .post(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/broadcast/sessions/{session_id}/commit"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({ "expected_sha256": &full_sha }))
        .send()
        .await
        .expect("POST commit");
    assert_eq!(commit_resp.status(), reqwest::StatusCode::OK);
    let commit_val: Value = commit_resp.json().await.unwrap();
    assert_eq!(commit_val["receipt"]["verified_bytes"], total_bytes);
    assert_eq!(commit_val["receipt"]["sha256"], full_sha);
    assert_eq!(commit_val["total_transfer_bytes"], total_bytes);
    assert_eq!(commit_val["total_transfer_count"], 1);

    // 9c. Verified agent-action sutra send delivers real Bot API DM receipt to `host_user_id`
    let agent_send = client
        .post(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/agent-action"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "tool": "fabushi_send_dharma",
            "arguments": { "sutra": "心经", "target_country": "JP" }
        }))
        .send()
        .await
        .expect("POST agent-action fabushi_send_dharma");
    assert_eq!(agent_send.status(), reqwest::StatusCode::OK);
    let agent_send_val: Value = agent_send.json().await.unwrap();
    assert_eq!(agent_send_val["ok"], true);
    let heart_sutra_bytes = agent_send_val["data"]["verified_bytes"]
        .as_u64()
        .expect("verified heart sutra bytes");
    assert!(heart_sutra_bytes > 0);

    let after_dm_msgs = fetch_chat_messages(&client, &im_base_url, &end_token, dm_chat_id).await;
    assert_eq!(
        after_dm_msgs.len(),
        baseline_count + 1,
        "verified agent-action send must deliver Bot API DM receipt to host_user_id"
    );
    let dm_text = after_dm_msgs
        .last()
        .and_then(|m| m["text"].as_str())
        .unwrap_or("");
    assert!(dm_text.contains("《心经》"));

    // 9d. Zen practice session + CRUD
    let session_resp = client
        .post(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/practice/session"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "sutra": "金刚经",
            "duration_minutes": 15,
            "chant_count": 108
        }))
        .send()
        .await
        .expect("POST practice/session");
    assert_eq!(session_resp.status(), reqwest::StatusCode::OK);
    let session_val: Value = session_resp.json().await.unwrap();
    assert_eq!(session_val["payload"]["type"], "practice_session_saved");
    assert_eq!(session_val["payload"]["synced_to_cloud"], true);

    let create_rec_resp = client
        .post(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/practice/record"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "sutra_name": "楞严咒",
            "chant_count": 7,
            "duration_minutes": 20,
            "record_date": "2026-11-20",
            "local_time": "09:30",
            "notes": "Morning practice"
        }))
        .send()
        .await
        .expect("POST practice/record");
    assert_eq!(create_rec_resp.status(), reqwest::StatusCode::OK);
    let create_rec_val: Value = create_rec_resp.json().await.unwrap();
    assert_eq!(
        create_rec_val["payload"]["type"],
        "practice_records_refreshed"
    );
    let rec_id = create_rec_val["payload"]["practice_records"]
        .as_array()
        .expect("records array")
        .iter()
        .find(|r| r["sutra_name"].as_str() == Some("楞严咒"))
        .and_then(|r| r["id"].as_i64())
        .expect("created record id");

    let get_rec_resp = client
        .get(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/practice/record"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .send()
        .await
        .expect("GET practice/record");
    assert_eq!(get_rec_resp.status(), reqwest::StatusCode::OK);
    let get_rec_val: Value = get_rec_resp.json().await.unwrap();
    assert!(get_rec_val["payload"]["practice_records"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"].as_i64() == Some(rec_id)));

    let upd_rec_resp = client
        .put(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/practice/record/{rec_id}"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "sutra_name": "楞严咒",
            "chant_count": 21,
            "duration_minutes": 35,
            "record_date": "2026-11-20",
            "local_time": "09:30",
            "notes": "Updated morning practice"
        }))
        .send()
        .await
        .expect("PUT practice/record/{id}");
    assert_eq!(upd_rec_resp.status(), reqwest::StatusCode::OK);
    let upd_rec_val: Value = upd_rec_resp.json().await.unwrap();
    let updated_row = upd_rec_val["payload"]["practice_records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(rec_id))
        .expect("updated record row");
    assert_eq!(updated_row["chant_count"], 21);

    let del_rec_resp = client
        .delete(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/practice/record/{rec_id}"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .send()
        .await
        .expect("DELETE practice/record/{id}");
    assert_eq!(del_rec_resp.status(), reqwest::StatusCode::OK);
    let del_rec_val: Value = del_rec_resp.json().await.unwrap();
    assert!(!del_rec_val["payload"]["practice_records"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"].as_i64() == Some(rec_id)));

    // 9e. Profile primary practice locking immutability
    let lock1_resp = client
        .put(format!("{ext_base_url}/api/v1/fabushi-miniapp/profile"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "display_name": "Dharma Seeker One",
            "locked_practice": {
                "title": "心经",
                "category": "sutra",
                "file_path": "",
                "selected_at_ms": 1700000000000i64,
                "is_locked": true
            }
        }))
        .send()
        .await
        .expect("PUT profile lock 1");
    assert_eq!(lock1_resp.status(), reqwest::StatusCode::OK);
    let lock1_val: Value = lock1_resp.json().await.unwrap();
    assert_eq!(lock1_val["payload"]["type"], "profile_updated");
    assert_eq!(lock1_val["payload"]["locked_practice"]["title"], "心经");

    let lock2_resp = client
        .put(format!("{ext_base_url}/api/v1/fabushi-miniapp/profile"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({
            "locked_practice": {
                "title": "大悲咒",
                "category": "mantra",
                "file_path": "",
                "selected_at_ms": 1700000001000i64,
                "is_locked": true
            }
        }))
        .send()
        .await
        .expect("PUT profile lock 2");
    assert_eq!(lock2_resp.status(), reqwest::StatusCode::OK);
    let lock2_val: Value = lock2_resp.json().await.unwrap();
    assert_eq!(
        lock2_val["payload"]["locked_practice"]["title"], "心经",
        "locked_practice must remain immutable once locked"
    );

    // 9f. Legacy free-VIP /membership is FORBIDDEN (403); unconfigured /ai-chat returns 503;
    //     follow, leaderboard, heartbeat work cleanly.
    let vip_backdoor = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/membership"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({ "plan": "yearly" }))
        .send()
        .await
        .expect("POST legacy membership");
    assert_eq!(vip_backdoor.status(), reqwest::StatusCode::FORBIDDEN);

    let follow_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/follow"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({ "target_username": "fabushi_official_publisher" }))
        .send()
        .await
        .expect("POST follow");
    assert_eq!(follow_resp.status(), reqwest::StatusCode::OK);
    let follow_val: Value = follow_resp.json().await.unwrap();
    assert_eq!(follow_val["payload"]["type"], "follow_toggled");
    assert_eq!(follow_val["payload"]["is_following"], true);

    let lb_resp = client
        .get(format!(
            "{ext_base_url}/api/v1/fabushi-miniapp/leaderboard?kind=global"
        ))
        .header("X-Telegram-Init-Data", &init_data)
        .send()
        .await
        .expect("GET leaderboard");
    assert_eq!(lb_resp.status(), reqwest::StatusCode::OK);
    let lb_val: Value = lb_resp.json().await.unwrap();
    assert_eq!(lb_val["payload"]["type"], "leaderboard_fetched");
    assert_eq!(lb_val["payload"]["kind"], "global");

    let hb_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/heartbeat"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({ "activity_type": "global_sending" }))
        .send()
        .await
        .expect("POST heartbeat");
    assert_eq!(hb_resp.status(), reqwest::StatusCode::OK);
    let hb_val: Value = hb_resp.json().await.unwrap();
    assert_eq!(hb_val["payload"]["type"], "heartbeat_ack");

    let ai_resp = client
        .post(format!("{ext_base_url}/api/v1/fabushi-miniapp/ai-chat"))
        .header("X-Telegram-Init-Data", &init_data)
        .json(&json!({ "message": "请问如何修持金刚经？" }))
        .send()
        .await
        .expect("POST ai-chat");
    assert_eq!(ai_resp.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let ai_val: Value = ai_resp.json().await.unwrap();
    assert_eq!(ai_val["error"], "ai_unavailable");

    // 9g. Real Stars payment order + verification on Server A's mounted `/api/v1/fabushi-miniapp/*`
    let mounted_sess = client
        .post(format!("{im_base_url}/api/v1/fabushi-miniapp/auth/session"))
        .json(&json!({ "init_data": es256_init_data }))
        .send()
        .await
        .expect("mounted auth/session on Server A");
    assert_eq!(mounted_sess.status(), reqwest::StatusCode::OK);
    let mounted_sess_val: Value = mounted_sess.json().await.unwrap();
    let mounted_tok = mounted_sess_val["session_token"]
        .as_str()
        .unwrap()
        .to_string();

    let ord_resp = client
        .post(format!("{im_base_url}/api/v1/fabushi-miniapp/payments/orders"))
        .bearer_auth(&mounted_tok)
        .json(&json!({
            "sku_id": "vip_monthly",
            "currency": "XTR",
            "preferred_rail": "stars",
            "idempotency_key": "ext_e2e_vip_1"
        }))
        .send()
        .await
        .expect("create real payment order");
    assert_eq!(ord_resp.status(), reqwest::StatusCode::OK);
    let ord_val: Value = ord_resp.json().await.unwrap();
    let order_id = ord_val["order_id"].as_str().unwrap().to_string();
    let pay_token = ord_val["pay_token"].as_str().unwrap().to_string();
    let amount_minor = ord_val["amount_minor"].as_i64().unwrap();

    // Unpaid verify rejected with 409 Conflict
    let unpaid_verify = client
        .post(format!(
            "{im_base_url}/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"
        ))
        .bearer_auth(&mounted_tok)
        .send()
        .await
        .expect("verify unpaid order");
    assert_eq!(unpaid_verify.status(), reqwest::StatusCode::CONFLICT);

    // Top up Stars & settle real payment on Server A
    im_state
        .db
        .topup_wallet_stars(UserId(end_uid), amount_minor + 100, "E2E Stars topup")
        .expect("topup stars");
    let pay_resp = client
        .post(format!(
            "{im_base_url}/api/v1/fabushi/apps/payments/orders/{order_id}/pay"
        ))
        .bearer_auth(&end_token)
        .json(&json!({
            "pay_token": pay_token,
            "rail": "stars",
            "platform": "desktop"
        }))
        .send()
        .await
        .expect("pay with stars");
    assert_eq!(pay_resp.status(), reqwest::StatusCode::OK);

    // Verify paid order -> real VIP activation!
    let paid_verify = client
        .post(format!(
            "{im_base_url}/api/v1/fabushi-miniapp/payments/orders/{order_id}/verify"
        ))
        .bearer_auth(&mounted_tok)
        .send()
        .await
        .expect("verify paid order");
    assert_eq!(paid_verify.status(), reqwest::StatusCode::OK);
    let paid_verify_val: Value = paid_verify.json().await.unwrap();
    assert_eq!(paid_verify_val["verified"], true);
    assert_eq!(paid_verify_val["profile"]["is_vip"], true);

    // 10. Confirm IM server DB still has 0 fabushi_* tables while external fabushi.db stores real verified data
    assert_eq!(count_fabushi_tables_in_im_db(&im_state), 0);
    let (stored_profile, stored_host_uid) = {
        let conn = ext_state.storage.conn();
        let prof = storage::get_profile(&conn, local_ext_uid).expect("query external fabushi profile");
        let host_uid = storage::get_host_user_id(&conn, local_ext_uid).expect("query host_user_id");
        (prof, host_uid)
    };
    assert_eq!(stored_host_uid, Some(end_uid as i64));
    assert_eq!(stored_profile.total_transfer_count, 2);
    assert_eq!(
        stored_profile.total_transfer_bytes,
        total_bytes + heart_sutra_bytes
    );
    assert_eq!(stored_profile.total_practice_sessions, 1);
    assert!(!stored_profile.is_vip);
}
