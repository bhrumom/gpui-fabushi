#![forbid(unsafe_code)]
//! Versioned, sanitized, atomic persistence store for Fabushi desktop workspace tabs.
//!
//! Stores `<preferences_dir>/fabushi-workspace-tabs-v1.json` (per-account or guest `global/`)
//! without volatile `.app` bundle or cache paths so tabs survive restarts and updates.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fs, hash::Hash, io::ErrorKind, path::Path};

use serde::{Deserialize, Serialize};

use crate::components::bots::fapp_host::is_fabushi_app_uri;
use crate::views::app_shell::shell_bot_fusion::{FullViewBotDockMode, SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX};
use crate::views::app_shell::shell_floating_tabs::{FLOATING_TAB_DEFAULT_H, FLOATING_TAB_DEFAULT_W, FLOATING_WINDOW_MIN_H, FLOATING_WINDOW_MIN_W};
use crate::views::app_shell::shell_state::{FloatingGameTarget, GlobalFloatingMediaKind};
use crate::views::browser::{BROWSER_CLOSED_LIMIT, BROWSER_MAX_TABS, is_recordable_browser_url};
use crate::views::community::moments_state::{MomentsFeedTab, MomentsGamesFilter, MomentsProfileTab, MomentsShopFilter, MomentsSubView, MomentsWorksFilter};
use crate::views::content_hub::ContentHubSection;
use crate::views::openbot::side_panel::{SETTINGS_PANEL_DEFAULT, SETTINGS_PANEL_MAX, SidePanelPaneKind};
use crate::views::shell::ActiveWorkspacePanel;

pub const WORKSPACE_TAB_SESSION_FILE: &str = "fabushi-workspace-tabs-v1.json";
pub const WORKSPACE_TAB_SESSION_SCHEMA_VERSION: u32 = 1;
pub const SIDE_PANEL_WIDTH_MIN_PX: f32 = SIDE_PANEL_ADAPTIVE_MIN_WIDTH_PX;
pub const SIDE_PANEL_WIDTH_MAX_PX: f32 = SETTINGS_PANEL_MAX;
pub const SIDE_PANEL_LOWER_SHARE_MIN: f32 = 0.15;
pub const SIDE_PANEL_LOWER_SHARE_MAX: f32 = 0.85;
pub const SIDE_PANEL_LOWER_SHARE_DEFAULT: f32 = 0.45;
pub const MAX_PERSISTED_BROWSER_TABS: usize = BROWSER_MAX_TABS;
pub const MAX_PERSISTED_CLOSED_BROWSER_TABS: usize = BROWSER_CLOSED_LIMIT;
pub const MAX_PERSISTED_MINIAPP_TABS_PER_CHAT: usize = 16;
pub const MAX_PERSISTED_CUSTOM_TABS_PER_CHAT: usize = 16;
pub const MAX_PERSISTED_CHATS: usize = 32;
pub const MAX_PERSISTED_FLOATING_WINDOWS: usize = 16;
pub const MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES: usize = 256 * 1024;
pub const MAX_PERSISTED_PRESENTATION_SLIDES: usize = 64;
const MAX_TITLE_BYTES: usize = 512;
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const FLOATING_POS_DEFAULT_PX: f32 = 24.0;
const FLOATING_WIDTH_MAX_PX: f32 = 1600.0;
const FLOATING_HEIGHT_MAX_PX: f32 = 1200.0;
static WORKSPACE_TAB_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(1);
fn io_lock() -> &'static Mutex<()> { WORKSPACE_TAB_IO_LOCK.get_or_init(|| Mutex::new(())) }
fn default_missing_schema_version() -> u32 { 0 }
fn default_profile_id() -> String { "default".to_string() }
pub fn now_unix_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }
pub fn truncate_utf8_str(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes { return input; }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) { end -= 1; }
    &input[..end]
}
fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    let c = if value.is_finite() { value.clamp(min, max) } else { fallback };
    if c == 0.0 { 0.0 } else { c }
}
fn clean_trimmed(s: &str, max_bytes: usize) -> String { truncate_utf8_str(s.trim(), max_bytes).to_string() }
fn clean_opt(s: Option<&str>, max_bytes: usize) -> Option<String> { s.map(|v| clean_trimmed(v, max_bytes)).filter(|v| !v.is_empty()) }
fn is_safe_fapp_id(id: &str) -> bool { !id.is_empty() && !id.contains('/') && !id.contains('\\') && !id.contains("..") }
fn bad_url_chars(u: &str) -> bool { u.bytes().any(|b| b < 0x20 || b == 0x7f) || u.chars().any(char::is_whitespace) }
fn dedup_by_key_capped<T, K: Eq + Hash>(items: impl IntoIterator<Item = T>, cap: usize, mut key: impl FnMut(&T) -> K) -> Vec<T> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for item in items {
        if out.len() >= cap { break; }
        if seen.insert(key(&item)) { out.push(item); }
    }
    out
}
pub fn is_safe_http_url(url: &str) -> bool {
    let t = url.trim();
    !t.is_empty() && t.len() <= MAX_URL_BYTES && !bad_url_chars(t) && is_recordable_browser_url(t)
        && t.split_once("://").is_some_and(|(_, r)| !r.is_empty() && !r.starts_with('/'))
}
pub fn is_safe_persisted_browser_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() || t.len() > MAX_URL_BYTES || bad_url_chars(t) { return false; }
    is_safe_http_url(t) || t.eq_ignore_ascii_case("about:blank")
        || (is_fabushi_app_uri(t) && t.split_once("://").is_some_and(|(_, r)| !r.is_empty() && !r.starts_with('/')))
}
pub fn normalize_browser_inspector_tab(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "copilot" => Some("copilot"), "recorder" => Some("recorder"), "session" => Some("session"),
        "store" => Some("store"), "design" => Some("design"), _ => None,
    }
}
pub fn parse_numeric_tab_seq(tab_id: &str) -> Option<u64> { tab_id.rsplit('-').next()?.parse::<u64>().ok() }

macro_rules! mirror_unit_enum {
    ($vis:vis enum $p:ident <=> $o:ident { default $def:ident; $($v:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        $vis enum $p { #[default] $def, $($v,)+ }
        impl From<$o> for $p { fn from(x: $o) -> Self { match x { $o::$def => Self::$def, $($o::$v => Self::$v,)+ } } }
        impl From<$p> for $o { fn from(x: $p) -> Self { match x { $p::$def => Self::$def, $($p::$v => Self::$v,)+ } } }
    };
}
mirror_unit_enum!(pub enum PersistedContentHubSection <=> ContentHubSection { default Marketplace; Books, Music, Games, AppStore, MyCreations });
mirror_unit_enum!(pub enum PersistedFullViewBotDockMode <=> FullViewBotDockMode { default MinimizedIcon; ComposerBar, ExpandedChat });
mirror_unit_enum!(pub enum PersistedMomentsFeedTab <=> MomentsFeedTab { default All; Media, CodeScenes, Music, Books, Games, Shop, ActorPosts, Liked });
mirror_unit_enum!(pub enum PersistedMomentsProfileTab <=> MomentsProfileTab { default Posts; Media, CodeScenes, Music, Books, Games, Shop, Likes });
mirror_unit_enum!(pub enum PersistedMomentsWorksFilter <=> MomentsWorksFilter { default All; Mine });
mirror_unit_enum!(pub enum PersistedMomentsGamesFilter <=> MomentsGamesFilter { default All; Installed, Store });
mirror_unit_enum!(pub enum PersistedMomentsShopFilter <=> MomentsShopFilter { default OnSale; OffShelf, All });
mirror_unit_enum!(pub enum PersistedFloatingMediaKind <=> GlobalFloatingMediaKind { default Music; Book, Game });

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedActiveWorkspacePanel {
    Chats, Calls, TaskCenter, McpTools, Browser, Community, Scenes, OrcaBots, OrcaIde, Settings, RemoteComputers, OpenBot,
    ContentHub(PersistedContentHubSection),
}
macro_rules! impl_panel_from {
    ($src:ident => $dst:ident) => {
        impl From<$src> for $dst {
            fn from(v: $src) -> Self {
                match v {
                    $src::Chats => Self::Chats, $src::Calls => Self::Calls, $src::TaskCenter => Self::TaskCenter,
                    $src::McpTools => Self::McpTools, $src::Browser => Self::Browser, $src::Community => Self::Community,
                    $src::Scenes => Self::Scenes,
                    $src::OrcaBots => Self::OrcaBots, $src::OrcaIde => Self::OrcaIde, $src::Settings => Self::Settings,
                    $src::RemoteComputers => Self::RemoteComputers, $src::OpenBot => Self::OpenBot,
                    $src::ContentHub(s) => Self::ContentHub(s.into()),
                }
            }
        }
    };
}
impl_panel_from!(ActiveWorkspacePanel => PersistedActiveWorkspacePanel);
impl_panel_from!(PersistedActiveWorkspacePanel => ActiveWorkspacePanel);

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBrowserTab {
    pub id: String, pub title: String, pub url: String,
    pub nav_history: Vec<String>, pub nav_index: usize,
    #[serde(default = "default_profile_id")] pub profile_id: String,
    pub profile_hue: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedClosedBrowserTab {
    pub title: String, pub url: String, pub index: usize,
    pub profile_id: Option<String>, pub profile_hue: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedBrowserSession {
    pub tabs: Vec<PersistedBrowserTab>, pub active_tab_id: Option<String>,
    pub next_tab_seq: u64, pub closed_tabs: Vec<PersistedClosedBrowserTab>,
    pub page_tabs_shown: bool, pub inspector_open: bool,
    pub inspector_tab: Option<String>, pub user_task_space_tab_ids: Vec<String>,
}
impl PersistedBrowserSession {
    pub fn sanitize(&mut self) {
        self.tabs = dedup_by_key_capped(
            std::mem::take(&mut self.tabs).into_iter().filter_map(|mut tab| {
                tab.id = clean_trimmed(&tab.id, 128);
                tab.url = tab.url.trim().to_string();
                if tab.id.is_empty() || !is_safe_persisted_browser_url(&tab.url) { return None; }
                tab.title = clean_trimmed(&tab.title, MAX_TITLE_BYTES);
                tab.profile_id = clean_trimmed(&tab.profile_id, 64);
                if tab.profile_id.is_empty() { tab.profile_id = default_profile_id(); }
                let (mut history, mut next_idx) = (Vec::new(), 0usize);
                for (idx, raw) in tab.nav_history.into_iter().enumerate() {
                    let u = raw.trim();
                    if is_safe_persisted_browser_url(u) {
                        if idx <= tab.nav_index { next_idx = history.len(); }
                        history.push(u.to_string());
                        if history.len() >= 64 { break; }
                    }
                }
                if history.is_empty() { history.push(tab.url.clone()); next_idx = 0; }
                else { next_idx = next_idx.min(history.len() - 1); }
                tab.nav_history = history;
                tab.nav_index = next_idx;
                Some(tab)
            }),
            MAX_PERSISTED_BROWSER_TABS, |t| t.id.clone(),
        );
        let max_seq = self.tabs.iter().filter_map(|t| parse_numeric_tab_seq(&t.id)).max().unwrap_or(0);
        let live: HashSet<&str> = self.tabs.iter().map(|t| t.id.as_str()).collect();
        self.active_tab_id = self.active_tab_id.as_deref().map(str::trim).filter(|id| live.contains(id))
            .map(ToString::to_string).or_else(|| self.tabs.first().map(|t| t.id.clone()));
        self.next_tab_seq = self.next_tab_seq.max(max_seq.saturating_add(1)).max(1);
        self.closed_tabs = std::mem::take(&mut self.closed_tabs).into_iter().filter_map(|mut ct| {
            ct.url = ct.url.trim().to_string();
            is_safe_http_url(&ct.url).then(|| {
                ct.title = clean_trimmed(&ct.title, MAX_TITLE_BYTES);
                ct.profile_id = clean_opt(ct.profile_id.as_deref(), 64);
                ct
            })
        }).take(MAX_PERSISTED_CLOSED_BROWSER_TABS).collect();
        self.inspector_tab = self.inspector_tab.as_deref().and_then(normalize_browser_inspector_tab).map(ToString::to_string);
        self.user_task_space_tab_ids = dedup_by_key_capped(
            std::mem::take(&mut self.user_task_space_tab_ids).into_iter().map(|s| s.trim().to_string()).filter(|id| live.contains(id.as_str())),
            MAX_PERSISTED_BROWSER_TABS, |s| s.clone(),
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedMomentsSubView { #[default] Feed, ProfileAlbum { #[serde(default)] actor_id: String } }
impl From<&MomentsSubView> for PersistedMomentsSubView {
    fn from(v: &MomentsSubView) -> Self { match v { MomentsSubView::Feed => Self::Feed, MomentsSubView::ProfileAlbum { actor_id } => Self::ProfileAlbum { actor_id: actor_id.clone() } } }
}
impl From<&PersistedMomentsSubView> for MomentsSubView {
    fn from(v: &PersistedMomentsSubView) -> Self { match v { PersistedMomentsSubView::Feed => Self::Feed, PersistedMomentsSubView::ProfileAlbum { actor_id } => Self::ProfileAlbum { actor_id: actor_id.clone() } } }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedMomentsState {
    pub sub_view: PersistedMomentsSubView, pub feed_tab: PersistedMomentsFeedTab,
    pub profile_tab: PersistedMomentsProfileTab, pub music_filter: PersistedMomentsWorksFilter,
    pub books_filter: PersistedMomentsWorksFilter, pub games_filter: PersistedMomentsGamesFilter,
    pub shop_filter: PersistedMomentsShopFilter,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedMiniAppTabKind {
    OfflineFapp { #[serde(default)] app_id: String },
    HostedUrl { #[serde(default)] app_id: String, #[serde(default)] url: String, #[serde(default)] short_name: String },
    OnlineBotMiniApp {
        #[serde(default)] bot_username: String, #[serde(default)] short_name: String,
        #[serde(default)] app_id: Option<String>, #[serde(default)] custom_url: Option<String>,
        #[serde(default)] launch_mode: Option<String>, #[serde(default)] start_param: Option<String>,
    },
}
impl Default for PersistedMiniAppTabKind { fn default() -> Self { Self::OfflineFapp { app_id: String::new() } } }

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedMiniAppTab {
    pub instance_id: String, pub kind: PersistedMiniAppTabKind,
    pub app_title: String, pub source_chat_id: Option<u64>,
}
impl PersistedMiniAppTab {
    fn sanitize(&mut self) -> bool {
        self.instance_id = clean_trimmed(&self.instance_id, 128);
        if self.instance_id.is_empty() { return false; }
        self.app_title = clean_trimmed(&self.app_title, MAX_TITLE_BYTES);
        match &mut self.kind {
            PersistedMiniAppTabKind::OfflineFapp { app_id } => { *app_id = clean_trimmed(app_id, 256); is_safe_fapp_id(app_id) }
            PersistedMiniAppTabKind::HostedUrl { app_id, url, short_name } => {
                *app_id = clean_trimmed(app_id, 256); *url = url.trim().to_string(); *short_name = clean_trimmed(short_name, 128);
                is_safe_http_url(url) && (!app_id.is_empty() || !short_name.is_empty())
            }
            PersistedMiniAppTabKind::OnlineBotMiniApp { bot_username, short_name, app_id, custom_url, launch_mode, start_param } => {
                *bot_username = clean_trimmed(bot_username, 128); *short_name = clean_trimmed(short_name, 128);
                *app_id = clean_opt(app_id.as_deref(), 256);
                *custom_url = custom_url.as_deref().map(str::trim).filter(|u| is_safe_http_url(u)).map(ToString::to_string);
                *launch_mode = clean_opt(launch_mode.as_deref(), 64); *start_param = clean_opt(start_param.as_deref(), 512);
                !bot_username.is_empty() && (!short_name.is_empty() || custom_url.is_some() || app_id.is_some())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedCustomTabKind {
    Page { #[serde(default)] body: String },
    BotMarkdownDoc {
        #[serde(default)]
        bot_user_id: i64,
        #[serde(default)]
        bot_name: String,
        #[serde(default)]
        bot_handle: String,
        doc_kind: fabushi_harness::BotMarkdownDocKind,
        #[serde(default)]
        body: String,
    },
    Terminal { #[serde(default)] cwd: Option<String> },
    Presentation { #[serde(default)] slides: Vec<(String, String)>, #[serde(default)] active_slide_idx: usize },
}
impl Default for PersistedCustomTabKind { fn default() -> Self { Self::Page { body: String::new() } } }

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedCustomTab { pub id: String, pub title: String, pub kind: PersistedCustomTabKind }
impl PersistedCustomTab {
    fn sanitize(&mut self) -> bool {
        self.id = clean_trimmed(&self.id, 128);
        if self.id.is_empty() { return false; }
        self.title = clean_trimmed(&self.title, MAX_TITLE_BYTES);
        match &mut self.kind {
            PersistedCustomTabKind::Page { body } => *body = truncate_utf8_str(body, MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES).to_string(),
            PersistedCustomTabKind::BotMarkdownDoc { bot_name, bot_handle, body, .. } => {
                *bot_name = clean_trimmed(bot_name, 128);
                *bot_handle = clean_trimmed(bot_handle, 128);
                *body = truncate_utf8_str(body, MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES).to_string();
            }
            PersistedCustomTabKind::Terminal { cwd } => {
                *cwd = cwd.as_deref().map(str::trim).filter(|p| !p.is_empty() && !p.contains('\0') && p.len() <= MAX_PATH_BYTES).map(ToString::to_string);
            }
            PersistedCustomTabKind::Presentation { slides, active_slide_idx } => {
                slides.truncate(MAX_PERSISTED_PRESENTATION_SLIDES);
                for (t, b) in slides.iter_mut() { *t = truncate_utf8_str(t, 256).to_string(); *b = truncate_utf8_str(b, 16 * 1024).to_string(); }
                *active_slide_idx = if slides.is_empty() { 0 } else { (*active_slide_idx).min(slides.len() - 1) };
            }
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedRightSidePanel {
    pub open: bool, pub width_px: f32, pub lower_share: f32, pub maximized: bool,
    pub user_resized_width: bool, pub pre_fullscreen_width_px: Option<f32>,
    pub full_view_showing_bot: bool, pub full_view_bot_dock_mode: PersistedFullViewBotDockMode,
    pub open_tabs: Vec<SidePanelPaneKind>, pub active_top_tab: Option<SidePanelPaneKind>,
    pub split_bottom_pane: Option<SidePanelPaneKind>,
    pub browser_tab_ids: Vec<String>, pub active_browser_tab_id: Option<String>, pub browser_page_tabs_shown: bool,
    pub miniapp_tabs: Vec<PersistedMiniAppTab>, pub active_miniapp_tab_id: Option<String>,
    pub custom_tabs: Vec<PersistedCustomTab>, pub active_custom_tab_id: Option<String>,
    pub files_open_paths: Vec<String>, pub files_active_path: Option<String>,
}
impl Default for PersistedRightSidePanel {
    fn default() -> Self {
        Self {
            open: false, width_px: SETTINGS_PANEL_DEFAULT, lower_share: SIDE_PANEL_LOWER_SHARE_DEFAULT,
            maximized: false, user_resized_width: false, pre_fullscreen_width_px: None,
            full_view_showing_bot: false, full_view_bot_dock_mode: PersistedFullViewBotDockMode::MinimizedIcon,
            open_tabs: Vec::new(), active_top_tab: None, split_bottom_pane: None, browser_tab_ids: Vec::new(),
            active_browser_tab_id: None, browser_page_tabs_shown: false, miniapp_tabs: Vec::new(),
            active_miniapp_tab_id: None, custom_tabs: Vec::new(), active_custom_tab_id: None,
            files_open_paths: Vec::new(), files_active_path: None,
        }
    }
}
impl PersistedRightSidePanel {
    pub fn total_tab_count(&self) -> usize {
        let non_browser = self.open_tabs.iter().filter(|&&p| p != SidePanelPaneKind::Browser).count();
        let bottom_extra = self.split_bottom_pane.filter(|p| *p != SidePanelPaneKind::Browser && !self.open_tabs.contains(p)).is_some() as usize;
        self.miniapp_tabs.len() + self.custom_tabs.len() + self.browser_tab_ids.len() + non_browser + bottom_extra
    }
    pub fn has_any_workspace_tabs(&self) -> bool {
        !self.miniapp_tabs.is_empty() || !self.custom_tabs.is_empty() || !self.open_tabs.is_empty()
            || !self.browser_tab_ids.is_empty() || self.split_bottom_pane.is_some()
    }
    pub fn sanitize(&mut self, live_browser_ids: Option<&HashSet<String>>) {
        self.width_px = clamp_finite(self.width_px, SIDE_PANEL_WIDTH_MIN_PX, SIDE_PANEL_WIDTH_MAX_PX, SETTINGS_PANEL_DEFAULT);
        self.lower_share = clamp_finite(self.lower_share, SIDE_PANEL_LOWER_SHARE_MIN, SIDE_PANEL_LOWER_SHARE_MAX, SIDE_PANEL_LOWER_SHARE_DEFAULT);
        self.pre_fullscreen_width_px = self.pre_fullscreen_width_px.and_then(|w| w.is_finite().then(|| clamp_finite(w, SIDE_PANEL_WIDTH_MIN_PX, SIDE_PANEL_WIDTH_MAX_PX, SETTINGS_PANEL_DEFAULT)));
        self.open_tabs = dedup_by_key_capped(std::mem::take(&mut self.open_tabs), SidePanelPaneKind::ALL.len(), |p| *p);
        self.active_top_tab = self.active_top_tab.filter(|p| self.open_tabs.contains(p));
        if self.split_bottom_pane == self.active_top_tab { self.split_bottom_pane = None; }
        self.browser_tab_ids = dedup_by_key_capped(std::mem::take(&mut self.browser_tab_ids).into_iter().map(|id| clean_trimmed(&id, 128)).filter(|id| !id.is_empty() && live_browser_ids.is_none_or(|live| live.contains(id))), MAX_PERSISTED_BROWSER_TABS, |s| s.clone());
        self.active_browser_tab_id = self.active_browser_tab_id.as_deref().map(str::trim).filter(|id| self.browser_tab_ids.iter().any(|b| b.as_str() == *id)).map(ToString::to_string).or_else(|| self.browser_tab_ids.last().cloned());
        self.miniapp_tabs = dedup_by_key_capped(std::mem::take(&mut self.miniapp_tabs).into_iter().filter_map(|mut t| t.sanitize().then_some(t)), MAX_PERSISTED_MINIAPP_TABS_PER_CHAT, |t| t.instance_id.clone());
        self.active_miniapp_tab_id = self.active_miniapp_tab_id.as_deref().map(str::trim).filter(|id| self.miniapp_tabs.iter().any(|t| t.instance_id.as_str() == *id)).map(ToString::to_string);
        self.custom_tabs = dedup_by_key_capped(std::mem::take(&mut self.custom_tabs).into_iter().filter_map(|mut t| t.sanitize().then_some(t)), MAX_PERSISTED_CUSTOM_TABS_PER_CHAT, |t| t.id.clone());
        self.active_custom_tab_id = self.active_custom_tab_id.as_deref().map(str::trim).filter(|id| self.custom_tabs.iter().any(|t| t.id.as_str() == *id)).map(ToString::to_string);
        if self.active_miniapp_tab_id.is_some() { self.active_custom_tab_id = None; self.active_top_tab = None; self.split_bottom_pane = None; }
        else if self.active_custom_tab_id.is_some() { self.active_top_tab = None; self.split_bottom_pane = None; }
        self.files_open_paths = dedup_by_key_capped(std::mem::take(&mut self.files_open_paths).into_iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty() && !p.contains('\0') && p.len() <= MAX_PATH_BYTES), 32, |s| s.clone());
        self.files_active_path = self.files_active_path.as_deref().map(str::trim).filter(|p| self.files_open_paths.iter().any(|o| o.as_str() == *p)).map(ToString::to_string);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedFloatingTabContent {
    MiniApp(PersistedMiniAppTab),
    BrowserTab { #[serde(default)] tab_id: String, #[serde(default)] title: String, #[serde(default)] url: String },
    CustomTab(PersistedCustomTab),
    SidePane(SidePanelPaneKind),
}
impl Default for PersistedFloatingTabContent { fn default() -> Self { Self::SidePane(SidePanelPaneKind::Files) } }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedFloatingWindow {
    pub id: String, pub bound_chat_id: u64, pub content: PersistedFloatingTabContent,
    pub pos_x: f32, pub pos_y: f32, pub width: f32, pub height: f32, pub z_order: u64, pub collapsed: bool,
}
impl Default for PersistedFloatingWindow {
    fn default() -> Self {
        Self {
            id: String::new(), bound_chat_id: 0, content: PersistedFloatingTabContent::default(),
            pos_x: FLOATING_POS_DEFAULT_PX, pos_y: FLOATING_POS_DEFAULT_PX,
            width: FLOATING_TAB_DEFAULT_W, height: FLOATING_TAB_DEFAULT_H, z_order: 0, collapsed: false,
        }
    }
}
impl PersistedFloatingWindow {
    fn sanitize(&mut self) -> bool {
        self.id = clean_trimmed(&self.id, 128);
        if self.id.is_empty() { return false; }
        self.pos_x = clamp_finite(self.pos_x, 0.0, 4000.0, FLOATING_POS_DEFAULT_PX);
        self.pos_y = clamp_finite(self.pos_y, 0.0, 4000.0, FLOATING_POS_DEFAULT_PX);
        self.width = clamp_finite(self.width, FLOATING_WINDOW_MIN_W, FLOATING_WIDTH_MAX_PX, FLOATING_TAB_DEFAULT_W);
        self.height = clamp_finite(self.height, FLOATING_WINDOW_MIN_H, FLOATING_HEIGHT_MAX_PX, FLOATING_TAB_DEFAULT_H);
        match &mut self.content {
            PersistedFloatingTabContent::MiniApp(tab) => tab.sanitize(),
            PersistedFloatingTabContent::BrowserTab { tab_id, title, url } => {
                *tab_id = clean_trimmed(tab_id, 128); *title = clean_trimmed(title, MAX_TITLE_BYTES); *url = url.trim().to_string();
                !tab_id.is_empty() && is_safe_persisted_browser_url(url)
            }
            PersistedFloatingTabContent::CustomTab(tab) => tab.sanitize(),
            PersistedFloatingTabContent::SidePane(_) => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedFloatingGameTarget {
    InstalledFapp { #[serde(default)] app_id: String, #[serde(default)] version: Option<String> },
    HostedUrl { #[serde(default)] app_id: String, #[serde(default)] launch_url: String },
    RemoteStoreApp { #[serde(default)] app_id: String, #[serde(default)] version: String, #[serde(default)] is_hosted_url: bool, #[serde(default)] launch_url: Option<String> },
    OnlineMiniApp { #[serde(default)] bot_username: String, #[serde(default)] short_name: String, #[serde(default)] web_url: Option<String> },
    LegacyCreation { #[serde(default)] creation_id: String },
}
macro_rules! impl_game_target_from {
    ($src:ident => $dst:ident) => {
        impl From<&$src> for $dst {
            fn from(v: &$src) -> Self {
                match v {
                    $src::InstalledFapp { app_id, version } => Self::InstalledFapp { app_id: app_id.clone(), version: version.clone() },
                    $src::HostedUrl { app_id, launch_url } => Self::HostedUrl { app_id: app_id.clone(), launch_url: launch_url.clone() },
                    $src::RemoteStoreApp { app_id, version, is_hosted_url, launch_url } => Self::RemoteStoreApp { app_id: app_id.clone(), version: version.clone(), is_hosted_url: *is_hosted_url, launch_url: launch_url.clone() },
                    $src::OnlineMiniApp { bot_username, short_name, web_url } => Self::OnlineMiniApp { bot_username: bot_username.clone(), short_name: short_name.clone(), web_url: web_url.clone() },
                    $src::LegacyCreation { creation_id } => Self::LegacyCreation { creation_id: creation_id.clone() },
                }
            }
        }
    };
}
impl_game_target_from!(FloatingGameTarget => PersistedFloatingGameTarget);
impl_game_target_from!(PersistedFloatingGameTarget => FloatingGameTarget);

/// Paused/collapsed snapshot of the Global Floating Dock (restores into `EdgeButton` mode).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedFloatingDock {
    pub kind: PersistedFloatingMediaKind, pub active_item_id: Option<String>,
    pub active_track_id: Option<String>, pub title: String, pub subtitle: String,
    pub cover_emoji: String, pub cover_image_url: Option<String>,
    pub game_target: Option<PersistedFloatingGameTarget>,
}
impl PersistedFloatingDock {
    fn sanitize(&mut self) -> bool {
        self.active_item_id = clean_opt(self.active_item_id.as_deref(), 256);
        self.active_track_id = clean_opt(self.active_track_id.as_deref(), 256);
        self.title = clean_trimmed(&self.title, MAX_TITLE_BYTES);
        self.subtitle = clean_trimmed(&self.subtitle, MAX_TITLE_BYTES);
        self.cover_emoji = clean_trimmed(&self.cover_emoji, 32);
        self.cover_image_url = self.cover_image_url.as_deref().map(str::trim).filter(|u| is_safe_http_url(u)).map(ToString::to_string);
        self.game_target = self.game_target.take().filter(|t| match t {
            PersistedFloatingGameTarget::InstalledFapp { app_id, .. } => is_safe_fapp_id(app_id.trim()),
            PersistedFloatingGameTarget::HostedUrl { app_id, launch_url } => !app_id.trim().is_empty() && is_safe_http_url(launch_url),
            PersistedFloatingGameTarget::RemoteStoreApp { app_id, launch_url, .. } => !app_id.trim().is_empty() && launch_url.as_deref().is_none_or(is_safe_http_url),
            PersistedFloatingGameTarget::OnlineMiniApp { bot_username, short_name, web_url } => !bot_username.trim().is_empty() && !short_name.trim().is_empty() && web_url.as_deref().is_none_or(is_safe_http_url),
            PersistedFloatingGameTarget::LegacyCreation { creation_id } => !creation_id.trim().is_empty(),
        });
        self.active_item_id.is_some() || self.game_target.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceTabSessionV1 {
    #[serde(default = "default_missing_schema_version")] pub version: u32,
    #[serde(default)] pub saved_at_unix_ms: u64,
    #[serde(default)] pub active_panel: Option<PersistedActiveWorkspacePanel>,
    #[serde(default)] pub active_chat_id: Option<u64>,
    #[serde(default)] pub active_topic_by_chat: BTreeMap<u64, i64>,
    #[serde(default)] pub browser_session: Option<PersistedBrowserSession>,
    #[serde(default)] pub moments: Option<PersistedMomentsState>,
    #[serde(default)] pub unscoped_side_panel: Option<PersistedRightSidePanel>,
    #[serde(default)] pub side_panels_by_chat: BTreeMap<u64, PersistedRightSidePanel>,
    #[serde(default)] pub floating_windows: Vec<PersistedFloatingWindow>,
    #[serde(default)] pub floating_dock: Option<PersistedFloatingDock>,
}
impl Default for WorkspaceTabSessionV1 {
    fn default() -> Self {
        Self {
            version: WORKSPACE_TAB_SESSION_SCHEMA_VERSION, saved_at_unix_ms: 0, active_panel: None,
            active_chat_id: None, active_topic_by_chat: BTreeMap::new(), browser_session: None,
            moments: None, unscoped_side_panel: None, side_panels_by_chat: BTreeMap::new(),
            floating_windows: Vec::new(), floating_dock: None,
        }
    }
}
impl WorkspaceTabSessionV1 {
    pub fn is_supported_version(&self) -> bool { self.version >= 1 && self.version <= WORKSPACE_TAB_SESSION_SCHEMA_VERSION }
    pub fn sanitize(&mut self) {
        if self.active_topic_by_chat.len() > 128 {
            let keep: HashSet<u64> = self.active_topic_by_chat.keys().copied().take(128).collect();
            self.active_topic_by_chat.retain(|k, _| keep.contains(k));
        }
        if let Some(ref mut browser) = self.browser_session { browser.sanitize(); }
        let live_browser_ids: Option<HashSet<String>> = self.browser_session.as_ref().map(|bs| bs.tabs.iter().map(|t| t.id.clone()).collect());
        if let Some(ref mut moments) = self.moments {
            if let PersistedMomentsSubView::ProfileAlbum { ref mut actor_id } = moments.sub_view {
                *actor_id = clean_trimmed(actor_id, 256);
                if actor_id.is_empty() { moments.sub_view = PersistedMomentsSubView::Feed; }
            }
        }
        if let Some(ref mut panel) = self.unscoped_side_panel { panel.sanitize(live_browser_ids.as_ref()); }
        if self.side_panels_by_chat.len() > MAX_PERSISTED_CHATS {
            let mut keep = HashSet::with_capacity(MAX_PERSISTED_CHATS);
            if let Some(cid) = self.active_chat_id.filter(|c| self.side_panels_by_chat.contains_key(c)) { keep.insert(cid); }
            for &cid in self.side_panels_by_chat.keys() { if keep.len() >= MAX_PERSISTED_CHATS { break; } keep.insert(cid); }
            self.side_panels_by_chat.retain(|cid, _| keep.contains(cid));
        }
        for panel in self.side_panels_by_chat.values_mut() { panel.sanitize(live_browser_ids.as_ref()); }
        self.floating_windows = dedup_by_key_capped(
            std::mem::take(&mut self.floating_windows).into_iter().filter_map(|mut w| w.sanitize().then_some(w)),
            MAX_PERSISTED_FLOATING_WINDOWS, |w| w.id.clone(),
        );
        if let Some(mut dock) = self.floating_dock.take() { if dock.sanitize() { self.floating_dock = Some(dock); } }
    }
}

const CANONICAL_SAVED_AT_PREFIX: &[u8] = b"{\"version\":1,\"saved_at_unix_ms\":0,";
const _: () = assert!(WORKSPACE_TAB_SESSION_SCHEMA_VERSION == 1);

/// Splices `saved_at_unix_ms` into already-serialized canonical compact JSON without running a
/// second `serde_json` pass over the full session graph.
fn splice_saved_at_timestamp(canonical: &[u8], saved_at_unix_ms: u64) -> Vec<u8> {
    if saved_at_unix_ms == 0 || !canonical.starts_with(CANONICAL_SAVED_AT_PREFIX) {
        return canonical.to_vec();
    }
    let rest = &canonical[CANONICAL_SAVED_AT_PREFIX.len()..];
    let prefix = format!(
        "{{\"version\":{},\"saved_at_unix_ms\":{},",
        WORKSPACE_TAB_SESSION_SCHEMA_VERSION, saved_at_unix_ms
    );
    let mut out = Vec::with_capacity(prefix.len() + rest.len());
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(rest);
    out
}

pub fn serialize_workspace_tab_session_canonical(session: &WorkspaceTabSessionV1) -> Result<Vec<u8>, String> {
    let mut normalized = session.clone();
    normalized.version = WORKSPACE_TAB_SESSION_SCHEMA_VERSION;
    normalized.saved_at_unix_ms = 0;
    normalized.sanitize();
    serde_json::to_vec(&normalized).map_err(|e| format!("Failed serializing tab session: {e}"))
}

/// Atomically writes pre-serialized canonical tab-session bytes (splicing `saved_at_unix_ms`
/// without re-serializing) under the process-wide I/O lock.
pub fn write_workspace_tab_session_bytes(
    preferences_dir: &Path,
    canonical: &[u8],
    saved_at_unix_ms: u64,
) -> Result<(), String> {
    let payload = splice_saved_at_timestamp(canonical, saved_at_unix_ms);
    let target = preferences_dir.join(WORKSPACE_TAB_SESSION_FILE);
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    fabushi_harness::storage::write_file_atomic(&target, &payload, true)
        .map_err(|e| format!("Failed writing {}: {e}", target.display()))
}

pub fn save_workspace_tab_session(preferences_dir: &Path, session: &WorkspaceTabSessionV1) -> Result<Vec<u8>, String> {
    let saved_at = session.saved_at_unix_ms;
    let canonical = serialize_workspace_tab_session_canonical(session)?;
    write_workspace_tab_session_bytes(preferences_dir, &canonical, saved_at)?;
    Ok(canonical)
}
fn quarantine_corrupt_session_file(path: &Path, reason: &str) {
    let Some(parent) = path.parent() else { return; };
    let ts = now_unix_ms();
    let mut dst = parent.join(format!("fabushi-workspace-tabs-v1.corrupt-{ts}.json"));
    if dst.exists() { dst = parent.join(format!("fabushi-workspace-tabs-v1.corrupt-{ts}-{}.json", QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed))); }
    let _ = fs::rename(path, &dst);
    eprintln!("[Fabushi][tab-session] quarantined {} -> {} ({reason})", path.display(), dst.display());
}
pub fn load_workspace_tab_session(preferences_dir: &Path) -> Option<WorkspaceTabSessionV1> {
    let _guard = io_lock().lock().unwrap_or_else(|e| e.into_inner());
    let path = preferences_dir.join(WORKSPACE_TAB_SESSION_FILE);
    let raw = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => { eprintln!("[Fabushi][tab-session] failed reading {}: {err}", path.display()); return None; }
    };
    let mut session = match serde_json::from_str::<WorkspaceTabSessionV1>(&raw) {
        Ok(parsed) => parsed,
        Err(err) => { quarantine_corrupt_session_file(&path, &format!("invalid JSON: {err}")); return None; }
    };
    if !session.is_supported_version() {
        quarantine_corrupt_session_file(&path, &format!("unsupported schema version {}", session.version));
        return None;
    }
    session.sanitize();
    Some(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_roundtrip_and_canonical_fingerprint_ignores_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut session = WorkspaceTabSessionV1 {
            saved_at_unix_ms: 1_700_000_000_000,
            active_panel: Some(PersistedActiveWorkspacePanel::ContentHub(PersistedContentHubSection::AppStore)),
            active_chat_id: Some(42), active_topic_by_chat: BTreeMap::from([(42, 7)]),
            browser_session: Some(PersistedBrowserSession {
                tabs: vec![PersistedBrowserTab { id: "browser-tab-3".into(), title: "Docs".into(), url: "https://example.com/docs".into(), nav_history: vec!["https://example.com".into(), "https://example.com/docs".into()], nav_index: 1, profile_id: "default".into(), profile_hue: Some(210) }],
                active_tab_id: Some("browser-tab-3".into()), next_tab_seq: 4,
                closed_tabs: vec![PersistedClosedBrowserTab { title: "Closed".into(), url: "https://example.org".into(), index: 0, profile_id: None, profile_hue: None }],
                page_tabs_shown: true, inspector_open: true, inspector_tab: Some("design".into()), user_task_space_tab_ids: vec!["browser-tab-3".into()],
            }),
            side_panels_by_chat: BTreeMap::from([(42, PersistedRightSidePanel {
                open: true, width_px: 520.0, lower_share: 0.4,
                open_tabs: vec![SidePanelPaneKind::Browser, SidePanelPaneKind::Feed], active_top_tab: Some(SidePanelPaneKind::Feed),
                browser_tab_ids: vec!["browser-tab-3".into()], active_browser_tab_id: Some("browser-tab-3".into()),
                miniapp_tabs: vec![PersistedMiniAppTab { instance_id: "miniapp-tab-1".into(), kind: PersistedMiniAppTabKind::OfflineFapp { app_id: "com.fabushi.zen".into() }, app_title: "禅房".into(), source_chat_id: Some(42) }],
                custom_tabs: vec![PersistedCustomTab { id: "custom-1".into(), title: "Notes".into(), kind: PersistedCustomTabKind::Page { body: "hello".into() } }],
                ..Default::default()
            })]),
            ..Default::default()
        };
        let fp1 = save_workspace_tab_session(dir.path(), &session).expect("save");
        session.saved_at_unix_ms = 1_799_999_999_999;
        assert_eq!(fp1, serialize_workspace_tab_session_canonical(&session).expect("canonical"));
        let loaded = load_workspace_tab_session(dir.path()).expect("load");
        assert_eq!(loaded.saved_at_unix_ms, 1_700_000_000_000);
        assert_eq!((loaded.active_chat_id, loaded.side_panels_by_chat[&42].total_tab_count()), (Some(42), 4));
        assert_eq!(loaded.browser_session.as_ref().unwrap().tabs[0].url, "https://example.com/docs");
    }

    #[test]
    fn test_sanitize_drops_unsafe_urls_clamps_bounds_and_truncates_utf8() {
        let mut big_zh = "禅".repeat(MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES / 3 + 10);
        big_zh.push('界');
        let mut session = WorkspaceTabSessionV1 {
            browser_session: Some(PersistedBrowserSession {
                tabs: vec![
                    PersistedBrowserTab { id: "browser-tab-1".into(), url: "javascript:alert(1)".into(), ..Default::default() },
                    PersistedBrowserTab { id: "browser-tab-2".into(), url: "file:///etc/passwd".into(), ..Default::default() },
                    PersistedBrowserTab { id: "browser-tab-5".into(), url: "https://safe.example/app".into(), nav_history: vec!["data:text/html,bad".into(), "https://safe.example/app".into()], nav_index: 1, ..Default::default() },
                ],
                active_tab_id: Some("browser-tab-1".into()), next_tab_seq: 1, inspector_tab: Some("UNKNOWN".into()), ..Default::default()
            }),
            unscoped_side_panel: Some(PersistedRightSidePanel {
                open: true, width_px: f32::NAN, lower_share: 9.0, pre_fullscreen_width_px: Some(99999.0),
                open_tabs: vec![SidePanelPaneKind::Feed, SidePanelPaneKind::Feed], active_top_tab: Some(SidePanelPaneKind::Settings),
                browser_tab_ids: vec!["browser-tab-1".into(), "browser-tab-5".into()], active_browser_tab_id: Some("browser-tab-1".into()),
                miniapp_tabs: vec![PersistedMiniAppTab { instance_id: "m1".into(), kind: PersistedMiniAppTabKind::OfflineFapp { app_id: "/Applications/Fabushi.app/bad".into() }, app_title: "Evil".into(), source_chat_id: None }],
                custom_tabs: vec![PersistedCustomTab { id: "c1".into(), title: "CJK".into(), kind: PersistedCustomTabKind::Page { body: big_zh } }],
                ..Default::default()
            }),
            floating_windows: (0..20).map(|i| PersistedFloatingWindow {
                id: format!("fw-{i}"), bound_chat_id: 9, content: PersistedFloatingTabContent::SidePane(SidePanelPaneKind::Files),
                pos_x: f32::INFINITY, pos_y: -50.0, width: 10.0, height: 99999.0, z_order: i as u64, collapsed: false,
            }).collect(),
            ..Default::default()
        };
        session.sanitize();
        let bs = session.browser_session.as_ref().unwrap();
        assert_eq!((bs.tabs.len(), bs.tabs[0].id.as_str(), bs.active_tab_id.as_deref(), bs.next_tab_seq, bs.inspector_tab.as_deref()), (1, "browser-tab-5", Some("browser-tab-5"), 6, None));
        let sp = session.unscoped_side_panel.as_ref().unwrap();
        assert_eq!((sp.width_px, sp.lower_share, sp.pre_fullscreen_width_px), (SETTINGS_PANEL_DEFAULT, SIDE_PANEL_LOWER_SHARE_MAX, Some(SIDE_PANEL_WIDTH_MAX_PX)));
        assert_eq!((&sp.open_tabs[..], sp.active_top_tab, &sp.browser_tab_ids[..]), (&[SidePanelPaneKind::Feed][..], None, &["browser-tab-5".to_string()][..]));
        assert!(sp.miniapp_tabs.is_empty());
        assert!(matches!(sp.custom_tabs[0].kind, PersistedCustomTabKind::Page { ref body } if body.len() <= MAX_PERSISTED_CUSTOM_PAGE_BODY_BYTES && body.is_char_boundary(body.len())));
        assert_eq!((session.floating_windows.len(), session.floating_windows[0].pos_x, session.floating_windows[0].pos_y, session.floating_windows[0].width, session.floating_windows[0].height), (MAX_PERSISTED_FLOATING_WINDOWS, FLOATING_POS_DEFAULT_PX, 0.0, FLOATING_WINDOW_MIN_W, FLOATING_HEIGHT_MAX_PX));
    }

    #[test]
    fn test_corrupt_and_future_version_files_are_quarantined() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join(WORKSPACE_TAB_SESSION_FILE);
        for payload in ["{not-valid-json", r#"{"version": 999}"#, r#"{"unknown": true}"#] {
            fs::write(&target, payload).expect("write");
            assert!(load_workspace_tab_session(dir.path()).is_none() && !target.exists());
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().contains(".corrupt-")).count(), 3);
    }
}
