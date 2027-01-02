//! Proactive background browser login session keep-alive & auto-refresh runner for `AppShell`.
//!
//! Periodically inspects active login cookies across both the default built-in browser profile and
//! isolated fingerprint profiles, refreshes sliding-expiration sessions via hidden background CEF
//! tabs (strictly honoring each fingerprint profile's isolated proxy bridge fail-closed), persists
//! refreshed cookies locally, triggers cloud sync to other devices, and honestly surfaces
//! `NeedsReauth` whenever a website requires MFA, QR scan, or CAPTCHA re-authentication.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bot_browser::browser_sync::{
    BROWSER_SYNC_SCHEMA_VERSION, BrowserSessionSyncPayload, merge_session_payloads,
    wire_cookies_to_browser_cookies,
};
use bot_browser::engine::{CefEngineHost, CefEngineHostPool, ContextKind, OpenTabOptions};
use bot_browser::session_keepalive::{
    KeepAliveHealth, KeepAliveRefreshOutcome, KeepAliveSiteState, KeepAliveStore,
    KeepAliveStoreSnapshot, SessionKeepAlivePreferences, analyze_profile_sessions,
    classify_keepalive_outcome, is_safe_keepalive_url, select_due_refreshes,
};
use bot_browser::{
    BrowserCookie, BrowserProfileStore, FINGERPRINT_PROFILES_DB_FILENAME,
    FingerprintProfileManager, ProxyBridgeManager,
};
use chrono::Utc;
use gpui::*;

use super::shell_bot_browser::current_epoch_ms;
use crate::views::browser::BrowserWorkspace;
use crate::views::shell::AppShell;

/// Initial delay after login before the first keep-alive scan & due-site check.
const INITIAL_KEEPALIVE_DELAY: Duration = Duration::from_secs(35);
/// Background scheduler cadence (5 minutes; actual per-site refresh respects user interval >=30m).
const KEEPALIVE_SCHEDULER_TICK: Duration = Duration::from_secs(300);
/// Maximum due sites refreshed during a single automatic background tick.
const MAX_AUTO_REFRESHES_PER_TICK: usize = 2;
/// Maximum sites refreshed during a manual "Refresh all logins" click.
const MAX_MANUAL_REFRESHES_PER_RUN: usize = 8;
/// Maximum time to wait for a hidden keep-alive tab to finish loading.
const KEEPALIVE_PAGE_LOAD_TIMEOUT: Duration = Duration::from_secs(18);
/// Extra settle wait after `loading == false` so XHR / sliding `Set-Cookie` responses commit.
const KEEPALIVE_POST_LOAD_SETTLE: Duration = Duration::from_secs(2);

struct KeepAliveRunContext {
    user_browser_dir: PathBuf,
    default_host: Arc<CefEngineHost>,
    fp_pool: Option<Arc<CefEngineHostPool>>,
    proxy_bridges: Arc<ProxyBridgeManager>,
    prefs: SessionKeepAlivePreferences,
    known_urls: Vec<String>,
}

struct KeepAlivePassOutcome {
    sites: Vec<KeepAliveSiteState>,
    refreshed_count: usize,
    needs_reauth_count: usize,
    failed_count: usize,
    attempted_count: usize,
}

async fn scan_all_profile_keepalive_sites(ctx: &KeepAliveRunContext) -> Vec<KeepAliveSiteState> {
    let now_secs = Utc::now().timestamp();
    let now_ms = current_epoch_ms();
    let store = KeepAliveStore::open(&ctx.user_browser_dir);
    let existing = store.load().sites;

    // 1. Default profile cookies (merge live CEF if connected + persisted BrowserProfileStore).
    let mut default_cookies: Vec<BrowserCookie> = Vec::new();
    if ctx.default_host.is_connected() {
        if let Ok(wire) = ctx.default_host.list_profile_cookies_async().await {
            default_cookies.extend(wire_cookies_to_browser_cookies(&wire));
        }
    }
    let dir_cl = ctx.user_browser_dir.clone();
    let disk_default = tokio::task::spawn_blocking(move || {
        BrowserProfileStore::new(&dir_cl)
            .load_active_cookies("default", None, now_secs)
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();
    if default_cookies.is_empty() {
        default_cookies = disk_default;
    } else if !disk_default.is_empty() {
        let base = BrowserSessionSyncPayload {
            schema_version: BROWSER_SYNC_SCHEMA_VERSION,
            cookies: disk_default,
            local_storage: Default::default(),
            cleared_before_ms: 0,
            updated_at_ms: now_ms,
        };
        let live = BrowserSessionSyncPayload {
            schema_version: BROWSER_SYNC_SCHEMA_VERSION,
            cookies: default_cookies,
            local_storage: Default::default(),
            cleared_before_ms: 0,
            updated_at_ms: now_ms,
        };
        default_cookies = merge_session_payloads(&base, &live, now_secs).cookies.clone();
    }

    let mut all_sites = analyze_profile_sessions(
        "default",
        &default_cookies,
        &ctx.known_urls,
        &existing,
        &ctx.prefs,
        now_secs,
    );

    // 2. Fingerprint profiles.
    let db_path = ctx.user_browser_dir.join(FINGERPRINT_PROFILES_DB_FILENAME);
    let fp_ids: Vec<String> = if db_path.exists() {
        let dir_for_fp = ctx.user_browser_dir.clone();
        tokio::task::spawn_blocking(move || {
            FingerprintProfileManager::open_default(&dir_for_fp)
                .ok()
                .and_then(|mgr| mgr.list_profiles().ok())
                .map(|list| list.into_iter().map(|r| r.spec.profile_id).collect())
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    for pid in fp_ids {
        let mut fp_cookies: Vec<BrowserCookie> = Vec::new();
        if let Some(ref pool) = ctx.fp_pool {
            if let Some(fp_host) = pool.get_host(&pid) {
                if fp_host.is_connected() {
                    if let Ok(wire) = fp_host.list_profile_cookies_async().await {
                        fp_cookies.extend(wire_cookies_to_browser_cookies(&wire));
                    }
                }
            }
        }
        let dir_for_store = ctx.user_browser_dir.clone();
        let pid_cl = pid.clone();
        let disk_fp = tokio::task::spawn_blocking(move || {
            BrowserProfileStore::new(&dir_for_store)
                .load_active_cookies(&pid_cl, None, now_secs)
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        if fp_cookies.is_empty() {
            fp_cookies = disk_fp;
        } else if !disk_fp.is_empty() {
            let base = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                cookies: disk_fp,
                local_storage: Default::default(),
                cleared_before_ms: 0,
                updated_at_ms: now_ms,
            };
            let live = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                cookies: fp_cookies,
                local_storage: Default::default(),
                cleared_before_ms: 0,
                updated_at_ms: now_ms,
            };
            fp_cookies = merge_session_payloads(&base, &live, now_secs).cookies.clone();
        }
        let analyzed = analyze_profile_sessions(
            &pid,
            &fp_cookies,
            &[],
            &existing,
            &ctx.prefs,
            now_secs,
        );
        all_sites.extend(analyzed);
    }

    all_sites.sort_by(|a, b| {
        let a_def = a.profile_id == "default";
        let b_def = b.profile_id == "default";
        b_def
            .cmp(&a_def)
            .then_with(|| a.profile_id.cmp(&b.profile_id))
            .then_with(|| a.site_domain.cmp(&b.site_domain))
    });

    let snap = KeepAliveStoreSnapshot {
        sites: all_sites.clone(),
        updated_at_ms: now_ms,
    };
    let _ = store.save(&snap);
    all_sites
}

async fn ensure_host_ready_for_keepalive(host: &Arc<CefEngineHost>) -> Result<(), String> {
    if host.is_connected() {
        return Ok(());
    }
    let host_cl = Arc::clone(host);
    let conn_res = tokio::task::spawn_blocking(move || host_cl.ensure_connected())
        .await
        .map_err(|e| format!("keep-alive connect join error: {e}"))?;
    if let Err(fault) = conn_res {
        return Err(format!("Browser engine unavailable ({fault:?})"));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if host.is_connected() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    Err("Browser engine timed out waiting for Ready".to_owned())
}

async fn refresh_single_keepalive_site(
    ctx: &KeepAliveRunContext,
    site: &KeepAliveSiteState,
) -> KeepAliveRefreshOutcome {
    if !is_safe_keepalive_url(&site.keepalive_url) {
        return KeepAliveRefreshOutcome::TransientError {
            reason: "Keep-alive URL failed safety validation".to_owned(),
        };
    }

    let (target_host, open_context, open_fp_spec, fp_profile_id): (
        Arc<CefEngineHost>,
        ContextKind,
        Option<browser_policy::FingerprintProfileSpec>,
        Option<String>,
    ) = if site.profile_id == "default" {
        (Arc::clone(&ctx.default_host), ContextKind::Default, None, None)
    } else {
        let Some(ref pool) = ctx.fp_pool else {
            return KeepAliveRefreshOutcome::TransientError {
                reason: "Fingerprint browser runtime pool not initialized".to_owned(),
            };
        };
        let dir_for_mgr = ctx.user_browser_dir.clone();
        let pid_cl = site.profile_id.clone();
        let loaded = tokio::task::spawn_blocking(move || {
            let mgr = FingerprintProfileManager::open_default(&dir_for_mgr).ok()?;
            let rec = mgr.get_profile(&pid_cl).ok()?;
            let creds = mgr.resolve_proxy_credentials(&pid_cl).ok().flatten();
            Some((rec, creds))
        })
        .await
        .ok()
        .flatten();
        let Some((rec, creds)) = loaded else {
            return KeepAliveRefreshOutcome::TransientError {
                reason: "Fingerprint profile no longer exists".to_owned(),
            };
        };
        // Fail-closed proxy enforcement: proxied profiles MUST route keep-alive traffic strictly
        // through their authenticated local loopback proxy bridge (never leak direct IP).
        let bridge_cfg = if rec.spec.proxy.is_proxied() {
            match ctx
                .proxy_bridges
                .ensure_bridge(
                    &site.profile_id,
                    &rec.spec.proxy,
                    creds.as_deref(),
                )
                .await
            {
                Ok(Some(cfg)) => Some(cfg),
                Ok(None) => {
                    return KeepAliveRefreshOutcome::TransientError {
                        reason: "Fingerprint profile proxy bridge is inactive".to_owned(),
                    };
                }
                Err(err) => {
                    return KeepAliveRefreshOutcome::TransientError {
                        reason: format!("Proxy bridge unavailable: {err}"),
                    };
                }
            }
        } else {
            None
        };
        let fp_host = match pool.get_or_create_host(&site.profile_id, &rec.spec.locale_geo.locale) {
            Ok(h) => h,
            Err(err) => {
                return KeepAliveRefreshOutcome::TransientError {
                    reason: format!("Failed starting profile host: {err}"),
                };
            }
        };
        let context = ContextKind::FingerprintProfile {
            profile_id: site.profile_id.clone(),
            proxy: bridge_cfg,
            accept_language: (!rec.spec.locale_geo.accept_language.trim().is_empty())
                .then(|| rec.spec.locale_geo.accept_language.clone()),
        };
        (
            fp_host,
            context,
            Some(rec.spec),
            Some(site.profile_id.clone()),
        )
    };

    if let Err(reason) = ensure_host_ready_for_keepalive(&target_host).await {
        return KeepAliveRefreshOutcome::TransientError { reason };
    }

    // Ensure any persisted/cloud cookies are hydrated into CEF before visiting.
    let _ = target_host.heal_poisoned_profile_cookies_once_async().await;
    let _ = target_host
        .hydrate_missing_cookies_from_profile_store_once_async()
        .await;

    let cookies_before = target_host
        .list_profile_cookies_async()
        .await
        .map(|w| wire_cookies_to_browser_cookies(&w))
        .unwrap_or_default();

    let tab_id = target_host.open_tab_with_options(
        &site.keepalive_url,
        OpenTabOptions {
            from_address: false,
            agent_driven: true,
            background: true,
            context: open_context,
            isolated: false,
            space_id: None,
            profile_id: fp_profile_id.clone(),
            fingerprint: open_fp_spec,
            allow_extension_pages: false,
            opener_tab_id: None,
        },
    );

    let start = Instant::now();
    let mut final_url = site.keepalive_url.clone();
    let mut final_title = String::new();
    let mut saw_load_error: Option<String> = None;

    while start.elapsed() < KEEPALIVE_PAGE_LOAD_TIMEOUT {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(tab) = target_host.tab(tab_id) {
            if !tab.url.is_empty() && !tab.url.eq_ignore_ascii_case("about:blank") {
                final_url = tab.url.clone();
            }
            if !tab.title.is_empty() {
                final_title = tab.title.clone();
            }
            if let Some(err) = tab.load_error.clone() {
                saw_load_error = Some(err);
                break;
            }
            if !tab.loading && start.elapsed() >= Duration::from_millis(1200) {
                break;
            }
        } else {
            break;
        }
    }

    if saw_load_error.is_none() {
        tokio::time::sleep(KEEPALIVE_POST_LOAD_SETTLE).await;
        if let Some(tab) = target_host.tab(tab_id) {
            if !tab.url.is_empty() && !tab.url.eq_ignore_ascii_case("about:blank") {
                final_url = tab.url.clone();
            }
            if !tab.title.is_empty() {
                final_title = tab.title.clone();
            }
        }
    }

    target_host.close_tab(tab_id);
    if let (Some(pid), Some(pool)) = (fp_profile_id.as_deref(), ctx.fp_pool.as_ref()) {
        pool.schedule_idle_shutdown_if_empty(pid);
    }

    if let Some(err) = saw_load_error {
        return KeepAliveRefreshOutcome::TransientError { reason: err };
    }

    let cookies_after = target_host
        .list_profile_cookies_async()
        .await
        .map(|w| wire_cookies_to_browser_cookies(&w))
        .unwrap_or_default();

    let now_secs = Utc::now().timestamp();
    let now_ms = current_epoch_ms();
    if !cookies_after.is_empty() {
        let dir_for_save = ctx.user_browser_dir.clone();
        let pid_for_save = site.profile_id.clone();
        let after_cl = cookies_after.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let store = BrowserProfileStore::new(&dir_for_save);
            let existing = store
                .load_active_cookies(&pid_for_save, None, now_secs)
                .unwrap_or_default();
            let base = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                cookies: existing,
                local_storage: Default::default(),
                cleared_before_ms: 0,
                updated_at_ms: now_ms,
            };
            let live = BrowserSessionSyncPayload {
                schema_version: BROWSER_SYNC_SCHEMA_VERSION,
                cookies: after_cl,
                local_storage: Default::default(),
                cleared_before_ms: 0,
                updated_at_ms: now_ms,
            };
            let merged = merge_session_payloads(&base, &live, now_secs);
            let _ = store.save_cookies(&pid_for_save, None, &merged.cookies);
        })
        .await;
    }

    classify_keepalive_outcome(
        &site.site_domain,
        &site.keepalive_url,
        &final_url,
        &final_title,
        &cookies_before,
        &cookies_after,
        now_secs,
    )
}

async fn run_keepalive_pass(
    ctx: KeepAliveRunContext,
    target_site: Option<(String, String)>,
    force_manual: bool,
) -> KeepAlivePassOutcome {
    let mut sites = scan_all_profile_keepalive_sites(&ctx).await;
    let now_secs = Utc::now().timestamp();
    let now_ms = current_epoch_ms();

    let due: Vec<KeepAliveSiteState> = if let Some((ref target_pid, ref target_domain)) = target_site {
        sites
            .iter()
            .filter(|s| s.profile_id == *target_pid && s.site_domain == *target_domain)
            .cloned()
            .collect()
    } else if BrowserWorkspace::is_headless_or_offline_env() && !force_manual {
        Vec::new()
    } else {
        let cap = if force_manual {
            MAX_MANUAL_REFRESHES_PER_RUN
        } else {
            MAX_AUTO_REFRESHES_PER_TICK
        };
        select_due_refreshes(&sites, &ctx.prefs, now_secs, cap, force_manual)
    };

    let mut refreshed_count = 0usize;
    let mut needs_reauth_count = 0usize;
    let mut failed_count = 0usize;
    let attempted_count = due.len();

    let mut updates: HashMap<(String, String), KeepAliveRefreshOutcome> = HashMap::new();
    for site in due {
        let outcome = refresh_single_keepalive_site(&ctx, &site).await;
        match &outcome {
            KeepAliveRefreshOutcome::Refreshed { .. } => refreshed_count += 1,
            KeepAliveRefreshOutcome::NeedsReauth { .. } => needs_reauth_count += 1,
            KeepAliveRefreshOutcome::TransientError { .. } => failed_count += 1,
        }
        updates.insert(site.key(), outcome);
    }

    if !updates.is_empty() {
        let interval_ms = i64::from(ctx.prefs.clamped_interval_minutes()) * 60_000;
        for s in &mut sites {
            if let Some(outcome) = updates.get(&s.key()) {
                match outcome {
                    KeepAliveRefreshOutcome::Refreshed { .. } => {
                        s.status = KeepAliveHealth::Healthy;
                        s.last_refreshed_at_ms = now_ms;
                        s.next_refresh_at_ms = now_ms.saturating_add(interval_ms);
                        s.consecutive_failures = 0;
                        s.last_error = None;
                    }
                    KeepAliveRefreshOutcome::NeedsReauth { reason } => {
                        s.status = KeepAliveHealth::NeedsReauth;
                        s.last_refreshed_at_ms = now_ms;
                        s.consecutive_failures = s.consecutive_failures.saturating_add(1);
                        s.last_error = Some(reason.clone());
                    }
                    KeepAliveRefreshOutcome::TransientError { reason } => {
                        s.last_refreshed_at_ms = now_ms;
                        s.consecutive_failures = s.consecutive_failures.saturating_add(1);
                        s.last_error = Some(reason.clone());
                    }
                }
            }
        }
        let store = KeepAliveStore::open(&ctx.user_browser_dir);
        let _ = store.save(&KeepAliveStoreSnapshot {
            sites: sites.clone(),
            updated_at_ms: now_ms,
        });
    }

    KeepAlivePassOutcome {
        sites,
        refreshed_count,
        needs_reauth_count,
        failed_count,
        attempted_count,
    }
}

impl AppShell {
    fn build_keepalive_run_context(&mut self, cx: &mut Context<Self>) -> Option<KeepAliveRunContext> {
        let user_id = self.session_sync.user_id?;
        let user_browser_dir = self
            .ensure_fabushi_harness()
            .bot_browser_dir(Some(user_id));
        let default_host = self.ensure_cef_host();
        let fp_pool = self
            .ensure_fingerprint_runtime(cx)
            .map(|(_, _, pool)| pool);
        let mut known_urls: Vec<String> = Vec::new();
        if let Some(ref bw) = self.browser_workspace {
            for t in &bw.read(cx).session.tabs {
                if t.url.starts_with("https://") {
                    known_urls.push(t.url.clone());
                }
            }
        }
        for visit in default_host.export_history_for_sync(64).visits {
            if visit.url.starts_with("https://") {
                known_urls.push(visit.url);
            }
        }
        Some(KeepAliveRunContext {
            user_browser_dir,
            default_host,
            fp_pool,
            proxy_bridges: Arc::clone(&self.bot_browser.proxy_bridge_manager),
            prefs: self.preferences.browser.session_keepalive.clone(),
            known_urls,
        })
    }

    /// Starts the background session keep-alive auto-refresh loop for the active unlocked account.
    pub(crate) fn spawn_session_keepalive_loop(&mut self, cx: &mut Context<Self>) {
        if !self.is_authenticated {
            return;
        }
        self.bot_browser.keepalive_loop_generation = self
            .bot_browser
            .keepalive_loop_generation
            .wrapping_add(1);
        let loop_gen = self.bot_browser.keepalive_loop_generation;
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let tokio_handle = self.client.runtime().handle().clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let mut first = true;
            loop {
                let wait = if first {
                    first = false;
                    INITIAL_KEEPALIVE_DELAY
                } else {
                    KEEPALIVE_SCHEDULER_TICK
                };
                let (tx, rx) = futures::channel::oneshot::channel::<()>();
                tokio_handle.spawn(async move {
                    tokio::time::sleep(wait).await;
                    let _ = tx.send(());
                });
                if rx.await.is_err() {
                    break;
                }
                let keep_going = weak
                    .update(app, |shell, cx| {
                        if !fence.is_valid(shell)
                            || shell.bot_browser.vault_bootstrap_generation != boot_gen
                            || shell.bot_browser.keepalive_loop_generation != loop_gen
                        {
                            return false;
                        }
                        if !shell.bot_browser.keepalive_in_flight {
                            shell.run_keepalive_pass_async(None, false, false, cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// Runs a lightweight non-network scan to refresh `bot_browser.keepalive_sites` for UI display.
    pub(crate) fn refresh_keepalive_sites_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.build_keepalive_run_context(cx) else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let sites = runtime
                .spawn(async move { scan_all_profile_keepalive_sites(&ctx).await })
                .await
                .unwrap_or_default();
            let _ = weak.update(app, |shell, cx| {
                if shell.bot_browser.vault_bootstrap_generation != boot_gen {
                    return;
                }
                shell.bot_browser.keepalive_sites = sites;
                shell.sync_browser_settings_view(cx);
            });
        })
        .detach();
    }

    /// Triggers an immediate keep-alive refresh pass (either all due/active sites or a single
    /// `(profile_id, site_domain)` target) and syncs freshly renewed cookies to cloud vault.
    pub(crate) fn run_keepalive_pass_async(
        &mut self,
        target_site: Option<(String, String)>,
        force_manual: bool,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if self.bot_browser.keepalive_in_flight {
            return;
        }
        let Some(ctx) = self.build_keepalive_run_context(cx) else {
            return;
        };
        let boot_gen = self.bot_browser.vault_bootstrap_generation;
        self.bot_browser.keepalive_in_flight = true;
        self.sync_browser_settings_view(cx);

        let runtime = self.client.runtime().clone();
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let outcome = runtime
                .spawn(async move { run_keepalive_pass(ctx, target_site, force_manual).await })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if shell.bot_browser.vault_bootstrap_generation != boot_gen {
                    shell.bot_browser.keepalive_in_flight = false;
                    return;
                }
                shell.bot_browser.keepalive_in_flight = false;
                if let Ok(res) = outcome {
                    shell.bot_browser.keepalive_sites = res.sites;
                    if res.refreshed_count > 0 {
                        // Immediately push freshly renewed sessions to cloud vault so other devices
                        // stay signed in too!
                        shell.trigger_browser_sync_now(false, false, cx);
                    }
                    if show_toast {
                        let is_zh = shell.active_lang_id().starts_with("zh");
                        let msg = if res.attempted_count == 0 {
                            if is_zh {
                                "暂无需要保活刷新的已登录网站".to_owned()
                            } else {
                                "No signed-in sites need a keep-alive refresh right now".to_owned()
                            }
                        } else if res.needs_reauth_count > 0 {
                            if is_zh {
                                format!(
                                    "登录态保活完成：已续期 {} 个，{} 个需重新登录（MFA/扫码）",
                                    res.refreshed_count, res.needs_reauth_count
                                )
                            } else {
                                format!(
                                    "Session refresh done: {} renewed, {} need re-login (MFA/QR)",
                                    res.refreshed_count, res.needs_reauth_count
                                )
                            }
                        } else if res.failed_count > 0 && res.refreshed_count == 0 {
                            if is_zh {
                                format!("登录态保活暂时失败（{} 个站点），稍后将自动重试", res.failed_count)
                            } else {
                                format!("Session refresh failed for {} site(s); will retry later", res.failed_count)
                            }
                        } else if is_zh {
                            format!("已成功续期 {} 个网站登录态并同步至云端", res.refreshed_count)
                        } else {
                            format!(
                                "Renewed {} site session(s) and synced to cloud",
                                res.refreshed_count
                            )
                        };
                        shell.show_non_chat_toast(msg, 3400, cx);
                    }
                }
                shell.sync_browser_settings_view(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Toggles pause/resume for one tracked keep-alive site (`(profile_id, site_domain)`).
    pub(crate) fn toggle_keepalive_site_paused(
        &mut self,
        profile_id: &str,
        site_domain: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(user_id) = self.session_sync.user_id else {
            return;
        };
        let domain_low = site_domain.trim().to_ascii_lowercase();
        if let Some(site) = self
            .bot_browser
            .keepalive_sites
            .iter_mut()
            .find(|s| s.profile_id == profile_id && s.site_domain.eq_ignore_ascii_case(&domain_low))
        {
            site.paused = !site.paused;
            site.status = if site.paused {
                KeepAliveHealth::Paused
            } else {
                KeepAliveHealth::Healthy
            };
            let now_paused = site.paused;
            let user_browser_dir = self
                .ensure_fabushi_harness()
                .bot_browser_dir(Some(user_id));
            let store = KeepAliveStore::open(&user_browser_dir);
            let _ = store.save(&KeepAliveStoreSnapshot {
                sites: self.bot_browser.keepalive_sites.clone(),
                updated_at_ms: current_epoch_ms(),
            });
            // Keep `excluded_domains` in sync for default-profile sites so pause preference syncs cross-device.
            if profile_id == "default" {
                self.update_preferences(cx, |p| {
                    p.browser
                        .session_keepalive
                        .excluded_domains
                        .retain(|d| !d.eq_ignore_ascii_case(&domain_low));
                    if now_paused {
                        p.browser
                            .session_keepalive
                            .excluded_domains
                            .push(domain_low.clone());
                    }
                });
                self.schedule_debounced_browser_sync(
                    crate::views::browser::BrowserDataMutationKind::Settings,
                    cx,
                );
            }
            self.sync_browser_settings_view(cx);
        }
    }
}
