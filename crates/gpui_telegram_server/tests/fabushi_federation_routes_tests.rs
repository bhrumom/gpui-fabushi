//! End-to-end HTTP integration tests for `/api/v1/fabushi/federation/*`.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use fabushi_harness::federation::{
    DiscoveredSiteBundle, DiscoveryTier, FederatedItemKind, app_to_swipe_feed_item,
    parse_json_feed_v1_1, parse_native_site_manifest,
};
use gpui_telegram_core::types::UserId;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use url::Url;

fn boot_federation_test_server() -> (TempDir, Arc<AppState>, Router) {
    let dir = tempfile::Builder::new()
        .prefix("fabushi_federation_routes_")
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

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req_body = if let Some(b) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(b.to_string().into_bytes())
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
    let val = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes).into_owned() }));
    (status, val)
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
            "device_name": "federation-e2e"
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
async fn federation_routes_enforce_auth_ssrf_and_serve_site_bot_apps_and_feed() {
    let (_dir, state, app) = boot_federation_test_server();

    // 1. Unauthenticated access must fail closed with 401.
    let (unauth_st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/federation/sites",
        None,
        None,
    )
    .await;
    assert_eq!(unauth_st, StatusCode::UNAUTHORIZED);

    let (uid, token) = register_user(&app, "fed_tester_1").await;

    // 2. Empty initial state for sites, feed, and apps.
    let (st, sites_v) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/federation/sites",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sites_v["sites"].as_array().map(|a| a.len()), Some(0));

    // 3. SSRF protection blocks loopback & cloud metadata IMDS targets fail-closed.
    for blocked in [
        "http://127.0.0.1:8080",
        "http://169.254.169.254/latest/meta-data",
    ] {
        let (st, err_v) = send_json(
            &app,
            Method::POST,
            "/api/v1/fabushi/federation/discover",
            Some(&token),
            Some(json!({ "url": blocked })),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "expected 403 FORBIDDEN for {blocked}, got {st}: {err_v}"
        );
        assert_eq!(err_v["error"]["code"], "unsafe_site_url");
    }

    // 4. Parse a real `fabushi.site/v1` manifest (Bot + Skills + External Game + Commerce JSON Feed)
    //    and onboard it into the user's Layer-1 FabushiFederationService.
    let ws = state
        .try_harness_workspace_for_user(UserId(uid))
        .expect("user workspace");
    let origin = Url::parse("https://gamehub.example.com").expect("origin");
    let manifest_bytes = br#"{
      "schema": "fabushi.site/v1",
      "bot": {
        "display_name": "Zen Game & Shop Hub",
        "handle": "@gamehub.example.com",
        "description": "External MiniApps, WebGL games, and goods",
        "avatar_url": "/avatar.png",
        "categories": ["game", "miniapp", "commerce"]
      },
      "skills": [
        {
          "slug": "gamehub-search-catalog",
          "name": "Search Games & Goods",
          "description": "Read-only catalog search",
          "triggers": ["search", "game"],
          "instructions_md": "Use this read-only endpoint to search games and collectibles.",
          "endpoint": {
            "method": "GET",
            "url": "/api/search",
            "query_param": "q"
          }
        }
      ],
      "apps": [
        {
          "app_id": "org.fabushi.fed.gamehub.zen-runner",
          "slug": "zen-runner",
          "name": "Zen Mandala Runner",
          "category": "game",
          "asset_kind": "game_2d",
          "launch_url": "/games/zen-runner",
          "cover_url": "/games/zen-runner/cover.png",
          "controls_hint": "WASD / Swipe"
        }
      ],
      "feeds": [
        {
          "id": "shop",
          "title": "Shop Feed",
          "url": "/feed.json",
          "format": "json_feed",
          "default_kind": "product"
        }
      ]
    }"#;
    let parsed = parse_native_site_manifest(
        &origin,
        "https://gamehub.example.com/.well-known/fabushi.json",
        manifest_bytes,
    )
    .expect("parse native manifest");

    let feed_json = br#"{
      "version": "https://jsonfeed.org/version/1.1",
      "title": "Zen Shop",
      "items": [
        {
          "id": "mala-108",
          "url": "https://gamehub.example.com/shop/mala-108",
          "title": "Sandalwood Mala Beads",
          "summary": "Handcrafted 108 sandalwood mala beads",
          "tags": ["commerce", "mala"],
          "_fabushi": {
            "kind": "product",
            "commerce": {
              "sku": "MALA-108",
              "price": "68.00",
              "currency": "CNY",
              "availability": "in_stock",
              "checkout_url": "/shop/mala-108"
            }
          }
        }
      ]
    }"#;
    let (mut items, _) = parse_json_feed_v1_1(
        &origin,
        "shop",
        FederatedItemKind::Product,
        &parsed.bot,
        feed_json,
        1_765_000_000_000,
    )
    .expect("parse json feed");
    for app_spec in &parsed.apps {
        items.push(app_to_swipe_feed_item(
            app_spec,
            &parsed.bot,
            1_765_000_100_000,
        ));
    }

    let report = ws
        .ops
        .federation()
        .onboard_bundle(DiscoveredSiteBundle {
            input_url: "https://gamehub.example.com".to_string(),
            discovery_tier: DiscoveryTier::NativeSiteV1,
            bot: parsed.bot,
            skills: parsed.skills,
            apps: parsed.apps,
            channels: parsed.channels,
            items,
            fetch_policy: parsed.fetch_policy,
            ucp_version: None,
            etag: None,
        })
        .expect("onboard bundle");
    assert_eq!(report.bot_id, "site_bot_gamehub_example_com");
    assert_eq!(report.skills_bound, 1);
    assert_eq!(report.apps_registered, 1);
    assert_eq!(report.items_ingested, 2);

    // 5. Verify Site-as-a-Bot is exposed via /federation/sites, /federation/feed, /federation/apps, and /bots.
    let (st, site_detail) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/federation/sites/gamehub.example.com",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(site_detail["bot"]["bot_id"], "site_bot_gamehub_example_com");

    let (st, game_feed) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/federation/feed?kind=game&q=zen",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(game_feed["count"], 1);
    assert_eq!(game_feed["items"][0]["title"], "Zen Mandala Runner");

    let (st, apps_v) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/federation/apps",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(apps_v["count"], 1);
    assert_eq!(
        apps_v["apps"][0]["manifest"]["id"],
        "org.fabushi.fed.gamehub.zen-runner"
    );

    let (st, bots_v) = send_json(
        &app,
        Method::GET,
        "/api/v1/fabushi/bots",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bots_arr = bots_v["bots"]
        .as_array()
        .or_else(|| bots_v.as_array())
        .expect("bots array");
    assert!(
        bots_arr.iter().any(|b| {
            b["id"] == "site_bot_gamehub_example_com"
                && b["agent"] == "federated_site"
                && b["skill_projects"]
                    .as_array()
                    .is_some_and(|skills| skills.iter().any(|s| s == "gamehub-search-catalog"))
        }),
        "expected site BotRecord in /api/v1/fabushi/bots, got {bots_v}"
    );

    // 6. Clean deletion removes both site record and associated BotRecord.
    let (st, del_v) = send_json(
        &app,
        Method::DELETE,
        "/api/v1/fabushi/federation/sites/gamehub.example.com",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del_v["removed"], true);
}
