//! AppShell lifecycle, server synchronization, and Moments bridge handlers for the unified
//! Douyin-style Immersive Browse Stage & Code Scenes (`ScenesWorkspace`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fabushi_harness::apps::{InstalledAppStatus, build_interactive_fapp_package};
use fabushi_harness::scenes::DynamicSceneRegistration;
use gpui::*;
use gpui_telegram_proto::fabushi_scenes_contracts::{
    CodeSceneFeedTab, CreateCodeSceneRequest, ScenesListQuery,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, InteractivePluginSpec,
};
use serde::Deserialize;

use crate::components::bots::fapp_host::DesktopFappInstallResult;
use crate::components::bots::fapp_host_sync::DesktopFappSyncCoordinator;
use crate::i18n::tr_str;
use crate::views::apple_sidebar::AppleSidebarSection;
use crate::views::app_shell::provider_reauth::open_external_url_in_system_browser;
use crate::views::browser::workspace::resolve_browser_tokio_handle;
use crate::views::nav_rail::NavDestination;
use crate::views::scenes::{
    ImmersiveAuthorInfo, ImmersiveFeedItem, ImmersiveItemPayload, ScenesWorkspace,
    ScenesWorkspaceEvent,
};
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalMarketCatalogFile {
    #[serde(default)]
    packages: Vec<LocalMarketCatalogPackage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalMarketCatalogPackage {
    file: String,
    id: String,
    #[serde(default)]
    slug: String,
    name: String,
    #[serde(default = "default_pkg_version")]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_pkg_category")]
    category: String,
    #[serde(default)]
    icon_emoji: Option<String>,
    #[serde(default)]
    featured_rank: Option<u32>,
    #[serde(default)]
    interactive: Option<InteractivePluginSpec>,
}

fn default_pkg_version() -> String {
    "1.0.0".to_string()
}

fn default_pkg_category() -> String {
    "entertainment".to_string()
}

fn resolve_local_market_plugins_dirs() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env_dir) = std::env::var("FABUSHI_MARKET_PLUGINS_DIR") {
        let p = PathBuf::from(env_dir.trim());
        if p.is_dir() {
            candidates.push(p);
        }
    }
    let cwd_assets = PathBuf::from("assets/market_plugins");
    if cwd_assets.is_dir() {
        candidates.push(cwd_assets);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            for rel in [
                "market_plugins",
                "assets/market_plugins",
                "../Resources/market_plugins",
                "../Resources/assets/market_plugins",
                "../../assets/market_plugins",
            ] {
                let p = exe_dir.join(rel);
                if p.is_dir() {
                    candidates.push(p);
                }
            }
        }
    }
    candidates
}

fn load_local_market_catalog_entries() -> Vec<(PathBuf, LocalMarketCatalogPackage)> {
    for dir in resolve_local_market_plugins_dirs() {
        let cat_path = dir.join("catalog.json");
        let Ok(raw) = std::fs::read_to_string(&cat_path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<LocalMarketCatalogFile>(&raw) else {
            continue;
        };
        if !parsed.packages.is_empty() {
            return parsed
                .packages
                .into_iter()
                .map(|pkg| (dir.join(&pkg.file), pkg))
                .collect();
        }
    }
    Vec::new()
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
        created
    }

    /// Builds the unified UI-plugin-only swipe feed from:
    /// 1. Locally installed `.fapp` plugins with UI (including `全球法布施`, Bot-created, and
    ///    installed 3D worlds/games)
    /// 2. Locally installed `HostedUrl` online Web Apps / Games
    /// 3. Remote Plugin Market catalog (`content_hub.remote_fapp_catalog`)
    /// 4. Local offline fallback (`assets/market_plugins/catalog.json` / `<exe_dir>/market_plugins`)
    pub fn build_unified_swipe_ui_plugins(&mut self, cx: &mut Context<Self>) -> Vec<ImmersiveFeedItem> {
        let fapp_host = self.ensure_fapp_host();
        let installed_fapps = fapp_host.list_installed();
        let installed_hosted = fapp_host.list_hosted_installed_records();
        let remote_catalog = self.content_hub.read(cx).remote_fapp_catalog.clone();
        let local_catalog = load_local_market_catalog_entries();

        let mut local_by_id: HashMap<String, (PathBuf, LocalMarketCatalogPackage)> = HashMap::new();
        for (path, pkg) in &local_catalog {
            local_by_id.insert(pkg.id.trim().to_ascii_lowercase(), (path.clone(), pkg.clone()));
        }

        let mut installed_ids: HashSet<String> = HashSet::new();
        let mut items: Vec<ImmersiveFeedItem> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        // 1. Locally installed `.fapp` UI plugins (including `com.fabushi.global-dharma` 全球法布施!)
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
            let local_meta = local_by_id.get(&key);
            let featured_rank = if rec.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID {
                Some(5)
            } else {
                local_meta.and_then(|(_, p)| p.featured_rank)
            };
            let interactive = rec
                .manifest
                .interactive
                .as_ref()
                .and_then(convert_harness_interactive_to_proto)
                .or_else(|| local_meta.and_then(|(_, p)| p.interactive.clone()));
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
                likes_count: 0,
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
                    distribution_kind: AppDistributionKind::FappBundle,
                    launch_url: None,
                    download_url: None,
                    local_fapp_path: local_meta.map(|(p, _)| p.to_string_lossy().to_string()),
                    installed: true,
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
            if !seen_ids.insert(key) {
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
                likes_count: 0,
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
                    featured_rank: None,
                },
            });
        }

        // 3. Remote Plugin Market catalog UI plugins
        for (idx, cat) in remote_catalog.into_iter().enumerate() {
            if !cat.is_swipe_feed_eligible() {
                continue;
            }
            let key = cat.id.trim().to_ascii_lowercase();
            if !seen_ids.insert(key.clone()) {
                continue;
            }
            let is_installed = installed_ids.contains(&key);
            let local_meta = local_by_id.get(&key);
            let featured_rank = local_meta
                .and_then(|(_, p)| p.featured_rank)
                .or_else(|| Some(1000 + idx as u32));
            let launch_url = cat
                .hosted_web
                .as_ref()
                .map(|h| h.launch_url.clone())
                .filter(|s| !s.trim().is_empty());
            let download_url = (!cat.download_url.trim().is_empty()).then(|| cat.download_url.clone());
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
                    local_fapp_path: local_meta.map(|(p, _)| p.to_string_lossy().to_string()),
                    installed: is_installed,
                    interactive: cat.interactive.or_else(|| local_meta.and_then(|(_, p)| p.interactive.clone())),
                    featured_rank,
                },
            });
        }

        // 4. Local offline fallback (`assets/market_plugins/catalog.json`) when offline or before
        //    the remote Plugin Market catalog arrives.
        for (path, pkg) in local_catalog {
            let key = pkg.id.trim().to_ascii_lowercase();
            if !seen_ids.insert(key.clone()) {
                continue;
            }
            if pkg
                .interactive
                .as_ref()
                .is_some_and(|s| !s.has_ui || !s.swipe_feed_eligible)
            {
                continue;
            }
            let slug = if pkg.slug.trim().is_empty() {
                fabushi_harness::scenes::sanitize_scene_slug(&pkg.name)
            } else {
                pkg.slug.clone()
            };
            items.push(ImmersiveFeedItem {
                id: pkg.id.clone(),
                title: pkg.name.clone(),
                description: pkg.description.clone(),
                tags: Vec::new(),
                author: default_plugin_author("Fabushi Showcase", None),
                likes_count: 0,
                comments_count: 0,
                bookmarks_count: 0,
                is_liked: false,
                is_bookmarked: false,
                created_at: 0,
                payload: ImmersiveItemPayload::UiPlugin {
                    app_id: pkg.id,
                    slug,
                    version: pkg.version,
                    category: pkg.category,
                    icon_emoji: pkg.icon_emoji,
                    distribution_kind: AppDistributionKind::FappBundle,
                    launch_url: None,
                    download_url: None,
                    local_fapp_path: Some(path.to_string_lossy().to_string()),
                    installed: installed_ids.contains(&key),
                    interactive: pkg.interactive,
                    featured_rank: pkg.featured_rank,
                },
            });
        }

        items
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

        let _ = self.ensure_flagship_fapp_ready(cx);
        let sw = self.ensure_scenes_workspace(cx);
        self.active_panel = ActiveWorkspacePanel::Scenes;
        self.sync_nav_rail_destination_silent(NavDestination::Community, cx);
        self.sync_apple_sidebar_to_active_panel(cx);
        self.apple_sidebar.update(cx, |sb, sbx| {
            sb.set_highlighted_destination(Some(AppleSidebarSection::Scenes));
            sbx.notify();
        });

        self.push_moments_items_to_scenes_workspace(cx);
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
        cx.notify();
    }

    /// Refreshes the remote Plugin Market catalog in the background so newly published UI/3D/Game
    /// plugins surface inside "刷一刷" even if the user hasn't opened the Plugin Market tab yet.
    fn refresh_remote_fapp_catalog_for_swipe_feed(&mut self, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let query = gpui_telegram_client::net::FappCatalogQuery::default();
            let res = handle
                .spawn(async move { client.list_fapp_catalog(&query).await })
                .await;
            if let Ok(Ok(catalog)) = res {
                let _ = weak.update(app, |shell, cx| {
                    shell.content_hub.update(cx, |h, hcx| {
                        h.remote_fapp_catalog = catalog.items;
                        hcx.notify();
                    });
                    if shell.scenes_workspace.is_some() {
                        shell.push_moments_items_to_scenes_workspace(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Downloads (from local showcase file or server) and installs a `.fapp` plugin on demand when
    /// swiped into view or prefetched in "刷一刷".
    fn ensure_swipe_fapp_plugin_installed(
        &mut self,
        app_id: String,
        version: String,
        _download_url: Option<String>,
        local_fapp_path: Option<String>,
        prefetch_only: bool,
        cx: &mut Context<Self>,
    ) {
        let host = self.ensure_fapp_host();
        if host.get_installed(&app_id).is_some() {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| w.on_plugin_installed(&app_id, wcx));
            }
            return;
        }
        if app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID {
            match host.install_flagship_package() {
                Ok(DesktopFappInstallResult::Installed(_)) => {
                    self.sync_fapp_contributions(cx);
                    if let Some(sw) = self.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| w.on_plugin_installed(&app_id, wcx));
                    }
                }
                Ok(DesktopFappInstallResult::PendingPermissionDiff(_)) => {
                    if let Some(sw) = self.scenes_workspace.clone() {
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
                Err(err) => {
                    if let Some(sw) = self.scenes_workspace.clone() {
                        sw.update(cx, |w, wcx| {
                            w.on_plugin_install_failed(&app_id, err, prefetch_only, wcx)
                        });
                    }
                }
            }
            return;
        }

        let client = Arc::clone(&self.client);
        let handle = resolve_browser_tokio_handle(None);
        let lang = self.active_lang_id().to_string();
        if !prefetch_only {
            if let Some(sw) = self.scenes_workspace.clone() {
                sw.update(cx, |w, wcx| {
                    w.set_plugin_download_progress(
                        &app_id,
                        tr_str(
                            &lang,
                            "正在下载并安全解包互动插件...",
                            "Downloading & unpacking interactive plugin...",
                        )
                        .to_string(),
                        wcx,
                    );
                });
            }
        }
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let aid_bg = app_id.clone();
            let ver_bg = version.clone();
            let install_res: Result<Result<(), String>, tokio::task::JoinError> = handle
                .spawn(async move {
                    // 1. Prefer instant local showcase `.fapp` on disk when available.
                    if let Some(lp) = local_fapp_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let p = Path::new(lp);
                        if p.is_file() {
                            if let Ok(bytes) = std::fs::read(p) {
                                return match host.install_package_with_gate(&bytes, false) {
                                    Ok(DesktopFappInstallResult::Installed(_)) => Ok(()),
                                    Ok(DesktopFappInstallResult::PendingPermissionDiff(_)) => {
                                        Err("插件升级需要手动确认权限变更".to_string())
                                    }
                                    Err(err) => Err(err.to_string()),
                                };
                            }
                        }
                    }
                    // 2. Otherwise download from server Plugin Market and verify/install atomically.
                    let coordinator = DesktopFappSyncCoordinator::new(host);
                    match coordinator
                        .download_and_install_via_client(&client, &aid_bg, &ver_bg, false)
                        .await
                    {
                        Ok(DesktopFappInstallResult::Installed(_)) => Ok(()),
                        Ok(DesktopFappInstallResult::PendingPermissionDiff(_)) => {
                            Err("插件升级需要手动确认权限变更".to_string())
                        }
                        Err(err) => Err(err),
                    }
                })
                .await;

            let _ = weak.update(app, |shell, cx| match install_res {
                Ok(Ok(())) => {
                    shell.sync_fapp_contributions(cx);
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
                                format!("install task failed: {join_err}"),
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
        let sid_req = scene_id.clone();
        let handle = resolve_browser_tokio_handle(None);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let res = handle
                .spawn(async move {
                    client
                        .scenes()
                        .get_scene_html_bundle(token.as_deref(), &sid_req)
                        .await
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
                                w.on_bundle_fetch_failed(&scene_id, err.to_string(), wcx);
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
}
