//! Automatic Chrome-style bidirectional browser data synchronization for `AppShell`.
//!
//! Synchronizes all six browser data domains through the user's encrypted `user_vault`
//! (`/api/v1/user-vault/*` / `/api/v1/fabushi/user-vault/*`) across macOS native `WKWebView`,
//! cross-platform `CEF 156`, and `RustCDP`:
//! 1. Active website login sessions (Cookies + per-origin `localStorage`)
//! 2. Saved website logins / passwords & TOTP secrets (`CredentialVault`)
//! 3. Browsing history (visits, per-URL tombstones, and clear-all watermark)
//! 4. Persistent bookmarks (LWW tombstone merge)
//! 5. Open tabs & recently closed tabs
//! 6. Site permissions, per-site zoom levels, and portable browser preferences

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bot_browser::browser_sync::{
    BROWSER_BOOKMARKS_SYNC_ITEM_KEY, BROWSER_HISTORY_SYNC_ITEM_KEY,
    BROWSER_SESSION_SYNC_ITEM_KEY, BROWSER_SETTINGS_SYNC_ITEM_KEY, BROWSER_SYNC_SCHEMA_VERSION,
    BROWSER_TABS_SYNC_ITEM_KEY, BrowserBookmarksSyncPayload, BrowserHistorySyncPayload,
    BrowserSessionSyncPayload, BrowserSettingsSyncPayload, BrowserTabsSyncPayload,
    MAX_SYNC_COMPRESSED_BYTES, MAX_SYNC_HISTORY_ENTRIES, MAX_SYNC_UNPACKED_BYTES,
    decode_sync_payload_gzip, encode_sync_payload_gzip, merge_session_payloads,
    sanitize_tabs_payload, sync_payload_fingerprint_hex, wire_cookies_to_browser_cookies,
};
use bot_browser::e2ee_sync::{
    AccountSyncWrapKey, USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1, UnlockedUserVaultKey, UserVaultCategory,
    UserVaultCrypto,
};
use bot_browser::engine::CefEngineHost;
use bot_browser::{
    BrowserCookie, BrowserProfileStore, BrowserSessionBackend, CredentialVault, LocalStorageMap,
    NormalizedOrigin,
};
use chrono::Utc;
use gpui::*;
use zeroize::Zeroizing;

use super::shell_bot_browser::{
    VaultPullReport, VaultPushReport, collect_credential_metas_from_vault, current_epoch_ms,
    fetch_pending_device_sync_rows, pull_and_apply_user_vault_items_with_context,
    push_all_local_vault_items_with_context, resolve_device_display_name,
    seal_and_put_vault_item_with_session, user_vault_envelope_to_proto,
};
use super::shell_settings_sync::format_ms_human;
use crate::app::preferences::{BrowserPreferences, BrowserSyncPreferences};
use crate::i18n::tr_str;
use crate::views::browser::BrowserDataMutationKind;
use crate::views::settings::sections::{BrowserSyncStatusSnapshot, VaultCustodyStatus};
use crate::views::shell::AppShell;

/// Periodic background browser sync interval (2 minutes), coalesced single-flight.
const PERIODIC_BROWSER_SYNC_INTERVAL: Duration = Duration::from_secs(120);
/// Pre-logout bounded flush timeout so logout never hangs offline.
const PRE_LOGOUT_SYNC_TIMEOUT: Duration = Duration::from_secs(4);
/// Maximum number of open CEF tabs inspected for `localStorage` export per sync cycle.
const MAX_CEF_TABS_FOR_STORAGE_EXPORT: usize = 12;

/// Snapshot of local browser stores and live engine handles used by async pull/push tasks.
#[derive(Clone)]
pub struct BrowserSyncLocalContext {
    pub user_browser_dir: PathBuf,
    pub cef_host: Arc<CefEngineHost>,
    pub sync_prefs: BrowserSyncPreferences,
    pub browser_prefs: BrowserPreferences,
    pub tabs_payload: Option<BrowserTabsSyncPayload>,
    pub live_backends: Vec<Arc<dyn BrowserSessionBackend>>,
    pub cef_http_tabs: Vec<(u64, String)>,
    pub session_cleared_before_ms: i64,
    pub device_name: String,
}

/// Decrypted browser data produced during a pull cycle, applied cleanly on the UI thread.
#[derive(Debug, Default)]
pub struct BrowserSyncPullApplyData {
    pub synced_cookies: Vec<BrowserCookie>,
    pub synced_local_storage: LocalStorageMap,
    pub synced_tabs: Option<BrowserTabsSyncPayload>,
    pub synced_settings: Option<BrowserSettingsSyncPayload>,
    pub session_cookies_applied: usize,
    pub local_storage_origins_applied: usize,
    pub history_applied: usize,
    pub bookmarks_applied: usize,
    pub tabs_applied: usize,
    pub settings_applied: bool,
}

/// Counts of browser categories pushed during an upload cycle.
#[derive(Debug, Default, Clone, Copy)]
pub struct BrowserSyncPushCounts {
    pub session_cookies_pushed: usize,
    pub local_storage_origins_pushed: usize,
    pub history_pushed: usize,
    pub bookmarks_pushed: usize,
    pub tabs_pushed: usize,
    pub settings_pushed: bool,
}

/// Captures everything needed to perform a best-effort browser sync flush immediately before
/// revoking the session token during logout.
pub struct PreLogoutBrowserSyncJob {
    client: Arc<gpui_telegram_client::TelegramClient>,
    token: String,
    client_epoch: u64,
    user_id: u64,
    key: Arc<UnlockedUserVaultKey>,
    vault: Arc<CredentialVault>,
    profiles_root: PathBuf,
    known_rev: i64,
    ctx: BrowserSyncLocalContext,
    fingerprints: HashMap<String, String>,
}

impl PreLogoutBrowserSyncJob {
    /// Executes the bounded final push strictly BEFORE session revocation.
    pub async fn run_bounded(mut self) {
        let _ = tokio::time::timeout(PRE_LOGOUT_SYNC_TIMEOUT, async move {
            let _ = push_all_local_vault_items_with_context(
                &self.client,
                Some((&self.token, self.client_epoch)),
                &self.key,
                self.user_id,
                &self.vault,
                &self.profiles_root,
                None,
                &mut self.known_rev,
                Some(&self.ctx),
                Some(&mut self.fingerprints),
            )
            .await;
        })
        .await;
    }
}

/// Applies one decrypted cloud browser sync item (`BrowserCookie` session bundle, `BrowserHistory`,
/// `BrowserBookmarks`, `BrowserTabs`, or `BrowserSettings`) into local persistent stores and
/// populates `out` for live UI/engine hydration.
pub fn apply_pulled_browser_sync_item(
    category: UserVaultCategory,
    item_key: &str,
    plaintext: &[u8],
    ctx: &BrowserSyncLocalContext,
    out: &mut BrowserSyncPullApplyData,
) -> Result<bool, String> {
    if !ctx.sync_prefs.sync_enabled {
        return Ok(false);
    }

    match category {
        UserVaultCategory::BrowserCookie if item_key == BROWSER_SESSION_SYNC_ITEM_KEY => {
            if !ctx.sync_prefs.sync_sessions_and_cookies {
                return Ok(false);
            }
            let remote: BrowserSessionSyncPayload =
                decode_sync_payload_gzip(plaintext, MAX_SYNC_UNPACKED_BYTES)
                    .map_err(|e| format!("Corrupt browser session payload '{item_key}': {e}"))?;
            let now_secs = Utc::now().timestamp();
            let store = BrowserProfileStore::new(&ctx.user_browser_dir);
            let local_cookies = store
                .load_active_cookies("default", None, now_secs)
                .unwrap_or_default();
            let local_before = local_cookies.clone();
            let local_storage = store.load_local_storage("default", None).unwrap_or_default();
            let local = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                updated_at_ms: current_epoch_ms(),
                cleared_before_ms: ctx.session_cleared_before_ms,
                cookies: local_cookies,
                local_storage,
            };
            let merged = merge_session_payloads(&local, &remote, now_secs);
            let _ = store.save_cookies("default", None, &merged.cookies);
            let _ = store.save_local_storage("default", None, &merged.local_storage);

            out.session_cookies_applied = merged.cookies.len();
            out.local_storage_origins_applied = merged.local_storage.len();
            // Only hydrate genuinely new/updated remote cookies into live browser engines so
            // unchanged stale disk cookies never overwrite active login/handshake cookies.
            out.synced_cookies = bot_browser::browser_sync::compute_remote_cookie_delta(
                &local_before,
                &merged.cookies,
                &remote.cookies,
            );
            out.synced_local_storage = merged.local_storage.clone();
            Ok(true)
        }
        UserVaultCategory::BrowserHistory if item_key == BROWSER_HISTORY_SYNC_ITEM_KEY => {
            if !ctx.sync_prefs.sync_history {
                return Ok(false);
            }
            let payload: BrowserHistorySyncPayload =
                decode_sync_payload_gzip(plaintext, MAX_SYNC_UNPACKED_BYTES)
                    .map_err(|e| format!("Corrupt browser history payload '{item_key}': {e}"))?;
            let merged = ctx.cef_host.merge_history_from_sync(&payload);
            out.history_applied = out.history_applied.saturating_add(merged);
            Ok(true)
        }
        UserVaultCategory::BrowserBookmarks if item_key == BROWSER_BOOKMARKS_SYNC_ITEM_KEY => {
            if !ctx.sync_prefs.sync_bookmarks {
                return Ok(false);
            }
            let payload: BrowserBookmarksSyncPayload =
                decode_sync_payload_gzip(plaintext, MAX_SYNC_UNPACKED_BYTES)
                    .map_err(|e| format!("Corrupt browser bookmarks payload '{item_key}': {e}"))?;
            let merged = ctx.cef_host.merge_bookmarks_from_sync(&payload);
            out.bookmarks_applied = out.bookmarks_applied.saturating_add(merged);
            Ok(true)
        }
        UserVaultCategory::BrowserTabs if item_key == BROWSER_TABS_SYNC_ITEM_KEY => {
            if !ctx.sync_prefs.sync_open_tabs {
                return Ok(false);
            }
            let raw_payload: BrowserTabsSyncPayload =
                decode_sync_payload_gzip(plaintext, MAX_SYNC_UNPACKED_BYTES)
                    .map_err(|e| format!("Corrupt browser tabs payload '{item_key}': {e}"))?;
            let payload = sanitize_tabs_payload(raw_payload);
            out.tabs_applied = payload.tabs.len();
            out.synced_tabs = Some(payload);
            Ok(true)
        }
        UserVaultCategory::BrowserSettings if item_key == BROWSER_SETTINGS_SYNC_ITEM_KEY => {
            if !ctx.sync_prefs.sync_settings {
                return Ok(false);
            }
            let payload: BrowserSettingsSyncPayload =
                decode_sync_payload_gzip(plaintext, MAX_SYNC_UNPACKED_BYTES)
                    .map_err(|e| format!("Corrupt browser settings payload '{item_key}': {e}"))?;
            ctx.cef_host
                .merge_site_permissions_from_sync(&payload.site_permissions);
            ctx.cef_host
                .merge_site_zoom_from_sync(&payload.site_zoom);
            out.settings_applied = true;
            out.synced_settings = Some(payload);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Exports `localStorage` from a live CEF tab via `Runtime.evaluate` (bounded 512 keys / 2 MiB,
/// strictly origin-checked).
async fn export_cef_tab_local_storage(
    cef_host: &CefEngineHost,
    tab_id: u64,
    tab_url: &str,
) -> Option<(String, BTreeMap<String, String>)> {
    let origin = NormalizedOrigin::parse(tab_url).ok()?;
    let origin_str = origin.as_str().to_string();
    let expected_origin_json = serde_json::to_string(&origin_str).ok()?;
    let script = format!(
        r#"(() => {{
  if (window.location.origin !== {expected_origin_json}) return null;
  const out = {{}};
  let totalBytes = 0;
  const maxKeys = 512;
  const maxBytes = 2 * 1024 * 1024;
  const len = Math.min(window.localStorage.length || 0, maxKeys);
  for (let i = 0; i < len; i++) {{
    const k = window.localStorage.key(i);
    if (k === null) continue;
    const v = window.localStorage.getItem(k);
    if (v === null) continue;
    totalBytes += k.length + v.length;
    if (totalBytes > maxBytes) break;
    out[k] = v;
  }}
  return out;
}})()"#
    );
    let val = cef_host
        .send_cdp_async(
            tab_id,
            "Runtime.evaluate",
            serde_json::json!({
                "expression": script,
                "returnByValue": true
            }),
        )
        .await
        .ok()?;
    let obj = val.pointer("/result/value")?.as_object()?;
    let mut entries = BTreeMap::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            entries.insert(k.clone(), s.to_string());
        }
    }
    if entries.is_empty() {
        None
    } else {
        Some((origin_str, entries))
    }
}

/// Collects live cookies + `localStorage` from all active engines (`CEF 156`, macOS `WKWebView`,
/// `RustCDP`) merged with `BrowserProfileStore("default")`, persists the merged portable snapshot
/// locally, and pushes changed browser sync categories to the user's encrypted cloud vault.
#[allow(clippy::too_many_arguments)]
pub async fn push_browser_sync_categories_with_session(
    client: &gpui_telegram_client::TelegramClient,
    pinned: Option<(&str, u64)>,
    key: &UnlockedUserVaultKey,
    user_id: u64,
    ctx: &BrowserSyncLocalContext,
    known_latest_rev: &mut i64,
    mut fingerprints: Option<&mut HashMap<String, String>>,
) -> Result<BrowserSyncPushCounts, String> {
    let mut counts = BrowserSyncPushCounts::default();
    if !ctx.sync_prefs.sync_enabled {
        return Ok(counts);
    }
    let now_ms = current_epoch_ms();
    let now_secs = Utc::now().timestamp();

    // 1. Active Website Login Sessions (Cookies + per-origin localStorage)
    if ctx.sync_prefs.sync_sessions_and_cookies {
        let mut live_cookies: Vec<BrowserCookie> = Vec::new();
        if ctx.cef_host.is_connected() {
            let _ = ctx.cef_host.heal_poisoned_profile_cookies_once_async().await;
            if let Ok(wire_cookies) = ctx.cef_host.list_profile_cookies_async().await {
                live_cookies.extend(wire_cookies_to_browser_cookies(&wire_cookies));
            }
        }
        let mut live_storage: LocalStorageMap = BTreeMap::new();
        for backend in &ctx.live_backends {
            if let Ok(bk_cookies) = backend.export_cookies(None).await {
                live_cookies.extend(bk_cookies);
            }
            if let Ok(bk_storage) = backend.export_local_storage().await {
                for (orig, entries) in bk_storage {
                    live_storage.entry(orig).or_default().extend(entries);
                }
            }
        }
        if ctx.cef_host.is_connected() {
            for (cef_tid, url) in ctx.cef_http_tabs.iter().take(MAX_CEF_TABS_FOR_STORAGE_EXPORT) {
                if let Some((orig, entries)) =
                    export_cef_tab_local_storage(&ctx.cef_host, *cef_tid, url).await
                {
                    live_storage.entry(orig).or_default().extend(entries);
                }
            }
        }

        let dir_for_store = ctx.user_browser_dir.clone();
        let cleared_before_ms = ctx.session_cleared_before_ms;
        let session_payload = tokio::task::spawn_blocking(move || {
            let store = BrowserProfileStore::new(&dir_for_store);
            let disk_cookies = store
                .load_active_cookies("default", None, now_secs)
                .unwrap_or_default();
            let disk_storage = store.load_local_storage("default", None).unwrap_or_default();
            let base = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                updated_at_ms: now_ms,
                cleared_before_ms,
                cookies: disk_cookies,
                local_storage: disk_storage,
            };
            let live = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                updated_at_ms: now_ms,
                cleared_before_ms,
                cookies: live_cookies,
                local_storage: live_storage,
            };
            let merged = merge_session_payloads(&base, &live, now_secs);
            let _ = store.save_cookies("default", None, &merged.cookies);
            let _ = store.save_local_storage("default", None, &merged.local_storage);
            merged
        })
        .await
        .map_err(|e| format!("session export join error: {e}"))?;

        let mut fp_payload = session_payload.clone();
        fp_payload.updated_at_ms = 0;
        let fp = sync_payload_fingerprint_hex(&fp_payload).unwrap_or_default();
        let should_push = (!session_payload.cookies.is_empty()
            || !session_payload.local_storage.is_empty()
            || session_payload.cleared_before_ms > 0)
            && fingerprints
                .as_deref()
                .and_then(|m| m.get(BROWSER_SESSION_SYNC_ITEM_KEY))
                .map(|prev| prev != &fp)
                .unwrap_or(true);

        if should_push {
            let compressed: Zeroizing<Vec<u8>> =
                encode_sync_payload_gzip(&session_payload, MAX_SYNC_COMPRESSED_BYTES)
                    .map_err(|e| format!("Failed encoding browser session sync payload: {e}"))?;
            seal_and_put_vault_item_with_session(
                client,
                pinned,
                key,
                user_id,
                UserVaultCategory::BrowserCookie,
                BROWSER_SESSION_SYNC_ITEM_KEY,
                &compressed,
                known_latest_rev,
            )
            .await?;
            if let Some(ref mut map) = fingerprints {
                map.insert(BROWSER_SESSION_SYNC_ITEM_KEY.to_string(), fp);
            }
            counts.session_cookies_pushed = session_payload.cookies.len();
            counts.local_storage_origins_pushed = session_payload.local_storage.len();
        }
    }

    // 2. Browsing History (visits + tombstones + clear-all watermark)
    if ctx.sync_prefs.sync_history {
        let host = Arc::clone(&ctx.cef_host);
        let payload = tokio::task::spawn_blocking(move || {
            host.export_history_for_sync(MAX_SYNC_HISTORY_ENTRIES)
        })
        .await
        .map_err(|e| format!("history export join error: {e}"))?;

        let fp_payload = BrowserHistorySyncPayload {
            updated_at_ms: 0,
            ..payload.clone()
        };
        let fp = sync_payload_fingerprint_hex(&fp_payload).unwrap_or_default();
        let should_push = (!payload.visits.is_empty()
            || !payload.deleted_urls.is_empty()
            || payload.cleared_before_ms > 0)
            && fingerprints
                .as_deref()
                .and_then(|m| m.get(BROWSER_HISTORY_SYNC_ITEM_KEY))
                .map(|prev| prev != &fp)
                .unwrap_or(true);
        if should_push {
            let compressed = encode_sync_payload_gzip(&payload, MAX_SYNC_COMPRESSED_BYTES)
                .map_err(|e| format!("Failed encoding browser history sync payload: {e}"))?;
            seal_and_put_vault_item_with_session(
                client,
                pinned,
                key,
                user_id,
                UserVaultCategory::BrowserHistory,
                BROWSER_HISTORY_SYNC_ITEM_KEY,
                &compressed,
                known_latest_rev,
            )
            .await?;
            if let Some(ref mut map) = fingerprints {
                map.insert(BROWSER_HISTORY_SYNC_ITEM_KEY.to_string(), fp);
            }
            counts.history_pushed = payload.visits.len();
        }
    }

    // 3. Persistent Bookmarks (including LWW deletion tombstones)
    if ctx.sync_prefs.sync_bookmarks {
        let payload = ctx.cef_host.export_bookmarks_for_sync();
        let fp_payload = BrowserBookmarksSyncPayload {
            updated_at_ms: 0,
            ..payload.clone()
        };
        let fp = sync_payload_fingerprint_hex(&fp_payload).unwrap_or_default();
        let should_push = !payload.bookmarks.is_empty()
            && fingerprints
                .as_deref()
                .and_then(|m| m.get(BROWSER_BOOKMARKS_SYNC_ITEM_KEY))
                .map(|prev| prev != &fp)
                .unwrap_or(true);
        if should_push {
            let compressed = encode_sync_payload_gzip(&payload, MAX_SYNC_COMPRESSED_BYTES)
                .map_err(|e| format!("Failed encoding browser bookmarks sync payload: {e}"))?;
            seal_and_put_vault_item_with_session(
                client,
                pinned,
                key,
                user_id,
                UserVaultCategory::BrowserBookmarks,
                BROWSER_BOOKMARKS_SYNC_ITEM_KEY,
                &compressed,
                known_latest_rev,
            )
            .await?;
            if let Some(ref mut map) = fingerprints {
                map.insert(BROWSER_BOOKMARKS_SYNC_ITEM_KEY.to_string(), fp);
            }
            counts.bookmarks_pushed = payload.bookmarks.iter().filter(|b| !b.deleted).count();
        }
    }

    // 4. Open Tabs & Recently Closed Tabs
    if ctx.sync_prefs.sync_open_tabs {
        if let Some(raw_tabs_payload) = ctx.tabs_payload.clone() {
            let tabs_payload = sanitize_tabs_payload(raw_tabs_payload);
            let fp_payload = BrowserTabsSyncPayload {
                updated_at_ms: 0,
                ..tabs_payload.clone()
            };
            let fp = sync_payload_fingerprint_hex(&fp_payload).unwrap_or_default();
            let should_push = (!tabs_payload.tabs.is_empty()
                || !tabs_payload.closed_tabs.is_empty())
                && fingerprints
                    .as_deref()
                    .and_then(|m| m.get(BROWSER_TABS_SYNC_ITEM_KEY))
                    .map(|prev| prev != &fp)
                    .unwrap_or(true);
            if should_push {
                let compressed = encode_sync_payload_gzip(&tabs_payload, MAX_SYNC_COMPRESSED_BYTES)
                    .map_err(|e| format!("Failed encoding browser tabs sync payload: {e}"))?;
                seal_and_put_vault_item_with_session(
                    client,
                    pinned,
                    key,
                    user_id,
                    UserVaultCategory::BrowserTabs,
                    BROWSER_TABS_SYNC_ITEM_KEY,
                    &compressed,
                    known_latest_rev,
                )
                .await?;
                if let Some(ref mut map) = fingerprints {
                    map.insert(BROWSER_TABS_SYNC_ITEM_KEY.to_string(), fp);
                }
                counts.tabs_pushed = tabs_payload.tabs.len();
            }
        }
    }

    // 5. Site Permissions, Per-Site Zoom Levels, and Portable Browser Preferences
    if ctx.sync_prefs.sync_settings {
        let site_permissions = ctx.cef_host.list_all_site_permissions();
        let site_zoom = ctx.cef_host.export_site_zoom_for_sync();
        let payload = BrowserSettingsSyncPayload {
            schema_version: BROWSER_SYNC_SCHEMA_VERSION,
            updated_at_ms: now_ms,
            default_search_engine: Some(ctx.browser_prefs.default_search_engine.clone()),
            open_links_in_builtin_browser: Some(ctx.browser_prefs.open_links_in_builtin_browser),
            auto_open_agent_pages: Some(ctx.browser_prefs.auto_open_agent_pages),
            share_signins_with_remote: Some(ctx.browser_prefs.share_signins_with_remote),
            agent_allowed_origins: ctx.browser_prefs.agent_allowed_origins.clone(),
            agent_blocked_origins: ctx.browser_prefs.agent_blocked_origins.clone(),
            site_permissions,
            site_zoom,
        };
        let fp_payload = BrowserSettingsSyncPayload {
            updated_at_ms: 0,
            ..payload.clone()
        };
        let fp = sync_payload_fingerprint_hex(&fp_payload).unwrap_or_default();
        let should_push = fingerprints
            .as_deref()
            .and_then(|m| m.get(BROWSER_SETTINGS_SYNC_ITEM_KEY))
            .map(|prev| prev != &fp)
            .unwrap_or(true);
        if should_push {
            let compressed = encode_sync_payload_gzip(&payload, MAX_SYNC_COMPRESSED_BYTES)
                .map_err(|e| format!("Failed encoding browser settings sync payload: {e}"))?;
            seal_and_put_vault_item_with_session(
                client,
                pinned,
                key,
                user_id,
                UserVaultCategory::BrowserSettings,
                BROWSER_SETTINGS_SYNC_ITEM_KEY,
                &compressed,
                known_latest_rev,
            )
            .await?;
            if let Some(ref mut map) = fingerprints {
                map.insert(BROWSER_SETTINGS_SYNC_ITEM_KEY.to_string(), fp);
            }
            counts.settings_pushed = true;
        }
    }

    Ok(counts)
}

impl AppShell {
    /// Captures a snapshot of local browser stores, tabs, preferences, and live engine handles
    /// for executing an async bidirectional browser sync pass.
    pub(crate) fn build_browser_sync_local_context(
        &mut self,
        user_id: u64,
        cx: &mut Context<Self>,
    ) -> BrowserSyncLocalContext {
        let user_browser_dir = self
            .ensure_fabushi_harness()
            .bot_browser_dir(Some(user_id));
        let cef_host = self.ensure_cef_host();
        let device_name = resolve_device_display_name();
        let (tabs_payload, live_backends, cef_http_tabs) = if let Some(ref bw) =
            self.browser_workspace
        {
            let w = bw.read(cx);
            (
                Some(w.export_synced_tabs_payload(&device_name)),
                w.live_sync_backends(),
                w.open_cef_http_tabs(),
            )
        } else {
            (None, Vec::new(), Vec::new())
        };
        BrowserSyncLocalContext {
            user_browser_dir,
            cef_host,
            sync_prefs: self.preferences.browser.sync.clone(),
            browser_prefs: self.preferences.browser.clone(),
            tabs_payload,
            live_backends,
            cef_http_tabs,
            session_cleared_before_ms: self.bot_browser.browser_session_cleared_before_ms,
            device_name,
        }
    }

    /// Applies pulled browser sync data (cookies/localStorage, history, bookmarks, tabs,
    /// portable browser preferences) into the live `BrowserWorkspace` and `AppPreferences`.
    pub(crate) fn apply_browser_sync_pull_data_to_ui(
        &mut self,
        data: BrowserSyncPullApplyData,
        cx: &mut Context<Self>,
    ) {
        let prev_suppress = self.bot_browser.suppress_browser_sync_schedule;
        self.bot_browser.suppress_browser_sync_schedule = true;

        if data.session_cookies_applied > 0 {
            self.bot_browser.browser_synced_cookies_count = data.session_cookies_applied;
        }
        if let Some(ref settings) = data.synced_settings {
            if self.preferences.browser.sync.sync_enabled
                && self.preferences.browser.sync.sync_settings
            {
                let mut next_prefs = self.preferences.browser.clone();
                if let Some(ref engine) = settings.default_search_engine {
                    if !engine.trim().is_empty() {
                        next_prefs.default_search_engine = engine.clone();
                    }
                }
                if let Some(v) = settings.open_links_in_builtin_browser {
                    next_prefs.open_links_in_builtin_browser = v;
                }
                if let Some(v) = settings.auto_open_agent_pages {
                    next_prefs.auto_open_agent_pages = v;
                }
                if let Some(v) = settings.share_signins_with_remote {
                    next_prefs.share_signins_with_remote = v;
                }
                for rule in &settings.agent_allowed_origins {
                    if !next_prefs.agent_allowed_origins.iter().any(|r| r == rule)
                        && !next_prefs.agent_blocked_origins.iter().any(|r| r == rule)
                    {
                        next_prefs.agent_allowed_origins.push(rule.clone());
                    }
                }
                for rule in &settings.agent_blocked_origins {
                    if !next_prefs.agent_blocked_origins.iter().any(|r| r == rule) {
                        next_prefs.agent_blocked_origins.push(rule.clone());
                    }
                }
                if next_prefs != self.preferences.browser {
                    self.update_preferences(cx, |p| {
                        p.browser = next_prefs.clone();
                    });
                    let host = self.ensure_cef_host();
                    host.set_search_engine(bot_browser::engine::SearchEngine::from_id(
                        &next_prefs.default_search_engine,
                    ));
                    host.set_share_sign_ins(next_prefs.share_signins_with_remote);
                    self.sync_browser_subagent_preferences_to_active_host();
                    self.sync_desktop_origin_policy_to_extension();
                }
            }
        }

        // Hydrate live BrowserWorkspace (cookies, localStorage, history, bookmarks, open tabs).
        if let Some(ref bw) = self.browser_workspace {
            let cookies = data.synced_cookies;
            let storage = data.synced_local_storage;
            let tabs = data.synced_tabs;
            bw.update(cx, |w, wcx| {
                w.hydrate_history_from_store(wcx);
                if !cookies.is_empty() || !storage.is_empty() {
                    w.apply_synced_cookies_and_storage(cookies, storage, wcx);
                }
                if let Some(ref synced_tabs) = tabs {
                    let _ = w.apply_synced_tabs_if_empty(synced_tabs, wcx);
                }
                wcx.notify();
            });
        } else if !data.synced_cookies.is_empty() {
            // Even before BrowserWorkspace is opened, push synced cookies into connected CEF host.
            let host = self.ensure_cef_host();
            if host.is_connected() {
                let wire = bot_browser::browser_sync::browser_cookies_to_wire_cookies(
                    &data.synced_cookies,
                );
                let rt = self.client.runtime().clone();
                rt.spawn(async move {
                    let _ = host.heal_poisoned_profile_cookies_once_async().await;
                    let _ = host.import_profile_cookies_async(wire).await;
                });
            }
        }

        let host = self.ensure_cef_host();
        self.bot_browser.browser_synced_history_count = host.history_count();
        self.bot_browser.browser_synced_bookmarks_count = host.bookmark_count();
        if let Some(ref bw) = self.browser_workspace {
            self.bot_browser.browser_synced_tabs_count = bw
                .read(cx)
                .session
                .tabs
                .iter()
                .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
                .count();
        }

        self.bot_browser.suppress_browser_sync_schedule = prev_suppress;
        self.sync_browser_settings_view(cx);
        self.sync_vault_custody_to_settings(cx);
    }

    /// Schedules a debounced automatic browser data sync after any local browser mutation.
    /// Rapid mutations coalesce cleanly into a single background pull+push pass.
    pub fn schedule_debounced_browser_sync(
        &mut self,
        kind: BrowserDataMutationKind,
        cx: &mut Context<Self>,
    ) {
        if self.bot_browser.suppress_browser_sync_schedule
            || !self.is_authenticated
            || !self.preferences.browser.sync.sync_enabled
            || self.bot_browser.unlocked_vault_key.is_none()
        {
            return;
        }
        let delay = match kind {
            BrowserDataMutationKind::Bookmarks
            | BrowserDataMutationKind::Credentials
            | BrowserDataMutationKind::ImportedData
            | BrowserDataMutationKind::Settings => Duration::from_millis(450),
            BrowserDataMutationKind::SessionAndHistory | BrowserDataMutationKind::Tabs => {
                Duration::from_millis(2500)
            }
        };
        self.bot_browser.browser_sync_debounce_generation = self
            .bot_browser
            .browser_sync_debounce_generation
            .wrapping_add(1);
        let debounce_gen = self.bot_browser.browser_sync_debounce_generation;
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let tokio_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            tokio_handle.spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = tx.send(());
            });
            if rx.await.is_err() {
                return;
            }
            let _ = weak.update(app, |shell, cx| {
                if shell.bot_browser.vault_bootstrap_generation != boot_gen
                    || shell.bot_browser.browser_sync_debounce_generation != debounce_gen
                {
                    return;
                }
                shell.trigger_browser_sync_now(false, false, cx);
            });
        })
        .detach();
    }

    /// Runs a single-flight bidirectional browser sync (pull remote delta + push changed local data).
    pub fn trigger_browser_sync_now(
        &mut self,
        force_push_all: bool,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_authenticated || !self.preferences.browser.sync.sync_enabled {
            return;
        }
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        let Some(unlocked_key) = self.bot_browser.unlocked_vault_key.clone() else {
            if show_toast {
                let is_zh = self.active_lang_id().starts_with("zh");
                self.show_non_chat_toast(
                    if is_zh {
                        "浏览器同步保险库尚未解锁，请在「设置 → 隐私与安全」检查解锁状态"
                    } else {
                        "Browser sync vault is still locked; check Settings → Privacy & Security"
                    },
                    3000,
                    cx,
                );
            }
            return;
        };
        if self.bot_browser.browser_sync_in_flight {
            self.bot_browser.browser_sync_rerun_needed = true;
            return;
        }
        let Ok(orch) = self.ensure_bot_browser_orchestrator(cx) else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };

        self.bot_browser.browser_sync_in_flight = true;
        self.bot_browser.browser_sync_rerun_needed = false;
        self.bot_browser.browser_sync_last_error = None;
        if force_push_all {
            self.bot_browser.browser_sync_fingerprints.clear();
        }
        self.sync_browser_settings_view(cx);

        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let since_rev = if force_push_all {
            0
        } else {
            self.bot_browser.vault_sync_revision
        };
        let local_ctx = self.build_browser_sync_local_context(user_id, cx);
        let profiles_root = local_ctx.user_browser_dir.join("profiles");
        let mut fingerprints_snapshot = self.bot_browser.browser_sync_fingerprints.clone();
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                let _ = weak.update(app, |shell, cx| {
                    shell.bot_browser.browser_sync_in_flight = false;
                    shell.sync_browser_settings_view(cx);
                });
                return;
            }
            let sync_res = runtime
                .spawn({
                    let fence = fence.clone();
                    let unlocked_key = Arc::clone(&unlocked_key);
                    let orch = Arc::clone(&orch);
                    async move {
                        let pull_report = pull_and_apply_user_vault_items_with_context(
                            &fence.client,
                            Some((&fence.token, fence.client_epoch)),
                            &unlocked_key,
                            user_id,
                            orch.vault(),
                            &profiles_root,
                            since_rev,
                            Some(&local_ctx),
                        )
                        .await?;
                        let mut rev = pull_report.latest_revision;
                        let push_report = push_all_local_vault_items_with_context(
                            &fence.client,
                            Some((&fence.token, fence.client_epoch)),
                            &unlocked_key,
                            user_id,
                            orch.vault(),
                            &profiles_root,
                            None,
                            &mut rev,
                            Some(&local_ctx),
                            Some(&mut fingerprints_snapshot),
                        )
                        .await?;
                        let pending = fetch_pending_device_sync_rows(&fence).await;
                        let orch_metas = Arc::clone(&orch);
                        let metas = tokio::task::spawn_blocking(move || {
                            collect_credential_metas_from_vault(orch_metas.vault())
                        })
                        .await
                        .unwrap_or_default();
                        Ok::<_, String>((
                            pull_report,
                            push_report,
                            metas,
                            pending,
                            fingerprints_snapshot,
                        ))
                    }
                })
                .await
                .map_err(|e| format!("browser sync task join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    shell.bot_browser.browser_sync_in_flight = false;
                    return;
                }
                shell.bot_browser.browser_sync_in_flight = false;
                let lang = shell.active_lang_id();
                match sync_res {
                    Ok((pull_r, push_r, metas, pending, next_fps)) => {
                        shell.bot_browser.vault_sync_revision = shell
                            .bot_browser
                            .vault_sync_revision
                            .max(pull_r.latest_revision)
                            .max(push_r.latest_revision);
                        shell.bot_browser.vault_last_sync_at_ms = Some(current_epoch_ms());
                        shell.bot_browser.browser_sync_fingerprints = next_fps;
                        shell.bot_browser.browser_sync_last_error = None;
                        shell.bot_browser.cached_credential_metas = metas;
                        shell.bot_browser.pending_device_approvals = pending;
                        if push_r.browser_sync.session_cookies_pushed > 0 {
                            shell.bot_browser.browser_synced_cookies_count =
                                push_r.browser_sync.session_cookies_pushed;
                        }
                        let summary = format_browser_sync_summary(&pull_r, &push_r, lang);
                        shell.bot_browser.browser_sync_last_summary = Some(summary.clone());
                        shell.bot_browser.vault_last_sync_count = shell
                            .bot_browser
                            .cached_credential_metas
                            .len()
                            + shell.bot_browser.browser_synced_cookies_count
                            + shell.ensure_cef_host().bookmark_count();

                        shell.apply_browser_sync_pull_data_to_ui(pull_r.browser_sync, cx);
                        if show_toast {
                            shell.show_non_chat_toast(summary, 3200, cx);
                        }
                    }
                    Err(err) => {
                        shell.bot_browser.browser_sync_last_error = Some(err.clone());
                        if show_toast {
                            shell.show_non_chat_toast(
                                if lang.starts_with("zh") {
                                    format!("浏览器云同步失败：{err}")
                                } else {
                                    format!("Browser cloud sync failed: {err}")
                                },
                                3500,
                                cx,
                            );
                        }
                        shell.sync_browser_settings_view(cx);
                    }
                }
                if shell.bot_browser.browser_sync_rerun_needed {
                    shell.bot_browser.browser_sync_rerun_needed = false;
                    shell.trigger_browser_sync_now(false, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts a single-flight periodic background sync loop (120s) for the active unlocked session.
    pub(crate) fn spawn_periodic_browser_sync_loop(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated || self.bot_browser.unlocked_vault_key.is_none() {
            return;
        }
        self.bot_browser.browser_sync_loop_generation = self
            .bot_browser
            .browser_sync_loop_generation
            .wrapping_add(1);
        let loop_gen = self.bot_browser.browser_sync_loop_generation;
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let tokio_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| loop {
            let (tx, rx) = futures::channel::oneshot::channel::<()>();
            tokio_handle.spawn(async move {
                tokio::time::sleep(PERIODIC_BROWSER_SYNC_INTERVAL).await;
                let _ = tx.send(());
            });
            if rx.await.is_err() {
                break;
            }
            let keep_going = weak
                .update(app, |shell, cx| {
                    if !fence.is_valid(shell)
                        || shell.bot_browser.vault_bootstrap_generation != boot_gen
                        || shell.bot_browser.browser_sync_loop_generation != loop_gen
                        || shell.bot_browser.unlocked_vault_key.is_none()
                    {
                        return false;
                    }
                    if shell.preferences.browser.sync.sync_enabled
                        && !shell.bot_browser.browser_sync_in_flight
                    {
                        shell.trigger_browser_sync_now(false, false, cx);
                    }
                    true
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    /// Upgrades an unlocked `device_keychain_v2` vault to `account_key_v1` so logging in on any
    /// new device automatically restores browser data without device-approval prompts.
    pub fn enable_account_auto_sync_from_settings(&mut self, cx: &mut Context<Self>) {
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        let Some(unlocked_key) = self.bot_browser.unlocked_vault_key.clone() else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = runtime
                .spawn({
                    let fence = fence.clone();
                    let unlocked_key = Arc::clone(&unlocked_key);
                    async move {
                        let env_resp = fence
                            .client
                            .get_user_vault_envelope_with_token(&fence.token, fence.client_epoch)
                            .await
                            .map_err(|e| format!("Failed fetching current vault envelope: {e}"))?;
                        let existing_dto = env_resp.envelope.ok_or_else(|| {
                            "No existing cloud vault envelope found to upgrade".to_string()
                        })?;
                        let existing_env =
                            super::shell_bot_browser::user_vault_envelope_from_proto(&existing_dto);
                        let wrap_resp = fence
                            .client
                            .get_user_vault_account_wrap_key_with_token(
                                &fence.token,
                                fence.client_epoch,
                            )
                            .await
                            .map_err(|e| format!("Failed fetching account sync wrap key: {e}"))?;
                        let wrap_key = AccountSyncWrapKey::from_b64(&wrap_resp.wrap_key_b64)
                            .map_err(|e| format!("Invalid account wrap key: {e}"))?;
                        let env = tokio::task::spawn_blocking(move || {
                            UserVaultCrypto::rewrap_root_key_with_account_key(
                                user_id,
                                &unlocked_key,
                                &existing_env,
                                &wrap_key,
                            )
                        })
                        .await
                        .map_err(|e| format!("rewrap join error: {e}"))?
                        .map_err(|e| format!("Failed rewrapping vault key: {e}"))?;
                        let dto = user_vault_envelope_to_proto(&env);
                        fence
                            .client
                            .put_user_vault_envelope_with_token(
                                &fence.token,
                                fence.client_epoch,
                                &dto,
                            )
                            .await
                            .map_err(|e| format!("Failed uploading account_key_v1 envelope: {e}"))?;
                        Ok::<(), String>(())
                    }
                })
                .await
                .map_err(|e| format!("upgrade join error: {e}"))
                .and_then(|r| r);

            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell)
                    || shell.bot_browser.vault_bootstrap_generation != boot_gen
                {
                    return;
                }
                let is_zh = shell.active_lang_id().starts_with("zh");
                match res {
                    Ok(()) => {
                        shell.bot_browser.vault_kdf_alg =
                            Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1.to_string());
                        shell.show_non_chat_toast(
                            if is_zh {
                                "已开启账号跨设备自动同步：下次在任意设备登录将自动恢复浏览器数据"
                            } else {
                                "Automatic cross-device account sync enabled"
                            },
                            3500,
                            cx,
                        );
                        shell.trigger_browser_sync_now(true, false, cx);
                    }
                    Err(err) => {
                        shell.show_non_chat_toast(
                            if is_zh {
                                format!("开启跨设备自动同步失败：{err}")
                            } else {
                                format!("Failed enabling auto sync: {err}")
                            },
                            3500,
                            cx,
                        );
                    }
                }
                shell.sync_browser_settings_view(cx);
                shell.sync_vault_custody_to_settings(cx);
            });
        })
        .detach();
    }

    /// Snapshots local browser data and active auth token right before logout teardown so a
    /// bounded final push executes strictly before `revoke_session`.
    pub(crate) fn prepare_pre_logout_browser_sync_job(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<PreLogoutBrowserSyncJob> {
        if !self.is_authenticated || !self.preferences.browser.sync.sync_enabled {
            return None;
        }
        let user_id = self.session_sync.user_id?;
        let fence = self.capture_client_fence()?;
        let key = self.bot_browser.unlocked_vault_key.clone()?;
        let orch = self.bot_browser.orchestrator.clone()?;
        let ctx = self.build_browser_sync_local_context(user_id, cx);
        let profiles_root = ctx.user_browser_dir.join("profiles");
        Some(PreLogoutBrowserSyncJob {
            client: fence.client,
            token: fence.token,
            client_epoch: fence.client_epoch,
            user_id,
            key,
            vault: Arc::clone(orch.vault()),
            profiles_root,
            known_rev: self.bot_browser.vault_sync_revision,
            ctx,
            fingerprints: self.bot_browser.browser_sync_fingerprints.clone(),
        })
    }

    /// Builds the live Chrome-style sync status snapshot displayed in `Settings > Browser`.
    pub(crate) fn build_browser_sync_status_snapshot(
        &self,
        cx: &App,
    ) -> BrowserSyncStatusSnapshot {
        let host_opt = self.bot_browser.cef_host.as_ref();
        let history_count = host_opt
            .map(|h| h.history_count())
            .unwrap_or(self.bot_browser.browser_synced_history_count);
        let bookmarks_count = host_opt
            .map(|h| h.bookmark_count())
            .unwrap_or(self.bot_browser.browser_synced_bookmarks_count);
        let permissions_count = host_opt
            .map(|h| h.list_all_site_permissions().len())
            .unwrap_or(0);
        let open_tabs_count = self
            .browser_workspace
            .as_ref()
            .map(|bw| {
                bw.read(cx)
                    .session
                    .tabs
                    .iter()
                    .filter(|t| t.url.starts_with("http://") || t.url.starts_with("https://"))
                    .count()
            })
            .unwrap_or(self.bot_browser.browser_synced_tabs_count);
        let cookies_count = self
            .bot_browser
            .browser_cookie_count
            .unwrap_or(self.bot_browser.browser_synced_cookies_count)
            .max(self.bot_browser.browser_synced_cookies_count);
        let unlocked = self.bot_browser.unlocked_vault_key.is_some();
        let kdf_alg = self.bot_browser.vault_kdf_alg.clone();
        let can_upgrade_to_account_auto_sync = unlocked
            && kdf_alg.as_deref().is_some()
            && kdf_alg.as_deref() != Some(USER_VAULT_KDF_ALG_ACCOUNT_KEY_V1);
        let last_sync_label = self
            .bot_browser
            .vault_last_sync_at_ms
            .map(format_ms_human)
            .filter(|s| !s.is_empty());

        BrowserSyncStatusSnapshot {
            authenticated: self.is_authenticated,
            account_label: self
                .session_sync
                .username
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(|u| format!("@{u}"))
                .or_else(|| {
                    self.session_sync
                        .user_id
                        .map(|uid| format!("ID {uid}"))
                }),
            vault_unlocked: unlocked,
            vault_locked_needs_action: matches!(
                self.bot_browser.vault_custody_status,
                VaultCustodyStatus::AwaitingDeviceApproval { .. }
                    | VaultCustodyStatus::NeedsRecoveryKey
            ),
            encryption_mode: kdf_alg,
            can_upgrade_to_account_auto_sync,
            syncing: self.bot_browser.browser_sync_in_flight,
            last_sync_label,
            last_sync_summary: self.bot_browser.browser_sync_last_summary.clone(),
            last_error: self.bot_browser.browser_sync_last_error.clone(),
            cookies_count,
            passwords_count: self.bot_browser.cached_credential_metas.len(),
            history_count,
            bookmarks_count,
            open_tabs_count,
            permissions_count,
        }
    }
}

fn format_browser_sync_summary(
    pull_r: &VaultPullReport,
    push_r: &VaultPushReport,
    lang: &str,
) -> String {
    let cookies = pull_r
        .browser_sync
        .session_cookies_applied
        .max(push_r.browser_sync.session_cookies_pushed);
    let passwords = pull_r.passwords_applied + push_r.passwords_pushed;
    let history = pull_r.browser_sync.history_applied + push_r.browser_sync.history_pushed;
    let bookmarks = pull_r.browser_sync.bookmarks_applied + push_r.browser_sync.bookmarks_pushed;
    let tabs = pull_r
        .browser_sync
        .tabs_applied
        .max(push_r.browser_sync.tabs_pushed);

    if cookies == 0 && passwords == 0 && history == 0 && bookmarks == 0 && tabs == 0 {
        return tr_str(
            lang,
            "浏览器数据已是最新（已与账号同步）",
            "Browser data is up to date with your account",
        )
        .to_string();
    }

    if lang.starts_with("zh") {
        format!(
            "已同步浏览器数据：登录态 {cookies} 条 · 密码 {passwords} 条 · 历史 {history} 条 · 书签 {bookmarks} 条 · 标签页 {tabs} 个"
        )
    } else {
        format!(
            "Synced browser data: {cookies} cookies · {passwords} logins · {history} history · {bookmarks} bookmarks · {tabs} tabs"
        )
    }
}
