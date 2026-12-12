//! Runtime CDP override command builder and deterministic V8 early-injection stealth script
//! generator shared identically by `apps/browser-engine` (CEF) and `crates/bot-browser` (CDP).

use serde::Serialize;
use serde_json::{Value, json};

use crate::fingerprint::{
    FingerprintProfileSpec, NoiseMode, OsFamily, WebRtcPolicyMode, derive_domain_seed,
    derive_stable_media_device_id, derive_sub_seed_hex,
};
use crate::fingerprint_stealth_js::STEALTH_BOOTSTRAP_TEMPLATE;

/// Single internal DevTools Protocol command to execute on tab creation or profile hot-update.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CdpOverrideCommand {
    pub method: &'static str,
    pub params: Value,
}

/// Generates the complete internal CDP override sequence for both CEF and Chrome CDP backends.
///
/// Covers User-Agent + `Sec-CH-UA` Client Hints metadata, timezone, locale, optional geolocation,
/// hardware concurrency, touch emulation, and clean `Accept-Language` HTTP header alignment.
pub fn build_fingerprint_cdp_commands(spec: &FingerprintProfileSpec) -> Vec<CdpOverrideCommand> {
    let mut cmds = Vec::with_capacity(7);

    cmds.push(CdpOverrideCommand {
        method: "Emulation.setUserAgentOverride",
        params: json!({
            "userAgent": spec.user_agent,
            "acceptLanguage": spec.locale_geo.accept_language,
            "platform": spec.platform,
            "userAgentMetadata": spec.client_hints.to_cdp_json(),
        }),
    });

    if !spec.locale_geo.timezone.trim().is_empty() {
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setTimezoneOverride",
            params: json!({
                "timezoneId": spec.locale_geo.timezone,
            }),
        });
    }

    if !spec.locale_geo.locale.trim().is_empty() {
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setLocaleOverride",
            params: json!({
                "locale": spec.locale_geo.locale,
            }),
        });
    }

    if let (Some(lat), Some(lon)) = (spec.locale_geo.latitude, spec.locale_geo.longitude)
        && lat.is_finite()
        && lon.is_finite()
    {
        let accuracy = spec
            .locale_geo
            .accuracy_meters
            .filter(|a| a.is_finite() && *a > 0.0)
            .unwrap_or(50.0);
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setGeolocationOverride",
            params: json!({
                "latitude": lat,
                "longitude": lon,
                "accuracy": accuracy,
            }),
        });
    }

    if spec.hardware.hardware_concurrency > 0 {
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setHardwareConcurrencyOverride",
            params: json!({
                "hardwareConcurrency": spec.hardware.hardware_concurrency,
            }),
        });
    }

    let touch_enabled = spec.hardware.max_touch_points > 0 || spec.client_hints.mobile;
    if touch_enabled {
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setTouchEmulationEnabled",
            params: json!({
                "enabled": true,
                "maxTouchPoints": spec.hardware.max_touch_points.max(1),
            }),
        });
    } else {
        cmds.push(CdpOverrideCommand {
            method: "Emulation.setTouchEmulationEnabled",
            params: json!({
                "enabled": false,
            }),
        });
    }

    if !spec.locale_geo.accept_language.trim().is_empty() {
        cmds.push(CdpOverrideCommand {
            method: "Network.setExtraHTTPHeaders",
            params: json!({
                "headers": {
                    "Accept-Language": spec.locale_geo.accept_language,
                },
            }),
        });
    }

    cmds
}

/// Builds a self-contained, strict-mode-safe, idempotent V8 early-injection stealth IIFE
/// parameterized deterministically from `spec` and its domain-separated SHA-256 sub-seeds.
pub fn build_fingerprint_stealth_js(spec: &FingerprintProfileSpec) -> String {
    let guard_hex = derive_sub_seed_hex(&spec.noise_seed_hex, "js.guard");
    let guard_sym = format!("g:{}", &guard_hex[..16]);

    let (default_vw, default_vh) = spec.screen.default_viewport();
    let vendor = match spec.os_family {
        OsFamily::Ios => "Apple Computer, Inc.",
        _ => "Google Inc.",
    };
    let languages = if spec.locale_geo.languages.is_empty() {
        vec![spec.locale_geo.locale.clone()]
    } else {
        spec.locale_geo.languages.clone()
    };

    let seeds = json!({
        "canvas": (derive_domain_seed(&spec.noise_seed_hex, "canvas") & 0xffff_ffff) as u32,
        "webgl": (derive_domain_seed(&spec.noise_seed_hex, "webgl") & 0xffff_ffff) as u32,
        "audio": (derive_domain_seed(&spec.noise_seed_hex, "audio") & 0xffff_ffff) as u32,
        "rects": (derive_domain_seed(&spec.noise_seed_hex, "client_rects") & 0xffff_ffff) as u32,
        "font": (derive_domain_seed(&spec.noise_seed_hex, "fonts") & 0xffff_ffff) as u32,
    });

    let media = build_media_devices_json(spec);

    let cfg = json!({
        "guardSym": guard_sym,
        "platform": spec.platform,
        "hw": spec.hardware.hardware_concurrency,
        "mem": spec.hardware.device_memory_gb,
        "touch": spec.hardware.max_touch_points,
        "locale": spec.locale_geo.locale,
        "languages": languages,
        "vendor": vendor,
        "uaFullVersion": format!("{}.0.0.0", spec.chromium_major),
        "ch": spec.client_hints.to_cdp_json(),
        "scr": {
            "w": spec.screen.width,
            "h": spec.screen.height,
            "aw": spec.screen.avail_width,
            "ah": spec.screen.avail_height,
            "ax": spec.screen.avail_x,
            "ay": spec.screen.avail_y,
            "dpr": spec.screen.device_scale_factor,
            "cd": spec.screen.color_depth,
            "cti": spec.screen.chrome_top_inset,
            "csi": spec.screen.chrome_side_inset,
            "wx": spec.screen.window_x,
            "wy": spec.screen.window_y,
            "vw": default_vw,
            "vh": default_vh,
        },
        "gl": {
            "v": spec.webgl.vendor,
            "r": spec.webgl.renderer,
            "uv": spec.webgl.unmasked_vendor,
            "ur": spec.webgl.unmasked_renderer,
            "mts": spec.webgl.max_texture_size,
            "noise": spec.webgl.noise_mode == NoiseMode::ConsistentNoise,
        },
        "canvasNoise": spec.canvas_mode == NoiseMode::ConsistentNoise,
        "audioNoise": spec.audio_mode == NoiseMode::ConsistentNoise,
        "rectsNoise": spec.client_rects_mode == NoiseMode::ConsistentNoise,
        "fontNoise": spec.fonts.measure_noise == NoiseMode::ConsistentNoise,
        "disableWebRtc": spec.webrtc_mode == WebRtcPolicyMode::Disabled,
        "seeds": seeds,
        "media": media,
    });

    let cfg_json = escape_json_for_js_embed(&cfg.to_string());
    STEALTH_BOOTSTRAP_TEMPLATE.replace("__CONFIG_JSON__", &cfg_json)
}

fn build_media_devices_json(spec: &FingerprintProfileSpec) -> Vec<Value> {
    let mut devices = Vec::new();
    let audio_group = derive_sub_seed_hex(&spec.noise_seed_hex, "media.group.audio");
    let video_group = derive_sub_seed_hex(&spec.noise_seed_hex, "media.group.video");
    let expose = spec.media_devices.expose_labels;

    for idx in 0..spec.media_devices.audio_inputs {
        let label = if expose {
            if idx == 0 {
                "Default - Built-in Microphone".to_owned()
            } else {
                format!("Microphone {}", idx + 1)
            }
        } else {
            String::new()
        };
        devices.push(json!({
            "deviceId": derive_stable_media_device_id(&spec.noise_seed_hex, "audioinput", u32::from(idx)),
            "kind": "audioinput",
            "label": label,
            "groupId": audio_group,
        }));
    }

    for idx in 0..spec.media_devices.audio_outputs {
        let label = if expose {
            if idx == 0 {
                "Default - Built-in Output".to_owned()
            } else {
                format!("Speaker {}", idx + 1)
            }
        } else {
            String::new()
        };
        devices.push(json!({
            "deviceId": derive_stable_media_device_id(&spec.noise_seed_hex, "audiooutput", u32::from(idx)),
            "kind": "audiooutput",
            "label": label,
            "groupId": audio_group,
        }));
    }

    for idx in 0..spec.media_devices.video_inputs {
        let label = if expose {
            match spec.os_family {
                OsFamily::MacOs | OsFamily::Ios => "FaceTime HD Camera".to_owned(),
                _ => format!("Integrated Webcam {}", idx + 1),
            }
        } else {
            String::new()
        };
        devices.push(json!({
            "deviceId": derive_stable_media_device_id(&spec.noise_seed_hex, "videoinput", u32::from(idx)),
            "kind": "videoinput",
            "label": label,
            "groupId": video_group,
        }));
    }

    devices
}

/// Escapes `<` and JS line/paragraph separators (`U+2028`, `U+2029`) so embedded JSON is safe
/// inside both V8 `ExecuteJavaScript` and HTML `<script>` contexts.
fn escape_json_for_js_embed(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    out
}
