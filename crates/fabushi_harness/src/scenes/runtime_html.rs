//! Runtime HTML preparation, fast-path offline Three.js r180 + addons vendor URL rewriting,
//! video-stage HTML wrapper, and single-pass injection of the preload shim + unified Fabushi
//! Scene Host & Auto-Tour bridge (`window.__FABUSHI_SCENE_HOST__`).

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::apps::package::sha256_hex;

use super::tour_bridge::{
    SceneDprMode, SceneHostBridgeConfig, build_runtime_preload_shim_script_with_aot,
    build_scene_host_bridge_script,
};

/// Exact 32-byte ASCII sentinel substituted for the 128-bit hex loopback token when persisting
/// prepared HTML / rewritten JS to L2 disk cache, patched back in-place in O(K) nanoseconds.
pub(super) const PREPARED_TOKEN_PLACEHOLDER: &str = "FABUSHITOKEN00000000000000000000";
const PREPARED_PIPELINE_EPOCH: &str = "fprep-v3";

/// Returns the default version-salted runtime cache epoch tied to the WebGL2 Governor & shim.
pub(super) fn default_runtime_cache_epoch() -> String {
    format!("{PREPARED_PIPELINE_EPOCH}:{}", super::WEBGL_GOVERNOR_CACHE_EPOCH)
}

/// Returns a compact 8-hex digest of `epoch` for strong ETag epoch salting.
pub(super) fn epoch_etag_tag(epoch: &str) -> String {
    let full = sha256_hex(epoch.as_bytes());
    full[..8].to_string()
}

/// Returns `true` when `token` matches the 32-byte ASCII hex CSPRNG loopback token format.
pub(super) fn is_patchable_session_token(token: &str) -> bool {
    token.len() == PREPARED_TOKEN_PLACEHOLDER.len()
        && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Finds every byte offset of [`PREPARED_TOKEN_PLACEHOLDER`] inside `haystack`.
pub(super) fn find_placeholder_offsets(haystack: &str) -> Vec<u32> {
    let mut offsets = Vec::with_capacity(8);
    let mut cursor = 0usize;
    while let Some(rel) = haystack[cursor..].find(PREPARED_TOKEN_PLACEHOLDER) {
        let pos = cursor + rel;
        if let Ok(off) = u32::try_from(pos) {
            offsets.push(off);
        }
        cursor = pos + PREPARED_TOKEN_PLACEHOLDER.len();
    }
    offsets
}

/// Patches every recorded placeholder slot in `buf` with `session_token` in-place (O(K) ns).
/// Returns `false` fail-closed if any offset is out of bounds or does not match the placeholder.
pub(super) fn patch_token_offsets_in_place(
    buf: &mut [u8],
    offsets: &[u32],
    session_token: &str,
) -> bool {
    if !is_patchable_session_token(session_token) {
        return false;
    }
    let needle = PREPARED_TOKEN_PLACEHOLDER.as_bytes();
    let tok_bytes = session_token.as_bytes();
    for &off in offsets {
        let start = off as usize;
        let end = start.saturating_add(needle.len());
        if end > buf.len() || &buf[start..end] != needle {
            return false;
        }
    }
    for &off in offsets {
        let start = off as usize;
        buf[start..start + tok_bytes.len()].copy_from_slice(tok_bytes);
    }
    true
}

/// Determines whether wheel/scroll gestures over the live WebView stage switch vertical
/// Douyin items (`Browse`) or pass straight into the interactive scene (`Explore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SceneInteractionMode {
    /// Default Douyin-style swipe/scroll browsing: vertical wheel switches items.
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
    let first_lo = n[0].to_ascii_lowercase();
    let first_hi = n[0].to_ascii_uppercase();
    let end = h.len() - n.len();
    let mut i = 0usize;
    while i <= end {
        let b = h[i];
        if (b == first_lo || b == first_hi) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Finds the byte offset immediately after `<head>` or `<head ...>` so preload shims execute
/// prior to any `<script>` inside `<head>`.
fn find_head_open_end(haystack: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = find_ascii_ignore_case(&haystack[from..], "<head") {
        let idx = from + rel;
        let after = idx + 5;
        if after < bytes.len()
            && (bytes[after] == b'>' || bytes[after].is_ascii_whitespace() || bytes[after] == b'/')
        {
            if let Some(gt_rel) = haystack[after..].find('>') {
                return Some(after + gt_rel + 1);
            }
            return None;
        }
        from = after;
    }
    None
}

/// Finds the byte offset of the last ASCII-case-insensitive occurrence of `needle` in `haystack`.
pub(super) fn rfind_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    let first_lo = n[0].to_ascii_lowercase();
    let first_hi = n[0].to_ascii_uppercase();
    let mut i = h.len() - n.len();
    loop {
        let b = h[i];
        if (b == first_lo || b == first_hi) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    None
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

/// Zero-copy fast-path Three.js vendor URL rewriter using substring jumps instead of char-by-char
/// scanning. Returns `Cow::Borrowed` immediately when no Three.js CDN/vendor URLs exist.
pub fn rewrite_threejs_vendor_urls_cow<'a>(raw: &'a str, vendor_three_url: &str) -> Cow<'a, str> {
    let trimmed = vendor_three_url.trim();
    if trimmed.is_empty()
        || (!raw.contains("three@") && !raw.contains("/api/v1/fabushi/scenes/vendor/"))
    {
        return Cow::Borrowed(raw);
    }
    let Some((vendor_dir, _)) = trimmed.rsplit_once('/') else {
        return Cow::Borrowed(raw);
    };
    let vendor_core_url = format!("{vendor_dir}/three.core.min.js");
    let vendor_addons_prefix = format!("{vendor_dir}/examples/jsm/");
    let vendor_examples_prefix = format!("{vendor_dir}/examples/");

    const MARKERS: &[&str] = &[
        "https://cdn.jsdelivr.net/npm/three@",
        "https://unpkg.com/three@",
        "https://esm.sh/three@",
        "/vendor/three@0.180.0/",
        "/api/v1/fabushi/scenes/vendor/",
    ];

    let bytes = raw.as_bytes();
    let mut out: Option<String> = None;
    let mut copied_until = 0usize;
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        let Some((match_pos, marker)) = MARKERS
            .iter()
            .filter_map(|&m| raw[cursor..].find(m).map(|rel| (cursor + rel, m)))
            .min_by_key(|&(pos, _)| pos)
        else {
            break;
        };

        let rest = &raw[match_pos..];
        let mut replacement: Option<(usize, &str)> = None;

        if marker == "https://cdn.jsdelivr.net/npm/three@" || marker == "https://unpkg.com/three@"
        {
            let v_start = match_pos + marker.len();
            let mut v_end = v_start;
            while v_end < bytes.len() && is_version_byte(bytes[v_end]) {
                v_end += 1;
            }
            if v_end > v_start {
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
                if let Some((suffix, repl)) = matched {
                    replacement = Some((v_end + suffix.len(), repl));
                }
            }
        } else if marker == "https://esm.sh/three@" {
            if match_pos > 0 && (bytes[match_pos - 1] == b'"' || bytes[match_pos - 1] == b'\'') {
                let quote = bytes[match_pos - 1];
                let v_start = match_pos + marker.len();
                let mut v_end = v_start;
                while v_end < bytes.len() && is_version_byte(bytes[v_end]) {
                    v_end += 1;
                }
                if v_end > v_start && v_end < bytes.len() && bytes[v_end] == quote {
                    replacement = Some((v_end, trimmed));
                }
            }
        } else if is_unscoped_url_start(bytes, match_pos) {
            let matched = [
                ("/vendor/three@0.180.0/build/three.module.min.js", trimmed),
                ("/vendor/three@0.180.0/build/three.module.js", trimmed),
                ("/vendor/three@0.180.0/three.module.min.js", trimmed),
                ("/vendor/three@0.180.0/three.module.js", trimmed),
                ("/vendor/three@0.180.0/build/three.core.min.js", vendor_core_url.as_str()),
                ("/vendor/three@0.180.0/build/three.core.js", vendor_core_url.as_str()),
                ("/vendor/three@0.180.0/three.core.min.js", vendor_core_url.as_str()),
                ("/vendor/three@0.180.0/three.core.js", vendor_core_url.as_str()),
                ("/vendor/three@0.180.0/examples/jsm/", vendor_addons_prefix.as_str()),
                ("/vendor/three@0.180.0/addons/", vendor_addons_prefix.as_str()),
                ("/api/v1/fabushi/scenes/vendor/three.module.min.js", trimmed),
                ("/api/v1/fabushi/scenes/vendor/three.module.js", trimmed),
                ("/api/v1/fabushi/scenes/vendor/three.core.min.js", vendor_core_url.as_str()),
                ("/api/v1/fabushi/scenes/vendor/three.core.js", vendor_core_url.as_str()),
            ]
            .into_iter()
            .find(|(prefix, _)| rest.starts_with(prefix));
            if let Some((prefix, repl)) = matched {
                replacement = Some((match_pos + prefix.len(), repl));
            }
        }

        if let Some((end_pos, repl)) = replacement {
            let buf = out.get_or_insert_with(|| String::with_capacity(raw.len() + 128));
            buf.push_str(&raw[copied_until..match_pos]);
            buf.push_str(repl);
            copied_until = end_pos;
            cursor = end_pos;
        } else {
            cursor = match_pos + marker.len();
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&raw[copied_until..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(raw),
    }
}

/// Rewrites ANY version of Three.js CDN URLs (`cdn.jsdelivr.net/npm/three@<ver>/...`,
/// `unpkg.com/three@<ver>/...`, `esm.sh/three@<ver>`) AND canonical `/vendor/three@0.180.0/...`
/// paths (module, core, and `examples/jsm/` addons) to the capability-scoped loopback vendor
/// prefix derived from `vendor_three_url`.
pub fn rewrite_threejs_vendor_urls(raw: &str, vendor_three_url: &str) -> String {
    rewrite_threejs_vendor_urls_cow(raw, vendor_three_url).into_owned()
}

/// Pre-scanned scene HTML holding the Three.js-rewritten document and exact `<head>` / `</body>`
/// splice offsets so multiple runtime variants (e.g. `preload=1` and `preload=0`) can be generated
/// in one pass without re-scanning multi-megabyte HTML bundles.
pub(super) struct PreScannedSceneHtml<'a> {
    rewritten: Cow<'a, str>,
    profile: super::scene_profiler::ScenePerfProfile,
    head_insert_pos: Option<usize>,
    tail_insert_pos: usize,
}

impl<'a> PreScannedSceneHtml<'a> {
    pub(super) fn scan(raw_html: &'a str, vendor_three_url: &str, has_extra_head: bool) -> Self {
        let profile = super::scene_profiler::profile_scene_html(raw_html);
        let rewritten = rewrite_threejs_vendor_urls_cow(raw_html, vendor_three_url);
        let html: &str = rewritten.as_ref();
        let head_insert_pos = find_head_open_end(html)
            .or_else(|| find_ascii_ignore_case(html, "</head>"))
            .or_else(|| find_ascii_ignore_case(html, "<body"))
            .or_else(|| has_extra_head.then_some(0usize));
        let tail_insert_pos = rfind_ascii_ignore_case(html, "</body>")
            .or_else(|| rfind_ascii_ignore_case(html, "</html>"))
            .unwrap_or(html.len());
        Self {
            rewritten,
            profile,
            head_insert_pos,
            tail_insert_pos,
        }
    }

    pub(super) fn render_variant(
        &self,
        head_inject: Option<&str>,
        bridge_cfg: &SceneHostBridgeConfig<'_>,
    ) -> String {
        let html: &str = self.rewritten.as_ref();
        let aot = super::scene_profiler::compute_aot_governor_config(
            &self.profile,
            bridge_cfg.dpr_mode.as_str(),
        );
        let preload_shim = build_runtime_preload_shim_script_with_aot(
            bridge_cfg.initial_muted,
            bridge_cfg.dpr_mode,
            bridge_cfg.preload,
            Some(&aot),
        );
        let extra_head = head_inject.filter(|s| !s.trim().is_empty());
        let mut head_payload =
            String::with_capacity(preload_shim.len() + extra_head.map_or(0, |s| s.len() + 2));
        if let Some(extra) = extra_head {
            head_payload.push_str(extra);
            head_payload.push('\n');
        }
        head_payload.push_str(&preload_shim);
        head_payload.push('\n');

        let host_bridge = build_scene_host_bridge_script(bridge_cfg);
        let tail_insert_pos = self.tail_insert_pos;
        let mut out =
            String::with_capacity(html.len() + head_payload.len() + host_bridge.len() + 4);
        if let Some(hpos) = self.head_insert_pos {
            if hpos <= tail_insert_pos {
                out.push_str(&html[..hpos]);
                out.push_str(&head_payload);
                out.push_str(&html[hpos..tail_insert_pos]);
                out.push_str(&host_bridge);
                out.push_str(&html[tail_insert_pos..]);
            } else {
                out.push_str(&html[..tail_insert_pos]);
                out.push_str(&head_payload);
                out.push_str(&host_bridge);
                out.push_str(&html[tail_insert_pos..]);
            }
        } else {
            out.push_str(&html[..tail_insert_pos]);
            out.push_str(&head_payload);
            out.push_str(&host_bridge);
            out.push_str(&html[tail_insert_pos..]);
        }
        out
    }
}

/// Prepares an HTML scene or `.fapp` entrypoint for sandboxed loopback execution in a single
/// linear allocation pass:
/// 1. Fast-path rewrites Three.js CDN/canonical vendor URLs to the loopback vendor route.
/// 2. Injects the configured preload shim (`AudioContext`/DPR/`rAF`/`performance.now`) plus
///    optional `head_inject` (`__FABUSHI_ASSET_URL__`/`__FABUSHI_HOST_BRIDGE__`) immediately
///    after `<head>` so it runs before any scene/game scripts.
/// 3. Injects the unified Auto-Tour / Keyboard Takeover / Preload Self-Freeze bridge
///    (`window.__FABUSHI_SCENE_HOST__`) before `</body>` / `</html>`.
pub fn prepare_scene_html_with_options(
    raw_html: &str,
    vendor_three_url: &str,
    head_inject: Option<&str>,
    bridge_cfg: &SceneHostBridgeConfig<'_>,
) -> String {
    let extra_head = head_inject.filter(|s| !s.trim().is_empty());
    let scanned = PreScannedSceneHtml::scan(raw_html, vendor_three_url, extra_head.is_some());
    scanned.render_variant(extra_head, bridge_cfg)
}

/// Prepares a registered scene HTML document with full playback, mute, preload, and DPR options.
#[allow(clippy::too_many_arguments)]
pub fn prepare_scene_html_for_runtime_with_options(
    raw_html: &str,
    vendor_three_url: &str,
    events_url: &str,
    scene_slug: &str,
    autoplay: bool,
    interaction_mode: SceneInteractionMode,
    initial_muted: bool,
    preload: bool,
    dpr_mode: SceneDprMode,
) -> String {
    let capability = super::fapp_serve_helpers::detect_scene_runtime_capability(raw_html, None);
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
            is_playable_game: capability == super::fapp_serve_helpers::SceneRuntimeCapability::KeyboardGame,
            initial_muted,
            preload,
            dpr_mode,
            capability,
        },
    )
}

/// Rewrites known external/relative Three.js module, core, and addon URLs to the local
/// capability-scoped loopback vendor bundle, and injects the non-invasive
/// `window.__FABUSHI_SCENE_HOST__` bridge.
pub fn prepare_scene_html_for_runtime(
    raw_html: &str,
    vendor_three_url: &str,
    events_url: &str,
    scene_slug: &str,
    autoplay: bool,
    interaction_mode: SceneInteractionMode,
) -> String {
    prepare_scene_html_for_runtime_with_options(
        raw_html,
        vendor_three_url,
        events_url,
        scene_slug,
        autoplay,
        interaction_mode,
        false,
        false,
        SceneDprMode::Auto,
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

pub(super) struct DiskTemplatePayload {
    pub template_bytes: Vec<u8>,
    pub token_offsets: Vec<u32>,
    pub csp: String,
}

pub(super) struct PreparedHtmlOutput {
    pub cached: super::fapp_cache::CachedPreparedHtml,
    pub disk_template: Option<DiskTemplatePayload>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_fapp_html_etag(
    prefix: &str,
    sha256: &str,
    epoch_tag: &str,
    interaction_mode: SceneInteractionMode,
    autoplay_tour: bool,
    muted: bool,
    preload: bool,
    dpr: SceneDprMode,
) -> String {
    format!(
        "\"{prefix}-{}-{}-{}-{}-{}-{}-{}\"",
        &sha256[..sha256.len().min(16)],
        epoch_tag,
        interaction_mode.as_str(),
        u8::from(autoplay_tour),
        u8::from(muted),
        u8::from(preload),
        dpr.as_str(),
    )
}

pub(super) fn finalize_prepared_html(
    prepared: String,
    session_token: &str,
    used_placeholder: bool,
    etag: String,
    csp: String,
) -> PreparedHtmlOutput {
    use axum::body::Bytes;
    use super::fapp_cache::CachedPreparedHtml;

    if used_placeholder {
        let offsets = find_placeholder_offsets(&prepared);
        let template_bytes = prepared.into_bytes();
        let mut live_bytes = template_bytes.clone();
        if patch_token_offsets_in_place(&mut live_bytes, &offsets, session_token) {
            return PreparedHtmlOutput {
                cached: CachedPreparedHtml::new(Bytes::from(live_bytes), etag, csp.clone()),
                disk_template: Some(DiskTemplatePayload {
                    template_bytes,
                    token_offsets: offsets,
                    csp,
                }),
            };
        }
        let fallback = String::from_utf8_lossy(&template_bytes)
            .replace(PREPARED_TOKEN_PLACEHOLDER, session_token);
        return PreparedHtmlOutput {
            cached: CachedPreparedHtml::new(Bytes::from(fallback.into_bytes()), etag, csp),
            disk_template: None,
        };
    }
    PreparedHtmlOutput {
        cached: CachedPreparedHtml::new(Bytes::from(prepared.into_bytes()), etag, csp),
        disk_template: None,
    }
}

pub(super) struct RewrittenJsResult {
    pub live_bytes: axum::body::Bytes,
    pub did_rewrite: bool,
    pub disk_template: Option<(Vec<u8>, Vec<u32>)>,
}

pub(super) fn rewrite_js_vendor_if_needed(
    raw_bytes: axum::body::Bytes,
    session_token: &str,
    want_disk_template: bool,
) -> RewrittenJsResult {
    use axum::body::Bytes;

    if let Ok(js_str) = std::str::from_utf8(&raw_bytes)
        && (js_str.contains("three@") || js_str.contains("/api/v1/fabushi/scenes/vendor/"))
    {
        let use_placeholder = want_disk_template
            && is_patchable_session_token(session_token)
            && !js_str.contains(PREPARED_TOKEN_PLACEHOLDER);
        let active_tok = if use_placeholder { PREPARED_TOKEN_PLACEHOLDER } else { session_token };
        let vendor_url = format!("/s/{active_tok}/vendor/three@0.180.0/three.module.js");
        if let Cow::Owned(rewritten) = rewrite_threejs_vendor_urls_cow(js_str, &vendor_url) {
            if use_placeholder {
                let offsets = find_placeholder_offsets(&rewritten);
                let tpl = rewritten.into_bytes();
                let mut live = tpl.clone();
                if patch_token_offsets_in_place(&mut live, &offsets, session_token) {
                    return RewrittenJsResult {
                        live_bytes: Bytes::from(live),
                        did_rewrite: true,
                        disk_template: Some((tpl, offsets)),
                    };
                }
            } else {
                return RewrittenJsResult {
                    live_bytes: Bytes::from(rewritten.into_bytes()),
                    did_rewrite: true,
                    disk_template: None,
                };
            }
        }
    }
    RewrittenJsResult {
        live_bytes: raw_bytes,
        did_rewrite: false,
        disk_template: None,
    }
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

        // Preload shim MUST be injected right after <HEAD> (before importmap/head scripts and </HEAD>).
        let head_open_end = out.find("<HEAD>").unwrap() + "<HEAD>".len();
        let shim_pos = out.find("window.__FABUSHI_RUNTIME_SHIM__").unwrap();
        let importmap_pos = out.find("importmap").unwrap();
        let head_close_pos = out.find("</HEAD>").unwrap();
        assert!(shim_pos > head_open_end && shim_pos < importmap_pos && shim_pos < head_close_pos);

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

    #[test]
    fn prepare_places_early_command_queue_before_body_even_without_head() {
        let no_head = "<!doctype html><html><body><script>window.booted=true;</script></body></html>";
        let out = prepare_scene_html_for_runtime_with_options(
            no_head,
            "/s/tok/vendor/three@0.180.0/three.module.js",
            "/s/tok/events",
            "no-head-scene",
            true,
            SceneInteractionMode::Browse,
            true,
            true,
            SceneDprMode::Auto,
        );
        let shim_pos = out.find("window.__FABUSHI_CMD_QUEUE__").unwrap();
        let body_script_pos = out.find("window.booted=true;").unwrap();
        let full_bridge_pos = out.rfind("window.__FABUSHI_SCENE_HOST__ = hostApi").unwrap();
        let body_close_pos = out.rfind("</body>").unwrap();
        assert!(shim_pos < body_script_pos, "early shim must precede <body> scripts");
        assert!(body_script_pos < full_bridge_pos && full_bridge_pos < body_close_pos);
    }
}
