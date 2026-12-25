//! Pure-Rust state, formatting, redaction, and validation helpers for the
//! **Fabushi Fingerprint Browser Studio & Multi-Profile UX** (`v2.57.0`).
//!
//! Security & UX invariants:
//! - Proxy passwords are NEVER stored in `FingerprintProfileUiItem`, NEVER formatted into
//!   `proxy_summary` (which strictly delegates to `ProxyProfileSpec::display_redacted()`),
//!   redacted in `Debug`, and zeroized via `zeroize::Zeroize` upon save, profile switch, or drop.
//! - Zero legacy brand strings; bilingual `zh-CN` / `en-US` labels throughout.

use std::fmt;

use bot_browser::{FingerprintProfileManager, FingerprintProfileRecord};
use browser_policy::{
    list_template_summaries, validate_account_proxy_spec, AuditGrade, AuditSeverity, ExitGeoHint,
    FingerprintAuditReport, FingerprintTemplateSummary, NoiseMode, OsFamily, ProxyProfileSpec,
    ProxyProtocol, WebRtcPolicyMode,
};
use zeroize::Zeroize;

/// Curated hue swatches for distinct multi-account profile identity pills.
pub const FINGERPRINT_HUE_SWATCHES: &[u16] = &[210, 158, 28, 276, 342, 188, 44, 128];

/// Curated quick-create templates surfaced in Settings > Browser and empty-state onboarding.
pub const QUICK_TEMPLATE_PRESETS: &[(&str, &str, &str)] = &[
    ("macos_15_m3_pro", "macOS M3", "macOS M3"),
    ("win11_desktop_rtx4060", "Win11 RTX", "Win11 RTX"),
    ("linux_ubuntu_mesa_uhd", "Linux", "Linux"),
    ("android_pixel9_mobile", "Mobile", "Mobile"),
];

/// Semantic green / amber / red status hex tokens aligned with Fabushi Desktop chrome.
pub const FP_STATUS_GREEN_RGB: u32 = 0x10B981;
pub const FP_STATUS_AMBER_RGB: u32 = 0xF59E0B;
pub const FP_STATUS_RED_RGB: u32 = 0xEF4444;
pub const FP_STATUS_MUTED_RGB: u32 = 0x94A3B8;

/// Live health state of a profile's proxy tunnel or direct connection.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProxyHealthUi {
    #[default]
    Direct,
    Checking,
    Connected {
        latency_ms: u64,
        exit_ip: Option<String>,
        country: Option<String>,
    },
    Error(String),
}

impl ProxyHealthUi {
    /// Returns the semantic status dot color (`0x10B981` green / `0xF59E0B` amber / `0xEF4444` red).
    pub fn status_dot_rgb(&self) -> u32 {
        match self {
            Self::Direct => FP_STATUS_MUTED_RGB,
            Self::Checking => FP_STATUS_AMBER_RGB,
            Self::Connected { .. } => FP_STATUS_GREEN_RGB,
            Self::Error(_) => FP_STATUS_RED_RGB,
        }
    }

    pub fn short_label(&self, is_zh: bool) -> String {
        match self {
            Self::Direct => if is_zh { "直连" } else { "Direct" }.to_string(),
            Self::Checking => if is_zh { "检测中…" } else { "Checking…" }.to_string(),
            Self::Connected {
                latency_ms,
                country,
                ..
            } => match country.as_deref().filter(|c| !c.trim().is_empty()) {
                Some(cc) => format!("{cc} · {latency_ms}ms"),
                None => format!("{latency_ms}ms"),
            },
            Self::Error(_) => if is_zh { "代理异常" } else { "Proxy Error" }.to_string(),
        }
    }
}

/// Top-level segmented sub-tab inside the Browser Inspector `Profiles / Session` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionInspectorSubTab {
    #[default]
    FingerprintStudio,
    CookiesAndVault,
}

/// Four crisp sections inside the Fabushi Fingerprint Studio drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FingerprintStudioSection {
    #[default]
    Presets,
    Proxy,
    Surface,
    Audit,
}

/// UI projection of a persistent `FingerprintProfileRecord` with strictly redacted proxy fields.
#[derive(Debug, Clone, PartialEq)]
pub struct FingerprintProfileUiItem {
    pub id: String,
    pub name: String,
    pub color_hue: u16,
    pub template_id: String,
    pub os_family: OsFamily,
    pub os_badge: String,
    pub seed_hex: String,
    pub seed_short: String,
    pub chromium_major: u32,
    pub proxy_protocol: ProxyProtocol,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_has_credentials: bool,
    pub proxy_remote_dns: bool,
    pub proxy_fail_closed: bool,
    /// Strictly formatted via `ProxyProfileSpec::display_redacted()` — NEVER contains passwords.
    pub proxy_summary: String,
    pub proxy_country: Option<String>,
    pub proxy_health: ProxyHealthUi,
    pub webrtc_mode: WebRtcPolicyMode,
    pub canvas_mode: NoiseMode,
    pub webgl_mode: NoiseMode,
    pub audio_mode: NoiseMode,
    pub client_rects_mode: NoiseMode,
    pub font_mode: NoiseMode,
    pub timezone: String,
    pub locale: String,
    pub auto_from_proxy: bool,
    pub screen_summary: String,
    pub hardware_summary: String,
    pub webgl_renderer_summary: String,
    pub font_pack: String,
    pub audit_score: Option<u8>,
    pub audit_grade: Option<AuditGrade>,
    pub e2ee_synced: bool,
    pub bot_accessible: bool,
    pub bound_bot_ids: Vec<String>,
    pub bound_space_ids: Vec<String>,
    pub cookie_count: usize,
    pub notes: String,
    pub last_exit_geo: Option<ExitGeoHint>,
}

impl FingerprintProfileUiItem {
    /// Projects a persistent `FingerprintProfileRecord` (and optional fresh audit) into a
    /// secret-free UI model.
    pub fn from_record(
        rec: &FingerprintProfileRecord,
        audit: Option<&FingerprintAuditReport>,
        cookie_count: usize,
    ) -> Self {
        let spec = &rec.spec;
        let proxy_summary = spec.proxy.display_redacted();
        let proxy_country = rec
            .last_exit_geo
            .as_ref()
            .and_then(|g| g.country_code.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());

        let proxy_health = if !spec.proxy.is_proxied() {
            ProxyHealthUi::Direct
        } else if let Some(latency_ms) = rec.last_proxy_latency_ms {
            ProxyHealthUi::Connected {
                latency_ms,
                exit_ip: rec.last_exit_geo.as_ref().and_then(|g| g.exit_ip.clone()),
                country: proxy_country.clone(),
            }
        } else {
            ProxyHealthUi::Direct
        };

        let audit_score = audit.map(|a| a.score).or(rec.last_audit_score);
        let audit_grade = audit.map(|a| a.grade).or(rec.last_audit_grade);

        let screen_summary = format!(
            "{}×{} @{}x",
            spec.screen.width,
            spec.screen.height,
            format_scale_factor(spec.screen.device_scale_factor)
        );
        let hardware_summary = format!(
            "{}c · {}GB",
            spec.hardware.hardware_concurrency,
            format_memory_gb(spec.hardware.device_memory_gb)
        );
        let webgl_renderer_summary = if !spec.webgl.unmasked_renderer.trim().is_empty() {
            spec.webgl.unmasked_renderer.clone()
        } else {
            spec.webgl.renderer.clone()
        };

        Self {
            id: spec.profile_id.clone(),
            name: spec.name.clone(),
            color_hue: rec.color_hue % 360,
            template_id: spec.template_id.clone(),
            os_family: spec.os_family,
            os_badge: os_badge_for_template(&spec.template_id, spec.os_family),
            seed_short: short_seed_preview(&spec.noise_seed_hex),
            seed_hex: spec.noise_seed_hex.clone(),
            chromium_major: spec.chromium_major,
            proxy_protocol: spec.proxy.protocol,
            proxy_host: spec.proxy.host.clone(),
            proxy_port: spec.proxy.port,
            proxy_has_credentials: spec.proxy.has_credentials,
            proxy_remote_dns: spec.proxy.remote_dns,
            proxy_fail_closed: spec.proxy.fail_closed,
            proxy_summary,
            proxy_country,
            proxy_health,
            webrtc_mode: spec.webrtc_mode,
            canvas_mode: spec.canvas_mode,
            webgl_mode: spec.webgl.noise_mode,
            audio_mode: spec.audio_mode,
            client_rects_mode: spec.client_rects_mode,
            font_mode: spec.fonts.measure_noise,
            timezone: spec.locale_geo.timezone.clone(),
            locale: spec.locale_geo.locale.clone(),
            auto_from_proxy: spec.locale_geo.auto_from_proxy,
            screen_summary,
            hardware_summary,
            webgl_renderer_summary,
            font_pack: spec.fonts.os_standard_pack.clone(),
            audit_score,
            audit_grade,
            e2ee_synced: rec.e2ee_synced,
            bot_accessible: spec.bot_accessible,
            bound_bot_ids: rec.bound_bot_ids.clone(),
            bound_space_ids: rec.bound_space_ids.clone(),
            cookie_count,
            notes: rec.notes.clone(),
            last_exit_geo: rec.last_exit_geo.clone(),
        }
    }

    pub fn is_proxied(&self) -> bool {
        self.proxy_protocol != ProxyProtocol::Direct
    }

    /// Concise location/proxy tag such as `"US"`, `"SOCKS5"`, or `"直连"` / `"Direct"`.
    pub fn compact_location_badge(&self, is_zh: bool) -> String {
        if let Some(ref cc) = self.proxy_country {
            return cc.clone();
        }
        if self.is_proxied() {
            return proxy_protocol_short(self.proxy_protocol).to_string();
        }
        if is_zh { "直连" } else { "Direct" }.to_string()
    }

    /// Toolbar & popover summary combining OS badge and exit country / Direct state.
    pub fn pill_os_geo_summary(&self, is_zh: bool) -> String {
        format!("{} · {}", self.os_badge, self.compact_location_badge(is_zh))
    }

    /// Live status dot color for toolbar pill & switcher rows.
    pub fn effective_proxy_dot_rgb(&self) -> u32 {
        if !self.is_proxied() {
            return FP_STATUS_GREEN_RGB;
        }
        match &self.proxy_health {
            ProxyHealthUi::Connected { .. } => FP_STATUS_GREEN_RGB,
            ProxyHealthUi::Checking => FP_STATUS_AMBER_RGB,
            ProxyHealthUi::Error(_) => FP_STATUS_RED_RGB,
            ProxyHealthUi::Direct => FP_STATUS_AMBER_RGB,
        }
    }
}

/// Complete interactive state for Fabushi Fingerprint Browser Studio & Switcher Popover.
///
/// Implements `Drop` to zeroize transient proxy secret drafts and redacts them in `Debug`.
pub struct FingerprintStudioState {
    pub switcher_popover_open: bool,
    pub session_subtab: SessionInspectorSubTab,
    pub studio_section: FingerprintStudioSection,
    pub profiles: Vec<FingerprintProfileUiItem>,
    pub templates: Vec<FingerprintTemplateSummary>,
    pub selected_profile_id: Option<String>,
    pub active_profile_id: String,
    pub name_draft: String,
    pub seed_draft: String,
    pub proxy_protocol: ProxyProtocol,
    pub proxy_host_draft: String,
    pub proxy_port_draft: String,
    pub proxy_user_draft: String,
    pub proxy_pass_draft: String,
    pub proxy_remote_dns: bool,
    pub proxy_fail_closed: bool,
    pub timezone_draft: String,
    pub locale_draft: String,
    pub auto_align_geo: bool,
    pub notes_draft: String,
    pub bot_accessible: bool,
    pub color_hue_draft: u16,
    pub proxy_test_status: ProxyHealthUi,
    pub proxy_testing: bool,
    pub last_audit: Option<FingerprintAuditReport>,
    pub status_banner: Option<(bool, String)>,
    pub confirm_delete_id: Option<String>,
}

impl Drop for FingerprintStudioState {
    fn drop(&mut self) {
        self.proxy_user_draft.zeroize();
        self.proxy_pass_draft.zeroize();
    }
}

impl fmt::Debug for FingerprintStudioState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FingerprintStudioState")
            .field("switcher_popover_open", &self.switcher_popover_open)
            .field("session_subtab", &self.session_subtab)
            .field("studio_section", &self.studio_section)
            .field("profiles_count", &self.profiles.len())
            .field("selected_profile_id", &self.selected_profile_id)
            .field("active_profile_id", &self.active_profile_id)
            .field("proxy_protocol", &self.proxy_protocol)
            .field("proxy_host_draft", &self.proxy_host_draft)
            .field("proxy_port_draft", &self.proxy_port_draft)
            .field(
                "proxy_user_draft",
                &if self.proxy_user_draft.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field(
                "proxy_pass_draft",
                &if self.proxy_pass_draft.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("proxy_test_status", &self.proxy_test_status)
            .field("proxy_testing", &self.proxy_testing)
            .finish()
    }
}

impl Default for FingerprintStudioState {
    fn default() -> Self {
        Self::new()
    }
}

impl FingerprintStudioState {
    pub fn new() -> Self {
        Self {
            switcher_popover_open: false,
            session_subtab: SessionInspectorSubTab::FingerprintStudio,
            studio_section: FingerprintStudioSection::Presets,
            profiles: Vec::new(),
            templates: list_template_summaries(),
            selected_profile_id: None,
            active_profile_id: "default".to_string(),
            name_draft: String::new(),
            seed_draft: String::new(),
            proxy_protocol: ProxyProtocol::Direct,
            proxy_host_draft: String::new(),
            proxy_port_draft: String::new(),
            proxy_user_draft: String::new(),
            proxy_pass_draft: String::new(),
            proxy_remote_dns: true,
            proxy_fail_closed: true,
            timezone_draft: "America/Los_Angeles".to_string(),
            locale_draft: "en-US".to_string(),
            auto_align_geo: true,
            notes_draft: String::new(),
            bot_accessible: true,
            color_hue_draft: FINGERPRINT_HUE_SWATCHES[0],
            proxy_test_status: ProxyHealthUi::Direct,
            proxy_testing: false,
            last_audit: None,
            status_banner: None,
            confirm_delete_id: None,
        }
    }

    /// Loads live profiles directly from `FingerprintProfileManager`, preserving selection and
    /// keeping transient proxy errors/health states coherent.
    pub fn sync_from_manager(
        &mut self,
        manager: &FingerprintProfileManager,
        active_profile_id: &str,
    ) -> Result<(), String> {
        let records = manager.list_profiles().map_err(|e| e.to_string())?;
        self.sync_from_records(records, active_profile_id);
        Ok(())
    }

    /// Projects `FingerprintProfileRecord` entries into `self.profiles` and reconciles drafts.
    pub fn sync_from_records(
        &mut self,
        records: Vec<FingerprintProfileRecord>,
        active_profile_id: &str,
    ) {
        let prev_health: std::collections::HashMap<String, ProxyHealthUi> = self
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.proxy_health.clone()))
            .collect();

        let prev_selected = self.selected_profile_id.clone();
        self.active_profile_id = if active_profile_id.trim().is_empty() {
            "default".to_string()
        } else {
            active_profile_id.trim().to_string()
        };

        self.profiles = records
            .iter()
            .map(|rec| {
                let mut item = FingerprintProfileUiItem::from_record(rec, None, 0);
                if item.is_proxied() {
                    if let Some(prev) = prev_health.get(&item.id) {
                        if matches!(prev, ProxyHealthUi::Checking | ProxyHealthUi::Error(_))
                            && !matches!(item.proxy_health, ProxyHealthUi::Connected { .. })
                        {
                            item.proxy_health = prev.clone();
                        }
                    }
                }
                item
            })
            .collect();

        let next_selected = prev_selected
            .filter(|id| self.profiles.iter().any(|p| &p.id == id))
            .or_else(|| {
                if self.active_profile_id != "default"
                    && self.profiles.iter().any(|p| p.id == self.active_profile_id)
                {
                    Some(self.active_profile_id.clone())
                } else {
                    self.profiles.first().map(|p| p.id.clone())
                }
            });

        self.selected_profile_id = next_selected.clone();
        if let Some(sel_id) = next_selected {
            if let Some(item) = self.profiles.iter().find(|p| p.id == sel_id).cloned() {
                self.load_drafts_from_item(&item);
            }
        } else {
            self.reset_drafts_to_defaults();
        }
    }

    /// Selects a profile in the Studio inspector and loads its non-secret fields into drafts.
    pub fn select_profile(&mut self, profile_id: &str) -> bool {
        let trimmed = profile_id.trim();
        let Some(item) = self.profiles.iter().find(|p| p.id == trimmed).cloned() else {
            return false;
        };
        self.selected_profile_id = Some(item.id.clone());
        self.confirm_delete_id = None;
        self.load_drafts_from_item(&item);
        true
    }

    /// Populates form drafts from `item` and ALWAYS clears + zeroizes sensitive password drafts.
    pub fn load_drafts_from_item(&mut self, item: &FingerprintProfileUiItem) {
        self.clear_sensitive_drafts();
        self.name_draft = item.name.clone();
        self.seed_draft = item.seed_hex.clone();
        self.proxy_protocol = item.proxy_protocol;
        self.proxy_host_draft = item.proxy_host.clone();
        self.proxy_port_draft = if item.proxy_port > 0 {
            item.proxy_port.to_string()
        } else {
            String::new()
        };
        self.proxy_remote_dns = item.proxy_remote_dns;
        self.proxy_fail_closed = item.proxy_fail_closed;
        self.timezone_draft = item.timezone.clone();
        self.locale_draft = item.locale.clone();
        self.auto_align_geo = item.auto_from_proxy;
        self.notes_draft = item.notes.clone();
        self.bot_accessible = item.bot_accessible;
        self.color_hue_draft = item.color_hue % 360;
        self.proxy_test_status = item.proxy_health.clone();
    }

    /// Zeroizes and clears in-memory proxy credentials drafts immediately.
    pub fn clear_sensitive_drafts(&mut self) {
        self.proxy_user_draft.zeroize();
        self.proxy_user_draft.clear();
        self.proxy_pass_draft.zeroize();
        self.proxy_pass_draft.clear();
    }

    /// Resets all Studio editor drafts when no profile is selected.
    pub fn reset_drafts_to_defaults(&mut self) {
        self.clear_sensitive_drafts();
        self.name_draft.clear();
        self.seed_draft.clear();
        self.proxy_protocol = ProxyProtocol::Direct;
        self.proxy_host_draft.clear();
        self.proxy_port_draft.clear();
        self.proxy_remote_dns = true;
        self.proxy_fail_closed = true;
        self.timezone_draft = "America/Los_Angeles".to_string();
        self.locale_draft = "en-US".to_string();
        self.auto_align_geo = true;
        self.notes_draft.clear();
        self.bot_accessible = true;
        self.color_hue_draft = FINGERPRINT_HUE_SWATCHES[0];
        self.proxy_test_status = ProxyHealthUi::Direct;
        self.last_audit = None;
        self.confirm_delete_id = None;
    }

    /// Pre-fills new-profile / identity draft fields from a curated Layer 0 template summary.
    pub fn apply_template_draft(&mut self, template_id: &str) -> bool {
        let Some(tpl) = self.templates.iter().find(|t| t.id == template_id).cloned() else {
            return false;
        };
        if self.name_draft.trim().is_empty() {
            self.name_draft = tpl.display_name.clone();
        }
        let hue_idx = self.profiles.len() % FINGERPRINT_HUE_SWATCHES.len();
        self.color_hue_draft = FINGERPRINT_HUE_SWATCHES[hue_idx];
        true
    }

    pub fn active_profile(&self) -> Option<&FingerprintProfileUiItem> {
        if self.active_profile_id == "default" {
            return None;
        }
        self.profiles
            .iter()
            .find(|p| p.id == self.active_profile_id)
    }

    pub fn selected_profile(&self) -> Option<&FingerprintProfileUiItem> {
        let sel = self.selected_profile_id.as_deref()?;
        self.profiles.iter().find(|p| p.id == sel)
    }

    pub fn selected_profile_mut(&mut self) -> Option<&mut FingerprintProfileUiItem> {
        let sel = self.selected_profile_id.as_deref()?.to_string();
        self.profiles.iter_mut().find(|p| p.id == sel)
    }

    /// Updates proxy health for `profile_id` both in the list and active Studio indicator.
    pub fn set_profile_proxy_health(&mut self, profile_id: &str, health: ProxyHealthUi) {
        if let Some(item) = self.profiles.iter_mut().find(|p| p.id == profile_id) {
            if let ProxyHealthUi::Connected { country, .. } = &health {
                if let Some(cc) = country {
                    item.proxy_country = Some(cc.to_ascii_uppercase());
                }
            }
            item.proxy_health = health.clone();
        }
        if self.selected_profile_id.as_deref() == Some(profile_id) {
            self.proxy_test_status = health;
        }
    }

    /// Updates cached audit score/grade for `profile_id` and stores full report when selected.
    pub fn set_profile_audit(&mut self, profile_id: &str, report: FingerprintAuditReport) {
        if let Some(item) = self.profiles.iter_mut().find(|p| p.id == profile_id) {
            item.audit_score = Some(report.score);
            item.audit_grade = Some(report.grade);
        }
        if self.selected_profile_id.as_deref() == Some(profile_id) {
            self.last_audit = Some(report);
        }
    }
}

/// Maps `0..=100` fingerprint consistency score to semantic green / amber / red hex RGB.
pub fn score_badge_rgb(score: u8) -> u32 {
    if score >= 90 {
        FP_STATUS_GREEN_RGB
    } else if score >= 70 {
        FP_STATUS_AMBER_RGB
    } else {
        FP_STATUS_RED_RGB
    }
}

/// Maps `AuditGrade` to semantic green / amber / red hex RGB.
pub fn grade_badge_rgb(grade: AuditGrade) -> u32 {
    match grade {
        AuditGrade::Excellent => FP_STATUS_GREEN_RGB,
        AuditGrade::Good => FP_STATUS_GREEN_RGB,
        AuditGrade::Warning => FP_STATUS_AMBER_RGB,
        AuditGrade::Critical => FP_STATUS_RED_RGB,
    }
}

pub fn grade_label(grade: AuditGrade, is_zh: bool) -> &'static str {
    match (grade, is_zh) {
        (AuditGrade::Excellent, true) => "极佳",
        (AuditGrade::Excellent, false) => "Excellent",
        (AuditGrade::Good, true) => "良好",
        (AuditGrade::Good, false) => "Good",
        (AuditGrade::Warning, true) => "存在风险",
        (AuditGrade::Warning, false) => "Warning",
        (AuditGrade::Critical, true) => "高危异常",
        (AuditGrade::Critical, false) => "Critical",
    }
}

pub fn severity_rgb(severity: AuditSeverity) -> u32 {
    match severity {
        AuditSeverity::Info => 0x3B82F6,
        AuditSeverity::Warning => FP_STATUS_AMBER_RGB,
        AuditSeverity::Error | AuditSeverity::Critical => FP_STATUS_RED_RGB,
    }
}

pub fn severity_label(severity: AuditSeverity, is_zh: bool) -> &'static str {
    match (severity, is_zh) {
        (AuditSeverity::Info, true) => "提示",
        (AuditSeverity::Info, false) => "Info",
        (AuditSeverity::Warning, true) => "警告",
        (AuditSeverity::Warning, false) => "Warn",
        (AuditSeverity::Error, true) => "错误",
        (AuditSeverity::Error, false) => "Error",
        (AuditSeverity::Critical, true) => "严重",
        (AuditSeverity::Critical, false) => "Critical",
    }
}

/// Concise hardware/OS badge for toolbar pill, switcher rows, and settings cards.
pub fn os_badge_for_template(template_id: &str, os_family: OsFamily) -> String {
    match template_id.trim() {
        "macos_15_m3_pro" => "macOS M3".to_string(),
        "macos_15_m4_max" => "macOS M4".to_string(),
        "macos_14_m2" => "macOS M2".to_string(),
        "macos_14_intel_pro" => "macOS Intel".to_string(),
        "win11_desktop_rtx4060" => "Win11 RTX".to_string(),
        "win11_laptop_iris_xe" => "Win11 Iris".to_string(),
        "win11_workstation_rx7800xt" => "Win11 RX".to_string(),
        "win10_desktop_gtx1660s" => "Win10 GTX".to_string(),
        "win11_surface_tablet" => "Win11 Surface".to_string(),
        "linux_ubuntu_mesa_uhd" => "Linux Mesa".to_string(),
        "linux_ubuntu_rtx3070" => "Linux RTX".to_string(),
        "android_pixel9_mobile" => "Pixel 9".to_string(),
        "ios_18_iphone16_pro" => "iPhone 16".to_string(),
        _ => match os_family {
            OsFamily::MacOs => "macOS".to_string(),
            OsFamily::Windows => "Windows".to_string(),
            OsFamily::Linux => "Linux".to_string(),
            OsFamily::Android => "Android".to_string(),
            OsFamily::Ios => "iOS".to_string(),
        },
    }
}

/// Formats a 256-bit hex seed into a crisp short preview (`a1b2c3d4…e5f6`).
pub fn short_seed_preview(seed_hex: &str) -> String {
    let s = seed_hex.trim();
    if s.len() <= 14 {
        return s.to_string();
    }
    format!("{}…{}", &s[..8], &s[s.len() - 4..])
}

pub fn noise_mode_label(mode: NoiseMode, is_zh: bool) -> &'static str {
    match (mode, is_zh) {
        (NoiseMode::ConsistentNoise, true) => "稳定噪声",
        (NoiseMode::ConsistentNoise, false) => "Consistent",
        (NoiseMode::Off, true) => "关闭",
        (NoiseMode::Off, false) => "Off",
    }
}

pub fn webrtc_mode_label(mode: WebRtcPolicyMode, is_zh: bool) -> &'static str {
    match (mode, is_zh) {
        (WebRtcPolicyMode::DisableNonProxiedUdp, true) => "禁非代理 UDP",
        (WebRtcPolicyMode::DisableNonProxiedUdp, false) => "No Non-Proxied UDP",
        (WebRtcPolicyMode::ReplacePublicIp, true) => "替换公网 IP",
        (WebRtcPolicyMode::ReplacePublicIp, false) => "Replace IP",
        (WebRtcPolicyMode::Disabled, true) => "完全禁用",
        (WebRtcPolicyMode::Disabled, false) => "Disabled",
    }
}

pub fn proxy_protocol_label(proto: ProxyProtocol, is_zh: bool) -> &'static str {
    match (proto, is_zh) {
        (ProxyProtocol::Direct, true) => "直连",
        (ProxyProtocol::Direct, false) => "Direct",
        (ProxyProtocol::Http, _) => "HTTP",
        (ProxyProtocol::Https, _) => "HTTPS",
        (ProxyProtocol::Socks5, _) => "SOCKS5",
        (ProxyProtocol::LoopbackTunnel, true) => "本地隧道",
        (ProxyProtocol::LoopbackTunnel, false) => "Tunnel",
    }
}

pub fn proxy_protocol_short(proto: ProxyProtocol) -> &'static str {
    match proto {
        ProxyProtocol::Direct => "Direct",
        ProxyProtocol::Http => "HTTP",
        ProxyProtocol::Https => "HTTPS",
        ProxyProtocol::Socks5 => "SOCKS5",
        ProxyProtocol::LoopbackTunnel => "Tunnel",
    }
}

/// Strictly masks a proxy password string into bullet glyphs (`••••••`).
/// NEVER returns any character from `raw`.
pub fn mask_secret_bullets(raw: &str, has_stored: bool) -> String {
    let count = raw.chars().count();
    if count > 0 {
        "•".repeat(count.min(18))
    } else if has_stored {
        "••••••".to_string()
    } else {
        String::new()
    }
}

/// Builds and validates a `ProxyProfileSpec` from Studio form drafts using Layer 0 SSRF & policy
/// validation (`validate_account_proxy_spec`).
pub fn build_proxy_spec_from_drafts(
    profile_id: &str,
    protocol: ProxyProtocol,
    host_raw: &str,
    port_raw: &str,
    has_new_creds: bool,
    had_stored_creds: bool,
    remote_dns: bool,
    fail_closed: bool,
    is_zh: bool,
) -> Result<ProxyProfileSpec, String> {
    if protocol == ProxyProtocol::Direct {
        return Ok(ProxyProfileSpec::direct());
    }
    let host = host_raw.trim().to_string();
    if host.is_empty() {
        return Err(if is_zh {
            "请输入代理服务器主机名或公网 IP。".to_string()
        } else {
            "Enter a proxy host or public IP address.".to_string()
        });
    }
    let port: u16 = port_raw.trim().parse().map_err(|_| {
        if is_zh {
            "代理端口必须为 1–65535 之间的整数。".to_string()
        } else {
            "Proxy port must be an integer between 1 and 65535.".to_string()
        }
    })?;
    if port == 0 {
        return Err(if is_zh {
            "代理端口不能为 0。".to_string()
        } else {
            "Proxy port cannot be 0.".to_string()
        });
    }

    let has_credentials = has_new_creds || had_stored_creds;
    let credential_ref = if has_credentials {
        Some(bot_browser::proxy_credential_ref_for_profile(profile_id))
    } else {
        None
    };

    let spec = ProxyProfileSpec {
        protocol,
        host,
        port,
        credential_ref,
        has_credentials,
        bypass_list: Vec::new(),
        remote_dns: true.max(remote_dns),
        fail_closed: true.max(fail_closed),
    };

    validate_account_proxy_spec(&spec).map_err(|err| {
        if is_zh {
            format!("代理安全策略拦截 ({})：{err}", err.code())
        } else {
            format!("Proxy policy blocked ({}): {err}", err.code())
        }
    })?;

    Ok(spec)
}

fn format_scale_factor(dpr: f64) -> String {
    if (dpr.fract()).abs() < 0.01 {
        format!("{:.0}", dpr)
    } else {
        format!("{:.2}", dpr)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

fn format_memory_gb(gb: f32) -> String {
    if (gb.fract()).abs() < 0.01 {
        format!("{:.0}", gb)
    } else {
        format!("{:.1}", gb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_browser::CreateFingerprintProfileInput;

    #[test]
    fn test_score_and_grade_color_mapping() {
        assert_eq!(score_badge_rgb(100), FP_STATUS_GREEN_RGB);
        assert_eq!(score_badge_rgb(90), FP_STATUS_GREEN_RGB);
        assert_eq!(score_badge_rgb(89), FP_STATUS_AMBER_RGB);
        assert_eq!(score_badge_rgb(70), FP_STATUS_AMBER_RGB);
        assert_eq!(score_badge_rgb(69), FP_STATUS_RED_RGB);
        assert_eq!(score_badge_rgb(0), FP_STATUS_RED_RGB);

        assert_eq!(grade_badge_rgb(AuditGrade::Excellent), FP_STATUS_GREEN_RGB);
        assert_eq!(grade_badge_rgb(AuditGrade::Good), FP_STATUS_GREEN_RGB);
        assert_eq!(grade_badge_rgb(AuditGrade::Warning), FP_STATUS_AMBER_RGB);
        assert_eq!(grade_badge_rgb(AuditGrade::Critical), FP_STATUS_RED_RGB);
    }

    #[test]
    fn test_proxy_redaction_never_leaks_password() {
        let secret_pass = "SuperSecret_Proxy_Pass_9942!";
        let secret_user = "alice_proxy_user";

        // 1. Masking helper never emits plaintext characters.
        let masked = mask_secret_bullets(secret_pass, false);
        assert!(!masked.contains("SuperSecret"));
        assert!(masked.chars().all(|c| c == '•'));
        assert_eq!(mask_secret_bullets("", true), "••••••");
        assert_eq!(mask_secret_bullets("", false), "");

        // 2. State Debug formatting strictly redacts proxy user & password drafts.
        let mut st = FingerprintStudioState::new();
        st.proxy_user_draft = secret_user.to_string();
        st.proxy_pass_draft = secret_pass.to_string();
        let dbg = format!("{st:?}");
        assert!(
            !dbg.contains(secret_pass),
            "Debug output leaked password: {dbg}"
        );
        assert!(
            !dbg.contains(secret_user),
            "Debug output leaked username: {dbg}"
        );
        assert!(dbg.contains("[REDACTED]"));

        // 3. Real FingerprintProfileManager -> FingerprintProfileUiItem never leaks credentials.
        let tmp = tempfile::tempdir().expect("tempdir");
        let mgr = FingerprintProfileManager::open_default(tmp.path()).expect("open manager");
        let proxy = ProxyProfileSpec {
            protocol: ProxyProtocol::Socks5,
            host: "proxy.example.com".to_string(),
            port: 1080,
            credential_ref: None,
            has_credentials: false,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        };
        let rec = mgr
            .create_profile(CreateFingerprintProfileInput {
                name: Some("US Shop Account".to_string()),
                template_id: Some("macos_15_m3_pro".to_string()),
                proxy: Some(proxy),
                proxy_username: Some(secret_user.to_string()),
                proxy_password: Some(secret_pass.to_string()),
                ..Default::default()
            })
            .expect("create proxied profile");

        let item = FingerprintProfileUiItem::from_record(&rec, None, 12);
        assert!(item.proxy_has_credentials);
        assert!(!item.proxy_summary.contains(secret_pass));
        assert!(!item.proxy_summary.contains(secret_user));
        assert!(item.proxy_summary.contains("socks5://"));
        assert!(item.proxy_summary.contains("proxy.example.com:1080"));
        let item_dbg = format!("{item:?}");
        assert!(!item_dbg.contains(secret_pass));
        assert!(!item_dbg.contains(secret_user));
    }

    #[test]
    fn test_state_transitions_and_template_selection() {
        let mut st = FingerprintStudioState::new();
        assert!(!st.templates.is_empty(), "curated templates should load");
        assert_eq!(st.session_subtab, SessionInspectorSubTab::FingerprintStudio);
        assert_eq!(st.studio_section, FingerprintStudioSection::Presets);
        assert!(st.apply_template_draft("macos_15_m3_pro"));
        assert!(!st.name_draft.is_empty());
        assert!(!st.apply_template_draft("nonexistent_template_xyz"));

        assert_eq!(
            os_badge_for_template("macos_15_m3_pro", OsFamily::MacOs),
            "macOS M3"
        );
        assert_eq!(
            os_badge_for_template("win11_desktop_rtx4060", OsFamily::Windows),
            "Win11 RTX"
        );
        assert_eq!(
            short_seed_preview("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
            "01234567…cdef"
        );
    }

    #[test]
    fn test_draft_reset_zeroizes_proxy_password() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mgr = FingerprintProfileManager::open_default(tmp.path()).expect("open manager");
        let p1 = mgr
            .create_profile(CreateFingerprintProfileInput {
                name: Some("Profile One".to_string()),
                template_id: Some("macos_15_m3_pro".to_string()),
                ..Default::default()
            })
            .expect("create p1");
        let p2 = mgr
            .create_profile(CreateFingerprintProfileInput {
                name: Some("Profile Two".to_string()),
                template_id: Some("win11_desktop_rtx4060".to_string()),
                ..Default::default()
            })
            .expect("create p2");

        let mut st = FingerprintStudioState::new();
        st.sync_from_manager(&mgr, &p1.spec.profile_id)
            .expect("sync");
        assert_eq!(st.profiles.len(), 2);
        assert_eq!(
            st.selected_profile_id.as_deref(),
            Some(p1.spec.profile_id.as_str())
        );

        st.proxy_user_draft = "temp_user".to_string();
        st.proxy_pass_draft = "temp_pass_secret".to_string();
        assert!(st.select_profile(&p2.spec.profile_id));
        assert!(
            st.proxy_pass_draft.is_empty(),
            "switching selected profile must clear and zeroize proxy password draft"
        );
        assert!(st.proxy_user_draft.is_empty());
        assert_eq!(st.name_draft, "Profile Two");

        st.proxy_pass_draft = "another_secret".to_string();
        st.reset_drafts_to_defaults();
        assert!(st.proxy_pass_draft.is_empty());
        assert!(st.name_draft.is_empty());
    }

    #[test]
    fn test_build_proxy_spec_validation_and_ssrf_guard() {
        // Direct always succeeds.
        let direct = build_proxy_spec_from_drafts(
            "p1",
            ProxyProtocol::Direct,
            "",
            "",
            false,
            false,
            true,
            true,
            false,
        )
        .expect("direct spec");
        assert!(!direct.is_proxied());

        // Public SOCKS5 endpoint succeeds and binds vault credential_ref when credentials exist.
        let socks = build_proxy_spec_from_drafts(
            "p1",
            ProxyProtocol::Socks5,
            "proxy.example.com",
            "1080",
            true,
            false,
            true,
            true,
            false,
        )
        .expect("public socks5");
        assert_eq!(socks.protocol, ProxyProtocol::Socks5);
        assert_eq!(socks.port, 1080);
        assert!(socks.has_credentials);
        assert_eq!(socks.credential_ref.as_deref(), Some("vault:proxy:p1"));

        // Private / metadata IP is blocked by Layer 0 SSRF policy.
        let blocked = build_proxy_spec_from_drafts(
            "p1",
            ProxyProtocol::Http,
            "169.254.169.254",
            "8080",
            false,
            false,
            true,
            true,
            false,
        );
        assert!(blocked.is_err(), "IMDS proxy endpoint must be rejected");

        // Invalid port is rejected cleanly.
        let bad_port = build_proxy_spec_from_drafts(
            "p1",
            ProxyProtocol::Http,
            "proxy.example.com",
            "not-a-port",
            false,
            false,
            true,
            true,
            true,
        );
        assert!(bad_port.is_err());
    }
}
