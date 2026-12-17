//! End-to-end server verification for Chrome-style Cloud Browser Sync (`user_vault`):
//! - `/api/v1/fabushi/user-vault/account-wrap-key` & `/api/v1/user-vault/account-wrap-key`
//!   (deterministic per-user 256-bit key, `Cache-Control: no-store, private`, strict auth & cross-user isolation)
//! - Full Device A -> Server SQLite -> Fresh Device B sync across ALL 6 encrypted browser categories:
//!   `password`, `browser_cookie` (cookies + localStorage), `browser_history`, `browser_bookmarks`,
//!   `browser_tabs`, and `browser_settings` using passwordless `account_key_v1`.
//! - Cross-account isolation: User B gets 0 of User A's items and cannot decrypt User A's vault.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    Router,
};
use base64::Engine as _;
use bot_browser::browser_sync::{
    BROWSER_BOOKMARKS_SYNC_ITEM_KEY, BROWSER_HISTORY_SYNC_ITEM_KEY,
    BROWSER_SESSION_SYNC_ITEM_KEY, BROWSER_SETTINGS_SYNC_ITEM_KEY, BROWSER_SYNC_SCHEMA_VERSION,
    BROWSER_TABS_SYNC_ITEM_KEY, BrowserBookmarksSyncPayload, BrowserHistorySyncPayload,
    BrowserSessionSyncPayload, BrowserSettingsSyncPayload, BrowserTabsSyncPayload,
    MAX_SYNC_COMPRESSED_BYTES, MAX_SYNC_UNPACKED_BYTES, SyncedBrowserTab,
    decode_sync_payload_gzip, encode_sync_payload_gzip,
};
use bot_browser::e2ee_sync::{
    AccountSyncWrapKey, Argon2KdfParams, EncryptedVaultBlob, UserVaultCategory, UserVaultCrypto,
    UserVaultKeyEnvelope,
};
use bot_browser::engine::bookmarks::BrowserBookmark;
use bot_browser::engine::history::HistoryVisit;
use bot_browser::{BrowserCookie, SameSitePolicy};
use gpui_telegram_proto::user_vault::{
    AccountWrapKeyResponse, UpsertUserVaultItemRequest, UserVaultKeyEnvelopeDto,
    UserVaultSyncPullResponse,
};
use gpui_telegram_server::{ServerConfig, build_router_with_state, server::AppState};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn open_isolated_server(tmp: &TempDir) -> (Arc<AppState>, Router) {
    let cfg = ServerConfig {
        database_url: tmp.path().join("server.db").to_string_lossy().into_owned(),
        media_storage_path: tmp.path().join("cas").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let state = Arc::new(AppState::try_new(cfg).expect("open server state"));
    let app = build_router_with_state(state.clone());
    (state, app)
}

async fn api_with_headers(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let st = res.status();
    let hdrs = res.headers().clone();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (st, hdrs, val)
}

async fn register_user(app: &Router, uname: &str) -> (u64, String) {
    let (st, _hdrs, v) = api_with_headers(
        app,
        Method::POST,
        "/api/v1/auth/register",
        None,
        Some(json!({
            "username": uname,
            "password": "Password!1",
            "first_name": uname
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "register {uname} failed: {v}");
    (
        v["user_id"].as_u64().unwrap(),
        v["token"].as_str().unwrap().to_string(),
    )
}

fn envelope_to_dto(env: &UserVaultKeyEnvelope) -> UserVaultKeyEnvelopeDto {
    UserVaultKeyEnvelopeDto {
        key_version: env.key_version,
        kdf_alg: env.kdf_alg.clone(),
        kdf_salt_b64: env.kdf_salt_b64.clone(),
        kdf_m_cost_kib: env.kdf_params.m_cost_kib,
        kdf_t_cost: env.kdf_params.t_cost,
        kdf_p_cost: env.kdf_params.p_cost,
        wrapped_root_key_b64: env.wrapped_root_key_b64.clone(),
        recovery_wrapped_root_key_b64: env.recovery_wrapped_root_key_b64.clone(),
        updated_at_ms: env.updated_at_ms,
    }
}

fn dto_to_envelope(dto: &UserVaultKeyEnvelopeDto) -> UserVaultKeyEnvelope {
    UserVaultKeyEnvelope {
        key_version: dto.key_version,
        kdf_alg: dto.kdf_alg.clone(),
        kdf_salt_b64: dto.kdf_salt_b64.clone(),
        kdf_params: Argon2KdfParams {
            m_cost_kib: dto.kdf_m_cost_kib,
            t_cost: dto.kdf_t_cost,
            p_cost: dto.kdf_p_cost,
        },
        wrapped_root_key_b64: dto.wrapped_root_key_b64.clone(),
        recovery_wrapped_root_key_b64: dto.recovery_wrapped_root_key_b64.clone(),
        updated_at_ms: dto.updated_at_ms,
    }
}

fn decode_wrap_key(resp: &AccountWrapKeyResponse) -> AccountSyncWrapKey {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(resp.wrap_key_b64.trim())
        .expect("base64 decode wrap key");
    assert_eq!(raw.len(), 32);
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&raw);
    AccountSyncWrapKey::from_bytes(arr)
}

#[tokio::test]
async fn test_cloud_browser_sync_six_categories_and_cross_account_isolation_e2e() {
    let tmp = TempDir::new().expect("tempdir");
    let (_state, app) = open_isolated_server(&tmp);

    // 1. Unauthenticated request to account-wrap-key MUST fail with 401
    let (st_unauth, _, _) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/user-vault/account-wrap-key",
        None,
        None,
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (alice_id, alice_tok) = register_user(&app, "sync_alice").await;
    let (bob_id, bob_tok) = register_user(&app, "sync_bob").await;

    // 2. Canonical `/api/v1/fabushi/user-vault/account-wrap-key` & compat `/api/v1/user-vault/account-wrap-key`
    //    return identical deterministic 32-byte key for Alice with `Cache-Control: no-store, private`.
    let (st_fab, hdrs_fab, body_fab) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/user-vault/account-wrap-key",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_fab, StatusCode::OK, "fabushi wrap key failed: {body_fab}");
    assert_eq!(
        hdrs_fab
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store, private")
    );
    let wrap_resp_fab: AccountWrapKeyResponse =
        serde_json::from_value(body_fab).expect("parse AccountWrapKeyResponse");
    assert_eq!(wrap_resp_fab.key_version, 1);

    let (st_compat, _, body_compat) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/user-vault/account-wrap-key",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_compat, StatusCode::OK);
    let wrap_resp_compat: AccountWrapKeyResponse =
        serde_json::from_value(body_compat).expect("parse compat wrap key");
    assert_eq!(wrap_resp_fab.wrap_key_b64, wrap_resp_compat.wrap_key_b64);

    // Bob MUST receive a distinct per-user wrap key
    let (st_bob, _, body_bob) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/user-vault/account-wrap-key",
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob, StatusCode::OK);
    let wrap_resp_bob: AccountWrapKeyResponse =
        serde_json::from_value(body_bob).expect("parse bob wrap key");
    assert_ne!(wrap_resp_fab.wrap_key_b64, wrap_resp_bob.wrap_key_b64);

    let alice_wrap = decode_wrap_key(&wrap_resp_fab);
    let bob_wrap = decode_wrap_key(&wrap_resp_bob);

    // 3. Device A initializes `account_key_v1` envelope and uploads all 6 browser sync domains
    let (env_a, key_a, _recovery_a) =
        UserVaultCrypto::initialize_with_account_key(alice_id, &alice_wrap)
            .expect("init alice vault");
    let env_dto = envelope_to_dto(&env_a);
    let (st_env, _, body_env) = api_with_headers(
        &app,
        Method::PUT,
        "/api/v1/user-vault/envelope",
        Some(&alice_tok),
        Some(serde_json::to_value(&env_dto).unwrap()),
    )
    .await;
    assert_eq!(st_env, StatusCode::OK, "PUT envelope failed: {body_env}");

    let session_payload = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: vec![BrowserCookie {
            name: "session_id".to_string(),
            value: "alice_active_session_cookie".to_string(),
            domain: ".github.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some(SameSitePolicy::Lax),
            expires: Some(2_000_000_000),
            host_only: false,
            session: false,
        }],
        local_storage: BTreeMap::from([(
            "https://github.com".to_string(),
            BTreeMap::from([("color_mode".to_string(), "dark".to_string())]),
        )]),
        cleared_before_ms: 0,
        updated_at_ms: 100_000,
    };
    let history_payload = BrowserHistorySyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        visits: vec![HistoryVisit {
            url: "https://github.com/bhrumom/gpui-fabushi".to_string(),
            title: "gpui-fabushi".to_string(),
            favicon: None,
            visit_count: 5,
            last_visited_ms: 100_000,
        }],
        deleted_urls: BTreeMap::new(),
        cleared_before_ms: 0,
        updated_at_ms: 100_000,
    };
    let bookmarks_payload = BrowserBookmarksSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        bookmarks: vec![BrowserBookmark {
            id: "bm-1".to_string(),
            url: "https://github.com/bhrumom/gpui-fabushi".to_string(),
            title: "Fabushi Repo".to_string(),
            folder: "Dev".to_string(),
            favicon: None,
            created_at_ms: 99_000,
            updated_at_ms: 100_000,
            deleted: false,
        }],
        updated_at_ms: 100_000,
    };
    let tabs_payload = BrowserTabsSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        tabs: vec![SyncedBrowserTab {
            id: "tab-gh".to_string(),
            title: "Fabushi Repo".to_string(),
            url: "https://github.com/bhrumom/gpui-fabushi".to_string(),
            nav_history: vec!["https://github.com/bhrumom/gpui-fabushi".to_string()],
            nav_index: 0,
            profile_id: "default".to_string(),
            updated_at_ms: 100_000,
        }],
        active_tab_id: Some("tab-gh".to_string()),
        closed_tabs: Vec::new(),
        source_device: "Alice-MacBook".to_string(),
        updated_at_ms: 100_000,
    };
    let settings_payload = BrowserSettingsSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        site_permissions: Vec::new(),
        site_zoom: BTreeMap::from([("https://github.com".to_string(), 1.15)]),
        default_search_engine: Some("duckduckgo".to_string()),
        open_links_in_builtin_browser: Some(true),
        auto_open_agent_pages: Some(true),
        share_signins_with_remote: Some(false),
        agent_allowed_origins: vec!["https://github.com".to_string()],
        agent_blocked_origins: Vec::new(),
        keepalive_enabled: Some(true),
        keepalive_interval_minutes: Some(120),
        keepalive_fingerprint_profiles: Some(true),
        keepalive_excluded_domains: vec!["bank.example.com".to_string()],
        updated_at_ms: 100_000,
    };
    let fp_session_key =
        bot_browser::browser_sync::fingerprint_session_sync_item_key("fp_shop_1");
    let fp_session_payload = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: vec![BrowserCookie {
            name: "slave_sid".to_string(),
            value: "fp_shop_1_wechat_sid".to_string(),
            domain: "mp.weixin.qq.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: Some(SameSitePolicy::Lax),
            expires: Some(2_000_000_000),
            host_only: true,
            session: false,
        }],
        local_storage: BTreeMap::new(),
        cleared_before_ms: 0,
        updated_at_ms: 100_000,
    };

    let uploads: Vec<(UserVaultCategory, String, Vec<u8>)> = vec![
        (
            UserVaultCategory::Password,
            "cred-github-alice".to_string(),
            br#"{"origin":"https://github.com","username":"alice","secret":"s3cr3t!"}"#.to_vec(),
        ),
        (
            UserVaultCategory::BrowserCookie,
            BROWSER_SESSION_SYNC_ITEM_KEY.to_string(),
            encode_sync_payload_gzip(&session_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::BrowserCookie,
            fp_session_key.clone(),
            encode_sync_payload_gzip(&fp_session_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::BrowserHistory,
            BROWSER_HISTORY_SYNC_ITEM_KEY.to_string(),
            encode_sync_payload_gzip(&history_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::BrowserBookmarks,
            BROWSER_BOOKMARKS_SYNC_ITEM_KEY.to_string(),
            encode_sync_payload_gzip(&bookmarks_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::BrowserTabs,
            BROWSER_TABS_SYNC_ITEM_KEY.to_string(),
            encode_sync_payload_gzip(&tabs_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::BrowserSettings,
            BROWSER_SETTINGS_SYNC_ITEM_KEY.to_string(),
            encode_sync_payload_gzip(&settings_payload, MAX_SYNC_COMPRESSED_BYTES)
                .unwrap()
                .to_vec(),
        ),
        (
            UserVaultCategory::FingerprintProfile,
            "fp_shop_1".to_string(),
            br#"{"schema_version":1,"profile_id":"fp_shop_1","name":"WeChat Shop 1"}"#.to_vec(),
        ),
    ];

    for (idx, (cat, item_key, bytes)) in uploads.iter().enumerate() {
        let sealed = key_a
            .seal_item(alice_id, *cat, item_key, (idx + 1) as i64, bytes)
            .expect("seal item");
        let put_req = UpsertUserVaultItemRequest {
            expected_revision: None,
            nonce_b64: sealed.nonce_b64,
            ciphertext_b64: sealed.ciphertext_b64,
            deleted: false,
        };
        let (st, _, resp) = api_with_headers(
            &app,
            Method::PUT,
            &format!("/api/v1/user-vault/items/{}/{}", cat.as_str(), item_key),
            Some(&alice_tok),
            Some(serde_json::to_value(&put_req).unwrap()),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "PUT {} failed: {resp}", cat.as_str());
    }

    // 4. Cross-account isolation: Bob lists items -> 0 items; Bob cannot unlock Alice's envelope
    let (st_bob_items, _, bob_items_val) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/user-vault/items?since_revision=0",
        Some(&bob_tok),
        None,
    )
    .await;
    assert_eq!(st_bob_items, StatusCode::OK);
    let bob_items: UserVaultSyncPullResponse = serde_json::from_value(bob_items_val).unwrap();
    assert!(bob_items.items.is_empty(), "Bob must never see Alice's vault items");
    assert!(
        UserVaultCrypto::unlock_with_account_key(bob_id, &env_a, &bob_wrap).is_err(),
        "Bob must never unlock Alice's envelope"
    );

    // 5. Fresh Device B logs in as Alice -> fetches envelope + wrap key -> unlocks automatically
    //    -> pulls & decrypts ALL 7 browser sync categories (including fingerprint_profile + fp_session_v1)
    let (st_env_b, _, env_b_val) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/user-vault/envelope",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_env_b, StatusCode::OK);
    let env_b_dto: UserVaultKeyEnvelopeDto =
        serde_json::from_value(env_b_val["envelope"].clone()).expect("envelope dto");
    let env_b = dto_to_envelope(&env_b_dto);

    let (st_wrap_b, _, wrap_b_val) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/fabushi/user-vault/account-wrap-key",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_wrap_b, StatusCode::OK);
    let wrap_b = decode_wrap_key(&serde_json::from_value(wrap_b_val).unwrap());
    let key_dev_b =
        UserVaultCrypto::unlock_with_account_key(alice_id, &env_b, &wrap_b).expect("auto unlock");

    let (st_items_b, _, items_b_val) = api_with_headers(
        &app,
        Method::GET,
        "/api/v1/user-vault/items?since_revision=0",
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_items_b, StatusCode::OK);
    let items_b: UserVaultSyncPullResponse = serde_json::from_value(items_b_val).unwrap();
    assert_eq!(items_b.items.len(), 8);

    let mut verified_categories = std::collections::HashSet::new();
    let mut verified_fp_session = false;
    for item in &items_b.items {
        let cat = UserVaultCategory::from_str(&item.category).expect("valid category");
        let blob = EncryptedVaultBlob {
            category: cat,
            item_key: item.item_key.clone(),
            revision: item.revision,
            nonce_b64: item.nonce_b64.clone(),
            ciphertext_b64: item.ciphertext_b64.clone(),
            deleted: item.deleted,
            updated_at_ms: item.updated_at_ms,
        };
        let plain = key_dev_b
            .open_item(alice_id, &blob)
            .expect("decrypt synced item on Device B");
        match cat {
            UserVaultCategory::Password => {
                assert!(std::str::from_utf8(&plain).unwrap().contains("s3cr3t!"));
            }
            UserVaultCategory::BrowserCookie if item.item_key == fp_session_key => {
                let p: BrowserSessionSyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.cookies.len(), 1);
                assert_eq!(p.cookies[0].value, "fp_shop_1_wechat_sid");
                verified_fp_session = true;
            }
            UserVaultCategory::BrowserCookie => {
                let p: BrowserSessionSyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.cookies.len(), 1);
                assert_eq!(p.cookies[0].value, "alice_active_session_cookie");
                assert_eq!(
                    p.local_storage
                        .get("https://github.com")
                        .and_then(|m| m.get("color_mode"))
                        .map(String::as_str),
                    Some("dark")
                );
            }
            UserVaultCategory::BrowserHistory => {
                let p: BrowserHistorySyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.visits.len(), 1);
                assert_eq!(p.visits[0].title, "gpui-fabushi");
            }
            UserVaultCategory::BrowserBookmarks => {
                let p: BrowserBookmarksSyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.bookmarks.len(), 1);
                assert_eq!(p.bookmarks[0].title, "Fabushi Repo");
            }
            UserVaultCategory::BrowserTabs => {
                let p: BrowserTabsSyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.tabs.len(), 1);
                assert_eq!(p.active_tab_id.as_deref(), Some("tab-gh"));
            }
            UserVaultCategory::BrowserSettings => {
                let p: BrowserSettingsSyncPayload =
                    decode_sync_payload_gzip(&plain, MAX_SYNC_UNPACKED_BYTES).unwrap();
                assert_eq!(p.default_search_engine.as_deref(), Some("duckduckgo"));
                assert_eq!(p.site_zoom.get("https://github.com"), Some(&1.15));
                assert_eq!(p.keepalive_interval_minutes, Some(120));
            }
            UserVaultCategory::FingerprintProfile => {
                assert!(std::str::from_utf8(&plain).unwrap().contains("WeChat Shop 1"));
            }
            _ => {}
        }
        verified_categories.insert(cat);
    }
    assert!(verified_fp_session, "fp_session_v1:<pid> must round-trip cleanly");
    assert_eq!(verified_categories.len(), 7);
}
