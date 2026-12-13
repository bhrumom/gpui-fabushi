//! Mini-App catalog synchronization, bot chat routing, and Mini-App launcher entry points.

use std::collections::{HashMap, HashSet};

use gpui::{AppContext, AsyncApp, Context, WeakEntity};
use gpui_telegram_client::net::http_client::AddContactHttpRequest;
use gpui_telegram_proto::miniapp_contracts::{
    AcceptMiniAppTosRequest, BOTFATHER_USER_ID, BotPublicProfileDto, BotRegistryEntry,
    FabushiBotSummaryDto, MiniAppCapabilitiesSyncPayload, MiniAppControlMode, MiniAppEntry,
    MiniAppLaunchMode, MiniAppWebMcpCommand, MiniAppWebMcpResponse, parse_miniapp_uri,
    sanitize_webapp_custom_url,
};

use crate::components::bots::bot_attach_web_view::{
    MINIAPP_TELEMETRY_SYNC_THROTTLE, MiniAppPresentationMode, format_miniapp_tool_display_label,
    peer_types, peer_types_mask_from_strings, strip_dynamic_telemetry_state_fields,
};
use crate::components::bots::fapp_host::{
    fapp_catalog_item_matches_miniapp, fapp_catalog_item_online_target,
    fapp_record_matches_miniapp, fapp_record_online_target, is_fabushi_app_uri,
    merge_available_fapp_catalog,
};
use crate::i18n::tr_str;
use crate::views::app_shell::peer_avatar_color;
use crate::views::app_shell::shell_actions::resolve_active_target_chat_id;
use crate::views::app_shell::shell_floating_tabs::{FloatingTabContent, SidePanelMiniAppTab};
use crate::views::app_shell::shell_state::{
    PendingMiniAppConfirm, PendingMiniAppLaunchChoice, ShellMiniAppState, miniapp_cache_key,
};
use crate::views::app_shell::shell_truth::{ClientCallFence, derive_initials};
use crate::views::canonical_composer::BotSlashCommandItem;
use crate::views::chat_sidebar::{DialogDeliveryStatus, DialogItemModel, SidebarCatalogAppItem};
use crate::views::composer::attachments_drawer::ComposerAttachMiniApp;
use crate::views::nav_rail::NavDestination;
use crate::views::openbot::side_panel::BROWSER_SIDE_PANEL_DEFAULT;
use crate::views::shell::{ActiveWorkspacePanel, AppShell};

/// Evaluates `v2.12.0` per-chat authorization for a server-driven `MiniAppWebMcpCommand`
/// targeting an installed `.fapp` in `chat_id`.
///
/// Enforces fail-closed isolation matching `LocalDesktopMiniAppBridge::is_miniapp_visible_to_caller`:
/// - Explicit drag-to-share (`is_floated_in_chat == true`) authorizes any bot in `chat_id`.
/// - A companion bot owning the target `.fapp` (`caller_peer_bot_id == Some(owner)` with `owner > 0`)
///   is authorized in its own companion DM chat.
/// - A standalone unbound `.fapp` (`target_owner_bot_id.is_none()`) is authorized ONLY for the
///   first-party assistant (`OFFICIAL_DEFAULT_BOT_USER_ID`), unless explicitly dragged into `chat_id`.
/// - All other combinations (3P bot in Chat `cid` invoking an unshared `.fapp`, or group/unknown
///   chat without drag-to-share) fail closed.
pub(crate) fn is_server_webmcp_fapp_authorized_for_chat(
    chat_id: Option<u64>,
    caller_peer_bot_id: Option<u64>,
    target_owner_bot_id: Option<u64>,
    is_floated_in_chat: bool,
) -> bool {
    let first_party_bot = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID as u64;
    if is_floated_in_chat {
        return true;
    }
    let Some(_cid) = chat_id else {
        return target_owner_bot_id == Some(first_party_bot);
    };
    let Some(peer_uid) = caller_peer_bot_id.filter(|&id| id > 0) else {
        return false;
    };
    match target_owner_bot_id.filter(|&id| id > 0) {
        Some(owner_uid) => peer_uid == owner_uid,
        None => peer_uid == first_party_bot,
    }
}

/// Companion-aware extension of [`is_server_webmcp_fapp_authorized_for_chat`]: authorizes the
/// verified official flagship `.fapp` for BOTH `OFFICIAL_DEFAULT_BOT_USER_ID` (`777_000`) AND
/// `@fabushi_bot`'s server-assigned companion `bot_user_id`, while preserving fail-closed
/// drag-to-share isolation for every third-party / custom bot.
pub(crate) fn is_server_webmcp_fapp_authorized_for_chat_with_companion(
    chat_id: Option<u64>,
    caller_peer_bot_id: Option<u64>,
    target_owner_bot_id: Option<u64>,
    companion_bot_id: Option<u64>,
    is_floated_in_chat: bool,
) -> bool {
    if is_server_webmcp_fapp_authorized_for_chat(
        chat_id,
        caller_peer_bot_id,
        target_owner_bot_id,
        is_floated_in_chat,
    ) {
        return true;
    }
    if let (Some(_cid), Some(peer_uid), Some(comp_uid)) = (
        chat_id,
        caller_peer_bot_id.filter(|&id| id > 0),
        companion_bot_id.filter(|&id| id > 0),
    ) {
        return peer_uid == comp_uid;
    }
    false
}

/// Strips canonical `/miniapps/{bot}/{short}` wrapper URLs (without custom subpath overrides)
/// and the deprecated placeholder `https://dharma.fabushi.app` so `/launch` uses the server's
/// authoritative registered `web_url` instead of overwriting it with a broken wrapper.
pub(crate) fn sanitize_non_wrapper_webapp_custom_url(
    raw_uri: &str,
    bot_username: &str,
    short_name: &str,
) -> Option<String> {
    let custom = sanitize_webapp_custom_url(raw_uri)?;
    let lower = custom.trim().to_ascii_lowercase();
    if lower.starts_with("https://dharma.fabushi.app")
        || lower.starts_with("http://dharma.fabushi.app")
    {
        return None;
    }
    let clean_bot = bot_username.trim().trim_start_matches('@');
    let clean_short = short_name.trim();
    if !clean_bot.is_empty() && !clean_short.is_empty() {
        let canonical_suffix = format!(
            "/miniapps/{}/{}",
            clean_bot.to_ascii_lowercase(),
            clean_short.to_ascii_lowercase()
        );
        let path_only = if let Some((_, rest)) = lower.split_once("://") {
            rest.find('/').map(|idx| &rest[idx..]).unwrap_or("")
        } else {
            lower.as_str()
        };
        let path_no_qf = path_only
            .split(['?', '#'])
            .next()
            .unwrap_or(path_only)
            .trim_end_matches('/');
        if path_no_qf == canonical_suffix {
            return None;
        }
    }
    Some(custom)
}

/// Resolves `(want_offline, explicit_offline_requested, want_online)` from a WebMCP command's
/// routing wire contract.
///
/// Checks `cmd_args["explicit_offline"]` first (falling back to the legacy heuristic
/// `offline == true || (mode_offline && !explicit_app_id) || is_fabushi_app_uri(...) || sp_offline`)
/// so passing BOTH `app_id` AND `offline: true` / `mode: "offline"` for an uninstalled `.fapp`
/// fails fast cleanly instead of falling back online.
pub(crate) fn resolve_webmcp_launch_mode_flags(
    cmd_args: &serde_json::Value,
    short_name: &str,
    cmd_app_id: Option<&str>,
    start_param: Option<&str>,
) -> (bool, bool, bool) {
    let prefer_offline_flag = cmd_args
        .get("prefer_offline")
        .and_then(serde_json::Value::as_bool);
    let explicit_offline_flag = cmd_args
        .get("explicit_offline")
        .and_then(serde_json::Value::as_bool);
    let offline_flag = cmd_args
        .get("offline")
        .and_then(serde_json::Value::as_bool);
    let explicit_app_id_flag = cmd_args
        .get("explicit_app_id")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let launch_mode_str = cmd_args
        .get("launch_mode")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    let tab_kind_str = cmd_args
        .get("tab_kind")
        .or_else(|| cmd_args.get("kind"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    let kind_plugin = tab_kind_str.is_some_and(|k| {
        k.eq_ignore_ascii_case("plugin")
            || k.eq_ignore_ascii_case("plugins")
            || k.eq_ignore_ascii_case("fapp")
            || k.eq_ignore_ascii_case("offline")
            || k.eq_ignore_ascii_case("offline_plugin")
    });
    let kind_miniapp = tab_kind_str.is_some_and(|k| {
        k.eq_ignore_ascii_case("miniapp")
            || k.eq_ignore_ascii_case("miniapps")
            || k.eq_ignore_ascii_case("online")
            || k.eq_ignore_ascii_case("web")
            || k.eq_ignore_ascii_case("webapp")
    });
    let mode_offline = kind_plugin
        || launch_mode_str.is_some_and(|m| {
            m.eq_ignore_ascii_case("offline")
                || m.eq_ignore_ascii_case("offline_fapp")
                || m.eq_ignore_ascii_case("fapp")
                || m.eq_ignore_ascii_case("plugin")
        });
    let mode_online = kind_miniapp
        || launch_mode_str.is_some_and(|m| {
            m.eq_ignore_ascii_case("online")
                || m.eq_ignore_ascii_case("online_web")
                || m.eq_ignore_ascii_case("web")
                || m.eq_ignore_ascii_case("miniapp")
        });
    let sp_offline = start_param.is_some_and(
        crate::views::app_shell::local_miniapp_bridge::start_param_requests_offline,
    );
    let short_is_fapp_uri = is_fabushi_app_uri(short_name);
    let app_id_is_fapp_uri = cmd_app_id.is_some_and(is_fabushi_app_uri);
    let want_online = mode_online || offline_flag == Some(false);
    let explicit_offline_requested = !want_online
        && match explicit_offline_flag {
            Some(v) => {
                v || kind_plugin
                    || offline_flag == Some(true)
                    || short_is_fapp_uri
                    || app_id_is_fapp_uri
                    || sp_offline
            }
            None => {
                kind_plugin
                    || offline_flag == Some(true)
                    || (mode_offline && !explicit_app_id_flag)
                    || (prefer_offline_flag == Some(true) && !explicit_app_id_flag)
                    || short_is_fapp_uri
                    || app_id_is_fapp_uri
                    || sp_offline
            }
        };
    let want_offline = !want_online
        && (explicit_offline_requested
            || prefer_offline_flag == Some(true)
            || mode_offline
            || explicit_app_id_flag);
    (want_offline, explicit_offline_requested, want_online)
}

/// Resolves the caller's explicit tab placement policy (`open_in` + `target_tab_id`/`tab_id`)
/// from a WebMCP command's arguments. Defaults safely to `ReuseSameKindOrNew` so an online
/// Mini App and an offline `.fapp` Plugin NEVER accidentally overwrite each other.
pub(crate) fn resolve_webmcp_tab_policy(
    cmd_args: &serde_json::Value,
) -> crate::views::app_shell::shell_state::MiniAppTabOpenPolicy {
    use crate::views::app_shell::shell_state::MiniAppTabOpenPolicy;

    let target_tid = cmd_args
        .get("target_tab_id")
        .or_else(|| cmd_args.get("tab_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let open_in = cmd_args
        .get("open_in")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase);

    match open_in.as_deref() {
        Some("new_tab" | "new" | "new-tab") => MiniAppTabOpenPolicy::NewTab,
        Some("current_tab" | "current" | "replace" | "current-tab") => {
            MiniAppTabOpenPolicy::CurrentTab
        }
        Some("tab" | "specific_tab" | "specific-tab") => match target_tid {
            Some(tid) => MiniAppTabOpenPolicy::SpecificTab(tid),
            None => MiniAppTabOpenPolicy::ReuseSameKindOrNew,
        },
        _ => match target_tid {
            Some(tid) => MiniAppTabOpenPolicy::SpecificTab(tid),
            None => MiniAppTabOpenPolicy::ReuseSameKindOrNew,
        },
    }
}

fn preserve_cached_miniapp_capabilities(incoming: &mut [MiniAppEntry], existing: &[MiniAppEntry]) {
    if existing.is_empty() || incoming.is_empty() {
        return;
    }
    let prev_by_key: HashMap<String, &MiniAppEntry> = existing
        .iter()
        .map(|e| (miniapp_cache_key(&e.bot_username, &e.short_name), e))
        .collect();
    for entry in incoming.iter_mut() {
        let key = miniapp_cache_key(&entry.bot_username, &entry.short_name);
        if let Some(prev) = prev_by_key.get(&key) {
            if entry.capability_manifest.is_none() && prev.capability_manifest.is_some() {
                entry.capability_manifest = prev.capability_manifest.clone();
            }
            if entry.manifest_url.is_none() && prev.manifest_url.is_some() {
                entry.manifest_url = prev.manifest_url.clone();
            }
            if entry.discovered_tools.is_empty()
                && !prev.discovered_tools.is_empty()
                && entry.capabilities_updated_at <= prev.capabilities_updated_at
            {
                entry.discovered_tools = prev.discovered_tools.clone();
            }
            if entry.discovered_resources.is_empty()
                && !prev.discovered_resources.is_empty()
                && entry.capabilities_updated_at <= prev.capabilities_updated_at
            {
                entry.discovered_resources = prev.discovered_resources.clone();
            }
            if entry.capabilities_updated_at == 0 && prev.capabilities_updated_at > 0 {
                entry.capabilities_updated_at = prev.capabilities_updated_at;
            }
        }
    }
}

fn mini_app_entry_to_sidebar_item(
    app_entry: &MiniAppEntry,
    miniapps: &ShellMiniAppState,
) -> SidebarCatalogAppItem {
    let is_inst = app_entry.is_installed
        || miniapps
            .installed_miniapps
            .iter()
            .any(|i| i.app_id == app_entry.app_id);
    let is_mine = app_entry.created_by_nl
        || miniapps
            .my_bots
            .iter()
            .any(|b| b.bot_user_id == app_entry.bot_user_id);
    let icon_initials = if !app_entry.icon_emoji.trim().is_empty() {
        app_entry.icon_emoji.clone()
    } else {
        derive_initials(&app_entry.title)
    };
    let clean_un = app_entry
        .bot_username
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase();
    let is_verified = miniapps
        .bot_profiles_cache
        .get(&clean_un)
        .is_some_and(|p| p.bot.is_official)
        || miniapps
            .attach_menu_bots
            .iter()
            .chain(miniapps.my_bots.iter())
            .any(|b| b.bot_user_id == app_entry.bot_user_id && b.is_official);
    SidebarCatalogAppItem {
        bot_id: app_entry.bot_user_id.max(0) as u64,
        bot_username: app_entry.bot_username.clone(),
        title: app_entry.title.clone(),
        short_name: app_entry.short_name.clone(),
        description: app_entry.description.clone(),
        category: app_entry.category.clone(),
        icon_initials,
        avatar_color: peer_avatar_color(app_entry.bot_user_id.max(0) as u64),
        installs_count: app_entry.install_count.max(0) as u64,
        is_installed: is_inst,
        is_mine,
        webview_url: if app_entry.web_url.is_empty() {
            app_entry.gpui_uri()
        } else {
            app_entry.web_url.clone()
        },
        companion_chat_id: app_entry
            .direct_chat_id
            .filter(|&id| id > 0)
            .map(|id| id as u64),
        mau_count: app_entry.mau_count.max(0) as u64,
        is_verified,
    }
}

fn build_sidebar_catalog_items(miniapps: &ShellMiniAppState) -> Vec<SidebarCatalogAppItem> {
    miniapps
        .catalog_miniapps
        .iter()
        .map(|app_entry| mini_app_entry_to_sidebar_item(app_entry, miniapps))
        .collect()
}

fn build_sidebar_recent_items(miniapps: &ShellMiniAppState) -> Vec<SidebarCatalogAppItem> {
    miniapps
        .recent_mini_apps
        .iter()
        .map(|app_entry| mini_app_entry_to_sidebar_item(app_entry, miniapps))
        .collect()
}

fn build_bot_main_app_uris(shell: &AppShell) -> HashMap<u64, String> {
    let mut map = HashMap::new();
    for (&cid, rc) in &shell.session_sync.rich_chats_by_id {
        if !rc.is_bot || rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3) {
            continue;
        }
        let peer_uid = rc
            .peer_user_id
            .or_else(|| shell.session_sync.chat_peer_user_ids.get(&cid).copied());
        let rc_un = rc
            .peer_username
            .as_deref()
            .or(rc.username.as_deref())
            .unwrap_or("")
            .trim()
            .trim_start_matches('@');
        if rc_un.eq_ignore_ascii_case("BotFather") || peer_uid == Some(BOTFATHER_USER_ID as u64) {
            continue;
        }
        let prof_key = rc_un.to_ascii_lowercase();
        let cached_prof = if prof_key.is_empty() {
            None
        } else {
            shell.miniapps.bot_profiles_cache.get(&prof_key)
        };
        let bot_reg = shell
            .miniapps
            .attach_menu_bots
            .iter()
            .chain(shell.miniapps.my_bots.iter())
            .find(|b| {
                peer_uid.is_some_and(|p| b.bot_user_id == p as i64)
                    || (!rc_un.is_empty() && b.username.eq_ignore_ascii_case(rc_un))
            });
        let main_app = cached_prof.and_then(|p| p.main_app.as_ref()).or_else(|| {
            shell
                .miniapps
                .recent_mini_apps
                .iter()
                .chain(shell.miniapps.installed_miniapps.iter())
                .chain(shell.miniapps.catalog_miniapps.iter())
                .find(|a| {
                    (a.is_main_app || a.direct_chat_id == Some(cid as i64))
                        && (peer_uid.is_some_and(|p| a.bot_user_id == p as i64)
                            || (!rc_un.is_empty() && a.bot_username.eq_ignore_ascii_case(rc_un)))
                })
        });
        let uri = if let Some(app) = main_app {
            Some(app.gpui_uri())
        } else if let Some(reg) = bot_reg {
            if reg.has_main_app && !reg.main_app_short_name.trim().is_empty() {
                Some(format!(
                    "gpui-miniapp://{}/{}",
                    reg.username.trim_start_matches('@'),
                    reg.main_app_short_name.trim()
                ))
            } else if reg.menu_button_type.eq_ignore_ascii_case("web_app")
                && !reg.menu_button_url.trim().is_empty()
            {
                Some(reg.menu_button_url.clone())
            } else {
                None
            }
        } else if let Some(url) = rc
            .menu_button_url
            .as_deref()
            .filter(|u| !u.trim().is_empty() && rc.has_mini_app)
        {
            Some(url.to_string())
        } else {
            None
        };
        if let Some(u) = uri {
            map.insert(cid, u);
        }
    }
    map
}

/// Resolves the canonical `peer_types::*` mask for the active chat so `chat_type == 4` (Bot DM)
/// is never misclassified as `GROUP` (1 = group, 2 = supergroup, 3 = channel, 4 = bot DM).
pub fn resolve_composer_peer_type_mask(
    is_channel: bool,
    is_group: bool,
    chat_type: u8,
    is_bot: bool,
    sb_is_bot: bool,
) -> u8 {
    if is_channel || chat_type == 3 {
        peer_types::BROADCAST
    } else if is_group || matches!(chat_type, 1 | 2) {
        peer_types::GROUP
    } else if is_bot || sb_is_bot || chat_type == 4 {
        peer_types::BOT
    } else {
        peer_types::USER
    }
}

pub fn build_attach_mini_apps(miniapps: &ShellMiniAppState) -> Vec<ComposerAttachMiniApp> {
    // Only explicitly attach-menu-authorized online bot Mini Apps belong in attach-menu data.
    // Offline `.fapp` plugins (`fabushi-app://`) and standalone `hostedUrl` web apps (empty
    // `bot_username`) live in NavRail / App Store / right-sidebar tabs instead.
    let attach_bots_by_id: HashMap<i64, &BotRegistryEntry> = miniapps
        .attach_menu_bots
        .iter()
        .filter(|b| b.allow_attach_menu && b.bot_user_id > 0)
        .map(|b| (b.bot_user_id, b))
        .collect();
    let attach_bots_by_username: HashMap<String, &BotRegistryEntry> = miniapps
        .attach_menu_bots
        .iter()
        .filter(|b| b.allow_attach_menu && !b.username.trim().is_empty())
        .map(|b| {
            (
                b.username.trim().trim_start_matches('@').to_ascii_lowercase(),
                b,
            )
        })
        .collect();

    let mut list: Vec<(&MiniAppEntry, &BotRegistryEntry)> = Vec::new();
    let mut seen_app_ids: HashSet<String> = HashSet::new();
    let mut seen_bot_short: HashSet<(String, String)> = HashSet::new();

    for app in miniapps
        .installed_miniapps
        .iter()
        .chain(miniapps.catalog_miniapps.iter().filter(|a| a.is_installed))
    {
        if is_fabushi_app_uri(&app.web_url) {
            continue;
        }
        let bot_un = app
            .bot_username
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let short = app.short_name.trim().to_ascii_lowercase();
        if bot_un.is_empty() || short.is_empty() {
            continue;
        }
        let Some(authorized_bot) = attach_bots_by_id
            .get(&app.bot_user_id)
            .copied()
            .or_else(|| attach_bots_by_username.get(&bot_un).copied())
        else {
            continue;
        };
        let app_id_key = app.app_id.trim().to_ascii_lowercase();
        let canonical_short = if bot_un == "fabushi_bot"
            && (short == "global-dharma" || short == "app")
        {
            "fabushi".to_string()
        } else {
            short
        };
        if (!app_id_key.is_empty() && !seen_app_ids.insert(app_id_key))
            || !seen_bot_short.insert((bot_un, canonical_short))
        {
            continue;
        }
        list.push((app, authorized_bot));
    }

    list.into_iter()
        .map(|(app, authorized_bot)| {
            let effective_peer_types = if !app.peer_types.is_empty() {
                app.peer_types.as_slice()
            } else {
                authorized_bot.attach_peer_types.as_slice()
            };
            let mut mask = peer_types_mask_from_strings(effective_peer_types);
            if mask == 0 {
                mask =
                    peer_types::USER | peer_types::BOT | peer_types::GROUP | peer_types::BROADCAST;
            }
            ComposerAttachMiniApp {
                bot_id: app.bot_user_id.max(0) as u64,
                title: app.title.clone(),
                short_name: app.short_name.clone(),
                bot_username: app.bot_username.clone(),
                webview_url: if app.web_url.is_empty() {
                    app.gpui_uri()
                } else {
                    app.web_url.clone()
                },
                peer_types_mask: mask,
                icon_color: peer_avatar_color(app.bot_user_id.max(0) as u64),
            }
        })
        .collect()
}

fn clear_bot_composer_and_inspector(
    shell: &mut AppShell,
    attach_apps: Vec<ComposerAttachMiniApp>,
    peer_mask: u8,
    cx: &mut Context<AppShell>,
) {
    shell.composer.update(cx, |comp, c_cx| {
        comp.set_attach_mini_apps(attach_apps, peer_mask);
        comp.clear_bot_menu(Some(c_cx));
        comp.clear_bot_slash_commands();
        comp.set_hermes_slash_enabled(false);
        c_cx.notify();
    });
    shell.inspector.update(cx, |insp, insp_cx| {
        insp.set_active_fabushi_bot(None);
        insp.sync_bot_details(false, 0, String::new(), Vec::new(), None, None, false);
        insp.sync_bot_profile_extra(0, false, String::new(), false, false, false, false, false);
        insp_cx.notify();
    });
    shell.stage.update(cx, |st, st_cx| {
        st.set_bot_prestart_state(None, false, false);
        st_cx.notify();
    });
}

fn activate_chats_workspace(shell: &mut AppShell, cx: &mut Context<AppShell>) {
    shell.clear_ime_and_blur_content_hub_for_transition(true, cx);
    shell.cleanup_settings_panel_if_active(cx);
    shell.leave_browser_panel_if_active(cx);
    shell.leave_community_panel_if_active(cx);
    shell.active_panel = ActiveWorkspacePanel::Chats;
    shell.sync_nav_rail_destination_silent(NavDestination::Chats, cx);
    shell.main_menu_drawer.update(cx, |m, m_cx| {
        m.close();
        m_cx.notify();
    });
    shell.sync_apple_sidebar_to_active_panel(cx);
}

impl AppShell {
    /// Fetches catalog, installed Mini-Apps, attach-menu bots, and owned bots from backend.
    pub fn refresh_miniapps_catalog(&mut self, query: Option<String>, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let q_trimmed = query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let catalog_res = fence
                .client
                .list_mini_apps_with_token(
                    &fence.token,
                    fence.client_epoch,
                    q_trimmed.as_deref(),
                    None,
                )
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let installed_res = fence
                .client
                .list_installed_mini_apps_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let recent_res = fence
                .client
                .list_recent_mini_apps_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let attach_res = fence
                .client
                .list_attach_menu_bots_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let my_bots_res = fence
                .client
                .list_my_bots_with_token(&fence.token, fence.client_epoch)
                .await;
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let fabushi_res = fence
                .client
                .list_fabushi_bots_with_token(&fence.token, fence.client_epoch)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(mut cat) = catalog_res {
                    preserve_cached_miniapp_capabilities(
                        &mut cat,
                        &shell.miniapps.catalog_miniapps,
                    );
                    shell.miniapps.catalog_miniapps = cat;
                }
                if let Ok(mut inst) = installed_res {
                    preserve_cached_miniapp_capabilities(
                        &mut inst,
                        &shell.miniapps.installed_miniapps,
                    );
                    shell.miniapps.installed_miniapps = inst;
                }
                if let Ok(mut rec) = recent_res {
                    preserve_cached_miniapp_capabilities(
                        &mut rec,
                        &shell.miniapps.recent_mini_apps,
                    );
                    shell.miniapps.recent_mini_apps = rec;
                }
                if let Ok(att) = attach_res {
                    shell.miniapps.attach_menu_bots = att;
                }
                if let Ok(mine) = my_bots_res {
                    shell.miniapps.my_bots = mine;
                }
                if let Ok(mut fb) = fabushi_res {
                    shell.apply_bot_avatar_overrides_to_fabushi_bots(&mut fb);
                    shell.miniapps.fabushi_bots = fb;
                }
                shell.sync_fapp_contributions(cx);
                let mapped = build_sidebar_catalog_items(&shell.miniapps);
                let mapped_recent = build_sidebar_recent_items(&shell.miniapps);
                let main_app_uris = build_bot_main_app_uris(shell);
                shell.sidebar.update(cx, |sb, sb_cx| {
                    sb.set_catalog_mini_apps(mapped);
                    sb.set_recent_mini_apps(mapped_recent);
                    sb.set_bot_main_app_uris(main_app_uris);
                    sb_cx.notify();
                });
                shell.sync_composer_and_inspector_miniapp_state(cx);
                shell.sync_fabushi_bots_to_views(cx);
                shell.sync_active_bot_execution_hud_to_stage(cx);
                shell.sync_desktop_platform_im_identities(cx);
                shell.sync_local_miniapp_bridge_snapshot(cx);
                if shell.community_workspace.is_some() {
                    shell.sync_community_identities(cx);
                } else {
                    shell.background_sync_community_identities_for_bots(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Resolves the direct Fabushi Bot user id for the currently selected chat (returns `None` in groups/non-bot DMs).
    pub fn active_chat_bot_id(&self, cx: &gpui::App) -> Option<u64> {
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        )?;
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&active_chat) {
            if rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3) {
                return None;
            }
            if rc.is_bot {
                if let Some(pid) = rc.peer_user_id.filter(|&p| p > 0) {
                    return Some(pid);
                }
            }
        }
        if let Some(fb) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.companion_chat_id == Some(active_chat as i64))
        {
            if fb.bot_user_id > 0 {
                return Some(fb.bot_user_id as u64);
            }
        }
        if self.sidebar.read(cx).bot_ids.contains(&active_chat) {
            return self
                .session_sync
                .chat_peer_user_ids
                .get(&active_chat)
                .copied()
                .filter(|&p| p > 0);
        }
        None
    }

    /// Propagates cached Fabushi Bot geometric visuals, canonical display names, and active Stage/Inspector metadata.
    pub fn sync_fabushi_bots_to_views(&mut self, cx: &mut Context<Self>) {
        self.sync_desktop_platform_im_identities(cx);
        let mut visuals: std::collections::HashMap<u64, (String, u32)> =
            std::collections::HashMap::new();
        let mut grok_visuals: std::collections::HashMap<
            u64,
            crate::views::chat_sidebar::BotGrokAvatarVisual,
        > = std::collections::HashMap::new();
        let mut bot_names: std::collections::HashMap<u64, (String, String, Option<u32>)> =
            std::collections::HashMap::new();
        let mut companion_cids: Vec<u64> = Vec::new();
        for fb in &self.miniapps.fabushi_bots {
            let color_opt = crate::components::avatar::parse_fabushi_hex_color(&fb.avatar_color);
            let color = color_opt.unwrap_or(self.theme_state.palette.accent);
            let pair = (fb.avatar_shape.clone(), color);
            let grok = crate::views::chat_sidebar::BotGrokAvatarVisual {
                agent_id: fb.agent_id.clone(),
                shape: fb.avatar_shape.clone(),
                color: fb.avatar_color.clone(),
                execution_state: fb.execution_state.clone(),
            };
            let trimmed_name = fb.display_name.trim();
            let name_tuple = (!trimmed_name.is_empty()).then(|| {
                let derived = derive_initials(trimmed_name);
                let init = if derived.is_empty() {
                    "AI".to_string()
                } else {
                    derived
                };
                (trimmed_name.to_string(), init, color_opt)
            });
            let mut matched_cids: Vec<u64> = Vec::new();
            if let Some(cid) = fb.companion_chat_id.filter(|&c| c > 0) {
                matched_cids.push(cid as u64);
            }
            if fb.bot_user_id > 0 {
                let bot_uid = fb.bot_user_id as u64;
                for (&cid, &peer_uid) in &self.session_sync.chat_peer_user_ids {
                    if peer_uid == bot_uid {
                        let is_direct = self
                            .session_sync
                            .rich_chats_by_id
                            .get(&cid)
                            .map(|rc| {
                                !rc.is_group
                                    && !rc.is_channel
                                    && !matches!(rc.chat_type, 1 | 2 | 3 | 5)
                            })
                            .unwrap_or(true);
                        if is_direct && !matched_cids.contains(&cid) {
                            matched_cids.push(cid);
                        }
                    }
                }
                let fb_un = fb.username.trim().trim_start_matches('@');
                for (&cid, rc) in &self.session_sync.rich_chats_by_id {
                    let is_direct_bot = rc.is_bot
                        && !rc.is_group
                        && !rc.is_channel
                        && !matches!(rc.chat_type, 1 | 2 | 3 | 5);
                    let matches_uid = rc.peer_user_id == Some(bot_uid);
                    let matches_un = !fb_un.is_empty()
                        && rc
                            .peer_username
                            .as_deref()
                            .or(rc.username.as_deref())
                            .map(|u| u.trim().trim_start_matches('@'))
                            .is_some_and(|u| u.eq_ignore_ascii_case(fb_un));
                    if is_direct_bot && (matches_uid || matches_un) && !matched_cids.contains(&cid)
                    {
                        matched_cids.push(cid);
                    }
                }
            }
            for cid in matched_cids {
                visuals.insert(cid, pair.clone());
                grok_visuals.insert(cid, grok.clone());
                companion_cids.push(cid);
                if let Some(ref nt) = name_tuple {
                    bot_names.insert(cid, nt.clone());
                }
            }
        }
        for (&cid, (name, _, _)) in &bot_names {
            if let Some(rc) = self.session_sync.rich_chats_by_id.get_mut(&cid) {
                if let Some(canonical) = Self::resolve_canonical_bot_chat_title(
                    cid,
                    &rc.title,
                    rc.peer_display_name.as_deref(),
                    Some(name.as_str()),
                ) {
                    if rc.title != canonical || rc.peer_display_name.as_deref() != Some(canonical.as_str()) {
                        rc.title = canonical.clone();
                        rc.peer_display_name = Some(canonical.clone());
                        self.client.local_store.upsert_cached_rich_chat(rc.clone());
                        self.client
                            .local_store
                            .update_cached_dialog_title(cid, canonical);
                    }
                }
            }
        }
        self.sidebar.update(cx, |sb, sb_cx| {
            for (cid, vis) in visuals {
                sb.bot_fabushi_visuals.insert(cid, vis);
            }
            for (cid, grok) in grok_visuals {
                sb.bot_grok_avatars.insert(cid, grok);
            }
            for cid in companion_cids {
                sb.bot_ids.insert(cid);
            }
            for dlg in &mut sb.dialogs {
                if let Some((name, init, color_opt)) = bot_names.get(&dlg.id) {
                    if let Some(canonical) = Self::resolve_canonical_bot_chat_title(
                        dlg.id,
                        &dlg.peer_name,
                        None,
                        Some(name.as_str()),
                    ) {
                        if dlg.peer_name != canonical {
                            dlg.peer_name = canonical;
                            dlg.avatar_initials = init.clone();
                        }
                        if let Some(rgb) = color_opt {
                            dlg.avatar_color = *rgb;
                        }
                    }
                }
            }
            sb_cx.notify();
        });

        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let active_bot_uid = self.active_chat_bot_id(cx);
        let active_fab: Option<FabushiBotSummaryDto> = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|fb| {
                (active_chat.is_some() && fb.companion_chat_id == active_chat.map(|c| c as i64))
                    || (active_bot_uid.is_some()
                        && fb.bot_user_id > 0
                        && Some(fb.bot_user_id as u64) == active_bot_uid)
            })
            .cloned();
        self.stage.update(cx, |st, st_cx| {
            if active_fab.is_some() {
                st.is_bot_chat = true;
            }
            st.set_active_fabushi_bot(active_fab.clone());
            st_cx.notify();
        });
        self.inspector.update(cx, |insp, insp_cx| {
            insp.set_active_fabushi_bot(active_fab);
            insp_cx.notify();
        });
        self.sync_model_picker_to_stage(cx);
        self.refresh_active_bot_fusion_snapshot(cx);
        self.sync_editorial_bot_identities(cx);
    }

    /// Synchronizes attach-menu apps, per-bot `/` commands, bot menu button, Stage pre-start card,
    /// and Inspector extra fields from cached bot registry and `BotPublicProfileDto`.
    pub fn sync_composer_and_inspector_miniapp_state(&mut self, cx: &mut Context<Self>) {
        let lang = self.active_lang_id().to_string();
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let attach_apps = build_attach_mini_apps(&self.miniapps);
        let prestart_opt = if active_chat.is_none() {
            self.miniapps.pending_prestart_bot.clone()
        } else {
            None
        };

        if active_chat.is_none() && prestart_opt.is_none() {
            clear_bot_composer_and_inspector(
                self,
                attach_apps,
                peer_types::USER | peer_types::BOT,
                cx,
            );
            return;
        }

        let (peer_mask, rc_opt, sb_is_bot, peer_uid, rc_username) = if let Some(cid) = active_chat {
            let rc_opt = self.session_sync.rich_chats_by_id.get(&cid).cloned();
            let sb_is_bot = self.sidebar.read(cx).bot_ids.contains(&cid);
            let peer_mask = if let Some(ref rc) = rc_opt {
                resolve_composer_peer_type_mask(
                    rc.is_channel,
                    rc.is_group,
                    rc.chat_type,
                    rc.is_bot,
                    sb_is_bot,
                )
            } else if sb_is_bot {
                peer_types::BOT
            } else {
                peer_types::USER
            };
            let is_bot_chat = peer_mask == peer_types::BOT;
            if !is_bot_chat {
                clear_bot_composer_and_inspector(self, attach_apps, peer_mask, cx);
                if peer_mask == peer_types::GROUP {
                    let group_slash_items = self.collect_group_bot_slash_commands(cid, &lang);
                    if !group_slash_items.is_empty() {
                        self.composer.update(cx, |comp, c_cx| {
                            comp.append_bot_username_on_slash = true;
                            comp.set_bot_slash_commands(group_slash_items);
                            c_cx.notify();
                        });
                    }
                }
                return;
            }
            let peer_uid = rc_opt
                .as_ref()
                .and_then(|rc| rc.peer_user_id)
                .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied())
                .unwrap_or(0);
            let rc_username = rc_opt
                .as_ref()
                .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                .unwrap_or("")
                .trim()
                .trim_start_matches('@')
                .to_string();
            (peer_mask, rc_opt, sb_is_bot, peer_uid, rc_username)
        } else if let Some(ref pre) = prestart_opt {
            (
                peer_types::BOT,
                None,
                true,
                pre.bot_id,
                pre.bot_username.trim().trim_start_matches('@').to_string(),
            )
        } else {
            return;
        };
        let _ = sb_is_bot;

        let cached_profile: Option<&BotPublicProfileDto> = if !rc_username.is_empty() {
            self.miniapps
                .bot_profiles_cache
                .get(&rc_username.to_ascii_lowercase())
        } else {
            None
        }
        .or_else(|| {
            if peer_uid > 0 {
                self.miniapps
                    .bot_profiles_cache
                    .values()
                    .find(|p| p.bot.bot_user_id == peer_uid as i64)
            } else {
                None
            }
        });

        let bot_reg: Option<&BotRegistryEntry> = self
            .miniapps
            .attach_menu_bots
            .iter()
            .chain(self.miniapps.my_bots.iter())
            .find(|b| {
                (peer_uid > 0 && b.bot_user_id == peer_uid as i64)
                    || (!rc_username.is_empty() && b.username.eq_ignore_ascii_case(&rc_username))
            });
        let bot_reg_or_prof: Option<&BotRegistryEntry> = cached_profile.map(|p| &p.bot).or(bot_reg);

        let matched_app: Option<&MiniAppEntry> = cached_profile
            .and_then(|p| p.main_app.as_ref().or_else(|| p.apps.first()))
            .or_else(|| {
                self.miniapps
                    .installed_miniapps
                    .iter()
                    .chain(self.miniapps.catalog_miniapps.iter())
                    .chain(self.miniapps.recent_mini_apps.iter())
                    .find(|a| {
                        active_chat.is_some_and(|cid| a.direct_chat_id == Some(cid as i64))
                            || (peer_uid > 0 && a.bot_user_id == peer_uid as i64)
                            || (!rc_username.is_empty()
                                && a.bot_username.eq_ignore_ascii_case(&rc_username))
                    })
            });

        let bot_username = if !rc_username.is_empty() {
            rc_username.clone()
        } else if let Some(b) = bot_reg_or_prof {
            b.username.clone()
        } else if let Some(a) = matched_app {
            a.bot_username.clone()
        } else {
            String::new()
        };
        let bot_id = if peer_uid > 0 {
            peer_uid
        } else if let Some(b) = bot_reg_or_prof {
            b.bot_user_id.max(0) as u64
        } else if let Some(a) = matched_app {
            a.bot_user_id.max(0) as u64
        } else {
            active_chat.unwrap_or(0)
        };
        let bot_display_name = prestart_opt
            .as_ref()
            .map(|p| p.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                bot_reg_or_prof
                    .map(|b| b.display_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                rc_opt
                    .as_ref()
                    .and_then(|rc| {
                        rc.peer_display_name
                            .clone()
                            .or_else(|| Some(rc.title.clone()))
                    })
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| bot_username.clone());

        let is_botfather =
            bot_username.eq_ignore_ascii_case("BotFather") || bot_id == BOTFATHER_USER_ID as u64;
        let viewer_uid = self.session_sync.user_id;
        let is_viewer_owner_fabushi = !is_botfather
            && (self.miniapps.fabushi_bots.iter().any(|fb| {
                (bot_id > 0 && fb.bot_user_id == bot_id as i64)
                    || (!bot_username.is_empty() && fb.username.eq_ignore_ascii_case(&bot_username))
                    || active_chat.is_some_and(|cid| fb.companion_chat_id == Some(cid as i64))
            }) || bot_reg_or_prof.is_some_and(|b| {
                b.is_fabushi_bot && viewer_uid.is_some_and(|u| b.owner_user_id == u as i64)
            }));
        let is_viewer_owner = !is_botfather
            && (is_viewer_owner_fabushi
                || bot_reg_or_prof
                    .is_some_and(|b| viewer_uid.is_some_and(|u| b.owner_user_id == u as i64)));
        let is_coding_agent_bot = self.miniapps.fabushi_bots.iter().any(|fb| {
            fb.coding_agent.is_some()
                && ((bot_id > 0 && fb.bot_user_id == bot_id as i64)
                    || (!bot_username.is_empty()
                        && fb.username.eq_ignore_ascii_case(&bot_username))
                    || active_chat.is_some_and(|cid| fb.companion_chat_id == Some(cid as i64)))
        }) || bot_reg_or_prof.is_some_and(|b| b.coding_agent.is_some());

        // Strict menu button rule: ONLY activate when menu_button_type == "web_app" or explicit URL is set.
        let menu_type = bot_reg_or_prof
            .map(|b| b.menu_button_type.as_str())
            .unwrap_or("");
        let explicit_menu_url = bot_reg_or_prof
            .map(|b| b.menu_button_url.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                rc_opt
                    .as_ref()
                    .and_then(|rc| rc.menu_button_url.as_deref())
                    .filter(|s| !s.trim().is_empty())
            })
            .map(str::to_string);
        let has_web_app_menu =
            menu_type.eq_ignore_ascii_case("web_app") || explicit_menu_url.is_some();
        let exact_menu_text = bot_reg_or_prof
            .map(|b| b.menu_button_text.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                rc_opt
                    .as_ref()
                    .and_then(|rc| rc.menu_button_text.as_deref())
                    .filter(|s| !s.trim().is_empty())
            })
            .map(str::to_string);

        // Strict per-bot commands list.
        let commands: Vec<(String, String)> = bot_reg_or_prof
            .map(|b| {
                b.commands
                    .iter()
                    .map(|c| (c.command.clone(), c.description.clone()))
                    .collect()
            })
            .filter(|v: &Vec<(String, String)>| !v.is_empty())
            .unwrap_or_else(|| {
                if is_botfather {
                    vec![
                        (
                            "newbot".into(),
                            tr_str(&lang, "创建新机器人", "Create a new bot").into(),
                        ),
                        (
                            "newapp".into(),
                            tr_str(&lang, "创建小程序", "Create a Mini App").into(),
                        ),
                        (
                            "mybots".into(),
                            tr_str(&lang, "管理我的机器人", "Manage my bots").into(),
                        ),
                        (
                            "myapps".into(),
                            tr_str(&lang, "管理我的小程序", "Manage my apps").into(),
                        ),
                    ]
                } else if bot_id
                    == gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USER_ID as u64
                    || bot_username.eq_ignore_ascii_case(
                        gpui_telegram_proto::creations::CREATOR_STUDIO_BOT_USERNAME,
                    )
                {
                    vec![
                        (
                            "newbook".into(),
                            tr_str(&lang, "创作图书并保存到云端", "Create a cloud book").into(),
                        ),
                        (
                            "newmusic".into(),
                            tr_str(&lang, "创作音乐并保存到云端", "Create a cloud music track")
                                .into(),
                        ),
                        (
                            "newgame".into(),
                            tr_str(
                                &lang,
                                "创作小游戏并保存到云端",
                                "Create a playable cloud game",
                            )
                            .into(),
                        ),
                        (
                            "mycreations".into(),
                            tr_str(&lang, "查看我的云端作品", "List my cloud creations").into(),
                        ),
                        (
                            "editwork".into(),
                            tr_str(&lang, "编辑已有云端作品", "Edit an existing creation").into(),
                        ),
                        (
                            "submitwork".into(),
                            tr_str(&lang, "提交作品审核上架", "Submit creation for review").into(),
                        ),
                        (
                            "recommend".into(),
                            tr_str(&lang, "推荐公开上架内容", "Recommend published creations")
                                .into(),
                        ),
                        (
                            "help".into(),
                            tr_str(&lang, "查看创作工作室帮助", "Creator Studio help").into(),
                        ),
                    ]
                } else {
                    Vec::new()
                }
            });
        let bot_initials = {
            let i = derive_initials(&bot_display_name);
            if i.is_empty() { "BT".to_string() } else { i }
        };
        let bot_color = peer_avatar_color(if bot_id > 0 {
            bot_id
        } else {
            active_chat.unwrap_or(1)
        });
        let slash_items: Vec<BotSlashCommandItem> = commands
            .iter()
            .filter_map(|(cmd, desc)| {
                let clean = cmd.trim().trim_start_matches('/').to_string();
                if clean.is_empty() {
                    None
                } else {
                    Some(BotSlashCommandItem {
                        command: clean,
                        description: desc.clone(),
                        bot_username: bot_username.clone(),
                        avatar_initials: bot_initials.clone(),
                        avatar_color: bot_color,
                    })
                }
            })
            .collect();

        let show_commands_menu = !has_web_app_menu && menu_type.eq_ignore_ascii_case("commands");

        self.composer.update(cx, |comp, c_cx| {
            comp.append_bot_username_on_slash = false;
            comp.set_attach_mini_apps(attach_apps, peer_mask);
            comp.set_bot_slash_commands(slash_items);
            comp.set_hermes_slash_enabled(is_viewer_owner_fabushi && !is_coding_agent_bot);
            if has_web_app_menu {
                let btn_url = explicit_menu_url
                    .clone()
                    .or_else(|| {
                        cached_profile
                            .and_then(|p| p.main_app.as_ref())
                            .map(|a| a.gpui_uri())
                    })
                    .or_else(|| matched_app.map(|a| a.gpui_uri()))
                    .unwrap_or_else(|| format!("gpui-miniapp://{bot_username}/app"));
                let btn_label = exact_menu_text
                    .clone()
                    .or_else(|| {
                        if menu_type.eq_ignore_ascii_case("web_app") {
                            matched_app.map(|a| a.title.clone())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_else(|| tr_str(&lang, "打开", "Open").to_string());
                comp.sync_bot_menu_with_cx(bot_id, bot_username.clone(), btn_label, btn_url, c_cx);
            } else if show_commands_menu {
                let cmd_label = exact_menu_text
                    .clone()
                    .unwrap_or_else(|| tr_str(&lang, "菜单", "Menu").to_string());
                comp.sync_bot_commands_menu_with_cx(bot_id, bot_username.clone(), cmd_label, c_cx);
            } else {
                comp.clear_bot_menu(Some(c_cx));
            }
            c_cx.notify();
        });

        let persona_prompt = if is_viewer_owner_fabushi {
            bot_reg_or_prof
                .map(|b| b.ai_persona.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let in_attach = matched_app.is_some_and(|a| {
            a.is_installed
                || self
                    .miniapps
                    .installed_miniapps
                    .iter()
                    .any(|i| i.app_id == a.app_id)
        });
        let main_app_uri = cached_profile
            .and_then(|p| p.main_app.as_ref())
            .map(|a| a.gpui_uri())
            .or_else(|| {
                bot_reg_or_prof
                    .filter(|b| b.has_main_app && !b.main_app_short_name.trim().is_empty())
                    .map(|b| {
                        format!(
                            "gpui-miniapp://{}/{}",
                            b.username.trim_start_matches('@'),
                            b.main_app_short_name.trim()
                        )
                    })
            })
            .or(explicit_menu_url.clone())
            .or_else(|| matched_app.map(|a| a.gpui_uri()));
        let app_title = matched_app
            .map(|a| a.title.clone())
            .or_else(|| exact_menu_text.clone());

        let mau_count = bot_reg_or_prof
            .map(|b| b.mau_count)
            .filter(|&c| c > 0)
            .or_else(|| matched_app.map(|a| a.mau_count))
            .unwrap_or(0);
        let has_main_app = cached_profile.is_some_and(|p| p.main_app.is_some())
            || bot_reg_or_prof.is_some_and(|b| b.has_main_app)
            || has_web_app_menu;
        let privacy_policy_url = bot_reg_or_prof
            .map(|b| b.privacy_policy_url.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| matched_app.map(|a| a.privacy_policy_url.clone()))
            .unwrap_or_default();
        let has_settings = bot_reg_or_prof.is_some_and(|b| b.has_settings);
        let can_join_groups = bot_reg_or_prof.is_some_and(|b| b.can_join_groups);
        let is_verified = bot_reg_or_prof.is_some_and(|b| b.is_official);
        let is_blocked = cached_profile
            .map(|p| p.is_blocked)
            .or_else(|| bot_reg_or_prof.map(|b| b.is_blocked_by_viewer))
            .or_else(|| rc_opt.as_ref().map(|rc| rc.is_blocked))
            .unwrap_or(false);

        let active_fab: Option<FabushiBotSummaryDto> = if is_viewer_owner_fabushi {
            self.miniapps
                .fabushi_bots
                .iter()
                .find(|fb| {
                    (bot_id > 0 && fb.bot_user_id == bot_id as i64)
                        || (!bot_username.is_empty()
                            && fb.username.eq_ignore_ascii_case(&bot_username))
                        || active_chat.is_some_and(|cid| fb.companion_chat_id == Some(cid as i64))
                })
                .cloned()
        } else {
            None
        };

        self.inspector.update(cx, |insp, insp_cx| {
            if !is_viewer_owner_fabushi {
                insp.set_active_fabushi_bot(None);
            } else if active_fab.is_some()
                || insp
                    .active_fabushi_bot
                    .as_ref()
                    .is_some_and(|b| bot_id > 0 && b.bot_user_id != bot_id as i64)
            {
                insp.set_active_fabushi_bot(active_fab.clone());
            }
            insp.sync_bot_details(
                true,
                bot_id,
                persona_prompt,
                commands,
                app_title,
                main_app_uri,
                in_attach,
            );
            insp.sync_bot_profile_extra(
                mau_count,
                has_main_app,
                privacy_policy_url,
                has_settings,
                can_join_groups,
                is_viewer_owner,
                is_verified,
                is_blocked,
            );
            insp_cx.notify();
        });

        let desc_text = prestart_opt
            .as_ref()
            .map(|p| p.description.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                bot_reg_or_prof
                    .map(|b| b.description.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                rc_opt
                    .as_ref()
                    .and_then(|rc| rc.peer_bio.clone())
                    .filter(|s| !s.trim().is_empty())
            });
        let stage_has_msgs = !self.stage.read(cx).messages.is_empty();
        let has_composer_draft = !self.composer.read(cx).text().trim().is_empty();
        let is_prestart = prestart_opt.is_some();
        let show_start_bar = is_prestart
            || (!stage_has_msgs
                && !has_composer_draft
                && cached_profile.is_some_and(|p| !p.has_started_chat));
        let desc_card = if show_start_bar || !stage_has_msgs {
            desc_text
        } else {
            None
        };
        self.stage.update(cx, |st, st_cx| {
            st.set_bot_prestart_state(desc_card, show_start_bar, is_viewer_owner_fabushi);
            st_cx.notify();
        });
        self.sync_model_picker_to_stage(cx);
    }

    /// Selects an existing dialog or inserts a provisional row before loading the stage.
    pub fn open_or_select_chat(
        &mut self,
        chat_id: u64,
        title_hint: Option<String>,
        is_bot: bool,
        cx: &mut Context<Self>,
    ) {
        let matched_fabushi_visual = if is_bot {
            self.miniapps
                .fabushi_bots
                .iter()
                .find(|fb| {
                    fb.companion_chat_id == Some(chat_id as i64)
                        || (fb.bot_user_id > 0 && fb.bot_user_id as u64 == chat_id)
                        || title_hint.as_deref().is_some_and(|t| {
                            !t.trim().is_empty() && fb.display_name.eq_ignore_ascii_case(t.trim())
                        })
                })
                .map(|fb| {
                    (
                        fb.agent_id.clone(),
                        fb.avatar_shape.clone(),
                        fb.avatar_color.clone(),
                    )
                })
        } else {
            None
        };
        let mut inserted_new = false;
        let sel_rev = self.sidebar.update(cx, |sb, sb_cx| {
            if !sb.dialogs.iter().any(|d| d.id == chat_id) {
                let peer_name = title_hint
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Chat #{chat_id}"));
                if is_bot {
                    let (aid, shape, color) = matched_fabushi_visual.clone().unwrap_or_else(|| {
                        (
                            format!("bot-{chat_id}"),
                            "plush:cercle".to_string(),
                            "#3b93f0".to_string(),
                        )
                    });
                    sb.append_plush_bot_dialog(chat_id, &peer_name, &aid, &shape, &color);
                } else {
                    let init = derive_initials(&peer_name);
                    sb.dialogs.insert(
                        0,
                        DialogItemModel {
                            id: chat_id,
                            peer_name,
                            avatar_initials: if init.is_empty() { "TG".into() } else { init },
                            avatar_color: peer_avatar_color(chat_id),
                            last_message: String::new(),
                            timestamp: "刚刚".to_string(),
                            unread_count: 0,
                            is_muted: false,
                            is_pinned: false,
                            is_online: false,
                            typing_indicator: None,
                            delivery_status: DialogDeliveryStatus::Read,
                            folder: "All".to_string(),
                        },
                    );
                }
                inserted_new = true;
            }
            if is_bot {
                sb.bot_ids.insert(chat_id);
            }
            sb.active_folder = "All".to_string();
            sb.search_focused = false;
            sb.is_account_popover_open = false;
            sb.cancel_compose_mode();
            sb.select_dialog_from_user(chat_id);
            sb_cx.notify();
            sb.selection_revision
        });
        self.overlays.last_sidebar_selection_revision = sel_rev;
        let prev_chat_id = self.stage.read(cx).active_chat_id;
        activate_chats_workspace(self, cx);
        self.sync_selected_chat_inspector_and_stage(chat_id, cx);
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            if prev_chat_id == Some(chat_id) {
                self.exit_compose_or_modal_isolation(true, cx);
            } else {
                self.finish_compose_isolation_for_switched_chat(chat_id, cx);
            }
        }
        if inserted_new {
            self.refresh_chats(cx);
        }
        cx.notify();
    }

    /// Opens the companion direct chat with `@BotFather`.
    pub fn open_botfather_chat(&mut self, cx: &mut Context<Self>) {
        self.open_bot_chat_by_username("BotFather", cx);
    }

    /// Opens or resolves a bot DM chat by username and focuses it in the workspace.
    pub fn open_bot_chat_by_username(&mut self, bot_username: &str, cx: &mut Context<Self>) {
        self.main_menu_drawer.update(cx, |m, m_cx| {
            m.close();
            m_cx.notify();
        });
        self.sidebar.update(cx, |s, s_cx| {
            s.is_account_popover_open = false;
            s.cancel_compose_mode();
            s.search_focused = false;
            s_cx.notify();
        });
        let target_un = bot_username.trim().trim_start_matches('@').to_string();
        if target_un.is_empty() {
            if self.composer.read(cx).is_compose_isolated
                && !self.is_compose_or_creation_modal_active(cx)
            {
                self.exit_compose_or_modal_isolation(true, cx);
            }
            return;
        }
        let existing_cid =
            self.session_sync
                .rich_chats_by_id
                .iter()
                .find(|(_, rc)| {
                    (target_un.eq_ignore_ascii_case("BotFather")
                        && rc.peer_user_id == Some(BOTFATHER_USER_ID as u64))
                        || rc.peer_username.as_deref().is_some_and(|u| {
                            u.trim_start_matches('@').eq_ignore_ascii_case(&target_un)
                        })
                })
                .map(|(cid, _)| *cid);
        if let Some(cid) = existing_cid {
            self.open_or_select_chat(cid, Some(target_un), true, cx);
            return;
        }
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let req = AddContactHttpRequest {
            first_name: target_un.clone(),
            last_name: None,
            username: Some(target_un.clone()),
            phone: None,
            is_bot: true,
            bot_system_prompt: None,
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .http_client
                .add_contact(&fence.token, req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(resp) = res {
                    shell.open_or_select_chat(resp.chat_id, Some(resp.title), true, cx);
                    shell.refresh_chats(cx);
                }
            });
        })
        .detach();
    }

    /// Switches sidebar to the Mini-Apps catalog view and refreshes available apps.
    pub fn open_miniapps_center(&mut self, cx: &mut Context<Self>) {
        activate_chats_workspace(self, cx);
        self.sync_fapp_contributions(cx);
        let local_mapped = build_sidebar_catalog_items(&self.miniapps);
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.is_account_popover_open = false;
            sb.cancel_compose_mode();
            sb.set_catalog_mini_apps(local_mapped);
            sb.open_apps_center();
            sb_cx.notify();
        });
        if self.composer.read(cx).is_compose_isolated
            && !self.is_compose_or_creation_modal_active(cx)
        {
            self.exit_compose_or_modal_isolation(true, cx);
        }
        self.refresh_miniapps_catalog(None, cx);
        cx.notify();
    }

    /// Refreshes only the user's recently launched Mini Apps and pushes them to `ChatSidebar`.
    pub fn refresh_recent_miniapps(&mut self, cx: &mut Context<Self>) {
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let recent_res = fence
                .client
                .list_recent_mini_apps_with_token(&fence.token, fence.client_epoch)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(mut rec) = recent_res {
                    preserve_cached_miniapp_capabilities(
                        &mut rec,
                        &shell.miniapps.recent_mini_apps,
                    );
                    shell.miniapps.recent_mini_apps = rec;
                    let mapped_recent = build_sidebar_recent_items(&shell.miniapps);
                    let main_app_uris = build_bot_main_app_uris(shell);
                    shell.sidebar.update(cx, |sb, sb_cx| {
                        sb.set_recent_mini_apps(mapped_recent);
                        sb.set_bot_main_app_uris(main_app_uris);
                        sb_cx.notify();
                    });
                    shell.sync_local_miniapp_bridge_snapshot(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Returns `true` when the user has already accepted the Mini App ToS for this bot/app.
    pub fn is_miniapp_tos_accepted(
        &self,
        bot_id: u64,
        bot_username: &str,
        short_name: &str,
    ) -> bool {
        let clean_un = bot_username.trim().trim_start_matches('@');
        if bot_id > 0 && self.miniapps.accepted_app_tos_bots.contains(&bot_id) {
            return true;
        }
        let prof_match = if !clean_un.is_empty() {
            self.miniapps
                .bot_profiles_cache
                .get(&clean_un.to_ascii_lowercase())
        } else {
            None
        }
        .or_else(|| {
            if bot_id > 0 {
                self.miniapps
                    .bot_profiles_cache
                    .values()
                    .find(|p| p.bot.bot_user_id == bot_id as i64)
            } else {
                None
            }
        });
        if let Some(p) = prof_match {
            if p.app_tos_accepted
                || p.bot.app_tos_accepted
                || p.main_app.as_ref().is_some_and(|a| a.app_tos_accepted)
                || (!short_name.is_empty()
                    && p.apps.iter().any(|a| {
                        a.short_name.eq_ignore_ascii_case(short_name) && a.app_tos_accepted
                    }))
            {
                return true;
            }
        }
        if self
            .miniapps
            .recent_mini_apps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .chain(self.miniapps.catalog_miniapps.iter())
            .any(|a| {
                a.app_tos_accepted
                    && ((bot_id > 0 && a.bot_user_id == bot_id as i64)
                        || (!clean_un.is_empty() && a.bot_username.eq_ignore_ascii_case(clean_un)))
                    && (short_name.is_empty() || a.short_name.eq_ignore_ascii_case(short_name))
            })
        {
            return true;
        }
        self.miniapps
            .attach_menu_bots
            .iter()
            .chain(self.miniapps.my_bots.iter())
            .any(|b| {
                b.app_tos_accepted
                    && ((bot_id > 0 && b.bot_user_id == bot_id as i64)
                        || (!clean_un.is_empty() && b.username.eq_ignore_ascii_case(clean_un)))
            })
    }

    /// Gates chat-originated launches behind Telegram's Mini App ToS confirmation modal if unaccepted.
    pub fn request_launch_miniapp_with_confirm(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.request_launch_miniapp_with_confirm_and_url(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            None,
            cx,
        );
    }

    /// Gates chat-originated launches (optionally carrying a deep-link `custom_url`) behind ToS confirmation.
    #[allow(clippy::too_many_arguments)]
    pub fn request_launch_miniapp_with_confirm_and_url(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if custom_url
            .as_deref()
            .is_some_and(|u| self.try_handle_or_swallow_apple_deep_link(u, false, cx))
        {
            return;
        }
        let bot_un = bot_username.trim().trim_start_matches('@').to_string();
        let short = short_name.trim().to_string();
        if bot_un.is_empty() || short.is_empty() {
            return;
        }
        let clean_custom_url = custom_url
            .as_deref()
            .and_then(|u| sanitize_non_wrapper_webapp_custom_url(u, &bot_un, &short));
        if self.try_restore_running_miniapp(
            &bot_un,
            &short,
            start_param.as_deref(),
            clean_custom_url.as_deref(),
            cx,
        ) {
            return;
        }
        let clean_lower = bot_un.to_ascii_lowercase();
        let prof_opt = self.miniapps.bot_profiles_cache.get(&clean_lower).cloned();
        let app_opt = prof_opt
            .as_ref()
            .and_then(|p| {
                p.apps
                    .iter()
                    .find(|a| a.short_name.eq_ignore_ascii_case(&short))
                    .cloned()
                    .or_else(|| p.main_app.clone())
            })
            .or_else(|| {
                self.miniapps
                    .recent_mini_apps
                    .iter()
                    .chain(self.miniapps.installed_miniapps.iter())
                    .chain(self.miniapps.catalog_miniapps.iter())
                    .find(|a| {
                        a.bot_username.eq_ignore_ascii_case(&bot_un)
                            && a.short_name.eq_ignore_ascii_case(&short)
                    })
                    .cloned()
            });
        let reg_opt = self
            .miniapps
            .attach_menu_bots
            .iter()
            .chain(self.miniapps.my_bots.iter())
            .find(|b| b.username.eq_ignore_ascii_case(&bot_un));
        let bot_id = prof_opt
            .as_ref()
            .map(|p| p.bot.bot_user_id.max(0) as u64)
            .filter(|&id| id > 0)
            .or_else(|| {
                app_opt
                    .as_ref()
                    .map(|a| a.bot_user_id.max(0) as u64)
                    .filter(|&id| id > 0)
            })
            .or_else(|| {
                reg_opt
                    .map(|b| b.bot_user_id.max(0) as u64)
                    .filter(|&id| id > 0)
            })
            .or_else(|| {
                source_chat_id
                    .and_then(|cid| self.session_sync.rich_chats_by_id.get(&cid))
                    .and_then(|rc| rc.peer_user_id)
            })
            .or_else(|| {
                source_chat_id
                    .and_then(|cid| self.session_sync.chat_peer_user_ids.get(&cid).copied())
            })
            .or_else(|| bot_un.parse::<u64>().ok().filter(|&id| id > 0))
            .unwrap_or(0);

        if self.is_miniapp_tos_accepted(bot_id, &bot_un, &short) {
            self.launch_miniapp_with_url(
                &bot_un,
                &short,
                source_chat_id,
                launch_mode,
                start_param,
                clean_custom_url,
                cx,
            );
            return;
        }

        let bot_display_name = prof_opt
            .as_ref()
            .map(|p| p.bot.display_name.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                reg_opt
                    .map(|b| b.display_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .or_else(|| {
                app_opt
                    .as_ref()
                    .map(|a| a.bot_display_name.clone())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| bot_un.clone());
        let app_title = app_opt
            .as_ref()
            .map(|a| a.title.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| short.clone());
        let app_id = app_opt.as_ref().map(|a| a.app_id.clone());

        self.occlude_browser_for_overlay(cx);
        self.prepare_for_lower_z_overlay_open(cx);
        self.miniapps.pending_miniapp_confirm = Some(PendingMiniAppConfirm {
            bot_id,
            bot_username: bot_un,
            bot_display_name,
            app_id,
            short_name: short,
            app_title,
            source_chat_id,
            launch_mode,
            start_param,
            custom_url: clean_custom_url,
        });
        self.reconcile_chat_scoped_toasts(cx);
        cx.notify();
    }

    /// Confirms the pending Mini App launch dialog, persists ToS acceptance, and launches the Mini App.
    pub fn confirm_pending_miniapp_launch(&mut self, cx: &mut Context<Self>) {
        let Some(confirm) = self.miniapps.pending_miniapp_confirm.take() else {
            return;
        };
        let mut resolved_bot_id = confirm.bot_id;
        if resolved_bot_id > 0 {
            self.miniapps.accepted_app_tos_bots.insert(resolved_bot_id);
        }
        let cache_key = confirm
            .bot_username
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if let Some(prof) = self.miniapps.bot_profiles_cache.get_mut(&cache_key) {
            prof.app_tos_accepted = true;
            prof.bot.app_tos_accepted = true;
            if let Some(ref mut ma) = prof.main_app {
                ma.app_tos_accepted = true;
            }
            for app in &mut prof.apps {
                app.app_tos_accepted = true;
            }
        }
        for app in self
            .miniapps
            .catalog_miniapps
            .iter_mut()
            .chain(self.miniapps.installed_miniapps.iter_mut())
            .chain(self.miniapps.recent_mini_apps.iter_mut())
        {
            if (resolved_bot_id > 0 && app.bot_user_id == resolved_bot_id as i64)
                || app.bot_username.eq_ignore_ascii_case(&confirm.bot_username)
            {
                app.app_tos_accepted = true;
            }
        }

        if let Some(fence) = self.capture_client_fence() {
            let bot_un = confirm.bot_username.clone();
            let app_id = confirm.app_id.clone();
            cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
                if !fence.preflight_ui(&weak, app).await {
                    return;
                }
                if resolved_bot_id == 0 {
                    if let Ok(prof) = fence
                        .client
                        .get_bot_public_profile_with_token(
                            &fence.token,
                            fence.client_epoch,
                            &bot_un,
                        )
                        .await
                    {
                        resolved_bot_id = prof.bot.bot_user_id.max(0) as u64;
                    }
                    if !fence.preflight_ui(&weak, app).await {
                        return;
                    }
                }
                if resolved_bot_id > 0 {
                    let _ = fence
                        .client
                        .accept_mini_app_tos_with_token(
                            &fence.token,
                            fence.client_epoch,
                            resolved_bot_id,
                            &AcceptMiniAppTosRequest {
                                app_id,
                                allow_write_access: None,
                            },
                        )
                        .await;
                    let _ = weak.update(app, |shell, _| {
                        if fence.is_valid(shell) {
                            shell.miniapps.accepted_app_tos_bots.insert(resolved_bot_id);
                        }
                    });
                }
            })
            .detach();
        }

        self.launch_miniapp_with_url(
            &confirm.bot_username,
            &confirm.short_name,
            confirm.source_chat_id,
            confirm.launch_mode,
            confirm.start_param,
            confirm.custom_url,
            cx,
        );
    }

    /// Launches a Mini-App overlay for the specified bot username and short name.
    pub fn launch_miniapp(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.launch_miniapp_with_url(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            None,
            cx,
        );
    }

    /// Looks up a human-friendly Mini App title by `short_name` from live PiP status or cached lists.
    pub fn resolve_miniapp_title_by_short_name(&self, short_name: &str) -> Option<String> {
        let needle = short_name.trim();
        if needle.is_empty() {
            return None;
        }
        if let Some(ref ps) = self.miniapps.floating_pip_status {
            if ps.short_name.eq_ignore_ascii_case(needle) && !ps.app_title.trim().is_empty() {
                return Some(ps.app_title.clone());
            }
        }
        self.miniapps
            .installed_miniapps
            .iter()
            .chain(self.miniapps.catalog_miniapps.iter())
            .chain(self.miniapps.recent_mini_apps.iter())
            .find(|app| app.short_name.eq_ignore_ascii_case(needle) && !app.title.trim().is_empty())
            .map(|app| app.title.clone())
    }

    /// Applies proactive WebMCP capability & live state updates from `BotAttachWebView`
    /// into local `ShellMiniAppState` caches and the shared `LocalDesktopMiniAppBridge` snapshot.
    pub fn apply_miniapp_capabilities_sync(
        &mut self,
        payload: &MiniAppCapabilitiesSyncPayload,
        cx: &gpui::App,
    ) {
        let _ = self.apply_miniapp_capabilities_sync_throttled(payload, cx);
    }

    /// Counts how many live Mini App tabs (active side panel, parked per-chat side panels, and
    /// floating windows) currently correspond to `key = miniapp_cache_key(bot_username, short_name)`.
    fn count_open_miniapp_tabs_for_key(&self, key: &str, cx: &gpui::App) -> usize {
        let tab_matches = |tab: &SidePanelMiniAppTab| -> bool {
            let w = tab.webview.read(cx);
            let b = if !w.bot_username.trim().is_empty() {
                w.bot_username.trim().trim_start_matches('@')
            } else {
                tab.bot_username.trim().trim_start_matches('@')
            };
            let s_cur = w.current_short_name();
            let s = if !s_cur.trim().is_empty() {
                s_cur.trim()
            } else if w.is_loading && !w.launching_short_name.trim().is_empty() {
                w.launching_short_name.trim()
            } else {
                tab.short_name.trim()
            };
            !b.is_empty() && !s.is_empty() && miniapp_cache_key(b, s) == key
        };
        let mut count = self
            .bot_fusion
            .all_side_panel_miniapp_tabs()
            .into_iter()
            .filter(|tab| tab_matches(tab))
            .count();
        for fw in &self.floating_tabs.windows {
            if let crate::views::app_shell::shell_floating_tabs::FloatingTabContent::MiniApp(
                ref tab,
            ) = fw.content
            {
                if tab_matches(tab) {
                    count += 1;
                }
            }
        }
        count
    }

    /// Applies a `CapabilitiesSynced` payload, distinguishing structural capability/status changes
    /// (tools, resources, observed origins, mode/error transitions) from pure dynamic telemetry
    /// progress updates (`status_text`, `running_status`, transfer/chant/loop counters, per-tab
    /// scripture titles) and sibling multi-tab alternation.
    ///
    /// Structural changes immediately rebuild the full `LocalDesktopMiniAppBridge` snapshot and
    /// return `true`. Pure dynamic telemetry updates and dual-tab sibling ping-pong refresh
    /// `live_state_summaries` in O(1) and throttle full bridge snapshot rebuilds / WS syncs to
    /// [`MINIAPP_TELEMETRY_SYNC_THROTTLE`].
    pub(crate) fn apply_miniapp_capabilities_sync_throttled(
        &mut self,
        payload: &MiniAppCapabilitiesSyncPayload,
        cx: &gpui::App,
    ) -> bool {
        static TELEMETRY_BRIDGE_SYNC_STATE: std::sync::OnceLock<
            parking_lot::Mutex<HashMap<String, CapabilitiesTelemetryThrottleEntry>>,
        > = std::sync::OnceLock::new();

        let clean_bot = payload.bot_username.trim().trim_start_matches('@');
        let clean_short = payload.short_name.trim();
        if clean_bot.is_empty() || clean_short.is_empty() {
            return false;
        }
        let key = miniapp_cache_key(clean_bot, clean_short);
        let now_ts = chrono::Utc::now().timestamp();
        let mut non_summary_structural_changed = false;
        let mut update_list = |entries: &mut Vec<MiniAppEntry>| {
            for entry in entries.iter_mut() {
                if miniapp_cache_key(&entry.bot_username, &entry.short_name) == key {
                    if !payload.tools.is_empty() && entry.discovered_tools != payload.tools {
                        entry.discovered_tools = payload.tools.clone();
                        non_summary_structural_changed = true;
                    }
                    if !payload.resources.is_empty()
                        && entry.discovered_resources != payload.resources
                    {
                        entry.discovered_resources = payload.resources.clone();
                        non_summary_structural_changed = true;
                    }
                    entry.capabilities_updated_at = now_ts;
                }
            }
        };
        update_list(&mut self.miniapps.catalog_miniapps);
        update_list(&mut self.miniapps.installed_miniapps);
        update_list(&mut self.miniapps.recent_mini_apps);

        if payload.observed_origin.is_some() || payload.iframe_origin.is_some() {
            let next_origins = (
                payload.observed_origin.clone(),
                payload.iframe_origin.clone(),
            );
            if self.miniapps.observed_origins.get(&key) != Some(&next_origins) {
                non_summary_structural_changed = true;
                self.miniapps
                    .observed_origins
                    .insert(key.clone(), next_origins);
            }
        }

        let open_same_app_tabs = self.count_open_miniapp_tabs_for_key(&key, cx);
        let prev_summary = self.miniapps.live_state_summaries.get(&key).cloned();
        if let Some(ref summary) = payload.state_summary {
            self.miniapps
                .live_state_summaries
                .insert(key.clone(), summary.clone());
        }

        let now = std::time::Instant::now();
        let cache = TELEMETRY_BRIDGE_SYNC_STATE
            .get_or_init(|| parking_lot::Mutex::new(HashMap::new()));
        let should_full_sync = {
            let mut guard = cache.lock();
            evaluate_capabilities_sync_throttle(
                &mut guard,
                &key,
                prev_summary.as_ref(),
                payload.state_summary.as_ref(),
                non_summary_structural_changed,
                open_same_app_tabs,
                now,
            )
        };

        if should_full_sync {
            self.sync_local_miniapp_bridge_snapshot(cx);
            true
        } else {
            if let Some(ref summary) = payload.state_summary {
                self.miniapps
                    .local_bridge_state
                    .write()
                    .live_state_summaries
                    .insert(key, summary.clone());
            }
            false
        }
    }

    /// Resolves the real server-assigned `bot_user_id` of the official companion `@fabushi_bot`
    /// when it differs from `OFFICIAL_DEFAULT_BOT_USER_ID` (`777_000`).
    pub(crate) fn resolve_flagship_companion_bot_id(&self) -> Option<u64> {
        let default_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
        self.miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|e| {
                e.bot_user_id > 0
                    && e.bot_user_id != default_id
                    && e.bot_username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case("fabushi_bot")
            })
            .map(|e| e.bot_user_id as u64)
            .or_else(|| {
                self.miniapps
                    .fabushi_bots
                    .iter()
                    .find(|fb| {
                        fb.bot_user_id > 0
                            && fb.bot_user_id != default_id
                            && fb
                                .username
                                .trim()
                                .trim_start_matches('@')
                                .eq_ignore_ascii_case("fabushi_bot")
                    })
                    .map(|fb| fb.bot_user_id as u64)
            })
            .or_else(|| {
                self.miniapps
                    .attach_menu_bots
                    .iter()
                    .chain(self.miniapps.my_bots.iter())
                    .find(|b| {
                        b.bot_user_id > 0
                            && b.bot_user_id != default_id
                            && b.username
                                .trim()
                                .trim_start_matches('@')
                                .eq_ignore_ascii_case("fabushi_bot")
                    })
                    .map(|b| b.bot_user_id as u64)
            })
    }

    /// Publishes the latest cached Mini Apps, live state summaries, observed origins, open overlay
    /// keys, and installed/active offline `.fapp` IDs into `self.miniapps.local_bridge_state` for
    /// in-process Local Fabushi Bots.
    pub fn sync_local_miniapp_bridge_snapshot(&self, cx: &gpui::App) {
        let default_bot_id = gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID;
        let flagship_companion_id = self.resolve_flagship_companion_bot_id().map(|id| id as i64);
        let mut merged: Vec<MiniAppEntry> = Vec::new();
        let mut by_key: HashMap<String, usize> = HashMap::new();
        for entry in self
            .miniapps
            .installed_miniapps
            .iter()
            .chain(self.miniapps.catalog_miniapps.iter())
            .chain(self.miniapps.recent_mini_apps.iter())
        {
            let key = miniapp_cache_key(&entry.bot_username, &entry.short_name);
            if let Some(&idx) = by_key.get(&key) {
                let dst = &mut merged[idx];
                if entry.bot_user_id > 0
                    && (dst.bot_user_id <= 0
                        || (dst.bot_user_id == default_bot_id
                            && entry.bot_user_id != default_bot_id))
                {
                    dst.bot_user_id = entry.bot_user_id;
                }
                if dst.capability_manifest.is_none() && entry.capability_manifest.is_some() {
                    dst.capability_manifest = entry.capability_manifest.clone();
                }
                if dst.manifest_url.is_none() && entry.manifest_url.is_some() {
                    dst.manifest_url = entry.manifest_url.clone();
                }
                if dst.discovered_tools.is_empty() && !entry.discovered_tools.is_empty() {
                    dst.discovered_tools = entry.discovered_tools.clone();
                }
                if dst.discovered_resources.is_empty() && !entry.discovered_resources.is_empty() {
                    dst.discovered_resources = entry.discovered_resources.clone();
                }
                if entry.capabilities_updated_at > dst.capabilities_updated_at {
                    dst.capabilities_updated_at = entry.capabilities_updated_at;
                }
                if dst.web_url.trim().is_empty() && !entry.web_url.trim().is_empty() {
                    dst.web_url = entry.web_url.clone();
                }
                if dst.app_id.trim().is_empty() && !entry.app_id.trim().is_empty() {
                    dst.app_id = entry.app_id.clone();
                }
            } else {
                by_key.insert(key, merged.len());
                merged.push(entry.clone());
            }
        }
        if let Some(comp_id) = flagship_companion_id {
            for entry in &mut merged {
                let is_flagship = entry.app_id == fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID
                    || (entry
                        .bot_username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case("fabushi_bot")
                        && (entry.short_name.trim().eq_ignore_ascii_case("fabushi")
                            || entry.short_name.trim().eq_ignore_ascii_case("global-dharma")));
                if is_flagship && (entry.bot_user_id <= 0 || entry.bot_user_id == default_bot_id) {
                    entry.bot_user_id = comp_id;
                }
            }
        }
        let extract_tab_meta = |tab: &SidePanelMiniAppTab| -> Option<(String, Option<String>)> {
            let w = tab.webview.read(cx);
            let b = if !w.bot_username.trim().is_empty() {
                w.bot_username.trim().trim_start_matches('@')
            } else {
                tab.bot_username.trim().trim_start_matches('@')
            };
            let s_cur = w.current_short_name();
            let s = if !s_cur.trim().is_empty() {
                s_cur.trim()
            } else if w.is_loading && !w.launching_short_name.trim().is_empty() {
                w.launching_short_name.trim()
            } else {
                tab.short_name.trim()
            };
            if b.is_empty() || s.is_empty() {
                return None;
            }
            let key = miniapp_cache_key(b, s);
            let offline_fapp = w
                .fapp_offline_mode
                .then(|| {
                    w.active_fapp_id
                        .as_deref()
                        .or(tab.app_id.as_deref())
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(ToString::to_string)
                })
                .flatten();
            Some((key, offline_fapp))
        };

        let build_tab_snapshot = |tab: &SidePanelMiniAppTab,
                                  tab_id: String,
                                  window_id: Option<String>,
                                  placement: &str,
                                  is_active: bool|
         -> crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot {
            let w = tab.webview.read(cx);
            let is_plugin = w.fapp_offline_mode || is_fabushi_app_uri(&tab.url);
            let b = if !w.bot_username.trim().is_empty() {
                w.bot_username.trim().trim_start_matches('@').to_string()
            } else {
                tab.bot_username.trim().trim_start_matches('@').to_string()
            };
            let s_cur = w.current_short_name();
            let s = if !s_cur.trim().is_empty() {
                s_cur.trim().to_string()
            } else if w.is_loading && !w.launching_short_name.trim().is_empty() {
                w.launching_short_name.trim().to_string()
            } else {
                tab.short_name.trim().to_string()
            };
            let resolved_app_id = w
                .active_fapp_id
                .as_deref()
                .or(w.app_id.as_deref())
                .or(w.isolated_app_id.as_deref())
                .or(tab.app_id.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string);
            let title = if !tab.app_title.trim().is_empty() {
                tab.app_title.clone()
            } else if let Some(pt) = w
                .cached_page_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                pt.to_string()
            } else if !w.ui_schema.title.trim().is_empty() {
                w.ui_schema.title.clone()
            } else if !s.is_empty() {
                s.clone()
            } else if is_plugin {
                "Plugin".to_string()
            } else {
                "Mini App".to_string()
            };
            let url = if !w.url.trim().is_empty() {
                w.url.clone()
            } else {
                tab.url.clone()
            };
            crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot {
                tab_id,
                window_id,
                placement: placement.to_string(),
                kind: if is_plugin { "plugin" } else { "miniapp" }.to_string(),
                runtime_mode: if is_plugin {
                    "offline_fapp"
                } else {
                    "online_web"
                }
                .to_string(),
                is_active,
                has_active_work: w.has_active_background_work(),
                app_id: resolved_app_id,
                bot_username: b,
                short_name: s,
                title,
                url,
                observed_origin: w.observed_origin.clone(),
            }
        };

        let mut open_miniapps_by_chat: HashMap<u64, std::collections::HashSet<String>> =
            HashMap::new();
        let mut open_tabs_by_chat: HashMap<
            u64,
            Vec<crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot>,
        > = HashMap::new();
        let mut active_tab_id_by_chat: HashMap<u64, String> = HashMap::new();
        let mut floating_miniapps_by_chat: HashMap<u64, std::collections::HashSet<String>> =
            HashMap::new();
        let mut open_offline_fapp_ids_by_chat: HashMap<u64, HashMap<String, String>> =
            HashMap::new();
        let mut open_overlay_keys: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut open_offline_fapp_ids: HashMap<String, String> = HashMap::new();

        if let Some(active_cid) = self.bot_fusion.active_side_panel_chat_id {
            let active_inst = self.bot_fusion.side_panel.active_miniapp_tab_id.clone();
            if let Some(ref aid) = active_inst {
                active_tab_id_by_chat.insert(active_cid, aid.clone());
            }
            for tab in &self.bot_fusion.side_panel.miniapp_tabs {
                let is_active = active_inst.as_deref() == Some(tab.instance_id.as_str());
                open_tabs_by_chat
                    .entry(active_cid)
                    .or_default()
                    .push(build_tab_snapshot(
                        tab,
                        tab.instance_id.clone(),
                        None,
                        "side_panel",
                        is_active,
                    ));
                if let Some((key, offline_fapp)) = extract_tab_meta(tab) {
                    open_miniapps_by_chat
                        .entry(active_cid)
                        .or_default()
                        .insert(key.clone());
                    open_overlay_keys.insert(key.clone());
                    if let Some(fid) = offline_fapp {
                        open_offline_fapp_ids_by_chat
                            .entry(active_cid)
                            .or_default()
                            .insert(key.clone(), fid.clone());
                        open_offline_fapp_ids.insert(key, fid);
                    }
                }
            }
        } else {
            let active_inst = self.bot_fusion.side_panel.active_miniapp_tab_id.clone();
            if let Some(ref aid) = active_inst {
                active_tab_id_by_chat.insert(0, aid.clone());
            }
            for tab in &self.bot_fusion.side_panel.miniapp_tabs {
                let is_active = active_inst.as_deref() == Some(tab.instance_id.as_str());
                open_tabs_by_chat.entry(0).or_default().push(build_tab_snapshot(
                    tab,
                    tab.instance_id.clone(),
                    None,
                    "side_panel",
                    is_active,
                ));
                if let Some((key, offline_fapp)) = extract_tab_meta(tab) {
                    open_overlay_keys.insert(key.clone());
                    if let Some(fid) = offline_fapp {
                        open_offline_fapp_ids.insert(key, fid);
                    }
                }
            }
        }
        for (&cid, sp) in &self.bot_fusion.side_panel_by_chat {
            let active_inst = sp.active_miniapp_tab_id.clone();
            if let Some(ref aid) = active_inst {
                active_tab_id_by_chat.entry(cid).or_insert_with(|| aid.clone());
            }
            for tab in &sp.miniapp_tabs {
                let is_active = active_inst.as_deref() == Some(tab.instance_id.as_str());
                open_tabs_by_chat
                    .entry(cid)
                    .or_default()
                    .push(build_tab_snapshot(
                        tab,
                        tab.instance_id.clone(),
                        None,
                        "side_panel",
                        is_active,
                    ));
                if let Some((key, offline_fapp)) = extract_tab_meta(tab) {
                    open_miniapps_by_chat
                        .entry(cid)
                        .or_default()
                        .insert(key.clone());
                    open_overlay_keys.insert(key.clone());
                    if let Some(fid) = offline_fapp {
                        open_offline_fapp_ids_by_chat
                            .entry(cid)
                            .or_default()
                            .insert(key.clone(), fid.clone());
                        open_offline_fapp_ids.insert(key, fid);
                    }
                }
            }
        }
        for fw in &self.floating_tabs.windows {
            if let FloatingTabContent::MiniApp(ref tab) = fw.content {
                open_tabs_by_chat
                    .entry(fw.bound_chat_id)
                    .or_default()
                    .push(build_tab_snapshot(
                        tab,
                        fw.id.clone(),
                        Some(fw.id.clone()),
                        "floating",
                        !fw.collapsed,
                    ));
                if let Some((key, offline_fapp)) = extract_tab_meta(tab) {
                    open_miniapps_by_chat
                        .entry(fw.bound_chat_id)
                        .or_default()
                        .insert(key.clone());
                    floating_miniapps_by_chat
                        .entry(fw.bound_chat_id)
                        .or_default()
                        .insert(key.clone());
                    open_overlay_keys.insert(key.clone());
                    if let Some(fid) = offline_fapp {
                        open_offline_fapp_ids_by_chat
                            .entry(fw.bound_chat_id)
                            .or_default()
                            .insert(key.clone(), fid.clone());
                        open_offline_fapp_ids.insert(key, fid);
                    }
                }
            }
        }
        if let Some(ref ov) = self.miniapps.miniapp_overlay {
            let w = ov.read(cx);
            if w.presentation_mode == MiniAppPresentationMode::ModalSheet {
                let b = w.bot_username.trim().trim_start_matches('@');
                let s = w.current_short_name();
                if let Some(cid) = w
                    .target_chat_i64()
                    .filter(|&id| id > 0)
                    .map(|id| id as u64)
                {
                    let is_plugin = w.fapp_offline_mode;
                    let tid = w
                        .host_tab_id
                        .clone()
                        .unwrap_or_else(|| "modal-overlay".to_string());
                    open_tabs_by_chat.entry(cid).or_default().push(
                        crate::views::app_shell::shell_state::OpenMiniAppTabSnapshot {
                            tab_id: tid.clone(),
                            window_id: None,
                            placement: "modal".to_string(),
                            kind: if is_plugin { "plugin" } else { "miniapp" }.to_string(),
                            runtime_mode: if is_plugin {
                                "offline_fapp"
                            } else {
                                "online_web"
                            }
                            .to_string(),
                            is_active: w.is_open,
                            has_active_work: w.has_active_background_work(),
                            app_id: w.active_fapp_id.clone().or_else(|| w.app_id.clone()),
                            bot_username: b.to_string(),
                            short_name: s.clone(),
                            title: w.ui_schema.title.clone(),
                            url: w.url.clone(),
                            observed_origin: w.observed_origin.clone(),
                        },
                    );
                    if w.is_open {
                        active_tab_id_by_chat.entry(cid).or_insert(tid);
                    }
                }
                if !b.is_empty() && !s.trim().is_empty() {
                    let key = miniapp_cache_key(b, &s);
                    let offline_fapp = w
                        .fapp_offline_mode
                        .then(|| {
                            w.active_fapp_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(ToString::to_string)
                        })
                        .flatten();
                    open_overlay_keys.insert(key.clone());
                    if let Some(cid) = w
                        .target_chat_i64()
                        .filter(|&id| id > 0)
                        .map(|id| id as u64)
                    {
                        open_miniapps_by_chat
                            .entry(cid)
                            .or_default()
                            .insert(key.clone());
                        if let Some(ref fid) = offline_fapp {
                            open_offline_fapp_ids_by_chat
                                .entry(cid)
                                .or_default()
                                .insert(key.clone(), fid.clone());
                        }
                    }
                    if let Some(fid) = offline_fapp {
                        open_offline_fapp_ids.insert(key, fid);
                    }
                }
            }
        }

        let active_key = self
            .bot_fusion
            .side_panel
            .active_miniapp_tab()
            .and_then(|tab| extract_tab_meta(tab).map(|(k, _)| k))
            .or_else(|| {
                let cid = self.stage.read(cx).active_chat_id?;
                self.floating_miniapp_entities_for_chat(cid)
                    .into_iter()
                    .find_map(|ov| {
                        let w = ov.read(cx);
                        let b = w.bot_username.trim().trim_start_matches('@');
                        let s = w.current_short_name();
                        (!b.is_empty() && !s.trim().is_empty()).then(|| miniapp_cache_key(b, &s))
                    })
            });

        let mut installed_fapp_ids: HashMap<String, String> = HashMap::new();
        for rec in &self.miniapps.fapp_installed_records {
            if rec.status != fabushi_harness::apps::InstalledAppStatus::Active {
                continue;
            }
            let (bot, short) =
                crate::components::bots::fapp_host::sanitized_fapp_compat_bot_and_short(rec);
            installed_fapp_ids.insert(miniapp_cache_key(&bot, &short), rec.app_id.clone());
            if crate::components::bots::fapp_host::is_official_flagship_record(rec) {
                installed_fapp_ids.insert(
                    miniapp_cache_key("fabushi_bot", "fabushi"),
                    rec.app_id.clone(),
                );
            }
        }

        let mut guard = self.miniapps.local_bridge_state.write();
        guard.miniapps = merged;
        guard.live_state_summaries = self.miniapps.live_state_summaries.clone();
        guard.observed_origins = self.miniapps.observed_origins.clone();
        guard.active_overlay_key = active_key;
        guard.open_miniapps_by_chat = open_miniapps_by_chat;
        guard.open_tabs_by_chat = open_tabs_by_chat;
        guard.active_tab_id_by_chat = active_tab_id_by_chat;
        guard.floating_miniapps_by_chat = floating_miniapps_by_chat;
        guard.open_offline_fapp_ids_by_chat = open_offline_fapp_ids_by_chat;
        guard.open_overlay_keys = open_overlay_keys;
        guard.open_offline_fapp_ids = open_offline_fapp_ids;
        guard.installed_fapp_ids = installed_fapp_ids;
        if let Some(ref host) = self.miniapps.fapp_host {
            guard.fapp_host = Some(std::sync::Arc::clone(host));
        }
    }

    /// Delivers a host-side [`MiniAppWebMcpResponse`] directly to either an in-process local
    /// bot waiter or the connected server WebMCP broker (used for `manage_tabs` and fast host errors).
    fn send_webmcp_response_direct(&mut self, resp: MiniAppWebMcpResponse) {
        if let Some(waiter) = self.miniapps.local_webmcp_waiters.remove(&resp.request_id) {
            let _ = waiter.send(resp);
        } else if self.is_authenticated && !resp.request_id.trim().is_empty() {
            let _ = self.client.send_webmcp_result(resp);
        }
    }

    /// Fails any in-process Local Fabushi Bot WebMCP waiters AND notifies the server WebMCP broker
    /// (for server-originated commands) whenever queued commands are dropped, cancelled, or fail
    /// before reaching a live WebView.
    pub fn fail_local_webmcp_waiters_for_commands(
        &mut self,
        cmds: &[MiniAppWebMcpCommand],
        err_msg: &str,
    ) {
        for cmd in cmds {
            if let Some(waiter) = self.miniapps.local_webmcp_waiters.remove(&cmd.request_id) {
                let _ = waiter.send(MiniAppWebMcpResponse {
                    request_id: cmd.request_id.clone(),
                    ok: false,
                    error: Some(err_msg.to_string()),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
            } else if self.is_authenticated
                && cmd.operation != "request_takeover"
                && !cmd.request_id.trim().is_empty()
            {
                if !self.client.send_webmcp_result(MiniAppWebMcpResponse {
                    request_id: cmd.request_id.clone(),
                    ok: false,
                    error: Some(err_msg.to_string()),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                }) {
                    eprintln!(
                        "[webmcp] WARN: Failed to send WebMCP error response over WS (request_id={}, err={})",
                        cmd.request_id, err_msg
                    );
                }
            }
        }
    }

    /// Strips internal desktop tab/mode binding keys from a queued command before forwarding to JS/WASM.
    fn clean_internal_pending_cmd_keys(cmd: &mut MiniAppWebMcpCommand) {
        if let Some(obj) = cmd.arguments.as_object_mut() {
            obj.remove("_fabushi_bound_tab_id");
            obj.remove("_fabushi_target_offline");
        }
    }

    /// Returns `true` if a queued command's optional `_fabushi_bound_tab_id` and
    /// `_fabushi_target_offline` routing fences permit delivery to `(target_tab_id, target_is_offline)`.
    fn pending_cmd_matches_tab_fence(
        cmd: &MiniAppWebMcpCommand,
        target_tab_id: Option<&str>,
        target_is_offline: Option<bool>,
    ) -> bool {
        if let Some(bound_tid) = cmd
            .arguments
            .get("_fabushi_bound_tab_id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if target_tab_id != Some(bound_tid) {
                return false;
            }
        }
        if let (Some(req_off), Some(actual_off)) = (
            cmd.arguments
                .get("_fabushi_target_offline")
                .and_then(serde_json::Value::as_bool),
            target_is_offline,
        ) {
            if req_off != actual_off {
                return false;
            }
        }
        true
    }

    /// Binds currently unbound queued online WebMCP commands matching `(bot_username, short_name)`
    /// to `tab_id` so concurrent online launches for the same app drain cleanly into their own tab.
    fn bind_pending_online_webmcp_commands_to_tab(
        &mut self,
        bot_username: &str,
        short_name: &str,
        tab_id: &str,
    ) {
        let target_bot = bot_username.trim().trim_start_matches('@');
        let target_short = short_name.trim();
        for c in &mut self.miniapps.pending_webmcp_commands {
            let already_bound = c
                .arguments
                .get("_fabushi_bound_tab_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if already_bound {
                continue;
            }
            if c.arguments
                .get("_fabushi_target_offline")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                continue;
            }
            let c_bot = c.bot_username.trim().trim_start_matches('@');
            if !target_bot.is_empty()
                && !target_short.is_empty()
                && c_bot.eq_ignore_ascii_case(target_bot)
                && c.short_name.trim().eq_ignore_ascii_case(target_short)
            {
                if let Some(obj) = c.arguments.as_object_mut() {
                    obj.insert(
                        "_fabushi_bound_tab_id".to_string(),
                        serde_json::json!(tab_id),
                    );
                    obj.entry("_fabushi_target_offline".to_string())
                        .or_insert_with(|| serde_json::json!(false));
                }
            }
        }
    }

    /// Routes an incoming server WebMCP command either to the matching mounted Mini App overlay
    /// or auto-launches it silently in Floating PiP mode so AI can inspect and control it live.
    fn take_matching_pending_webmcp_commands(
        &mut self,
        bot_username: &str,
        short_name: &str,
    ) -> Vec<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand> {
        self.take_matching_pending_webmcp_commands_with_app_id(bot_username, short_name, None)
    }

    fn take_matching_pending_webmcp_commands_with_app_id(
        &mut self,
        bot_username: &str,
        short_name: &str,
        app_id: Option<&str>,
    ) -> Vec<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand> {
        self.take_matching_pending_webmcp_commands_for_tab(
            bot_username,
            short_name,
            app_id,
            None,
            None,
        )
    }

    fn take_matching_pending_webmcp_commands_for_tab(
        &mut self,
        bot_username: &str,
        short_name: &str,
        app_id: Option<&str>,
        target_tab_id: Option<&str>,
        target_is_offline: Option<bool>,
    ) -> Vec<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand> {
        let target_bot = bot_username.trim().trim_start_matches('@');
        let target_short = short_name.trim();
        let target_app_id = app_id.map(str::trim).filter(|s| !s.is_empty());
        let mut matched = Vec::new();
        let mut remaining = std::collections::VecDeque::new();
        while let Some(mut c) = self.miniapps.pending_webmcp_commands.pop_front() {
            let bound_exact = target_tab_id.is_some_and(|want_tid| {
                c.arguments
                    .get("_fabushi_bound_tab_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    == Some(want_tid)
            });
            let c_bot = c.bot_username.trim().trim_start_matches('@');
            let exact_match = !target_bot.is_empty()
                && !target_short.is_empty()
                && c_bot.eq_ignore_ascii_case(target_bot)
                && c.short_name.trim().eq_ignore_ascii_case(target_short);
            let app_id_match = target_app_id.is_some_and(|want_aid| {
                c.app_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|cid| !cid.is_empty() && cid.eq_ignore_ascii_case(want_aid))
            });
            if Self::pending_cmd_matches_tab_fence(&c, target_tab_id, target_is_offline)
                && (bound_exact || exact_match || app_id_match)
            {
                Self::clean_internal_pending_cmd_keys(&mut c);
                matched.push(c);
            } else {
                remaining.push_back(c);
            }
        }
        self.miniapps.pending_webmcp_commands = remaining;
        matched
    }

    /// Tab-aware drainer for queued WebMCP commands targeting an installed offline `.fapp` Plugin.
    /// Never drains commands fenced to an online Mini App (`_fabushi_target_offline == false`) or
    /// to a different explicit `tab_id`.
    pub(crate) fn take_matching_pending_webmcp_commands_for_fapp_tab(
        &mut self,
        bot_username: &str,
        short_name: &str,
        app_id: &str,
        slug: &str,
        target_tab_id: Option<&str>,
    ) -> Vec<gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand> {
        let target_bot = bot_username.trim().trim_start_matches('@');
        let target_short = short_name.trim();
        let clean_app_id = app_id.trim();
        let clean_slug = slug.trim();
        let mut matched = Vec::new();
        let mut remaining = std::collections::VecDeque::new();
        while let Some(mut c) = self.miniapps.pending_webmcp_commands.pop_front() {
            if !Self::pending_cmd_matches_tab_fence(&c, target_tab_id, Some(true)) {
                remaining.push_back(c);
                continue;
            }
            let bound_exact = target_tab_id.is_some_and(|want_tid| {
                c.arguments
                    .get("_fabushi_bound_tab_id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    == Some(want_tid)
            });
            let c_bot = c.bot_username.trim().trim_start_matches('@');
            let c_short = c.short_name.trim();
            let exact_match = !target_bot.is_empty()
                && !target_short.is_empty()
                && c_bot.eq_ignore_ascii_case(target_bot)
                && c_short.eq_ignore_ascii_case(target_short);
            let fapp_match = !clean_app_id.is_empty()
                && (c
                    .app_id
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|aid| !aid.is_empty() && aid.eq_ignore_ascii_case(clean_app_id))
                    || c_short.eq_ignore_ascii_case(clean_app_id)
                    || c_bot.eq_ignore_ascii_case(clean_app_id)
                    || crate::components::bots::fapp_host::fapp_matches_miniapp(
                        clean_app_id,
                        (!target_bot.is_empty()).then_some(target_bot),
                        (!target_short.is_empty()).then_some(target_short),
                        c_bot,
                        c_short,
                    ));
            let slug_match = !clean_slug.is_empty()
                && c_short.eq_ignore_ascii_case(clean_slug)
                && (c_bot.is_empty()
                    || c_bot.eq_ignore_ascii_case(clean_slug)
                    || (!target_bot.is_empty() && c_bot.eq_ignore_ascii_case(target_bot)));
            if bound_exact || exact_match || fapp_match || slug_match {
                Self::clean_internal_pending_cmd_keys(&mut c);
                matched.push(c);
            } else {
                remaining.push_back(c);
            }
        }
        self.miniapps.pending_webmcp_commands = remaining;
        matched
    }

    /// Resolves an active locally installed `.fapp` matching `(bot_username, short_name)` and
    /// reports `(fapp_app_id, is_offline_only)` for offline-first WebMCP launch & fallback.
    pub(crate) fn resolve_installed_fapp_for_webmcp(
        &self,
        bot_username: &str,
        short_name: &str,
    ) -> Option<(String, bool)> {
        let bot_un = crate::views::app_shell::local_miniapp_bridge::strip_fabushi_app_uri_prefix(
            bot_username.trim().trim_start_matches('@'),
        );
        let short =
            crate::views::app_shell::local_miniapp_bridge::strip_fabushi_app_uri_prefix(short_name);
        if bot_un.is_empty() && short.is_empty() {
            return None;
        }
        let records_owned;
        let records: &[fabushi_harness::apps::InstalledAppRecord] =
            if !self.miniapps.fapp_installed_records.is_empty() {
                &self.miniapps.fapp_installed_records
            } else if let Some(ref host) = self.miniapps.fapp_host {
                records_owned = host.list_installed();
                &records_owned
            } else {
                &[]
            };
        let rec = records.iter().find(|r| {
            r.status == fabushi_harness::apps::InstalledAppStatus::Active
                && fapp_record_matches_miniapp(r, bot_un, short)
        })?;
        let has_online_url = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .any(|e| {
                !e.web_url.trim().is_empty()
                    && !is_fabushi_app_uri(&e.web_url)
                    && ((e
                        .bot_username
                        .trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(bot_un)
                        && e.short_name.trim().eq_ignore_ascii_case(short))
                        || fapp_record_matches_miniapp(rec, &e.bot_username, &e.short_name))
            });
        let has_fallback_online = fapp_record_online_target(rec)
            .and_then(|(_, _, url)| url)
            .is_some();
        let is_offline_only = !has_online_url && !has_fallback_online;
        Some((rec.app_id.clone(), is_offline_only))
    }

    /// Resolves the direct Fabushi Bot user ID for a given `chat_id` (returns `None` for groups,
    /// channels, or non-bot chats).
    fn resolve_chat_peer_bot_id(&self, chat_id: u64) -> Option<u64> {
        if let Some(rc) = self.session_sync.rich_chats_by_id.get(&chat_id) {
            if rc.is_group || rc.is_channel || matches!(rc.chat_type, 1 | 2 | 3) {
                return None;
            }
            if rc.is_bot {
                if let Some(pid) = rc.peer_user_id.filter(|&p| p > 0) {
                    return Some(pid);
                }
            }
        }
        if let Some(fb) = self
            .miniapps
            .fabushi_bots
            .iter()
            .find(|b| b.companion_chat_id == Some(chat_id as i64))
        {
            if fb.bot_user_id > 0 {
                return Some(fb.bot_user_id as u64);
            }
        }
        self.session_sync
            .chat_peer_user_ids
            .get(&chat_id)
            .copied()
            .filter(|&p| p > 0)
    }

    /// Attempts Tier-1 Headless WASM execution for a server-originated `MiniAppWebMcpCommand`
    /// (`call_tool` or `read_resource` without `open_in_ui: true`) targeting an active installed
    /// `.fapp` with `logic/plugin.wasm`.
    ///
    /// Security invariants (Audit P1 #2):
    /// - Enforces `v2.12.0` per-chat authorization BEFORE headless execution or fallback; an
    ///   unauthorized server bot in `cmd.chat_id` fails closed immediately via `send_webmcp_result`
    ///   and returns `true` so it can NEVER execute headlessly or fall through to `launch_miniapp_for_webmcp`.
    /// - Recursively strips & revokes any `_fabushi_host_file_leases` from `cmd.arguments`.
    /// - Enforces `browser_policy::MAX_UPLOAD_FILE_BYTES` (25 MiB) and inline caps before any
    ///   `FallbackToWebMcp` transition to `launch_miniapp_for_webmcp`.
    pub fn try_handle_server_webmcp_command_headlessly(
        &mut self,
        cmd: &gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand,
        cx: &mut Context<Self>,
    ) -> bool {
        if cmd.operation != "call_tool" && cmd.operation != "read_resource" {
            return false;
        }
        let Some((fapp_id, _is_offline_only)) = self
            .resolve_installed_fapp_for_webmcp(&cmd.bot_username, &cmd.short_name)
            .or_else(|| {
                cmd.app_id
                    .as_deref()
                    .and_then(|aid| self.resolve_installed_fapp_for_webmcp(aid, aid))
            })
        else {
            return false;
        };
        let Some(host) = self.miniapps.fapp_host.clone() else {
            return false;
        };
        let Some(rec) = host.get_installed(&fapp_id) else {
            return false;
        };

        // Audit P1 #2: enforce `v2.12.0` per-chat visibility BEFORE any headless execution or
        // Tier-2 launch. Server commands targeting an unshared `.fapp` from a 3P bot chat fail
        // closed immediately so they neither mutate SQLite headlessly nor pop open a WebView.
        let preferred_chat = (cmd.chat_id > 0).then_some(cmd.chat_id as u64);
        let caller_peer_bot_id = preferred_chat.and_then(|cid| self.resolve_chat_peer_bot_id(cid));
        let is_official_flagship =
            crate::components::bots::fapp_host::is_official_flagship_record(&rec);
        let target_owner_bot_id: Option<u64> = if is_official_flagship {
            Some(gpui_telegram_agent::fabushi_bot::OFFICIAL_DEFAULT_BOT_USER_ID as u64)
        } else {
            self.miniapps
                .installed_miniapps
                .iter()
                .chain(self.miniapps.catalog_miniapps.iter())
                .find(|e| {
                    e.bot_user_id > 0
                        && (e.app_id.eq_ignore_ascii_case(&fapp_id)
                            || fapp_record_matches_miniapp(&rec, &e.bot_username, &e.short_name))
                })
                .map(|e| e.bot_user_id as u64)
        };
        let flagship_companion_bot_id: Option<u64> = if is_official_flagship {
            self.resolve_flagship_companion_bot_id().or_else(|| {
                preferred_chat.and_then(|cid| {
                    let rc = self.session_sync.rich_chats_by_id.get(&cid)?;
                    let uname = rc
                        .peer_username
                        .as_deref()
                        .or(rc.username.as_deref())
                        .map(|u| u.trim().trim_start_matches('@'))?;
                    if uname.eq_ignore_ascii_case("fabushi_bot") {
                        rc.peer_user_id.filter(|&id| id > 0)
                    } else {
                        None
                    }
                })
            })
        } else {
            None
        };
        let is_floated_in_chat = preferred_chat.is_some_and(|cid| {
            let floated_window = self
                .floating_tabs
                .windows_for_chat(cid)
                .into_iter()
                .any(|fw| match &fw.content {
                    FloatingTabContent::MiniApp(tab) => {
                        tab.app_id.as_deref() == Some(fapp_id.as_str())
                            || tab.webview.read(cx).active_fapp_id.as_deref()
                                == Some(fapp_id.as_str())
                            || fapp_record_matches_miniapp(
                                &rec,
                                &tab.bot_username,
                                &tab.short_name,
                            )
                    }
                    _ => false,
                });
            if floated_window {
                return true;
            }
            let (sanitized_bot, sanitized_short) =
                crate::components::bots::fapp_host::sanitized_fapp_compat_bot_and_short(&rec);
            let cmd_key = miniapp_cache_key(&cmd.bot_username, &cmd.short_name);
            let rec_key = miniapp_cache_key(&sanitized_bot, &sanitized_short);
            let guard = self.miniapps.local_bridge_state.read();
            guard
                .floating_miniapps_by_chat
                .get(&cid)
                .is_some_and(|set| set.contains(&cmd_key) || set.contains(&rec_key))
        });

        if !is_server_webmcp_fapp_authorized_for_chat_with_companion(
            preferred_chat,
            caller_peer_bot_id,
            target_owner_bot_id,
            flagship_companion_bot_id,
            is_floated_in_chat,
        ) {
            let _ = self.client.send_webmcp_result(MiniAppWebMcpResponse {
                request_id: cmd.request_id.clone(),
                ok: false,
                error: Some(
                    "该小程序未拖入当前对话，当前助手无权访问。请先将右侧栏中的小程序标签页拖入当前对话窗口后再操作。"
                        .to_string(),
                ),
                control_mode: MiniAppControlMode::Idle,
                ..Default::default()
            });
            return true;
        }

        let (_want_offline, explicit_offline, explicit_online) = resolve_webmcp_launch_mode_flags(
            &cmd.arguments,
            &cmd.short_name,
            cmd.app_id.as_deref(),
            cmd.arguments
                .get("start_param")
                .and_then(serde_json::Value::as_str),
        );
        if explicit_online {
            return false;
        }
        if cmd
            .arguments
            .get("open_in_ui")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            return false;
        }
        if !explicit_offline {
            if let Some(ov) = self.find_miniapp_entity_for_target(
                preferred_chat,
                &cmd.bot_username,
                &cmd.short_name,
                cx,
            ) {
                if !ov.read(cx).fapp_offline_mode {
                    return false;
                }
            }
        }

        let mut cmd_owned = cmd.clone();
        let leaked_leases =
            crate::views::app_shell::local_miniapp_bridge::strip_host_file_leases_recursive(
                &mut cmd_owned.arguments,
            );
        if !leaked_leases.is_empty() {
            fabushi_harness::miniapp::global_host_file_lease_registry()
                .revoke_leases(&leaked_leases);
        }

        let request = if cmd_owned.operation == "call_tool" {
            let Some(tool_name) = cmd_owned
                .tool_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            if fabushi_harness::miniapp::BUILTIN_DOM_FALLBACK_TOOLS
                .iter()
                .any(|b| b.eq_ignore_ascii_case(tool_name))
            {
                return false;
            }
            let manifest_requires_webmcp = self
                .miniapps
                .installed_miniapps
                .iter()
                .chain(self.miniapps.catalog_miniapps.iter())
                .find(|e| {
                    e.app_id.eq_ignore_ascii_case(&fapp_id)
                        || (e
                            .bot_username
                            .trim()
                            .trim_start_matches('@')
                            .eq_ignore_ascii_case(
                                cmd_owned.bot_username.trim().trim_start_matches('@'),
                            )
                            && e.short_name
                                .trim()
                                .eq_ignore_ascii_case(cmd_owned.short_name.trim()))
                })
                .and_then(|e| e.capability_manifest.as_ref())
                .and_then(|m| m.tools.iter().find(|t| t.name == tool_name))
                .is_some_and(|t| {
                    t.execution_surface
                        == gpui_telegram_proto::miniapp_contracts::MiniAppExecutionSurface::WebMcp
                });
            if manifest_requires_webmcp || !host.can_invoke_headless_wasm(&fapp_id, tool_name) {
                return false;
            }
            let mut wasm_args = cmd_owned.arguments.clone();
            crate::views::app_shell::local_miniapp_bridge::strip_webmcp_routing_meta_keys(
                &mut wasm_args,
            );
            fabushi_harness::apps::HeadlessWasmToolRequest {
                app_id: fapp_id.clone(),
                op: fabushi_harness::apps::HeadlessWasmOp::AiTool,
                tool_name: tool_name.to_string(),
                args: wasm_args,
                staged_files: Vec::new(),
                limits: None,
            }
        } else {
            let Some(uri) = cmd_owned
                .resource_uri
                .as_deref()
                .or_else(|| {
                    cmd_owned
                        .arguments
                        .get("resource_uri")
                        .and_then(serde_json::Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return false;
            };
            let has_logic_wasm = rec.status == fabushi_harness::apps::InstalledAppStatus::Active
                && rec
                    .manifest
                    .entry
                    .logic_wasm
                    .as_deref()
                    .is_some_and(|p| !p.trim().is_empty());
            if !has_logic_wasm {
                return false;
            }
            fabushi_harness::apps::HeadlessWasmToolRequest {
                app_id: fapp_id.clone(),
                op: fabushi_harness::apps::HeadlessWasmOp::ReadResource {
                    uri: uri.to_string(),
                },
                tool_name: String::new(),
                args: serde_json::json!({ "resource_uri": uri }),
                staged_files: Vec::new(),
                limits: None,
            }
        };

        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            let (outcome, rev) = app
                .background_executor()
                .spawn(async move {
                    let out = host.try_invoke_headless_wasm(request);
                    let rev = host.current_state_revision();
                    (out, rev)
                })
                .await;
            let _ = weak.update(app, |shell, cx| {
                match outcome {
                    fabushi_harness::apps::HeadlessWasmOutcome::Executed(exec) => {
                        let origin = format!("fabushi-app://{fapp_id}");
                        let should_notify = exec.state_mutated
                            || exec
                                .emitted_events
                                .iter()
                                .any(|e| e.kind == "state_invalidated" || e.kind == "ai.state");
                        let summary_clone = exec.state_summary.clone();
                        let _ = shell.client.send_webmcp_result(MiniAppWebMcpResponse {
                            request_id: cmd_owned.request_id.clone(),
                            ok: true,
                            result: exec.result,
                            error: None,
                            tools: Vec::new(),
                            state_summary: exec.state_summary,
                            control_mode: MiniAppControlMode::Idle,
                            resources: None,
                            observed_origin: Some(origin.clone()),
                            iframe_origin: Some(origin),
                            app_ready: true,
                            execution_surface: Some(
                                gpui_telegram_proto::miniapp_contracts::MiniAppExecutionSurface::HeadlessWasm,
                            ),
                            tab_id: None,
                        });
                        if should_notify {
                            let _ = shell.notify_open_offline_fapp_state_invalidated(
                                crate::views::app_shell::shell_state::LocalFappStateInvalidation {
                                    app_id: fapp_id,
                                    bot_username: cmd_owned.bot_username,
                                    short_name: cmd_owned.short_name,
                                    tool_name: cmd_owned
                                        .tool_name
                                        .unwrap_or_else(|| cmd_owned.operation.clone()),
                                    mutated_keys: exec.mutated_keys,
                                    revision: rev,
                                    state_summary: summary_clone,
                                },
                                cx,
                            );
                        }
                    }
                    fabushi_harness::apps::HeadlessWasmOutcome::ToolError(err)
                    | fabushi_harness::apps::HeadlessWasmOutcome::SandboxFault(err) => {
                        let _ = shell.client.send_webmcp_result(MiniAppWebMcpResponse {
                            request_id: cmd_owned.request_id,
                            ok: false,
                            error: Some(err),
                            control_mode: MiniAppControlMode::Idle,
                            execution_surface: Some(
                                gpui_telegram_proto::miniapp_contracts::MiniAppExecutionSurface::HeadlessWasm,
                            ),
                            ..Default::default()
                        });
                    }
                    fabushi_harness::apps::HeadlessWasmOutcome::FallbackToWebMcp { .. } => {
                        if let Err(size_err) =
                            crate::views::app_shell::local_miniapp_bridge::enforce_tier2_webmcp_file_size_limit(
                                &cmd_owned.arguments,
                            )
                        {
                            let _ = shell.client.send_webmcp_result(MiniAppWebMcpResponse {
                                request_id: cmd_owned.request_id,
                                ok: false,
                                error: Some(size_err),
                                control_mode: MiniAppControlMode::Idle,
                                ..Default::default()
                            });
                            return;
                        }
                        cmd_owned.arguments = fabushi_harness::miniapp::strip_oversized_inline_content(
                            &cmd_owned.arguments,
                            fabushi_harness::miniapp::DEFAULT_LOCAL_MAX_INLINE_FILE_BYTES,
                        );
                        shell.launch_miniapp_for_webmcp(cmd_owned, cx);
                    }
                }
            });
        })
        .detach();
        true
    }

    fn fail_pending_webmcp_commands_all(
        &mut self,
        cmds: &[gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand],
        error: &str,
    ) {
        for cmd in cmds {
            if let Some(waiter) = self.miniapps.local_webmcp_waiters.remove(&cmd.request_id) {
                let _ = waiter.send(MiniAppWebMcpResponse {
                    request_id: cmd.request_id.clone(),
                    ok: false,
                    error: Some(error.to_string()),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
            } else if self.is_authenticated {
                let _ = self.client.send_webmcp_result(MiniAppWebMcpResponse {
                    request_id: cmd.request_id.clone(),
                    ok: false,
                    error: Some(error.to_string()),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
            }
        }
        if !cmds.is_empty() && self.miniapps.local_webmcp_waiters.is_empty() {
            if let Some(ref mut ps) = self.miniapps.floating_pip_status {
                if ps.mode == MiniAppControlMode::AiControlling {
                    ps.mode = MiniAppControlMode::Idle;
                    ps.active_tool = None;
                    ps.status_text = error.to_string();
                }
            }
        }
    }

    /// Handles bot-driven `webmcp_tabs` (`manage_tabs`) commands (`list`, `focus`/`switch`/`select`,
    /// `close`) strictly scoped to the caller's chat so bots can inspect and manage open Mini App
    /// (online Web App) and Plugin (offline `.fapp`) tabs autonomously without leaking across chats.
    fn handle_webmcp_manage_tabs(
        &mut self,
        cmd: gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand,
        cx: &mut Context<Self>,
    ) {
        self.ensure_active_side_panel_chat_bound(cx);
        let active_chat_id = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let scoped_chat = (cmd.chat_id > 0)
            .then_some(cmd.chat_id as u64)
            .or(active_chat_id);
        let action = cmd
            .arguments
            .get("action")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("list")
            .to_ascii_lowercase();
        let target_tid = cmd
            .arguments
            .get("tab_id")
            .or_else(|| cmd.arguments.get("target_tab_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        self.sync_local_miniapp_bridge_snapshot(cx);

        let snapshot_for_chat = |shell: &Self| {
            let guard = shell.miniapps.local_bridge_state.read();
            let cid = scoped_chat.unwrap_or(0);
            let tabs = guard
                .open_tabs_by_chat
                .get(&cid)
                .cloned()
                .unwrap_or_default();
            let active_tid = guard.active_tab_id_by_chat.get(&cid).cloned();
            (cid, tabs, active_tid)
        };

        match action.as_str() {
            "list" => {
                let (cid, tabs, active_tid) = snapshot_for_chat(self);
                let result = serde_json::json!({
                    "success": true,
                    "action": "list",
                    "chat_id": cid,
                    "active_tab_id": active_tid,
                    "count": tabs.len(),
                    "tabs": tabs,
                });
                self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: true,
                    result,
                    tab_id: active_tid,
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
            }
            "focus" | "switch" | "select" => {
                let Some(want_tid) = target_tid else {
                    self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        error: Some("'tab_id' is required for focus/switch action".to_string()),
                        control_mode: MiniAppControlMode::Idle,
                        ..Default::default()
                    });
                    return;
                };
                let Some((is_floating, resolved_tid, ov)) =
                    self.find_miniapp_tab_by_id(scoped_chat, &want_tid, cx)
                else {
                    let (_, tabs, _) = snapshot_for_chat(self);
                    let valid_ids: Vec<&str> = tabs.iter().map(|t| t.tab_id.as_str()).collect();
                    self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        error: Some(format!(
                            "Tab '{want_tid}' was not found in this chat. Available tab_ids: [{}]",
                            valid_ids.join(", ")
                        )),
                        control_mode: MiniAppControlMode::Idle,
                        ..Default::default()
                    });
                    return;
                };
                let is_for_active_chat = scoped_chat.is_none() || scoped_chat == active_chat_id;
                if is_floating {
                    if let Some(fw) = self
                        .floating_tabs
                        .windows
                        .iter_mut()
                        .find(|w| w.id == resolved_tid)
                    {
                        fw.collapsed = false;
                    }
                    self.floating_tabs.bring_to_front(&resolved_tid);
                    if is_for_active_chat {
                        self.miniapps.miniapp_overlay = Some(ov.clone());
                        self.miniapps.is_miniapp_minimized = false;
                        self.bring_floating_window_native_front(&resolved_tid, cx);
                    }
                } else if is_for_active_chat {
                    if self.active_panel != ActiveWorkspacePanel::Chats {
                        self.leave_browser_panel_if_active(cx);
                        self.active_panel = ActiveWorkspacePanel::Chats;
                        self.nav_rail.update(cx, |nr, ncx| {
                            nr.select(NavDestination::Chats);
                            ncx.notify();
                        });
                    }
                    self.miniapps.miniapp_overlay = Some(ov.clone());
                    self.miniapps.is_miniapp_minimized = false;
                    self.select_side_panel_miniapp_tab(resolved_tid.clone(), cx);
                } else if let Some(cid) = scoped_chat {
                    if let Some(sp) = self.bot_fusion.side_panel_by_chat.get_mut(&cid) {
                        sp.select_miniapp_tab(&resolved_tid);
                    }
                }
                self.sync_local_miniapp_bridge_snapshot(cx);
                let (cid, tabs, active_tid) = snapshot_for_chat(self);
                self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: true,
                    result: serde_json::json!({
                        "success": true,
                        "action": "focus",
                        "chat_id": cid,
                        "tab_id": resolved_tid,
                        "active_tab_id": active_tid,
                        "count": tabs.len(),
                        "tabs": tabs,
                    }),
                    tab_id: Some(resolved_tid),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
                cx.notify();
            }
            "close" => {
                let Some(want_tid) = target_tid else {
                    self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        error: Some("'tab_id' is required for close action".to_string()),
                        control_mode: MiniAppControlMode::Idle,
                        ..Default::default()
                    });
                    return;
                };
                let Some((is_floating, resolved_tid, _ov)) =
                    self.find_miniapp_tab_by_id(scoped_chat, &want_tid, cx)
                else {
                    let (_, tabs, _) = snapshot_for_chat(self);
                    let valid_ids: Vec<&str> = tabs.iter().map(|t| t.tab_id.as_str()).collect();
                    self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                        request_id: cmd.request_id,
                        ok: false,
                        error: Some(format!(
                            "Tab '{want_tid}' was not found in this chat. Available tab_ids: [{}]",
                            valid_ids.join(", ")
                        )),
                        control_mode: MiniAppControlMode::Idle,
                        ..Default::default()
                    });
                    return;
                };
                if is_floating {
                    self.close_floating_window(&resolved_tid, cx);
                } else if self
                    .bot_fusion
                    .side_panel
                    .miniapp_tabs
                    .iter()
                    .any(|t| t.instance_id == resolved_tid)
                {
                    self.close_side_panel_miniapp_tab(resolved_tid.clone(), cx);
                } else if let Some((_, tab)) = self.bot_fusion.detach_miniapp_tab_any_chat(&resolved_tid)
                {
                    tab.webview.update(cx, |w, wcx| {
                        w.close();
                        wcx.notify();
                    });
                }
                self.sync_local_miniapp_bridge_snapshot(cx);
                let (cid, tabs, active_tid) = snapshot_for_chat(self);
                self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: true,
                    result: serde_json::json!({
                        "success": true,
                        "action": "close",
                        "chat_id": cid,
                        "closed_tab_id": resolved_tid,
                        "active_tab_id": active_tid,
                        "count": tabs.len(),
                        "tabs": tabs,
                    }),
                    tab_id: active_tid,
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
                cx.notify();
            }
            other => {
                self.send_webmcp_response_direct(MiniAppWebMcpResponse {
                    request_id: cmd.request_id,
                    ok: false,
                    error: Some(format!(
                        "Unsupported webmcp_tabs action '{other}'. Use 'list', 'focus', or 'close'."
                    )),
                    control_mode: MiniAppControlMode::Idle,
                    ..Default::default()
                });
            }
        }
    }

    pub fn launch_miniapp_for_webmcp(
        &mut self,
        mut cmd: gpui_telegram_proto::miniapp_contracts::MiniAppWebMcpCommand,
        cx: &mut Context<Self>,
    ) {
        use crate::views::app_shell::shell_state::{MiniAppTabOpenPolicy, MiniAppTabRuntimeFilter};

        if cmd.operation == "manage_tabs" {
            self.handle_webmcp_manage_tabs(cmd, cx);
            return;
        }

        let want_takeover = cmd.operation == "request_takeover";
        let mode = if want_takeover {
            gpui_telegram_proto::miniapp_contracts::MiniAppControlMode::WaitingForTakeover
        } else {
            gpui_telegram_proto::miniapp_contracts::MiniAppControlMode::AiControlling
        };
        let app_title_opt = (!cmd.app_title.trim().is_empty()).then_some(cmd.app_title.as_str());
        let status_text = cmd
            .status_message
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if want_takeover {
                    "AI 请求您接管控制".to_string()
                } else if cmd.operation == "read_resource" {
                    format!(
                        "AI 正在读取资源: {}",
                        cmd.resource_uri.as_deref().unwrap_or(&cmd.operation)
                    )
                } else {
                    let raw = cmd.tool_name.as_deref().unwrap_or(&cmd.operation);
                    format!(
                        "AI 正在操控: {}",
                        format_miniapp_tool_display_label(raw, app_title_opt)
                    )
                }
            });
        self.miniapps.floating_pip_status =
            Some(crate::views::app_shell::shell_state::FloatingPipStatus {
                bot_username: cmd.bot_username.trim_start_matches('@').to_string(),
                short_name: cmd.short_name.clone(),
                chat_id: cmd.chat_id,
                bot_user_id: cmd.bot_user_id.max(0) as u64,
                app_title: cmd.app_title.clone(),
                mode,
                status_text: status_text.clone(),
                active_tool: cmd
                    .tool_name
                    .clone()
                    .or_else(|| (cmd.operation == "read_resource").then(|| cmd.resource_uri.clone()).flatten()),
            });

        self.ensure_active_side_panel_chat_bound(cx);
        let preferred_chat = (cmd.chat_id > 0).then_some(cmd.chat_id as u64);
        let raw_cmd_app_id = cmd
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cmd_app_id = raw_cmd_app_id
            .map(crate::views::app_shell::local_miniapp_bridge::strip_fabushi_app_uri_prefix)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let start_param = cmd
            .arguments
            .get("start_param")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Parse the shared tab placement (`open_in`, `tab_id`) & offline/online routing contract
        // BEFORE matching an open tab so online Mini Apps and offline `.fapp` Plugins NEVER
        // accidentally overwrite each other and bots can target exact tabs cleanly.
        let tab_policy = resolve_webmcp_tab_policy(&cmd.arguments);
        let explicit_open_in_replace_tab = cmd
            .arguments
            .get("open_in")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .is_some_and(|v| {
                v.eq_ignore_ascii_case("tab")
                    || v.eq_ignore_ascii_case("specific_tab")
                    || v.eq_ignore_ascii_case("specific-tab")
            });
        let explicit_launch_intent = cmd
            .arguments
            .get("explicit_launch")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            || cmd.arguments.get("open_in").is_some();
        let (want_offline, explicit_offline_requested, want_online) =
            resolve_webmcp_launch_mode_flags(
                &cmd.arguments,
                &cmd.short_name,
                raw_cmd_app_id,
                start_param.as_deref(),
            );
        if cmd.operation == "call_tool" {
            crate::views::app_shell::local_miniapp_bridge::strip_webmcp_routing_meta_keys(
                &mut cmd.arguments,
            );
        }

        let mut installed_fapp = self
            .resolve_installed_fapp_for_webmcp(&cmd.bot_username, &cmd.short_name)
            .or_else(|| {
                cmd_app_id
                    .as_deref()
                    .and_then(|aid| self.resolve_installed_fapp_for_webmcp(aid, aid))
            });

        // If AI explicitly requested Plugin/offline mode for the bundled official flagship `.fapp`
        // before local `.fapp` hydration completed, install/sync it on demand (respecting explicit
        // user uninstall tombstones via `ensure_flagship_fapp_ready`).
        if want_offline && installed_fapp.is_none() {
            let targets_flagship = cmd_app_id
                .as_deref()
                .is_some_and(|aid| {
                    aid.eq_ignore_ascii_case(fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID)
                })
                || crate::components::bots::fapp_host::fapp_matches_miniapp(
                    fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID,
                    Some("fabushi_bot"),
                    Some("fabushi"),
                    &cmd.bot_username,
                    &cmd.short_name,
                );
            if targets_flagship && self.ensure_flagship_fapp_ready(cx).is_ok() {
                installed_fapp = self
                    .resolve_installed_fapp_for_webmcp(&cmd.bot_username, &cmd.short_name)
                    .or_else(|| {
                        self.resolve_installed_fapp_for_webmcp(
                            fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID,
                            fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_ID,
                        )
                    });
            }
        }

        let target_is_offline_only = installed_fapp
            .as_ref()
            .is_some_and(|(_, offline_only)| *offline_only);

        // Determine runtime filter for `ReuseSameKindOrNew`:
        // - Online Mini App requests ONLY match online tabs (never overwrite/hijack a Plugin tab).
        // - Offline `.fapp` Plugin requests ONLY match offline Plugin tabs (never overwrite/hijack an online tab).
        // - Routine `call_tool`/`read_resource`/`request_takeover` without `kind`/`mode`/`open_in`
        //   accepts any open tab for that app so bots seamlessly operate whichever tab is open.
        let runtime_filter = if want_offline {
            MiniAppTabRuntimeFilter::OfflinePluginOnly
        } else if want_online {
            MiniAppTabRuntimeFilter::OnlineMiniAppOnly
        } else if cmd.operation == "discover" && explicit_launch_intent {
            if target_is_offline_only {
                MiniAppTabRuntimeFilter::OfflinePluginOnly
            } else {
                MiniAppTabRuntimeFilter::OnlineMiniAppOnly
            }
        } else {
            MiniAppTabRuntimeFilter::Any
        };

        // Resolve existing target tab according to `tab_policy`:
        // - `NewTab` / `CurrentTab` (on discover/launch): skip reuse and proceed directly to launch
        //   so the requested new tab or explicit current-tab replacement happens cleanly.
        // - `SpecificTab(tid)`: look up ONLY that exact tab inside `preferred_chat` (fail closed if missing!).
        // - `ReuseSameKindOrNew`: find an open tab matching BOTH app AND `runtime_filter`.
        let matched_ov = match &tab_policy {
            MiniAppTabOpenPolicy::NewTab => None,
            MiniAppTabOpenPolicy::CurrentTab if cmd.operation == "discover" => None,
            MiniAppTabOpenPolicy::SpecificTab(target_tid) => {
                match self.find_miniapp_tab_by_id(preferred_chat, target_tid, cx) {
                    Some((_is_float, _resolved_tid, ov)) => {
                        // If caller explicitly passed `open_in: "tab"` to LOAD/REPLACE into this
                        // specific tab (e.g. via `launch_miniapp`), check whether the tab already
                        // hosts the same app & runtime mode; if NOT, skip reuse so the launch
                        // branch replaces `SpecificTab(target_tid)` cleanly!
                        let should_replace = explicit_open_in_replace_tab && cmd.operation == "discover" && {
                            let w = ov.read(cx);
                            let mode_differs = (want_offline && !w.fapp_offline_mode)
                                || (want_online && w.fapp_offline_mode);
                            let same_app = self
                                .find_miniapp_entity_for_target_filtered(
                                    preferred_chat,
                                    &cmd.bot_username,
                                    &cmd.short_name,
                                    cmd_app_id.as_deref(),
                                    (cmd.bot_user_id > 0).then_some(cmd.bot_user_id as u64),
                                    if want_offline {
                                        MiniAppTabRuntimeFilter::OfflinePluginOnly
                                    } else if want_online {
                                        MiniAppTabRuntimeFilter::OnlineMiniAppOnly
                                    } else {
                                        MiniAppTabRuntimeFilter::Any
                                    },
                                    cx,
                                )
                                .is_some_and(|e| e.entity_id() == ov.entity_id());
                            mode_differs || !same_app
                        };
                        if should_replace {
                            None
                        } else {
                            Some(ov)
                        }
                    }
                    None => {
                        self.sync_local_miniapp_bridge_snapshot(cx);
                        let valid_ids: Vec<String> = {
                            let guard = self.miniapps.local_bridge_state.read();
                            let cid = preferred_chat
                                .or_else(|| self.stage.read(cx).active_chat_id)
                                .unwrap_or(0);
                            guard
                                .open_tabs_by_chat
                                .get(&cid)
                                .map(|ts| ts.iter().map(|t| t.tab_id.clone()).collect())
                                .unwrap_or_default()
                        };
                        self.fail_pending_webmcp_commands_all(
                            &[cmd],
                            &format!(
                                "未找到指定的标签页 '{target_tid}'（当前会话打开的标签页: [{}]）。请先调用 webmcp_tabs(action=\"list\") 查看有效 tab_id，或使用 open_in=\"new_tab\"。",
                                valid_ids.join(", ")
                            ),
                        );
                        cx.notify();
                        return;
                    }
                }
            }
            MiniAppTabOpenPolicy::ReuseSameKindOrNew | MiniAppTabOpenPolicy::CurrentTab => self
                .find_miniapp_entity_for_target_filtered(
                    preferred_chat,
                    &cmd.bot_username,
                    &cmd.short_name,
                    cmd_app_id.as_deref(),
                    (cmd.bot_user_id > 0).then_some(cmd.bot_user_id as u64),
                    runtime_filter,
                    cx,
                ),
        };

        if let Some(ov) = matched_ov {
            let (
                has_ctx,
                is_loading,
                current_start_param,
                can_reload_for_start_param,
                has_active_work,
            ) = {
                let w = ov.read(cx);
                let has_ctx = w.active_bot.is_some()
                    || w.launch_context.is_some()
                    || w.fapp_offline_mode;
                let cur_sp = w
                    .launch_context
                    .as_ref()
                    .and_then(|c| c.init_data.start_param.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let active_work = w.has_active_background_work();
                let can_reload_sp = !w.fapp_offline_mode && !w.hosted_url_mode && !active_work;
                (has_ctx, w.is_loading, cur_sp, can_reload_sp, active_work)
            };

            let target_eid = ov.entity_id();
            let active_chat_id = resolve_active_target_chat_id(
                self.stage.read(cx).active_chat_id,
                self.sidebar.read(cx).active_chat_id,
            );
            let is_for_active_chat = preferred_chat.is_none() || preferred_chat == active_chat_id;

            // Always activate the matched MiniApp/Plugin visibly in the active chat (never stuck
            // behind `动态` or throttled in background power mode), while keeping background-chat
            // bots scoped to their own chat's side panel without hijacking the currently viewed chat.
            if is_for_active_chat && self.active_panel != ActiveWorkspacePanel::Chats {
                self.leave_browser_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.nav_rail.update(cx, |nr, ncx| {
                    nr.select(NavDestination::Chats);
                    ncx.notify();
                });
            }
            if let Some((win_id, win_chat_id)) = self
                .floating_tabs
                .windows
                .iter()
                .find(|fw| {
                    matches!(&fw.content, FloatingTabContent::MiniApp(t) if t.webview.entity_id() == target_eid)
                })
                .map(|fw| (fw.id.clone(), fw.bound_chat_id))
            {
                if active_chat_id == Some(win_chat_id) {
                    if let Some(fw) = self
                        .floating_tabs
                        .windows
                        .iter_mut()
                        .find(|w| w.id == win_id)
                    {
                        fw.collapsed = false;
                    }
                    self.floating_tabs.bring_to_front(&win_id);
                    self.miniapps.miniapp_overlay = Some(ov.clone());
                    self.miniapps.is_miniapp_minimized = false;
                    self.bring_floating_window_native_front(&win_id, cx);
                } else if is_for_active_chat {
                    self.dock_floating_window_to_side_panel(&win_id, cx);
                } else if let Some(fw) = self
                    .floating_tabs
                    .windows
                    .iter_mut()
                    .find(|w| w.id == win_id)
                {
                    fw.collapsed = false;
                }
            } else if let Some(inst_id) = self
                .bot_fusion
                .side_panel
                .miniapp_tabs
                .iter()
                .find(|t| t.webview.entity_id() == target_eid)
                .map(|t| t.instance_id.clone())
            {
                if is_for_active_chat {
                    self.miniapps.is_miniapp_minimized = false;
                    self.select_side_panel_miniapp_tab(inst_id, cx);
                }
            } else if let Some(cid) = preferred_chat {
                if let Some(sp) = self.bot_fusion.side_panel_by_chat.get_mut(&cid) {
                    if let Some(inst_id) = sp
                        .miniapp_tabs
                        .iter()
                        .find(|t| t.webview.entity_id() == target_eid)
                        .map(|t| t.instance_id.clone())
                    {
                        sp.select_miniapp_tab(&inst_id);
                    }
                }
            } else if is_for_active_chat {
                self.miniapps.miniapp_overlay = Some(ov.clone());
                self.miniapps.is_miniapp_minimized = false;
            }
            if has_ctx {
                let wants_new_start_param = !is_loading
                    && cmd.operation == "discover"
                    && start_param.is_some()
                    && start_param != current_start_param;
                if wants_new_start_param {
                    let bot_un = cmd.bot_username.clone();
                    let short = cmd.short_name.clone();
                    let reload_policy = if has_active_work
                        && matches!(tab_policy, MiniAppTabOpenPolicy::ReuseSameKindOrNew)
                    {
                        MiniAppTabOpenPolicy::NewTab
                    } else if can_reload_for_start_param {
                        ov.read(cx)
                            .host_tab_id
                            .clone()
                            .map(MiniAppTabOpenPolicy::SpecificTab)
                            .unwrap_or(MiniAppTabOpenPolicy::ReuseSameKindOrNew)
                    } else {
                        MiniAppTabOpenPolicy::NewTab
                    };
                    if let Some(obj) = cmd.arguments.as_object_mut() {
                        obj.insert("_fabushi_target_offline".to_string(), serde_json::json!(false));
                        if let MiniAppTabOpenPolicy::SpecificTab(ref tid) = reload_policy {
                            obj.insert("_fabushi_bound_tab_id".to_string(), serde_json::json!(tid));
                        }
                    }
                    self.miniapps.pending_webmcp_commands.push_back(cmd);
                    self.launch_miniapp_with_url_inner(
                        &bot_un,
                        &short,
                        preferred_chat,
                        MiniAppLaunchMode::CompactSheet,
                        start_param,
                        None,
                        !matches!(reload_policy, MiniAppTabOpenPolicy::NewTab),
                        true,
                        reload_policy,
                        want_online,
                        cx,
                    );
                    cx.notify();
                    return;
                }
                ov.update(cx, |w, wcx| {
                    w.disclaimer_accepted = true;
                    w.is_open = true;
                    w.is_floating_pip = false;
                    if w.last_load_error.is_some() || w.has_native_webview_posture_mismatch() {
                        w.reload_webview();
                    }
                    w.dispatch_webmcp_command(cmd);
                    w.probe_webmcp_ready();
                    wcx.notify();
                });
                cx.notify();
                return;
            }
            if is_loading {
                let bound_tid = ov.read(cx).host_tab_id.clone();
                let target_off = ov.read(cx).fapp_offline_mode;
                if let Some(obj) = cmd.arguments.as_object_mut() {
                    obj.insert(
                        "_fabushi_target_offline".to_string(),
                        serde_json::json!(target_off),
                    );
                    if let Some(tid) = bound_tid {
                        obj.insert("_fabushi_bound_tab_id".to_string(), serde_json::json!(tid));
                    }
                }
                self.miniapps.pending_webmcp_commands.push_back(cmd);
                ov.update(cx, |w, wcx| {
                    w.disclaimer_accepted = true;
                    w.is_open = true;
                    w.is_floating_pip = false;
                    wcx.notify();
                });
                cx.notify();
                return;
            }
        }

        let bot_un = cmd.bot_username.clone();
        let short = cmd.short_name.clone();
        let src_chat = (cmd.chat_id > 0).then_some(cmd.chat_id as u64);

        let host_offline = self
            .miniapps
            .fapp_host
            .as_ref()
            .is_some_and(|h| h.is_offline_mode());
        let no_server_session = !self.is_authenticated || self.capture_client_fence().is_none();

        let should_launch_offline_plugin = if let Some((ref fapp_id, is_offline_only)) = installed_fapp {
            let explicit_fapp_target = want_offline
                || short.trim().eq_ignore_ascii_case(fapp_id)
                || bot_un
                    .trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(fapp_id)
                || is_fabushi_app_uri(&short)
                || (bot_un.trim().is_empty()
                    && cmd_app_id
                        .as_deref()
                        .is_some_and(|aid| aid.eq_ignore_ascii_case(fapp_id)));
            !want_online
                && (is_offline_only || explicit_fapp_target || host_offline || no_server_session)
        } else {
            false
        };

        if let Some(obj) = cmd.arguments.as_object_mut() {
            obj.insert(
                "_fabushi_target_offline".to_string(),
                serde_json::json!(should_launch_offline_plugin),
            );
            if let MiniAppTabOpenPolicy::SpecificTab(ref tid) = tab_policy {
                obj.insert("_fabushi_bound_tab_id".to_string(), serde_json::json!(tid));
            }
        }
        self.miniapps.pending_webmcp_commands.push_back(cmd);

        if should_launch_offline_plugin {
            if let Some((fapp_id, is_offline_only)) = installed_fapp {
                let bound_tid_opt = match &tab_policy {
                    MiniAppTabOpenPolicy::SpecificTab(tid) => Some(tid.clone()),
                    _ => None,
                };
                if self
                    .launch_installed_fapp_offline_with_policy(
                        &fapp_id,
                        src_chat,
                        tab_policy.clone(),
                        false,
                        cx,
                    )
                    .is_some()
                {
                    return;
                }
                if is_offline_only
                    || no_server_session
                    || explicit_offline_requested
                    || matches!(tab_policy, MiniAppTabOpenPolicy::SpecificTab(_))
                {
                    let dropped = self.take_matching_pending_webmcp_commands_for_fapp_tab(
                        &bot_un,
                        &short,
                        &fapp_id,
                        &short,
                        bound_tid_opt.as_deref(),
                    );
                    self.fail_pending_webmcp_commands_all(
                        &dropped,
                        &format!("无法启动离线插件 {fapp_id}"),
                    );
                    cx.notify();
                    return;
                }
            }
        } else if explicit_offline_requested {
            let dropped = self.take_matching_pending_webmcp_commands_with_app_id(
                &bot_un,
                &short,
                cmd_app_id.as_deref(),
            );
            self.fail_pending_webmcp_commands_all(
                &dropped,
                "未找到本地已安装的离线插件 (.fapp)，无法以插件模式打开",
            );
            cx.notify();
            return;
        } else if no_server_session {
            let dropped = self.take_matching_pending_webmcp_commands_with_app_id(
                &bot_un,
                &short,
                cmd_app_id.as_deref(),
            );
            self.fail_pending_webmcp_commands_all(
                &dropped,
                "离线模式下未找到对应的已安装 .fapp 插件",
            );
            cx.notify();
            return;
        } else if bot_un.trim().trim_start_matches('@').is_empty() || short.trim().is_empty() {
            let dropped = self.take_matching_pending_webmcp_commands_with_app_id(
                &bot_un,
                &short,
                cmd_app_id.as_deref(),
            );
            self.fail_pending_webmcp_commands_all(
                &dropped,
                &format!(
                    "未找到本地已安装的 .fapp 插件「{}」，且缺少在线小程序 bot_username/short_name",
                    short.trim()
                ),
            );
            cx.notify();
            return;
        }

        self.launch_miniapp_with_url_inner(
            &bot_un,
            &short,
            src_chat,
            MiniAppLaunchMode::CompactSheet,
            start_param,
            None,
            false,
            true,
            tab_policy,
            want_online,
            cx,
        );
        cx.notify();
    }

    /// Restores an already-running ONLINE Web App Mini App if it is currently floating in the
    /// active chat or docked as a tab in the right sidebar, avoiding a fresh `/launch` request.
    ///
    /// Strictly ignores offline `.fapp` Plugin tabs (`!w.fapp_offline_mode`) so online Mini Apps
    /// and offline Plugins always coexist simultaneously in separate tabs.
    pub fn try_restore_running_miniapp(
        &mut self,
        bot_username: &str,
        short_name: &str,
        start_param: Option<&str>,
        custom_url: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let bot_un = bot_username.trim().trim_start_matches('@');
        let short = short_name.trim();
        if bot_un.is_empty() || short.is_empty() {
            return false;
        }
        let server_base = self.client.http_client.base_url.clone();
        let active_chat_id = self.stage.read(cx).active_chat_id;

        let matches_entity = |ov: &gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>| -> bool {
            let w = ov.read(cx);
            if w.fapp_offline_mode {
                return false;
            }
            let is_live = w.active_bot.is_some() || w.launch_context.is_some() || w.is_loading;
            if !is_live {
                return false;
            }
            let running_bot = w.bot_username.trim().trim_start_matches('@');
            let bot_matches = (!running_bot.is_empty() && running_bot.eq_ignore_ascii_case(bot_un))
                || (w.bot_id > 0 && bot_un.parse::<u64>().ok() == Some(w.bot_id));
            let running_short = if w.is_loading && !w.launching_short_name.is_empty() {
                w.launching_short_name.clone()
            } else {
                w.current_short_name()
            };
            let url_matches = match custom_url {
                None => true,
                Some(cu) => {
                    normalize_miniapp_url_for_reuse(cu, &server_base, bot_un, short)
                        == normalize_miniapp_url_for_reuse(
                            &w.url,
                            &server_base,
                            running_bot,
                            &running_short,
                        )
                }
            };
            let short_matches = running_short.eq_ignore_ascii_case(short)
                || (short.eq_ignore_ascii_case("app") && custom_url.is_some() && url_matches);
            let req_sp = start_param.map(str::trim).filter(|s| !s.is_empty());
            let running_sp = w
                .launch_context
                .as_ref()
                .and_then(|c| c.init_data.start_param.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let sp_matches = req_sp.is_none() || req_sp == running_sp;
            bot_matches && short_matches && url_matches && sp_matches
        };

        // 1. Check floating windows bound to the currently active chat.
        if let Some(cid) = active_chat_id {
            let matched_float = self
                .floating_tabs
                .windows_for_chat(cid)
                .into_iter()
                .rev()
                .find_map(|fw| match &fw.content {
                    FloatingTabContent::MiniApp(tab) if matches_entity(&tab.webview) => {
                        Some((fw.id.clone(), tab.webview.clone()))
                    }
                    _ => None,
                });
            if let Some((win_id, ov)) = matched_float {
                if let Some(fw) = self
                    .floating_tabs
                    .windows
                    .iter_mut()
                    .find(|w| w.id == win_id)
                {
                    fw.collapsed = false;
                }
                self.floating_tabs.bring_to_front(&win_id);
                self.miniapps.pending_miniapp_confirm = None;
                self.miniapps.miniapp_overlay = Some(ov.clone());
                self.drain_queued_webmcp_into_entity(&ov, bot_un, short, cx);
                self.bring_floating_window_native_front(&win_id, cx);
                cx.notify();
                return true;
            }
        }

        // 2. Check docked MiniApp tabs in the right sidebar.
        let matched_side = self
            .bot_fusion
            .side_panel
            .miniapp_tabs
            .iter()
            .find(|t| matches_entity(&t.webview))
            .map(|t| (t.instance_id.clone(), t.webview.clone()));
        if let Some((inst_id, ov)) = matched_side {
            if self.active_panel != ActiveWorkspacePanel::Chats {
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.nav_rail.update(cx, |nr, ncx| {
                    nr.select(NavDestination::Chats);
                    ncx.notify();
                });
            }
            self.miniapps.pending_miniapp_confirm = None;
            self.miniapps.is_miniapp_minimized = false;
            self.select_side_panel_miniapp_tab(inst_id, cx);
            self.drain_queued_webmcp_into_entity(&ov, bot_un, short, cx);
            cx.notify();
            return true;
        }

        false
    }

    fn drain_queued_webmcp_into_entity(
        &mut self,
        ov: &gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>,
        bot_un: &str,
        short: &str,
        cx: &mut Context<Self>,
    ) {
        let (has_existing_ctx, actual_bot, actual_short, target_tab_id, target_is_offline) = {
            let w = ov.read(cx);
            (
                w.active_bot.is_some() || w.launch_context.is_some() || w.fapp_offline_mode,
                w.bot_username.trim().trim_start_matches('@').to_string(),
                w.current_short_name(),
                w.host_tab_id.clone(),
                w.fapp_offline_mode,
            )
        };
        let mut queued_cmds = if has_existing_ctx {
            let mut cmds = self.take_matching_pending_webmcp_commands_for_tab(
                bot_un,
                short,
                None,
                target_tab_id.as_deref(),
                Some(target_is_offline),
            );
            if !actual_bot.is_empty()
                && (!actual_bot.eq_ignore_ascii_case(bot_un)
                    || !actual_short.eq_ignore_ascii_case(short))
            {
                cmds.extend(self.take_matching_pending_webmcp_commands_for_tab(
                    &actual_bot,
                    &actual_short,
                    None,
                    target_tab_id.as_deref(),
                    Some(target_is_offline),
                ));
            }
            cmds
        } else {
            Vec::new()
        };
        let has_queued_cmds = !queued_cmds.is_empty();
        ov.update(cx, |w, w_cx| {
            w.is_open = true;
            w.is_floating_pip = false;
            if has_queued_cmds {
                w.disclaimer_accepted = true;
            }
            w.menu_open = false;
            w.confirm_close_open = false;
            if w.last_load_error.is_some() {
                w.reload_webview();
            }
            for cmd in queued_cmds.drain(..) {
                w.dispatch_webmcp_command(cmd);
            }
            w_cx.notify();
        });
    }

    /// Resolves whether `(bot_username, short_name)` supports BOTH online Web and offline `.fapp`
    /// modes, returning a [`PendingMiniAppLaunchChoice`] describing its installed status, version,
    /// and paired online URL.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_dual_mode_fapp_for_miniapp(
        &self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &gpui::App,
    ) -> Option<PendingMiniAppLaunchChoice> {
        let bot_un = bot_username.trim().trim_start_matches('@');
        let short = short_name.trim();
        if bot_un.is_empty() && short.is_empty() {
            return None;
        }
        let installed_rec = self
            .miniapps
            .fapp_installed_records
            .iter()
            .find(|r| fapp_record_matches_miniapp(r, bot_un, short));
        let catalog_items =
            merge_available_fapp_catalog(&self.content_hub.read(cx).remote_fapp_catalog);
        let catalog_item = catalog_items
            .iter()
            .find(|item| fapp_catalog_item_matches_miniapp(item, bot_un, short));

        let (fapp_app_id, fapp_version, fapp_installed, title, description, fallback_online) =
            if let Some(rec) = installed_rec {
                let online_fallback = fapp_record_online_target(rec).and_then(|(_, _, url)| url);
                (
                    rec.app_id.clone(),
                    rec.version.clone(),
                    true,
                    rec.name.clone(),
                    rec.manifest.description.clone(),
                    online_fallback,
                )
            } else if let Some(item) = catalog_item {
                let online_fallback =
                    fapp_catalog_item_online_target(item).and_then(|(_, _, url)| url);
                (
                    item.id.clone(),
                    item.version.clone(),
                    false,
                    item.name.clone(),
                    item.description.clone(),
                    online_fallback,
                )
            } else {
                return None;
            };

        let catalog_online_url = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|a| {
                a.bot_username.eq_ignore_ascii_case(bot_un)
                    && a.short_name.eq_ignore_ascii_case(short)
                    && !a.web_url.trim().is_empty()
                    && !is_fabushi_app_uri(&a.web_url)
            })
            .map(|a| a.web_url.clone());
        let online_url = custom_url
            .filter(|u| !u.trim().is_empty() && !is_fabushi_app_uri(u))
            .or(catalog_online_url)
            .or(fallback_online);

        let catalog_title = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|a| {
                a.bot_username.eq_ignore_ascii_case(bot_un)
                    && a.short_name.eq_ignore_ascii_case(short)
            })
            .map(|a| a.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(title);

        Some(PendingMiniAppLaunchChoice {
            title: catalog_title,
            description,
            bot_username: bot_un.to_string(),
            short_name: short.to_string(),
            source_chat_id,
            launch_mode,
            start_param,
            online_url,
            fapp_app_id,
            fapp_version,
            fapp_installed,
        })
    }

    /// Launches a Mini-App explicitly in ONLINE Web mode (reusing only an existing ONLINE tab
    /// for the same app, never touching or overwriting an offline `.fapp` Plugin tab).
    #[allow(clippy::too_many_arguments)]
    pub fn launch_miniapp_online_explicit(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.miniapps.pending_launch_mode_choice = None;
        let online_only_url =
            custom_url.filter(|u| !u.trim().is_empty() && !is_fabushi_app_uri(u));
        self.launch_miniapp_with_url_inner(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            online_only_url,
            false,
            false,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            true,
            cx,
        );
    }

    /// Always opens an online Web App Mini App in a brand-new right-sidebar tab, leaving all
    /// existing Mini App and Plugin tabs untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn launch_miniapp_online_new_tab(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.miniapps.pending_launch_mode_choice = None;
        let online_only_url =
            custom_url.filter(|u| !u.trim().is_empty() && !is_fabushi_app_uri(u));
        self.launch_miniapp_with_url_inner(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            online_only_url,
            false,
            false,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::NewTab,
            true,
            cx,
        );
    }

    pub fn launch_miniapp_with_url(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if custom_url
            .as_deref()
            .is_some_and(|u| self.try_launch_fapp_uri(u, cx))
        {
            return;
        }
        // Offline `.fapp` packages now live under the dedicated「插件 (Plugins)」category and run
        // in their own tabs side-by-side without overwriting online Mini Apps. Normal Mini App
        // launches therefore open the online Web App directly instead of popping up a dual-mode picker.
        self.miniapps.pending_launch_mode_choice = None;
        self.launch_miniapp_with_url_inner(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            custom_url,
            false,
            false,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            false,
            cx,
        );
    }

    pub fn reload_miniapp_with_url(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.launch_miniapp_with_url_inner(
            bot_username,
            short_name,
            source_chat_id,
            launch_mode,
            start_param,
            custom_url,
            true,
            false,
            crate::views::app_shell::shell_state::MiniAppTabOpenPolicy::ReuseSameKindOrNew,
            true,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_miniapp_with_url_inner(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        force_reload: bool,
        start_minimized: bool,
        tab_policy: crate::views::app_shell::shell_state::MiniAppTabOpenPolicy,
        explicit_online_only: bool,
        cx: &mut Context<Self>,
    ) {
        use crate::views::app_shell::shell_state::{MiniAppTabOpenPolicy, MiniAppTabRuntimeFilter};

        if custom_url
            .as_deref()
            .is_some_and(|u| self.try_launch_fapp_uri(u, cx))
        {
            return;
        }
        if custom_url
            .as_deref()
            .is_some_and(|u| self.try_launch_fabushi_app_deep_link(u, cx))
        {
            return;
        }
        if custom_url
            .as_deref()
            .is_some_and(|u| self.try_handle_or_swallow_apple_deep_link(u, false, cx))
        {
            return;
        }
        let bot_un = bot_username.trim().trim_start_matches('@').to_string();
        let short = short_name.trim().to_string();
        if bot_un.is_empty() {
            if self.try_launch_standalone_hosted_or_fapp(&short, custom_url.as_deref(), cx) {
                return;
            }
        }
        let bg_target_chat = start_minimized.then_some(source_chat_id).flatten();
        if bot_un.is_empty() || short.is_empty() {
            if !explicit_online_only {
                if let Some((fapp_id, _)) = self.resolve_installed_fapp_for_webmcp(&bot_un, &short)
                {
                    if self
                        .launch_installed_fapp_offline_with_policy(
                            &fapp_id,
                            bg_target_chat,
                            tab_policy.clone(),
                            false,
                            cx,
                        )
                        .is_some()
                    {
                        return;
                    }
                }
            }
            let dropped = self.take_matching_pending_webmcp_commands(&bot_un, &short);
            if !dropped.is_empty() {
                self.fail_local_webmcp_waiters_for_commands(
                    &dropped,
                    "未找到对应的本地已安装 .fapp 插件，且缺少在线小程序目标标识",
                );
                cx.notify();
            }
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            if !explicit_online_only {
                if let Some((fapp_id, _)) = self.resolve_installed_fapp_for_webmcp(&bot_un, &short)
                {
                    if self
                        .launch_installed_fapp_offline_with_policy(
                            &fapp_id,
                            bg_target_chat,
                            tab_policy.clone(),
                            false,
                            cx,
                        )
                        .is_some()
                    {
                        return;
                    }
                }
            }
            let dropped = self.take_matching_pending_webmcp_commands(&bot_un, &short);
            self.fail_local_webmcp_waiters_for_commands(
                &dropped,
                "未连接服务器，无法打开在线小程序",
            );
            return;
        };
        let captured_panel = self.active_panel;
        let captured_active_chat = self.ensure_active_side_panel_chat_bound(cx);
        let launch_in_background_chat = start_minimized
            && source_chat_id.is_some()
            && captured_active_chat.is_some()
            && source_chat_id != captured_active_chat;
        let clean_custom_url = custom_url
            .as_deref()
            .and_then(|u| sanitize_non_wrapper_webapp_custom_url(u, &bot_un, &short));
        if matches!(tab_policy, MiniAppTabOpenPolicy::ReuseSameKindOrNew)
            && !force_reload
            && !start_minimized
            && self.try_restore_running_miniapp(
                &bot_un,
                &short,
                start_param.as_deref(),
                clean_custom_url.as_deref(),
                cx,
            )
        {
            return;
        }

        // Default MiniApp host is a tab inside the target chat's right sidebar (only switch UI
        // panel/focus when launching in the currently viewed chat, never hijack for a background bot).
        if !launch_in_background_chat {
            if self.active_panel != ActiveWorkspacePanel::Chats {
                self.leave_browser_panel_if_active(cx);
                self.active_panel = ActiveWorkspacePanel::Chats;
                self.nav_rail.update(cx, |nr, ncx| {
                    nr.select(NavDestination::Chats);
                    ncx.notify();
                });
            }
            if let Some(ref bw) = self.browser_workspace {
                bw.update(cx, |w, wcx| {
                    w.set_side_panel_preview_active(false, wcx);
                });
            }
            self.blur_side_terminals(cx);
            self.cancel_floating_profile_card_immediately(cx);
        }

        let server_base = self.client.http_client.base_url.clone();
        let paired_fapp_info = self
            .resolve_dual_mode_fapp_for_miniapp(
                &bot_un,
                &short,
                source_chat_id,
                launch_mode,
                None,
                clean_custom_url.clone(),
                cx,
            )
            .map(|c| (c.fapp_app_id, c.fapp_version, c.fapp_installed));
        let title_hint = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|a| {
                a.bot_username.eq_ignore_ascii_case(&bot_un)
                    && a.short_name.eq_ignore_ascii_case(&short)
            })
            .map(|a| a.title.clone())
            .unwrap_or_else(|| short.clone());

        let target_owner_chat = if launch_in_background_chat {
            source_chat_id
        } else {
            captured_active_chat
        };

        // Resolve target overlay entity according to `tab_policy`:
        // - `NewTab`: ALWAYS spawn a brand-new tab.
        // - `SpecificTab(tid)`: reuse/replace ONLY `tid` inside `target_owner_chat` (fail closed if missing).
        // - `CurrentTab`: explicitly replace the active Mini App / Plugin tab in `target_owner_chat` (or spawn if none).
        // - `ReuseSameKindOrNew`: ONLY reuse an ONLINE tab when `force_reload == true`, NEVER an offline Plugin tab.
        let reused_target: Option<(
            String,
            gpui::Entity<crate::components::bots::bot_attach_web_view::BotAttachWebView>,
        )> = match &tab_policy {
            MiniAppTabOpenPolicy::NewTab => None,
            MiniAppTabOpenPolicy::SpecificTab(target_tid) => {
                match self.find_miniapp_tab_by_id(target_owner_chat, target_tid, cx) {
                    Some((is_float, host_id, existing_ov)) => {
                        if !launch_in_background_chat {
                            if is_float {
                                if let Some(fw) = self
                                    .floating_tabs
                                    .windows
                                    .iter_mut()
                                    .find(|w| w.id == host_id)
                                {
                                    fw.collapsed = false;
                                }
                                self.floating_tabs.bring_to_front(&host_id);
                                self.bring_floating_window_native_front(&host_id, cx);
                            } else {
                                self.select_side_panel_miniapp_tab(host_id.clone(), cx);
                            }
                        }
                        Some((host_id, existing_ov))
                    }
                    None => {
                        let dropped = self.take_matching_pending_webmcp_commands_for_tab(
                            &bot_un,
                            &short,
                            None,
                            Some(target_tid),
                            Some(false),
                        );
                        self.fail_local_webmcp_waiters_for_commands(
                            &dropped,
                            &format!("未找到目标标签页 '{target_tid}'，无法在该标签页打开在线小程序"),
                        );
                        if !launch_in_background_chat {
                            self.show_toast(
                                format!("未找到目标标签页 '{target_tid}'"),
                                3_000,
                                cx,
                            );
                        }
                        cx.notify();
                        return;
                    }
                }
            }
            MiniAppTabOpenPolicy::CurrentTab => {
                let docked_active = if launch_in_background_chat {
                    target_owner_chat.and_then(|cid| {
                        self.bot_fusion
                            .side_panel_for_chat(cid)
                            .and_then(|sp| sp.active_miniapp_tab())
                            .map(|t| (false, t.instance_id.clone(), t.webview.clone()))
                    })
                } else {
                    self.bot_fusion
                        .side_panel
                        .active_miniapp_tab()
                        .map(|t| (false, t.instance_id.clone(), t.webview.clone()))
                };
                let target = docked_active.or_else(|| {
                    target_owner_chat.and_then(|cid| {
                        self.floating_tabs
                            .windows_for_chat(cid)
                            .into_iter()
                            .rev()
                            .find_map(|fw| match &fw.content {
                                FloatingTabContent::MiniApp(tab) => {
                                    Some((true, fw.id.clone(), tab.webview.clone()))
                                }
                                _ => None,
                            })
                    })
                });
                target.map(|(is_float, host_id, ov)| {
                    if !launch_in_background_chat {
                        if is_float {
                            self.floating_tabs.bring_to_front(&host_id);
                            self.bring_floating_window_native_front(&host_id, cx);
                        } else {
                            self.select_side_panel_miniapp_tab(host_id.clone(), cx);
                        }
                    }
                    (host_id, ov)
                })
            }
            MiniAppTabOpenPolicy::ReuseSameKindOrNew => {
                if force_reload {
                    self.find_miniapp_entity_for_target_filtered(
                        target_owner_chat,
                        &bot_un,
                        &short,
                        None,
                        None,
                        MiniAppTabRuntimeFilter::OnlineMiniAppOnly,
                        cx,
                    )
                    .map(|ov| {
                        let tid = ov
                            .read(cx)
                            .host_tab_id
                            .clone()
                            .unwrap_or_else(|| self.bot_fusion.alloc_miniapp_instance_id());
                        (tid, ov)
                    })
                } else {
                    None
                }
            }
        };

        let (resolved_tab_id, ov) = if let Some((tid, existing)) = reused_target {
            (tid, existing)
        } else {
            let fresh = self.spawn_miniapp_webview_entity(MiniAppPresentationMode::SidePanel, cx);
            let instance_id = self.bot_fusion.alloc_miniapp_instance_id();
            let tab = SidePanelMiniAppTab {
                instance_id: instance_id.clone(),
                bot_username: bot_un.clone(),
                short_name: short.clone(),
                app_title: title_hint.clone(),
                url: clean_custom_url.clone().unwrap_or_default(),
                app_id: None,
                source_chat_id: target_owner_chat.or(source_chat_id),
                webview: fresh.clone(),
            };
            if launch_in_background_chat {
                if let Some(bg_cid) = source_chat_id {
                    self.hydrate_deferred_chat_into_parked_if_needed(bg_cid, cx);
                    let sp = self.bot_fusion.side_panel_for_chat_mut(bg_cid);
                    if !sp.user_resized_width && sp.state.width_px < BROWSER_SIDE_PANEL_DEFAULT {
                        sp.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
                    }
                    sp.open_miniapp_tab(tab);
                }
            } else {
                if !self.bot_fusion.side_panel.user_resized_width
                    && self.bot_fusion.side_panel.state.width_px < BROWSER_SIDE_PANEL_DEFAULT
                {
                    self.bot_fusion.side_panel.state.width_px = BROWSER_SIDE_PANEL_DEFAULT;
                }
                self.bot_fusion.side_panel.open_miniapp_tab(tab);
            }
            (instance_id, fresh)
        };

        if !launch_in_background_chat {
            self.miniapps.miniapp_overlay = Some(ov.clone());
            self.miniapps.is_miniapp_minimized = false;
        }
        if self
            .miniapps
            .floating_pip_status
            .as_ref()
            .is_some_and(|ps| {
                !ps.bot_username
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(&bot_un)
                    || !ps.short_name.eq_ignore_ascii_case(&short)
            })
        {
            self.miniapps.floating_pip_status = None;
        }
        let target_presentation = ov.read(cx).presentation_mode;
        let preserved_cmds = ov.update(cx, |w, w_cx| {
            let preserved = w.take_pending_webmcp_commands();
            w.reset_for_new_launch();
            w.host_tab_id = Some(resolved_tab_id.clone());
            // Normal Mini App launches via `/launch` ALWAYS require the Telegram/WebMCP bridge
            // (third-party `hostedUrl` websites use `open_hosted_launch_plan_in_side_panel`).
            w.bridge_injection = fabushi_harness::apps::HostedWebBridgeMode::CompatReadOnly;
            w.presentation_mode = target_presentation;
            w.set_server_base_url(server_base);
            w.is_open = true;
            w.is_floating_pip = false;
            if start_minimized {
                w.disclaimer_accepted = true;
            }
            w.is_loading = true;
            w.bot_username = bot_un.clone();
            w.launching_short_name = short.clone();
            w.source_chat_id = source_chat_id.map(|id| id as i64);
            w.ui_schema.title = title_hint;
            if let Some((aid, ver, inst)) = paired_fapp_info {
                w.paired_fapp_app_id = Some(aid);
                w.paired_fapp_version = Some(ver);
                w.paired_fapp_installed = inst;
            }
            if let Some(ref cu) = clean_custom_url {
                w.url = cu.clone();
            }
            if launch_in_background_chat {
                w.hide_native_webview();
            }
            w_cx.notify();
            preserved
        });
        for mut cmd in preserved_cmds.into_iter().rev() {
            if let Some(obj) = cmd.arguments.as_object_mut() {
                obj.insert(
                    "_fabushi_bound_tab_id".to_string(),
                    serde_json::json!(resolved_tab_id),
                );
                obj.insert("_fabushi_target_offline".to_string(), serde_json::json!(false));
            }
            self.miniapps.pending_webmcp_commands.push_front(cmd);
        }
        self.bind_pending_online_webmcp_commands_to_tab(&bot_un, &short, &resolved_tab_id);
        if !launch_in_background_chat {
            self.sync_unified_side_panel_flags(cx);
            self.reconcile_chat_scoped_toasts(cx);
        }
        self.sync_floating_counts_to_sidebar(cx);
        self.sync_local_miniapp_bridge_snapshot(cx);
        self.persist_workspace_tab_session_now(cx);

        let ov_weak = ov.downgrade();
        let target_eid = ov.entity_id();
        let tab_id_for_async = resolved_tab_id.clone();
        let allow_offline_fallback = !explicit_online_only
            && matches!(tab_policy, MiniAppTabOpenPolicy::ReuseSameKindOrNew);
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                let _ = weak.update(app, |shell, cx| {
                    let dropped = shell.take_matching_pending_webmcp_commands_for_tab(
                        &bot_un,
                        &short,
                        None,
                        Some(&tab_id_for_async),
                        Some(false),
                    );
                    shell.fail_local_webmcp_waiters_for_commands(
                        &dropped,
                        "Mini App launch cancelled before starting",
                    );
                    if let Some(ov_ent) = ov_weak.upgrade() {
                        shell.close_miniapp_entity(&ov_ent, cx);
                    }
                    cx.notify();
                });
                return;
            }
            let res = fence
                .client
                .launch_mini_app_with_url_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &bot_un,
                    &short,
                    source_chat_id.map(|id| id as i64),
                    launch_mode,
                    start_param.as_deref(),
                    clean_custom_url.as_deref(),
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    let dropped = shell.take_matching_pending_webmcp_commands_for_tab(
                        &bot_un,
                        &short,
                        None,
                        Some(&tab_id_for_async),
                        Some(false),
                    );
                    shell.fail_local_webmcp_waiters_for_commands(
                        &dropped,
                        "Mini App launch cancelled (session changed)",
                    );
                    if let Some(ov_ent) = ov_weak.upgrade() {
                        shell.close_miniapp_entity(&ov_ent, cx);
                    }
                    return;
                }
                let still_mounted = shell
                    .all_miniapp_entities()
                    .iter()
                    .any(|e| e.entity_id() == target_eid);
                match res {
                    Ok(mut ctx) => {
                        let match_bot = ctx.app.bot_username.trim_start_matches('@').to_string();
                        let match_short = ctx.app.short_name.clone();
                        if !still_mounted {
                            let dropped = shell.take_matching_pending_webmcp_commands_for_tab(
                                &match_bot,
                                &match_short,
                                None,
                                Some(&tab_id_for_async),
                                Some(false),
                            );
                            shell.fail_local_webmcp_waiters_for_commands(
                                &dropped,
                                "Mini App launch was superseded",
                            );
                            if !match_bot.eq_ignore_ascii_case(&bot_un)
                                || !match_short.eq_ignore_ascii_case(&short)
                            {
                                let dropped2 = shell.take_matching_pending_webmcp_commands_for_tab(
                                    &bot_un,
                                    &short,
                                    None,
                                    Some(&tab_id_for_async),
                                    Some(false),
                                );
                                shell.fail_local_webmcp_waiters_for_commands(
                                    &dropped2,
                                    "Mini App launch was superseded",
                                );
                            }
                            return;
                        }
                        let uid = ctx.app.bot_user_id.max(0) as u64;
                        if uid > 0 && shell.miniapps.accepted_app_tos_bots.contains(&uid) {
                            ctx.app.app_tos_accepted = true;
                        }
                        let resolved_title = if !ctx.app.title.trim().is_empty() {
                            ctx.app.title.clone()
                        } else {
                            match_short.clone()
                        };
                        let resolved_url = ctx.app.web_url.clone();
                        let resolved_app_id = Some(ctx.app.app_id.clone());
                        shell.bot_fusion.for_each_side_panel_mut(|_cid, sp| {
                            for t in &mut sp.miniapp_tabs {
                                if t.webview.entity_id() == target_eid {
                                    t.bot_username = match_bot.clone();
                                    t.short_name = match_short.clone();
                                    t.app_title = resolved_title.clone();
                                    t.url = resolved_url.clone();
                                    t.app_id = resolved_app_id.clone();
                                }
                            }
                        });
                        for fw in &mut shell.floating_tabs.windows {
                            if let FloatingTabContent::MiniApp(ref mut t) = fw.content {
                                if t.webview.entity_id() == target_eid {
                                    t.bot_username = match_bot.clone();
                                    t.short_name = match_short.clone();
                                    t.app_title = resolved_title.clone();
                                    t.url = resolved_url.clone();
                                    t.app_id = resolved_app_id.clone();
                                }
                            }
                        }
                        let mut queued_cmds = shell.take_matching_pending_webmcp_commands_for_tab(
                            &match_bot,
                            &match_short,
                            resolved_app_id.as_deref(),
                            Some(&tab_id_for_async),
                            Some(false),
                        );
                        if !match_bot.eq_ignore_ascii_case(&bot_un)
                            || !match_short.eq_ignore_ascii_case(&short)
                        {
                            queued_cmds.extend(
                                shell.take_matching_pending_webmcp_commands_for_tab(
                                    &bot_un,
                                    &short,
                                    resolved_app_id.as_deref(),
                                    Some(&tab_id_for_async),
                                    Some(false),
                                ),
                            );
                        }
                        let has_takeover = queued_cmds
                            .iter()
                            .any(|c| c.operation == "request_takeover");
                        let auto_accept_disclaimer =
                            start_minimized || has_takeover || !queued_cmds.is_empty();
                        if auto_accept_disclaimer && !launch_in_background_chat {
                            if shell.active_panel != ActiveWorkspacePanel::Chats {
                                shell.leave_browser_panel_if_active(cx);
                                shell.active_panel = ActiveWorkspacePanel::Chats;
                                shell.nav_rail.update(cx, |nr, ncx| {
                                    nr.select(NavDestination::Chats);
                                    ncx.notify();
                                });
                            }
                            if let Some(inst_id) = shell
                                .bot_fusion
                                .side_panel
                                .miniapp_tabs
                                .iter()
                                .find(|t| t.webview.entity_id() == target_eid)
                                .map(|t| t.instance_id.clone())
                            {
                                if shell.bot_fusion.side_panel.active_miniapp_tab_id.as_deref()
                                    != Some(inst_id.as_str())
                                    || !shell.bot_fusion.side_panel.state.open
                                {
                                    shell.select_side_panel_miniapp_tab(inst_id, cx);
                                }
                            }
                        }
                        let _ = ov_weak.update(cx, |w, w_cx| {
                            let keep_mode = w.presentation_mode;
                            w.load_context(ctx);
                            w.host_tab_id = Some(tab_id_for_async.clone());
                            w.presentation_mode = keep_mode;
                            w.is_open = true;
                            w.is_floating_pip = false;
                            if auto_accept_disclaimer {
                                w.disclaimer_accepted = true;
                            }
                            for cmd in queued_cmds {
                                w.dispatch_webmcp_command(cmd);
                            }
                            w_cx.notify();
                        });
                        shell.sync_local_miniapp_bridge_snapshot(cx);
                        shell.persist_workspace_tab_session_now(cx);
                        if has_takeover {
                            shell.reconcile_chat_scoped_toasts(cx);
                        }
                        shell.refresh_recent_miniapps(cx);
                    }
                    Err(e) => {
                        let err_msg = format!("Mini App launch failed: {}", e);
                        if allow_offline_fallback {
                            if let Some((fapp_id, _)) =
                                shell.resolve_installed_fapp_for_webmcp(&bot_un, &short)
                            {
                                if let Some(ov_ent) = ov_weak.upgrade() {
                                    shell.close_miniapp_entity(&ov_ent, cx);
                                }
                                // Release online-tab binding on queued commands so fallback plugin can drain them.
                                for c in &mut shell.miniapps.pending_webmcp_commands {
                                    if c.arguments
                                        .get("_fabushi_bound_tab_id")
                                        .and_then(serde_json::Value::as_str)
                                        == Some(tab_id_for_async.as_str())
                                    {
                                        if let Some(obj) = c.arguments.as_object_mut() {
                                            obj.remove("_fabushi_bound_tab_id");
                                            obj.insert(
                                                "_fabushi_target_offline".to_string(),
                                                serde_json::json!(true),
                                            );
                                        }
                                    }
                                }
                                if shell.launch_installed_fapp_offline_for_chat(
                                    &fapp_id,
                                    bg_target_chat,
                                    false,
                                    cx,
                                ) {
                                    return;
                                }
                            }
                        }
                        let dropped = shell.take_matching_pending_webmcp_commands_for_tab(
                            &bot_un,
                            &short,
                            None,
                            Some(&tab_id_for_async),
                            Some(false),
                        );
                        shell.fail_local_webmcp_waiters_for_commands(&dropped, &err_msg);
                        if let Some(ov_ent) = ov_weak.upgrade() {
                            shell.close_miniapp_entity(&ov_ent, cx);
                        }
                        shell.sync_local_miniapp_bridge_snapshot(cx);
                        shell.persist_workspace_tab_session_now(cx);
                        if let Some(cid) = source_chat_id {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, err_msg, 2600, cx);
                            }
                        } else {
                            let cur_active = resolve_active_target_chat_id(
                                shell.stage.read(cx).active_chat_id,
                                shell.sidebar.read(cx).active_chat_id,
                            );
                            if shell.active_panel == captured_panel
                                && cur_active == captured_active_chat
                            {
                                shell.show_non_chat_toast(err_msg, 2600, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Restores a persisted online bot-backed Mini App tab without altering `active_panel`,
    /// firing launch toasts, clobbering offline `.fapp` tabs, or stealing native z-order over
    /// startup modals (e.g. What's New, passcode lock, login modal).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_persisted_online_miniapp_tab(
        &mut self,
        bot_username: &str,
        short_name: &str,
        app_id: Option<&str>,
        app_title: &str,
        custom_url: Option<&str>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        preferred_instance_id: Option<&str>,
        owner_chat_id: Option<u64>,
        presentation_mode: MiniAppPresentationMode,
        hide_native: bool,
        cx: &mut Context<Self>,
    ) -> Option<SidePanelMiniAppTab> {
        let bot_un = bot_username.trim().trim_start_matches('@').to_string();
        let mut short = short_name.trim().to_string();
        let clean_app_id = app_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_custom_url = custom_url
            .and_then(|u| sanitize_non_wrapper_webapp_custom_url(u, &bot_un, &short));
        if bot_un.is_empty()
            || (short.is_empty() && clean_custom_url.is_none() && clean_app_id.is_none())
        {
            return None;
        }
        let fence = self.capture_client_fence()?;
        let matched_catalog = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|a| {
                a.bot_username.eq_ignore_ascii_case(&bot_un)
                    && ((!short.is_empty() && a.short_name.eq_ignore_ascii_case(&short))
                        || clean_app_id
                            .as_deref()
                            .is_some_and(|aid| a.app_id == aid))
            })
            .map(|a| (a.short_name.clone(), a.title.clone()));
        if short.is_empty() {
            if let Some((ref cat_short, _)) = matched_catalog {
                if !cat_short.trim().is_empty() {
                    short = cat_short.trim().to_string();
                }
            }
        }
        let server_base = self.client.http_client.base_url.clone();
        let paired_fapp_info = self
            .resolve_dual_mode_fapp_for_miniapp(
                &bot_un,
                &short,
                owner_chat_id,
                launch_mode,
                None,
                clean_custom_url.clone(),
                cx,
            )
            .map(|c| (c.fapp_app_id, c.fapp_version, c.fapp_installed));
        let title_hint = if !app_title.trim().is_empty() {
            app_title.trim().to_string()
        } else {
            matched_catalog
                .map(|(_, title)| title)
                .filter(|t| !t.trim().is_empty())
                .or_else(|| (!short.is_empty()).then(|| short.clone()))
                .or_else(|| clean_app_id.clone())
                .unwrap_or_else(|| format!("@{bot_un}"))
        };
        let instance_id = self
            .bot_fusion
            .reserve_miniapp_instance_id(preferred_instance_id);
        let fresh = self.spawn_miniapp_webview_entity(presentation_mode, cx);
        let initial_hide = hide_native || self.has_browser_visual_occlusion_overlay(cx);
        fresh.update(cx, |w, w_cx| {
            w.reset_for_new_launch();
            w.host_tab_id = Some(instance_id.clone());
            w.bridge_injection = fabushi_harness::apps::HostedWebBridgeMode::CompatReadOnly;
            w.presentation_mode = presentation_mode;
            w.set_server_base_url(server_base);
            w.is_open = true;
            w.is_floating_pip = false;
            w.disclaimer_accepted = true;
            w.is_loading = true;
            w.bot_username = bot_un.clone();
            w.launching_short_name = short.clone();
            w.app_id = clean_app_id.clone();
            w.source_chat_id = owner_chat_id.map(|id| id as i64);
            w.ui_schema.title = title_hint.clone();
            if let Some((aid, ver, inst)) = paired_fapp_info {
                w.paired_fapp_app_id = Some(aid);
                w.paired_fapp_version = Some(ver);
                w.paired_fapp_installed = inst;
            }
            if let Some(ref cu) = clean_custom_url {
                w.url = cu.clone();
            }
            w.apply_restored_hidden_state(initial_hide);
            w_cx.notify();
        });

        let tab = SidePanelMiniAppTab {
            instance_id: instance_id.clone(),
            bot_username: bot_un.clone(),
            short_name: short.clone(),
            app_title: title_hint,
            url: clean_custom_url.clone().unwrap_or_default(),
            app_id: clean_app_id,
            source_chat_id: owner_chat_id,
            webview: fresh.clone(),
        };

        let ov_weak = fresh.downgrade();
        let target_eid = fresh.entity_id();
        let tab_id_for_async = instance_id;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .launch_mini_app_with_url_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &bot_un,
                    &short,
                    owner_chat_id.map(|id| id as i64),
                    launch_mode,
                    start_param.as_deref(),
                    clean_custom_url.as_deref(),
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let still_mounted = shell
                    .all_miniapp_entities()
                    .iter()
                    .any(|e| e.entity_id() == target_eid);
                if !still_mounted {
                    return;
                }
                let is_active_side = shell.active_panel == ActiveWorkspacePanel::Chats
                    && shell.bot_fusion.side_panel.state.open
                    && !shell.bot_fusion.side_panel.full_view_showing_bot
                    && shell
                        .bot_fusion
                        .side_panel
                        .active_miniapp_tab()
                        .is_some_and(|t| t.webview.entity_id() == target_eid);
                let active_cid = shell.stage.read(cx).active_chat_id;
                let is_visible_float = shell.active_panel == ActiveWorkspacePanel::Chats
                    && active_cid.is_some_and(|cid| {
                        shell.floating_tabs.windows.iter().any(|fw| {
                            fw.bound_chat_id == cid
                                && !fw.collapsed
                                && matches!(
                                    &fw.content,
                                    FloatingTabContent::MiniApp(t)
                                        if t.webview.entity_id() == target_eid
                                )
                        })
                    });
                let should_hide_now = shell.has_browser_visual_occlusion_overlay(cx)
                    || !(is_active_side || is_visible_float);
                match res {
                    Ok(mut ctx) => {
                        let match_bot = ctx.app.bot_username.trim_start_matches('@').to_string();
                        let match_short = ctx.app.short_name.clone();
                        let uid = ctx.app.bot_user_id.max(0) as u64;
                        if uid > 0 && shell.miniapps.accepted_app_tos_bots.contains(&uid) {
                            ctx.app.app_tos_accepted = true;
                        }
                        let resolved_title = if !ctx.app.title.trim().is_empty() {
                            ctx.app.title.clone()
                        } else {
                            match_short.clone()
                        };
                        let resolved_url = ctx.app.web_url.clone();
                        let resolved_app_id = Some(ctx.app.app_id.clone());
                        shell.bot_fusion.for_each_side_panel_mut(|_cid, sp| {
                            for t in &mut sp.miniapp_tabs {
                                if t.webview.entity_id() == target_eid {
                                    t.bot_username = match_bot.clone();
                                    t.short_name = match_short.clone();
                                    t.app_title = resolved_title.clone();
                                    t.url = resolved_url.clone();
                                    t.app_id = resolved_app_id.clone();
                                }
                            }
                        });
                        for fw in &mut shell.floating_tabs.windows {
                            if let FloatingTabContent::MiniApp(ref mut t) = fw.content {
                                if t.webview.entity_id() == target_eid {
                                    t.bot_username = match_bot.clone();
                                    t.short_name = match_short.clone();
                                    t.app_title = resolved_title.clone();
                                    t.url = resolved_url.clone();
                                    t.app_id = resolved_app_id.clone();
                                }
                            }
                        }
                        let _ = ov_weak.update(cx, |w, w_cx| {
                            let keep_mode = w.presentation_mode;
                            w.load_context(ctx);
                            w.host_tab_id = Some(tab_id_for_async.clone());
                            w.presentation_mode = keep_mode;
                            w.is_open = true;
                            w.is_floating_pip = false;
                            w.disclaimer_accepted = true;
                            w.apply_restored_hidden_state(should_hide_now);
                            w_cx.notify();
                        });
                        shell.sync_local_miniapp_bridge_snapshot(cx);
                        shell.persist_workspace_tab_session_now(cx);
                    }
                    Err(e) => {
                        let _ = ov_weak.update(cx, |w, w_cx| {
                            w.is_loading = false;
                            w.last_load_error = Some(format!("Mini App restore failed: {e}"));
                            w.apply_restored_hidden_state(should_hide_now);
                            w_cx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();

        Some(tab)
    }

    fn dispatch_miniapp_launch_target(
        &mut self,
        bot_username: &str,
        short_name: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        start_param: Option<String>,
        custom_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let needs_confirm = matches!(
            launch_mode,
            MiniAppLaunchMode::MenuButton
                | MiniAppLaunchMode::InlineKeyboard
                | MiniAppLaunchMode::AttachMenu
                | MiniAppLaunchMode::MainMiniApp
        );
        if needs_confirm {
            self.request_launch_miniapp_with_confirm_and_url(
                bot_username,
                short_name,
                source_chat_id,
                launch_mode,
                start_param,
                custom_url,
                cx,
            );
        } else {
            self.launch_miniapp_with_url(
                bot_username,
                short_name,
                source_chat_id,
                launch_mode,
                start_param,
                custom_url,
                cx,
            );
        }
    }

    fn resolve_bot_target_for_webapp(
        &self,
        source_chat_id: Option<u64>,
        sender_user_id: Option<u64>,
    ) -> Option<String> {
        let lookup_bot_username = |uid: u64| -> Option<String> {
            self.miniapps
                .my_bots
                .iter()
                .chain(self.miniapps.attach_menu_bots.iter())
                .find(|b| {
                    b.bot_user_id > 0
                        && b.bot_user_id as u64 == uid
                        && !b.username.trim().is_empty()
                })
                .map(|b| b.username.trim().trim_start_matches('@').to_string())
                .or_else(|| {
                    self.miniapps
                        .bot_profiles_cache
                        .values()
                        .find(|p| {
                            p.bot.bot_user_id > 0
                                && p.bot.bot_user_id as u64 == uid
                                && !p.bot.username.trim().is_empty()
                        })
                        .map(|p| p.bot.username.trim().trim_start_matches('@').to_string())
                })
                .or_else(|| {
                    self.session_sync
                        .rich_chats_by_id
                        .values()
                        .find(|rc| rc.is_bot && rc.peer_user_id == Some(uid))
                        .and_then(|rc| rc.peer_username.as_deref().or(rc.username.as_deref()))
                        .map(|s| s.trim().trim_start_matches('@').to_string())
                        .filter(|s| !s.is_empty())
                })
        };

        if let Some(cid) = source_chat_id {
            if let Some(rc) = self.session_sync.rich_chats_by_id.get(&cid) {
                if rc.is_bot {
                    if let Some(un) = rc
                        .peer_username
                        .as_deref()
                        .or(rc.username.as_deref())
                        .map(|s| s.trim().trim_start_matches('@'))
                        .filter(|s| !s.is_empty())
                    {
                        return Some(un.to_string());
                    }
                    if let Some(pid) = rc.peer_user_id.filter(|&id| id > 0) {
                        return Some(lookup_bot_username(pid).unwrap_or_else(|| pid.to_string()));
                    }
                }
            }
        }
        if let Some(suid) = sender_user_id.filter(|&id| id > 0) {
            return Some(lookup_bot_username(suid).unwrap_or_else(|| suid.to_string()));
        }
        if let Some(cid) = source_chat_id {
            if let Some(pid) = self
                .session_sync
                .chat_peer_user_ids
                .get(&cid)
                .copied()
                .filter(|&id| id > 0)
            {
                return Some(lookup_bot_username(pid).unwrap_or_else(|| pid.to_string()));
            }
        }
        None
    }

    /// Launches a Mini App from an explicit `InlineKeyboard` / menu `web_app.url`,
    /// preserving custom `http(s)://...` or `/...` deep-link paths even without `/newapp`.
    pub fn launch_miniapp_from_webapp_button(
        &mut self,
        raw_uri: &str,
        source_chat_id: Option<u64>,
        sender_user_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.try_handle_or_swallow_apple_deep_link(raw_uri, false, cx) {
            return true;
        }
        if let Some((bot_un, short_name, start_param)) = parse_miniapp_uri(raw_uri) {
            let custom_url = sanitize_non_wrapper_webapp_custom_url(raw_uri, &bot_un, &short_name);
            self.dispatch_miniapp_launch_target(
                &bot_un,
                &short_name,
                source_chat_id,
                launch_mode,
                start_param,
                custom_url,
                cx,
            );
            return true;
        }
        let custom_url = sanitize_non_wrapper_webapp_custom_url(raw_uri, "", "");
        let Some(valid_url) = custom_url else {
            return self.launch_miniapp_from_uri(raw_uri, source_chat_id, launch_mode, cx);
        };

        let peer_uid = source_chat_id.and_then(|cid| {
            self.session_sync
                .rich_chats_by_id
                .get(&cid)
                .and_then(|rc| rc.peer_user_id)
                .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied())
        });
        if let Some(app) = self
            .miniapps
            .installed_miniapps
            .iter()
            .chain(self.miniapps.catalog_miniapps.iter())
            .find(|a| {
                source_chat_id.is_some_and(|cid| a.direct_chat_id == Some(cid as i64))
                    || peer_uid.is_some_and(|pid| a.bot_user_id == pid as i64)
                    || sender_user_id.is_some_and(|suid| a.bot_user_id == suid as i64)
            })
            .cloned()
        {
            self.dispatch_miniapp_launch_target(
                &app.bot_username,
                &app.short_name,
                source_chat_id,
                launch_mode,
                None,
                Some(valid_url),
                cx,
            );
            return true;
        }

        if let Some(bot_target) = self.resolve_bot_target_for_webapp(source_chat_id, sender_user_id)
        {
            self.dispatch_miniapp_launch_target(
                &bot_target,
                "app",
                source_chat_id,
                launch_mode,
                None,
                Some(valid_url),
                cx,
            );
            return true;
        }
        false
    }

    /// Resolves a standalone (botless) `hostedUrl` or installed `.fapp` MiniApp by slug/app_id or
    /// canonical origin and launches it directly into the right sidebar without legacy `/launch`.
    pub fn try_launch_standalone_hosted_or_fapp(
        &mut self,
        slug_or_app_id: &str,
        custom_url: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        let host = self.ensure_fapp_host();
        let needle = slug_or_app_id.trim();
        if !needle.is_empty() {
            if let Some(rec) = host
                .list_installed()
                .into_iter()
                .find(|r| r.app_id == needle || r.slug.eq_ignore_ascii_case(needle))
            {
                return self.launch_installed_fapp_offline(&rec.app_id, cx);
            }
            if let Some(rec) = host
                .list_hosted_installed_records()
                .into_iter()
                .find(|r| r.app_id == needle || r.slug.eq_ignore_ascii_case(needle))
            {
                return self.launch_installed_hosted_url_app(&rec.app_id, cx);
            }
        }
        if let Some(url) = custom_url.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(origin) = browser_policy::destination_origin(url) {
                if let Some(rec) = host.find_hosted_by_origin(&origin) {
                    return self.launch_installed_hosted_url_app(&rec.app_id, cx);
                }
            }
        }
        let remote_match = if !needle.is_empty() {
            self.content_hub
                .read(cx)
                .remote_fapp_catalog
                .iter()
                .find(|item| item.id == needle || item.slug.eq_ignore_ascii_case(needle))
                .cloned()
        } else {
            None
        };
        if let Some(item) = remote_match {
            self.launch_store_miniapp_item(&item, cx);
            return true;
        }
        false
    }

    /// Handles canonical `fabushi://apps/<slug-or-app-id>` store deep links for both `.fapp` and `hostedUrl` apps.
    pub fn try_launch_fabushi_app_deep_link(
        &mut self,
        raw_uri: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let trimmed = raw_uri.trim();
        let rest = trimmed
            .strip_prefix("fabushi://apps/")
            .or_else(|| trimmed.strip_prefix("FABUSHI://apps/"));
        let Some(target) = rest
            .map(|s| s.split(['?', '#', '/']).next().unwrap_or(s).trim())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        self.try_launch_standalone_hosted_or_fapp(target, None, cx)
    }

    /// Parses a Mini-App URI or resolves the active chat's associated Mini-App to launch it.
    pub fn launch_miniapp_from_uri(
        &mut self,
        raw_uri: &str,
        source_chat_id: Option<u64>,
        launch_mode: MiniAppLaunchMode,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.try_launch_fapp_uri(raw_uri, cx) {
            return true;
        }
        if self.try_launch_fabushi_app_deep_link(raw_uri, cx) {
            return true;
        }
        if self.try_handle_or_swallow_apple_deep_link(raw_uri, false, cx) {
            return true;
        }
        if let Some((bot_un, short_name, start_param)) = parse_miniapp_uri(raw_uri) {
            let custom_url = sanitize_non_wrapper_webapp_custom_url(raw_uri, &bot_un, &short_name);
            self.dispatch_miniapp_launch_target(
                &bot_un,
                &short_name,
                source_chat_id,
                launch_mode,
                start_param,
                custom_url,
                cx,
            );
            return true;
        }
        if raw_uri.trim().is_empty() {
            if let Some(cid) = source_chat_id {
                let peer_uid = self
                    .session_sync
                    .rich_chats_by_id
                    .get(&cid)
                    .and_then(|rc| rc.peer_user_id)
                    .or_else(|| self.session_sync.chat_peer_user_ids.get(&cid).copied());
                if let Some(app) = self
                    .miniapps
                    .installed_miniapps
                    .iter()
                    .chain(self.miniapps.catalog_miniapps.iter())
                    .find(|a| {
                        a.direct_chat_id == Some(cid as i64)
                            || peer_uid.is_some_and(|pid| a.bot_user_id == pid as i64)
                    })
                    .cloned()
                {
                    self.dispatch_miniapp_launch_target(
                        &app.bot_username,
                        &app.short_name,
                        Some(cid),
                        launch_mode,
                        None,
                        None,
                        cx,
                    );
                    return true;
                }
            }
        }
        false
    }

    /// Launches a Mini-App from the composer attach menu or bot menu button.
    pub fn launch_miniapp_from_composer(
        &mut self,
        bot_id: u64,
        bot_username: &str,
        short_name: &str,
        url: &str,
        cx: &mut Context<Self>,
    ) {
        if self.try_launch_fapp_uri(url, cx) {
            return;
        }
        if self.try_launch_fabushi_app_deep_link(url, cx) {
            return;
        }
        if self.try_handle_or_swallow_apple_deep_link(url, false, cx) {
            return;
        }
        let active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let raw_custom_url = sanitize_webapp_custom_url(url);
        let mode = if (!short_name.trim().is_empty() && url.contains("gpui-miniapp://"))
            || (short_name.trim().is_empty() && raw_custom_url.is_some())
        {
            MiniAppLaunchMode::MenuButton
        } else {
            MiniAppLaunchMode::AttachMenu
        };
        // Always prefer parsing canonical `/miniapps/{bot}/{short}` or `gpui-miniapp://{bot}/{short}`
        // from `url` first so localized button labels (e.g. "全球法布施") never masquerade as `short_name`.
        if parse_miniapp_uri(url).is_some()
            && self.launch_miniapp_from_uri(url, active_chat, mode, cx)
        {
            return;
        }
        let short_trimmed = short_name.trim();
        let short_is_valid_slug = !short_trimmed.is_empty()
            && short_trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        let target_un = bot_username.trim().trim_start_matches('@');
        if target_un.is_empty() && !short_trimmed.is_empty() {
            if self.try_launch_standalone_hosted_or_fapp(
                short_trimmed,
                raw_custom_url.as_deref(),
                cx,
            ) {
                return;
            }
        }
        if !target_un.is_empty() && short_is_valid_slug {
            let custom_url = sanitize_non_wrapper_webapp_custom_url(url, target_un, short_trimmed);
            self.request_launch_miniapp_with_confirm_and_url(
                target_un,
                short_trimmed,
                active_chat,
                mode,
                None,
                custom_url,
                cx,
            );
            return;
        }
        if let Some(app) = self
            .miniapps
            .catalog_miniapps
            .iter()
            .chain(self.miniapps.installed_miniapps.iter())
            .find(|a| {
                (bot_id > 0 && a.bot_user_id == bot_id as i64)
                    || (!target_un.is_empty() && a.bot_username.eq_ignore_ascii_case(target_un))
            })
            .cloned()
        {
            if is_fabushi_app_uri(&app.web_url) && self.try_launch_fapp_uri(&app.web_url, cx) {
                return;
            }
            if app.bot_username.trim().is_empty() {
                if self.try_launch_standalone_hosted_or_fapp(
                    &app.short_name,
                    raw_custom_url.as_deref().or(Some(app.web_url.as_str())),
                    cx,
                ) {
                    return;
                }
                return;
            }
            let custom_url =
                sanitize_non_wrapper_webapp_custom_url(url, &app.bot_username, &app.short_name);
            self.request_launch_miniapp_with_confirm_and_url(
                &app.bot_username,
                &app.short_name,
                active_chat,
                mode,
                None,
                custom_url,
                cx,
            );
            return;
        }
        if let Some(valid_url) = raw_custom_url
            .as_deref()
            .and_then(|u| sanitize_non_wrapper_webapp_custom_url(u, target_un, ""))
        {
            let bot_target = if !target_un.is_empty() {
                Some(target_un.to_string())
            } else if bot_id > 0 {
                Some(bot_id.to_string())
            } else {
                self.resolve_bot_target_for_webapp(active_chat, None)
            };
            if let Some(target) = bot_target {
                self.request_launch_miniapp_with_confirm_and_url(
                    &target,
                    "app",
                    active_chat,
                    mode,
                    None,
                    Some(valid_url),
                    cx,
                );
            }
        }
    }

    /// Fetches `BotPublicProfileDto` without creating any DM chat and opens centered `BotProfileBox`.
    pub fn open_bot_profile_popup(&mut self, bot_target: &str, cx: &mut Context<Self>) {
        let clean = bot_target.trim().trim_start_matches('@').to_string();
        if clean.is_empty() {
            return;
        }
        let cache_key = clean.to_ascii_lowercase();
        if let Some(cached) = self.miniapps.bot_profiles_cache.get(&cache_key).cloned() {
            self.show_bot_profile_box_entity(cached, cx);
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let captured_panel = self.active_panel;
        let captured_active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let captured_plus_open = self.sidebar.read(cx).is_plus_menu_open;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .get_bot_public_profile_with_token(&fence.token, fence.client_epoch, &clean)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                let cur_active = resolve_active_target_chat_id(
                    shell.stage.read(cx).active_chat_id,
                    shell.sidebar.read(cx).active_chat_id,
                );
                let same_context = shell.active_panel == captured_panel
                    && cur_active == captured_active_chat
                    && shell.sidebar.read(cx).is_plus_menu_open == captured_plus_open;
                match res {
                    Ok(prof) => {
                        let k = prof
                            .bot
                            .username
                            .trim()
                            .trim_start_matches('@')
                            .to_ascii_lowercase();
                        if !k.is_empty() {
                            shell.miniapps.bot_profiles_cache.insert(k, prof.clone());
                        }
                        if prof.app_tos_accepted && prof.bot.bot_user_id > 0 {
                            shell
                                .miniapps
                                .accepted_app_tos_bots
                                .insert(prof.bot.bot_user_id as u64);
                        }
                        if same_context {
                            shell.show_bot_profile_box_entity(prof, cx);
                        }
                    }
                    Err(e) => {
                        if same_context
                            && shell
                                .miniapps
                                .bot_profile_box
                                .as_ref()
                                .is_none_or(|b| !b.read(cx).is_visible)
                        {
                            let msg = format!("Failed to load bot info: {}", e);
                            if let Some(cid) = captured_active_chat {
                                shell.show_chat_toast(cid, msg, 2400, cx);
                            } else {
                                shell.show_non_chat_toast(msg, 2400, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_bot_profile_box_entity(&mut self, prof: BotPublicProfileDto, cx: &mut Context<Self>) {
        self.occlude_browser_for_overlay(cx);
        self.prepare_for_lower_z_overlay_open(cx);
        let pal = self.theme_state.palette;
        let lang = self.active_lang_id().to_string();
        let bot_id = prof.bot.bot_user_id.max(0) as u64;
        let is_owner = self
            .session_sync
            .user_id
            .is_some_and(|uid| prof.bot.owner_user_id == uid as i64);
        if let Some(ref existing) = self.miniapps.bot_profile_box {
            existing.update(cx, |bx, bx_cx| {
                bx.set_palette(pal);
                bx.set_language(lang);
                bx.open(prof);
                bx.viewer_is_owner = is_owner;
                bx.media_previews.clear();
                bx_cx.notify();
            });
            self.refresh_bot_dev_media_previews(bot_id, None, cx);
            self.reconcile_chat_scoped_toasts(cx);
            return;
        }
        let ent = cx.new(|_| {
            let mut bx =
                crate::views::boxes::peers::bot_profile_box::BotProfileBox::new(prof, pal, lang);
            bx.viewer_is_owner = is_owner;
            bx
        });
        cx.observe(&ent, |shell, bx, cx| {
            shell.drain_bot_profile_box_actions(&bx, cx);
        })
        .detach();
        self.miniapps.bot_profile_box = Some(ent);
        self.refresh_bot_dev_media_previews(bot_id, None, cx);
        self.reconcile_chat_scoped_toasts(cx);
    }

    /// Opens an existing bot chat or displays a virtual pre-start bot conversation without creating a DB chat.
    pub fn open_bot_message_chat_or_prestart(
        &mut self,
        bot_id: u64,
        bot_username: &str,
        display_name: &str,
        description: &str,
        existing_chat_id: Option<i64>,
        has_started_chat: bool,
        cx: &mut Context<Self>,
    ) {
        activate_chats_workspace(self, cx);
        if let Some(cid) = existing_chat_id.filter(|&c| c > 0) {
            self.miniapps.pending_prestart_bot = None;
            self.open_or_select_chat(cid as u64, Some(display_name.to_string()), true, cx);
            if !has_started_chat {
                self.sync_composer_and_inspector_miniapp_state(cx);
            }
            return;
        }
        let clean_un = bot_username.trim().trim_start_matches('@').to_string();
        let prof_opt = self
            .miniapps
            .bot_profiles_cache
            .get(&clean_un.to_ascii_lowercase());
        let is_owner_fabushi = prof_opt.is_some_and(|p| {
            p.bot.is_fabushi_bot && self.session_sync.user_id == Some(p.bot.owner_user_id as u64)
        });
        let title_str = if display_name.trim().is_empty() {
            clean_un.clone()
        } else {
            display_name.to_string()
        };
        let initials = {
            let i = derive_initials(&title_str);
            if i.is_empty() { "BT".to_string() } else { i }
        };
        let color = peer_avatar_color(bot_id.max(1));
        let lang = self.active_lang_id().to_string();
        let subtitle = tr_str(&lang, "机器人", "bot").to_string();

        let prev_chat_id = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        if let Some(prev) = prev_chat_id {
            if !self.composer.read(cx).is_compose_isolated {
                self.flush_pending_draft_for_chat(prev, cx);
            }
            if self.window_runtime.controller.clear_toasts_for_chat(prev) {
                self.schedule_current_toast_dismiss(cx);
            }
        }
        self.last_observed_toast_chat_id = None;
        self.clear_compose_isolation_snapshot();
        self.sidebar.update(cx, |sb, sb_cx| {
            sb.cancel_compose_mode();
            sb.active_chat_id = None;
            sb.search_focused = false;
            sb_cx.notify();
        });
        self.composer.update(cx, |comp, c_cx| {
            comp.clear();
            comp.cancel_reply_or_edit();
            comp.editor.attachments.clear();
            comp.submitted_attachment = None;
            comp.pending_attached_files = None;
            comp.pending_attached_caption = None;
            comp.clear_bot_reply_keyboard();
            comp.set_send_as_options(Vec::new(), None);
            comp.is_compose_isolated = false;
            comp.set_compose_placeholder_override(None);
            comp.set_compose_send_disabled(false);
            c_cx.notify();
        });
        self.miniapps.pending_prestart_bot =
            Some(crate::views::app_shell::shell_state::PrestartBotTarget {
                bot_id,
                bot_username: clean_un.clone(),
                display_name: title_str.clone(),
                description: description.to_string(),
                is_viewer_owner_fabushi: is_owner_fabushi,
            });
        self.stage.update(cx, |st, st_cx| {
            st.clear_selection();
            st.chat_title = title_str.clone();
            st.chat_subtitle = subtitle.clone();
            st.chat_avatar_initials = initials.clone();
            st.chat_avatar_color = color;
            st.is_group_chat = false;
            st.is_saved_messages = false;
            st.is_bot_chat = true;
            st.pinned_message = None;
            st.set_bot_prestart_state(Some(description.to_string()), true, is_owner_fabushi);
            st_cx.notify();
        });
        self.inspector.update(cx, |insp, insp_cx| {
            insp.set_peer(&title_str, &subtitle, &initials, color);
            let at_un = if clean_un.is_empty() {
                String::new()
            } else {
                format!("@{clean_un}")
            };
            insp.sync_profile_details(
                at_un,
                String::new(),
                tr_str(&lang, "机器人", "bot").to_string(),
                None,
                Vec::new(),
            );
            insp.profile.bio = description.to_string();
            insp.sync_members(Vec::new(), String::new(), false);
            insp.sync_shared_content(Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            insp_cx.notify();
        });
        self.sync_composer_and_inspector_miniapp_state(cx);
        cx.notify();
    }

    /// Materializes a pending virtual pre-start bot conversation into a real DB chat and sends `/start`.
    pub fn materialize_prestart_bot_and_start(&mut self, cx: &mut Context<Self>) {
        if let Some(cid) = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        ) {
            self.stage.update(cx, |st, st_cx| {
                st.pending_bot_start = false;
                st.show_bot_start_bar = false;
                st_cx.notify();
            });
            self.append_non_composer_outgoing_text("/start".to_string(), cx);
            if let Some(rc) = self.session_sync.rich_chats_by_id.get(&cid) {
                if let Some(ref un) = rc.peer_username {
                    if let Some(prof) = self
                        .miniapps
                        .bot_profiles_cache
                        .get_mut(&un.trim().trim_start_matches('@').to_ascii_lowercase())
                    {
                        prof.has_started_chat = true;
                    }
                }
            }
            return;
        }
        let Some(target) = self.miniapps.pending_prestart_bot.clone() else {
            return;
        };
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let req = AddContactHttpRequest {
            first_name: target.display_name.clone(),
            last_name: None,
            username: Some(target.bot_username.clone()),
            phone: None,
            is_bot: true,
            bot_system_prompt: None,
        };
        self.stage.update(cx, |st, st_cx| {
            st.pending_bot_start = false;
            st.show_bot_start_bar = false;
            st_cx.notify();
        });
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .http_client
                .add_contact(&fence.token, req)
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                if let Ok(resp) = res {
                    shell.miniapps.pending_prestart_bot = None;
                    let key = target
                        .bot_username
                        .trim()
                        .trim_start_matches('@')
                        .to_ascii_lowercase();
                    if let Some(prof) = shell.miniapps.bot_profiles_cache.get_mut(&key) {
                        prof.existing_chat_id = Some(resp.chat_id as i64);
                        prof.has_started_chat = true;
                    }
                    shell.open_or_select_chat(resp.chat_id, Some(resp.title), true, cx);
                    shell.append_non_composer_outgoing_text("/start".to_string(), cx);
                    shell.refresh_chats(cx);
                }
            });
        })
        .detach();
    }

    /// Installs (if needed) and launches a Mini-App selected from the sidebar catalog.
    pub fn install_and_launch_miniapp(
        &mut self,
        item: SidebarCatalogAppItem,
        cx: &mut Context<Self>,
    ) {
        if item.is_installed {
            self.launch_miniapp(
                &item.bot_username,
                &item.short_name,
                item.companion_chat_id,
                MiniAppLaunchMode::DirectLink,
                None,
                cx,
            );
            return;
        }
        let Some(fence) = self.capture_client_fence() else {
            return;
        };
        let captured_panel = self.active_panel;
        let captured_active_chat = resolve_active_target_chat_id(
            self.stage.read(cx).active_chat_id,
            self.sidebar.read(cx).active_chat_id,
        );
        let bot_un = item.bot_username.clone();
        let short = item.short_name.clone();
        let fallback_cid = item.companion_chat_id;
        cx.spawn(async move |weak: WeakEntity<Self>, app: &mut AsyncApp| {
            if !fence.preflight_ui(&weak, app).await {
                return;
            }
            let res = fence
                .client
                .install_mini_app_with_token(
                    &fence.token,
                    fence.client_epoch,
                    &bot_un,
                    &short,
                    true,
                )
                .await;
            let _ = weak.update(app, |shell, cx| {
                if !fence.is_valid(shell) {
                    return;
                }
                match res {
                    Ok(r) => {
                        let cid = r
                            .companion_chat_id
                            .filter(|&id| id > 0)
                            .map(|id| id as u64)
                            .or(fallback_cid);
                        if let Some(ref toast) = r.toast {
                            if let Some(target_cid) = cid {
                                if shell.stage.read(cx).active_chat_id == Some(target_cid) {
                                    shell.show_chat_toast(target_cid, toast, 2200, cx);
                                }
                            } else {
                                let cur_active = resolve_active_target_chat_id(
                                    shell.stage.read(cx).active_chat_id,
                                    shell.sidebar.read(cx).active_chat_id,
                                );
                                if shell.active_panel == captured_panel
                                    && cur_active == captured_active_chat
                                {
                                    shell.show_non_chat_toast(toast, 2200, cx);
                                }
                            }
                        }
                        shell.refresh_chats(cx);
                        shell.refresh_miniapps_catalog(None, cx);
                        shell.launch_miniapp(
                            &bot_un,
                            &short,
                            cid,
                            MiniAppLaunchMode::DirectLink,
                            None,
                            cx,
                        );
                    }
                    Err(e) => {
                        let err_msg = format!("Install failed: {}", e);
                        if let Some(cid) = fallback_cid {
                            if shell.stage.read(cx).active_chat_id == Some(cid) {
                                shell.show_chat_toast(cid, err_msg, 2400, cx);
                            }
                        } else {
                            let cur_active = resolve_active_target_chat_id(
                                shell.stage.read(cx).active_chat_id,
                                shell.sidebar.read(cx).active_chat_id,
                            );
                            if shell.active_panel == captured_panel
                                && cur_active == captured_active_chat
                            {
                                shell.show_non_chat_toast(err_msg, 2400, cx);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn normalize_miniapp_url_for_reuse(
    raw_url: &str,
    server_base: &str,
    bot_un: &str,
    short: &str,
) -> String {
    let without_frag = raw_url.split('#').next().unwrap_or("").trim();
    if without_frag.is_empty()
        || without_frag
            .to_ascii_lowercase()
            .starts_with("gpui-miniapp://")
    {
        return format!(
            "/miniapps/{}/{}",
            bot_un.trim().trim_start_matches('@').to_ascii_lowercase(),
            short.trim().to_ascii_lowercase()
        );
    }
    let base = server_base.trim().trim_end_matches('/');
    let stripped = if !base.is_empty() && without_frag.starts_with(base) {
        let rest = &without_frag[base.len()..];
        if rest.is_empty() { "/" } else { rest }
    } else {
        without_frag
    };
    let (path_raw, query_opt) = match stripped.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (stripped, None),
    };
    let trimmed_path = if path_raw.len() > 1 {
        path_raw.trim_end_matches('/')
    } else {
        path_raw
    };
    let norm_path = if trimmed_path.to_ascii_lowercase().starts_with("/miniapps/") {
        trimmed_path.to_ascii_lowercase()
    } else {
        trimmed_path.to_string()
    };
    match query_opt {
        Some(q) if !q.is_empty() => format!("{norm_path}?{q}"),
        _ => norm_path,
    }
}

pub(crate) struct CapabilitiesTelemetryThrottleEntry {
    last_full_sync_at: std::time::Instant,
    recent_structural_summaries: std::collections::VecDeque<serde_json::Value>,
}

/// Evaluates whether a `CapabilitiesSynced` update should trigger an immediate full bridge
/// snapshot rebuild + WS sync or be throttled to [`MINIAPP_TELEMETRY_SYNC_THROTTLE`] (6s).
///
/// When `open_same_app_tabs > 1` (e.g., two concurrent tabs of `@fabushi_bot / fabushi`), tracks
/// up to 4 recent stripped structural summaries per cache key so alternating sibling updates never
/// ping-pong `summary_structural_changed` and bypass the 6s throttle, while genuinely new mode/error
/// transitions still sync immediately.
pub(crate) fn evaluate_capabilities_sync_throttle(
    entries: &mut HashMap<String, CapabilitiesTelemetryThrottleEntry>,
    key: &str,
    prev_summary: Option<&serde_json::Value>,
    incoming_summary: Option<&serde_json::Value>,
    non_summary_structural_changed: bool,
    open_same_app_tabs: usize,
    now: std::time::Instant,
) -> bool {
    const MAX_TRACKED_KEYS: usize = 128;
    const MAX_SIBLING_STRUCTURAL_RING: usize = 4;

    if entries.len() > MAX_TRACKED_KEYS {
        entries.retain(|_, e| {
            now.saturating_duration_since(e.last_full_sync_at)
                < MINIAPP_TELEMETRY_SYNC_THROTTLE * 4
        });
    }

    let stripped_incoming = incoming_summary.map(strip_dynamic_telemetry_state_fields);
    let summary_structural_changed = match stripped_incoming.as_ref() {
        None => false,
        Some(stripped) => {
            if open_same_app_tabs > 1 {
                let seen_in_sibling_ring = entries.get(key).is_some_and(|e| {
                    now.saturating_duration_since(e.last_full_sync_at)
                        < MINIAPP_TELEMETRY_SYNC_THROTTLE * 4
                        && e.recent_structural_summaries.contains(stripped)
                });
                !seen_in_sibling_ring
            } else {
                match prev_summary {
                    None => true,
                    Some(prev) => strip_dynamic_telemetry_state_fields(prev) != *stripped,
                }
            }
        }
    };

    let structural_changed = non_summary_structural_changed || summary_structural_changed;
    let throttle_elapsed = entries.get(key).is_none_or(|e| {
        now.saturating_duration_since(e.last_full_sync_at) >= MINIAPP_TELEMETRY_SYNC_THROTTLE
    });
    let allow = structural_changed || throttle_elapsed;

    let entry = entries
        .entry(key.to_string())
        .or_insert_with(|| CapabilitiesTelemetryThrottleEntry {
            last_full_sync_at: now,
            recent_structural_summaries: std::collections::VecDeque::with_capacity(
                MAX_SIBLING_STRUCTURAL_RING,
            ),
        });
    if allow {
        entry.last_full_sync_at = now;
    }
    if let Some(stripped) = stripped_incoming {
        if open_same_app_tabs <= 1 {
            entry.recent_structural_summaries.clear();
            entry.recent_structural_summaries.push_back(stripped);
        } else if !entry.recent_structural_summaries.contains(&stripped) {
            if entry.recent_structural_summaries.len() >= MAX_SIBLING_STRUCTURAL_RING {
                entry.recent_structural_summaries.pop_front();
            }
            entry.recent_structural_summaries.push_back(stripped);
        }
    }

    allow
}

#[cfg(test)]
mod composer_attach_menu_tests {
    use super::*;

    fn sample_bot(bot_user_id: i64, username: &str, allow_attach_menu: bool) -> BotRegistryEntry {
        BotRegistryEntry {
            bot_user_id,
            username: username.to_string(),
            display_name: username.to_string(),
            allow_attach_menu,
            attach_peer_types: vec!["user".into(), "bot".into(), "group".into()],
            ..Default::default()
        }
    }

    fn sample_app(
        app_id: &str,
        bot_user_id: i64,
        bot_username: &str,
        short_name: &str,
        title: &str,
        web_url: &str,
    ) -> MiniAppEntry {
        MiniAppEntry {
            app_id: app_id.to_string(),
            bot_user_id,
            bot_username: bot_username.to_string(),
            short_name: short_name.to_string(),
            title: title.to_string(),
            web_url: web_url.to_string(),
            is_installed: true,
            ..Default::default()
        }
    }

    #[test]
    fn resolve_composer_peer_type_mask_classifies_bot_dm_chat_type_4_as_bot() {
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 4, true, false),
            peer_types::BOT
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 4, false, false),
            peer_types::BOT
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 0, true, false),
            peer_types::BOT
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 0, false, true),
            peer_types::BOT
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, true, 1, false, false),
            peer_types::GROUP
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 2, false, false),
            peer_types::GROUP
        );
        assert_eq!(
            resolve_composer_peer_type_mask(true, false, 3, false, false),
            peer_types::BROADCAST
        );
        assert_eq!(
            resolve_composer_peer_type_mask(false, false, 0, false, false),
            peer_types::USER
        );
    }

    #[test]
    fn build_attach_mini_apps_filters_fapp_hosted_unauthorized_and_deduplicates_flagship() {
        let mut state = ShellMiniAppState::default();
        state.attach_menu_bots = vec![
            sample_bot(777_000, "fabushi_bot", true),
            sample_bot(888_001, "ordinary_bot", false),
        ];
        // 1. Flagship projected from `.fapp` with preserved online URL and flagship app_id
        // 2. Offline `.fapp` game plugin (must be excluded)
        // 3. Standalone hostedUrl app with empty bot_username (must be excluded)
        // 4. Online bot without `allow_attach_menu` (must be excluded)
        state.installed_miniapps = vec![
            sample_app(
                "com.fabushi.global-dharma",
                777_000,
                "fabushi_bot",
                "fabushi",
                "全球法布施 / 禅房",
                "https://connect.ombhrum.com/miniapps/fabushi",
            ),
            sample_app(
                "com.demo.neon-snake",
                0,
                "neon-snake",
                "neon-snake",
                "霓虹贪吃蛇",
                "fabushi-app://com.demo.neon-snake/index.html",
            ),
            sample_app(
                "web.thirdparty.com.sarvakosa",
                42_001,
                "",
                "sarvakosa",
                "梵音宝典",
                "https://sarvakosa.com/",
            ),
            sample_app(
                "app_ordinary",
                888_001,
                "ordinary_bot",
                "tool",
                "普通机器人小程序",
                "https://example.com/tool",
            ),
        ];
        // Duplicate server catalog entry for flagship under a different server `app_id`
        state.catalog_miniapps = vec![sample_app(
            "app_fabushi_official",
            777_000,
            "fabushi_bot",
            "fabushi",
            "全球法布施",
            "https://connect.ombhrum.com/miniapps/fabushi",
        )];

        let apps = build_attach_mini_apps(&state);
        assert_eq!(apps.len(), 1, "expected only 1 deduplicated authorized app: {apps:?}");
        assert_eq!(apps[0].bot_username, "fabushi_bot");
        assert_eq!(apps[0].short_name, "fabushi");
        assert_eq!(
            apps[0].peer_types_mask,
            peer_types::USER | peer_types::BOT | peer_types::GROUP
        );
    }

    #[test]
    fn test_dual_tab_same_app_telemetry_pingpong_respects_throttle() {
        let mut entries: HashMap<String, CapabilitiesTelemetryThrottleEntry> = HashMap::new();
        let key = miniapp_cache_key("fabushi_bot", "fabushi");
        let t0 = std::time::Instant::now();

        let tab1_round1 = serde_json::json!({
            "active_tab": "home",
            "is_transferring": true,
            "loop_active": true,
            "loop_count": 1,
            "loopCount": 1,
            "current_sending_scripture": "《僧伽吒经》四卷",
            "currentSendingScripture": "《僧伽吒经》四卷",
            "total_bytes_to_send": 19_621_200u64,
            "last_verified_sha256": "aaaa1111",
            "verified_bytes_sent": 78_800u64,
            "status_text": "UDP 直发: 《僧伽吒经》四卷 · 第 1 轮"
        });
        let tab2_round628 = serde_json::json!({
            "active_tab": "home",
            "is_transferring": true,
            "loop_active": true,
            "loop_count": 628,
            "loopCount": 628,
            "current_sending_scripture": "《地藏经》全文",
            "currentSendingScripture": "《地藏经》全文",
            "total_bytes_to_send": 51_200_000u64,
            "last_verified_sha256": "bbbb2222",
            "verified_bytes_sent": 40_000_000u64,
            "status_text": "UDP 直发: 《地藏经》全文 · 第 628 轮"
        });

        // Both tabs produce identical structural fingerprints after dynamic telemetry stripping.
        assert_eq!(
            strip_dynamic_telemetry_state_fields(&tab1_round1),
            strip_dynamic_telemetry_state_fields(&tab2_round628)
        );

        // First report syncs immediately.
        assert!(evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            None,
            Some(&tab1_round1),
            false,
            2,
            t0,
        ));

        // Rapid alternating updates from Tab 2 and Tab 1 within 6s MUST stay throttled (0 WS storm).
        let t1 = t0 + std::time::Duration::from_secs(1);
        assert!(!evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab1_round1),
            Some(&tab2_round628),
            false,
            2,
            t1,
        ));
        let t2 = t0 + std::time::Duration::from_secs(2);
        assert!(!evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab2_round628),
            Some(&tab1_round1),
            false,
            2,
            t2,
        ));

        // Even when Tab 2 switches to a different screen (`zen_room`), after that structural
        // change syncs once, subsequent ping-pong between Tab 1 (`home`) and Tab 2 (`zen_room`)
        // within 6s MUST NOT defeat MINIAPP_TELEMETRY_SYNC_THROTTLE.
        let tab2_zen = serde_json::json!({
            "active_tab": "zen_room",
            "is_transferring": true,
            "loop_active": true,
            "loop_count": 629,
            "current_sending_scripture": "《地藏经》全文",
            "status_text": "禅房共修"
        });
        let t3 = t0 + std::time::Duration::from_secs(3);
        assert!(evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab1_round1),
            Some(&tab2_zen),
            false,
            2,
            t3,
        ));
        let t4 = t3 + std::time::Duration::from_secs(1);
        assert!(!evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab2_zen),
            Some(&tab1_round1),
            false,
            2,
            t4,
        ));
        let t5 = t3 + std::time::Duration::from_secs(2);
        assert!(!evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab1_round1),
            Some(&tab2_zen),
            false,
            2,
            t5,
        ));

        // Once the 6s window elapses, telemetry refreshes cleanly.
        let t_after = t3 + MINIAPP_TELEMETRY_SYNC_THROTTLE + std::time::Duration::from_millis(10);
        assert!(evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab2_zen),
            Some(&tab1_round1),
            false,
            2,
            t_after,
        ));

        // Single-tab structural transitions (`is_transferring: true -> false`) still sync immediately.
        let single_idle = serde_json::json!({
            "active_tab": "home",
            "is_transferring": false,
            "loop_active": false,
            "loop_count": 2,
            "current_sending_scripture": "《僧伽吒经》四卷",
        });
        assert!(evaluate_capabilities_sync_throttle(
            &mut entries,
            &key,
            Some(&tab1_round1),
            Some(&single_idle),
            false,
            1,
            t_after + std::time::Duration::from_secs(1),
        ));
    }
}
