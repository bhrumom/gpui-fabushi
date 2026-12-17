//! Persistent Application Preferences
//! Upstream: Telegram/SourceFiles/storage/localstorage.h (DBI_APPLICATION_SETTINGS 0x5e)
//! Milestone 3: Feature F11 — Preference Binding & Dual-Engine Persistence

use gpui_telegram_client::storage::Localstorage;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);
static PREFERENCES_FILE_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn preferences_file_io_lock() -> &'static Mutex<()> {
    PREFERENCES_FILE_IO_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferences {
    pub enabled: bool,
    pub sound_enabled: bool,
    pub private_chats: bool,
    pub groups: bool,
    pub channels: bool,
    pub flash_taskbar: bool,
    pub badge_count_messages: bool,
    pub include_muted_in_badge: bool,
    #[serde(default = "default_true")]
    pub reaction_notifications: bool,
    #[serde(default = "default_true")]
    pub story_reaction_notifications: bool,
    #[serde(default)]
    pub reaction_contacts_only: bool,
    #[serde(default = "default_true")]
    pub reaction_sound_enabled: bool,
    #[serde(default = "default_true")]
    pub type_alerts_enabled: bool,
    #[serde(default = "default_true")]
    pub type_preview_enabled: bool,
    #[serde(default = "default_true")]
    pub type_sound_enabled: bool,
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            sound_enabled: true,
            private_chats: true,
            groups: true,
            channels: false,
            flash_taskbar: true,
            badge_count_messages: true,
            include_muted_in_badge: false,
            reaction_notifications: true,
            story_reaction_notifications: true,
            reaction_contacts_only: false,
            reaction_sound_enabled: true,
            type_alerts_enabled: true,
            type_preview_enabled: true,
            type_sound_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDownloadPreferences {
    pub photos: bool,
    pub videos: bool,
    pub files: bool,
    pub max_file_size_mb: i64,
}

impl Default for AutoDownloadPreferences {
    fn default() -> Self {
        Self {
            photos: true,
            videos: true,
            files: false,
            max_file_size_mb: 10,
        }
    }
}

/// Default message/composer body font size aligned 1:1 with OpenBot `--openbot-text-lg: 15px`.
pub const OPENBOT_DEFAULT_FONT_SIZE_PX: u32 = 15;

fn default_bubble_radius() -> u32 {
    17
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatAppearancePreferences {
    pub theme_mode: ThemeMode,
    pub chat_preset: String,
    pub font_size: u32,
    #[serde(default = "default_bubble_radius")]
    pub bubble_radius: u32,
    pub animations_enabled: bool,
    pub send_on_enter: bool,
    pub suggest_stickers_by_emoji: bool,
    pub loop_animated_stickers: bool,
    pub blur_wallpaper: bool,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    /// Tracks one-time migration from legacy default `font_size = 13` to OpenBot `15px`.
    #[serde(default)]
    pub openbot_typography_migrated: bool,
}

impl Default for ChatAppearancePreferences {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::Dark,
            chat_preset: "Day".to_string(),
            font_size: OPENBOT_DEFAULT_FONT_SIZE_PX,
            bubble_radius: default_bubble_radius(),
            animations_enabled: true,
            send_on_enter: true,
            suggest_stickers_by_emoji: true,
            loop_animated_stickers: true,
            blur_wallpaper: false,
            sidebar_collapsed: false,
            openbot_typography_migrated: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizationPreferences {
    pub language_code: String,
}

impl Default for LocalizationPreferences {
    fn default() -> Self {
        Self {
            language_code: "zh-CN".to_string(),
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_max_cache_gb() -> u64 {
    16
}
fn default_retention_weeks() -> u32 {
    4
}
fn default_auto_lock_seconds() -> u64 {
    3600
}
fn default_power_saving_threshold() -> u32 {
    20
}
fn default_audio_input() -> String {
    "Default Microphone".to_string()
}
fn default_audio_output() -> String {
    "Default Output Device".to_string()
}
fn default_camera_device() -> String {
    "Default Camera".to_string()
}
fn default_search_engine() -> String {
    "google".to_string()
}
fn default_preferred_browser_engine() -> String {
    "auto".to_string()
}
fn default_point_and_chat_hotkey() -> String {
    fabushi_ui_specs::point_and_chat::HotkeySpec::default_for_platform(std::env::consts::OS)
        .to_config_string()
}
fn default_point_and_chat_capture_padding_px() -> u32 {
    12
}
fn default_point_and_chat_max_long_edge_px() -> u32 {
    1568
}

/// Granular Chrome-style account browser synchronization toggles.
/// All categories default to `true` so signing into a Fabushi account automatically
/// syncs and restores website sessions, saved logins, history, bookmarks, tabs, and site settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserSyncPreferences {
    /// Master switch for automatic account-linked browser data synchronization.
    #[serde(default = "default_true")]
    pub sync_enabled: bool,
    /// Sync active website login sessions (Cookies + per-origin localStorage).
    #[serde(default = "default_true")]
    pub sync_sessions_and_cookies: bool,
    /// Sync saved website logins, passwords, and TOTP secrets (`CredentialVault`).
    #[serde(default = "default_true")]
    pub sync_passwords: bool,
    /// Sync browsing history (including deletions and clear-all watermarks).
    #[serde(default = "default_true")]
    pub sync_history: bool,
    /// Sync persistent browser bookmarks.
    #[serde(default = "default_true")]
    pub sync_bookmarks: bool,
    /// Sync open tabs and recently closed tabs across devices.
    #[serde(default = "default_true")]
    pub sync_open_tabs: bool,
    /// Sync site permissions, per-site zoom levels, and portable browser preferences.
    #[serde(default = "default_true")]
    pub sync_settings: bool,
    /// Sync fingerprint browser profiles, proxy credentials, and each profile's isolated login sessions.
    #[serde(default = "default_true")]
    pub sync_fingerprint_profiles: bool,
}

impl Default for BrowserSyncPreferences {
    fn default() -> Self {
        Self {
            sync_enabled: true,
            sync_sessions_and_cookies: true,
            sync_passwords: true,
            sync_history: true,
            sync_bookmarks: true,
            sync_open_tabs: true,
            sync_settings: true,
            sync_fingerprint_profiles: true,
        }
    }
}

/// Built-in browser behavior, search engine, remote sign-in sharing, engine prefetch,
/// and AI browser subagent domain-policy preferences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserPreferences {
    /// Preferred built-in browser rendering engine:
    /// - `"auto"` (default): standalone CEF 156 Chromium sidecar engine across macOS/Windows/Linux
    ///   (temporarily falls back to macOS Native `WKWebView` before CEF finishes installing, and
    ///   seamlessly switches non-fingerprint macOS tabs to `WKWebView` for hardware H.264/HEVC/AAC
    ///   video playback when needed).
    /// - `"wkwebview"`: macOS Native WebKit (`WKWebView`, hardware H.264/HEVC/AAC; third-party
    ///   iCloud Passkeys require Apple's restricted browser entitlement and fail fast to fallback).
    /// - `"cef"`: standalone CEF 156 Chromium sidecar engine.
    #[serde(default = "default_preferred_browser_engine")]
    pub preferred_engine: String,
    /// Open links clicked in Fabushi inside the built-in browser (hold Shift to use system browser).
    #[serde(default = "default_true")]
    pub open_links_in_builtin_browser: bool,
    /// Open the built-in browser automatically when an AI agent opens a page.
    #[serde(default = "default_true")]
    pub auto_open_agent_pages: bool,
    /// Quietly download and warm the CEF 156 browser engine in the background.
    #[serde(default = "default_true")]
    pub background_prefetch_engine: bool,
    /// Share sign-in cookies between the local browser profile and remote server partitions.
    #[serde(default)]
    pub share_signins_with_remote: bool,
    /// Default address-bar search engine (`"google"`, `"bing"`, `"duckduckgo"`, `"baidu"`).
    #[serde(default = "default_search_engine")]
    pub default_search_engine: String,
    /// Permanently allowed domains/origins for the Fabushi browser subagent
    /// (e.g. `"docs.rs"`, `"*.github.com"`, `"http://127.0.0.1:3000"`).
    #[serde(default)]
    pub agent_allowed_origins: Vec<String>,
    /// Permanently blocked domains/origins for the Fabushi browser subagent
    /// (always takes precedence over allowlist and session approvals).
    #[serde(default)]
    pub agent_blocked_origins: Vec<String>,
    /// Allow controlled access to `localhost` / `127.0.0.1` / `[::1]` dev servers after approval
    /// (never overrides non-loopback private network or cloud metadata SSRF blocks).
    #[serde(default)]
    pub agent_allow_loopback_dev: bool,
    /// Optional dedicated model ID for the browser subagent (`None` inherits the primary model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_subagent_model: Option<String>,
    /// Chrome-style account-linked browser data synchronization settings.
    #[serde(default)]
    pub sync: BrowserSyncPreferences,
    /// Proactive background website login session keep-alive & sliding-expiration auto-refresh.
    #[serde(default)]
    pub session_keepalive: bot_browser::session_keepalive::SessionKeepAlivePreferences,
}

impl Default for BrowserPreferences {
    fn default() -> Self {
        Self {
            preferred_engine: default_preferred_browser_engine(),
            open_links_in_builtin_browser: true,
            auto_open_agent_pages: true,
            background_prefetch_engine: true,
            share_signins_with_remote: false,
            default_search_engine: default_search_engine(),
            agent_allowed_origins: Vec::new(),
            agent_blocked_origins: Vec::new(),
            agent_allow_loopback_dev: false,
            browser_subagent_model: None,
            sync: BrowserSyncPreferences::default(),
            session_keepalive: bot_browser::session_keepalive::SessionKeepAlivePreferences::default(),
        }
    }
}

impl BrowserPreferences {
    /// Resolves the normalized engine identifier for the current platform (`"wkwebview"` or `"cef"`),
    /// matching [`crate::views::browser::BrowserEngineKind::from_preference_with_cef_available`]
    /// when CEF is available (`"auto"` selects `"cef"` across all platforms; explicit
    /// `"wkwebview"`/`"webkit"`/`"safari"` selects `"wkwebview"` on macOS).
    pub fn resolved_engine_id(&self) -> &'static str {
        let normalized = self.preferred_engine.trim().to_ascii_lowercase();
        #[cfg(target_os = "macos")]
        {
            if matches!(normalized.as_str(), "wkwebview" | "webkit" | "safari") {
                "wkwebview"
            } else {
                "cef"
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = normalized;
            "cef"
        }
    }

    /// Returns `true` when this platform explicitly prefers macOS native `WKWebView`.
    pub fn prefers_native_wkwebview(&self) -> bool {
        self.resolved_engine_id() == "wkwebview"
    }

    /// Builds a normalized [`browser_policy::OriginPolicyConfig`] from persisted preferences.
    pub fn to_origin_policy_config(&self) -> browser_policy::OriginPolicyConfig {
        let mut allowlist = Vec::with_capacity(self.agent_allowed_origins.len());
        for raw in &self.agent_allowed_origins {
            if let Ok(norm) = browser_policy::normalize_origin_rule(raw) {
                if !allowlist.contains(&norm) {
                    allowlist.push(norm);
                }
            }
        }
        let mut blocklist = Vec::with_capacity(self.agent_blocked_origins.len());
        for raw in &self.agent_blocked_origins {
            if let Ok(norm) = browser_policy::normalize_origin_rule(raw) {
                if !blocklist.contains(&norm) {
                    blocklist.push(norm);
                }
            }
        }
        browser_policy::OriginPolicyConfig {
            allowlist,
            blocklist,
            allow_loopback_dev: self.agent_allow_loopback_dev,
            loopback_allowed_ports: Vec::new(),
        }
    }

    /// Validates, normalizes, deduplicates, and appends a rule to `agent_allowed_origins`.
    pub fn add_allowed_origin(&mut self, raw: &str) -> Result<String, String> {
        let normalized = browser_policy::normalize_origin_rule(raw)?;
        if !self.agent_allowed_origins.iter().any(|existing| {
            browser_policy::normalize_origin_rule(existing)
                .map(|n| n == normalized)
                .unwrap_or_else(|_| existing == &normalized)
        }) {
            self.agent_allowed_origins.push(normalized.clone());
        }
        Ok(normalized)
    }

    /// Removes a rule (matching exact or normalized form) from `agent_allowed_origins`.
    pub fn remove_allowed_origin(&mut self, rule: &str) -> bool {
        let normalized = browser_policy::normalize_origin_rule(rule).ok();
        let before = self.agent_allowed_origins.len();
        self.agent_allowed_origins.retain(|existing| {
            if existing == rule {
                return false;
            }
            if let Some(ref norm) = normalized {
                if browser_policy::normalize_origin_rule(existing)
                    .map(|n| n == *norm)
                    .unwrap_or(false)
                {
                    return false;
                }
            }
            true
        });
        self.agent_allowed_origins.len() != before
    }

    /// Validates, normalizes, deduplicates, and appends a rule to `agent_blocked_origins`.
    pub fn add_blocked_origin(&mut self, raw: &str) -> Result<String, String> {
        let normalized = browser_policy::normalize_origin_rule(raw)?;
        if !self.agent_blocked_origins.iter().any(|existing| {
            browser_policy::normalize_origin_rule(existing)
                .map(|n| n == normalized)
                .unwrap_or_else(|_| existing == &normalized)
        }) {
            self.agent_blocked_origins.push(normalized.clone());
        }
        Ok(normalized)
    }

    /// Removes a rule (matching exact or normalized form) from `agent_blocked_origins`.
    pub fn remove_blocked_origin(&mut self, rule: &str) -> bool {
        let normalized = browser_policy::normalize_origin_rule(rule).ok();
        let before = self.agent_blocked_origins.len();
        self.agent_blocked_origins.retain(|existing| {
            if existing == rule {
                return false;
            }
            if let Some(ref norm) = normalized {
                if browser_policy::normalize_origin_rule(existing)
                    .map(|n| n == *norm)
                    .unwrap_or(false)
                {
                    return false;
                }
            }
            true
        });
        self.agent_blocked_origins.len() != before
    }

    /// Sets or clears the dedicated browser subagent model (`None` / blank inherits primary model).
    pub fn set_browser_subagent_model(&mut self, model: Option<String>) {
        self.browser_subagent_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
    }
}

/// Per-bot execution routing preference on Desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BotExecutionMode {
    /// Run Fabushi bots locally in-process on Desktop when eligible (default).
    #[default]
    LocalFirst,
    /// Always delegate this bot's turns to cloud hosting instead of local desktop execution.
    CloudOnly,
}

/// Credential source used when a bot runs on cloud hosting (mobile/web or CloudOnly bots).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CloudHostingCredentialMode {
    /// Route cloud turns through Fabushi's managed platform cloud billing gateway (recommended).
    #[default]
    PlatformGateway,
    /// Use the user's explicitly configured cloud API key provider.
    CustomApiKey,
    /// Use explicitly opted-in cloud-synced OAuth credentials (only active when `allow_cloud_oauth_sync` is enabled).
    ExplicitOAuthOptIn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppPreferences {
    pub theme_mode: ThemeMode,
    pub notifications: NotificationPreferences,
    pub auto_download: AutoDownloadPreferences,
    pub appearance: ChatAppearancePreferences,
    pub localization: LocalizationPreferences,
    pub interface_scale_pct: u32,
    pub power_saving_enabled: bool,
    #[serde(default = "default_max_cache_gb")]
    pub max_cache_gb: u64,
    #[serde(default = "default_retention_weeks")]
    pub retention_weeks: u32,
    #[serde(default)]
    pub ask_download_path: bool,
    #[serde(default)]
    pub download_path: Option<String>,
    #[serde(default = "default_true")]
    pub opengl_enabled: bool,
    #[serde(default)]
    pub native_window_frame: bool,
    #[serde(default = "default_true")]
    pub tray_icon_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    #[serde(default)]
    pub local_passcode_hash: Option<String>,
    #[serde(default = "default_auto_lock_seconds")]
    pub auto_lock_seconds: u64,
    #[serde(default = "default_power_saving_threshold")]
    pub power_saving_threshold_pct: u32,
    #[serde(default = "default_true")]
    pub animate_stickers_chat: bool,
    #[serde(default = "default_true")]
    pub animate_stickers_panel: bool,
    #[serde(default = "default_true")]
    pub animate_emoji_panel: bool,
    #[serde(default = "default_true")]
    pub autoplay_gifs: bool,
    #[serde(default = "default_true")]
    pub autoplay_videos: bool,
    #[serde(default = "default_audio_input")]
    pub audio_input_device: String,
    #[serde(default = "default_audio_output")]
    pub audio_output_device: String,
    #[serde(default = "default_camera_device")]
    pub camera_device: String,
    #[serde(default)]
    pub folder_tags_enabled: bool,
    #[serde(default)]
    pub passkey_names: Vec<String>,
    #[serde(default)]
    pub connected_website_domains: Vec<String>,
    #[serde(default)]
    pub shortcuts_filter: String,
    #[serde(default = "default_true")]
    pub shortcuts_enabled: bool,
    #[serde(default)]
    pub business_configured_tools: Vec<String>,
    #[serde(default)]
    pub browser: BrowserPreferences,
    /// Per-bot execution mode overrides keyed by `bot_user_id` (`LocalFirst` by default).
    #[serde(default)]
    pub bot_execution_modes: std::collections::BTreeMap<u64, BotExecutionMode>,
    /// Explicit opt-in allowing local ChatGPT / Codex OAuth credentials to sync to cloud hosting.
    /// Defaults to `false` (strictly local-only on this desktop machine).
    #[serde(default)]
    pub allow_cloud_oauth_sync: bool,
    /// Preferred credential boundary for cloud-hosted / mobile-fallback bot turns.
    #[serde(default)]
    pub cloud_hosting_credential_mode: CloudHostingCredentialMode,
    /// Enable Fabushi Point and Chat (指向提问) global hotkey and overlay capture.
    #[serde(default = "default_true")]
    pub point_and_chat_enabled: bool,
    /// Persisted global hotkey spec string (e.g. `"Alt+Space"` on macOS, `"Alt+Shift+Space"` on Windows/Linux).
    #[serde(default = "default_point_and_chat_hotkey")]
    pub point_and_chat_hotkey: String,
    /// Attach surrounding window context image when a pointed target covers < 45% of its window.
    #[serde(default = "default_true")]
    pub point_and_chat_include_context_image: bool,
    /// Extract on-device OCR text from captured screen regions to augment visual context.
    #[serde(default = "default_true")]
    pub point_and_chat_enable_local_ocr: bool,
    /// Logical pixel margin added around captured screen targets (0..=48px, default 12px).
    #[serde(default = "default_point_and_chat_capture_padding_px")]
    pub point_and_chat_capture_padding_px: u32,
    /// Maximum long-edge resolution (px) for captured screenshots sent to the model (512..=3072px, default 1568px).
    #[serde(default = "default_point_and_chat_max_long_edge_px")]
    pub point_and_chat_max_long_edge_px: u32,
    /// Keep newly opened Point and Chat floating popovers pinned on top by default.
    #[serde(default)]
    pub point_and_chat_pin_popover_by_default: bool,
    /// Last Fabushi Bot user ID targeted inside Point and Chat (`None` uses default primary Bot).
    #[serde(default)]
    pub point_and_chat_last_bot_user_id: Option<i64>,
    /// Keep Fabushi and embedded mini-apps running when the computer is locked, idle, or the
    /// display is off by preventing OS system sleep and App Nap (machine-local only, default `true`).
    #[serde(default = "default_true")]
    pub keep_awake_when_locked: bool,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::Dark,
            notifications: NotificationPreferences::default(),
            auto_download: AutoDownloadPreferences::default(),
            appearance: ChatAppearancePreferences::default(),
            localization: LocalizationPreferences::default(),
            interface_scale_pct: 100,
            power_saving_enabled: false,
            max_cache_gb: default_max_cache_gb(),
            retention_weeks: default_retention_weeks(),
            ask_download_path: false,
            download_path: None,
            opengl_enabled: true,
            native_window_frame: false,
            tray_icon_enabled: true,
            auto_update_enabled: true,
            local_passcode_hash: None,
            auto_lock_seconds: default_auto_lock_seconds(),
            power_saving_threshold_pct: default_power_saving_threshold(),
            animate_stickers_chat: true,
            animate_stickers_panel: true,
            animate_emoji_panel: true,
            autoplay_gifs: true,
            autoplay_videos: true,
            audio_input_device: default_audio_input(),
            audio_output_device: default_audio_output(),
            camera_device: default_camera_device(),
            folder_tags_enabled: false,
            passkey_names: Vec::new(),
            connected_website_domains: Vec::new(),
            shortcuts_filter: String::new(),
            shortcuts_enabled: true,
            business_configured_tools: Vec::new(),
            browser: BrowserPreferences::default(),
            bot_execution_modes: std::collections::BTreeMap::new(),
            allow_cloud_oauth_sync: false,
            cloud_hosting_credential_mode: CloudHostingCredentialMode::PlatformGateway,
            point_and_chat_enabled: true,
            point_and_chat_hotkey: default_point_and_chat_hotkey(),
            point_and_chat_include_context_image: true,
            point_and_chat_enable_local_ocr: true,
            point_and_chat_capture_padding_px: default_point_and_chat_capture_padding_px(),
            point_and_chat_max_long_edge_px: default_point_and_chat_max_long_edge_px(),
            point_and_chat_pin_popover_by_default: false,
            point_and_chat_last_bot_user_id: None,
            keep_awake_when_locked: true,
        }
    }
}

impl AppPreferences {
    /// Returns the persisted execution routing mode for `bot_user_id` (`LocalFirst` by default).
    pub fn bot_execution_mode(&self, bot_user_id: u64) -> BotExecutionMode {
        self.bot_execution_modes
            .get(&bot_user_id)
            .copied()
            .unwrap_or(BotExecutionMode::LocalFirst)
    }

    /// Updates the execution mode for `bot_user_id`, returning `true` if the stored value changed.
    pub fn set_bot_execution_mode(&mut self, bot_user_id: u64, mode: BotExecutionMode) -> bool {
        let current = self.bot_execution_mode(bot_user_id);
        if current == mode {
            return false;
        }
        match mode {
            BotExecutionMode::LocalFirst => {
                self.bot_execution_modes.remove(&bot_user_id);
            }
            BotExecutionMode::CloudOnly => {
                self.bot_execution_modes.insert(bot_user_id, mode);
            }
        }
        true
    }

    /// Returns the effective cloud credential mode, falling back to `PlatformGateway` if
    /// `ExplicitOAuthOptIn` was previously saved while `allow_cloud_oauth_sync` is off.
    pub fn effective_cloud_hosting_credential_mode(&self) -> CloudHostingCredentialMode {
        if self.cloud_hosting_credential_mode == CloudHostingCredentialMode::ExplicitOAuthOptIn
            && !self.allow_cloud_oauth_sync
        {
            CloudHostingCredentialMode::PlatformGateway
        } else {
            self.cloud_hosting_credential_mode
        }
    }
    fn save_to_dir_unlocked(&self, dir: &Path) -> Result<(), std::io::Error> {
        fs::create_dir_all(dir)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }

        let target_path = dir.join("preferences.json");
        let tmp_path = dir.join(format!(
            ".preferences.tmp.{}.{}.{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));

        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let write_res = (|| -> Result<(), std::io::Error> {
            use std::io::Write;
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);

            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }

            let mut file = opts.open(&tmp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            drop(file);

            fs::rename(&tmp_path, &target_path)?;
            Ok(())
        })();

        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
        Ok(())
    }

    pub fn save_to_dir(&self, dir: &Path) -> Result<(), std::io::Error> {
        let _guard = preferences_file_io_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.save_to_dir_unlocked(dir)
    }

    pub fn migrate_openbot_typography(&mut self) {
        if !self.appearance.openbot_typography_migrated {
            if self.appearance.font_size == 13 {
                self.appearance.font_size = OPENBOT_DEFAULT_FONT_SIZE_PX;
            }
            self.appearance.openbot_typography_migrated = true;
        }
    }

    /// Strictly loads `preferences.json` from `dir`:
    /// - Returns `Ok(None)` **only** when the file does not exist (`ErrorKind::NotFound`).
    /// - Returns `Err(_)` (fail-closed) if an existing file cannot be read or contains invalid JSON,
    ///   so callers never silently overwrite existing preferences/passcode/allowlists with defaults.
    pub fn load_from_dir_strict(dir: &Path) -> Result<Option<Self>, String> {
        let path = dir.join("preferences.json");
        let content = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(format!(
                    "读取 preferences.json 失败，已拒绝覆写以保护现有配置：{err}"
                ));
            }
        };
        let mut prefs: Self = serde_json::from_str(&content).map_err(|err| {
            format!("解析 preferences.json 失败，已拒绝覆写以保护现有配置：{err}")
        })?;
        prefs.migrate_openbot_typography();
        Ok(Some(prefs))
    }

    /// Serialized, fail-closed read-modify-write helper for `preferences.json`.
    /// Holds the in-process I/O mutex across load + mutate + atomic save; skips disk write when
    /// `mutate` returns `(_, false)`.
    pub fn update_file_in_dir<F, T>(dir: &Path, mutate: F) -> Result<T, String>
    where
        F: FnOnce(&mut Self) -> Result<(T, bool), String>,
    {
        let _guard = preferences_file_io_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut prefs = match Self::load_from_dir_strict(dir)? {
            Some(existing) => existing,
            None => Self::default(),
        };
        let (value, dirty) = mutate(&mut prefs)?;
        if dirty {
            prefs
                .save_to_dir_unlocked(dir)
                .map_err(|e| format!("保存 preferences.json 失败：{e}"))?;
        }
        Ok(value)
    }

    pub fn load_from_dir(dir: &Path) -> Option<Self> {
        Self::load_from_dir_strict(dir).ok().flatten()
    }

    pub fn load(dir: &Path, local_storage: &Localstorage) -> Self {
        if let Some(prefs) = Self::load_from_dir(dir) {
            return prefs;
        }

        let raw = local_storage.application_settings_raw();
        if !raw.is_empty() {
            if let Ok(mut prefs) = serde_json::from_slice::<Self>(raw) {
                prefs.migrate_openbot_typography();
                return prefs;
            }
        }

        Self::default()
    }

    pub fn sync_to_localstorage(&self, local_storage: &mut Localstorage) -> Result<(), String> {
        let raw = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        local_storage.set_application_settings_raw(raw);
        local_storage.sync()
    }
}

#[cfg(test)]
mod browser_engine_preference_tests {
    use super::BrowserPreferences;

    #[test]
    fn preferred_engine_defaults_to_auto_and_deserializes_missing_field() {
        let def = BrowserPreferences::default();
        assert_eq!(def.preferred_engine, "auto");

        let legacy_json = r#"{"open_links_in_builtin_browser":true,"default_search_engine":"google"}"#;
        let parsed: BrowserPreferences = serde_json::from_str(legacy_json).expect("legacy json");
        assert_eq!(parsed.preferred_engine, "auto");
        assert_eq!(parsed.resolved_engine_id(), "cef");
        assert!(!parsed.prefers_native_wkwebview());
    }

    #[test]
    fn preferred_engine_respects_explicit_cef_and_wkwebview_overrides() {
        let mut prefs = BrowserPreferences::default();
        prefs.preferred_engine = "cef".to_string();
        assert_eq!(prefs.resolved_engine_id(), "cef");
        assert!(!prefs.prefers_native_wkwebview());

        prefs.preferred_engine = "chromium".to_string();
        assert_eq!(prefs.resolved_engine_id(), "cef");
        assert!(!prefs.prefers_native_wkwebview());

        for explicit_wk in ["wkwebview", "webkit", "safari"] {
            prefs.preferred_engine = explicit_wk.to_string();
            if cfg!(target_os = "macos") {
                assert_eq!(prefs.resolved_engine_id(), "wkwebview");
                assert!(prefs.prefers_native_wkwebview());
            } else {
                assert_eq!(prefs.resolved_engine_id(), "cef");
                assert!(!prefs.prefers_native_wkwebview());
            }
        }
    }
}

#[cfg(test)]
mod execution_mode_and_oauth_boundary_tests {
    use super::{AppPreferences, BotExecutionMode, CloudHostingCredentialMode};

    #[test]
    fn defaults_and_legacy_json_preserve_local_first_and_oauth_off() {
        let def = AppPreferences::default();
        assert_eq!(def.bot_execution_mode(777_000), BotExecutionMode::LocalFirst);
        assert!(def.bot_execution_modes.is_empty());
        assert!(!def.allow_cloud_oauth_sync);
        assert_eq!(
            def.cloud_hosting_credential_mode,
            CloudHostingCredentialMode::PlatformGateway
        );
        assert_eq!(
            def.effective_cloud_hosting_credential_mode(),
            CloudHostingCredentialMode::PlatformGateway
        );

        // Strip new fields from serialized JSON to simulate pre-upgrade preferences.json.
        let mut val = serde_json::to_value(&def).expect("serialize default prefs");
        let obj = val.as_object_mut().expect("prefs json object");
        obj.remove("bot_execution_modes");
        obj.remove("allow_cloud_oauth_sync");
        obj.remove("cloud_hosting_credential_mode");
        let restored: AppPreferences =
            serde_json::from_value(val).expect("deserialize legacy prefs");
        assert_eq!(
            restored.bot_execution_mode(777_000),
            BotExecutionMode::LocalFirst
        );
        assert!(!restored.allow_cloud_oauth_sync);
        assert_eq!(
            restored.cloud_hosting_credential_mode,
            CloudHostingCredentialMode::PlatformGateway
        );
    }

    #[test]
    fn per_bot_execution_mode_and_cloud_credential_round_trip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        AppPreferences::update_file_in_dir(tmp.path(), |prefs| {
            assert!(prefs.set_bot_execution_mode(777_000, BotExecutionMode::CloudOnly));
            assert!(!prefs.set_bot_execution_mode(777_000, BotExecutionMode::CloudOnly));
            prefs.allow_cloud_oauth_sync = false;
            prefs.cloud_hosting_credential_mode = CloudHostingCredentialMode::ExplicitOAuthOptIn;
            assert_eq!(
                prefs.effective_cloud_hosting_credential_mode(),
                CloudHostingCredentialMode::PlatformGateway
            );
            prefs.allow_cloud_oauth_sync = true;
            assert_eq!(
                prefs.effective_cloud_hosting_credential_mode(),
                CloudHostingCredentialMode::ExplicitOAuthOptIn
            );
            prefs.cloud_hosting_credential_mode = CloudHostingCredentialMode::CustomApiKey;
            Ok(((), true))
        })
        .expect("persist prefs");

        let loaded = AppPreferences::load_from_dir_strict(tmp.path())
            .expect("load strict")
            .expect("prefs present");
        assert_eq!(
            loaded.bot_execution_mode(777_000),
            BotExecutionMode::CloudOnly
        );
        assert_eq!(
            loaded.bot_execution_mode(999_123),
            BotExecutionMode::LocalFirst
        );
        assert!(loaded.allow_cloud_oauth_sync);
        assert_eq!(
            loaded.cloud_hosting_credential_mode,
            CloudHostingCredentialMode::CustomApiKey
        );

        let mut reverted = loaded;
        assert!(reverted.set_bot_execution_mode(777_000, BotExecutionMode::LocalFirst));
        assert_eq!(
            reverted.bot_execution_mode(777_000),
            BotExecutionMode::LocalFirst
        );
        assert!(!reverted.bot_execution_modes.contains_key(&777_000));
    }

    #[test]
    fn point_and_chat_preferences_default_and_deserialize_from_legacy_json() {
        let def = AppPreferences::default();
        let expected_hotkey =
            fabushi_ui_specs::point_and_chat::HotkeySpec::default_for_platform(std::env::consts::OS)
                .to_config_string();
        assert!(def.point_and_chat_enabled);
        assert_eq!(def.point_and_chat_hotkey, expected_hotkey);
        assert!(def.point_and_chat_include_context_image);
        assert!(def.point_and_chat_enable_local_ocr);
        assert_eq!(def.point_and_chat_capture_padding_px, 12);
        assert_eq!(def.point_and_chat_max_long_edge_px, 1568);
        assert!(!def.point_and_chat_pin_popover_by_default);
        assert_eq!(def.point_and_chat_last_bot_user_id, None);

        let mut val = serde_json::to_value(&def).expect("serialize default prefs");
        let obj = val.as_object_mut().expect("prefs json object");
        obj.remove("point_and_chat_enabled");
        obj.remove("point_and_chat_hotkey");
        obj.remove("point_and_chat_include_context_image");
        obj.remove("point_and_chat_enable_local_ocr");
        obj.remove("point_and_chat_capture_padding_px");
        obj.remove("point_and_chat_max_long_edge_px");
        obj.remove("point_and_chat_pin_popover_by_default");
        obj.remove("point_and_chat_last_bot_user_id");
        let restored: AppPreferences =
            serde_json::from_value(val).expect("deserialize legacy prefs without point_and_chat");
        assert!(restored.point_and_chat_enabled);
        assert_eq!(restored.point_and_chat_hotkey, expected_hotkey);
        assert!(restored.point_and_chat_include_context_image);
        assert!(restored.point_and_chat_enable_local_ocr);
        assert_eq!(restored.point_and_chat_capture_padding_px, 12);
        assert_eq!(restored.point_and_chat_max_long_edge_px, 1568);
        assert!(!restored.point_and_chat_pin_popover_by_default);
        assert_eq!(restored.point_and_chat_last_bot_user_id, None);
    }

    #[test]
    fn keep_awake_when_locked_defaults_true_migrates_legacy_json_and_round_trips_false() {
        let def = AppPreferences::default();
        assert!(def.keep_awake_when_locked);

        // Existing users upgrading without `keep_awake_when_locked` in preferences.json must get `true`.
        let mut val = serde_json::to_value(&def).expect("serialize default prefs");
        let obj = val.as_object_mut().expect("prefs json object");
        obj.remove("keep_awake_when_locked");
        let restored: AppPreferences =
            serde_json::from_value(val).expect("deserialize legacy prefs without keep_awake");
        assert!(restored.keep_awake_when_locked);

        // Explicit `false` must round-trip cleanly via JSON and atomic file persistence.
        let tmp = tempfile::tempdir().expect("tempdir");
        AppPreferences::update_file_in_dir(tmp.path(), |prefs| {
            assert!(prefs.keep_awake_when_locked);
            prefs.keep_awake_when_locked = false;
            Ok(((), true))
        })
        .expect("persist keep_awake_when_locked = false");

        let loaded = AppPreferences::load_from_dir_strict(tmp.path())
            .expect("load strict")
            .expect("prefs present");
        assert!(!loaded.keep_awake_when_locked);

        let json = serde_json::to_string(&loaded).expect("serialize false pref");
        let reparsed: AppPreferences = serde_json::from_str(&json).expect("reparse false pref");
        assert!(!reparsed.keep_awake_when_locked);
    }
}


