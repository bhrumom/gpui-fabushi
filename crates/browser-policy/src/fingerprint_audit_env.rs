//! Environment, hardware, noise-seed, media, locale/exit-geo, and proxy/WebRTC audit checks.

use crate::fingerprint::{
    FingerprintProfileSpec, NoiseMode, OsFamily, WebRtcPolicyMode, is_valid_noise_seed_hex,
};
use crate::fingerprint_audit::{AuditSeverity, ExitGeoHint, FingerprintAuditFinding, push_finding};
use crate::fingerprint_proxy::validate_account_proxy_spec;

pub(crate) fn audit_screen(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    let s = &spec.screen;
    if s.width == 0 || s.height == 0 || s.avail_width == 0 || s.avail_height == 0 {
        push_finding(
            findings,
            "FP_SCREEN_ZERO_DIMENSIONS",
            AuditSeverity::Critical,
            "screen",
            "Screen width/height and avail_width/avail_height must all be positive.",
            "Configure realistic non-zero monitor geometry.",
        );
        return;
    }

    if s.avail_x < 0
        || s.avail_y < 0
        || (s.avail_x as u64) + (s.avail_width as u64) > (s.width as u64)
        || (s.avail_y as u64) + (s.avail_height as u64) > (s.height as u64)
    {
        push_finding(
            findings,
            "FP_SCREEN_AVAIL_OUT_OF_BOUNDS",
            AuditSeverity::Error,
            "screen",
            "Available monitor rect (avail_x/y + avail_width/height) exceeds physical screen bounds.",
            "Ensure avail_x >= 0, avail_y >= 0, and avail rect stays within width x height.",
        );
    }

    if !s.device_scale_factor.is_finite() || !(0.5..=4.0).contains(&s.device_scale_factor) {
        push_finding(
            findings,
            "FP_SCREEN_INVALID_DPR",
            AuditSeverity::Error,
            "screen.device_scale_factor",
            format!("device_scale_factor={} is outside realistic range 0.5..=4.0.", s.device_scale_factor),
            "Use a standard display scale factor such as 1.0, 1.25, 1.5, 2.0, 2.625, or 3.0.",
        );
    }

    if !matches!(s.color_depth, 24 | 30 | 32) {
        push_finding(
            findings,
            "FP_SCREEN_UNUSUAL_COLOR_DEPTH",
            AuditSeverity::Warning,
            "screen.color_depth",
            format!("color_depth={} is unusual (browsers report 24, 30, or 32).", s.color_depth),
            "Set color_depth to 24 (standard) or 30 (wide-gamut macOS P3).",
        );
    }

    if spec.os_family.is_desktop() {
        if s.avail_height >= s.height && s.avail_width >= s.width {
            push_finding(
                findings,
                "FP_SCREEN_NO_OS_CHROME_INSET",
                AuditSeverity::Error,
                "screen.avail_height",
                "Desktop screen has avail_height == height and avail_width == width (missing taskbar/menubar inset).",
                "Reserve realistic OS menubar/dock/taskbar space so avail_height < height.",
            );
        }
        if s.chrome_top_inset < 60 {
            push_finding(
                findings,
                "FP_SCREEN_CHROME_INSET_TOO_SMALL",
                AuditSeverity::Error,
                "screen.chrome_top_inset",
                format!("Desktop chrome_top_inset={} is below 60px (outerHeight - innerHeight near 0 is a headless/OSR tell).", s.chrome_top_inset),
                "Set chrome_top_inset to 84..=96px on desktop profiles.",
            );
        }
        if s.width < 800 || s.height < 600 {
            push_finding(
                findings,
                "FP_SCREEN_DESKTOP_TOO_SMALL",
                AuditSeverity::Warning,
                "screen",
                format!("Desktop screen {}x{} is smaller than typical 800x600 minimum.", s.width, s.height),
                "Use a standard desktop resolution (e.g. 1440x900, 1512x982, 1920x1080, 2560x1440).",
            );
        }
    }

    if s.window_x < -4096 || s.window_y < -4096 || s.window_x >= s.width as i32 || s.window_y >= s.height as i32 {
        push_finding(
            findings,
            "FP_SCREEN_WINDOW_OFFSCREEN",
            AuditSeverity::Warning,
            "screen.window_x",
            format!("Window position ({}, {}) falls outside emulated monitor bounds.", s.window_x, s.window_y),
            "Position window_x/window_y inside the monitor available rect.",
        );
    }
}

pub(crate) fn audit_hardware(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    const REALISTIC_CORES: &[u16] = &[2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 32];
    if !REALISTIC_CORES.contains(&spec.hardware.hardware_concurrency) {
        push_finding(
            findings,
            "FP_HARDWARE_CONCURRENCY_UNREALISTIC",
            AuditSeverity::Error,
            "hardware.hardware_concurrency",
            format!("hardware_concurrency={} is outside realistic consumer CPU core counts {:?}.", spec.hardware.hardware_concurrency, REALISTIC_CORES),
            "Set hardware_concurrency to a realistic value such as 4, 8, 12, or 16.",
        );
    }

    const VALID_DEVICE_MEMORY: &[f32] = &[0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
    let mem_ok = spec.hardware.device_memory_gb.is_finite()
        && VALID_DEVICE_MEMORY.iter().any(|&v| (spec.hardware.device_memory_gb - v).abs() < 1e-6);
    if !mem_ok {
        push_finding(
            findings,
            "FP_HARDWARE_MEMORY_UNCLAMPED",
            AuditSeverity::Error,
            "hardware.device_memory_gb",
            format!("device_memory_gb={} is outside Chromium's clamped spec set [0.25, 0.5, 1, 2, 4, 8].", spec.hardware.device_memory_gb),
            "Clamp device_memory_gb to one of 0.25, 0.5, 1.0, 2.0, 4.0, or 8.0.",
        );
    }

    let is_touch_form = spec.client_hints.mobile
        || spec.client_hints.form_factors.iter().any(|f| f.eq_ignore_ascii_case("mobile") || f.eq_ignore_ascii_case("tablet"));
    if is_touch_form && spec.hardware.max_touch_points == 0 {
        push_finding(
            findings,
            "FP_HARDWARE_TOUCH_MISSING",
            AuditSeverity::Error,
            "hardware.max_touch_points",
            "Mobile/Tablet profile reports max_touch_points=0.",
            "Set max_touch_points to 5 (phone) or 10 (tablet).",
        );
    }
    if spec.os_family == OsFamily::MacOs && spec.hardware.max_touch_points > 0 {
        push_finding(
            findings,
            "FP_HARDWARE_MACOS_TOUCH_IMPOSSIBLE",
            AuditSeverity::Error,
            "hardware.max_touch_points",
            format!("macOS desktop profile reports max_touch_points={} (Macs do not expose touchscreens).", spec.hardware.max_touch_points),
            "Set max_touch_points=0 on macOS profiles.",
        );
    }
}

pub(crate) fn audit_noise_seed_and_modes(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    if !is_valid_noise_seed_hex(&spec.noise_seed_hex) {
        push_finding(
            findings,
            "FP_NOISE_SEED_INVALID",
            AuditSeverity::Critical,
            "noise_seed_hex",
            "noise_seed_hex must be 64 hexadecimal characters (256-bit) and not all zeros.",
            "Generate a fresh 32-byte CSPRNG seed encoded as 64 lowercase hex characters.",
        );
    } else if spec.noise_seed_hex.as_bytes().windows(2).all(|w| w[0].eq_ignore_ascii_case(&w[1])) {
        push_finding(
            findings,
            "FP_NOISE_SEED_LOW_ENTROPY",
            AuditSeverity::Warning,
            "noise_seed_hex",
            "noise_seed_hex consists of a single repeated hex character (trivially low entropy).",
            "Generate a full-entropy 256-bit random seed.",
        );
    }

    if spec.canvas_mode == NoiseMode::Off
        && spec.webgl.noise_mode == NoiseMode::Off
        && spec.audio_mode == NoiseMode::Off
        && spec.client_rects_mode == NoiseMode::Off
    {
        push_finding(
            findings,
            "FP_ALL_NOISE_DISABLED",
            AuditSeverity::Info,
            "canvas_mode",
            "All fingerprint noise channels (Canvas, WebGL, Audio, ClientRects) are set to Off.",
            "Enable ConsistentNoise on per-account profiles for stronger cross-profile isolation.",
        );
    }
}

pub(crate) fn audit_media_devices(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    if spec.media_devices.audio_inputs == 0
        && spec.media_devices.audio_outputs == 0
        && spec.media_devices.video_inputs == 0
    {
        push_finding(
            findings,
            "FP_MEDIA_DEVICES_EMPTY",
            AuditSeverity::Warning,
            "media_devices",
            "Emulated mediaDevices exposes zero audio/video devices (common headless giveaway).",
            "Configure at least 1 audio_output and 1 audio_input.",
        );
    }
}

fn is_valid_iana_timezone(tz: &str) -> bool {
    if tz == "UTC" || tz == "GMT" {
        return true;
    }
    let parts: Vec<&str> = tz.split('/').collect();
    if !(2..=3).contains(&parts.len()) {
        return false;
    }
    parts.iter().all(|seg| {
        !seg.is_empty()
            && seg.len() <= 32
            && seg.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
    })
}

fn canonicalize_timezone(tz: &str) -> String {
    match tz.trim().to_ascii_lowercase().as_str() {
        "us/eastern" => "america/new_york".to_owned(),
        "us/central" => "america/chicago".to_owned(),
        "us/mountain" => "america/denver".to_owned(),
        "us/pacific" => "america/los_angeles".to_owned(),
        "asia/calcutta" => "asia/kolkata".to_owned(),
        "asia/saigon" => "asia/ho_chi_minh".to_owned(),
        "europe/kiev" => "europe/kyiv".to_owned(),
        "etc/utc" | "gmt" | "etc/gmt" => "utc".to_owned(),
        other => other.to_owned(),
    }
}

fn is_valid_bcp47_tag(tag: &str) -> bool {
    let parts: Vec<&str> = tag.split('-').collect();
    if parts.is_empty() || parts.len() > 4 {
        return false;
    }
    let lang = parts[0];
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    parts[1..].iter().all(|sub| {
        (2..=8).contains(&sub.len()) && sub.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn extract_locale_region(locale: &str) -> Option<String> {
    for sub in locale.split('-').skip(1) {
        if sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Some(sub.to_ascii_uppercase());
        }
    }
    None
}

fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const EARTH_RADIUS_KM: f64 = 6_371.0;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let a = (d_lat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (d_lon / 2.0).sin().powi(2);
    let c = 2.0 * a.sqrt().atan2((1.0 - a).max(0.0).sqrt());
    EARTH_RADIUS_KM * c
}

pub(crate) fn audit_locale_and_geo(
    spec: &FingerprintProfileSpec,
    exit_ip_geo: Option<&ExitGeoHint>,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    let lg = &spec.locale_geo;
    let tz = lg.timezone.trim();
    if !is_valid_iana_timezone(tz) {
        push_finding(
            findings,
            "FP_TIMEZONE_INVALID",
            AuditSeverity::Error,
            "locale_geo.timezone",
            format!("Timezone '{}' is not a valid IANA timezone identifier.", lg.timezone),
            "Set locale_geo.timezone to a valid IANA zone such as 'America/New_York' or 'Europe/London'.",
        );
    } else if matches!(tz, "UTC" | "GMT" | "Etc/UTC" | "Etc/GMT") {
        push_finding(
            findings,
            "FP_TIMEZONE_GENERIC_UTC",
            AuditSeverity::Warning,
            "locale_geo.timezone",
            format!("Timezone '{tz}' is commonly associated with cloud/datacenter headless instances."),
            "Use a regional IANA timezone matching the proxy exit city (e.g. 'Europe/London' or 'America/New_York').",
        );
    }

    if !is_valid_bcp47_tag(lg.locale.trim()) {
        push_finding(
            findings,
            "FP_LOCALE_INVALID",
            AuditSeverity::Error,
            "locale_geo.locale",
            format!("Locale '{}' is not a valid BCP-47 language tag.", lg.locale),
            "Set locale_geo.locale to a valid BCP-47 tag such as 'en-US' or 'ja-JP'.",
        );
    }

    if lg.languages.is_empty() {
        push_finding(
            findings,
            "FP_LANGUAGES_EMPTY",
            AuditSeverity::Error,
            "locale_geo.languages",
            "navigator.languages cannot be empty.",
            "Populate locale_geo.languages with at least [locale, primary_language].",
        );
    } else if !lg.languages[0].eq_ignore_ascii_case(lg.locale.trim()) {
        push_finding(
            findings,
            "FP_LOCALE_LANGUAGES_MISMATCH",
            AuditSeverity::Error,
            "locale_geo.languages",
            format!("Primary navigator.languages[0]='{}' does not match locale='{}'.", lg.languages[0], lg.locale),
            "Set locale_geo.languages[0] equal to locale_geo.locale.",
        );
    }

    let al = lg.accept_language.trim();
    let al_primary = al.split(',').next().unwrap_or("").split(';').next().unwrap_or("").trim();
    if al.is_empty() || al.chars().any(char::is_control) || !al_primary.eq_ignore_ascii_case(lg.locale.trim()) {
        push_finding(
            findings,
            "FP_ACCEPT_LANGUAGE_MISMATCH",
            AuditSeverity::Error,
            "locale_geo.accept_language",
            format!("Accept-Language primary tag '{al_primary}' does not match locale='{}'.", lg.locale),
            format!("Start accept_language with '{}', e.g. '{},en;q=0.9'.", lg.locale, lg.locale),
        );
    }

    match (lg.latitude, lg.longitude) {
        (Some(lat), Some(lon)) => {
            if !lat.is_finite() || !(-90.0..=90.0).contains(&lat)
                || !lon.is_finite() || !(-180.0..=180.0).contains(&lon)
            {
                push_finding(
                    findings,
                    "FP_GEOLOCATION_OUT_OF_RANGE",
                    AuditSeverity::Error,
                    "locale_geo.latitude",
                    format!("Geolocation coordinates ({lat}, {lon}) are outside [-90,90] / [-180,180]."),
                    "Provide valid WGS-84 coordinates or leave latitude/longitude as None.",
                );
            }
        }
        (None, None) => {}
        _ => push_finding(
            findings,
            "FP_GEOLOCATION_PARTIAL",
            AuditSeverity::Error,
            "locale_geo.latitude",
            "Only one of latitude/longitude is set; both must be specified together.",
            "Provide both latitude and longitude or clear both to None.",
        ),
    }
    if let Some(acc) = lg.accuracy_meters
        && (!acc.is_finite() || acc <= 0.0)
    {
        push_finding(
            findings,
            "FP_GEOLOCATION_INVALID_ACCURACY",
            AuditSeverity::Warning,
            "locale_geo.accuracy_meters",
            format!("accuracy_meters={acc} must be finite and positive."),
            "Use a realistic accuracy such as 25.0..=100.0 meters.",
        );
    }

    if let Some(hint) = exit_ip_geo {
        if let Some(ref hint_tz) = hint.timezone
            && !hint_tz.trim().is_empty()
            && canonicalize_timezone(hint_tz) != canonicalize_timezone(tz)
        {
            push_finding(
                findings,
                "FP_EXIT_TIMEZONE_MISMATCH",
                AuditSeverity::Error,
                "locale_geo.timezone",
                format!("Configured timezone '{}' mismatches proxy exit-IP timezone '{}'.", lg.timezone, hint_tz),
                format!("Sync locale_geo.timezone to '{hint_tz}' or enable auto_from_proxy."),
            );
        }

        if let Some(ref hint_loc) = hint.locale
            && !hint_loc.trim().is_empty()
        {
            let hint_lang = hint_loc.split('-').next().unwrap_or("");
            let spec_lang = lg.locale.split('-').next().unwrap_or("");
            let hint_reg = extract_locale_region(hint_loc);
            let spec_reg = extract_locale_region(&lg.locale);
            let region_disagrees = hint_reg.is_some() && spec_reg.is_some() && hint_reg != spec_reg;
            if !hint_lang.eq_ignore_ascii_case(spec_lang) || region_disagrees {
                push_finding(
                    findings,
                    "FP_EXIT_LOCALE_MISMATCH",
                    AuditSeverity::Warning,
                    "locale_geo.locale",
                    format!("Configured locale '{}' disagrees with proxy exit-IP suggested locale '{}'.", lg.locale, hint_loc),
                    format!("Align locale/languages/accept_language with '{hint_loc}'."),
                );
            }
        } else if let Some(ref cc) = hint.country_code
            && let Some(spec_reg) = extract_locale_region(&lg.locale)
            && !cc.trim().is_empty()
            && !spec_reg.eq_ignore_ascii_case(cc.trim())
        {
            push_finding(
                findings,
                "FP_EXIT_COUNTRY_LOCALE_MISMATCH",
                AuditSeverity::Warning,
                "locale_geo.locale",
                format!("Locale region '{spec_reg}' disagrees with proxy exit-IP country '{}'.", cc.trim().to_ascii_uppercase()),
                "Align locale region with the exit IP country when strict regional consistency is required.",
            );
        }

        if let (Some(lat1), Some(lon1), Some(lat2), Some(lon2)) =
            (lg.latitude, lg.longitude, hint.latitude, hint.longitude)
            && lat1.is_finite() && lon1.is_finite() && lat2.is_finite() && lon2.is_finite()
        {
            let dist_km = haversine_km(lat1, lon1, lat2, lon2);
            if dist_km > 500.0 {
                push_finding(
                    findings,
                    "FP_EXIT_GEO_DISTANCE_MISMATCH",
                    AuditSeverity::Error,
                    "locale_geo.latitude",
                    format!("Configured geolocation is {:.0} km away from proxy exit-IP location (> 500 km).", dist_km),
                    "Sync latitude/longitude to the proxy exit city or clear geolocation override.",
                );
            }
        }
    }
}

pub(crate) fn audit_proxy_and_webrtc(
    spec: &FingerprintProfileSpec,
    findings: &mut Vec<FingerprintAuditFinding>,
) {
    if let Err(err) = validate_account_proxy_spec(&spec.proxy) {
        push_finding(
            findings,
            err.code(),
            AuditSeverity::Critical,
            "proxy",
            err.to_string(),
            "Fix proxy host/port/protocol, store credentials via vault credential_ref, and enforce remote_dns=true & fail_closed=true.",
        );
    }

    if spec.proxy.is_proxied() && spec.webrtc_mode == WebRtcPolicyMode::ReplacePublicIp {
        push_finding(
            findings,
            "FP_WEBRTC_PROXY_LEAK_RISK",
            AuditSeverity::Error,
            "webrtc_mode",
            "Proxy is enabled while webrtc_mode=replace_public_ip still allows direct non-proxied UDP/STUN probes.",
            "Set webrtc_mode to disable_non_proxied_udp (recommended) or disabled.",
        );
    }
}
