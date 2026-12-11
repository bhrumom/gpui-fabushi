//! End-to-end HTTP integration tests for `/api/v1/fabushi/scenes/*`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::miniapp_store::BOTFATHER_USER_ID;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn boot_scenes_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("fabushi_scenes_routes_")
        .tempdir_in(std::env::temp_dir())
        .expect("create tempdir");
    let db_path = dir.path().join("server.db");
    let media_dir = dir.path().join("media_cas");
    std::fs::create_dir_all(&media_dir).expect("create media dir");
    let mut cfg = ServerConfig::default();
    cfg.database_url = format!("sqlite://{}", db_path.display());
    cfg.media_storage_path = media_dir.to_string_lossy().to_string();
    cfg.rate_limit_rps = 10_000;
    cfg.rate_limit_burst = 10_000;
    let state = Arc::new(AppState::try_new(cfg).expect("AppState::try_new"));
    let router = build_router_with_state(Arc::clone(&state));
    (dir, state, router)
}

async fn send_raw_with_headers(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Vec<u8>>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b)
    } else {
        Body::empty()
    };
    let resp = app
        .clone()
        .oneshot(builder.body(req_body).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (st, _headers, raw) = send_raw_with_headers(
        app,
        method,
        uri,
        bearer,
        body.map(|v| v.to_string().into_bytes()),
    )
    .await;
    let val = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&raw).into_owned() }));
    (st, val)
}

async fn register_user(app: &Router, username: &str) -> (u64, String) {
    let (st, v) = send_json(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": username,
            "password": "StrongPassword!2026",
            "first_name": username,
            "device_name": "scenes-e2e"
        })),
    )
    .await;
    assert!(
        st == StatusCode::OK || st == StatusCode::CREATED,
        "register failed ({st}): {v}"
    );
    let uid = v["user"]["id"]
        .as_u64()
        .or_else(|| v["user_id"].as_u64())
        .expect("registered user id");
    let token = v["access_token"]
        .as_str()
        .or_else(|| v["token"].as_str())
        .expect("access token")
        .to_string();
    (uid, token)
}

#[tokio::test]
async fn scenes_feed_starts_empty_serves_vendor_pair_and_enforces_bot_ownership() {
    let (_dir, state, app) = boot_scenes_test_server();

    // 1. Fresh DB starts with zero scenes (zero fake built-in seeds).
    let (st, list) = send_json(&app, Method::GET, "/api/v1/fabushi/scenes", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let scenes = list["scenes"].as_array().expect("scenes array");
    assert!(scenes.is_empty(), "fresh DB must contain zero fake scenes");
    assert_eq!(list["total"], 0);

    // Legacy fake built-in bundle and poster routes return honest 404.
    let (st_old_bundle, _, _) = send_raw_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/the-pilot/bundle",
        None,
        None,
    )
    .await;
    assert_eq!(st_old_bundle, StatusCode::NOT_FOUND);

    let (st_old_poster, _, _) = send_raw_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/assets/the-pilot/poster.jpg",
        None,
        None,
    )
    .await;
    assert_eq!(st_old_poster, StatusCode::NOT_FOUND);

    // 2. Offline Three.js r180 vendor module + core files serve HTTP 200 text/javascript.
    for (asset, min_bytes) in [
        ("three.module.js", 250_000usize),
        ("three.module.min.js", 250_000usize),
        ("three.core.min.js", 300_000usize),
        ("three.core.js", 300_000usize),
    ] {
        let uri = format!("/api/v1/fabushi/scenes/vendor/{asset}");
        let (st_v, headers_v, bytes_v) =
            send_raw_with_headers(&app, Method::GET, &uri, None, None).await;
        assert_eq!(st_v, StatusCode::OK, "vendor asset `{asset}` must return 200");
        let ct = headers_v
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            ct.starts_with("text/javascript"),
            "vendor asset `{asset}` must have text/javascript content-type, got `{ct}`"
        );
        assert!(
            bytes_v.len() > min_bytes,
            "vendor asset `{asset}` payload unexpectedly small: {} bytes",
            bytes_v.len()
        );
    }

    let (st_unknown_vendor, _, _) = send_raw_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/vendor/does-not-exist.js",
        None,
        None,
    )
    .await;
    assert_eq!(st_unknown_vendor, StatusCode::NOT_FOUND);

    // 3. Unauthenticated publish is rejected.
    let (st_unauth, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        None,
        Some(json!({
            "title": "Blocked Guest Scene",
            "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>"
        })),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    // 4. Authenticated human user publishes a scene; SSRF loopback video URL is rejected fail-closed.
    let (alice_uid, tok_alice) = register_user(&app, "scene_alice").await;
    let (_bob_uid, tok_bob) = register_user(&app, "scene_bob").await;

    let (st_ssrf, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        Some(&tok_alice),
        Some(json!({
            "title": "Bad SSRF Video",
            "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>",
            "video_url": "http://127.0.0.1:9000/secret.mp4"
        })),
    )
    .await;
    assert_eq!(st_ssrf, StatusCode::BAD_REQUEST);

    let (st_pub, created) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        Some(&tok_alice),
        Some(json!({
            "title": "Quantum Wave Garden",
            "subtitle": "Procedural WebGL2 wave mesh",
            "description": "Published via Fabushi Scenes API",
            "tags": ["WebGL2", "Shader"],
            "html_bundle": "<!doctype html><html><body><canvas id='c'></canvas><script>console.log('ok')</script></body></html>"
        })),
    )
    .await;
    assert_eq!(st_pub, StatusCode::CREATED);
    assert_eq!(created["scene"]["author_kind"], "human");
    assert!(created["scene"]["author_bot_id"].is_null());
    assert_eq!(created["scene"]["is_builtin"], false);
    assert_eq!(created["scene"]["views_count"], 0);
    let scene_id = created["scene"]["id"]
        .as_str()
        .expect("scene id")
        .to_string();

    // 5. Alice creates an owned Bot and publishes a Bot-bound Code Scene.
    let alice_bot = state
        .db
        .create_registered_bot(
            alice_uid as i64,
            "shader_studio_bot",
            "Shader Studio Bot",
            "Interactive WebGL scene creator",
            "Builds real-time Three.js and WebGL2 scenes",
            "Creative graphics bot",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("register alice bot");

    let (st_bot_pub, bot_created) = send_json(
        &app,
        Method::POST,
        "/api/v1/fabushi/scenes",
        Some(&tok_alice),
        Some(json!({
            "author_kind": "bot",
            "author_bot_id": alice_bot.bot_user_id,
            "author_avatar_shape": "star",
            "title": "Solar Orbit WebGL",
            "subtitle": "Bot-authored orbital simulation",
            "tags": ["ThreeJS", "Bot"],
            "html_bundle": "<!doctype html><html><body><canvas id='orb'></canvas></body></html>"
        })),
    )
    .await;
    assert_eq!(st_bot_pub, StatusCode::CREATED, "bot publish failed: {bot_created}");
    assert_eq!(bot_created["scene"]["author_kind"], "bot");
    assert_eq!(bot_created["scene"]["author_bot_id"], alice_bot.bot_user_id);
    assert_eq!(
        bot_created["scene"]["author_actor_id"],
        format!("bot:{}", alice_bot.bot_user_id)
    );
    assert_eq!(bot_created["scene"]["author_name"], "Shader Studio Bot");
    assert_eq!(bot_created["scene"]["author_handle"], "@shader_studio_bot");
    assert_eq!(bot_created["scene"]["is_builtin"], false);

    // 6. Spoofed / unowned Bot IDs MUST be rejected with HTTP 403 Forbidden.
    for spoofed_bot_id in [
        alice_bot.bot_user_id,
        BOTFATHER_USER_ID as i64,
        alice_uid as i64,
    ] {
        let (st_spoof, spoof_body) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/scenes",
            Some(&tok_bob),
            Some(json!({
                "author_kind": "bot",
                "author_bot_id": spoofed_bot_id,
                "title": "Spoofed Bot Scene",
                "html_bundle": "<!doctype html><html><body><canvas></canvas></body></html>"
            })),
        )
        .await;
        assert_eq!(
            st_spoof,
            StatusCode::FORBIDDEN,
            "spoofed author_bot_id={spoofed_bot_id} must return 403, got {st_spoof}: {spoof_body}"
        );
    }

    // 7. Filtering by `author_bot_id` returns only that Bot's scenes.
    let (st_bot_list, bot_list) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/fabushi/scenes?author_bot_id={}", alice_bot.bot_user_id),
        None,
        None,
    )
    .await;
    assert_eq!(st_bot_list, StatusCode::OK);
    assert_eq!(bot_list["total"], 1);
    let filtered = bot_list["scenes"].as_array().expect("filtered scenes");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["author_bot_id"], alice_bot.bot_user_id);
    assert_eq!(filtered[0]["title"], "Solar Orbit WebGL");

    // 8. Like, bookmark, saved tab, and comments work end-to-end.
    let (st_like, eng) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/scenes/{scene_id}/like"),
        Some(&tok_bob),
        None,
    )
    .await;
    assert_eq!(st_like, StatusCode::OK);
    assert_eq!(eng["liked_by_me"], true);
    assert_eq!(eng["likes_count"], 1);

    let (st_bm, eng_bm) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/scenes/{scene_id}/bookmark"),
        Some(&tok_bob),
        None,
    )
    .await;
    assert_eq!(st_bm, StatusCode::OK);
    assert_eq!(eng_bm["bookmarked_by_me"], true);

    let (st_saved, saved_resp) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes?tab=saved",
        Some(&tok_bob),
        None,
    )
    .await;
    assert_eq!(st_saved, StatusCode::OK);
    assert_eq!(saved_resp["total"], 1);

    let (st_cmt, cmt_resp) = send_json(
        &app,
        Method::POST,
        &format!("/api/v1/fabushi/scenes/{scene_id}/comments"),
        Some(&tok_bob),
        Some(json!({ "body": "Super smooth vertical swipe experience!" })),
    )
    .await;
    assert_eq!(st_cmt, StatusCode::CREATED);
    assert_eq!(cmt_resp["comments_count"], 1);

    // 9. Non-owner cannot delete; owner deletes cleanly.
    let (st_del_bob, _) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/fabushi/scenes/{scene_id}"),
        Some(&tok_bob),
        None,
    )
    .await;
    assert_eq!(st_del_bob, StatusCode::FORBIDDEN);

    let (st_del_alice, del_resp) = send_json(
        &app,
        Method::DELETE,
        &format!("/api/v1/fabushi/scenes/{scene_id}"),
        Some(&tok_alice),
        None,
    )
    .await;
    assert_eq!(st_del_alice, StatusCode::OK);
    assert_eq!(del_resp["deleted"], true);
}
