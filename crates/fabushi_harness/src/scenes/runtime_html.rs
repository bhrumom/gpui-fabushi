//! Runtime HTML preparation, offline Three.js r180 vendor URL rewriting, video-stage HTML
//! wrapper, and the non-invasive Fabushi Douyin Scene Host bridge (`window.__FABUSHI_SCENE_HOST__`).

use serde::{Deserialize, Serialize};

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

/// Finds the byte offset of the last ASCII-case-insensitive occurrence of `needle` in `haystack`.
fn rfind_ascii_ignore_case(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (0..=h.len() - n.len())
        .rev()
        .find(|&idx| h[idx..idx + n.len()].eq_ignore_ascii_case(n))
}

/// Derives the sibling `three.core.min.js` URL from a `three.module.js` vendor URL.
fn derive_vendor_core_url(vendor_three_url: &str) -> Option<String> {
    let trimmed = vendor_three_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dir = trimmed.rsplit_once('/').map(|(prefix, _)| prefix)?;
    Some(format!("{dir}/three.core.min.js"))
}

/// Rewrites known external/relative Three.js r180 module & core URLs to the local capability-scoped
/// loopback vendor bundle, and injects the non-invasive `window.__FABUSHI_SCENE_HOST__` bridge for
/// vertical swipe gestures, prompt `ready` readiness signaling, runtime error/WebGL diagnostics,
/// and cross-platform command dispatch (`pause`/`resume`/`restart`/`interact`).
pub fn prepare_scene_html_for_runtime(
    raw_html: &str,
    vendor_three_url: &str,
    events_url: &str,
    scene_slug: &str,
    autoplay: bool,
    interaction_mode: SceneInteractionMode,
) -> String {
    let mut html = raw_html.to_string();

    // 1. Rewire pinned Three.js r180 CDN & relative URLs to our local loopback vendor pair
    //    (`three.module.js` + `three.core.min.js`) so scenes run offline and on restricted networks.
    if !vendor_three_url.trim().is_empty() {
        for cdn_url in [
            "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.min.js",
            "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.js",
            "https://unpkg.com/three@0.180.0/build/three.module.min.js",
            "https://unpkg.com/three@0.180.0/build/three.module.js",
            "/vendor/three@0.180.0/three.module.min.js",
            "/vendor/three@0.180.0/three.module.js",
            "/api/v1/fabushi/scenes/vendor/three.module.min.js",
            "/api/v1/fabushi/scenes/vendor/three.module.js",
        ] {
            if html.contains(cdn_url) {
                html = html.replace(cdn_url, vendor_three_url);
            }
        }
        // Rewrite exact quoted esm.sh root imports without touching `/addons/...` subpaths.
        for (quoted_src, quote) in [
            ("\"https://esm.sh/three@0.180.0\"", '"'),
            ("'https://esm.sh/three@0.180.0'", '\''),
        ] {
            if html.contains(quoted_src) {
                let replacement = format!("{quote}{vendor_three_url}{quote}");
                html = html.replace(quoted_src, &replacement);
            }
        }
    }
    if let Some(vendor_core_url) = derive_vendor_core_url(vendor_three_url) {
        for core_url in [
            "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.core.min.js",
            "https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.core.js",
            "https://unpkg.com/three@0.180.0/build/three.core.min.js",
            "https://unpkg.com/three@0.180.0/build/three.core.js",
            "/vendor/three@0.180.0/three.core.min.js",
            "/vendor/three@0.180.0/three.core.js",
            "/api/v1/fabushi/scenes/vendor/three.core.min.js",
            "/api/v1/fabushi/scenes/vendor/three.core.js",
        ] {
            if html.contains(core_url) {
                html = html.replace(core_url, &vendor_core_url);
            }
        }
    }

    // 2. Inject non-invasive Fabushi Scene Host Bridge before `</body>` / `</html>` (case-insensitive).
    let slug_json = serde_json::to_string(scene_slug).unwrap_or_else(|_| "\"scene\"".to_string());
    let events_json = serde_json::to_string(events_url).unwrap_or_else(|_| "\"\"".to_string());
    let mode_json = serde_json::to_string(interaction_mode.as_str())
        .unwrap_or_else(|_| "\"browse\"".to_string());
    let autoplay_lit = if autoplay { "true" } else { "false" };

    let bridge_script = format!(
        r#"<script>
(function() {{
  if (window.__FABUSHI_SCENE_HOST__) return;
  const SLUG = {slug_json};
  const EVENTS_URL = {events_json};
  const AUTOPLAY = {autoplay_lit};
  let interactionMode = {mode_json};
  let lastSwipeAt = 0;
  let wheelAcc = 0;
  let wheelTimer = null;
  let touchY0 = null;
  let readyEmitted = false;
  let errorCount = 0;

  function emit(kind, detail) {{
    if (!EVENTS_URL) return;
    try {{
      fetch(EVENTS_URL, {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify({{ slug: SLUG, kind: kind, detail: String(detail || '').slice(0, 512) }}),
        keepalive: true
      }}).catch(function() {{}});
    }} catch (_) {{}}
  }}

  function emitError(message) {{
    if (errorCount >= 5) return;
    errorCount += 1;
    emit('error', message || 'Unknown scene runtime error');
  }}

  function signalReady(detail) {{
    if (readyEmitted) return;
    readyEmitted = true;
    emit('ready', detail || 'live');
  }}

  function isEditableTarget(el) {{
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || '').toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable;
  }}

  function isSceneInExplore() {{
    return interactionMode === 'explore';
  }}

  function triggerSwipe(dir) {{
    const now = performance.now();
    if (now - lastSwipeAt < 320) return;
    lastSwipeAt = now;
    wheelAcc = 0;
    emit(dir > 0 ? 'swipe_next' : 'swipe_prev', '');
  }}

  // Runtime error, resource failure, unhandled rejection & WebGL context-loss telemetry.
  window.addEventListener('error', function(e) {{
    try {{
      if (e && e.message) {{
        const loc = e.filename ? (' @ ' + e.filename + ':' + (e.lineno || 0)) : '';
        emitError(String(e.message) + loc);
      }} else if (e && e.target && (e.target.src || e.target.href)) {{
        const tag = String(e.target.tagName || 'resource').toLowerCase();
        emitError('Failed to load ' + tag + ': ' + String(e.target.src || e.target.href));
      }}
    }} catch (_) {{}}
  }}, true);

  window.addEventListener('unhandledrejection', function(e) {{
    try {{
      const reason = e && e.reason;
      const msg = reason && reason.message ? reason.message : String(reason || 'Unhandled promise rejection');
      emitError('Unhandled rejection: ' + msg);
    }} catch (_) {{}}
  }});

  window.addEventListener('webglcontextlost', function() {{
    emitError('WebGL rendering context lost');
  }}, true);

  // Douyin-style vertical swipe gestures in Browse mode.
  window.addEventListener('wheel', function(e) {{
    if (isSceneInExplore()) return;
    const dy = e.deltaMode === 1 ? e.deltaY * 32 : e.deltaY;
    if (Math.abs(dy) < 4) return;
    e.preventDefault();
    wheelAcc += dy;
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(function() {{ wheelAcc = 0; }}, 180);
    if (Math.abs(wheelAcc) >= 56) {{
      triggerSwipe(wheelAcc > 0 ? 1 : -1);
    }}
  }}, {{ passive: false, capture: true }});

  window.addEventListener('touchstart', function(e) {{
    if (isSceneInExplore() || !e.touches || !e.touches.length) return;
    touchY0 = e.touches[0].clientY;
  }}, {{ passive: true }});

  window.addEventListener('touchend', function(e) {{
    if (isSceneInExplore() || touchY0 === null || !e.changedTouches || !e.changedTouches.length) return;
    const dy = touchY0 - e.changedTouches[0].clientY;
    touchY0 = null;
    if (Math.abs(dy) >= 52) triggerSwipe(dy > 0 ? 1 : -1);
  }}, {{ passive: true }});

  window.addEventListener('keydown', function(e) {{
    if (e.metaKey || e.ctrlKey || e.altKey || isEditableTarget(e.target)) return;
    if (e.key === 'ArrowDown' || e.key === 'PageDown') {{
      e.preventDefault();
      triggerSwipe(1);
    }} else if (e.key === 'ArrowUp' || e.key === 'PageUp') {{
      e.preventDefault();
      triggerSwipe(-1);
    }}
  }}, true);

  function dispatchSceneCommand(command) {{
    const detail = {{ command: command, mode: interactionMode, slug: SLUG }};
    try {{
      window.dispatchEvent(new CustomEvent('fabushi:scene-command', {{ detail: detail }}));
    }} catch (_) {{}}
    try {{
      window.postMessage({{ type: 'fabushi:scene-command', command: command, mode: interactionMode, slug: SLUG }}, '*');
    }} catch (_) {{}}
  }}

  function dispatchSceneKey(key, code) {{
    window.dispatchEvent(new KeyboardEvent('keydown', {{ key: key, code: code || key, bubbles: true, cancelable: true }}));
  }}

  window.__FABUSHI_SCENE_HOST__ = {{
    setInteractionMode: function(nextMode) {{
      interactionMode = (nextMode === 'explore') ? 'explore' : 'browse';
      emit('mode_changed', interactionMode);
      dispatchSceneCommand(interactionMode === 'explore' ? 'interact' : 'browse');
    }},
    command: function(rawCmd) {{
      const cmd = String(rawCmd || '').toLowerCase();
      dispatchSceneCommand(cmd);
      const vid = document.querySelector('video');
      if (cmd === 'pause') {{
        if (vid) {{ vid.pause(); return; }}
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'resume' || cmd === 'play') {{
        if (vid) {{ vid.play().catch(function() {{}}); return; }}
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'toggle_pause') {{
        if (vid) {{ if (vid.paused) vid.play().catch(function() {{}}); else vid.pause(); return; }}
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'restart' || cmd === 'replay') {{
        if (vid) {{ vid.currentTime = 0; vid.play().catch(function() {{}}); return; }}
        dispatchSceneKey('r', 'KeyR');
      }} else if (cmd === 'interact' || cmd === 'explore') {{
        interactionMode = 'explore';
        emit('mode_changed', 'explore');
        dispatchSceneKey('e', 'KeyE');
      }} else if (cmd === 'browse') {{
        interactionMode = 'browse';
        emit('mode_changed', 'browse');
      }} else if (cmd === 'gesture') {{
        dispatchSceneKey('g', 'KeyG');
      }}
    }}
  }};

  function scheduleReadyOnFrame(stage) {{
    if (readyEmitted) return;
    if (AUTOPLAY) {{
      const vid = document.querySelector('video');
      if (vid && vid.paused) {{ vid.play().catch(function() {{}}); }}
    }}
    if (typeof requestAnimationFrame === 'function') {{
      requestAnimationFrame(function() {{
        requestAnimationFrame(function() {{ signalReady(stage); }});
      }});
    }} else {{
      signalReady(stage);
    }}
  }}

  if (document.readyState === 'complete') {{
    scheduleReadyOnFrame('complete');
  }} else if (document.readyState === 'interactive') {{
    scheduleReadyOnFrame('interactive');
    window.addEventListener('load', function() {{ signalReady('load'); }}, {{ once: true }});
  }} else {{
    document.addEventListener('DOMContentLoaded', function() {{ scheduleReadyOnFrame('dom_ready'); }}, {{ once: true }});
    window.addEventListener('load', function() {{ signalReady('load'); }}, {{ once: true }});
  }}
  setTimeout(function() {{ signalReady('timer'); }}, 1500);
}})();
</script>"#
    );

    if let Some(idx) = rfind_ascii_ignore_case(&html, "</body>") {
        html.insert_str(idx, &bridge_script);
    } else if let Some(idx) = rfind_ascii_ignore_case(&html, "</html>") {
        html.insert_str(idx, &bridge_script);
    } else {
        html.push_str(&bridge_script);
    }
    html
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
    fn prepare_rewrites_three_module_and_core_urls_and_handles_uppercase_body() {
        let sample = concat!(
            "<!doctype html><HTML><HEAD>",
            r#"<script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.js","three-core":"https://unpkg.com/three@0.180.0/build/three.core.min.js"}}</script>"#,
            "</HEAD><BODY><canvas id='c'></canvas></BODY></HTML>"
        );
        let out = prepare_scene_html_for_runtime(
            sample,
            "/s/tok/vendor/three@0.180.0/three.module.js",
            "/s/tok/events",
            "wave-garden",
            true,
            SceneInteractionMode::Browse,
        );
        assert!(out.contains("/s/tok/vendor/three@0.180.0/three.module.js"));
        assert!(out.contains("/s/tok/vendor/three@0.180.0/three.core.min.js"));
        assert!(!out.contains("cdn.jsdelivr.net/npm/three@0.180.0"));
        assert!(!out.contains("unpkg.com/three@0.180.0"));
        assert!(out.contains("window.__FABUSHI_SCENE_HOST__"));
        assert!(out.contains("fabushi:scene-command"));
        assert!(out.contains("unhandledrejection"));
        assert!(out.contains("webglcontextlost"));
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
