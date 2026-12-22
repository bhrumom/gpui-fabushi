//! AppShell lifecycle, server synchronization, and Moments bridge handlers for the unified
//! Douyin-style Immersive Browse Stage & Code Scenes (`ScenesWorkspace`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use fabushi_harness::apps::{InstalledAppStatus, build_interactive_fapp_package, is_valid_app_id};
use fabushi_harness::federation::{FederatedFeedQuery, FederatedItemKind, format_minor_price};
use fabushi_harness::scenes::DynamicSceneRegistration;
use gpui::*;
use gpui_telegram_client::net::api_fapp_apps::ConditionalFetch;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneFeedTab, CreateCodeSceneRequest, ScenesListQuery,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, InteractiveAssetKind, InteractivePluginSpec, InteractiveRenderEngine,
};
use tokio::sync::Semaphore;

use crate::components::bots::fapp_host::DesktopFappInstallResult;
use crate::components::bots::fapp_host_sync::DesktopFappSyncCoordinator;
use crate::i18n::tr_str;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::nav_rail::NavDestination;
use crate::views::scenes::state::MAX_CONCURRENT_CLOUD_PREFETCHES;
#[cfg(not(target_os = "macos"))]
use crate::views::scenes::workspace::decode_image_bytes_to_render_image;
use crate::views::scenes::{
    ConnectedFederatedSiteSummary, ImmersiveAuthorInfo, ImmersiveFeedItem, ImmersiveItemPayload,
    ScenesWorkspace, ScenesWorkspaceEvent,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

const MAX_REMOTE_COVER_BYTES: usize = 8 * 1024 * 1024;
const MAX_REMOTE_FWORLD_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_REMOTE_SCENE_BUNDLE_BYTES: usize = 8 * 1024 * 1024;

fn is_safe_scene_id_path_segment(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Concurrency cap for background cloud `.fapp` lookahead prefetches (`N+1`, `N+2`, `N+3`).
/// Active-slide downloads bypass this semaphore so the slide on screen always wins highest priority.
fn cloud_prefetch_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_CLOUD_PREFETCHES)))
}

/// Concurrency cap for background cloud `.fworld` neighbor prefetches (`[N-1, N+1, N+2]`).
/// Active-slide `.fworld` fetches bypass this semaphore for lowest latency.
fn cloud_fworld_prefetch_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(2)))
}

/// Concurrency cap for lightweight remote cover artwork fetches (`N`, `N+1`, `N+2`).
fn cloud_cover_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(4)))
}

/// Shared pooled proxy-aware HTTP client for RAM-cached remote cover thumbnail streaming.
fn cloud_cover_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        fabushi_harness::gateway::build_proxy_aware_http_client(
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(10)),
        )
    })
}

/// Shared pooled proxy-aware HTTP client for `.fworld` v2 manifest & binary archive streaming.
fn cloud_fworld_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        fabushi_harness::gateway::build_proxy_aware_http_client(
            Some(Duration::from_secs(8)),
            Some(Duration::from_secs(45)),
        )
    })
}

/// Shared handle to the bounded (`256 MiB`) persistent Swipe Feed disk cache under
/// `~/.fabushi/cache/scenes` (resolved strictly via `BrandConfigPaths`, all disk I/O offloaded).
fn shared_scene_disk_cache() -> Option<fabushi_harness::scenes::SceneDiskCache> {
    static CACHE: OnceLock<Option<fabushi_harness::scenes::SceneDiskCache>> = OnceLock::new();
    CACHE
        .get_or_init(fabushi_harness::scenes::SceneDiskCache::open_default)
        .clone()
}

/// Strong ETag returned by `GET /api/v1/fabushi/apps/catalog` for conditional `304 Not Modified` sync.
fn catalog_etag_store() -> &'static parking_lot::RwLock<Option<String>> {
    static STORE: OnceLock<parking_lot::RwLock<Option<String>>> = OnceLock::new();
    STORE.get_or_init(|| parking_lot::RwLock::new(None))
}

/// Fingerprint of the most recently pushed Swipe Feed snapshot to coalesce redundant startup rebuilds.
fn last_feed_fingerprint_store() -> &'static parking_lot::RwLock<Option<u64>> {
    static STORE: OnceLock<parking_lot::RwLock<Option<u64>>> = OnceLock::new();
    STORE.get_or_init(|| parking_lot::RwLock::new(None))
}

/// Per-app expected archive SHA-256 table populated from the remote marketplace catalog so concurrent
/// hydrations resolve per-app digests without racing on a single shared closure capture (`SP-F06`).
fn catalog_expected_sha_map() -> &'static parking_lot::RwLock<HashMap<String, String>> {
    static MAP: OnceLock<parking_lot::RwLock<HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| parking_lot::RwLock::new(HashMap::new()))
}

fn record_expected_sha_for_app(app_id: &str, sha256: Option<&str>) {
    let key = app_id.trim().to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    if let Some(clean_sha) = sha256
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        catalog_expected_sha_map().write().insert(key, clean_sha);
    }
}

fn lookup_expected_sha_for_app(app_id: &str) -> Option<String> {
    let key = app_id.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    catalog_expected_sha_map().read().get(&key).cloned()
}

/// Bounded in-memory `(ETag, html_bundle)` cache for `GET /api/v1/fabushi/scenes/{id}/bundle`
/// enabling `If-None-Match` -> `304 Not Modified` bundle reuse (`SP-F11`).
fn code_scene_cache_etag() -> &'static parking_lot::RwLock<HashMap<String, (String, String)>> {
    static CACHE: OnceLock<parking_lot::RwLock<HashMap<String, (String, String)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| parking_lot::RwLock::new(HashMap::new()))
}

/// Builds the race-free 3-arg archive fetcher `(app_id, version, expected_sha256)` that resolves
/// per-app digests dynamically via `lookup_expected_sha_for_app(&aid)` rather than capturing a
/// single outer SHA-256 across concurrent hydrations (`SP-F06`).
fn build_remote_fapp_archive_fetcher_with_sha(
    client: Arc<gpui_telegram_client::TelegramClient>,
    disk_cache: Option<fabushi_harness::scenes::SceneDiskCache>,
) -> fabushi_harness::scenes::RemoteFappArchiveFetcherWithSha {
    Arc::new(move |aid, ver, explicit_sha| {
        let cli = Arc::clone(&client);
        let cache_opt = disk_cache.clone();
        Box::pin(async move {
            let resolved_sha = explicit_sha
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .or_else(|| lookup_expected_sha_for_app(&aid));
            let cached_entry = match &cache_opt {
                Some(cache) => cache
                    .get_by_app_version(aid.clone(), ver.clone(), None)
                    .await
                    .ok()
                    .flatten()
                    .filter(|entry| {
                        resolved_sha
                            .as_deref()
                            .is_none_or(|exp| entry.meta.sha256.eq_ignore_ascii_case(exp))
                    }),
                None => None,
            };
            let cached_etag = cached_entry.as_ref().and_then(|e| e.meta.etag.clone());
            match cli
                .download_fapp_package_for_single_rtt(&aid, &ver, cached_etag.as_deref())
                .await
            {
                Ok(ConditionalFetch::Modified(pkg)) => Ok(Some(
                    fabushi_harness::scenes::RamFetchedFappArchive {
                        bytes: pkg.bytes,
                        sha256: (!pkg.sha256.trim().is_empty()).then_some(pkg.sha256),
                        etag: pkg.etag,
                    },
                )),
                Ok(ConditionalFetch::NotModified { etag }) => {
                    if let Some(entry) = cached_entry {
                        Ok(Some(fabushi_harness::scenes::RamFetchedFappArchive {
                            bytes: entry.bytes,
                            sha256: (!entry.meta.sha256.trim().is_empty())
                                .then_some(entry.meta.sha256),
                            etag: etag.or(entry.meta.etag),
                        }))
                    } else {
                        match cli
                            .download_fapp_package_for_single_rtt(&aid, &ver, None)
                            .await
                        {
                            Ok(ConditionalFetch::Modified(pkg)) => Ok(Some(
                                fabushi_harness::scenes::RamFetchedFappArchive {
                                    bytes: pkg.bytes,
                                    sha256: (!pkg.sha256.trim().is_empty()).then_some(pkg.sha256),
                                    etag: pkg.etag,
                                },
                            )),
                            Ok(ConditionalFetch::NotModified { .. }) => Ok(None),
                            Err(err) => Err(err.to_string()),
                        }
                    }
                }
                Err(err) => Err(err.to_string()),
            }
        })
    })
}

/// Builds the 2-arg `RemoteFappArchiveFetcher` delegating to per-app `lookup_expected_sha_for_app`.
fn build_remote_fapp_archive_fetcher(
    client: Arc<gpui_telegram_client::TelegramClient>,
    disk_cache: Option<fabushi_harness::scenes::SceneDiskCache>,
) -> fabushi_harness::scenes::RemoteFappArchiveFetcher {
    let with_sha = build_remote_fapp_archive_fetcher_with_sha(client, disk_cache);
    Arc::new(move |aid, ver| {
        let per_app_sha = lookup_expected_sha_for_app(&aid);
        (with_sha)(aid, ver, per_app_sha)
    })
}

fn fnv1a_update_str(hash: &mut u64, s: &str) {
    for &b in s.as_bytes() {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(1099511628211);
    }
    *hash ^= 0xff;
    *hash = hash.wrapping_mul(1099511628211);
}

fn fnv1a_update_u64(hash: &mut u64, v: u64) {
    for b in v.to_le_bytes() {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(1099511628211);
    }
    *hash ^= 0xfe;
    *hash = hash.wrapping_mul(1099511628211);
}

fn installed_app_has_shell_contributions(rec: &fabushi_harness::apps::InstalledAppRecord) -> bool {
    let c = &rec.manifest.contributions;
    rec.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
        || !c.nav_rail.is_empty()
        || !c.slash_commands.is_empty()
        || !c.message_cards.is_empty()
        || !c.context_inspector.is_empty()
        || c.floating_pip.is_some()
        || !c.ai_tools.is_empty()
        || !c.skills.is_empty()
        || !c.workflows.is_empty()
        || !c.hooks.is_empty()
}

fn convert_harness_interactive_to_proto(
    spec: &fabushi_harness::apps::InteractivePluginSpec,
) -> Option<InteractivePluginSpec> {
    serde_json::to_value(spec)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
}

fn default_plugin_author(name: &str, bot_id: Option<i64>) -> ImmersiveAuthorInfo {
    let display = if name.trim().is_empty() {
        "Fabushi Studio".to_string()
    } else {
        name.trim().to_string()
    };
    let slug = fabushi_harness::scenes::sanitize_scene_slug(&display);
    let actor_id = if let Some(bid) = bot_id.filter(|&id| id > 0) {
        format!("bot:{bid}")
    } else {
        format!("studio:{slug}")
    };
    ImmersiveAuthorInfo {
        actor_id: actor_id.clone(),
        is_bot: bot_id.is_some_and(|id| id > 0),
        bot_id: bot_id.filter(|&id| id > 0),
        display_name: display,
        handle: format!("@{slug}"),
        avatar_seed: actor_id,
        avatar_shape: None,
        avatar_color: "#6366F1".to_string(),
        avatar_url: None,
    }
}

impl AppShell {
    /// Lazily constructs and subscribes the singleton [`ScenesWorkspace`] entity, wiring the
    /// Desktop `.fapp` host so loopback multi-file `.fapp` + `fabushi.host.v1` RPC serving is live.
    pub fn ensure_scenes_workspace(&mut self, cx: &mut Context<Self>) -> Entity<ScenesWorkspace> {
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let is_authed = self.is_authenticated;
        let fapp_host = self.ensure_fapp_host();

        if let Some(existing) = self.scenes_workspace.clone() {
            existing.update(cx, |w, wcx| {
                w.set_authenticated(is_authed);
                w.set_fapp_host(Arc::clone(&fapp_host), wcx);
                if w.palette != pal {
                    w.set_palette(pal, wcx);
                }
                if w.language_id != lang {
                    w.set_language(lang, wcx);
                }
            });
            return existing;
        }

        let cef_host = if cfg!(not(target_os = "macos")) {
            Some(self.ensure_cef_host())
        } else {
            None
        };

        let fapp_for_ws = Arc::clone(&fapp_host);
        let created = cx.new(|wcx| {
            let mut ws = ScenesWorkspace::new(pal, lang, cef_host, wcx);
            ws.set_authenticated(is_authed);
            ws.set_fapp_host(fapp_for_ws, wcx);
            ws
        });

        cx.subscribe(&created, |this, _entity, event: &ScenesWorkspaceEvent, cx| {
            this.handle_scenes_workspace_event(event.clone(), cx);
        })
        .detach();
        self.scenes_workspace = Some(created.clone());
        self.sync_connected_federated_sites_to_scenes(cx);
        self.refresh_remote_fworld_manifest(cx);
        created
    }

    /// Builds the unified UI-plugin-only swipe feed from pure cloud-marketplace delivery:
    /// 1. Persistently cached local `.fapp` plugins in `~/.fabushi/apps/` (including official
    ///    `全球法布施`, Bot-created plugins, and previously downloaded cloud marketplace games/worlds)
    ///    — preserving the exact `featured_rank` from the remote marketplace catalog API so
    ///    installing a marketplace plugin NEVER sinks it to the tail!
    /// 2. Locally installed `HostedUrl` online Web Apps / Games
    /// 3. Remote Cloud Plugin Market catalog (`content_hub.remote_fapp_catalog`)
    pub fn build_unified_swipe_ui_plugins(&mut self, cx: &mut Context<Self>) -> Vec<ImmersiveFeedItem> {
        struct RemoteCatalogMeta {
            rank: u32,
            version: String,
            sha256: String,
            download_url: Option<String>,
            install_count: u64,
            interactive: Option<InteractivePluginSpec>,
        }

        let fapp_host = self.ensure_fapp_host();
        let installed_fapps = if !self.miniapps.fapp_installed_records.is_empty() {
            self.miniapps.fapp_installed_records.clone()
        } else {
            let loaded = fapp_host.list_installed();
            self.miniapps.fapp_installed_records = loaded.clone();
            loaded
        };
        let installed_hosted = fapp_host.list_hosted_installed_records();
        let remote_catalog = self.content_hub.read(cx).remote_fapp_catalog.clone();

        // Index remote cloud marketplace catalog rank & metadata BEFORE Section 1 so installing a
        // remote `.fapp` into `~/.fabushi/apps/` preserves its exact 1-based `featured_rank` and
        // NEVER teleports it from its position to the tail (e.g. 102/108).
        let mut remote_meta_by_id: HashMap<String, RemoteCatalogMeta> =
            HashMap::with_capacity(remote_catalog.len());
        for (idx, cat) in remote_catalog.iter().enumerate() {
            let key = cat.id.trim().to_ascii_lowercase();
            let download_url =
                (!cat.download_url.trim().is_empty()).then(|| cat.download_url.clone());
            remote_meta_by_id.insert(
                key,
                RemoteCatalogMeta {
                    rank: (idx + 1) as u32,
                    version: cat.version.clone(),
                    sha256: cat.sha256.trim().to_ascii_lowercase(),
                    download_url,
                    install_count: cat.install_count,
                    interactive: cat.interactive.clone(),
                },
            );
        }

        let mut installed_ids: HashSet<String> = HashSet::new();
        let mut items: Vec<ImmersiveFeedItem> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 1. Persistently cached local `.fapp` UI plugins in `~/.fabushi/apps/`
        //    (including `com.fabushi.global-dharma` 全球法布施 & downloaded marketplace packages)
        for rec in installed_fapps {
            if rec.status != InstalledAppStatus::Active {
                continue;
            }
            if !rec.manifest.is_swipe_feed_eligible() {
                continue;
            }
            let key = rec.app_id.trim().to_ascii_lowercase();
            installed_ids.insert(key.clone());
            if !seen_ids.insert(key.clone()) {
                continue;
            }
            let remote_meta = remote_meta_by_id.get(&key);
            let featured_rank = remote_meta.map(|rm| rm.rank).or_else(|| {
                (rec.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID).then_some(1)
            });
            // Once downloaded into `~/.fabushi/apps/`, never re-download unless the remote
            // marketplace publishes a different version or package SHA-256!
            let needs_remote_update = remote_meta.is_some_and(|rm| {
                rm.download_url.is_some()
                    && ((!rm.version.is_empty() && rm.version != rec.version)
                        || (!rm.sha256.is_empty()
                            && !rm.sha256.eq_ignore_ascii_case(&rec.package_sha256)))
            });
            let effective_version = if needs_remote_update {
                remote_meta
                    .map(|rm| rm.version.clone())
                    .unwrap_or_else(|| rec.version.clone())
            } else {
                rec.version.clone()
            };
            let download_url = remote_meta.and_then(|rm| rm.download_url.clone());
            let mut interactive = rec
                .manifest
                .interactive
                .as_ref()
                .and_then(convert_harness_interactive_to_proto)
                .or_else(|| remote_meta.and_then(|rm| rm.interactive.clone()));
            if let Some(ref mut spec) = interactive {
                if spec.cover_asset.as_deref().is_none_or(|s| s.trim().is_empty()) {
                    spec.cover_asset = remote_meta
                        .and_then(|rm| rm.interactive.as_ref())
                        .and_then(|i| i.cover_asset.clone());
                }
            }
            let tags = rec
                .manifest
                .listing
                .as_ref()
                .map(|l| l.tags.clone())
                .unwrap_or_default();
            items.push(ImmersiveFeedItem {
                id: rec.app_id.clone(),
                title: rec.name.clone(),
                description: rec.manifest.description.clone(),
                tags,
                author: default_plugin_author(
                    &rec.manifest.author.name,
                    rec.manifest.author.creator_bot_user_id,
                ),
                likes_count: remote_meta.map_or(0, |rm| rm.install_count),
                comments_count: 0,
                bookmarks_count: 0,
                is_liked: false,
                is_bookmarked: false,
                created_at: rec.updated_at_ms.max(rec.installed_at_ms),
                payload: ImmersiveItemPayload::UiPlugin {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    version: effective_version,
                    category: rec.manifest.category.clone(),
                    icon_emoji: rec.manifest.icon_emoji.clone(),
                    distribution_kind: AppDistributionKind::FappBundle,
                    launch_url: None,
                    download_url,
                    local_fapp_path: None,
                    installed: !needs_remote_update,
                    interactive,
                    featured_rank,
                },
            });
        }

        // 2. Locally installed `HostedUrl` online Web Apps / Games
        for rec in installed_hosted {
            if !rec.manifest.is_swipe_feed_eligible() {
                continue;
            }
            let key = rec.app_id.trim().to_ascii_lowercase();
            installed_ids.insert(key.clone());
            if !seen_ids.insert(key.clone()) {
                continue;
            }
            let interactive = rec
                .manifest
                .interactive
                .as_ref()
                .and_then(convert_harness_interactive_to_proto);
            let tags = rec
                .manifest
                .listing
                .as_ref()
                .map(|l| l.tags.clone())
                .unwrap_or_default();
            items.push(ImmersiveFeedItem {
                id: rec.app_id.clone(),
                title: rec.name.clone(),
                description: rec.manifest.description.clone(),
                tags,
                author: default_plugin_author(
                    &rec.manifest.author.name,
                    rec.manifest.author.creator_bot_user_id,
                ),
                likes_count: remote_meta_by_id.get(&key).map_or(0, |rm| rm.install_count),
                comments_count: 0,
                bookmarks_count: 0,
                is_liked: false,
                is_bookmarked: false,
                created_at: rec.updated_at_ms.max(rec.installed_at_ms),
                payload: ImmersiveItemPayload::UiPlugin {
                    app_id: rec.app_id.clone(),
                    slug: rec.slug.clone(),
                    version: rec.version.clone(),
                    category: rec.manifest.category.clone(),
                    icon_emoji: rec.manifest.icon_emoji.clone(),
                    distribution_kind: AppDistributionKind::HostedUrl,
                    launch_url: Some(rec.launch_url.clone()),
                    download_url: None,
                    local_fapp_path: None,
                    installed: true,
                    interactive,
                    featured_rank: remote_meta_by_id.get(&key).map(|rm| rm.rank),
                },
            });
        }

        // 2b. Decentralized Federated External Sites ("Site-as-a-Bot": knowledge, independent
        //     store goods, external MiniApps, and Web/3D Games) from local FabushiFederationService
        let local_harness = self.ensure_fabushi_harness();
        let fed_service = local_harness.federation_service();
        let fed_sites = fed_service.list_sites().unwrap_or_default();
        let site_skills_by_domain: HashMap<String, usize> = fed_sites
            .iter()
            .map(|s| (s.domain.clone(), s.skills.len()))
            .collect();
        if let Ok(fed_items) = fed_service.list_feed_items(&FederatedFeedQuery::default()) {
            for fed in fed_items {
                let key = fed.id.trim().to_ascii_lowercase();
                if !seen_ids.insert(key) {
                    continue;
                }
                let launch_url = fed
                    .media
                    .stage_url
                    .clone()
                    .unwrap_or_else(|| fed.canonical_url.clone());
                let (category, asset_kind) = match fed.kind {
                    FederatedItemKind::Game => ("game".to_string(), InteractiveAssetKind::WebGame),
                    FederatedItemKind::Scene3d => {
                        ("entertainment".to_string(), InteractiveAssetKind::Scene3d)
                    }
                    FederatedItemKind::Product => {
                        ("commerce".to_string(), InteractiveAssetKind::UiPlugin)
                    }
                    FederatedItemKind::MiniApp => {
                        let cat = fed
                            .app
                            .as_ref()
                            .map(|a| a.category.clone())
                            .unwrap_or_else(|| "reference".to_string());
                        (cat, InteractiveAssetKind::UiPlugin)
                    }
                    FederatedItemKind::Knowledge
                    | FederatedItemKind::Media
                    | FederatedItemKind::Moment => {
                        ("reference".to_string(), InteractiveAssetKind::UiPlugin)
                    }
                };
                let mut tags = fed.tags.clone();
                if let Some(ref comm) = fed.commerce {
                    tags.insert(0, format_minor_price(comm.price_cents, &comm.currency));
                }
                if let Some(&sc) = site_skills_by_domain.get(&fed.source_domain)
                    && sc > 0
                {
                    tags.push(format!("Bot Skills: {sc}"));
                }
                let slug = fabushi_harness::scenes::sanitize_scene_slug(&fed.id);
                let author = ImmersiveAuthorInfo {
                    actor_id: fed.bot_id.clone(),
                    is_bot: true,
                    bot_id: None,
                    display_name: fed.bot_name.clone(),
                    handle: fed.bot_handle.clone(),
                    avatar_seed: fed.source_domain.clone(),
                    avatar_shape: None,
                    avatar_color: "#0EA5E9".to_string(),
                    avatar_url: fed.bot_avatar_url.clone(),
                };
                let icon_emoji = fed
                    .app
                    .as_ref()
                    .and_then(|a| a.icon_emoji.clone())
                    .unwrap_or_else(|| fed.kind.default_emoji().to_string());
                items.push(ImmersiveFeedItem {
                    id: fed.id.clone(),
                    title: fed.title.clone(),
                    description: fed.summary.clone(),
                    tags,
                    author,
                    likes_count: 0,
                    comments_count: 0,
                    bookmarks_count: 0,
                    is_liked: false,
                    is_bookmarked: false,
                    created_at: fed.published_at_ms,
                    payload: ImmersiveItemPayload::UiPlugin {
                        app_id: fed.id.clone(),
                        slug,
                        version: "1.0.0".to_string(),
                        category,
                        icon_emoji: Some(icon_emoji),
                        distribution_kind: AppDistributionKind::HostedUrl,
                        launch_url: Some(launch_url),
                        download_url: fed.app.as_ref().and_then(|a| a.fapp_download_url.clone()),
                        local_fapp_path: None,
                        installed: true,
                        interactive: Some(InteractivePluginSpec {
                            has_ui: true,
                            swipe_feed_eligible: true,
                            asset_kind,
                            render_engine: if asset_kind.is_3d() {
                                InteractiveRenderEngine::WebGl2
                            } else {
                                InteractiveRenderEngine::Dom
                            },
                            has_audio: fed.media.audio_url.is_some()
                                || fed.media.video_url.is_some(),
                            cover_asset: fed.media.cover_url.clone(),
                            controls_hint: fed.media.controls_hint.clone(),
                            source_attribution: Some(fed.source_domain.clone()),
                            ..Default::default()
                        }),
                        featured_rank: None,
                    },
                });
            }
        }

        // 3. Remote Cloud Plugin Market catalog UI plugins (streamed on demand & prefetched)
        for (idx, cat) in remote_catalog.into_iter().enumerate() {
            if !cat.is_swipe_feed_eligible() {
                continue;
            }
            let key = cat.id.trim().to_ascii_lowercase();
            if !seen_ids.insert(key.clone()) {
                continue;
            }
            let is_installed = installed_ids.contains(&key);
            let featured_rank = Some((idx + 1) as u32);
            let launch_url = cat
                .hosted_web
                .as_ref()
                .map(|h| h.launch_url.clone())
                .filter(|s| !s.trim().is_empty());
            let download_url =
                (!cat.download_url.trim().is_empty()).then(|| cat.download_url.clone());
            let tags = cat
                .listing
                .as_ref()
                .map(|l| l.tags.clone())
                .unwrap_or_default();
            let author_name = cat
                .manifest
                .as_ref()
                .map(|m| m.author.name.clone())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| cat.publisher_display_name.clone())
                .unwrap_or_else(|| "Fabushi Market".to_string());
            let bot_id = cat
                .manifest
                .as_ref()
                .and_then(|m| m.author.creator_bot_user_id);
            items.push(ImmersiveFeedItem {
                id: cat.id.clone(),
                title: cat.name.clone(),
                description: cat.description.clone(),
                tags,
                author: default_plugin_author(&author_name, bot_id),
                likes_count: cat.install_count,
                comments_count: 0,
                bookmarks_count: 0,
                is_liked: false,
                is_bookmarked: false,
                created_at: 0,
                payload: ImmersiveItemPayload::UiPlugin {
                    app_id: cat.id,
                    slug: cat.slug,
                    version: cat.version,
                    category: cat.category,
                    icon_emoji: cat.icon_emoji,
                    distribution_kind: cat.distribution_kind,
                    launch_url,
                    download_url,
                    local_fapp_path: None,
                    installed: is_installed,
                    interactive: cat.interactive,
                    featured_rank,
                },
            });
        }

        items
    }

    fn compute_swipe_feed_fingerprint(&self, workspace_entity_id: EntityId, cx: &App) -> u64 {
        let mut h: u64 = 14695981039346656037;
        fnv1a_update_u64(&mut h, workspace_entity_id.as_u64());
        fnv1a_update_u64(&mut h, u64::from(self.is_authenticated));
        fnv1a_update_u64(&mut h, self.session_sync.account_generation());
        fnv1a_update_u64(&mut h, self.session_sync.user_id.unwrap_or(0));
        fnv1a_update_u64(&mut h, u64::from(self.community_workspace.is_some()));
        for rec in &self.miniapps.fapp_installed_records {
            fnv1a_update_str(&mut h, &rec.app_id);
            fnv1a_update_str(&mut h, &rec.version);
            fnv1a_update_str(&mut h, &rec.package_sha256);
        }
        fnv1a_update_str(&mut h, "|cat|");
        for cat in &self.content_hub.read(cx).remote_fapp_catalog {
            fnv1a_update_str(&mut h, &cat.id);
            fnv1a_update_str(&mut h, &cat.version);
            fnv1a_update_str(&mut h, &cat.sha256);
        }
        h
    }

    fn push_scenes_feed_snapshot_coalesced(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(sw) = self.scenes_workspace.clone() else {
            return;
        };
        let fp = self.compute_swipe_feed_fingerprint(sw.entity_id(), cx);
        let has_items = !sw.read(cx).state.visible_items_arc().is_empty();
        if !force && has_items && *last_feed_fingerprint_store().read() == Some(fp) {
            return;
        }
        *last_feed_fingerprint_store().write() = Some(fp);
        self.push_moments_items_to_scenes_workspace(cx);
    }

    /// Opens the full-screen "刷一刷" Interactive UI Plugin & 3D World swipe feed directly from
    /// the dedicated left-rail `刷一刷` button.
    pub fn open_scenes_workspace(&mut self, cx: &mut Context<Self>) {
        self.open_scenes_workspace_focused(None, cx);
    }

    /// Opens "刷一刷" and optionally focuses a specific `app_id` / `scene_id` (e.g. from Plugin Market).
    pub fn open_scenes_workspace_focused(
        &mut self,
        focus_item_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.leave_browser_panel_if_active(cx);
        self.leave_community_panel_if_active(cx);
        self.cleanup_settings_panel_if_active(cx);

        self.ensure_flagship_fapp_ready_async(cx);
        let sw = self.ensure_scenes_workspace(cx);
        self.active_panel = ActiveWorkspacePanel::Scenes;
        self.sync_nav_rail_destination_silent(NavDestination::Community, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.apple_sidebar.update(cx, |sb, sbx| {
            sb.set_highlighted_destination(Some(AppleSidebarSection::Scenes));
            sbx.notify();
        });

        self.push_scenes_feed_snapshot_coalesced(false, cx);
        let active_tab = sw.read(cx).state.active_tab;
        let is_authed = self.is_authenticated;
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        sw.update(cx, |w, wcx| {
            w.set_authenticated(is_authed);
            if w.palette != pal {
                w.set_palette(pal, wcx);
            }
            if w.language_id != lang {
                w.set_language(lang, wcx);
            }
            if let Some(ref target) = focus_item_id {
                w.focus_plugin_or_item(target, wcx);
            }
            w.on_panel_shown(wcx);
        });
        self.refresh_scenes_feed_from_server(active_tab, cx);
        self.refresh_remote_fapp_catalog_for_swipe_feed(cx);
        self.refresh_remote_fworld_manifest(cx);
        cx.notify();
    }

    /// Runs bundled flagship `.fapp` verification/installation off the GPUI UI thread so opening
    /// "刷一刷" never stalls the main thread on ZIP extraction, SHA-256 verification, or fsync.
    fn ensure_flagship_fapp_ready_async(&mut self, cx: &mut Context<Self>) {
        let host = self.ensure_fapp_host();
        if host.was_explicitly_uninstalled(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID) {
            return;
        }
        let prev_sig = self
            .miniapps
            .fapp_installed_records
            .iter()
            .find(|r| r.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
            .map(|r| (r.version.clone(), r.package_sha256.clone(), r.updated_at_ms));
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    tokio::task::spawn_blocking(move || host.ensure_flagship_installed())
                        .await
                        .unwrap_or_else(|e| Err(format!("flagship install join error: {e}")))
                })
                .await;
            if let Ok(Ok(rec)) = res {
                let next_sig = Some((rec.version, rec.package_sha256, rec.updated_at_ms));
                if next_sig != prev_sig {
                    let _ = weak.update(app, |shell, cx| {
                        shell.sync_fapp_contributions(cx);
                        if shell.scenes_workspace.is_some() {
                            shell.push_scenes_feed_snapshot_coalesced(false, cx);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// Refreshes the remote Plugin Market catalog with conditional `If-None-Match` (`304 Not Modified`)
    /// so unchanged catalogs skip JSON reparsing and redundant feed rebuilds (`SP-F11`).
    fn refresh_remote_fapp_catalog_for_swipe_feed(&mut self, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let cached_etag = if !self.content_hub.read(cx).remote_fapp_catalog.is_empty() {
            catalog_etag_store().read().clone()
        } else {
            None
        };
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let query = gpui_telegram_client::net::FappCatalogQuery::default();
            let res = handle
                .spawn(async move {
                    client
                        .list_fapp_catalog_if_modified(&query, None, cached_etag.as_deref())
                        .await
                })
                .await;
            match res {
                Ok(Ok(ConditionalFetch::NotModified { etag })) => {
                    if etag.is_some() {
                        *catalog_etag_store().write() = etag;
                    }
                }
                Ok(Ok(ConditionalFetch::Modified((catalog, etag)))) => {
                    *catalog_etag_store().write() = etag;
                    let mut hints: Vec<(String, String, Option<String>)> =
                        Vec::with_capacity(catalog.items.len());
                    let mut fresh_sha_map: HashMap<String, String> =
                        HashMap::with_capacity(catalog.items.len());
                    for item in &catalog.items {
                        let clean_sha = (!item.sha256.trim().is_empty())
                            .then(|| item.sha256.trim().to_ascii_lowercase());
                        if let Some(ref s) = clean_sha {
                            fresh_sha_map.insert(item.id.trim().to_ascii_lowercase(), s.clone());
                        }
                        hints.push((item.id.clone(), item.version.clone(), clean_sha));
                    }
                    *catalog_expected_sha_map().write() = fresh_sha_map;
                    let _ = weak.update(app, |shell, cx| {
                        if let Some(srv) = shell
                            .scenes_workspace
                            .as_ref()
                            .and_then(|sw| sw.read(cx).runtime_server_arc())
                        {
                            srv.register_remote_fapp_hints(&hints);
                        }
                        shell.content_hub.update(cx, |h, hcx| {
                            h.remote_fapp_catalog = catalog.items;
                            hcx.notify();
                        });
                        if shell.scenes_workspace.is_some() {
                            shell.push_scenes_feed_snapshot_coalesced(false, cx);
                        }
                        cx.notify();
                    });
                }
                _ => {}
            }
        })
        .detach();
    }

    /// Streams a cloud Swipe Feed `.fapp` directly into `LocalSceneRuntimeServer`'s bounded
    /// `64 MiB` zero-disk RAM store with **ZERO client disk writes, ZERO `fsync`, and ZERO
    /// `registry.json` pollution**:
    /// 1. Already installed on disk in `~/.fabushi/apps/` (and matching version+sha256) -> reuse directly.
    /// 2. Already mounted in RAM at matching version -> reuse directly.
    /// 3. Primary path: `client.fetch_fapp_stream_asset(app_id, version, None)` streams Gzip HTML
    ///    directly like video and mounts into RAM with a lazy sub-asset stream fetcher!
    /// 4. Fallback path (older servers returning HTTP 404/405/501): downloads `.fapp` archive and
    ///    verifies/unpacks straight into RAM via `mount_ram_fapp_bytes_with_policy` (~0.8 ms, zero disk!).
    fn ensure_swipe_fapp_plugin_installed(
        &mut self,
        app_id: String,
        version: String,
        _download_url: Option<String>,
        _local_fapp_path: Option<String>,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        let catalog_item = self
            .content_hub
            .read(cx)
            .remote_fapp_catalog
            .iter()
            .find(|c| c.id.eq_ignore_ascii_case(&app_id))
            .cloned();
        let expected_sha256 = catalog_item
            .as_ref()
            .map(|c| c.sha256.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let host = self.ensure_fapp_host();
        if let Some(existing) = host.get_installed(&app_id) {
            let version_matches = version.trim().is_empty() || existing.version == version;
            let sha_matches = expected_sha256
                .as_deref()
                .is_none_or(|sha| existing.package_sha256.eq_ignore_ascii_case(sha));
            if version_matches && sha_matches {
                if let Some(sw) = self.scenes_workspace.clone() {
                    sw.update(cx, |w, wcx| w.on_plugin_installed(&app_id, wcx));
                }
                return;
            }
        }
        if app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID {
            let handle = resolve_browser_tokio_handle(None);
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let res = handle
                    .spawn(async move {
                        tokio::task::spawn_blocking(move || host.install_flagship_package())
                            .await
                            .unwrap_or_else(|e| Err(format!("flagship install join error: {e}")))
                    })
                    .await;
                let _ = weak.update(app, |shell, cx| match res {
                    Ok(Ok(DesktopFappInstallResult::Installed(_))) => {
                        shell.sync_fapp_contributions(cx);
                        if let Some(sw) = shell.scenes_workspace.clone() {
                            sw.update(cx, |w, wcx| w.on_plugin_installed(&app_id, wcx));
                        }
                    }
                    Ok(Ok(DesktopFappInstallResult::PendingPermissionDiff(_))) => {
                        if let Some(sw) = shell.scenes_workspace.clone() {
                            sw.update(cx, |w, wcx| {
                                w.on_plugin_install_failed(
                                    &app_id,
                                    "需要确认插件权限变更".to_string(),
                                    prefetch_only,
                                    wcx,
                                )
                            });
                        }
                    }
                    Ok(Err(err)) => {
                        if let Some(sw) = shell.scenes_workspace.clone() {
                            sw.update(cx, |w, wcx| {
                                w.on_plugin_install_failed(&app_id, err, prefetch_only, wcx)
                            });
                        }
                    }
                    Err(join_err) => {
                        if let Some(sw) = shell.scenes_workspace.clone() {
                            sw.update(cx, |w, wcx| {
                                w.on_plugin_install_failed(
                                    &app_id,
                                    format!("flagship install task failed: {join_err}"),
                                    prefetch_only,
                                    wcx,
                                )
                            });
                        }
                    }
                });
            })
            .detach();
            return;
        }

        let runtime_server = self
            .scenes_workspace
            .as_ref()
            .and_then(|sw| sw.read(cx).runtime_server_arc());
        if let Some(ref srv) = runtime_server {
            let mounted_ver = srv.ram_mounted_app_version(&app_id);
            let ram_hit = self.scenes_workspace.as_ref().is_some_and(|sw| {
                sw.read(cx).state.ram_mounted_matches_version_and_sha256(
                    &app_id,
                    mounted_ver.as_deref(),
                    &version,
                    expected_sha256.as_deref(),
                )
            });
            if ram_hit {
                if let Some(sw) = self.scenes_workspace.clone() {
                    let mounted_sha = sw.read(cx).ram_mounted_plugin_sha256(&app_id);
                    sw.update(cx, |w, wcx| {
                        w.on_plugin_ram_mounted_with_sha(&app_id, mounted_sha, wcx)
                    });
                }
                return;
            }
        }

        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        let lang = self.active_lang_id().to_string();
        let verification_policy = host.verification_policy();
        let is_installed_upgrade = host.get_installed(&app_id).is_some();
        let catalog_slug = catalog_item
            .as_ref()
            .map(|c| c.slug.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| app_id.clone());
        let catalog_category = catalog_item.as_ref().map(|c| c.category.clone());
        let archive_size_bytes = catalog_item.as_ref().and_then(|c| {
            c.versions
                .iter()
                .find(|v| version.trim().is_empty() || v.version == version)
                .or_else(|| c.versions.first())
                .map(|v| v.size_bytes)
                .filter(|&sz| sz > 0)
        });
        let catalog_manifest: Option<fabushi_harness::apps::FabushiAppManifestV1> = catalog_item
            .as_ref()
            .and_then(|c| c.manifest.as_ref())
            .and_then(|m| serde_json::to_value(m).ok())
            .and_then(|v| serde_json::from_value(v).ok());
        let catalog_interactive: Option<fabushi_harness::apps::InteractivePluginSpec> = catalog_item
            .as_ref()
            .and_then(|c| c.interactive.as_ref())
            .and_then(|i| serde_json::to_value(i).ok())
            .and_then(|v| serde_json::from_value(v).ok());

        if !prefetch_only {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    let msg = tr_str(
                        &lang,
                        "正在零解包云端直连流式加载...",
                        "Streaming live interactive plugin directly from cloud...",
                    );
                    w.set_plugin_download_progress(&app_id, msg.to_string(), wcx);
                });
            }
        }

        enum SwipeHydrateOutcome {
            RamMounted { package_sha256: String },
            DiskInstalled { has_shell_contribs: bool },
        }

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid_bg = app_id.clone();
            let ver_bg = version.clone();
            let install_res: Result<Result<SwipeHydrateOutcome, String>, tokio::task::JoinError> =
                handle
                    .spawn(async move {
                        if host.is_offline_mode() {
                            return Err("Desktop host is in offline mode".to_string());
                        }
                        // Active-slide streams bypass the background prefetch semaphore so the
                        // currently visible slide ALWAYS gets immediate top-priority bandwidth.
                        let _prefetch_permit = if prefetch_only {
                            Some(
                                Arc::clone(cloud_prefetch_semaphore())
                                    .acquire_owned()
                                    .await
                                    .map_err(|e| format!("prefetch semaphore closed: {e}"))?,
                            )
                        } else {
                            None
                        };

                        // Ephemeral RAM + bounded persistent disk cache (`~/.fabushi/cache/scenes`)
                        // hydration path for Swipe Feed cloud items (NOT already installed in
                        // `~/.fabushi/apps/`):
                        // 1. Existing RAM mount (`0 ms`, verified version + SHA-256)
                        // 2. Persistent `~/.fabushi/cache/scenes` disk cache (`< 2 ms`, zero RTT)
                        // 3. Single-RTT `.fapp` ZIP fetch (`download_fapp_package_for_single_rtt`
                        //    with `If-None-Match` / `304` revalidation + `spawn_blocking` unpack)
                        //    so multi-file apps (`lanternfall` 200 files, `whopper` 42, `first-light`
                        //    40) mount every asset in 1 RTT instead of ~195 sequential RTTs
                        // 4. Graceful single-entry `/stream` fallback (+ singleflight bulk archive
                        //    upgrade on first sub-asset miss)
                        if !is_installed_upgrade
                            && let Some(srv) = runtime_server
                        {
                            let disk_cache = shared_scene_disk_cache();
                            record_expected_sha_for_app(&aid_bg, expected_sha256.as_deref());
                            srv.register_remote_fapp_hint(
                                &aid_bg,
                                &ver_bg,
                                expected_sha256.as_deref(),
                            );

                            let archive_fetcher_with_sha =
                                build_remote_fapp_archive_fetcher_with_sha(
                                    Arc::clone(&client),
                                    disk_cache.clone(),
                                );
                            let archive_fetcher = build_remote_fapp_archive_fetcher(
                                Arc::clone(&client),
                                disk_cache.clone(),
                            );

                            let stream_client = Arc::clone(&client);
                            let stream_fetcher: fabushi_harness::scenes::RemoteStreamAssetFetcher =
                                Arc::new(move |aid, ver, rel| {
                                    let cli = Arc::clone(&stream_client);
                                    Box::pin(async move {
                                        let rel_trimmed = rel.trim();
                                        let rel_opt =
                                            (!rel_trimmed.is_empty()).then_some(rel_trimmed);
                                        match cli
                                            .fetch_fapp_stream_asset(&aid, &ver, rel_opt)
                                            .await
                                        {
                                            Ok(Some(a)) => Ok(Some(
                                                fabushi_harness::scenes::RamStreamedAsset {
                                                    bytes: a.bytes,
                                                    content_type: (!a
                                                        .content_type
                                                        .trim()
                                                        .is_empty())
                                                    .then_some(a.content_type),
                                                    sha256: a.sha256,
                                                },
                                            )),
                                            Ok(None) => Ok(None),
                                            Err(err) => Err(err.to_string()),
                                        }
                                    })
                                });

                            srv.set_scene_disk_cache(disk_cache.clone());
                            srv.set_remote_fapp_archive_fetcher_with_sha(Some(
                                archive_fetcher_with_sha,
                            ));
                            srv.set_remote_fapp_archive_fetcher(Some(archive_fetcher));
                            srv.set_ram_verification_policy(verification_policy.clone());

                            let estimated_file_count = if archive_size_bytes.is_some() {
                                None
                            } else {
                                // Every valid `.fapp` bundle packs manifest.json, integrity.sha256,
                                // signature.ed25519, and ui/web/index.html (>= 4 files), so single-RTT
                                // archive hydration should be preferred when size_bytes isn't reported.
                                Some(4)
                            };
                            let hydrate_res = srv
                                .hydrate_remote_fapp(
                                    fabushi_harness::scenes::RemoteFappMountRequest {
                                        app_id: aid_bg.clone(),
                                        version: ver_bg.clone(),
                                        slug: catalog_slug,
                                        package_sha256: expected_sha256.unwrap_or_default(),
                                        file_count: estimated_file_count,
                                        archive_size_bytes,
                                        manifest: catalog_manifest,
                                        interactive: catalog_interactive,
                                        category: catalog_category,
                                        verification_policy: verification_policy.clone(),
                                        archive_fetcher: None,
                                        stream_fetcher: Some(stream_fetcher),
                                        disk_cache,
                                    },
                                )
                                .await;
                            match hydrate_res {
                                Ok(summary) => {
                                    return Ok(SwipeHydrateOutcome::RamMounted {
                                        package_sha256: summary.package_sha256,
                                    });
                                }
                                Err(_) => {
                                    // Final fallback for oversized (> 16 MiB) legacy packages when
                                    // `/stream` is unavailable: conditional full download + async unpack.
                                    let downloaded = match client
                                        .download_fapp_package_if_modified(&aid_bg, &ver_bg, None)
                                        .await
                                        .map_err(|e| {
                                            format!(
                                                "download_fapp_package_if_modified({aid_bg}@{ver_bg}) failed: {e}"
                                            )
                                        })? {
                                        ConditionalFetch::Modified(pkg) => pkg,
                                        ConditionalFetch::NotModified { .. } => {
                                            return Err(format!(
                                                "unexpected 304 Not Modified without validator for {aid_bg}@{ver_bg}"
                                            ));
                                        }
                                    };
                                    let summary = srv
                                        .mount_ram_fapp_bytes_async(
                                            Some(aid_bg.clone()),
                                            downloaded.bytes,
                                            verification_policy,
                                        )
                                        .await?;
                                    return Ok(SwipeHydrateOutcome::RamMounted {
                                        package_sha256: summary.package_sha256,
                                    });
                                }
                            }
                        }

                        // 3. Upgrade path for a plugin the user ALREADY installed persistently in `~/.fabushi/apps/`:
                        let downloaded = client
                            .download_fapp_package(&aid_bg, &ver_bg)
                            .await
                            .map_err(|e| {
                                format!("download_fapp_package({aid_bg}@{ver_bg}) failed: {e}")
                            })?;
                        let coordinator = DesktopFappSyncCoordinator::new(host);
                        tokio::task::spawn_blocking(move || {
                            match coordinator.install_downloaded_package_verified_with_version(
                                &aid_bg,
                                Some(&ver_bg),
                                &downloaded.bytes,
                                Some(downloaded.sha256.as_str()),
                                false,
                            ) {
                                Ok(DesktopFappInstallResult::Installed(outcome)) => {
                                    Ok(SwipeHydrateOutcome::DiskInstalled {
                                        has_shell_contribs: installed_app_has_shell_contributions(
                                            &outcome.record,
                                        ),
                                    })
                                }
                                Ok(DesktopFappInstallResult::PendingPermissionDiff(_)) => {
                                    Err("插件升级需要手动确认权限变更".to_string())
                                }
                                Err(err) => Err(err.to_string()),
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("cloud install join error: {e}")))
                    })
                    .await;

            let _ = weak.update(app, |shell, cx| match install_res {
                Ok(Ok(SwipeHydrateOutcome::RamMounted { package_sha256 })) => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_plugin_ram_mounted_with_sha(&app_id, Some(package_sha256), wcx)
                        });
                    }
                }
                Ok(Ok(SwipeHydrateOutcome::DiskInstalled { has_shell_contribs })) => {
                    if has_shell_contribs {
                        shell.sync_fapp_contributions(cx);
                    } else if let Some(host) = shell.miniapps.fapp_host.as_ref() {
                        shell.miniapps.fapp_installed_records = host.list_installed();
                    }
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.on_plugin_installed(&app_id, wcx));
                    }
                }
                Ok(Err(err)) => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_plugin_install_failed(&app_id, err, prefetch_only, wcx)
                        });
                    }
                }
                Err(join_err) => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_plugin_install_failed(
                                &app_id,
                                format!("stream mount task failed: {join_err}"),
                                prefetch_only,
                                wcx,
                            )
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Asynchronously fetches a lightweight RAM-cached cover thumbnail (~15 KB) from
    /// `GET /api/v1/fabushi/apps/packages/{app_id}/cover`, decodes it off the UI thread, and
    /// populates `ScenesWorkspace`'s in-memory cover cache for instant `N / N+1 / N+2` display.
    fn fetch_plugin_cover_from_server(
        &mut self,
        item_id: String,
        app_id: String,
        cx: &mut Context<Self>,
    ) {
        let clean_id = app_id.trim().to_string();
        if !is_valid_app_id(&clean_id) {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.on_plugin_cover_loaded(&item_id, None, None, true, wcx)
                });
            }
            return;
        }
        let base_url = self
            .client
            .http_client
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        if base_url.is_empty() {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.on_plugin_cover_loaded(&item_id, None, None, false, wcx)
                });
            }
            return;
        }
        let url = format!("{base_url}/api/v1/fabushi/apps/packages/{clean_id}/cover");
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let fetch_res: Result<
                (Option<Arc<RenderImage>>, Option<Arc<Vec<u8>>>, bool),
                tokio::task::JoinError,
            > = handle
                .spawn(async move {
                    let Ok(_permit) = Arc::clone(cloud_cover_semaphore()).acquire_owned().await else {
                        return (None, None, false);
                    };
                    let mut req = cloud_cover_http_client().get(&url);
                    if let Some(ref tok) = token {
                        req = req.bearer_auth(tok);
                    }
                    let Ok(mut resp) = req.send().await else {
                        return (None, None, false);
                    };
                    let status = resp.status();
                    if status == reqwest::StatusCode::NOT_FOUND
                        || status == reqwest::StatusCode::GONE
                    {
                        return (None, None, true);
                    }
                    if !status.is_success() {
                        return (None, None, false);
                    }
                    if resp
                        .content_length()
                        .is_some_and(|n| n > MAX_REMOTE_COVER_BYTES as u64)
                    {
                        return (None, None, true);
                    }
                    let mut bytes = Vec::with_capacity(
                        resp.content_length()
                            .and_then(|n| usize::try_from(n).ok())
                            .map(|n| n.min(MAX_REMOTE_COVER_BYTES).min(256 * 1024))
                            .unwrap_or(16 * 1024),
                    );
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_COVER_BYTES {
                            return (None, None, true);
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    if bytes.is_empty() {
                        return (None, None, true);
                    }
                    let raw_arc = Arc::new(bytes);
                    #[cfg(not(target_os = "macos"))]
                    let decoded = {
                        let raw_for_decode = Arc::clone(&raw_arc);
                        tokio::task::spawn_blocking(move || {
                            decode_image_bytes_to_render_image(&raw_for_decode)
                        })
                        .await
                        .ok()
                        .flatten()
                    };
                    #[cfg(target_os = "macos")]
                    let decoded: Option<Arc<RenderImage>> = None;
                    let raw_opt = if cfg!(target_os = "macos") || decoded.is_some() {
                        Some(raw_arc)
                    } else {
                        None
                    };
                    (decoded, raw_opt, true)
                })
                .await;

            let (decoded, raw_bytes, cache_result) = fetch_res.unwrap_or((None, None, false));
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    sw.update(cx, |w, wcx| {
                        w.on_plugin_cover_loaded(&item_id, decoded, raw_bytes, cache_result, wcx);
                    });
                }
            });
        })
        .detach();
    }

    /// Packages a creator's HTML/3D/Game/2D asset into a standard `.fapp` via Layer-1
    /// `build_interactive_fapp_package`, installs it locally (surfacing immediately in both Plugin
    /// Market & "刷一刷"), and optionally uploads it to the server Plugin Market.
    fn publish_interactive_plugin_from_scenes(
        &mut self,
        input: fabushi_harness::apps::InteractivePackageInput,
        also_publish_to_market: bool,
        cx: &mut Context<Self>,
    ) {
        let built = match build_interactive_fapp_package(&input) {
            Ok(b) => b,
            Err(err) => {
                if let Some(sw) = self.scenes_workspace.clone() {
                    sw.update(cx, |w, wcx| w.on_publish_failed(err, wcx));
                }
                return;
            }
        };
        let host = self.ensure_fapp_host();
        if let Err(err) = host.install_local_dev_preview_package(&built.fapp_bytes, false) {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| w.on_publish_failed(err.to_string(), wcx));
            }
            return;
        }
        let app_id = built.manifest.id.clone();
        let app_name = built.manifest.name.clone();
        self.sync_fapp_contributions(cx);
        self.push_moments_items_to_scenes_workspace(cx);
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| w.on_interactive_plugin_published(&app_id, wcx));
        }

        let lang = self.active_lang_id().to_string();
        if also_publish_to_market && self.is_authenticated {
            let client = Arc::clone(&self.client);
            let bytes = built.fapp_bytes;
            let handle = resolve_browser_tokio_handle(None);
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                let upload = handle
                    .spawn(async move { client.publish_fapp_package(&bytes).await })
                    .await;
                let _ = weak.update(app, |shell, cx| {
                    let msg = match upload {
                        Ok(Ok(_)) => {
                            shell.refresh_remote_fapp_catalog_for_swipe_feed(cx);
                            if shell.active_lang_id().starts_with("zh") {
                                format!("「{app_name}」已打包安装并同步上架插件市场")
                            } else {
                                format!("\"{app_name}\" installed & published to Plugin Market")
                            }
                        }
                        Ok(Err(err)) => {
                            if shell.active_lang_id().starts_with("zh") {
                                format!("「{app_name}」已安装到本机并可在刷一刷体验（云端上架未完成：{err}）")
                            } else {
                                format!("\"{app_name}\" installed locally for Swipe Feed (Market upload failed: {err})")
                            }
                        }
                        Err(err) => format!("Market upload task error: {err}"),
                    };
                    shell.show_toast(msg, 3800, cx);
                });
            })
            .detach();
        } else {
            self.show_toast(
                if lang.starts_with("zh") {
                    format!("「{app_name}」已打包为标准 .fapp 并上线到刷一刷")
                } else {
                    format!("\"{app_name}\" packaged as .fapp and live in Swipe Feed")
                },
                3200,
                cx,
            );
        }
    }

    /// Registers an online `HostedUrl` Web Game locally so it streams live in "刷一刷" and appears
    /// in installed MiniApps.
    fn publish_hosted_web_game_from_scenes(
        &mut self,
        manifest: fabushi_harness::apps::FabushiAppManifestV1,
        _also_publish_to_market: bool,
        cx: &mut Context<Self>,
    ) {
        let host = self.ensure_fapp_host();
        match host.install_hosted_url_app(&manifest) {
            Ok(rec) => {
                let app_id = rec.app_id.clone();
                let app_name = rec.name.clone();
                self.sync_fapp_contributions(cx);
                self.push_moments_items_to_scenes_workspace(cx);
                if let Some(sw) = self.scenes_workspace.clone() {
                    sw.update(cx, |w, wcx| w.on_interactive_plugin_published(&app_id, wcx));
                }
                let lang = self.active_lang_id().to_string();
                self.show_toast(
                    if lang.starts_with("zh") {
                        format!("在线 Web 游戏「{app_name}」已添加并在刷一刷中实时加载")
                    } else {
                        format!("Online web game \"{app_name}\" added and live in Swipe Feed")
                    },
                    3200,
                    cx,
                );
            }
            Err(err) => {
                if let Some(sw) = self.scenes_workspace.clone() {
                    sw.update(cx, |w, wcx| w.on_publish_failed(err.to_string(), wcx));
                }
            }
        }
    }

    /// Fetches the compiled `.fworld` v2 world manifest from `GET /api/v1/fabushi/worlds/manifest`
    /// and merges it into `ScenesWorkspace`'s `FWorldStore` so remote compiled worlds route directly
    /// to `FWorldStageEngine` without downloading `.fapp` HTML.
    pub fn refresh_remote_fworld_manifest(&mut self, cx: &mut Context<Self>) {
        if !self
            .scenes_workspace
            .as_ref()
            .is_some_and(|sw| sw.read(cx).is_fworld_engine_enabled())
        {
            return;
        }
        let base_url = self
            .client
            .http_client
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        if base_url.is_empty() {
            return;
        }
        let url = format!("{base_url}/api/v1/fabushi/worlds/manifest");
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let fetched = handle
                .spawn(async move {
                    let mut req = cloud_fworld_http_client().get(&url);
                    if let Some(ref tok) = token {
                        req = req.bearer_auth(tok);
                    }
                    let mut resp = req.send().await.ok()?;
                    if !resp.status().is_success() {
                        return None;
                    }
                    if resp
                        .content_length()
                        .is_some_and(|n| n > MAX_REMOTE_FWORLD_MANIFEST_BYTES as u64)
                    {
                        return None;
                    }
                    let mut bytes = Vec::with_capacity(
                        resp.content_length()
                            .and_then(|n| usize::try_from(n).ok())
                            .map(|n| n.min(MAX_REMOTE_FWORLD_MANIFEST_BYTES).min(128 * 1024))
                            .unwrap_or(8 * 1024),
                    );
                    while let Ok(Some(chunk)) = resp.chunk().await {
                        if bytes.len().saturating_add(chunk.len())
                            > MAX_REMOTE_FWORLD_MANIFEST_BYTES
                        {
                            return None;
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    fabushi_harness::fworld::FWorldManifest::from_json_bytes(&bytes).ok()
                })
                .await
                .ok()
                .flatten();

            if let Some(manifest) = fetched {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.register_remote_fworld_manifest(manifest, wcx));
                    }
                });
            }
        })
        .detach();
    }

    /// Streams a compiled `.fworld` v2 bundle from `GET /api/v1/fabushi/worlds/{slug}`, verifies
    /// SHA-256 + `FBWLD002` integrity off-thread, persists atomically into `~/.fabushi/cache/fworlds/`,
    /// and delivers the decoded `Arc<OwnedFWorld>` back to `ScenesWorkspace`.
    fn fetch_fworld_bundle_from_server(
        &mut self,
        slug: String,
        expected_sha256: Option<String>,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        let Ok(clean_slug) = fabushi_harness::fworld::validate_fworld_slug(&slug) else {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.on_fworld_load_failed(&slug, format!("invalid slug `{slug}`"), prefetch_only, wcx);
                });
            }
            return;
        };
        let Some(store) = self
            .scenes_workspace
            .as_ref()
            .map(|sw| sw.read(cx).fworld_store())
        else {
            return;
        };
        if self
            .miniapps
            .fapp_host
            .as_ref()
            .is_some_and(|h| h.is_offline_mode())
        {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.on_fworld_load_failed(
                        &clean_slug,
                        "Desktop host is in offline mode".to_string(),
                        prefetch_only,
                        wcx,
                    );
                });
            }
            return;
        }
        let base_url = self
            .client
            .http_client
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        if base_url.is_empty() {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.on_fworld_load_failed(
                        &clean_slug,
                        "server base_url unavailable".to_string(),
                        prefetch_only,
                        wcx,
                    );
                });
            }
            return;
        }
        let url = format!("{base_url}/api/v1/fabushi/worlds/{clean_slug}");
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        let slug_bg = clean_slug.clone();

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let max_bytes = fabushi_harness::fworld::FBWORLD_MAX_COMPRESSED_BYTES;
            let res: Result<
                Result<Arc<fabushi_harness::fworld::OwnedFWorld>, String>,
                tokio::task::JoinError,
            > = handle
                .spawn(async move {
                    let _permit = if prefetch_only {
                        Some(
                            Arc::clone(cloud_fworld_prefetch_semaphore())
                                .acquire_owned()
                                .await
                                .map_err(|e| format!("fworld prefetch semaphore closed: {e}"))?,
                        )
                    } else {
                        None
                    };
                    let mut req = cloud_fworld_http_client().get(&url);
                    if let Some(ref tok) = token {
                        req = req.bearer_auth(tok);
                    }
                    let mut resp = req
                        .send()
                        .await
                        .map_err(|e| format!("GET /worlds/{slug_bg} failed: {e}"))?;
                    let status = resp.status();
                    if !status.is_success() {
                        return Err(format!("GET /worlds/{slug_bg} returned HTTP {status}"));
                    }
                    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
                        return Err(format!(
                            "GET /worlds/{slug_bg} exceeded {max_bytes} byte compressed limit"
                        ));
                    }
                    let header_sha = resp
                        .headers()
                        .get("x-fabushi-fworld-sha256")
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| s.len() == 64);
                    // Prefer the authoritative server header digest (so updated server `.fworld`
                    // archives stream cleanly even before `/worlds/manifest` replaces an older
                    // DMG built-in manifest), falling back to manifest SHA-256 when stripped.
                    let effective_sha = header_sha.or_else(|| {
                        expected_sha256
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| s.len() == 64)
                    });

                    let mut bytes = Vec::with_capacity(
                        resp.content_length()
                            .and_then(|n| usize::try_from(n).ok())
                            .map(|n| n.min(max_bytes).min(4 * 1024 * 1024))
                            .unwrap_or(256 * 1024),
                    );
                    while let Some(chunk) = resp
                        .chunk()
                        .await
                        .map_err(|e| format!("reading /worlds/{slug_bg} chunk failed: {e}"))?
                    {
                        if bytes.len().saturating_add(chunk.len()) > max_bytes {
                            return Err(format!(
                                "streamed /worlds/{slug_bg} exceeded {max_bytes} byte limit"
                            ));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    if bytes.is_empty() {
                        return Err(format!("empty .fworld payload for {slug_bg}"));
                    }
                    tokio::task::spawn_blocking(move || {
                        store
                            .store_downloaded_world(&slug_bg, &bytes, effective_sha.as_deref())
                            .map_err(|e| e.to_string())
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("fworld decode join error: {e}")))
                })
                .await;

            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    match res {
                        Ok(Ok(world)) => {
                            sw.update(cx, |w, wcx| {
                                w.on_fworld_loaded(&clean_slug, world, prefetch_only, wcx)
                            });
                        }
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| {
                                w.on_fworld_load_failed(&clean_slug, err, prefetch_only, wcx)
                            });
                        }
                        Err(err) => {
                            sw.update(cx, |w, wcx| {
                                w.on_fworld_load_failed(
                                    &clean_slug,
                                    format!("fworld fetch task failed: {err}"),
                                    prefetch_only,
                                    wcx,
                                )
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Hides and media-suspends the Scenes native WebView when navigating away.
    pub fn leave_scenes_panel_if_active(&mut self, cx: &mut Context<Self>) {
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.hide_native_surfaces(wcx);
            });
        }
    }

    /// Convenience alias used by Moments `代码场景` tab refresh actions.
    pub fn refresh_scenes_from_server(&mut self, cx: &mut Context<Self>) {
        self.refresh_scenes_feed_from_server(CodeSceneFeedTab::ForYou, cx);
    }

    fn handle_scenes_workspace_event(
        &mut self,
        event: ScenesWorkspaceEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            ScenesWorkspaceEvent::CloseToMoments => {
                self.exit_immersive_browse_to_moments(cx);
            }
            ScenesWorkspaceEvent::RefreshFeed { tab } => {
                self.refresh_scenes_feed_from_server(tab, cx);
                self.refresh_remote_fapp_catalog_for_swipe_feed(cx);
                self.refresh_remote_fworld_manifest(cx);
            }
            ScenesWorkspaceEvent::ToggleLike { item_id, payload } => match payload {
                ImmersiveItemPayload::CodeScene(_) => {
                    self.sync_scene_like_to_server(item_id, cx);
                }
                ImmersiveItemPayload::MomentPost { post_id, .. } => {
                    self.toggle_moment_like_from_immersive(post_id, cx);
                }
                ImmersiveItemPayload::Book { creation_id, .. } => {
                    self.toggle_book_favorite_from_immersive(creation_id, cx);
                }
                ImmersiveItemPayload::Game { .. } | ImmersiveItemPayload::UiPlugin { .. } => {}
            },
            ScenesWorkspaceEvent::ToggleBookmark { item_id, payload } => match payload {
                ImmersiveItemPayload::CodeScene(_) => {
                    self.sync_scene_bookmark_to_server(item_id, cx);
                }
                ImmersiveItemPayload::MomentPost { post_id, .. } => {
                    self.toggle_moment_bookmark_from_immersive(post_id, cx);
                }
                ImmersiveItemPayload::Book { creation_id, .. } => {
                    self.toggle_book_favorite_from_immersive(creation_id, cx);
                }
                ImmersiveItemPayload::Game { .. } | ImmersiveItemPayload::UiPlugin { .. } => {}
            },
            ScenesWorkspaceEvent::RecordView { scene_id } => {
                self.sync_scene_view_to_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::LoadComments { scene_id } => {
                self.load_scene_comments_from_server(scene_id, cx);
            }
            ScenesWorkspaceEvent::SubmitComment { scene_id, body } => {
                self.submit_scene_comment_to_server(scene_id, body, cx);
            }
            ScenesWorkspaceEvent::PublishScene(req) => {
                self.publish_code_scene_to_server(req, cx);
            }
            ScenesWorkspaceEvent::PublishInteractivePlugin {
                input,
                also_publish_to_market,
            } => {
                self.publish_interactive_plugin_from_scenes(input, also_publish_to_market, cx);
            }
            ScenesWorkspaceEvent::PublishHostedWebGame {
                manifest,
                also_publish_to_market,
            } => {
                self.publish_hosted_web_game_from_scenes(manifest, also_publish_to_market, cx);
            }
            ScenesWorkspaceEvent::ConnectExternalSite { url } => {
                self.connect_external_site_from_scenes(url, cx);
            }
            ScenesWorkspaceEvent::SyncExternalSite { domain } => {
                self.sync_external_site_from_scenes(domain, cx);
            }
            ScenesWorkspaceEvent::RemoveExternalSite { domain } => {
                self.remove_external_site_from_scenes(domain, cx);
            }
            ScenesWorkspaceEvent::EnsureFappPluginInstalled {
                app_id,
                version,
                download_url,
                local_fapp_path,
                prefetch_only,
            } => {
                self.ensure_swipe_fapp_plugin_installed(
                    app_id,
                    version,
                    download_url,
                    local_fapp_path,
                    prefetch_only,
                    cx,
                );
            }
            ScenesWorkspaceEvent::FetchFWorldBundle {
                slug,
                expected_sha256,
                prefetch_only,
            } => {
                self.fetch_fworld_bundle_from_server(slug, expected_sha256, prefetch_only, cx);
            }
            ScenesWorkspaceEvent::FetchPluginCover { item_id, app_id } => {
                self.fetch_plugin_cover_from_server(item_id, app_id, cx);
            }
            ScenesWorkspaceEvent::FetchSceneBundle {
                scene_id,
                slug,
                title,
                video_url,
                cover_image_url,
            } => {
                self.fetch_scene_bundle_from_server(
                    scene_id,
                    slug,
                    title,
                    video_url,
                    cover_image_url,
                    cx,
                );
            }
            ScenesWorkspaceEvent::OpenBotChat {
                actor_id,
                bot_id,
                display_name,
            } => {
                self.open_bot_or_actor_chat_from_immersive(actor_id, bot_id, display_name, cx);
            }
            ScenesWorkspaceEvent::OpenBook { creation_id } => {
                self.leave_scenes_panel_if_active(cx);
                self.open_book_from_immersive(creation_id, cx);
            }
            ScenesWorkspaceEvent::LaunchGame { game_id } => {
                self.leave_scenes_panel_if_active(cx);
                self.launch_game_from_immersive(game_id, cx);
            }
            ScenesWorkspaceEvent::ShareItemToChat {
                item_id,
                title,
                summary,
                url,
            } => {
                let share_text = match url {
                    Some(u) if !u.trim().is_empty() => format!("{title}\n{summary}\n{u}"),
                    _ => format!("{title}\n{summary}"),
                };
                self.share_immersive_item_to_chat(item_id, share_text, cx);
            }
            ScenesWorkspaceEvent::ReportItem {
                domain,
                target_id,
                title,
            } => {
                self.open_content_report_modal(domain, target_id, title, cx);
            }
            ScenesWorkspaceEvent::OpenExternalUrl(url) => {
                let _ = open_external_url_in_system_browser(&url);
            }
            ScenesWorkspaceEvent::RequireAuth {
                zh_reason,
                en_reason,
            } => {
                let _ = self.require_auth_or_prompt_login(zh_reason, en_reason, cx);
            }
        }
    }

    pub fn refresh_scenes_feed_from_server(
        &mut self,
        tab: CodeSceneFeedTab,
        cx: &mut Context<Self>,
    ) {
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.state.feed_loading = true;
                wcx.notify();
            });
            self.sync_scenes_to_community_workspace(sw.read(cx).current_code_scenes(), true, cx);
        } else {
            self.sync_scenes_to_community_workspace(Vec::new(), true, cx);
        }

        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let query = ScenesListQuery {
            tab: Some(tab.as_str().to_string()),
            limit: Some(50),
            ..Default::default()
        };
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().list_scenes(token.as_deref(), &query).await })
                .await;
            let _ = weak.update(app, |shell, cx| match res {
                Ok(Ok(resp)) => {
                    let scenes = resp.scenes;
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.apply_server_scenes(scenes.clone(), wcx);
                        });
                    }
                    shell.sync_scenes_to_community_workspace(scenes, false, cx);
                }
                _ => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.state.feed_loading = false;
                            wcx.notify();
                        });
                        let cur = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(cur, false, cx);
                    } else {
                        shell.sync_scenes_to_community_workspace(Vec::new(), false, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn sync_scene_like_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().toggle_like(&token, &scene_id).await })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scene_bookmark_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().toggle_bookmark(&token, &scene_id).await })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scene_view_to_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .record_view(token.as_deref(), &scene_id)
                        .await
                })
                .await;
            if let Ok(Ok(eng)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.apply_server_engagement(&eng, wcx));
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn load_scene_comments_from_server(&mut self, scene_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .list_comments(token.as_deref(), &scene_id)
                        .await
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    let comments = res
                        .ok()
                        .and_then(|r| r.ok())
                        .map(|r| r.comments)
                        .unwrap_or_default();
                    sw.update(cx, |w, wcx| w.apply_server_comments(comments, wcx));
                }
            });
        })
        .detach();
    }

    fn submit_scene_comment_to_server(
        &mut self,
        scene_id: String,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            let _ = self.require_auth_or_prompt_login(
                "登录后即可发表场景评论",
                "Sign in to post a comment",
                cx,
            );
            return;
        };
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .create_comment(&token, &scene_id, &body)
                        .await
                })
                .await;
            if let Ok(Ok(resp)) = res {
                let _ = weak.update(app, |shell, cx| {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_comment_created(resp.comment, resp.comments_count, wcx);
                        });
                        let scenes = sw.read(cx).current_code_scenes();
                        shell.sync_scenes_to_community_workspace(scenes, false, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn publish_code_scene_to_server(
        &mut self,
        req: CreateCodeSceneRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self.client.token().filter(|t| !t.trim().is_empty()) else {
            let _ = self.require_auth_or_prompt_login(
                "登录后即可发布互动代码场景",
                "Sign in to publish an interactive code scene",
                cx,
            );
            return;
        };
        let html_for_local = req.html_bundle.clone();
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { client.scenes().publish_scene(&token, &req).await })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    match res {
                        Ok(Ok(resp)) => {
                            let lang = shell.active_lang_id().to_string();
                            sw.update(cx, |w, wcx| {
                                w.on_scene_published(resp.scene, html_for_local, wcx);
                            });
                            let scenes = sw.read(cx).current_code_scenes();
                            shell.sync_scenes_to_community_workspace(scenes, false, cx);
                            shell.show_toast(
                                tr_str(
                                    &lang,
                                    "代码场景已成功发布到动态",
                                    "Code scene published to Moments",
                                )
                                .to_string(),
                                2800,
                                cx,
                            );
                        }
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| w.on_publish_failed(err.to_string(), wcx));
                        }
                        Err(err) => {
                            sw.update(cx, |w, wcx| {
                                w.on_publish_failed(format!("publish task failed: {err}"), wcx)
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn fetch_scene_bundle_from_server(
        &mut self,
        scene_id: String,
        slug: String,
        title: String,
        video_url: Option<String>,
        cover_image_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let client = Arc::clone(&self.client);
        let token = self.client.token().filter(|t| !t.trim().is_empty());
        let base_url = self
            .client
            .http_client
            .base_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        let sid_req = scene_id.clone();
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res: Result<Result<String, String>, tokio::task::JoinError> = handle
                .spawn(async move {
                    let sid_clean = sid_req.trim();
                    if !is_safe_scene_id_path_segment(sid_clean) {
                        return Err("invalid scene_id".to_string());
                    }
                    if !base_url.is_empty() {
                        let cached = code_scene_cache_etag().read().get(sid_clean).cloned();
                        let url = format!("{base_url}/api/v1/fabushi/scenes/{sid_clean}/bundle");
                        let mut req = cloud_cover_http_client().get(&url);
                        if let Some(ref tok) = token {
                            req = req.bearer_auth(tok);
                        }
                        if let Some((ref etag, _)) = cached {
                            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                        }
                        if let Ok(mut resp) = req.send().await {
                            let status = resp.status();
                            if status == reqwest::StatusCode::NOT_MODIFIED
                                && let Some((_, cached_html)) = cached
                            {
                                return Ok(cached_html);
                            }
                            if status.is_success() {
                                if resp
                                    .content_length()
                                    .is_some_and(|n| n > MAX_REMOTE_SCENE_BUNDLE_BYTES as u64)
                                {
                                    return Err("scene bundle exceeds 8 MiB limit".to_string());
                                }
                                let resp_etag = resp
                                    .headers()
                                    .get(reqwest::header::ETAG)
                                    .and_then(|v| v.to_str().ok())
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty());
                                let mut bytes = Vec::with_capacity(
                                    resp.content_length()
                                        .and_then(|n| usize::try_from(n).ok())
                                        .map(|n| {
                                            n.min(MAX_REMOTE_SCENE_BUNDLE_BYTES).min(256 * 1024)
                                        })
                                        .unwrap_or(16 * 1024),
                                );
                                let mut stream_ok = true;
                                loop {
                                    match resp.chunk().await {
                                        Ok(Some(chunk)) => {
                                            if bytes.len().saturating_add(chunk.len())
                                                > MAX_REMOTE_SCENE_BUNDLE_BYTES
                                            {
                                                return Err(
                                                    "scene bundle exceeds 8 MiB limit".to_string()
                                                );
                                            }
                                            bytes.extend_from_slice(&chunk);
                                        }
                                        Ok(None) => break,
                                        Err(_) => {
                                            stream_ok = false;
                                            break;
                                        }
                                    }
                                }
                                if stream_ok {
                                    match String::from_utf8(bytes) {
                                        Ok(html) => {
                                            if let Some(etag) = resp_etag {
                                                let mut map = code_scene_cache_etag().write();
                                                if map.len() >= 64 && !map.contains_key(sid_clean) {
                                                    if let Some(evict) = map.keys().next().cloned()
                                                    {
                                                        map.remove(&evict);
                                                    }
                                                }
                                                map.insert(
                                                    sid_clean.to_string(),
                                                    (etag, html.clone()),
                                                );
                                            }
                                            return Ok(html);
                                        }
                                        Err(_) => {
                                            return Err(
                                                "scene bundle is not valid UTF-8".to_string()
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    client
                        .scenes()
                        .get_scene_html_bundle(token.as_deref(), sid_clean)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Some(sw) = shell.scenes_workspace.clone() {
                    match res {
                        Ok(Ok(html_bundle)) => {
                            sw.update(cx, |w, wcx| {
                                w.register_dynamic_bundle(
                                    &scene_id,
                                    DynamicSceneRegistration {
                                        slug,
                                        title,
                                        html_bundle,
                                        video_url,
                                        cover_image_url,
                                    },
                                    wcx,
                                );
                            });
                        }
                        Ok(Err(err)) => {
                            sw.update(cx, |w, wcx| {
                                w.on_bundle_fetch_failed(&scene_id, err, wcx);
                            });
                        }
                        Err(err) => {
                            sw.update(cx, |w, wcx| {
                                w.on_bundle_fetch_failed(
                                    &scene_id,
                                    format!("bundle fetch task failed: {err}"),
                                    wcx,
                                );
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn build_connected_federated_site_summaries(&mut self) -> Vec<ConnectedFederatedSiteSummary> {
        let harness = self.ensure_fabushi_harness();
        harness
            .federation_service()
            .list_sites()
            .unwrap_or_default()
            .into_iter()
            .map(|site| ConnectedFederatedSiteSummary {
                domain: site.domain,
                bot_id: site.bot.bot_id,
                bot_name: site.bot.display_name,
                handle: site.bot.handle,
                discovery_tier: site.discovery_tier.as_str().to_string(),
                skills_count: site.skills.len(),
                skill_slugs: site.skills.into_iter().map(|s| s.slug).collect(),
                apps_count: site.apps.len(),
                items_count: site.item_count,
            })
            .collect()
    }

    pub fn sync_connected_federated_sites_to_scenes(&mut self, cx: &mut Context<Self>) {
        let summaries = self.build_connected_federated_site_summaries();
        if let Some(sw) = self.scenes_workspace.clone() {
            sw.update(cx, |w, wcx| {
                w.set_connected_federated_sites(summaries, wcx);
            });
        }
    }

    fn connect_external_site_from_scenes(&mut self, url: String, cx: &mut Context<Self>) {
        let harness = self.ensure_fabushi_harness();
        let fed = Arc::clone(harness.federation_service());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { fed.connect_site(&url).await })
                .await;
            let _ = weak.update(app, |shell, cx| match res {
                Ok(Ok(report)) => {
                    let first_item_id = report.sample_items.first().map(|it| it.id.clone());
                    shell.sync_connected_federated_sites_to_scenes(cx);
                    shell.push_moments_items_to_scenes_workspace(cx);
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.finish_external_site_connect(wcx);
                            if let Some(ref fid) = first_item_id {
                                w.focus_plugin_or_item(fid, wcx);
                            }
                        });
                    }
                    eprintln!(
                        "[fabushi-federation] onboarded site domain={} bot_id={} skills={} apps={} items={}",
                        report.site.domain,
                        report.bot_id,
                        report.skills_bound,
                        report.apps_registered,
                        report.items_ingested
                    );
                }
                Ok(Err(err)) => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_publish_failed(err.to_string(), wcx);
                        });
                    }
                }
                Err(err) => {
                    if let Some(sw) = shell.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_publish_failed(format!("federation task failed: {err}"), wcx);
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn sync_external_site_from_scenes(&mut self, domain: String, cx: &mut Context<Self>) {
        let harness = self.ensure_fabushi_harness();
        let fed = Arc::clone(harness.federation_service());
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move { fed.sync_site(&domain).await })
                .await;
            let _ = weak.update(app, |shell, cx| {
                if let Ok(Ok(_)) = res {
                    shell.sync_connected_federated_sites_to_scenes(cx);
                    shell.push_moments_items_to_scenes_workspace(cx);
                } else if let Ok(Err(err)) = res
                    && let Some(sw) = shell.scenes_workspace.clone()
                {
                    sw.update(cx, |w, wcx| {
                        w.on_publish_failed(err.to_string(), wcx);
                    });
                }
            });
        })
        .detach();
    }

    fn remove_external_site_from_scenes(&mut self, domain: String, cx: &mut Context<Self>) {
        let harness = self.ensure_fabushi_harness();
        let _ = harness.federation_service().remove_site(&domain);
        self.sync_connected_federated_sites_to_scenes(cx);
        self.push_moments_items_to_scenes_workspace(cx);
    }
}
