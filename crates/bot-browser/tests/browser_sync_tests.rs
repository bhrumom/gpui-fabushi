//! Comprehensive unit & integration tests for Chrome-grade Fabushi Browser Cloud Sync:
//! - Account-backed automatic E2EE vault envelope (`account_key_v1`) + recovery key + upgrade
//! - `BrowserSessionSyncPayload` cookie/localStorage sanitization, loopback exclusion & wipe watermarks
//! - Bounded gzip compression/decompression & gzip-bomb rejection
//! - `HistoryStore` persistence, per-URL tombstones, `clear_all` watermark & cross-device merge
//! - `BookmarkStore` persistence, toggle/remove & LWW tombstone merge
//! - `SiteZoomStore` & `SitePermissionStore` cross-device merge
//! - `sanitize_tabs_payload` safety filtering & caps

use std::collections::BTreeMap;

use bot_browser::browser_sync::{
    BROWSER_SYNC_SCHEMA_VERSION, BrowserSessionSyncPayload, BrowserTabsSyncPayload,
    MAX_SYNC_COMPRESSED_BYTES, MAX_SYNC_UNPACKED_BYTES, SyncedBrowserTab, SyncedClosedBrowserTab,
    browser_cookie_to_wire_cookie, decode_sync_payload_gzip, encode_sync_payload_gzip,
    is_loopback_cookie_host, is_syncable_cookie, merge_session_payloads, sanitize_sync_cookies,
    sanitize_sync_local_storage, sanitize_tabs_payload, sync_payload_fingerprint_hex,
    wire_cookie_to_browser_cookie,
};
use bot_browser::e2ee_sync::{
    AccountSyncWrapKey, Argon2KdfParams, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1,
    USER_VAULT_KDF_ALG_ARGON2ID, UserVaultCategory, UserVaultCrypto,
};
use bot_browser::engine::bookmarks::BookmarkStore;
use bot_browser::engine::history::HistoryStore;
use bot_browser::engine::prompts::{SiteDecision, SitePermissions, SiteSetting};
use bot_browser::engine::protocol::PermissionKind;
use bot_browser::engine::site_zoom::SiteZoomStore;
use bot_browser::{BrowserCookie, LocalStorageMap, SameSitePolicy};
use tempfile::TempDir;

fn sample_cookie(domain: &str, name: &str, value: &str, expires: Option<i64>) -> BrowserCookie {
    BrowserCookie {
        name: name.to_string(),
        value: value.to_string(),
        domain: domain.to_string(),
        path: "/".to_string(),
        secure: true,
        http_only: true,
        same_site: Some(SameSitePolicy::Lax),
        expires,
        host_only: !domain.starts_with('.'),
        session: expires.is_none(),
    }
}

#[test]
fn test_account_key_v1_init_unlock_recovery_rewrap_and_cross_user_rejection() {
    let user_a = 42_001u64;
    let user_b = 42_002u64;
    let wrap_a = AccountSyncWrapKey::from_bytes([0xA5u8; 32]);
    let wrap_b = AccountSyncWrapKey::from_bytes([0x5Au8; 32]);

    let (envelope, unlocked_a, recovery_key) =
        UserVaultCrypto::initialize_with_account_key(user_a, &wrap_a)
            .expect("initialize account_key_v1");
    assert_eq!(envelope.kdf_alg, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1);

    // Seal data across every new browser sync category
    let plaintext = b"{\"cookies\":[{\"name\":\"sid\",\"value\":\"secret-session\"}]}";
    for (rev, (cat, key)) in [
        (UserVaultCategory::BrowserCookie, "browser_profile_session_v1"),
        (UserVaultCategory::BrowserHistory, "history_v1"),
        (UserVaultCategory::BrowserBookmarks, "bookmarks_v1"),
        (UserVaultCategory::BrowserTabs, "tabs_v1"),
        (UserVaultCategory::BrowserSettings, "settings_v1"),
    ]
    .into_iter()
    .enumerate()
    {
        let sealed = unlocked_a
            .seal_item(user_a, cat, key, (rev + 1) as i64, plaintext)
            .expect("seal browser sync item");

        // Fresh Device 2 unlocks automatically using account wrap key (no passphrase prompt!)
        let unlocked_dev2 =
            UserVaultCrypto::unlock_with_account_key(user_a, &envelope, &wrap_a)
                .expect("unlock_with_account_key on fresh device");
        let opened = unlocked_dev2
            .open_item(user_a, &sealed)
            .expect("open_item on fresh device");
        assert_eq!(opened.as_slice(), plaintext);

        // Wrong category AAD must fail
        let mut tampered = sealed.clone();
        tampered.category = if cat == UserVaultCategory::BrowserHistory {
            UserVaultCategory::BrowserTabs
        } else {
            UserVaultCategory::BrowserHistory
        };
        assert!(
            unlocked_dev2.open_item(user_a, &tampered).is_err(),
            "category AAD mismatch must fail decryption"
        );
    }

    // Recovery key also unlocks account_key_v1 envelope
    let unlocked_recovery =
        UserVaultCrypto::unlock_with_recovery_key(user_a, &recovery_key, &envelope)
            .expect("unlock_with_recovery_key on account_key_v1");
    let sealed_check = unlocked_a
        .seal_item(
            user_a,
            UserVaultCategory::BrowserBookmarks,
            "bookmarks_v1",
            10,
            b"bookmark-check",
        )
        .expect("seal");
    let opened_recovery = unlocked_recovery
        .open_item(user_a, &sealed_check)
        .expect("open via recovery key");
    assert_eq!(opened_recovery.as_slice(), b"bookmark-check");

    // Wrong user ID or wrong wrap key MUST fail
    assert!(
        UserVaultCrypto::unlock_with_account_key(user_b, &envelope, &wrap_a).is_err(),
        "wrong user_id AAD must fail"
    );
    assert!(
        UserVaultCrypto::unlock_with_account_key(user_a, &envelope, &wrap_b).is_err(),
        "wrong account wrap key must fail"
    );

    // Upgrade legacy passphrase vault -> `account_key_v1` while preserving root key!
    let (legacy_key, legacy_env, _legacy_rec) = UserVaultCrypto::initialize_new(
        user_a,
        "StrongPassphrase!2026",
        Argon2KdfParams::fast_for_tests(),
    )
    .expect("init legacy");
    assert_eq!(legacy_env.kdf_alg, USER_VAULT_KDF_ALG_ARGON2ID);
    let legacy_unlocked =
        UserVaultCrypto::unlock_with_passphrase(user_a, "StrongPassphrase!2026", &legacy_env)
            .expect("unlock legacy vault with passphrase");
    let legacy_sealed = legacy_unlocked
        .seal_item(
            user_a,
            UserVaultCategory::Password,
            "cred-legacy-1",
            1,
            b"legacy-password-payload",
        )
        .expect("seal with legacy root key");

    let rewrapped_env = UserVaultCrypto::rewrap_root_key_with_account_key(
        user_a,
        &legacy_key,
        &legacy_env,
        &wrap_a,
    )
    .expect("rewrap root key to account_key_v1");
    assert_eq!(rewrapped_env.kdf_alg, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1);

    let auto_unlocked =
        UserVaultCrypto::unlock_with_account_key(user_a, &rewrapped_env, &wrap_a)
            .expect("unlock rewrapped envelope with account key");
    let decrypted_legacy = auto_unlocked
        .open_item(user_a, &legacy_sealed)
        .expect("rewrapped envelope must preserve root key and decrypt existing items");
    assert_eq!(decrypted_legacy.as_slice(), b"legacy-password-payload");
}

#[test]
fn test_session_payload_sanitization_wire_roundtrip_and_wipe_watermark() {
    let now_secs = 1_750_000_000i64;
    assert!(is_loopback_cookie_host("localhost"));
    assert!(is_loopback_cookie_host(".localhost"));
    assert!(is_loopback_cookie_host("127.0.0.1"));
    assert!(is_loopback_cookie_host("::1"));
    assert!(!is_loopback_cookie_host(".github.com"));

    let cookies = vec![
        sample_cookie(".github.com", "user_session", "gh_live_tok", Some(now_secs + 3600)),
        sample_cookie("x.com", "auth_token", "x_session_tok", None), // session cookie preserved!
        sample_cookie(".github.com", "expired_tok", "old", Some(now_secs - 10)),
        sample_cookie("localhost", "dev_sid", "local_only", None),
        sample_cookie("127.0.0.1", "dev_sid2", "local_only", None),
        sample_cookie("cookie-check.opencode.invalid", "opencode_cookie_check", "1", None),
    ];
    let clean = sanitize_sync_cookies(&cookies, now_secs);
    assert_eq!(clean.len(), 2);
    assert!(clean.iter().any(|c| c.name == "user_session" && c.value == "gh_live_tok"));
    assert!(clean.iter().any(|c| c.name == "auth_token" && c.session));
    assert!(!is_syncable_cookie(&cookies[3], now_secs));
    assert!(!is_syncable_cookie(&cookies[5], now_secs));

    // WireCookie <-> BrowserCookie roundtrip preserves host_only & SameSite
    let wire = browser_cookie_to_wire_cookie(&clean[0]);
    let back = wire_cookie_to_browser_cookie(&wire);
    assert_eq!(back.name, clean[0].name);
    assert_eq!(back.value, clean[0].value);
    assert_eq!(back.domain, clean[0].domain);
    assert_eq!(back.host_only, clean[0].host_only);

    // LocalStorage sanitization drops loopback & non-http(s) origins
    let mut raw_ls: LocalStorageMap = BTreeMap::new();
    raw_ls.insert(
        "https://app.linear.app".to_string(),
        BTreeMap::from([("jwt".to_string(), "linear_jwt_123".to_string())]),
    );
    raw_ls.insert(
        "http://127.0.0.1:3000".to_string(),
        BTreeMap::from([("dev".to_string(), "secret".to_string())]),
    );
    raw_ls.insert(
        "file:///etc/passwd".to_string(),
        BTreeMap::from([("bad".to_string(), "1".to_string())]),
    );
    let clean_ls = sanitize_sync_local_storage(&raw_ls);
    assert_eq!(clean_ls.len(), 1);
    assert_eq!(
        clean_ls
            .get("https://app.linear.app")
            .and_then(|m| m.get("jwt"))
            .map(String::as_str),
        Some("linear_jwt_123")
    );

    // Debug output MUST redact secrets!
    let payload_a = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: clean.clone(),
        local_storage: clean_ls.clone(),
        cleared_before_ms: 0,
        updated_at_ms: 10_000,
    };
    let dbg = format!("{payload_a:?}");
    assert!(!dbg.contains("gh_live_tok"), "Debug output must not leak cookie values");
    assert!(!dbg.contains("linear_jwt_123"), "Debug output must not leak localStorage values");

    // Merge newer remote cookie value wins over older local cookie value
    let payload_remote = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: vec![sample_cookie(
            ".github.com",
            "user_session",
            "gh_refreshed_tok",
            Some(now_secs + 7200),
        )],
        local_storage: BTreeMap::new(),
        cleared_before_ms: 0,
        updated_at_ms: 20_000,
    };
    let merged = merge_session_payloads(&payload_a, &payload_remote, now_secs);
    let gh = merged
        .cookies
        .iter()
        .find(|c| c.name == "user_session")
        .expect("merged gh cookie");
    assert_eq!(gh.value, "gh_refreshed_tok");
    assert!(merged.cookies.iter().any(|c| c.name == "auth_token"));

    // Clear-all browsing data watermark (`cleared_before_ms = 25_000`) suppresses older cookies!
    let wiped = BrowserSessionSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        cookies: Vec::new(),
        local_storage: BTreeMap::new(),
        cleared_before_ms: 25_000,
        updated_at_ms: 25_000,
    };
    let after_wipe = merge_session_payloads(&merged, &wiped, now_secs);
    assert!(after_wipe.cookies.is_empty(), "older sessions must not resurrect after wipe");
    assert!(after_wipe.local_storage.is_empty());
    assert_eq!(after_wipe.cleared_before_ms, 25_000);
}

#[test]
fn test_gzip_codec_roundtrip_fingerprint_and_bomb_protection() {
    let payload = BrowserTabsSyncPayload {
        schema_version: BROWSER_SYNC_SCHEMA_VERSION,
        tabs: vec![
            SyncedBrowserTab {
                id: "tab-1".to_string(),
                title: "GitHub".to_string(),
                url: "https://github.com/bhrumom/gpui-fabushi".to_string(),
                nav_history: vec!["https://github.com/bhrumom/gpui-fabushi".to_string()],
                nav_index: 0,
                profile_id: "default".to_string(),
                updated_at_ms: 1000,
            },
            SyncedBrowserTab {
                id: "tab-bad".to_string(),
                title: "Bad".to_string(),
                url: "javascript:alert(1)".to_string(),
                nav_history: vec![],
                nav_index: 0,
                profile_id: "default".to_string(),
                updated_at_ms: 1000,
            },
        ],
        active_tab_id: Some("tab-1".to_string()),
        closed_tabs: vec![
            SyncedClosedBrowserTab {
                title: "Rust Docs".to_string(),
                url: "https://doc.rust-lang.org/".to_string(),
                closed_at_ms: 999,
            },
            SyncedClosedBrowserTab {
                title: "Blank".to_string(),
                url: "about:blank".to_string(),
                closed_at_ms: 998,
            },
        ],
        source_device: "MacBook-Pro".to_string(),
        updated_at_ms: 1000,
    };
    let clean = sanitize_tabs_payload(payload);
    assert_eq!(clean.tabs.len(), 1);
    assert_eq!(clean.closed_tabs.len(), 1);

    let fp1 = sync_payload_fingerprint_hex(&clean).expect("fp1");
    let fp2 = sync_payload_fingerprint_hex(&clean).expect("fp2");
    assert_eq!(fp1, fp2);

    let encoded =
        encode_sync_payload_gzip(&clean, MAX_SYNC_COMPRESSED_BYTES).expect("encode gzip");
    assert_eq!(&encoded[..2], &[0x1f, 0x8b]);
    let decoded: BrowserTabsSyncPayload =
        decode_sync_payload_gzip(&encoded, MAX_SYNC_UNPACKED_BYTES).expect("decode gzip");
    assert_eq!(decoded, clean);

    // Gzip bomb / over-limit unpacked cap MUST be rejected cleanly without OOM
    let err = decode_sync_payload_gzip::<BrowserTabsSyncPayload>(&encoded, 16);
    assert!(err.is_err(), "unpacked payload exceeding cap must fail");
}

#[test]
fn test_history_bookmarks_zoom_and_permissions_cross_device_merge() {
    let dir_a = TempDir::new().expect("dir_a");
    let dir_b = TempDir::new().expect("dir_b");

    // 1. HistoryStore: visits + forget tombstone + clear_all watermark sync
    let hist_a = HistoryStore::open(dir_a.path().join("browser-history.sqlite")).expect("hist_a");
    let hist_b = HistoryStore::open(dir_b.path().join("browser-history.sqlite")).expect("hist_b");

    hist_a.record_at("https://github.com/explore", "Explore GitHub", None, 10_000);
    hist_a.record_at("https://news.ycombinator.com/", "Hacker News", None, 11_000);
    hist_a.record_at("https://delete-me.example/", "Delete Me", None, 12_000);
    hist_a.forget("https://delete-me.example/");

    let (visits_a, tombstones_a, cleared_a) = hist_a.export_for_sync(1000);
    assert_eq!(visits_a.len(), 2);
    assert!(tombstones_a.contains_key("https://delete-me.example/"));

    // Device B already had the deleted URL locally at an older timestamp -> tombstone deletes it!
    hist_b.record_at("https://delete-me.example/", "Delete Me", None, 11_500);
    let merged_b = hist_b.merge_from_sync(&visits_a, &tombstones_a, cleared_a);
    assert!(merged_b >= 2);
    let recent_b = hist_b.recent(10);
    assert_eq!(recent_b.len(), 2);
    assert!(recent_b.iter().all(|v| v.url != "https://delete-me.example/"));

    // Device A clears all history -> watermark wipes Device B's older entries too
    hist_a.clear_all();
    let (visits_wiped, tombstones_wiped, cleared_wiped) = hist_a.export_for_sync(1000);
    assert!(cleared_wiped > 0);
    hist_b.merge_from_sync(&visits_wiped, &tombstones_wiped, cleared_wiped);
    assert_eq!(hist_b.count(), 0);

    // 2. BookmarkStore: upsert, toggle/remove LWW tombstone merge
    let mut bm_a = BookmarkStore::open(dir_a.path().join("browser-bookmarks.json"));
    let mut bm_b = BookmarkStore::open(dir_b.path().join("browser-bookmarks.json"));

    bm_a.upsert("https://github.com/", "GitHub", "Work", None).expect("upsert gh");
    bm_a.upsert("https://linear.app/", "Linear", "Work", None).expect("upsert linear");
    assert_eq!(bm_a.count(), 2);

    let exported_bm = bm_a.export_all_for_sync();
    let changed_bm = bm_b.merge_from_sync(&exported_bm);
    assert_eq!(changed_bm, 2);
    assert!(bm_b.is_bookmarked("https://github.com/"));
    assert!(bm_b.is_bookmarked("https://linear.app/"));

    // Device A deletes Linear -> tombstone propagates and removes Linear on Device B
    assert!(bm_a.remove_by_url("https://linear.app/"));
    let exported_after_del = bm_a.export_all_for_sync();
    bm_b.merge_from_sync(&exported_after_del);
    assert_eq!(bm_b.count(), 1);
    assert!(!bm_b.is_bookmarked("https://linear.app/"));
    assert!(bm_b.is_bookmarked("https://github.com/"));

    // Reload from disk to confirm atomic persistence
    let bm_b_reloaded = BookmarkStore::open(dir_b.path().join("browser-bookmarks.json"));
    assert_eq!(bm_b_reloaded.count(), 1);

    // 3. SiteZoomStore & SitePermissionStore sync merge
    let mut zoom_a = SiteZoomStore::open(dir_a.path().join("site-zoom.json"));
    let mut zoom_b = SiteZoomStore::open(dir_b.path().join("site-zoom.json"));
    zoom_a.set("https://github.com/org", 1.25);
    let zoom_export = zoom_a.export_all();
    assert_eq!(zoom_b.merge_from_sync(&zoom_export), 1);
    assert!((zoom_b.get("https://github.com/other") - 1.25).abs() < 0.001);

    let mut perm_a = SitePermissions::open(dir_a.path().join("site-perms.json"));
    let mut perm_b = SitePermissions::open(dir_b.path().join("site-perms.json"));
    perm_a.set(
        "https://meet.example.com".to_string(),
        PermissionKind::Camera,
        SiteSetting::Allow,
    );
    let perm_list: Vec<SiteDecision> = perm_a.list().to_vec();
    assert_eq!(perm_b.merge_from_sync(&perm_list), 1);
    assert_eq!(
        perm_b.get("https://meet.example.com", PermissionKind::Camera),
        Some(SiteSetting::Allow)
    );
}
