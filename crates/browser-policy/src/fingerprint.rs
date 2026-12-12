//! Canonical browser fingerprint, hardware/display geometry, proxy profile contracts,
//! and deterministic cross-platform sub-seed derivation for Layer 0 (`browser-policy`).
//!
//! All types in this module are pure Rust with zero runtime/workspace dependencies so both
//! the workspace (`bot-browser`, `fabushi_harness`, `gpui_telegram_desktop`, `gpui_telegram_cli`)
//! and the standalone `apps/browser-engine` sidecar compile identically against them.

use serde::{Deserialize, Serialize};

pub use crate::fingerprint_seed::{
    derive_domain_seed, derive_seed_hex_from_bytes, derive_stable_media_device_id,
    derive_sub_seed_hex, deterministic_signed_noise, deterministic_unit_f64,
    is_valid_noise_seed_hex,
};

/// Canonical operating system family emulated by a fingerprint profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsFamily {
    MacOs,
    Windows,
    Linux,
    Android,
    Ios,
}

impl OsFamily {
    /// Stable lowercase identifier suitable for storage, CLI flags, and metrics.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "mac_os",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Android => "android",
            Self::Ios => "ios",
        }
    }

    /// Whether this OS family represents a mobile handset/tablet operating system.
    pub const fn is_mobile(self) -> bool {
        matches!(self, Self::Android | Self::Ios)
    }

    /// Whether this OS family represents a desktop operating system.
    pub const fn is_desktop(self) -> bool {
        !self.is_mobile()
    }

    /// Canonical `Sec-CH-UA-Platform` string emitted by Chromium for this OS family.
    pub const fn ch_ua_platform(self) -> &'static str {
        match self {
            Self::MacOs => "macOS",
            Self::Windows => "Windows",
            Self::Linux => "Linux",
            Self::Android => "Android",
            Self::Ios => "iOS",
        }
    }

    /// Canonical `navigator.platform` string emitted by Chromium for this OS family.
    pub const fn default_navigator_platform(self) -> &'static str {
        match self {
            Self::MacOs => "MacIntel",
            Self::Windows => "Win32",
            Self::Linux => "Linux x86_64",
            Self::Android => "Linux armv8l",
            Self::Ios => "iPhone",
        }
    }

    /// Parses common user/CLI/AI aliases (`"macos"`, `"mac_os"`, `"darwin"`, `"win"`, `"windows"`,
    /// `"linux"`, `"android"`, `"ios"`) case-insensitively.
    pub fn parse_loose(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "macos" | "mac_os" | "mac" | "darwin" | "osx" => Some(Self::MacOs),
            "windows" | "win" | "win32" | "win64" => Some(Self::Windows),
            "linux" | "ubuntu" | "debian" => Some(Self::Linux),
            "android" => Some(Self::Android),
            "ios" | "iphone" | "ipad" => Some(Self::Ios),
            _ => None,
        }
    }
}

/// Strategy for deterministic per-profile signal perturbation (Canvas, WebGL, Audio, ClientRects, Fonts).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseMode {
    Off,
    #[default]
    ConsistentNoise,
}

/// WebRTC IP-handling policy enforced by the browser engine to prevent proxy bypass leaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebRtcPolicyMode {
    /// Forces WebRTC media/ICE through proxied transports only (`disable_non_proxied_udp`).
    #[default]
    DisableNonProxiedUdp,
    /// Masks local/private host candidates with the public interface address.
    ReplacePublicIp,
    /// Disables WebRTC peer connections completely.
    Disabled,
}

impl WebRtcPolicyMode {
    /// Corresponding Chromium `webrtc.ip_handling_policy` preference string.
    pub const fn chromium_policy_value(self) -> &'static str {
        match self {
            Self::DisableNonProxiedUdp | Self::Disabled => "disable_non_proxied_udp",
            Self::ReplacePublicIp => "default_public_interface_only",
        }
    }
}

/// Monitor and window geometry specification so off-screen rendered (OSR) CEF tabs report
/// authentic `screen.*`, `avail*`, `devicePixelRatio`, `window.screenX/Y`, and non-zero
/// `outerHeight - innerHeight` chrome insets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenGeometrySpec {
    pub width: u32,
    pub height: u32,
    pub avail_x: i32,
    pub avail_y: i32,
    pub avail_width: u32,
    pub avail_height: u32,
    pub device_scale_factor: f64,
    pub color_depth: u8,
    /// Vertical browser chrome height (tab bar + toolbar + address bar), i.e. `outerHeight - innerHeight`.
    pub chrome_top_inset: u32,
    /// Horizontal window frame inset, i.e. `outerWidth - innerWidth`.
    pub chrome_side_inset: u32,
    /// Realistic `window.screenX` / `window.screenLeft` position on the emulated monitor.
    pub window_x: i32,
    /// Realistic `window.screenY` / `window.screenTop` position on the emulated monitor.
    pub window_y: i32,
}

impl ScreenGeometrySpec {
    /// Computes the outer browser window dimensions (`outerWidth`, `outerHeight`) for a given
    /// inner CSS viewport size.
    pub fn outer_dimensions_for_inner(&self, inner_width: u32, inner_height: u32) -> (u32, u32) {
        (
            inner_width.saturating_add(self.chrome_side_inset),
            inner_height.saturating_add(self.chrome_top_inset),
        )
    }

    /// Computes a realistic default inner CSS viewport that fits inside the available monitor
    /// rect minus browser chrome insets.
    pub fn default_viewport(&self) -> (u32, u32) {
        let w = self.avail_width.saturating_sub(self.chrome_side_inset).max(320);
        let h = self.avail_height.saturating_sub(self.chrome_top_inset).max(240);
        (w, h)
    }
}

/// Single `{ brand, version }` pair inside `Sec-CH-UA` and `Sec-CH-UA-Full-Version-List`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAgentBrandSpec {
    pub brand: String,
    pub version: String,
}

/// Structured Client Hints metadata (`navigator.userAgentData` / `Emulation.setUserAgentOverride`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAgentMetadataSpec {
    pub brands: Vec<UserAgentBrandSpec>,
    pub full_version_list: Vec<UserAgentBrandSpec>,
    pub platform: String,
    pub platform_version: String,
    pub architecture: String,
    pub bitness: String,
    pub model: String,
    pub mobile: bool,
    pub wow64: bool,
    pub form_factors: Vec<String>,
}

impl UserAgentMetadataSpec {
    /// Serializes into the exact camelCase JSON object expected by CDP
    /// `Emulation.setUserAgentOverride`'s `userAgentMetadata` parameter.
    pub fn to_cdp_json(&self) -> serde_json::Value {
        let brands: Vec<serde_json::Value> = self
            .brands
            .iter()
            .map(|b| serde_json::json!({ "brand": b.brand, "version": b.version }))
            .collect();
        let full_version_list: Vec<serde_json::Value> = self
            .full_version_list
            .iter()
            .map(|b| serde_json::json!({ "brand": b.brand, "version": b.version }))
            .collect();
        serde_json::json!({
            "brands": brands,
            "fullVersionList": full_version_list,
            "platform": self.platform,
            "platformVersion": self.platform_version,
            "architecture": self.architecture,
            "bitness": self.bitness,
            "model": self.model,
            "mobile": self.mobile,
            "wow64": self.wow64,
            "formFactors": self.form_factors,
        })
    }
}

/// Hardware concurrency, clamped device memory, and touch capability specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareSpec {
    pub hardware_concurrency: u16,
    /// Clamped to Chromium's power-of-2 spec set `{0.25, 0.5, 1.0, 2.0, 4.0, 8.0}`.
    pub device_memory_gb: f32,
    pub max_touch_points: u8,
}

/// WebGL renderer/vendor identity and perturbation policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebGlSpec {
    pub vendor: String,
    pub renderer: String,
    pub unmasked_vendor: String,
    pub unmasked_renderer: String,
    #[serde(default)]
    pub noise_mode: NoiseMode,
    pub max_texture_size: u32,
}

/// Emulated `navigator.mediaDevices.enumerateDevices()` topology.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDevicesSpec {
    pub audio_inputs: u8,
    pub audio_outputs: u8,
    pub video_inputs: u8,
    #[serde(default)]
    pub expose_labels: bool,
}

/// OS-aligned font visibility and text-metrics perturbation policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontPolicySpec {
    pub os_standard_pack: String,
    pub allowed_families: Vec<String>,
    #[serde(default)]
    pub measure_noise: NoiseMode,
}

/// Timezone, BCP-47 locale, `Accept-Language`, and optional geolocation policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocaleGeoSpec {
    #[serde(default = "default_true")]
    pub auto_from_proxy: bool,
    pub timezone: String,
    pub locale: String,
    pub accept_language: String,
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accuracy_meters: Option<f64>,
}

/// Supported proxy transport protocols for an isolated browser profile.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyProtocol {
    #[default]
    Direct,
    Http,
    Https,
    Socks5,
    LoopbackTunnel,
}

impl ProxyProtocol {
    /// Stable lowercase scheme string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
            Self::LoopbackTunnel => "loopback_tunnel",
        }
    }
}

/// Per-profile proxy configuration.
///
/// Security invariant: plaintext proxy passwords MUST NEVER be embedded or serialized in
/// `ProxyProfileSpec`. Credentials are referenced exclusively through an opaque `credential_ref`
/// stored in the OS Keyring / CredentialVault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyProfileSpec {
    #[serde(default)]
    pub protocol: ProxyProtocol,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub has_credentials: bool,
    #[serde(default)]
    pub bypass_list: Vec<String>,
    #[serde(default = "default_true")]
    pub remote_dns: bool,
    #[serde(default = "default_true")]
    pub fail_closed: bool,
}

impl Default for ProxyProfileSpec {
    fn default() -> Self {
        Self::direct()
    }
}

impl ProxyProfileSpec {
    /// Creates a direct (non-proxied) network profile.
    pub fn direct() -> Self {
        Self {
            protocol: ProxyProtocol::Direct,
            host: String::new(),
            port: 0,
            credential_ref: None,
            has_credentials: false,
            bypass_list: Vec::new(),
            remote_dns: true,
            fail_closed: true,
        }
    }

    /// Whether outbound traffic for this profile routes through a proxy or tunnel.
    pub const fn is_proxied(&self) -> bool {
        !matches!(self.protocol, ProxyProtocol::Direct)
    }

    /// Safe human/AI-readable summary that never includes secret material.
    pub fn display_redacted(&self) -> String {
        if !self.is_proxied() {
            return "direct".to_owned();
        }
        let auth = if self.has_credentials { " auth=vault" } else { "" };
        format!("{}://{}:{}{auth}", self.protocol.as_str(), self.host, self.port)
    }
}

/// Complete, self-consistent fingerprint & proxy identity profile for a Fabushi browser context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FingerprintProfileSpec {
    pub profile_id: String,
    pub name: String,
    pub template_id: String,
    /// 64 lowercase hex chars (256-bit deterministic master seed for stable per-profile noise).
    pub noise_seed_hex: String,
    pub chromium_major: u32,
    pub os_family: OsFamily,
    pub user_agent: String,
    pub platform: String,
    pub client_hints: UserAgentMetadataSpec,
    pub screen: ScreenGeometrySpec,
    pub hardware: HardwareSpec,
    pub webgl: WebGlSpec,
    #[serde(default)]
    pub canvas_mode: NoiseMode,
    #[serde(default)]
    pub audio_mode: NoiseMode,
    #[serde(default)]
    pub client_rects_mode: NoiseMode,
    pub fonts: FontPolicySpec,
    pub media_devices: MediaDevicesSpec,
    pub locale_geo: LocaleGeoSpec,
    #[serde(default)]
    pub webrtc_mode: WebRtcPolicyMode,
    #[serde(default)]
    pub proxy: ProxyProfileSpec,
    /// Discovery visibility label for Bot/AI tooling (metadata only, never grants privileges).
    #[serde(default = "default_true")]
    pub bot_accessible: bool,
    /// Optional human/AI discovery tags (e.g. `["us-east", "ecommerce"]`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl FingerprintProfileSpec {
    /// Re-aligns `chromium_major`, the `Chrome/<N>.0.0.0` (or `CriOS/<N>.0.0.0`) token in
    /// `user_agent`, and `client_hints.brands` / `full_version_list` to match the live runtime
    /// Chromium major version so TLS/BoringSSL and HTTP headers never drift out of sync.
    pub fn sync_chromium_major(&mut self, chromium_major: u32) {
        self.chromium_major = chromium_major;
        self.user_agent = rewrite_ua_chromium_major(&self.user_agent, chromium_major);
        let (brands, full_version_list) = build_chromium_ua_brands(chromium_major);
        self.client_hints.brands = brands;
        self.client_hints.full_version_list = full_version_list;
    }

    /// Derives a stable 64-bit domain-scoped deterministic seed from this profile's master seed.
    pub fn domain_seed(&self, domain: &str) -> u64 {
        derive_domain_seed(&self.noise_seed_hex, domain)
    }

    /// Derives a stable 64-hex Chromium-style `MediaDeviceInfo.deviceId` for `(kind, index)`.
    pub fn media_device_id(&self, kind: &str, index: u32) -> String {
        derive_stable_media_device_id(&self.noise_seed_hex, kind, index)
    }

    /// Whether `noise_seed_hex` is a valid non-zero 256-bit (64-hex-char) seed.
    pub fn has_valid_seed(&self) -> bool {
        is_valid_noise_seed_hex(&self.noise_seed_hex)
    }
}

const fn default_true() -> bool {
    true
}

/// Generates authentic Chromium `Sec-CH-UA` (`brands`) and `Sec-CH-UA-Full-Version-List`
/// (`full_version_list`) including Chromium's deterministic GREASE brand and version rotation.
pub fn build_chromium_ua_brands(
    chromium_major: u32,
) -> (Vec<UserAgentBrandSpec>, Vec<UserAgentBrandSpec>) {
    const GREASE_CHARS: [(&str, &str); 11] = [
        (" ", ")"), ("(", ":"), ("-", ";"), (".", "="), ("/", "?"), (":", "_"),
        (";", " "), ("=", "("), ("?", "-"), ("_", "."), (")", "/"),
    ];
    const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];

    let major_idx = chromium_major as usize;
    let (ch1, ch2) = GREASE_CHARS[major_idx % GREASE_CHARS.len()];
    let grease_brand = format!("Not{ch1}A{ch2}Brand");
    let grease_ver = GREASE_VERSIONS[major_idx % GREASE_VERSIONS.len()];
    let grease_full = format!("{grease_ver}.0.0.0");

    let major_str = chromium_major.to_string();
    let full_str = format!("{chromium_major}.0.0.0");

    let b_grease = UserAgentBrandSpec { brand: grease_brand.clone(), version: grease_ver.to_owned() };
    let b_chromium = UserAgentBrandSpec { brand: "Chromium".to_owned(), version: major_str.clone() };
    let b_chrome = UserAgentBrandSpec { brand: "Google Chrome".to_owned(), version: major_str };

    let f_grease = UserAgentBrandSpec { brand: grease_brand, version: grease_full };
    let f_chromium = UserAgentBrandSpec { brand: "Chromium".to_owned(), version: full_str.clone() };
    let f_chrome = UserAgentBrandSpec { brand: "Google Chrome".to_owned(), version: full_str };

    match major_idx % 6 {
        0 => (vec![b_grease, b_chromium, b_chrome], vec![f_grease, f_chromium, f_chrome]),
        1 => (vec![b_grease, b_chrome, b_chromium], vec![f_grease, f_chrome, f_chromium]),
        2 => (vec![b_chromium, b_grease, b_chrome], vec![f_chromium, f_grease, f_chrome]),
        3 => (vec![b_chromium, b_chrome, b_grease], vec![f_chromium, f_chrome, f_grease]),
        4 => (vec![b_chrome, b_grease, b_chromium], vec![f_chrome, f_grease, f_chromium]),
        _ => (vec![b_chrome, b_chromium, b_grease], vec![f_chrome, f_chromium, f_grease]),
    }
}

/// Rewrites `Chrome/<major>.<rest>` or `CriOS/<major>.<rest>` in `ua` to `<chromium_major>.0.0.0`.
pub fn rewrite_ua_chromium_major(ua: &str, chromium_major: u32) -> String {
    for marker in ["Chrome/", "CriOS/"] {
        if let Some(pos) = ua.find(marker) {
            let ver_start = pos + marker.len();
            let tail = &ua[ver_start..];
            let ver_len = tail
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(tail.len());
            if ver_len > 0 {
                let mut out = String::with_capacity(ua.len() + 8);
                out.push_str(&ua[..ver_start]);
                out.push_str(&format!("{chromium_major}.0.0.0"));
                out.push_str(&tail[ver_len..]);
                return out;
            }
        }
    }
    ua.to_owned()
}
