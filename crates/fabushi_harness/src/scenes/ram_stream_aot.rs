//! Background AOT HTML pre-prepare and bidirectional `[N-1, N, N+1, N+2]` neighbor pre-warming
//! driven by the server's retained [`tokio::runtime::Handle`] (`SP-F03` & `SP-F04`).
//!
//! Eliminates silent `Handle::try_current()` drops when `set_ram_pinned_apps`, `prewarm_fapp_aot`,
//! `set_feed_sequence`, or `prewarm_bidirectional_window` are called synchronously from non-Tokio
//! OS / GPUI main threads.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::body::Bytes;

use crate::apps::installer::InstalledAppStatus;

use super::fapp_cache::PreparedHtmlCacheKey;
use super::fapp_serve::{
    HtmlCapabilitySource, build_fapp_head_bridge_script, resolve_effective_fapp_playback,
    rewrite_fapp_html_root_paths_cow,
};
use super::fapp_serve_profile::{
    resolve_bundle_perf_profile, resolve_fapp_asset_with_fallback, resolve_html_source_meta,
};
use super::poster_cache::ScenePosterCache;
use super::ram_stream::RamMountedApp;
use super::ram_stream_hydrate::{seed_poster_bytes_into_cache, select_bidirectional_window};
use super::runtime_html::{
    PREPARED_TOKEN_PLACEHOLDER, PreScannedSceneHtml, SceneInteractionMode, build_fapp_html_etag,
    epoch_etag_tag, finalize_prepared_html, is_patchable_session_token,
};
use super::runtime_server::RuntimeServerState;
use super::tour_bridge::SceneHostBridgeConfig;

struct AotInFlightGuard {
    state: Arc<RuntimeServerState>,
    claims: Vec<(PreparedHtmlCacheKey, tokio::sync::watch::Sender<bool>)>,
}

impl AotInFlightGuard {
    fn finish_key(&mut self, key: &PreparedHtmlCacheKey) {
        self.state.aot_in_flight.lock().remove(key);
        if let Some(pos) = self.claims.iter().position(|(k, _)| k == key) {
            let (_, tx) = self.claims.swap_remove(pos);
            let _ = tx.send(true);
        }
    }
}

impl Drop for AotInFlightGuard {
    fn drop(&mut self) {
        if !self.claims.is_empty() {
            let mut map = self.state.aot_in_flight.lock();
            for (k, tx) in self.claims.drain(..) {
                map.remove(&k);
                let _ = tx.send(true);
            }
        }
        if self.state.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.state.aot_idle_notify.notify_waiters();
        }
    }
}

fn run_aot_batch_blocking(
    state: &Arc<RuntimeServerState>,
    guard: &mut AotInFlightGuard,
    source: HtmlCapabilitySource,
    app_id: String,
    slug: String,
    raw_bytes: Bytes,
    keys: Vec<PreparedHtmlCacheKey>,
) {
    let mut missing = Vec::with_capacity(keys.len());
    for key in keys {
        let allow_disk = key.slot != "ram-partial";
        if state.response_cache.get_html(&key).is_some()
            || (allow_disk
                && state
                    .response_cache
                    .get_html_disk_sync(&key, &state.token)
                    .is_some())
        {
            guard.finish_key(&key);
            continue;
        }
        missing.push(key);
    }
    if missing.is_empty() {
        return;
    }

    let epoch = state.response_cache.cache_epoch();
    let epoch_tag = epoch_etag_tag(&epoch);
    let allow_disk_batch = missing.iter().all(|k| k.slot != "ram-partial");
    let want_disk = allow_disk_batch && state.response_cache.has_disk_cache();
    let raw_html = String::from_utf8_lossy(&raw_bytes);
    let (capability, is_playable_game, tour_hint, csp) = resolve_html_source_meta(&source, &raw_html);
    let profile = resolve_bundle_perf_profile(&source, &raw_html, &state.response_cache);
    let use_placeholder = want_disk
        && is_patchable_session_token(&state.token)
        && !raw_html.contains(PREPARED_TOKEN_PLACEHOLDER);
    let active_tok = if use_placeholder {
        PREPARED_TOKEN_PLACEHOLDER
    } else {
        state.token.as_str()
    };

    let app_prefix = format!("/s/{active_tok}/fapp/{app_id}");
    let rpc_url = format!("/s/{active_tok}/fapp-rpc/{app_id}");
    let vendor_url = format!("/s/{active_tok}/vendor/three@0.180.0/three.module.js");
    let events_url = format!("/s/{active_tok}/events");

    let rewritten = rewrite_fapp_html_root_paths_cow(&raw_html, &app_prefix);
    let head_bridge = build_fapp_head_bridge_script(&app_prefix, &rpc_url);
    let scanned = PreScannedSceneHtml::scan_with_profile(rewritten.as_ref(), &vendor_url, true, profile);

    let mut disk_writes = Vec::with_capacity(missing.len());
    for key in missing {
        #[cfg(test)]
        super::fapp_serve::record_test_html_prepare(&app_id);

        let prepared = scanned.render_variant(
            Some(&head_bridge),
            &SceneHostBridgeConfig {
                scene_slug: &slug,
                events_url: &events_url,
                autoplay_tour: key.autoplay_tour,
                interaction_mode: key.interaction,
                tour_hint: tour_hint.clone(),
                is_playable_game,
                initial_muted: key.muted,
                preload: key.preload,
                dpr_mode: key.dpr,
                capability,
            },
        );
        let etag_prefix = if key.slot == "ram-partial" {
            "fapp-html-partial"
        } else {
            "fapp-html"
        };
        let etag = build_fapp_html_etag(
            etag_prefix,
            &key.sha256,
            &epoch_tag,
            key.interaction,
            key.autoplay_tour,
            key.muted,
            key.preload,
            key.dpr,
        );
        let out = finalize_prepared_html(prepared, &state.token, use_placeholder, etag, csp.clone());
        let etag_copy = out.cached.etag.clone();
        // Publish to L1 RAM and wake any waiting HTTP GET BEFORE performing L2 disk fsync!
        state.response_cache.insert_html(key.clone(), out.cached);
        guard.finish_key(&key);
        if key.slot != "ram-partial"
            && let Some(tpl) = out.disk_template
        {
            disk_writes.push((key, etag_copy, tpl));
        }
    }
    for (key, etag, tpl) in disk_writes {
        state.response_cache.put_html_disk_sync(
            &key,
            &epoch,
            &etag,
            &tpl.csp,
            &tpl.template_bytes,
            &tpl.token_offsets,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn schedule_aot_batch(
    state: Arc<RuntimeServerState>,
    source: HtmlCapabilitySource,
    slot: &'static str,
    app_id: String,
    slug: String,
    sha256: String,
    raw_bytes: Bytes,
    interaction: SceneInteractionMode,
    autoplay_tour: bool,
) {
    if !state.is_aot_preprepare_enabled() {
        return;
    }
    let handle = state.tokio_handle.clone();
    let dpr = state.active_dpr_mode();
    let active_muted = state.active_muted();
    let candidates = [
        PreparedHtmlCacheKey {
            app_or_slug: app_id.clone(),
            slot,
            sha256: sha256.clone(),
            interaction,
            autoplay_tour,
            muted: true,
            preload: true,
            dpr,
        },
        PreparedHtmlCacheKey {
            app_or_slug: app_id.clone(),
            slot,
            sha256,
            interaction,
            autoplay_tour,
            muted: active_muted,
            preload: false,
            dpr,
        },
    ];
    let mut claimed_keys = Vec::with_capacity(2);
    let mut claims = Vec::with_capacity(2);
    {
        let mut inflight = state.aot_in_flight.lock();
        for key in candidates {
            if state.response_cache.get_html(&key).is_none() && !inflight.contains_key(&key) {
                let (tx, rx) = tokio::sync::watch::channel(false);
                inflight.insert(key.clone(), rx);
                claimed_keys.push(key.clone());
                claims.push((key, tx));
            }
        }
    }
    if claimed_keys.is_empty() {
        return;
    }
    state.aot_active_count.fetch_add(1, Ordering::AcqRel);
    let mut guard = AotInFlightGuard {
        state: Arc::clone(&state),
        claims,
    };
    handle.spawn(async move {
        tokio::task::yield_now().await;
        let Ok(_permit) = state.aot_semaphore.acquire().await else {
            drop(guard);
            return;
        };
        let state_bg = Arc::clone(&state);
        let _ = tokio::task::spawn_blocking(move || {
            run_aot_batch_blocking(
                &state_bg,
                &mut guard,
                source,
                app_id,
                slug,
                raw_bytes,
                claimed_keys,
            );
            drop(guard);
        })
        .await;
    });
}

/// Schedules a low-priority background AOT pre-prepare for a RAM-mounted `.fapp` (`preload=1` & `0`).
pub(super) fn schedule_ram_app_aot_preprepare(
    state: Arc<RuntimeServerState>,
    ram_app: Arc<RamMountedApp>,
) {
    state.ram_store.seed_poster_from_ram_app(&ram_app, None);
    let Some(asset) = ram_app.entry_asset() else {
        return;
    };
    let slot = if !ram_app.is_archive_complete()
        && asset.bytes.len() < super::scene_profiler::MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES
    {
        "ram-partial"
    } else {
        "ram"
    };
    let (interaction, autoplay_tour) = ram_app.resolve_playback(None, None);
    let (app_id, slug) = (ram_app.app_id.clone(), ram_app.slug.clone());
    schedule_aot_batch(
        state,
        HtmlCapabilitySource::Ram(ram_app),
        slot,
        app_id,
        slug,
        asset.sha256,
        asset.bytes,
        interaction,
        autoplay_tour,
    );
}

/// Resolves `[N-1, N, N+1, N+2]` around `active_app_id` (from `ram_store.feed_sequence()` or
/// installed `.fapp` catalog) and schedules background AOT pre-hydration + cover poster seeding.
pub(super) fn resolve_and_prewarm_bidirectional_window(
    state: &Arc<RuntimeServerState>,
    active_app_id: &str,
    swipe_dir: i8,
    include_active_aot: bool,
) -> Vec<String> {
    let mut window = state
        .ram_store
        .bidirectional_neighbor_app_ids(active_app_id, swipe_dir);
    let from_feed_seq = !window.is_empty();
    if window.is_empty()
        && let Some(inst) = state.fapp_host.read().as_ref().map(|h| Arc::clone(&h.installer))
    {
        let installed_ids: Vec<String> = inst
            .list_installed()
            .into_iter()
            .filter(|r| r.status == InstalledAppStatus::Active)
            .map(|r| r.app_id)
            .collect();
        if let Some(idx) = installed_ids
            .iter()
            .position(|id| id.eq_ignore_ascii_case(active_app_id.trim()))
        {
            window = select_bidirectional_window(&installed_ids, idx, swipe_dir);
        }
    }
    if window.is_empty() {
        let trimmed = active_app_id.trim();
        if !trimmed.is_empty() {
            window.push(trimmed.to_string());
        }
    }
    if from_feed_seq {
        let refs: Vec<&str> = window.iter().map(String::as_str).collect();
        state.ram_store.set_pinned_apps(&refs);
    }
    for id in &window {
        if include_active_aot || !id.eq_ignore_ascii_case(active_app_id.trim()) {
            schedule_fapp_aot_preprepare(Arc::clone(state), id);
        }
    }
    window
}

/// Schedules a low-priority background AOT pre-prepare + `ScenePosterCache` cover pre-seed for a
/// RAM-mounted, installed, or disk/archive-hydratable `.fapp`. Safe to invoke synchronously from
/// non-Tokio OS / GPUI threads because it spawns on `state.tokio_handle`.
pub(super) fn schedule_fapp_aot_preprepare(state: Arc<RuntimeServerState>, app_id: &str) {
    if !state.is_aot_preprepare_enabled() {
        return;
    }
    if let Some(ram_app) = state.ram_store.get(app_id) {
        schedule_ram_app_aot_preprepare(state, ram_app);
        return;
    }
    let handle = state.tokio_handle.clone();
    let installer = state
        .fapp_host
        .read()
        .as_ref()
        .map(|h| Arc::clone(&h.installer));
    if let Some(inst) = installer
        && let Some(rec) = inst.get_installed_arc(app_id)
    {
        let web_index = rec
            .manifest
            .entry
            .web_index
            .as_deref()
            .unwrap_or("ui/web/index.html")
            .to_string();
        let cover_rel = rec
            .manifest
            .interactive
            .as_ref()
            .and_then(|i| i.cover_asset.as_deref())
            .or(rec.manifest.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let poster_cache = state.ram_store.poster_cache();
        let rec_bg = Arc::clone(&rec);
        let inst_bg = Arc::clone(&inst);
        let state_track = Arc::clone(&state);
        state.aot_active_count.fetch_add(1, Ordering::AcqRel);
        handle.spawn(async move {
            struct ActiveGuard(Arc<RuntimeServerState>);
            impl Drop for ActiveGuard {
                fn drop(&mut self) {
                    if self.0.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
                        self.0.aot_idle_notify.notify_waiters();
                    }
                }
            }
            let _active = ActiveGuard(state_track);
            let Ok(Ok(asset)) = tokio::task::spawn_blocking(move || {
                if let (Some(pc), Some(rel)) = (poster_cache, cover_rel) {
                    let is_game = rec_bg.manifest.category.eq_ignore_ascii_case("game")
                        || rec_bg
                            .manifest
                            .interactive
                            .as_ref()
                            .is_some_and(|i| i.asset_kind.is_game());
                    let fapp_key =
                        ScenePosterCache::fapp_poster_key(&rec_bg.app_id, &rec_bg.manifest.version);
                    if !pc.has_ram(&fapp_key)
                        && let Ok(cover_asset) =
                            resolve_fapp_asset_with_fallback(&inst_bg, &rec_bg, &rel)
                    {
                        seed_poster_bytes_into_cache(
                            &pc,
                            &rec_bg.app_id,
                            &rec_bg.manifest.version,
                            is_game,
                            &cover_asset.to_shared_bytes(),
                        );
                    }
                }
                inst_bg.resolve_verified_asset_arc(&rec_bg.app_id, &web_index)
            })
            .await
            else {
                return;
            };
            let (interaction, autoplay_tour) =
                resolve_effective_fapp_playback(&rec.manifest, None, None);
            schedule_aot_batch(
                state,
                HtmlCapabilitySource::Installed {
                    rec: Arc::clone(&rec),
                    installer: inst,
                },
                rec.active_slot.dir_name(),
                rec.app_id.clone(),
                rec.manifest.slug.clone(),
                asset.sha256.clone(),
                asset.to_shared_bytes(),
                interaction,
                autoplay_tour,
            );
        });
        return;
    }

    if state.ram_store.disk_cache().is_some() || state.ram_store.has_any_archive_fetcher() {
        let aid = app_id.trim().to_string();
        if aid.is_empty() {
            return;
        }
        state.aot_active_count.fetch_add(1, Ordering::AcqRel);
        handle.spawn(async move {
            struct HydrateActiveGuard(Arc<RuntimeServerState>);
            impl Drop for HydrateActiveGuard {
                fn drop(&mut self) {
                    if self.0.aot_active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
                        self.0.aot_idle_notify.notify_waiters();
                    }
                }
            }
            let _guard = HydrateActiveGuard(Arc::clone(&state));
            let _ = state.ram_store.try_background_hydrate_by_id(&aid).await;
        });
    }
}
