//! End-to-end HTTP integration tests for `/api/v1/fabushi/scenes/*`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fabushi_harness::scenes::SCENE_SLUG_THE_PILOT;
use gpui_telegram_server::config::ServerConfig;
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

async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Vec<u8>>,
) -> (StatusCode, Vec<u8>) {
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
    let bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, bytes.to_vec())
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (st, raw) = send_raw(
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

async fn register_user(app: &Router, username: &str) -> String {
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
    v["access_token"]
        .as_str()
        .or_else(|| v["token"].as_str())
        .expect("access token")
        .to_string()
}

#[tokio::test]
async fn scenes_feed_lists_the_pilot_and_supports_full_publish_and_engagement_lifecycle() {
    let (_dir, _state, app) = boot_scenes_test_server();

    // 1. Guest feed lists The Pilot pinned first + companion curated scenes.
    let (st, list) = send_json(&app, Method::GET, "/api/v1/fabushi/scenes", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let scenes = list["scenes"].as_array().expect("scenes array");
    assert!(scenes.len() >= 4);
    assert_eq!(scenes[0]["slug"], SCENE_SLUG_THE_PILOT);
    assert!(
        scenes[0]["source_repo_url"]
            .as_str()
            .unwrap_or("")
            .contains("RezAIT00/agent-demos")
    );
    assert!(
        scenes[0]["video_url"]
            .as_str()
            .unwrap_or("")
            .contains("the-pilot_share.mp4")
    );

    // 2. Guest fetches full The Pilot HTML bundle, local Three.js vendor module, and Frame 0 poster.
    let (st_b, bundle_bytes) = send_raw(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/the-pilot/bundle",
        None,
        None,
    )
    .await;
    assert_eq!(st_b, StatusCode::OK);
    assert!(bundle_bytes.len() > 300_000);

    let (st_v, vendor_bytes) = send_raw(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/vendor/three.module.js",
        None,
        None,
    )
    .await;
    assert_eq!(st_v, StatusCode::OK);
    assert!(vendor_bytes.len() > 250_000);

    let (st_p, poster_bytes) = send_raw(
        &app,
        Method::GET,
        "/api/v1/fabushi/scenes/assets/the-pilot/poster.jpg",
        None,
        None,
    )
    .await;
    assert_eq!(st_p, StatusCode::OK);
    assert_eq!(&poster_bytes[..2], &[0xFF, 0xD8]);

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

    // 4. Authenticated user publishes a scene; SSRF loopback video URL is rejected fail-closed.
    let tok_alice = register_user(&app, "scene_alice").await;
    let tok_bob = register_user(&app, "scene_bob").await;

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
    let scene_id = created["scene"]["id"].as_str().expect("scene id").to_string();

    // 5. Like, bookmark, saved tab, and comments work end-to-end.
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

    // 6. Non-owner cannot delete; owner deletes cleanly.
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
