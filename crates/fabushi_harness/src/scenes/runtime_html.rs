//! Runtime HTML preparation, version-agnostic offline Three.js r180 + addons vendor URL
//! rewriting, video-stage HTML wrapper, and injection of the unified Fabushi Scene Host &
//! Auto-Tour bridge (`window.__FABUSHI_SCENE_HOST__`).

use serde::{Deserialize, Serialize};

use super::tour_bridge::{
    SceneHostBridgeConfig, build_runtime_preload_shim_script, build_scene_host_bridge_script,
};

/// Determines whether wheel/scroll gestures over the live WebView stage switch vertical
/// Douyin items (`Browse`) or pass straight into the interactive scene (`Explore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SceneInteractionMode {
    /// Default Douyin-style swipe/scroll browsing: vertical wheel & Up/Down keys switch items.
    #[default]
    Browse,
    /// Full interactive exploration: drag/wheel/keyboard pass straight through to the scene.
    Explore,
}

impl SceneInteractionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Browse => "browse",
            Self::Explore => "explore",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("explore") {
            Self::Explore
        } else {
            Self::Browse
        }
    }
}

fn escape_html_attr(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Finds the byte offset of the first ASCII-case-insensitive occurrence of `needle` in `haystack`.
pub(super) fn find_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len()).find(|&idx| h[idx..idx + n.len()].eq_ignore_ascii_case(n))
}

/// Finds the byte offset of the last ASCII-case-insensitive occurrence of `needle` in `haystack`.
pub(super) fn rfind_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len())
        .rev()
        .find(|&idx| h[idx..idx + n.len()].eq_ignore_ascii_case(n))
}

fn is_version_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
}

/// Returns `true` when byte `pos` in `bytes` is a clean URL boundary (not preceded by a path token
/// such as `/s/<token>`), preventing double-rewriting already-scoped loopback vendor URLs.
fn is_unscoped_url_start(bytes: &[u8], pos: usize) -> bool {
    if pos == 0 {
        return true;
    }
    let prev = bytes[pos - 1];
    !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'-' | b'/' | b'.'))
}

/// Rewrites ANY version of Three.js CDN URLs (`cdn.jsdelivr.net/npm/three@<ver>/...`,
/// `unpkg.com/three@<ver>/...`, `esm.sh/three@<ver>`) AND canonical `/vendor/three@0.180.0/...`
/// paths (module, core, and `examples/jsm/` addons) to the capability-scoped loopback vendor
/// prefix derived from `vendor_three_url`.
pub fn rewrite_threejs_vendor_urls(raw: &str, vendor_three_url: &str) -> String {
    let trimmed = vendor_three_url.trim();
    if trimmed.is_empty() {
        return raw.to_string();
    }
    let Some((vendor_dir, _)) = trimmed.rsplit_once('/') else {
        return raw.to_string();
    };
    let vendor_core_url = format!("{vendor_dir}/three.core.min.js");
    let vendor_addons_prefix = format!("{vendor_dir}/examples/jsm/");
    let vendor_examples_prefix = format!("{vendor_dir}/examples/");

    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len() + 64);
    let mut i = 0usize;

    while i < bytes.len() {
        let rest = &raw[i..];

        // 1. Version-agnostic jsDelivr / unpkg Three.js module, core, and examples/jsm URLs.
        let cdn_prefix_len = if rest.starts_with("https://cdn.jsdelivr.net/npm/three@") {
            Some("https://cdn.jsdelivr.net/npm/three@".len())
        } else if rest.starts_with("https://unpkg.com/three@") {
            Some("https://unpkg.com/three@".len())
        } else {
            None
        };
        if let Some(plen) = cdn_prefix_len {
            let mut v_end = i + plen;
            while v_end < bytes.len() && is_version_byte(bytes[v_end]) {
                v_end += 1;
            }
            if v_end > i + plen {
                let after_ver = &raw[v_end..];
                let matched = [
                    ("/build/three.module.min.js", trimmed),
                    ("/build/three.module.js", trimmed),
                    ("/build/three.core.min.js", vendor_core_url.as_str()),
                    ("/build/three.core.js", vendor_core_url.as_str()),
                    ("/examples/jsm/", vendor_addons_prefix.as_str()),
                    ("/examples/", vendor_examples_prefix.as_str()),
                ]
                .into_iter()
                .find(|(suffix, _)| after_ver.starts_with(suffix));
                if let Some((suffix, replacement)) = matched {
                    out.push_str(replacement);
                    i = v_end + suffix.len();
                    continue;
                }
            }
        }

        // 2. Exact quoted esm.sh root imports (`"https://esm.sh/three@<ver>"`).
        if (bytes[i] == b'"' || bytes[i] == b'\'') && rest[1..].starts_with("https://esm.sh/three@")
        {
            let quote = bytes[i] as char;
            let v_start = i + 1 + "https://esm.sh/three@".len();
            let mut v_end = v_start;
            while v_end < bytes.len() && is_version_byte(bytes[v_end]) {
                v_end += 1;
            }
            if v_end > v_start && v_end < bytes.len() && bytes[v_end] == bytes[i] {
                out.push(quote);
                out.push_str(trimmed);
                out.push(quote);
                i = v_end + 1;
                continue;
            }
        }

        // 3. Canonical unscoped `/vendor/three@0.180.0/...` & legacy `/api/v1/fabushi/scenes/vendor/...`.
        if bytes[i] == b'/' && is_unscoped_url_start(bytes, i) {
            let matched = [
                ("/vendor/three@0.180.0/build/three.module.min.js", trimmed),
                ("/vendor/three@0.180.0/build/three.module.js", trimmed),
                ("/vendor/three@0.180.0/three.module.min.js", trimmed),
                ("/vendor/three@0.180.0/three.module.js", trimmed),
                (
                    "/vendor/three@0.180.0/build/three.core.min.js",
                    vendor_core_url.as_str(),
                ),
                (
                    "/vendor/three@0.180.0/build/three.core.js",
                    vendor_core_url.as_str(),
                ),
                (
                    "/vendor/three@0.180.0/three.core.min.js",
                    vendor_core_url.as_str(),
                ),
                (
                    "/vendor/three@0.180.0/three.core.js",
                    vendor_core_url.as_str(),
                ),
                (
                    "/vendor/three@0.180.0/examples/jsm/",
                    vendor_addons_prefix.as_str(),
                ),
                (
                    "/vendor/three@0.180.0/addons/",
                    vendor_addons_prefix.as_str(),
                ),
                ("/api/v1/fabushi/scenes/vendor/three.module.min.js", trimmed),
                ("/api/v1/fabushi/scenes/vendor/three.module.js", trimmed),
                (
                    "/api/v1/fabushi/scenes/vendor/three.core.min.js",
                    vendor_core_url.as_str(),
                ),
                (
                    "/api/v1/fabushi/scenes/vendor/three.core.js",
                    vendor_core_url.as_str(),
                ),
            ]
            .into_iter()
            .find(|(prefix, _)| rest.starts_with(prefix));

            if let Some((prefix, replacement)) = matched {
                out.push_str(replacement);
                i += prefix.len();
                continue;
            }
        }

        // Advance cleanly by one UTF-8 character.
        let ch = rest.chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Prepares an HTML scene or `.fapp` entrypoint for sandboxed loopback execution:
/// 1. Rewrites all Three.js CDN/canonical vendor URLs (module, core, and `examples/jsm/*`) to the
///    capability-scoped loopback vendor route.
/// 2. Injects the early `AudioContext`/RAF preload shim (and any optional `head_inject` script such
///    as `.fapp` `__FABUSHI_ASSET_URL__`/`__FABUSHI_HOST_BRIDGE__`) before `</head>`.
/// 3. Injects the unified Auto-Tour Detection & Seamless Interactive Takeover bridge
///    (`window.__FABUSHI_SCENE_HOST__`) before `</body>` / `</html>`.
pub fn prepare_scene_html_with_options(
    raw_html: &str,
    vendor_three_url: &str,
    head_inject: Option<&str>,
    bridge_cfg: &SceneHostBridgeConfig<'_>,
) -> String {
    let mut html = rewrite_threejs_vendor_urls(raw_html, vendor_three_url);
    let preload_shim = build_runtime_preload_shim_script();

    let mut head_payload = String::new();
    if let Some(extra) = head_inject.filter(|s| !s.trim().is_empty()) {
        head_payload.push_str(extra);
        head_payload.push('\n');
    }
    head_payload.push_str(preload_shim);

    let mut preload_inserted_in_head = false;
    if let Some(idx) = find_ascii_ignore_case(&html, "</head>") {
        html.insert_str(idx, &head_payload);
        preload_inserted_in_head = true;
    } else if let Some(extra) = head_inject.filter(|s| !s.trim().is_empty()) {
        if let Some(idx) = find_ascii_ignore_case(&html, "<body") {
            html.insert_str(idx, &head_payload);
            preload_inserted_in_head = true;
        } else {
            let mut combined = String::with_capacity(extra.len() + preload_shim.len() + html.len() + 2);
            combined.push_str(&head_payload);
            combined.push('\n');
            combined.push_str(&html);
            html = combined;
            preload_inserted_in_head = true;
        }
    }

    let mut tail_bridge = String::new();
    if !preload_inserted_in_head {
        tail_bridge.push_str(preload_shim);
        tail_bridge.push('\n');
    }
    tail_bridge.push_str(&build_scene_host_bridge_script(bridge_cfg));

    if let Some(idx) = rfind_ascii_ignore_case(&html, "</body>") {
        html.insert_str(idx, &tail_bridge);
    } else if let Some(idx) = rfind_ascii_ignore_case(&html, "</html>") {
        html.insert_str(idx, &tail_bridge);
    } else {
        html.push_str(&tail_bridge);
    }
    html
}

/// Rewrites known external/relative Three.js module, core, and addon URLs to the local
/// capability-scoped loopback vendor bundle, and injects the non-invasive
/// `window.__FABUSHI_SCENE_HOST__` bridge for vertical swipe gestures, auto-tour playback,
/// seamless canvas takeover, readiness telemetry, and cross-platform command dispatch.
pub fn prepare_scene_html_for_runtime(
    raw_html: &str,
    vendor_three_url: &str,
    events_url: &str,
    scene_slug: &str,
    autoplay: bool,
    interaction_mode: SceneInteractionMode,
) -> String {
    prepare_scene_html_with_options(
        raw_html,
        vendor_three_url,
        None,
        &SceneHostBridgeConfig {
            scene_slug,
            events_url,
            autoplay_tour: autoplay,
            interaction_mode,
            tour_hint: None,
        },
    )
}

/// Renders a clean full-bleed dark HTML5 `<video>` wrapper for scenes that also provide an MP4
/// showcase render, sharing the exact same Douyin vertical swipe & diagnostics bridge.
pub fn render_video_stage_html(
    video_url: &str,
    poster_url: Option<&str>,
    title: &str,
    events_url: &str,
    scene_slug: &str,
) -> String {
    let safe_video = escape_html_attr(video_url);
    let safe_title = escape_html_attr(title);
    let poster_attr = poster_url
        .map(|p| format!(r#" poster="{}""#, escape_html_attr(p)))
        .unwrap_or_default();
    let base = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{safe_title}</title>
<style>
  html,body{{margin:0;padding:0;width:100%;height:100%;background:#05060b;overflow:hidden;font-family:-apple-system,BlinkMacSystemFont,sans-serif;color:#eef2ff}}
  #wrap{{position:fixed;inset:0;display:flex;align-items:center;justify-content:center;background:#05060b}}
  video{{width:100%;height:100%;object-fit:contain;display:block;outline:none;background:#000}}
  #fallback{{position:absolute;bottom:18px;left:50%;transform:translateX(-50%);padding:8px 14px;border-radius:999px;background:rgba(12,14,22,.82);border:1px solid rgba(255,255,255,.16);font-size:12px;color:#cbd5f5;display:none;white-space:nowrap}}
</style>
</head>
<body>
<div id="wrap">
  <video id="v" src="{safe_video}"{poster_attr} autoplay loop playsinline controls></video>
  <div id="fallback">视频流加载失败，可切换回「实时代码场景」本地渲染</div>
</div>
<script>
  const v = document.getElementById('v');
  const fb = document.getElementById('fallback');
  v.addEventListener('error', () => {{ fb.style.display = 'block'; }});
  v.play().catch(() => {{ v.muted = true; v.play().catch(() => {{}}); }});
</script>
</body>
</html>"#
    );
    prepare_scene_html_for_runtime(
        &base,
        "",
        events_url,
        scene_slug,
        true,
        SceneInteractionMode::Browse,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_rewrites_any_three_version_addons_and_canonical_vendor_without_double_prefix() {
        let sample = concat!(
            "<!doctype html><HTML><HEAD>",
            r#"<script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js","three/addons/":"https://cdn.jsdelivr.net/npm/three@0.174.0/examples/jsm/","three-core":"https://unpkg.com/three@0.187.0/build/three.core.min.js","offline-mod":"/vendor/three@0.180.0/build/three.module.js","offline-addons":"/vendor/three@0.180.0/examples/jsm/","already":"/s/tok/vendor/three@0.180.0/three.module.js"}}</script>"#,
            "</HEAD><BODY><canvas id='c'></canvas></BODY></HTML>"
        );
        let out = prepare_scene_html_for_runtime(
            sample,
            "/s/tok/vendor/three@0.180.0/three.module.js",
            "/s/tok/events",
            "world-slices-xl",
            true,
            SceneInteractionMode::Browse,
        );
        assert!(out.contains(r#""three":"/s/tok/vendor/three@0.180.0/three.module.js""#));
        assert!(out.contains(r#""three/addons/":"/s/tok/vendor/three@0.180.0/examples/jsm/""#));
        assert!(out.contains(r#""three-core":"/s/tok/vendor/three@0.180.0/three.core.min.js""#));
        assert!(out.contains(r#""offline-mod":"/s/tok/vendor/three@0.180.0/three.module.js""#));
        assert!(out.contains(r#""offline-addons":"/s/tok/vendor/three@0.180.0/examples/jsm/""#));
        assert!(out.contains(r#""already":"/s/tok/vendor/three@0.180.0/three.module.js""#));
        assert!(!out.contains("/s/tok/s/tok/"));
        assert!(!out.contains("cdn.jsdelivr.net/npm/three@"));
        assert!(!out.contains("unpkg.com/three@"));
        assert!(out.contains("window.__FABUSHI_RUNTIME_SHIM__"));
        assert!(out.contains("window.__FABUSHI_SCENE_HOST__"));
        assert!(out.contains("fabushi:scene-command"));
        assert!(out.contains("unhandledrejection"));
        assert!(out.contains("webglcontextlost"));

        let shim_pos = out.find("window.__FABUSHI_RUNTIME_SHIM__").unwrap();
        let head_close_pos = out.find("</HEAD>").unwrap();
        assert!(shim_pos < head_close_pos);

        let script_pos = out.find("window.__FABUSHI_SCENE_HOST__").unwrap();
        let body_close_pos = out.rfind("</BODY>").unwrap();
        assert!(script_pos < body_close_pos);
    }

    #[test]
    fn prepare_falls_back_to_html_close_or_append_when_body_absent() {
        let html_only = "<!doctype html><html><canvas></canvas></HTML>";
        let out1 = prepare_scene_html_for_runtime(
            html_only,
            "/s/tok/vendor/three@0.180.0/three.module.js",
            "/s/tok/events",
            "frag",
            false,
            SceneInteractionMode::Explore,
        );
        assert!(out1.find("window.__FABUSHI_SCENE_HOST__").unwrap() < out1.rfind("</HTML>").unwrap());

        let bare = "<canvas id='c'></canvas>";
        let out2 = prepare_scene_html_for_runtime(
            bare,
            "",
            "/s/tok/events",
            "bare",
            true,
            SceneInteractionMode::Browse,
        );
        assert!(out2.starts_with(bare));
        assert!(out2.contains("window.__FABUSHI_SCENE_HOST__"));
    }

    #[test]
    fn video_stage_html_escapes_and_injects_bridge() {
        let out = render_video_stage_html(
            "https://example.com/demo.mp4",
            Some("https://example.com/poster.jpg"),
            "Wave Garden <4:5>",
            "/s/tok/events",
            "wave-garden",
        );
        assert!(out.contains(r#"src="https://example.com/demo.mp4""#));
        assert!(out.contains(r#"poster="https://example.com/poster.jpg""#));
        assert!(out.contains("Wave Garden &lt;4:5&gt;"));
        assert!(out.contains("window.__FABUSHI_SCENE_HOST__"));
    }
}

