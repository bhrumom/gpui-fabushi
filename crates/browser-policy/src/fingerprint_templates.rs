//! Curated library of internally consistent real-world browser fingerprint templates.
//!
//! Every template models a real hardware/OS/display/WebGL/font combination and dynamically
//! aligns its `User-Agent` and `Sec-CH-UA` Client Hints to the live runtime `chromium_major`
//! version so BoringSSL TLS fingerprints and HTTP/JS headers never disagree.

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::fingerprint::{
    FingerprintProfileSpec, FontPolicySpec, HardwareSpec, LocaleGeoSpec, MediaDevicesSpec,
    NoiseMode, OsFamily, ProxyProfileSpec, ScreenGeometrySpec, UserAgentMetadataSpec, WebGlSpec,
    WebRtcPolicyMode, build_chromium_ua_brands, derive_domain_seed, is_valid_noise_seed_hex,
};

pub use crate::fingerprint_templates_data::{
    CURATED_FINGERPRINT_TEMPLATES, standard_font_families_for_os,
};

/// Static descriptor for a curated real-world hardware/OS fingerprint template.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FingerprintTemplateDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub os_family: OsFamily,
    pub is_mobile: bool,
    pub is_tablet: bool,
    pub navigator_platform: &'static str,
    pub ch_platform: &'static str,
    pub ch_platform_version: &'static str,
    pub ch_architecture: &'static str,
    pub ch_bitness: &'static str,
    pub ch_model: &'static str,
    pub ch_form_factor: &'static str,
    pub screen_width: u32,
    pub screen_height: u32,
    pub avail_x: i32,
    pub avail_y: i32,
    pub avail_width: u32,
    pub avail_height: u32,
    pub device_scale_factor: f64,
    pub color_depth: u8,
    pub chrome_top_inset: u32,
    pub chrome_side_inset: u32,
    pub window_x: i32,
    pub window_y: i32,
    pub hardware_concurrency: u16,
    pub device_memory_gb: f32,
    pub max_touch_points: u8,
    pub webgl_unmasked_vendor: &'static str,
    pub webgl_unmasked_renderer: &'static str,
    pub webgl_max_texture_size: u32,
    pub font_pack: &'static str,
}

/// Owned, JSON-serializable summary of a curated template for Bot/AI discovery, CLI, and UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FingerprintTemplateSummary {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub os_family: OsFamily,
    pub is_mobile: bool,
    pub is_tablet: bool,
    pub screen_width: u32,
    pub screen_height: u32,
    pub device_scale_factor: f64,
    pub hardware_concurrency: u16,
    pub webgl_unmasked_renderer: String,
    pub font_pack: String,
}

impl FingerprintTemplateDescriptor {
    /// Converts this static descriptor into a JSON-serializable summary.
    pub fn to_summary(&self) -> FingerprintTemplateSummary {
        FingerprintTemplateSummary {
            id: self.id.to_owned(),
            display_name: self.display_name.to_owned(),
            description: self.description.to_owned(),
            os_family: self.os_family,
            is_mobile: self.is_mobile,
            is_tablet: self.is_tablet,
            screen_width: self.screen_width,
            screen_height: self.screen_height,
            device_scale_factor: self.device_scale_factor,
            hardware_concurrency: self.hardware_concurrency,
            webgl_unmasked_renderer: self.webgl_unmasked_renderer.to_owned(),
            font_pack: self.font_pack.to_owned(),
        }
    }

    /// Builds a Chromium-reduced `User-Agent` string aligned to `chromium_major`.
    pub fn build_user_agent(&self, chromium_major: u32) -> String {
        match self.os_family {
            OsFamily::MacOs => format!(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{chromium_major}.0.0.0 Safari/537.36"
            ),
            OsFamily::Windows => format!(
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{chromium_major}.0.0.0 Safari/537.36"
            ),
            OsFamily::Linux => format!(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{chromium_major}.0.0.0 Safari/537.36"
            ),
            OsFamily::Android => {
                let mobile_tok = if self.is_mobile { " Mobile" } else { "" };
                format!(
                    "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{chromium_major}.0.0.0{mobile_tok} Safari/537.36"
                )
            }
            OsFamily::Ios => format!(
                "Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) CriOS/{chromium_major}.0.0.0 Mobile/15E148 Safari/604.1"
            ),
        }
    }
}

/// Errors returned when instantiating a [`FingerprintProfileSpec`] from a curated template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FingerprintTemplateError {
    UnknownTemplate(String),
    InvalidChromiumMajor(u32),
    InvalidNoiseSeed,
    EmptyProfileId,
}

impl fmt::Display for FingerprintTemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownTemplate(id) => write!(f, "unknown fingerprint template '{id}'"),
            Self::InvalidChromiumMajor(m) => {
                write!(f, "invalid chromium major version {m} (expected >= 90)")
            }
            Self::InvalidNoiseSeed => f.write_str(
                "noise_seed_hex must be exactly 64 hexadecimal characters and not all zeros",
            ),
            Self::EmptyProfileId => f.write_str("profile_id cannot be empty"),
        }
    }
}

impl Error for FingerprintTemplateError {}

/// Looks up a curated template descriptor by exact `template_id`.
pub fn find_template(template_id: &str) -> Option<&'static FingerprintTemplateDescriptor> {
    CURATED_FINGERPRINT_TEMPLATES
        .iter()
        .find(|t| t.id == template_id)
}

/// Returns JSON-serializable summaries for all curated templates.
pub fn list_template_summaries() -> Vec<FingerprintTemplateSummary> {
    CURATED_FINGERPRINT_TEMPLATES
        .iter()
        .map(FingerprintTemplateDescriptor::to_summary)
        .collect()
}

/// Deterministically selects a curated template matching `os` using `seed_hex`.
pub fn select_template_for_os(
    os: OsFamily,
    seed_hex: &str,
) -> &'static FingerprintTemplateDescriptor {
    let mut matching: Vec<&'static FingerprintTemplateDescriptor> = CURATED_FINGERPRINT_TEMPLATES
        .iter()
        .filter(|t| t.os_family == os)
        .collect();
    if matching.is_empty() {
        matching.push(&CURATED_FINGERPRINT_TEMPLATES[0]);
    }
    let idx = (derive_domain_seed(seed_hex, "template.select") as usize) % matching.len();
    matching[idx]
}

/// Instantiates a complete, self-consistent [`FingerprintProfileSpec`] from a curated template,
/// dynamically aligning `user_agent` and `client_hints` to `chromium_major`.
pub fn instantiate_template(
    template_id: &str,
    profile_id: impl Into<String>,
    name: impl Into<String>,
    chromium_major: u32,
    seed_hex: impl Into<String>,
) -> Result<FingerprintProfileSpec, FingerprintTemplateError> {
    let template = find_template(template_id)
        .ok_or_else(|| FingerprintTemplateError::UnknownTemplate(template_id.to_owned()))?;
    let profile_id = profile_id.into();
    if profile_id.trim().is_empty() {
        return Err(FingerprintTemplateError::EmptyProfileId);
    }
    if chromium_major < 90 {
        return Err(FingerprintTemplateError::InvalidChromiumMajor(chromium_major));
    }
    let raw_seed = seed_hex.into();
    if !is_valid_noise_seed_hex(&raw_seed) {
        return Err(FingerprintTemplateError::InvalidNoiseSeed);
    }
    let normalized_seed = raw_seed.to_ascii_lowercase();

    let (brands, full_version_list) = build_chromium_ua_brands(chromium_major);
    let user_agent = template.build_user_agent(chromium_major);

    // Subtle deterministic per-profile window origin jitter on non-maximized desktop templates.
    let (window_x, window_y) = if template.os_family.is_desktop() && !template.is_tablet {
        let pos_seed = derive_domain_seed(&normalized_seed, "screen.window_pos");
        let dx = (pos_seed % 33) as i32;
        let dy = ((pos_seed >> 8) % 25) as i32;
        let max_x = template
            .avail_x
            .saturating_add(template.avail_width.saturating_sub(400) as i32)
            .max(template.avail_x);
        let max_y = template
            .avail_y
            .saturating_add(template.avail_height.saturating_sub(300) as i32)
            .max(template.avail_y);
        (
            template.window_x.saturating_add(dx).clamp(template.avail_x, max_x),
            template.window_y.saturating_add(dy).clamp(template.avail_y, max_y),
        )
    } else {
        (template.window_x, template.window_y)
    };

    Ok(FingerprintProfileSpec {
        profile_id,
        name: name.into(),
        template_id: template.id.to_owned(),
        noise_seed_hex: normalized_seed,
        chromium_major,
        os_family: template.os_family,
        user_agent,
        platform: template.navigator_platform.to_owned(),
        client_hints: UserAgentMetadataSpec {
            brands,
            full_version_list,
            platform: template.ch_platform.to_owned(),
            platform_version: template.ch_platform_version.to_owned(),
            architecture: template.ch_architecture.to_owned(),
            bitness: template.ch_bitness.to_owned(),
            model: template.ch_model.to_owned(),
            mobile: template.is_mobile,
            wow64: false,
            form_factors: vec![template.ch_form_factor.to_owned()],
        },
        screen: ScreenGeometrySpec {
            width: template.screen_width,
            height: template.screen_height,
            avail_x: template.avail_x,
            avail_y: template.avail_y,
            avail_width: template.avail_width,
            avail_height: template.avail_height,
            device_scale_factor: template.device_scale_factor,
            color_depth: template.color_depth,
            chrome_top_inset: template.chrome_top_inset,
            chrome_side_inset: template.chrome_side_inset,
            window_x,
            window_y,
        },
        hardware: HardwareSpec {
            hardware_concurrency: template.hardware_concurrency,
            device_memory_gb: template.device_memory_gb,
            max_touch_points: template.max_touch_points,
        },
        webgl: WebGlSpec {
            vendor: "WebKit".to_owned(),
            renderer: "WebKit WebGL".to_owned(),
            unmasked_vendor: template.webgl_unmasked_vendor.to_owned(),
            unmasked_renderer: template.webgl_unmasked_renderer.to_owned(),
            noise_mode: NoiseMode::ConsistentNoise,
            max_texture_size: template.webgl_max_texture_size,
        },
        canvas_mode: NoiseMode::ConsistentNoise,
        audio_mode: NoiseMode::ConsistentNoise,
        client_rects_mode: NoiseMode::ConsistentNoise,
        fonts: FontPolicySpec {
            os_standard_pack: template.font_pack.to_owned(),
            allowed_families: standard_font_families_for_os(template.os_family),
            measure_noise: NoiseMode::ConsistentNoise,
        },
        media_devices: MediaDevicesSpec {
            audio_inputs: 1,
            audio_outputs: 1,
            video_inputs: 1,
            expose_labels: false,
        },
        locale_geo: LocaleGeoSpec {
            auto_from_proxy: true,
            timezone: "America/New_York".to_owned(),
            locale: "en-US".to_owned(),
            accept_language: "en-US,en;q=0.9".to_owned(),
            languages: vec!["en-US".to_owned(), "en".to_owned()],
            latitude: None,
            longitude: None,
            accuracy_meters: None,
        },
        webrtc_mode: WebRtcPolicyMode::DisableNonProxiedUdp,
        proxy: ProxyProfileSpec::direct(),
        bot_accessible: true,
        tags: Vec::new(),
    })
}
