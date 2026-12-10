use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use aes::Aes128;
use async_trait::async_trait;
use cbc::cipher::generic_array::GenericArray;
use cbc::cipher::{BlockEncryptMut, KeyIvInit};
use pbkdf2::pbkdf2_hmac;
use rusqlite::Connection;
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use bot_browser::vault::{CredentialVault, MemoryMasterKeyStore};
use bot_browser::{
    BotBrowserError, BrowserBackendKind, BrowserCookie, BrowserProfileData, BrowserProfileStore,
    BrowserSessionBackend, BrowserSnapshot, ChromeImportOptions, ChromeImportProbe,
    KeyInputEvent, LocalStorageMap, NoopChromeKeyProvider, NormalizedOrigin,
    PointerInputEvent, ProfileNamespace, SameSitePolicy, SemanticLocator, StaticChromeKeyProvider,
    UnlockedUserVaultKey, UserVaultCategory, classify_probe_io_error,
    import_cookies_from_chrome_sqlite, import_cookies_from_json, import_cookies_from_netscape,
    import_cookies_from_text, is_valid_vault_item_key, probe_chrome_cookies_at,
};

#[test]
fn browser_cookie_and_profile_data_redact_debug_and_zeroize() {
    let mut cookie = BrowserCookie::new("auth_token", "SUPER_SECRET_TOKEN_XYZ", ".x.com");
    cookie.http_only = true;
    cookie.secure = true;
    cookie.same_site = Some(SameSitePolicy::Lax);
    let dbg = format!("{cookie:?}");
    assert!(!dbg.contains("SUPER_SECRET_TOKEN_XYZ"));
    assert!(dbg.contains("[REDACTED]"));

    let mut ls: LocalStorageMap = BTreeMap::new();
    let mut origin_map = BTreeMap::new();
    origin_map.insert("oauth_secret".to_string(), "TOP_SECRET_LS_VALUE".to_string());
    ls.insert("https://x.com".to_string(), origin_map);

    let profile = BrowserProfileData {
        cookies: vec![cookie],
        local_storage: ls,
        updated_at_ms: 1_700_000_000_000,
    };
    let prof_dbg = format!("{profile:?}");
    assert!(!prof_dbg.contains("SUPER_SECRET_TOKEN_XYZ"));
    assert!(!prof_dbg.contains("TOP_SECRET_LS_VALUE"));
    assert!(prof_dbg.contains("cookie_count: 1"));
    assert!(prof_dbg.contains("origin_count: 1"));
}

#[test]
fn import_cookies_from_json_supports_cdp_editthiscookie_and_netscape() {
    // 1. Standard array
    let std_json = r#"[
        {
            "name": "auth_token",
            "value": "tok_123",
            "domain": ".x.com",
            "path": "/",
            "secure": true,
            "httpOnly": true,
            "sameSite": "Lax",
            "expires": 1999999999
        }
    ]"#;
    let c1 = import_cookies_from_json(std_json).expect("std json");
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].name, "auth_token");
    assert_eq!(c1[0].value, "tok_123");
    assert!(c1[0].http_only);
    assert_eq!(c1[0].same_site, Some(SameSitePolicy::Lax));
    assert_eq!(c1[0].expires, Some(1999999999));
    assert!(!c1[0].session);

    // 2. EditThisCookie JSON (float expirationDate, no_restriction / unspecified)
    let etc_json = r#"[
        {
            "domain": ".x.com",
            "expirationDate": 1850000000.75,
            "hostOnly": false,
            "httpOnly": true,
            "name": "ct0",
            "path": "/",
            "sameSite": "no_restriction",
            "secure": true,
            "session": false,
            "value": "csrf_abc"
        },
        {
            "domain": "x.com",
            "hostOnly": true,
            "httpOnly": false,
            "name": "lang",
            "path": "/",
            "sameSite": "unspecified",
            "secure": false,
            "session": true,
            "value": "en"
        }
    ]"#;
    let c2 = import_cookies_from_text(etc_json).expect("editthiscookie");
    assert_eq!(c2.len(), 2);
    assert_eq!(c2[0].same_site, Some(SameSitePolicy::None));
    assert_eq!(c2[0].expires, Some(1850000001));
    assert_eq!(c2[1].same_site, None);
    assert!(c2[1].session);

    // 3. CDP Network.getCookies and raw JSON-RPC wrapper
    let cdp_obj = r#"{"cookies":[{"name":"sid","value":"v1","domain":"example.com"}]}"#;
    assert_eq!(import_cookies_from_json(cdp_obj).unwrap().len(), 1);
    let cdp_rpc = r#"{"id":1,"result":{"cookies":[{"name":"sid2","value":"v2","domain":"example.com"}]}}"#;
    assert_eq!(import_cookies_from_json(cdp_rpc).unwrap().len(), 1);

    // 4. Netscape cookies.txt (with BOM, comments, #HttpOnly_, TRUE/FALSE, 0 session expiry)
    let netscape = "\u{feff}# Netscape HTTP Cookie File\n\
        #HttpOnly_.x.com\tTRUE\t/\tTRUE\t1950000000\tauth_token\tnetscape_secret\n\
        x.com\tFALSE\t/\tFALSE\t0\tguest_id\tg123\n";
    let c4 = import_cookies_from_netscape(netscape).expect("netscape");
    assert_eq!(c4.len(), 2);
    assert!(c4[0].http_only);
    assert!(!c4[0].host_only);
    assert_eq!(c4[0].value, "netscape_secret");
    assert!(!c4[1].http_only);
    assert!(c4[1].host_only);
    assert!(c4[1].session);

    // Also works through import_cookies_from_json auto-delegation
    assert_eq!(import_cookies_from_json(netscape).unwrap().len(), 2);

    // 5. Rejects malformed/injection inputs without echoing secret values
    assert!(import_cookies_from_json("   ").is_err());
    let err_bad_json = import_cookies_from_json("[{bad_secret_token").unwrap_err();
    assert!(!err_bad_json.to_string().contains("bad_secret_token"));

    let err_inj = import_cookies_from_json(
        r#"[{"name":"a","value":"SECRET_CRLF\r\nSet-Cookie: evil=1","domain":"x.com"}]"#,
    )
    .unwrap_err();
    assert!(!err_inj.to_string().contains("SECRET_CRLF"));
}

#[test]
fn browser_profile_store_local_and_e2ee_cookie_sync_roundtrip() {
    let tmp1 = TempDir::new().unwrap();
    let tmp2 = TempDir::new().unwrap();
    let store1 = BrowserProfileStore::new(tmp1.path());
    let store2 = BrowserProfileStore::new(tmp2.path());

    let origin = NormalizedOrigin::parse("https://x.com").unwrap();
    let ns = "x-account-main";

    // Profile key length cap (> 200 char namespace/origin -> <= 128 and valid E2EE item_key)
    let huge_ns = "a".repeat(250);
    let huge_origin = NormalizedOrigin::parse(&format!("https://{}.example.com", "sub".repeat(60))).unwrap();
    let key_long = ProfileNamespace::profile_key_for(&huge_ns, Some(&huge_origin));
    assert!(key_long.len() <= 128, "key len = {}", key_long.len());
    assert!(is_valid_vault_item_key(&key_long));

    let mut c1 = BrowserCookie::new("auth_token", "secret_val_1", ".x.com");
    c1.http_only = true;
    c1.secure = true;
    c1.expires = Some(2_000_000_000);
    c1.session = false;

    let mut c_expired = BrowserCookie::new("old_tok", "stale", ".x.com");
    c_expired.expires = Some(1_000_000);
    c_expired.session = false;

    let mut ls: LocalStorageMap = BTreeMap::new();
    let mut kv = BTreeMap::new();
    kv.insert("theme".to_string(), "dark".to_string());
    kv.insert("draft_id".to_string(), "d-42".to_string());
    ls.insert("https://x.com:443/home".to_string(), kv);

    let data = BrowserProfileData {
        cookies: vec![c1.clone(), c_expired],
        local_storage: ls,
        updated_at_ms: 1_700_000_000_000,
    };

    let dir = store1.save_profile(ns, Some(&origin), &data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("cookies.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let active = store1
        .load_active_cookies(ns, Some(&origin), 1_700_000_000)
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].name, "auth_token");

    // E2EE sync roundtrip via UnlockedUserVaultKey -> UserVaultCategory::BrowserCookie
    let user_key = UnlockedUserVaultKey::from_bytes([0x42u8; 32]);
    let blob = store1
        .seal_to_vault_blob(&user_key, 42, ns, Some(&origin), 1, 16 * 1024 * 1024)
        .unwrap();
    assert_eq!(blob.category, UserVaultCategory::BrowserCookie);

    let (restored_key, restored_data) = store2.restore_from_vault_blob(&user_key, 42, &blob).unwrap();
    assert_eq!(restored_key, BrowserProfileStore::profile_key(ns, Some(&origin)));
    assert_eq!(restored_data.cookies.len(), 2);
    assert_eq!(restored_data.cookies[0].value, "secret_val_1");
    assert_eq!(
        restored_data
            .local_storage
            .get("https://x.com")
            .and_then(|m| m.get("theme"))
            .map(String::as_str),
        Some("dark")
    );

    // Local CredentialVault encrypted backup/restore roundtrip
    let vault = CredentialVault::open_in_memory(&MemoryMasterKeyStore::new()).unwrap();
    store1
        .backup_to_credential_vault(&vault, ns, Some(&origin), 16 * 1024 * 1024)
        .unwrap();
    assert_eq!(vault.list_profile_keys().unwrap().len(), 1);

    let tmp3 = TempDir::new().unwrap();
    let store3 = BrowserProfileStore::new(tmp3.path());
    assert!(
        store3
            .restore_from_credential_vault(&vault, ns, Some(&origin))
            .unwrap()
    );
    let restored3 = store3.load_profile(ns, Some(&origin)).unwrap();
    assert_eq!(restored3.cookies.len(), 2);
    assert_eq!(restored3.cookies[0].value, "secret_val_1");
}

struct LocalHttpBackend {
    client: reqwest::Client,
    cookies: Mutex<Vec<BrowserCookie>>,
    current_url: Mutex<String>,
    last_body: Mutex<String>,
    last_status: Mutex<u16>,
}

impl LocalHttpBackend {
    fn new() -> Self {
        Self {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            cookies: Mutex::new(Vec::new()),
            current_url: Mutex::new(String::new()),
            last_body: Mutex::new(String::new()),
            last_status: Mutex::new(0),
        }
    }

    async fn cookie_header_for(&self, url: &str) -> String {
        let origin = NormalizedOrigin::parse(url).unwrap();
        let guard = self.cookies.lock().await;
        guard
            .iter()
            .filter(|c| c.matches_host(origin.host()))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }

    async fn apply_set_cookies(&self, url: &str, headers: &reqwest::header::HeaderMap) {
        let origin = NormalizedOrigin::parse(url).unwrap();
        let mut guard = self.cookies.lock().await;
        for val in headers.get_all(reqwest::header::SET_COOKIE) {
            if let Ok(s) = val.to_str() {
                if let Some((nv, attrs)) = s.split_once(';').or(Some((s, ""))) {
                    if let Some((name, value)) = nv.split_once('=') {
                        let mut c = BrowserCookie::new(name.trim(), value.trim(), origin.host());
                        c.http_only = attrs.to_ascii_lowercase().contains("httponly");
                        guard.push(c);
                    }
                }
            }
        }
    }
}

#[async_trait]
impl BrowserSessionBackend for LocalHttpBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::MockCdp
    }

    async fn navigate(&self, url: &str) -> Result<bot_browser::NavigationResult, BotBrowserError> {
        let origin = NormalizedOrigin::parse(url)?;
        let cookie_hdr = self.cookie_header_for(url).await;
        let mut req = self.client.get(url);
        if !cookie_hdr.is_empty() {
            req = req.header(reqwest::header::COOKIE, cookie_hdr);
        }
        let resp = req.send().await.map_err(|e| BotBrowserError::Io(e.to_string()))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.text().await.map_err(|e| BotBrowserError::Io(e.to_string()))?;
        self.apply_set_cookies(url, &headers).await;
        *self.current_url.lock().await = url.to_string();
        *self.last_status.lock().await = status;
        *self.last_body.lock().await = body;
        Ok(bot_browser::NavigationResult {
            url: url.to_string(),
            origin: origin.as_str().to_string(),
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
        let u = self.current_url.lock().await.clone();
        self.navigate(&u).await.map(|_| ())
    }
    async fn current_url(&self) -> Result<String, BotBrowserError> {
        Ok(self.current_url.lock().await.clone())
    }
    async fn page_title(&self) -> Result<String, BotBrowserError> {
        Ok("Mock".to_string())
    }
    async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
        let url = self.current_url.lock().await.clone();
        let body = self.last_body.lock().await.clone();
        Ok(BrowserSnapshot {
            url: url.clone(),
            origin: NormalizedOrigin::parse(&url)?.as_str().to_string(),
            title: "Mock".to_string(),
            text_excerpt: body,
            interactive_elements: Vec::new(),
            redacted_field_count: 0,
            ..Default::default()
        })
    }
    async fn eval_js(&self, _script: &str) -> Result<Value, BotBrowserError> {
        Ok(json!(null))
    }
    async fn click_locator(&self, _locator: &SemanticLocator) -> Result<bot_browser::ActionOutcome, BotBrowserError> {
        let base = self.current_url.lock().await.clone();
        let origin = NormalizedOrigin::parse(&base)?;
        let login_url = format!("{}/login", origin.as_str());
        let resp = self
            .client
            .post(&login_url)
            .send()
            .await
            .map_err(|e| BotBrowserError::Io(e.to_string()))?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();
        let body = resp.text().await.map_err(|e| BotBrowserError::Io(e.to_string()))?;
        self.apply_set_cookies(&login_url, &headers).await;
        *self.last_status.lock().await = status;
        *self.last_body.lock().await = body;
        Ok(bot_browser::ActionOutcome {
            ok: true,
            operation: "click_locator".into(),
            duration_ms: 1,
            matched_strategy: Some("test_id".into()),
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }
    async fn fill_locator(&self, _locator: &SemanticLocator, _value: &str, _is_secret: bool) -> Result<bot_browser::ActionOutcome, BotBrowserError> {
        Ok(bot_browser::ActionOutcome {
            ok: true,
            operation: "fill_locator".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }
    async fn press_key(&self, _key: &str) -> Result<bot_browser::ActionOutcome, BotBrowserError> {
        Ok(bot_browser::ActionOutcome {
            ok: true,
            operation: "press_key".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }
    async fn scroll(&self, _dx: f64, _dy: f64) -> Result<bot_browser::ActionOutcome, BotBrowserError> {
        Ok(bot_browser::ActionOutcome {
            ok: true,
            operation: "scroll".into(),
            duration_ms: 1,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
    }
    async fn wait_for_locator(&self, _locator: &SemanticLocator, _timeout_ms: u64) -> Result<bot_browser::ActionOutcome, BotBrowserError> {
        Ok(bot_browser::ActionOutcome {
            ok: true,
            operation: "wait_for_locator".into(),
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
    async fn export_cookies(&self, domain_filter: Option<&str>) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        let guard = self.cookies.lock().await;
        Ok(guard
            .iter()
            .filter(|c| domain_filter.is_none_or(|d| c.matches_host(d)))
            .cloned()
            .collect())
    }
    async fn import_cookies(&self, cookies: &[BrowserCookie]) -> Result<usize, BotBrowserError> {
        let mut guard = self.cookies.lock().await;
        guard.extend(cookies.iter().cloned());
        Ok(cookies.len())
    }
    async fn dispatch_pointer_event(&self, _event: PointerInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
    async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
        Ok(())
    }
}

#[tokio::test]
async fn session_cookie_persistence_reuses_login_on_local_http_server() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let login_hits = Arc::new(AtomicUsize::new(0));
    let login_hits_srv = Arc::clone(&login_hits);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Ok((mut sock, _)) = listener.accept() => {
                    let hits = Arc::clone(&login_hits_srv);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        let has_auth = req.lines().any(|l| {
                            l.to_ascii_lowercase().starts_with("cookie:") && l.contains("auth_token=session_valid_99")
                        });
                        let resp = if first_line.starts_with("POST /login") {
                            hits.fetch_add(1, Ordering::SeqCst);
                            "HTTP/1.1 200 OK\r\nSet-Cookie: auth_token=session_valid_99; Path=/; HttpOnly\r\nContent-Length: 9\r\nConnection: close\r\n\r\nlogged_in".to_string()
                        } else if first_line.starts_with("GET /dashboard") {
                            if has_auth {
                                "HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\nwelcome_dashboard".to_string()
                            } else {
                                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorized".to_string()
                            }
                        } else {
                            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nlogin_page".to_string()
                        };
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            }
        }
    });

    let base_url = format!("http://{addr}");
    let origin = NormalizedOrigin::parse(&base_url).unwrap();
    let tmp = TempDir::new().unwrap();
    let store = BrowserProfileStore::new(tmp.path());

    // Session 1: login, verify dashboard, export cookies to store
    let session1 = LocalHttpBackend::new();
    session1.navigate(&format!("{base_url}/login")).await.unwrap();
    session1
        .click_locator(&SemanticLocator::by_test_id("login-submit"))
        .await
        .unwrap();
    session1
        .navigate(&format!("{base_url}/dashboard"))
        .await
        .unwrap();
    assert_eq!(*session1.last_status.lock().await, 200);
    assert_eq!(session1.snapshot_dom().await.unwrap().text_excerpt, "welcome_dashboard");
    assert_eq!(login_hits.load(Ordering::SeqCst), 1);

    let exported = session1.export_cookies(None).await.unwrap();
    store.save_cookies("x-reuse", Some(&origin), &exported).unwrap();

    // Session 2: fresh backend restores cookies and hits /dashboard without re-logging in
    let session2 = LocalHttpBackend::new();
    let restored = store.load_cookies("x-reuse", Some(&origin)).unwrap();
    session2.import_cookies(&restored).await.unwrap();
    session2
        .navigate(&format!("{base_url}/dashboard"))
        .await
        .unwrap();
    assert_eq!(*session2.last_status.lock().await, 200);
    assert_eq!(session2.snapshot_dom().await.unwrap().text_excerpt, "welcome_dashboard");
    assert_eq!(login_hits.load(Ordering::SeqCst), 1, "must NOT re-hit /login");

    let _ = shutdown_tx.send(());
}

#[test]
fn probe_local_chrome_cookies_handles_not_found_available_and_tcc_eperm() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("Default/Cookies");
    assert_eq!(probe_chrome_cookies_at(&missing), ChromeImportProbe::NotFound);

    // Available file
    let prof_dir = tmp.path().join("Profile 1");
    std::fs::create_dir_all(&prof_dir).unwrap();
    let cookies_path = prof_dir.join("Cookies");
    std::fs::write(&cookies_path, b"SQLite format 3\0test").unwrap();
    match probe_chrome_cookies_at(&cookies_path) {
        ChromeImportProbe::Available {
            path,
            profile_name,
            size_bytes,
            ..
        } => {
            assert_eq!(path, cookies_path);
            assert_eq!(profile_name, "Profile 1");
            assert!(size_bytes > 0);
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Synthetic TCC EPERM (1) and EACCES (13) and ErrorKind::PermissionDenied
    let eperm = std::io::Error::from_raw_os_error(1);
    let eacces = std::io::Error::from_raw_os_error(13);
    let perm_kind = std::io::Error::new(ErrorKind::PermissionDenied, "TCC denied");
    for err in [eperm, eacces, perm_kind] {
        match classify_probe_io_error(&cookies_path, &err) {
            ChromeImportProbe::PermissionDeniedTcc { path, guidance } => {
                assert_eq!(path, cookies_path);
                assert!(!guidance.is_empty());
            }
            other => panic!("expected PermissionDeniedTcc, got {other:?}"),
        }
    }

    // Filesystem 0o000 test when not running as root
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let denied_path = prof_dir.join("CookiesDenied");
        std::fs::write(&denied_path, b"secret").unwrap();
        std::fs::set_permissions(&denied_path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Only assert if OS enforces 0o000 (skip if running as root UID 0).
        if std::fs::File::open(&denied_path).is_err() {
            assert!(matches!(
                probe_chrome_cookies_at(&denied_path),
                ChromeImportProbe::PermissionDeniedTcc { .. }
            ));
        }
        let _ = std::fs::set_permissions(&denied_path, std::fs::Permissions::from_mode(0o600));
    }
}

fn encrypt_chrome_v10(password: &str, plaintext: &[u8]) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2_hmac::<Sha1>(password.as_bytes(), b"saltysalt", 1003, &mut key);

    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = plaintext.to_vec();
    padded.extend(std::iter::repeat_n(pad_len as u8, pad_len));

    let mut enc = cbc::Encryptor::<Aes128>::new_from_slices(&key, &[0x20u8; 16]).unwrap();
    for chunk in padded.chunks_exact_mut(16) {
        enc.encrypt_block_mut(GenericArray::from_mut_slice(chunk));
    }

    let mut out = b"v10".to_vec();
    out.extend_from_slice(&padded);
    out
}

#[test]
fn import_cookies_from_chrome_sqlite_decrypts_v10_and_skips_with_noop() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("Default/Cookies");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let pw = "test-chrome-safe-storage-pw";
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO meta (key, value) VALUES ('version', '24');
         CREATE TABLE cookies (
             host_key TEXT NOT NULL,
             name TEXT NOT NULL,
             value TEXT NOT NULL,
             encrypted_value BLOB NOT NULL,
             path TEXT NOT NULL,
             expires_utc INTEGER NOT NULL,
             is_secure INTEGER NOT NULL,
             is_httponly INTEGER NOT NULL,
             samesite INTEGER NOT NULL
         );",
    )
    .unwrap();

    // Row 1: plaintext cookie
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            ".x.com",
            "lang",
            "en",
            Vec::<u8>::new(),
            "/",
            0i64,
            0i64,
            0i64,
            1i64
        ],
    )
    .unwrap();

    // Row 2: v10 encrypted cookie with Chrome v24 32-byte SHA256(host_key) prefix
    let mut v24_payload = Sha256::digest(b".x.com").to_vec();
    v24_payload.extend_from_slice(b"v24_secret_auth_token");
    let v10_blob = encrypt_chrome_v10(pw, &v24_payload);
    let future_webkit_us = (2_000_000_000i64 + 11_644_473_600i64) * 1_000_000i64;
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            ".x.com",
            "auth_token",
            "",
            v10_blob,
            "/",
            future_webkit_us,
            1i64,
            1i64,
            2i64
        ],
    )
    .unwrap();
    drop(conn);

    // 1. StaticChromeKeyProvider decrypts both plaintext and v10 v24 cookie
    let static_provider = StaticChromeKeyProvider::new(pw);
    assert!(!format!("{static_provider:?}").contains(pw));
    let report = import_cookies_from_chrome_sqlite(
        &db_path,
        &static_provider,
        &ChromeImportOptions {
            domain_filter: Some("x.com".into()),
            include_expired: false,
            skip_undecryptable: false,
        },
    )
    .unwrap();
    assert!(report.used_key_provider);
    assert_eq!(report.imported_count, 2);
    let auth = report
        .cookies
        .iter()
        .find(|c| c.name == "auth_token")
        .unwrap();
    assert_eq!(auth.value, "v24_secret_auth_token");
    assert_eq!(auth.same_site, Some(SameSitePolicy::Strict));
    assert_eq!(auth.expires, Some(2_000_000_000));

    // 2. NoopChromeKeyProvider with skip_undecryptable=true never touches Keychain & imports plaintext only
    let noop = NoopChromeKeyProvider;
    let noop_report = import_cookies_from_chrome_sqlite(
        &db_path,
        &noop,
        &ChromeImportOptions {
            domain_filter: None,
            include_expired: false,
            skip_undecryptable: true,
        },
    )
    .unwrap();
    assert!(!noop_report.used_key_provider);
    assert_eq!(noop_report.imported_count, 1);
    assert_eq!(noop_report.skipped_encrypted_count, 1);
    assert_eq!(noop_report.cookies[0].name, "lang");
}

#[test]
fn netscape_utf8_boundary_cookie_path_sanitization_and_dot_profile_key_rejected() {
    // 1. Multi-byte UTF-8 character spanning byte index 10 must not panic
    let utf8_netscape = "123456789\u{00e9}.com\tTRUE\t/\tFALSE\t0\ta\tb\n";
    let parsed = import_cookies_from_netscape(utf8_netscape).expect("UTF-8 domain must not panic");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].domain, "123456789\u{00e9}.com");
    assert_eq!(parsed[0].name, "a");
    assert_eq!(parsed[0].value, "b");

    let utf8_httponly = "#HttpOnly_123456789\u{00e9}.com\tTRUE\t/\tFALSE\t0\tc\td\n";
    let parsed_ho = import_cookies_from_netscape(utf8_httponly).expect("HttpOnly + UTF-8");
    assert_eq!(parsed_ho.len(), 1);
    assert!(parsed_ho[0].http_only);
    assert_eq!(parsed_ho[0].domain, "123456789\u{00e9}.com");

    // 2. cookie.path containing \r\n, ;, \0, or control chars rejected in JSON and Netscape
    for bad_json in [
        r#"[{"name":"sid","value":"v1","domain":"x.com","path":"/\r\nSet-Cookie: evil=1"}]"#,
        r#"[{"name":"sid","value":"v1","domain":"x.com","path":"/; HttpOnly"}]"#,
        r#"[{"name":"sid","value":"v1","domain":"x.com","path":"/\u0000evil"}]"#,
        r#"[{"name":"sid","value":"v1","domain":"x.com","path":"/\u0007bell"}]"#,
    ] {
        assert!(
            matches!(
                import_cookies_from_json(bad_json),
                Err(BotBrowserError::CookieImport(_))
            ),
            "expected CookieImport error for `{bad_json}`"
        );
    }

    for bad_netscape in [
        "x.com\tFALSE\t/; evil=1\tFALSE\t0\tsid\tv1\n",
        "x.com\tFALSE\t/\0evil\tFALSE\t0\tsid\tv1\n",
        "x.com\tFALSE\t/\x07evil\tFALSE\t0\tsid\tv1\n",
    ] {
        assert!(
            matches!(
                import_cookies_from_netscape(bad_netscape),
                Err(BotBrowserError::CookieImport(_))
            ),
            "expected CookieImport error for `{bad_netscape}`"
        );
    }

    // 3. BrowserProfileStore::profile_dir_by_key(".") must be rejected
    let tmp = TempDir::new().unwrap();
    let store = BrowserProfileStore::new(tmp.path());
    assert!(
        matches!(
            store.profile_dir_by_key("."),
            Err(BotBrowserError::Storage(_))
        ),
        "profile_dir_by_key(\".\") must be rejected"
    );
}

fn encrypt_chrome_cbc_with_iter(tag: &[u8; 3], password: &str, iterations: u32, plaintext: &[u8]) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2_hmac::<Sha1>(password.as_bytes(), b"saltysalt", iterations, &mut key);
    let pad_len = 16 - (plaintext.len() % 16);
    let mut padded = plaintext.to_vec();
    padded.extend(std::iter::repeat_n(pad_len as u8, pad_len));
    let mut enc = cbc::Encryptor::<Aes128>::new_from_slices(&key, &[0x20u8; 16]).unwrap();
    for chunk in padded.chunks_exact_mut(16) {
        enc.encrypt_block_mut(GenericArray::from_mut_slice(chunk));
    }
    let mut out = tag.to_vec();
    out.extend_from_slice(&padded);
    out
}

fn encrypt_windows_chrome_gcm(tag: &[u8; 3], key: &[u8; 32], nonce: &[u8; 12], plaintext: &[u8]) -> Vec<u8> {
    use aes_gcm::aead::Aead;
    use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
    let cipher = Aes256Gcm::new_from_slice(key).unwrap();
    let ct = cipher.encrypt(Nonce::from_slice(nonce), plaintext).unwrap();
    let mut out = tag.to_vec();
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ct);
    out
}

#[test]
fn cross_platform_browser_safe_storage_windows_gcm_v20_and_linux_decryption() {
    use base64::Engine as _;
    use bot_browser::{
        ChromeKeyProvider, StaticWindowsKeyProvider, SystemChromeKeyProvider,
        default_chrome_cookie_candidates, extract_windows_os_crypt_key_from_local_state_with,
        import_cookies_from_chromium_profile, infer_browser_id_from_cookie_path,
        macos_safe_storage_candidates_for_browser,
    };
    use zeroize::Zeroizing;

    // 1. Multi-browser macOS Safe Storage lookup + path inference.
    assert!(macos_safe_storage_candidates_for_browser("arc").contains(&("Arc Safe Storage", "Arc")));
    assert!(macos_safe_storage_candidates_for_browser("brave").contains(&("Brave Safe Storage", "Brave")));
    assert!(macos_safe_storage_candidates_for_browser("edge").contains(&("Microsoft Edge Safe Storage", "Microsoft Edge")));
    assert!(macos_safe_storage_candidates_for_browser("vivaldi").contains(&("Vivaldi Safe Storage", "Vivaldi")));
    assert!(macos_safe_storage_candidates_for_browser("dia").contains(&("Dia Safe Storage", "Dia")));
    assert!(macos_safe_storage_candidates_for_browser("comet").contains(&("Comet Safe Storage", "Comet")));
    assert!(macos_safe_storage_candidates_for_browser("opera").contains(&("Opera Safe Storage", "Opera")));
    assert_eq!(infer_browser_id_from_cookie_path(std::path::Path::new("/Users/u/Library/Application Support/Arc/User Data/Default/Cookies")), Some("arc"));
    assert_eq!(infer_browser_id_from_cookie_path(std::path::Path::new("/home/u/.config/BraveSoftware/Brave-Browser/Default/Network/Cookies")), Some("brave"));
    assert_eq!(infer_browser_id_from_cookie_path(std::path::Path::new("C:\\Users\\u\\AppData\\Local\\Microsoft\\Edge\\User Data\\Default\\Network\\Cookies")), Some("edge"));
    assert_eq!(SystemChromeKeyProvider::for_browser("arc").browser_id(), Some("arc"));

    // Network/Cookies must be included in default_chrome_cookie_candidates().
    let candidates = default_chrome_cookie_candidates();
    assert!(
        candidates.iter().any(|p| p.to_string_lossy().replace('\\', "/").ends_with("Network/Cookies")),
        "default_chrome_cookie_candidates must include Network/Cookies"
    );

    // 2. Windows Local State DPAPI extraction + validation.
    let tmp = TempDir::new().unwrap();
    let local_state = tmp.path().join("Local State");
    let raw_gcm_key = [0x5Au8; 32];
    let mut dpapi_prefixed = b"DPAPI".to_vec();
    dpapi_prefixed.extend_from_slice(b"mock-dpapi-protected-blob");
    let enc_b64 = base64::engine::general_purpose::STANDARD.encode(&dpapi_prefixed);
    std::fs::write(
        &local_state,
        serde_json::json!({ "os_crypt": { "encrypted_key": enc_b64 } }).to_string(),
    )
    .unwrap();
    let unwrapped = extract_windows_os_crypt_key_from_local_state_with(&local_state, |blob| {
        assert_eq!(blob, b"mock-dpapi-protected-blob");
        Ok(Zeroizing::new(raw_gcm_key.to_vec()))
    })
    .expect("extract windows os_crypt key");
    assert_eq!(*unwrapped, raw_gcm_key);

    // Reject missing DPAPI prefix.
    std::fs::write(
        &local_state,
        serde_json::json!({ "os_crypt": { "encrypted_key": base64::engine::general_purpose::STANDARD.encode(b"NOPE12345") } }).to_string(),
    )
    .unwrap();
    assert!(extract_windows_os_crypt_key_from_local_state_with(&local_state, |_| Ok(Zeroizing::new(vec![0u8; 32]))).is_err());

    // 3. Windows AES-256-GCM decryption (with Chrome DB v24 SHA256(host_key) prefix) + v20 App-Bound detection!
    let win_db = tmp.path().join("Default/Network/Cookies");
    std::fs::create_dir_all(win_db.parent().unwrap()).unwrap();
    let conn = Connection::open(&win_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO meta (key, value) VALUES ('version', '24');
         CREATE TABLE cookies (
             host_key TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL,
             encrypted_value BLOB NOT NULL, path TEXT NOT NULL, expires_utc INTEGER NOT NULL,
             is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL, samesite INTEGER NOT NULL
         );",
    )
    .unwrap();
    let mut v24_win = Sha256::digest(b".linear.app").to_vec();
    v24_win.extend_from_slice(b"win_gcm_session_token");
    let gcm_blob = encrypt_windows_chrome_gcm(b"v10", &raw_gcm_key, &[0x11u8; 12], &v24_win);
    let v20_blob = b"v20app_bound_opaque_ciphertext_bytes_123456".to_vec();
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', 0, 1, 1, 1)",
        rusqlite::params![".linear.app", "lin_sid", gcm_blob],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', 0, 1, 1, 2)",
        rusqlite::params![".linear.app", "ab_cookie", v20_blob],
    )
    .unwrap();
    drop(conn);

    let win_provider = StaticWindowsKeyProvider::new(raw_gcm_key);
    assert!(!format!("{win_provider:?}").contains("90"));
    let win_report = import_cookies_from_chromium_profile(
        "chrome",
        &win_db,
        &win_provider,
        &ChromeImportOptions {
            domain_filter: Some("linear.app".into()),
            include_expired: false,
            skip_undecryptable: true,
        },
    )
    .expect("windows gcm + v20 skip");
    assert!(win_report.used_key_provider);
    assert_eq!(win_report.imported_count, 1);
    assert_eq!(win_report.cookies[0].name, "lin_sid");
    assert_eq!(win_report.cookies[0].value, "win_gcm_session_token");
    assert_eq!(win_report.skipped_app_bound_v20_count, 1);
    assert_eq!(win_report.skipped_encrypted_count, 1);
    let guidance = win_report
        .diagnostic_guidance
        .as_deref()
        .expect("v20 must produce actionable diagnostic guidance");
    assert!(guidance.contains("v20") && guidance.contains("Chrome Extension Bridge"));

    // When skip_undecryptable=false, v20 returns explicit CookieImport error with guidance.
    let v20_err = import_cookies_from_chromium_profile(
        "chrome",
        &win_db,
        &win_provider,
        &ChromeImportOptions {
            domain_filter: None,
            include_expired: false,
            skip_undecryptable: false,
        },
    )
    .expect_err("v20 must error when skip_undecryptable=false");
    assert!(v20_err.to_string().contains("Chrome Extension Bridge"));

    // 4. Linux 1-iteration v10 ("peanuts") + v11 (Secret Service) decryption.
    struct MockLinuxKeyProvider(String);
    impl ChromeKeyProvider for MockLinuxKeyProvider {
        fn chrome_safe_storage_password(&self) -> Result<Zeroizing<String>, BotBrowserError> {
            Ok(Zeroizing::new(self.0.clone()))
        }
        fn allows_linux_peanuts_fallback(&self) -> bool {
            true
        }
    }

    let linux_db = tmp.path().join("linux-chrome/Default/Cookies");
    std::fs::create_dir_all(linux_db.parent().unwrap()).unwrap();
    let conn = Connection::open(&linux_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
         INSERT INTO meta (key, value) VALUES ('version', '24');
         CREATE TABLE cookies (
             host_key TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL,
             encrypted_value BLOB NOT NULL, path TEXT NOT NULL, expires_utc INTEGER NOT NULL,
             is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL, samesite INTEGER NOT NULL
         );",
    )
    .unwrap();
    let mut peanuts_v24 = Sha256::digest(b".slack.com").to_vec();
    peanuts_v24.extend_from_slice(b"linux_peanuts_v10_val");
    let v10_peanuts = encrypt_chrome_cbc_with_iter(b"v10", "peanuts", 1, &peanuts_v24);
    let mut v11_v24 = Sha256::digest(b".slack.com").to_vec();
    v11_v24.extend_from_slice(b"linux_secret_service_v11_val");
    let v11_secret = encrypt_chrome_cbc_with_iter(b"v11", "gnome-keyring-pw", 1, &v11_v24);
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', 0, 1, 1, 1)",
        rusqlite::params![".slack.com", "d_v10", v10_peanuts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO cookies VALUES (?1, ?2, '', ?3, '/', 0, 1, 1, 2)",
        rusqlite::params![".slack.com", "d_v11", v11_secret],
    )
    .unwrap();
    drop(conn);

    let linux_provider = MockLinuxKeyProvider("gnome-keyring-pw".into());
    let linux_report = import_cookies_from_chromium_profile(
        "chrome",
        &linux_db,
        &linux_provider,
        &ChromeImportOptions::default(),
    )
    .expect("linux v10 peanuts + v11 secret service");
    assert_eq!(linux_report.imported_count, 2);
    let map: std::collections::HashMap<_, _> = linux_report
        .cookies
        .iter()
        .map(|c| (c.name.as_str(), c.value.as_str()))
        .collect();
    if cfg!(target_os = "linux") {
        assert_eq!(map.get("d_v10"), Some(&"linux_peanuts_v10_val"));
    }
    assert_eq!(map.get("d_v11"), Some(&"linux_secret_service_v11_val"));
}

fn push_varint64(out: &mut Vec<u8>, mut val: u64) {
    while val >= 0x80 {
        out.push(((val as u8) & 0x7f) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

fn build_leveldb_block(entries: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut block = Vec::new();
    for (k, v) in entries {
        push_varint64(&mut block, 0); // shared = 0
        push_varint64(&mut block, k.len() as u64);
        push_varint64(&mut block, v.len() as u64);
        block.extend_from_slice(k);
        block.extend_from_slice(v);
    }
    // 1 restart point at offset 0, followed by num_restarts = 1.
    block.extend_from_slice(&0u32.to_le_bytes());
    block.extend_from_slice(&1u32.to_le_bytes());
    block
}

fn snappy_encode_literal_only(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    push_varint64(&mut out, input.len() as u64);
    let mut pos = 0;
    while pos < input.len() {
        let chunk_len = (input.len() - pos).min(60);
        out.push(((chunk_len - 1) as u8) << 2);
        out.extend_from_slice(&input[pos..pos + chunk_len]);
        pos += chunk_len;
    }
    out
}

fn build_synthetic_ldb(records: &[(&[u8], &[u8], u64, u8)], use_snappy: bool) -> Vec<u8> {
    let mut internal_entries: Vec<(Vec<u8>, Vec<u8>)> = records
        .iter()
        .map(|(k, v, seq, kind)| {
            let mut ikey = k.to_vec();
            let trailer = (seq << 8) | (*kind as u64);
            ikey.extend_from_slice(&trailer.to_le_bytes());
            (ikey, v.to_vec())
        })
        .collect();
    internal_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let refs: Vec<(&[u8], &[u8])> = internal_entries
        .iter()
        .map(|(k, v)| (k.as_slice(), v.as_slice()))
        .collect();
    let raw_data_block = build_leveldb_block(&refs);
    let (data_payload, compression_tag) = if use_snappy {
        (snappy_encode_literal_only(&raw_data_block), 1u8)
    } else {
        (raw_data_block, 0u8)
    };

    let mut file = Vec::new();
    let data_off = 0u64;
    let data_sz = data_payload.len() as u64;
    file.extend_from_slice(&data_payload);
    file.push(compression_tag);
    file.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder

    let mut handle = Vec::new();
    push_varint64(&mut handle, data_off);
    push_varint64(&mut handle, data_sz);
    let index_block = build_leveldb_block(&[(b"z", &handle)]);
    let index_off = file.len() as u64;
    let index_sz = index_block.len() as u64;
    file.extend_from_slice(&index_block);
    file.push(0u8); // uncompressed index
    file.extend_from_slice(&0u32.to_le_bytes());

    let mut footer = Vec::new();
    push_varint64(&mut footer, 0); // metaindex off
    push_varint64(&mut footer, 0); // metaindex sz
    push_varint64(&mut footer, index_off);
    push_varint64(&mut footer, index_sz);
    footer.resize(40, 0);
    footer.extend_from_slice(&[0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb]);
    file.extend_from_slice(&footer);
    file
}

fn build_synthetic_log(base_seq: u64, ops: &[(u8, &[u8], &[u8])]) -> Vec<u8> {
    let mut batch = Vec::new();
    batch.extend_from_slice(&base_seq.to_le_bytes());
    batch.extend_from_slice(&(ops.len() as u32).to_le_bytes());
    for (tag, k, v) in ops {
        batch.push(*tag);
        push_varint64(&mut batch, k.len() as u64);
        batch.extend_from_slice(k);
        if *tag == 1 {
            push_varint64(&mut batch, v.len() as u64);
            batch.extend_from_slice(v);
        }
    }
    let mut rec = Vec::new();
    rec.extend_from_slice(&0u32.to_le_bytes()); // crc placeholder
    rec.extend_from_slice(&(batch.len() as u16).to_le_bytes());
    rec.push(1u8); // Full record
    rec.extend_from_slice(&batch);
    rec
}

#[test]
fn firefox_moz_cookies_and_chromium_local_storage_leveldb_import() {
    use bot_browser::engine::ExternalBrowserEngine;
    use bot_browser::{
        import_browser_profile_full, import_cookies_from_firefox_sqlite,
        import_local_storage_from_chromium_profile,
    };

    let tmp = TempDir::new().unwrap();

    // 1. Firefox cookies.sqlite (moz_cookies) read-only import.
    let ff_db = tmp.path().join("firefox/cookies.sqlite");
    std::fs::create_dir_all(ff_db.parent().unwrap()).unwrap();
    let conn = Connection::open(&ff_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
             host TEXT, name TEXT, value TEXT, path TEXT,
             expiry INTEGER, isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER
         );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_cookies VALUES ('.notion.so', 'token_v2', 'ff_secret_token', '/', 2000000000, 1, 1, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO moz_cookies VALUES ('.notion.so', 'old_tok', 'expired', '/', 1000, 1, 1, 1)",
        [],
    )
    .unwrap();
    drop(conn);

    let ff_report = import_cookies_from_firefox_sqlite(
        &ff_db,
        &ChromeImportOptions {
            domain_filter: Some("notion.so".into()),
            include_expired: false,
            skip_undecryptable: true,
        },
    )
    .expect("firefox moz_cookies import");
    assert_eq!(ff_report.imported_count, 1);
    assert_eq!(ff_report.skipped_expired_count, 1);
    assert_eq!(ff_report.cookies[0].name, "token_v2");
    assert_eq!(ff_report.cookies[0].value, "ff_secret_token");
    assert_eq!(ff_report.cookies[0].same_site, Some(SameSitePolicy::Lax));

    // 2. Chromium Local Storage/leveldb (.ldb Snappy + .log WriteBatch with overwrite & delete + UTF-16LE).
    let prof_dir = tmp.path().join("chrome-prof/Default");
    let leveldb_dir = prof_dir.join("Local Storage/leveldb");
    std::fs::create_dir_all(&leveldb_dir).unwrap();

    let k_token = b"_https://app.notion.so\x00\x01auth_jwt";
    let v_token_old = b"\x01old_jwt_v1";
    let v_token_new = b"\x01fresh_jwt_v2";
    let k_deleted = b"_https://app.notion.so\x00\x01temp_key";
    let v_deleted = b"\x01to_be_deleted";
    // UTF-16LE encoded key + value for ChatGPT workspace.
    let mut k_utf16 = b"_https://chatgpt.com\x00\x00".to_vec();
    for u in "org".encode_utf16() {
        k_utf16.extend_from_slice(&u.to_le_bytes());
    }
    let mut v_utf16 = vec![0x00u8];
    for u in "团队-1".encode_utf16() {
        v_utf16.extend_from_slice(&u.to_le_bytes());
    }

    let ldb_bytes = build_synthetic_ldb(
        &[
            (k_token, v_token_old, 10, 1),
            (k_deleted, v_deleted, 11, 1),
            (&k_utf16, &v_utf16, 12, 1),
        ],
        true,
    );
    std::fs::write(leveldb_dir.join("000005.ldb"), ldb_bytes).unwrap();

    // Newer .log overwrites auth_jwt and deletes temp_key!
    let log_bytes = build_synthetic_log(
        20,
        &[(1, k_token, v_token_new), (0, k_deleted, b"")],
    );
    std::fs::write(leveldb_dir.join("000006.log"), log_bytes).unwrap();

    let ls = import_local_storage_from_chromium_profile(&prof_dir, None)
        .expect("read chromium leveldb localStorage");
    assert_eq!(
        ls.get("https://app.notion.so").and_then(|m| m.get("auth_jwt")).map(String::as_str),
        Some("fresh_jwt_v2"),
        "newer .log write must override older .ldb entry"
    );
    assert!(
        ls.get("https://app.notion.so").and_then(|m| m.get("temp_key")).is_none(),
        "deleted key in .log must be excluded"
    );
    assert_eq!(
        ls.get("https://chatgpt.com").and_then(|m| m.get("org")).map(String::as_str),
        Some("团队-1"),
        "UTF-16LE keys and values must decode accurately"
    );

    // Domain filter isolates single origin.
    let filtered = import_local_storage_from_chromium_profile(&prof_dir, Some("chatgpt.com"))
        .expect("filtered leveldb");
    assert_eq!(filtered.len(), 1);
    assert!(filtered.contains_key("https://chatgpt.com"));

    // Combined import_browser_profile_full works cleanly on Firefox & Chromium profiles.
    let full = import_browser_profile_full(
        "firefox",
        ExternalBrowserEngine::Firefox,
        ff_db.parent().unwrap(),
        Some(&ff_db),
        &NoopChromeKeyProvider,
        &ChromeImportOptions::default(),
    )
    .expect("full firefox import");
    assert_eq!(full.cookies_report.imported_count, 1);
    assert_eq!(full.local_storage_entries_count, 0);
}
