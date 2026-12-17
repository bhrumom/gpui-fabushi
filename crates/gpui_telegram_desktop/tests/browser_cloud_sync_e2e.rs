//! End-to-end desktop cloud browser sync verification (`gpui_telegram_desktop`):
//! 1. `BrowserPreferences` backwards-compatible deserialization (old JSON without `sync` enables
//!    all 7 Chrome-style browser sync toggles by default).
//! 2. Full Device A -> Real HTTP Vault Server (via `TelegramClient`) -> Fresh Device B sync through
//!    `push_all_local_vault_items_with_context` and `pull_and_apply_user_vault_items_with_context`:
//!    - Active cookies + per-origin `localStorage` from a live `BrowserSessionBackend`
//!    - Saved website logins (`CredentialVault`)
//!    - Browsing history (`CefEngineHost` SQLite)
//!    - Persistent bookmarks (`CefEngineHost` JSON)
//!    - Open tabs & recently closed tabs
//!    - Site permissions, per-site zoom levels, and portable `BrowserPreferences` (keeping
//!      machine-specific `preferred_engine` local)
//! 3. Fingerprint deduplication (second push with identical state uploads 0 redundant items).
//! 4. Clear-history & Clear-all browsing data watermark propagation from Device A -> Device B.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bot_browser::browser_sync::{
    BROWSER_SYNC_SCHEMA_VERSION, BrowserTabsSyncPayload, SyncedBrowserTab, SyncedClosedBrowserTab,
};
use bot_browser::e2ee_sync::{AccountSyncWrapKey, UserVaultCrypto};
use bot_browser::engine::CefEngineHost;
use bot_browser::engine::prompts::SiteSetting;
use bot_browser::engine::protocol::PermissionKind;
use bot_browser::types::BotBrowserError;
use bot_browser::{
    ActionOutcome, BrowserBackendKind, BrowserCookie, BrowserProfileStore, BrowserSessionBackend,
    BrowserSnapshot, CredentialVault, KeyInputEvent, LocalStorageMap, NavigationResult,
    PointerInputEvent, SameSitePolicy, SemanticLocator,
};
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::app::preferences::{BrowserPreferences, BrowserSyncPreferences};
use gpui_telegram_desktop::views::app_shell::shell_bot_browser::{
    pull_and_apply_user_vault_items_with_context, push_all_local_vault_items_with_context,
};
use gpui_telegram_desktop::views::app_shell::shell_browser_sync::BrowserSyncLocalContext;
use gpui_telegram_proto::user_vault::{
    UpsertUserVaultItemRequest, UpsertUserVaultItemResponse, UserVaultItemDto,
    UserVaultSyncPullResponse,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct LiveSessionMockBackend {
    cookies: Mutex<Vec<BrowserCookie>>,
    local_storage: Mutex<LocalStorageMap>,
}

impl LiveSessionMockBackend {
    fn new(cookies: Vec<BrowserCookie>, local_storage: LocalStorageMap) -> Self {
        Self {
            cookies: Mutex::new(cookies),
            local_storage: Mutex::new(local_storage),
        }
    }
}

#[async_trait]
impl BrowserSessionBackend for LiveSessionMockBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
        Ok(NavigationResult {
            url: url.to_string(),
            origin: url.to_string(),
            title: "Mock".to_string(),
            duration_ms: 1,
            backend: BrowserBackendKind::MockCdp,
        })
    }

    async fn go_back(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn go_forward(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn reload(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok("https://github.com/settings".to_string())
    }

    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok("GitHub Settings".to_string())
    }

    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        Ok(BrowserSnapshot::default())
    }

    async fn eval_js(&self, _script: &str) -> Result<serde_json::Value, BotBrowserError> {
        Ok(serde_json::Value::Null)
    }

    async fn click_locator(
        &self,
        _locator: &SemanticLocator,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "click".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn fill_locator(
        &self,
        _locator: &SemanticLocator,
        _value: &str,
        _is_secret: bool,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "fill".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn press_key(&self, _key: &str) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "press_key".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn wait_for_locator(
        &self,
        _locator: &SemanticLocator,
        _timeout_ms: u64,
    ) -> Result<ActionOutcome, BotBrowserError> {
        Ok(ActionOutcome {
            ok: true,
            operation: "wait_for".to_string(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }

    async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        Ok(Vec::new())
    }

    async fn export_cookies(
        &self,
        _domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        Ok(self.cookies.lock().unwrap().clone())
    }

    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        *self.cookies.lock().unwrap() = cookies.to_vec();
        Ok(cookies.len())
    }

    async fn import_local_storage(
        &self,
        storage: &LocalStorageMap,
    ) -> Result<usize, BotBrowserError> {
        let mut guard = self.local_storage.lock().unwrap();
        let mut count = 0;
        for (orig, kv) in storage {
            let entry = guard.entry(orig.clone()).or_default();
            for (k, v) in kv {
                entry.insert(k.clone(), v.clone());
                count += 1;
            }
        }
        Ok(count)
    }

    async fn export_local_storage(&self) -> Result<LocalStorageMap, BotBrowserError> {
        Ok(self.local_storage.lock().unwrap().clone())
    }

    async fn dispatch_pointer_event(
        &self,
        _event: PointerInputEvent,
    ) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }

    async fn close(&self) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

#[derive(Default)]
struct InMemoryVaultServerState {
    revision: i64,
    items: BTreeMap<(String, String), UserVaultItemDto>,
}

/// Starts a lightweight real HTTP/1.1 loopback server implementing `/api/v1/user-vault/items*`
/// so `TelegramClient` runs real HTTP serialization, auth headers, and revision tracking.
async fn spawn_loopback_vault_server() -> (String, Arc<Mutex<InMemoryVaultServerState>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let state = Arc::new(Mutex::new(InMemoryVaultServerState::default()));
    let state_bg = Arc::clone(&state);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state_bg);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(4096);
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let mut lines = head.lines();
                let req_line = lines.next().unwrap_or("");
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let target = parts.next().unwrap_or("");

                let mut content_len = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                while buf.len() < header_end + content_len {
                    let Ok(n) = stream.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body_bytes = &buf[header_end..header_end.saturating_add(content_len).min(buf.len())];
                let (path, query) = target.split_once('?').unwrap_or((target, ""));

                let (status, resp_json) = if method == "GET" && path == "/api/v1/user-vault/items" {
                    let since_rev = query
                        .split('&')
                        .find_map(|p| p.strip_prefix("since_revision="))
                        .and_then(|v| v.parse::<i64>().ok())
                        .unwrap_or(0);
                    let guard = st.lock().unwrap();
                    let items: Vec<UserVaultItemDto> = guard
                        .items
                        .values()
                        .filter(|i| i.revision > since_rev)
                        .cloned()
                        .collect();
                    let resp = UserVaultSyncPullResponse {
                        latest_revision: guard.revision,
                        items,
                    };
                    ("200 OK", serde_json::to_string(&resp).unwrap())
                } else if method == "PUT" && path.starts_with("/api/v1/user-vault/items/") {
                    let rest = &path["/api/v1/user-vault/items/".len()..];
                    if let Some((cat, key)) = rest.split_once('/') {
                        let req: UpsertUserVaultItemRequest =
                            serde_json::from_slice(body_bytes).expect("parse upsert req");
                        let mut guard = st.lock().unwrap();
                        guard.revision += 1;
                        let rev = guard.revision;
                        let dto = UserVaultItemDto {
                            category: cat.to_string(),
                            item_key: key.to_string(),
                            revision: rev,
                            nonce_b64: req.nonce_b64,
                            ciphertext_b64: req.ciphertext_b64,
                            deleted: req.deleted,
                            updated_at_ms: 1_750_000_000_000 + rev,
                        };
                        guard
                            .items
                            .insert((cat.to_string(), key.to_string()), dto);
                        let resp = UpsertUserVaultItemResponse {
                            ok: true,
                            category: cat.to_string(),
                            item_key: key.to_string(),
                            revision: rev,
                            updated_at_ms: 1_750_000_000_000 + rev,
                        };
                        ("200 OK", serde_json::to_string(&resp).unwrap())
                    } else {
                        ("400 Bad Request", r#"{"error":"bad path"}"#.to_string())
                    }
                } else {
                    ("404 Not Found", r#"{"error":"not found"}"#.to_string())
                };

                let http_resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_json}",
                    resp_json.len()
                );
                let _ = stream.write_all(http_resp.as_bytes()).await;
            });
        }
    });

    (format!("http://{}", addr), state)
}

#[test]
fn test_browser_preferences_legacy_json_defaults_all_sync_toggles_enabled() {
    let legacy_json = r#"{
        "preferred_engine": "wkwebview",
        "default_search_engine": "bing",
        "open_links_in_builtin_browser": true,
        "auto_open_agent_pages": false
    }"#;
    let parsed: BrowserPreferences =
        serde_json::from_str(legacy_json).expect("legacy BrowserPreferences must deserialize");
    assert_eq!(parsed.default_search_engine, "bing");
    assert_eq!(parsed.sync, BrowserSyncPreferences::default());
    assert!(parsed.sync.sync_enabled);
    assert!(parsed.sync.sync_sessions_and_cookies);
    assert!(parsed.sync.sync_passwords);
    assert!(parsed.sync.sync_history);
    assert!(parsed.sync.sync_bookmarks);
    assert!(parsed.sync.sync_open_tabs);
    assert!(parsed.sync.sync_settings);
}

#[test]
fn test_desktop_device_a_to_fresh_device_b_full_browser_sync_and_wipe_e2e() {
    let user_id = 77_001u64;
    let wrap_key = AccountSyncWrapKey::from_bytes([0x3Cu8; 32]);
    let (env, key_a, _recovery) =
        UserVaultCrypto::initialize_with_account_key(user_id, &wrap_key).expect("init vault");
    let key_b =
        UserVaultCrypto::unlock_with_account_key(user_id, &env, &wrap_key).expect("unlock dev B");

    let dev_a_dir = TempDir::new().expect("dev_a");
    let dev_b_dir = TempDir::new().expect("dev_b");

    let rt = tokio::runtime::Runtime::new().expect("tokio rt");
    let (base_url, _server_state) = rt.block_on(spawn_loopback_vault_server());

    let client_a = TelegramClient::new(ClientConfig {
        server_url: base_url.clone(),
        ..Default::default()
    });
    let client_b = TelegramClient::new(ClientConfig {
        server_url: base_url,
        ..Default::default()
    });
    let epoch_a = client_a.session_epoch();
    let epoch_b = client_b.session_epoch();

    // Populate Device A across ALL 6 browser domains
    let host_a = CefEngineHost::new(dev_a_dir.path());
    host_a.record_history("https://github.com/bhrumom/gpui-fabushi", "Fabushi Repo", None);
    host_a.record_history("https://linear.app/team/inbox", "Linear Inbox", None);
    host_a.upsert_bookmark(
        "https://github.com/bhrumom/gpui-fabushi",
        "Fabushi Repo",
        "Work",
        None,
    );
    host_a.set_site_permission(
        "https://meet.example.com",
        PermissionKind::Microphone,
        SiteSetting::Allow,
    );
    host_a.merge_site_zoom_from_sync(&BTreeMap::from([("https://github.com".to_string(), 1.2)]));

    let vault_a = CredentialVault::open_in_memory(&key_a).expect("vault A");
    vault_a
        .store_credential(
            "https://github.com",
            "alice@example.com",
            "SuperSecretGH!99",
            Some("JBSWY3DPEHPK3PXP"),
            Some("alice@example.com"),
            None,
        )
        .expect("store credential A");

    let live_backend_a: Arc<dyn BrowserSessionBackend> = Arc::new(LiveSessionMockBackend::new(
        vec![
            BrowserCookie {
                name: "user_session".to_string(),
                value: "gh_live_cookie_xyz".to_string(),
                domain: ".github.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(2_000_000_000),
                host_only: false,
                session: false,
            },
            BrowserCookie {
                name: "dev_localhost".to_string(),
                value: "must_not_sync".to_string(),
                domain: "127.0.0.1".to_string(),
                path: "/".to_string(),
                secure: false,
                http_only: false,
                same_site: None,
                expires: None,
                host_only: true,
                session: true,
            },
        ],
        BTreeMap::from([(
            "https://linear.app".to_string(),
            BTreeMap::from([("linear_auth".to_string(), "jwt_token_abc".to_string())]),
        )]),
    ));

    let mut prefs_a = BrowserPreferences::default();
    prefs_a.default_search_engine = "duckduckgo".to_string();
    prefs_a.preferred_engine = "cef".to_string(); // machine-specific: must NOT overwrite Device B
    prefs_a.agent_allowed_origins = vec!["https://github.com".to_string()];

    let tabs_a = BrowserTabsSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        tabs: vec![SyncedBrowserTab {
            id: "tab-1".to_string(),
            title: "Fabushi Repo".to_string(),
            url: "https://github.com/bhrumom/gpui-fabushi".to_string(),
            nav_history: vec!["https://github.com/bhrumom/gpui-fabushi".to_string()],
            nav_index: 0,
            profile_id: "default".to_string(),
            updated_at_ms: 100_000,
        }],
        active_tab_id: Some("tab-1".to_string()),
        closed_tabs: vec![SyncedClosedBrowserTab {
            title: "Linear".to_string(),
            url: "https://linear.app/team/inbox".to_string(),
            closed_at_ms: 99_000,
        }],
        source_device: "Device-A".to_string(),
        updated_at_ms: 100_000,
    };

    let ctx_a = BrowserSyncLocalContext {
        user_browser_dir: dev_a_dir.path().to_path_buf(),
        cef_host: Arc::clone(&host_a),
        fingerprint_host_pool: None,
        sync_prefs: BrowserSyncPreferences::default(),
        browser_prefs: prefs_a,
        tabs_payload: Some(tabs_a),
        live_backends: vec![live_backend_a],
        cef_http_tabs: Vec::new(),
        fingerprint_cef_http_tabs: HashMap::new(),
        session_cleared_before_ms: 0,
        device_name: "Device-A".to_string(),
    };

    let mut rev_a = 0i64;
    let mut fps_a: HashMap<String, String> = HashMap::new();
    let profiles_a = dev_a_dir.path().join("profiles");

    let push_report_1 = rt
        .block_on(push_all_local_vault_items_with_context(
            &client_a,
            Some(("tok_alice", epoch_a)),
            &key_a,
            user_id,
            &vault_a,
            &profiles_a,
            None,
            &mut rev_a,
            Some(&ctx_a),
            Some(&mut fps_a),
        ))
        .expect("Device A push 1");
    assert_eq!(push_report_1.passwords_pushed, 1);
    assert_eq!(push_report_1.browser_sync.session_cookies_pushed, 1); // localhost excluded!
    assert_eq!(push_report_1.browser_sync.local_storage_origins_pushed, 1);
    assert_eq!(push_report_1.browser_sync.history_pushed, 2);
    assert_eq!(push_report_1.browser_sync.bookmarks_pushed, 1);
    assert_eq!(push_report_1.browser_sync.tabs_pushed, 1);
    assert!(push_report_1.browser_sync.settings_pushed);

    // Fingerprint dedup: pushing again with unchanged data uploads 0 browser sync items
    let push_report_dup = rt
        .block_on(push_all_local_vault_items_with_context(
            &client_a,
            Some(("tok_alice", epoch_a)),
            &key_a,
            user_id,
            &vault_a,
            &profiles_a,
            None,
            &mut rev_a,
            Some(&ctx_a),
            Some(&mut fps_a),
        ))
        .expect("Device A dedup push");
    assert_eq!(push_report_dup.browser_sync.session_cookies_pushed, 0);
    assert_eq!(push_report_dup.browser_sync.history_pushed, 0);
    assert_eq!(push_report_dup.browser_sync.bookmarks_pushed, 0);
    assert_eq!(push_report_dup.browser_sync.tabs_pushed, 0);
    assert!(!push_report_dup.browser_sync.settings_pushed);

    // Fresh Device B (completely empty local stores) pulls from cloud!
    let host_b = CefEngineHost::new(dev_b_dir.path());
    let vault_b = CredentialVault::open_in_memory(&key_b).expect("vault B");
    let ctx_b = BrowserSyncLocalContext {
        user_browser_dir: dev_b_dir.path().to_path_buf(),
        cef_host: Arc::clone(&host_b),
        fingerprint_host_pool: None,
        sync_prefs: BrowserSyncPreferences::default(),
        browser_prefs: BrowserPreferences::default(),
        tabs_payload: None,
        live_backends: Vec::new(),
        cef_http_tabs: Vec::new(),
        fingerprint_cef_http_tabs: HashMap::new(),
        session_cleared_before_ms: 0,
        device_name: "Device-B".to_string(),
    };
    let profiles_b = dev_b_dir.path().join("profiles");

    let pull_b = rt
        .block_on(pull_and_apply_user_vault_items_with_context(
            &client_b,
            Some(("tok_alice", epoch_b)),
            &key_b,
            user_id,
            &vault_b,
            &profiles_b,
            0,
            Some(&ctx_b),
        ))
        .expect("Device B pull");

    // Verify ALL 6 browser domains restored on fresh Device B!
    // 1. Active cookies + localStorage persisted & returned for live hydration
    assert_eq!(pull_b.browser_sync.session_cookies_applied, 1);
    assert_eq!(pull_b.browser_sync.synced_cookies[0].value, "gh_live_cookie_xyz");
    assert_eq!(
        pull_b
            .browser_sync
            .synced_local_storage
            .get("https://linear.app")
            .and_then(|m| m.get("linear_auth"))
            .map(String::as_str),
        Some("jwt_token_abc")
    );
    let store_b = BrowserProfileStore::new(dev_b_dir.path());
    assert_eq!(store_b.load_cookies("default", None).unwrap().len(), 1);
    assert!(
        store_b
            .load_local_storage("default", None)
            .unwrap()
            .contains_key("https://linear.app")
    );

    // 2. Saved password restored in Device B's CredentialVault
    assert_eq!(pull_b.passwords_applied, 1);
    let creds_b = vault_b.list_for_origin("https://github.com").unwrap();
    assert_eq!(creds_b.len(), 1);
    let decrypted_b = vault_b
        .decrypt_for_origin(&creds_b[0].credential_id, "https://github.com", None)
        .unwrap();
    assert_eq!(decrypted_b.username.as_str(), "alice@example.com");
    assert_eq!(decrypted_b.password.as_str(), "SuperSecretGH!99");
    assert!(decrypted_b.totp_secret.is_some());

    // 3. Browsing history restored in Device B's SQLite store
    assert_eq!(host_b.history_count(), 2);

    // 4. Bookmarks restored in Device B's JSON store
    assert!(host_b.is_bookmarked("https://github.com/bhrumom/gpui-fabushi"));

    // 5. Open tabs & recently closed tabs returned for BrowserWorkspace hydration
    let synced_tabs_b = pull_b.browser_sync.synced_tabs.expect("synced tabs");
    assert_eq!(synced_tabs_b.tabs.len(), 1);
    assert_eq!(synced_tabs_b.closed_tabs.len(), 1);

    // 6. Site permissions, site zoom, and portable BrowserPreferences restored
    assert_eq!(host_b.list_all_site_permissions().len(), 1);
    assert_eq!(
        host_b.export_site_zoom_for_sync().get("https://github.com"),
        Some(&1.2)
    );
    let synced_settings_b = pull_b.browser_sync.synced_settings.expect("synced settings");
    assert_eq!(
        synced_settings_b.default_search_engine.as_deref(),
        Some("duckduckgo")
    );

    // 7. Clear-history & Clear-all browsing data watermark propagation: Device A wipes -> Device B wipes!
    host_a.clear_history();
    let store_a = BrowserProfileStore::new(dev_a_dir.path());
    store_a.save_cookies("default", None, &[]).unwrap();
    store_a
        .save_local_storage("default", None, &BTreeMap::new())
        .unwrap();
    let wipe_ts = chrono::Utc::now().timestamp_millis() + 10_000;
    let ctx_a_wiped = BrowserSyncLocalContext {
        live_backends: Vec::new(),
        session_cleared_before_ms: wipe_ts,
        ..ctx_a
    };
    fps_a.clear();
    rt.block_on(push_all_local_vault_items_with_context(
        &client_a,
        Some(("tok_alice", epoch_a)),
        &key_a,
        user_id,
        &vault_a,
        &profiles_a,
        None,
        &mut rev_a,
        Some(&ctx_a_wiped),
        Some(&mut fps_a),
    ))
    .expect("Device A wipe push");

    let pull_b_wiped = rt
        .block_on(pull_and_apply_user_vault_items_with_context(
            &client_b,
            Some(("tok_alice", epoch_b)),
            &key_b,
            user_id,
            &vault_b,
            &profiles_b,
            pull_b.latest_revision,
            Some(&ctx_b),
        ))
        .expect("Device B pull after wipe");
    assert_eq!(host_b.history_count(), 0, "cleared history must propagate to Device B");
    assert_eq!(
        pull_b_wiped.browser_sync.session_cookies_applied, 0,
        "cleared cookies watermark must wipe Device B session cookies"
    );
    assert!(
        store_b.load_cookies("default", None).unwrap().is_empty(),
        "Device B disk cookie store must be wiped"
    );
}

#[test]
fn test_browser_sync_strips_wechat_uuid_and_avoids_reinjecting_unchanged_disk_cookies() {
    use bot_browser::UserVaultCategory;
    use bot_browser::browser_sync::{
        BROWSER_SESSION_SYNC_ITEM_KEY, BrowserSessionSyncPayload, MAX_SYNC_COMPRESSED_BYTES,
        encode_sync_payload_gzip,
    };
    use gpui_telegram_desktop::views::app_shell::shell_browser_sync::{
        BrowserSyncPullApplyData, apply_pulled_browser_sync_item,
    };

    let dir = TempDir::new().expect("tempdir");
    let host = CefEngineHost::new(dir.path());
    let ctx = BrowserSyncLocalContext {
        user_browser_dir: dir.path().to_path_buf(),
        cef_host: Arc::clone(&host),
        fingerprint_host_pool: None,
        sync_prefs: BrowserSyncPreferences::default(),
        browser_prefs: BrowserPreferences::default(),
        tabs_payload: None,
        live_backends: Vec::new(),
        cef_http_tabs: Vec::new(),
        fingerprint_cef_http_tabs: HashMap::new(),
        session_cleared_before_ms: 0,
        device_name: "MacBook-Test".to_string(),
    };

    let now_secs = chrono::Utc::now().timestamp();
    // Simulate a legacy cloud vault item created before v2.68.1 containing:
    // - poisoned `.mp.weixin.qq.com` `uuid` (ephemeral login nonce)
    // - poisoned `.mp.weixin.qq.com` `slave_sid` (should normalize to host-only)
    // - normal `.github.com` `user_session`
    let legacy_remote = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: vec![
            BrowserCookie {
                name: "uuid".to_string(),
                value: "stale_poison_uuid_999".to_string(),
                domain: ".mp.weixin.qq.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: None,
                host_only: false,
                session: true,
            },
            BrowserCookie {
                name: "slave_sid".to_string(),
                value: "wechat_live_sid_123".to_string(),
                domain: ".mp.weixin.qq.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(now_secs + 86_400),
                host_only: false,
                session: false,
            },
            BrowserCookie {
                name: "user_session".to_string(),
                value: "gh_tok_abc".to_string(),
                domain: ".github.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(now_secs + 86_400),
                host_only: false,
                session: false,
            },
        ],
        local_storage: BTreeMap::new(),
        cleared_before_ms: 0,
        updated_at_ms: chrono::Utc::now().timestamp_millis() + 5_000,
    };
    let encoded = encode_sync_payload_gzip(&legacy_remote, MAX_SYNC_COMPRESSED_BYTES)
        .expect("encode legacy payload");

    // First pull on clean device: applies `slave_sid` (normalized host-only!) and `user_session`,
    // and completely drops `uuid`.
    let mut out1 = BrowserSyncPullApplyData::default();
    let applied1 = apply_pulled_browser_sync_item(
        UserVaultCategory::BrowserCookie,
        BROWSER_SESSION_SYNC_ITEM_KEY,
        &encoded,
        &ctx,
        &mut out1,
    )
    .expect("first pull");
    assert!(applied1);
    assert_eq!(out1.session_cookies_applied, 2);
    assert_eq!(out1.synced_cookies.len(), 2);
    assert!(
        !out1.synced_cookies.iter().any(|c| c.name == "uuid"),
        "ephemeral WeChat uuid must never be hydrated into live browsers"
    );
    let sid = out1
        .synced_cookies
        .iter()
        .find(|c| c.name == "slave_sid")
        .expect("slave_sid hydrated");
    assert_eq!(sid.domain, "mp.weixin.qq.com");
    assert!(sid.host_only, "slave_sid must be normalized to host_only=true");

    // Second pull with identical remote state: `out2.synced_cookies` MUST be empty so unchanged
    // disk cookies are never re-injected over live browser sessions.
    let mut out2 = BrowserSyncPullApplyData::default();
    let applied2 = apply_pulled_browser_sync_item(
        UserVaultCategory::BrowserCookie,
        BROWSER_SESSION_SYNC_ITEM_KEY,
        &encoded,
        &ctx,
        &mut out2,
    )
    .expect("second pull");
    assert!(applied2);
    assert_eq!(out2.session_cookies_applied, 2);
    assert!(
        out2.synced_cookies.is_empty(),
        "unchanged cookies must not be re-injected over live tabs"
    );
}

#[test]
fn test_multi_account_fingerprint_profiles_isolated_sessions_and_keepalive_prefs_e2e() {
    use bot_browser::{CreateFingerprintProfileInput, FingerprintProfileManager};
    use browser_policy::{OsFamily, ProxyProfileSpec, ProxyProtocol};

    let user_id = 88_002u64;
    let wrap_key = AccountSyncWrapKey::from_bytes([0x5Au8; 32]);
    let (env, key_a, _recovery) =
        UserVaultCrypto::initialize_with_account_key(user_id, &wrap_key).expect("init vault");
    let key_b =
        UserVaultCrypto::unlock_with_account_key(user_id, &env, &wrap_key).expect("unlock dev B");

    let dev_a_dir = TempDir::new().expect("dev_a");
    let dev_b_dir = TempDir::new().expect("dev_b");

    let rt = tokio::runtime::Runtime::new().expect("tokio rt");
    let (base_url, _server_state) = rt.block_on(spawn_loopback_vault_server());

    let client_a = TelegramClient::new(ClientConfig {
        server_url: base_url.clone(),
        ..Default::default()
    });
    let client_b = TelegramClient::new(ClientConfig {
        server_url: base_url,
        ..Default::default()
    });
    let epoch_a = client_a.session_epoch();
    let epoch_b = client_b.session_epoch();

    // Device A creates two distinct multi-account fingerprint profiles (Account 1 & Account 2)
    // with sealed proxy credentials and completely isolated site cookies + localStorage.
    let fp_mgr_a = FingerprintProfileManager::open_default(dev_a_dir.path()).expect("fp mgr A");
    let prof_1 = fp_mgr_a
        .create_profile(CreateFingerprintProfileInput {
            name: Some("WeChat Shop #1".to_string()),
            os_family: Some(OsFamily::MacOs),
            proxy: Some(ProxyProfileSpec {
                protocol: ProxyProtocol::Socks5,
                host: "proxy-us1.example.com".to_string(),
                port: 1080,
                has_credentials: true,
                credential_ref: None,
                bypass_list: Vec::new(),
                remote_dns: true,
                fail_closed: true,
            }),
            proxy_username: Some("acct1_user".to_string()),
            proxy_password: Some("acct1_secret_pw!".to_string()),
            ..Default::default()
        })
        .expect("create prof 1");
    let prof_2 = fp_mgr_a
        .create_profile(CreateFingerprintProfileInput {
            name: Some("WeChat Shop #2".to_string()),
            os_family: Some(OsFamily::Windows),
            ..Default::default()
        })
        .expect("create prof 2");
    let pid_1 = prof_1.spec.profile_id.clone();
    let pid_2 = prof_2.spec.profile_id.clone();

    let now_secs = chrono::Utc::now().timestamp();
    let store_a = BrowserProfileStore::new(dev_a_dir.path());
    // Default browser login
    store_a
        .save_cookies(
            "default",
            None,
            &[BrowserCookie {
                name: "SID".to_string(),
                value: "default_google_sid".to_string(),
                domain: ".google.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(now_secs + 86_400),
                host_only: false,
                session: false,
            }],
        )
        .unwrap();
    // Fingerprint Profile 1 isolated login (WeChat Account 1)
    store_a
        .save_cookies(
            &pid_1,
            None,
            &[BrowserCookie {
                name: "slave_sid".to_string(),
                value: "fp1_wechat_sid_alpha".to_string(),
                domain: "mp.weixin.qq.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(now_secs + 86_400),
                host_only: true,
                session: false,
            }],
        )
        .unwrap();
    store_a
        .save_local_storage(
            &pid_1,
            None,
            &BTreeMap::from([(
                "https://mp.weixin.qq.com".to_string(),
                BTreeMap::from([("shop_id".to_string(), "shop_alpha_001".to_string())]),
            )]),
        )
        .unwrap();
    // Fingerprint Profile 2 isolated login (WeChat Account 2)
    store_a
        .save_cookies(
            &pid_2,
            None,
            &[BrowserCookie {
                name: "slave_sid".to_string(),
                value: "fp2_wechat_sid_beta".to_string(),
                domain: "mp.weixin.qq.com".to_string(),
                path: "/".to_string(),
                secure: true,
                http_only: true,
                same_site: Some(SameSitePolicy::Lax),
                expires: Some(now_secs + 86_400),
                host_only: true,
                session: false,
            }],
        )
        .unwrap();
    store_a
        .save_local_storage(
            &pid_2,
            None,
            &BTreeMap::from([(
                "https://mp.weixin.qq.com".to_string(),
                BTreeMap::from([("shop_id".to_string(), "shop_beta_002".to_string())]),
            )]),
        )
        .unwrap();

    let host_a = CefEngineHost::new(dev_a_dir.path());
    let vault_a = CredentialVault::open_in_memory(&key_a).expect("vault A");
    let mut prefs_a = BrowserPreferences::default();
    prefs_a.session_keepalive.enabled = true;
    prefs_a.session_keepalive.interval_minutes = 60;
    prefs_a.session_keepalive.keep_alive_fingerprint_profiles = true;
    prefs_a.session_keepalive.excluded_domains = vec!["bank.example.com".to_string()];

    let ctx_a = BrowserSyncLocalContext {
        user_browser_dir: dev_a_dir.path().to_path_buf(),
        cef_host: Arc::clone(&host_a),
        fingerprint_host_pool: None,
        sync_prefs: BrowserSyncPreferences::default(),
        browser_prefs: prefs_a,
        tabs_payload: None,
        live_backends: Vec::new(),
        cef_http_tabs: Vec::new(),
        fingerprint_cef_http_tabs: HashMap::new(),
        session_cleared_before_ms: 0,
        device_name: "Device-A-FP".to_string(),
    };
    let mut rev_a = 0i64;
    let mut fps_a: HashMap<String, String> = HashMap::new();
    let profiles_a = dev_a_dir.path().join("profiles");

    let push_a = rt
        .block_on(push_all_local_vault_items_with_context(
            &client_a,
            Some(("tok_multi", epoch_a)),
            &key_a,
            user_id,
            &vault_a,
            &profiles_a,
            None,
            &mut rev_a,
            Some(&ctx_a),
            Some(&mut fps_a),
        ))
        .expect("Device A push multi-account");
    assert_eq!(push_a.fingerprint_profiles_pushed, 2);
    assert_eq!(push_a.browser_sync.fingerprint_sessions_pushed, 2);
    assert_eq!(push_a.browser_sync.fingerprint_cookies_pushed, 2);

    // Second push with unchanged state uploads 0 redundant fingerprint items or sessions
    let push_a_dup = rt
        .block_on(push_all_local_vault_items_with_context(
            &client_a,
            Some(("tok_multi", epoch_a)),
            &key_a,
            user_id,
            &vault_a,
            &profiles_a,
            None,
            &mut rev_a,
            Some(&ctx_a),
            Some(&mut fps_a),
        ))
        .expect("Device A dedup push");
    assert_eq!(push_a_dup.fingerprint_profiles_pushed, 0);
    assert_eq!(push_a_dup.browser_sync.fingerprint_sessions_pushed, 0);

    // Fresh Device B pulls and restores BOTH fingerprint profile configs (+ sealed proxy creds)
    // AND strictly isolated cookies + localStorage per profile with zero leakage!
    let host_b = CefEngineHost::new(dev_b_dir.path());
    let vault_b = CredentialVault::open_in_memory(&key_b).expect("vault B");
    let ctx_b = BrowserSyncLocalContext {
        user_browser_dir: dev_b_dir.path().to_path_buf(),
        cef_host: Arc::clone(&host_b),
        fingerprint_host_pool: None,
        sync_prefs: BrowserSyncPreferences::default(),
        browser_prefs: BrowserPreferences::default(),
        tabs_payload: None,
        live_backends: Vec::new(),
        cef_http_tabs: Vec::new(),
        fingerprint_cef_http_tabs: HashMap::new(),
        session_cleared_before_ms: 0,
        device_name: "Device-B-FP".to_string(),
    };
    let profiles_b = dev_b_dir.path().join("profiles");

    let pull_b = rt
        .block_on(pull_and_apply_user_vault_items_with_context(
            &client_b,
            Some(("tok_multi", epoch_b)),
            &key_b,
            user_id,
            &vault_b,
            &profiles_b,
            0,
            Some(&ctx_b),
        ))
        .expect("Device B pull multi-account");
    assert_eq!(pull_b.fingerprint_profiles_applied, 2);
    assert!(pull_b.browser_sync.fingerprint_profiles_changed);
    assert_eq!(pull_b.browser_sync.fingerprint_sessions.len(), 2);

    // Verify fingerprint profile configs & proxy credentials restored on Device B
    let fp_mgr_b = FingerprintProfileManager::open_default(dev_b_dir.path()).expect("fp mgr B");
    let list_b = fp_mgr_b.list_profiles().expect("list B");
    assert_eq!(list_b.len(), 2);
    let rec_1_b = fp_mgr_b.get_profile(&pid_1).expect("get prof 1 on B");
    assert_eq!(rec_1_b.spec.proxy.host, "proxy-us1.example.com");
    assert_eq!(rec_1_b.spec.proxy.port, 1080);
    let creds_1_b = fp_mgr_b
        .resolve_proxy_credentials(&pid_1)
        .expect("resolve proxy 1 creds")
        .expect("proxy 1 creds present");
    assert_eq!(creds_1_b.username, "acct1_user");
    assert_eq!(creds_1_b.password, "acct1_secret_pw!");

    // Verify STRICT isolation of default, profile 1, and profile 2 cookies & localStorage on Device B
    let store_b = BrowserProfileStore::new(dev_b_dir.path());
    let def_cookies = store_b.load_cookies("default", None).unwrap();
    assert_eq!(def_cookies.len(), 1);
    assert_eq!(def_cookies[0].value, "default_google_sid");

    let fp1_cookies = store_b.load_cookies(&pid_1, None).unwrap();
    assert_eq!(fp1_cookies.len(), 1);
    assert_eq!(fp1_cookies[0].value, "fp1_wechat_sid_alpha");
    let fp1_ls = store_b.load_local_storage(&pid_1, None).unwrap();
    assert_eq!(
        fp1_ls
            .get("https://mp.weixin.qq.com")
            .and_then(|m| m.get("shop_id"))
            .map(String::as_str),
        Some("shop_alpha_001")
    );

    let fp2_cookies = store_b.load_cookies(&pid_2, None).unwrap();
    assert_eq!(fp2_cookies.len(), 1);
    assert_eq!(fp2_cookies[0].value, "fp2_wechat_sid_beta");
    let fp2_ls = store_b.load_local_storage(&pid_2, None).unwrap();
    assert_eq!(
        fp2_ls
            .get("https://mp.weixin.qq.com")
            .and_then(|m| m.get("shop_id"))
            .map(String::as_str),
        Some("shop_beta_002")
    );

    // Verify keep-alive preferences synced across devices
    let settings_b = pull_b.browser_sync.synced_settings.expect("settings B");
    assert_eq!(settings_b.keepalive_enabled, Some(true));
    assert_eq!(settings_b.keepalive_interval_minutes, Some(60));
    assert_eq!(settings_b.keepalive_fingerprint_profiles, Some(true));
    assert_eq!(
        settings_b.keepalive_excluded_domains,
        vec!["bank.example.com".to_string()]
    );
}


