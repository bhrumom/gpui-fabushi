//! Identity coherence checks for fingerprint auditing: Chromium/UA/Client Hints alignment,
//! OS vs `navigator.platform` coherence, WebGL GPU realism, and OS font-pack consistency.

use crate::fingerprint::{FingerprintProfileSpec, OsFamily};
use crate::fingerprint_audit::{AuditSeverity, FingerprintAuditFinding, push_finding};

fn extract_ua_chrome_major(ua: &str) -> Option<u32> {
    for marker in ["Chrome/", "CriOS/"] {
        if let Some(pos) = ua.find(marker) {
            let tail = &ua[pos + marker.len()..];
            let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return digits.parse::<u32>().ok();
            }
        }
    }
    None
}

pub(crate) fn audit_chromium_and_ua(
    spec: &FingerprintProfileSpec,
    runtime_chromium_major: u32,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    if runtime_chromium_major < 90 || spec.chromium_major < 90 {
        push_finding(
            findings,
            "FP_CHROMIUM_MAJOR_INVALID",
            AuditSeverity::Critical,
            "chromium_major",
            format!(
                "Profile chromium_major={} or runtime_chromium_major={} is below minimum supported Chromium 90.",
                spec.chromium_major, runtime_chromium_major
            ),
            "Set chromium_major to the active CEF/Chromium runtime major version.",
        );
    } else if spec.chromium_major != runtime_chromium_major {
        push_finding(
            findings,
            "FP_CHROMIUM_MAJOR_MISMATCH",
            AuditSeverity::Critical,
            "chromium_major",
            format!(
                "Profile targets Chromium {} while runtime engine is Chromium {} (TLS/JA4 mismatch risk).",
                spec.chromium_major, runtime_chromium_major
            ),
            "Call sync_chromium_major(runtime_chromium_major) before launching this profile.",
        );
    }

    let ua_lower = spec.user_agent.to_ascii_lowercase();
    for leak in [
        "headlesschrome",
        "electron/",
        "phantomjs",
        "playwright",
        "puppeteer",
        "selenium",
    ] {
        if ua_lower.contains(leak) {
            push_finding(
                findings,
                "FP_HEADLESS_TOKEN_LEAK",
                AuditSeverity::Critical,
                "user_agent",
                format!("User-Agent contains automation/headless marker '{leak}'."),
                "Regenerate User-Agent from a curated template aligned to the runtime Chromium version.",
            );
            break;
        }
    }

    match extract_ua_chrome_major(&spec.user_agent) {
        Some(ua_major) if ua_major == runtime_chromium_major && ua_major == spec.chromium_major => {
        }
        Some(ua_major) => push_finding(
            findings,
            "FP_UA_CHROME_VERSION_MISMATCH",
            AuditSeverity::Critical,
            "user_agent",
            format!(
                "User-Agent Chrome/{ua_major} disagrees with profile ({}) or runtime ({runtime_chromium_major}).",
                spec.chromium_major
            ),
            "Align User-Agent Chrome major version with runtime Chromium via sync_chromium_major().",
        ),
        None => push_finding(
            findings,
            "FP_UA_CHROME_VERSION_MISSING",
            AuditSeverity::Critical,
            "user_agent",
            "User-Agent is missing a Chrome/<major> (or CriOS/<major>) version token.",
            "Use a Chromium-compatible User-Agent string from a curated template.",
        ),
    }

    let expected_major = runtime_chromium_major.to_string();
    let expected_prefix = format!("{runtime_chromium_major}.");
    let (mut has_chromium, mut has_chrome, mut has_grease) = (false, false, false);
    for b in &spec.client_hints.brands {
        let lower = b.brand.to_ascii_lowercase();
        if lower.contains("headless") {
            push_finding(
                findings,
                "FP_CH_UA_HEADLESS_BRAND",
                AuditSeverity::Critical,
                "client_hints.brands",
                format!("Sec-CH-UA brand '{}' exposes headless runtime.", b.brand),
                "Rebuild client_hints.brands via build_chromium_ua_brands(runtime_chromium_major).",
            );
        }
        if b.brand == "Chromium" {
            has_chromium = true;
            if b.version != expected_major {
                push_finding(
                    findings,
                    "FP_CH_UA_BRAND_VERSION_MISMATCH",
                    AuditSeverity::Critical,
                    "client_hints.brands",
                    format!("Sec-CH-UA Chromium brand version '{}' != runtime '{expected_major}'.", b.version),
                    "Rebuild client_hints via sync_chromium_major(runtime_chromium_major).",
                );
            }
        } else if b.brand == "Google Chrome" {
            has_chrome = true;
            if b.version != expected_major {
                push_finding(
                    findings,
                    "FP_CH_UA_BRAND_VERSION_MISMATCH",
                    AuditSeverity::Critical,
                    "client_hints.brands",
                    format!("Sec-CH-UA Google Chrome brand version '{}' != runtime '{expected_major}'.", b.version),
                    "Rebuild client_hints via sync_chromium_major(runtime_chromium_major).",
                );
            }
        } else if lower.contains("not") && lower.contains("brand") {
            has_grease = true;
        }
    }
    if !has_chromium || !has_chrome || !has_grease {
        push_finding(
            findings,
            "FP_CH_UA_BRANDS_INCOMPLETE",
            AuditSeverity::Error,
            "client_hints.brands",
            "Sec-CH-UA brands should include 'Chromium', 'Google Chrome', and a GREASE 'Not...Brand' entry.",
            "Generate client_hints.brands with build_chromium_ua_brands(runtime_chromium_major).",
        );
    }

    let full_ok = spec
        .client_hints
        .full_version_list
        .iter()
        .any(|b| b.brand == "Chromium" && b.version.starts_with(&expected_prefix))
        && spec
            .client_hints
            .full_version_list
            .iter()
            .any(|b| b.brand == "Google Chrome" && b.version.starts_with(&expected_prefix));
    if !full_ok {
        push_finding(
            findings,
            "FP_CH_UA_FULL_VERSION_MISMATCH",
            AuditSeverity::Error,
            "client_hints.full_version_list",
            format!("Sec-CH-UA-Full-Version-List is missing Chromium/Google Chrome entries starting with '{expected_prefix}'."),
            "Regenerate client_hints.full_version_list via sync_chromium_major(runtime_chromium_major).",
        );
    }
}

pub(crate) fn audit_os_coherence(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    let ua = &spec.user_agent;
    let ua_matches_os = match spec.os_family {
        OsFamily::MacOs => {
            ua.contains("Macintosh")
                && ua.contains("Mac OS X")
                && !ua.contains("Windows NT")
                && !ua.contains("Android")
                && !ua.contains("X11;")
        }
        OsFamily::Windows => {
            ua.contains("Windows NT")
                && !ua.contains("Macintosh")
                && !ua.contains("Android")
                && !ua.contains("X11;")
        }
        OsFamily::Linux => {
            ua.contains("Linux")
                && !ua.contains("Android")
                && !ua.contains("Windows NT")
                && !ua.contains("Macintosh")
        }
        OsFamily::Android => {
            ua.contains("Android") && !ua.contains("Windows NT") && !ua.contains("Macintosh")
        }
        OsFamily::Ios => (ua.contains("iPhone") || ua.contains("iPad")) && ua.contains("like Mac OS X"),
    };
    if !ua_matches_os {
        push_finding(
            findings,
            "FP_OS_UA_MISMATCH",
            AuditSeverity::Critical,
            "user_agent",
            format!("User-Agent OS tokens do not match os_family={}.", spec.os_family.as_str()),
            "Align user_agent with os_family or instantiate from a matching curated template.",
        );
    }

    let plat = spec.platform.as_str();
    match spec.os_family {
        OsFamily::MacOs if plat == "MacIntel" => {}
        OsFamily::MacOs if plat == "MacARM64" => push_finding(
            findings,
            "FP_PLATFORM_NONSTANDARD",
            AuditSeverity::Warning,
            "platform",
            "Real Chromium on Apple Silicon reports navigator.platform='MacIntel', not 'MacARM64'.",
            "Set platform to 'MacIntel' and put 'arm' in client_hints.architecture.",
        ),
        OsFamily::Windows if plat == "Win32" => {}
        OsFamily::Windows if plat == "Win64" => push_finding(
            findings,
            "FP_PLATFORM_NONSTANDARD",
            AuditSeverity::Warning,
            "platform",
            "Real Chromium on 64-bit Windows reports navigator.platform='Win32', not 'Win64'.",
            "Set platform to 'Win32' and keep bitness='64' in client_hints.",
        ),
        OsFamily::Linux if plat.starts_with("Linux ") => {}
        OsFamily::Android
            if matches!(plat, "Linux armv8l" | "Linux aarch64" | "Linux armv7l" | "Linux x86_64") => {}
        OsFamily::Ios if matches!(plat, "iPhone" | "iPad") => {}
        _ => push_finding(
            findings,
            "FP_OS_PLATFORM_MISMATCH",
            AuditSeverity::Critical,
            "platform",
            format!("navigator.platform='{plat}' is incompatible with os_family={}.", spec.os_family.as_str()),
            format!("Set platform to '{}'.", spec.os_family.default_navigator_platform()),
        ),
    }

    let expected_ch_plat = spec.os_family.ch_ua_platform();
    if spec.client_hints.platform != expected_ch_plat {
        push_finding(
            findings,
            "FP_OS_CLIENT_HINTS_PLATFORM_MISMATCH",
            AuditSeverity::Critical,
            "client_hints.platform",
            format!(
                "client_hints.platform='{}' disagrees with os_family={} (expected '{expected_ch_plat}').",
                spec.client_hints.platform,
                spec.os_family.as_str()
            ),
            format!("Set client_hints.platform to '{expected_ch_plat}'."),
        );
    }

    if spec.os_family.is_desktop() && spec.client_hints.mobile {
        push_finding(
            findings,
            "FP_DESKTOP_MOBILE_FLAG_CONFLICT",
            AuditSeverity::Error,
            "client_hints.mobile",
            format!("Desktop os_family={} should not set client_hints.mobile=true.", spec.os_family.as_str()),
            "Set client_hints.mobile=false for desktop operating systems.",
        );
    }
    if spec.os_family.is_mobile()
        && !spec.client_hints.mobile
        && !spec.client_hints.form_factors.iter().any(|f| f.eq_ignore_ascii_case("tablet"))
    {
        push_finding(
            findings,
            "FP_MOBILE_FLAG_MISSING",
            AuditSeverity::Warning,
            "client_hints.mobile",
            format!("Mobile os_family={} has client_hints.mobile=false without Tablet form_factor.", spec.os_family.as_str()),
            "Set client_hints.mobile=true for smartphone profiles.",
        );
    }
}

pub(crate) fn audit_webgl(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    let vendor_l = spec.webgl.unmasked_vendor.to_ascii_lowercase();
    let renderer_l = spec.webgl.unmasked_renderer.to_ascii_lowercase();

    if vendor_l.trim().is_empty() || renderer_l.trim().is_empty() {
        push_finding(
            findings,
            "FP_WEBGL_EMPTY",
            AuditSeverity::Critical,
            "webgl",
            "WebGL unmasked_vendor or unmasked_renderer is empty.",
            "Populate unmasked_vendor and unmasked_renderer from an OS-matched GPU template.",
        );
        return;
    }

    for headless_gpu in [
        "swiftshader",
        "llvmpipe",
        "softpipe",
        "microsoft basic render driver",
        "mesa offscreen",
    ] {
        if renderer_l.contains(headless_gpu) || vendor_l.contains(headless_gpu) {
            push_finding(
                findings,
                "FP_WEBGL_HEADLESS_RENDERER",
                AuditSeverity::Critical,
                "webgl.unmasked_renderer",
                format!(
                    "WebGL renderer '{}' reveals a software/headless rasterizer ('{headless_gpu}').",
                    spec.webgl.unmasked_renderer
                ),
                "Select a hardware GPU renderer string matching os_family.",
            );
            break;
        }
    }

    let os_gpu_conflict = match spec.os_family {
        OsFamily::MacOs => {
            renderer_l.contains("direct3d") || renderer_l.contains("d3d11")
                || renderer_l.contains("d3d9") || renderer_l.contains("nvidia")
                || vendor_l.contains("nvidia") || renderer_l.contains("mesa")
                || renderer_l.contains("adreno") || renderer_l.contains("mali")
        }
        OsFamily::Windows => {
            renderer_l.contains("angle metal") || renderer_l.contains("apple m")
                || renderer_l.contains("apple gpu") || vendor_l.contains("(apple)")
                || renderer_l.contains("mesa") || renderer_l.contains("adreno")
                || renderer_l.contains("mali")
        }
        OsFamily::Linux => {
            renderer_l.contains("direct3d") || renderer_l.contains("d3d11")
                || renderer_l.contains("angle metal") || renderer_l.contains("apple m")
                || renderer_l.contains("apple gpu") || vendor_l.contains("(apple)")
        }
        OsFamily::Android => {
            renderer_l.contains("direct3d") || renderer_l.contains("d3d11")
                || renderer_l.contains("angle metal") || renderer_l.contains("apple m")
                || renderer_l.contains("geforce rtx") || renderer_l.contains("radeon rx")
        }
        OsFamily::Ios => {
            !renderer_l.contains("apple") || renderer_l.contains("direct3d")
                || renderer_l.contains("nvidia") || renderer_l.contains("mesa")
                || renderer_l.contains("adreno") || renderer_l.contains("mali")
        }
    };
    if os_gpu_conflict {
        push_finding(
            findings,
            "FP_WEBGL_OS_MISMATCH",
            AuditSeverity::Critical,
            "webgl",
            format!(
                "WebGL GPU ('{}' / '{}') is impossible on os_family={}.",
                spec.webgl.unmasked_vendor,
                spec.webgl.unmasked_renderer,
                spec.os_family.as_str()
            ),
            "Choose an OS-consistent WebGL vendor/renderer from a curated template.",
        );
    }

    let mts = spec.webgl.max_texture_size;
    if !(2048..=32768).contains(&mts) || !mts.is_power_of_two() {
        push_finding(
            findings,
            "FP_WEBGL_TEXTURE_SIZE_UNREALISTIC",
            AuditSeverity::Warning,
            "webgl.max_texture_size",
            format!("max_texture_size={mts} is not a realistic GPU power-of-two in 2048..=32768."),
            "Use 16384 for desktop GPUs or 8192 for mobile GPUs.",
        );
    }
}

pub(crate) fn audit_fonts(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    let pack_l = spec.fonts.os_standard_pack.to_ascii_lowercase();
    let pack_mismatch = match spec.os_family {
        OsFamily::MacOs => pack_l.starts_with("win") || pack_l.starts_with("linux") || pack_l.starts_with("android"),
        OsFamily::Windows => pack_l.starts_with("mac") || pack_l.starts_with("linux") || pack_l.starts_with("android") || pack_l.starts_with("ios"),
        OsFamily::Linux => pack_l.starts_with("mac") || pack_l.starts_with("win") || pack_l.starts_with("ios"),
        OsFamily::Android => pack_l.starts_with("mac") || pack_l.starts_with("win") || pack_l.starts_with("ios"),
        OsFamily::Ios => pack_l.starts_with("win") || pack_l.starts_with("linux") || pack_l.starts_with("android"),
    };
    if pack_mismatch {
        push_finding(
            findings,
            "FP_FONTS_PACK_OS_MISMATCH",
            AuditSeverity::Error,
            "fonts.os_standard_pack",
            format!("Font pack '{}' does not match os_family={}.", spec.fonts.os_standard_pack, spec.os_family.as_str()),
            "Select an os_standard_pack aligned with os_family.",
        );
    }

    if spec.fonts.allowed_families.is_empty() {
        push_finding(
            findings,
            "FP_FONTS_EMPTY",
            AuditSeverity::Warning,
            "fonts.allowed_families",
            "fonts.allowed_families is empty; pages may detect missing standard OS fonts.",
            "Populate fonts.allowed_families via standard_font_families_for_os(os_family).",
        );
        return;
    }

    let lower_fonts: Vec<String> = spec
        .fonts
        .allowed_families
        .iter()
        .map(|f| f.trim().to_ascii_lowercase())
        .collect();
    let has_any = |needles: &[&str]| needles.iter().any(|n| lower_fonts.iter().any(|f| f == n));

    const WINDOWS_ONLY: &[&str] = &[
        "segoe ui", "segoe ui variable", "segoe ui emoji", "calibri", "cambria",
        "consolas", "candara", "microsoft yahei", "yu gothic ui",
    ];
    const MACOS_ONLY: &[&str] = &[
        "apple color emoji", "apple symbols", "sf pro text", "sf pro display",
        "menlo", "monaco", "lucida grande", "pingfang sc",
    ];
    const LINUX_ONLY: &[&str] = &["ubuntu", "cantarell", "liberation sans", "dejavu sans"];

    let (foreign, missing_native) = match spec.os_family {
        OsFamily::MacOs => (
            has_any(WINDOWS_ONLY) || has_any(LINUX_ONLY),
            !has_any(&["sf pro text", "helvetica neue", "helvetica", "menlo", "apple color emoji", "lucida grande"]),
        ),
        OsFamily::Windows => (
            has_any(MACOS_ONLY) || has_any(LINUX_ONLY),
            !has_any(&["segoe ui", "arial", "calibri", "consolas", "tahoma"]),
        ),
        OsFamily::Linux => (
            has_any(MACOS_ONLY) || has_any(WINDOWS_ONLY),
            !has_any(&["ubuntu", "liberation sans", "dejavu sans", "noto sans"]),
        ),
        OsFamily::Android => (
            has_any(MACOS_ONLY) || has_any(WINDOWS_ONLY),
            !has_any(&["roboto", "noto sans"]),
        ),
        OsFamily::Ios => (
            has_any(WINDOWS_ONLY) || has_any(LINUX_ONLY),
            !has_any(&["sf pro text", "helvetica neue", "apple color emoji", "menlo"]),
        ),
    };

    if foreign {
        push_finding(
            findings,
            "FP_FONTS_OS_MISMATCH",
            AuditSeverity::Error,
            "fonts.allowed_families",
            format!("fonts.allowed_families includes fonts exclusive to a different OS than os_family={}.", spec.os_family.as_str()),
            "Replace fonts.allowed_families with standard_font_families_for_os(os_family).",
        );
    }
    if missing_native {
        push_finding(
            findings,
            "FP_FONTS_MISSING_NATIVE_PACK",
            AuditSeverity::Warning,
            "fonts.allowed_families",
            format!("fonts.allowed_families is missing core native fonts expected on os_family={}.", spec.os_family.as_str()),
            "Include core system fonts from standard_font_families_for_os(os_family).",
        );
    }
}
