//! Pure HTML rewriting, per-app loopback CSP construction, head bridge script builder,
//! and manifest playback resolution helpers for [`super::fapp_serve`].

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::apps::interactive_spec::{CameraTourMode, InteractiveAssetKind, InteractivePluginSpec};
use crate::apps::manifest::FabushiAppManifestV1;

use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::SceneTourBridgeHint;

/// Runtime interaction capability detected from a scene's HTML/JS source and manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SceneRuntimeCapability {
    /// Real-time 3D procedural film or 2D animation with zero drag & zero gameplay keys.
    /// Vertical wheel/trackpad swipes feed directly like video; never triggers fake takeover UI.
    PassiveCinema,
    /// Keyboard-driven 2D/3D arcade game (e.g. `pinball-city`, `neon-snake`, space shooters).
    KeyboardGame,
    /// Real draggable / orbitable 3D scene or interactive DOM UI canvas.
    #[default]
    Interactive3D,
}

impl SceneRuntimeCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PassiveCinema => "passive_cinema",
            Self::KeyboardGame => "keyboard_game",
            Self::Interactive3D => "interactive_3d",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive_cinema" | "passive" | "cinema" | "film" => Some(Self::PassiveCinema),
            "keyboard_game" | "keyboard" | "game" => Some(Self::KeyboardGame),
            "interactive_3d" | "interactive" | "orbit" => Some(Self::Interactive3D),
            _ => None,
        }
    }
}

/// Detects the honest runtime capability (`PassiveCinema`, `KeyboardGame`, or `Interactive3D`)
/// of a scene or `.fapp` HTML document by scanning source HTML/JS (excluding any injected Fabushi
/// bridge tail) combined with optional manifest `interactive` metadata.
pub fn detect_scene_runtime_capability(
    html: &str,
    manifest: Option<&FabushiAppManifestV1>,
) -> SceneRuntimeCapability {
    let interactive = manifest.and_then(|m| m.interactive.as_ref());
    let category_is_game = manifest.is_some_and(|m| m.category.eq_ignore_ascii_case("game"));
    let is_pure_ui_manifest = manifest.is_some_and(|m| {
        m.interactive
            .as_ref()
            .is_none_or(|i| i.asset_kind == InteractiveAssetKind::UiPlugin)
    });
    detect_scene_runtime_capability_with_interactive(
        html,
        interactive,
        category_is_game,
        is_pure_ui_manifest,
    )
}

/// Variant of [`detect_scene_runtime_capability`] for zero-disk streamed apps that carry
/// `InteractivePluginSpec` metadata without an inlined full manifest.
pub fn detect_scene_runtime_capability_with_interactive(
    html: &str,
    interactive: Option<&InteractivePluginSpec>,
    category_is_game: bool,
    is_pure_ui_manifest: bool,
) -> SceneRuntimeCapability {
    // Exclude any injected Fabushi bridge block so our own listeners never trigger false positives.
    let source = match html.find("window.__FABUSHI_BRIDGE_CFG__") {
        Some(idx) => &html[..idx],
        None => match html.find("window.__FABUSHI_SCENE_HOST__") {
            Some(idx) => &html[..idx],
            None => html,
        },
    };

    const DRAG_SIGNALS: &[&str] = &[
        "OrbitControls",
        "PointerLockControls",
        "FlyControls",
        "TrackballControls",
        "pointermove",
        "mousemove",
        "touchmove",
    ];
    const KEYBOARD_SIGNALS: &[&str] = &["keydown", "keyup", "keypress"];

    let has_drag = DRAG_SIGNALS.iter().any(|needle| source.contains(needle));
    let has_keyboard = KEYBOARD_SIGNALS
        .iter()
        .any(|needle| source.contains(needle));

    if category_is_game || interactive.is_some_and(|i| i.asset_kind.is_game()) {
        return SceneRuntimeCapability::KeyboardGame;
    }

    if interactive.is_some_and(|i| i.asset_kind == InteractiveAssetKind::Animation2d) && !has_drag {
        return SceneRuntimeCapability::PassiveCinema;
    }

    if has_drag {
        return SceneRuntimeCapability::Interactive3D;
    }

    if has_keyboard {
        return SceneRuntimeCapability::KeyboardGame;
    }

    if is_pure_ui_manifest {
        return SceneRuntimeCapability::Interactive3D;
    }

    SceneRuntimeCapability::PassiveCinema
}

fn is_safe_csp_host(host: &str) -> bool {
    !host.is_empty()
        && !host.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || matches!(b, b';' | b',' | b'\'' | b'"' | b'*' | b'\\' | b'/')
        })
}

/// Default strict loopback Content-Security-Policy for zero-disk streamed `.fapp` apps when no
/// custom `manifest.network.allow_hosts` list is declared.
pub fn default_fapp_loopback_csp() -> &'static str {
    "default-src 'self' data: blob:; \
     script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline' blob: data:; \
     style-src 'self' 'unsafe-inline' data: blob:; \
     img-src 'self' data: blob:; \
     font-src 'self' data: blob:; \
     media-src 'self' blob: data:; \
     worker-src 'self' blob: data:; \
     connect-src 'self' data: blob:; \
     object-src 'none'; base-uri 'self'; frame-ancestors 'none'"
}

/// Builds a per-app loopback Content-Security-Policy header allowing `'self'`, `'wasm-unsafe-eval'`,
/// `'unsafe-inline'`, `blob:`, `data:`, `worker-src 'self' blob: data:`, `media-src 'self' blob: data:`,
/// and strictly validated `manifest.network.allow_hosts` entries in `connect-src` / `img-src`.
pub fn build_fapp_loopback_csp(manifest: &FabushiAppManifestV1) -> String {
    let mut connect_sources = vec!["'self'".to_string(), "data:".to_string(), "blob:".to_string()];
    let mut img_sources = vec!["'self'".to_string(), "data:".to_string(), "blob:".to_string()];

    for raw_host in &manifest.network.allow_hosts {
        let clean = raw_host.trim().to_ascii_lowercase();
        if !is_safe_csp_host(&clean) {
            continue;
        }
        if manifest.network.allow_localhost && (clean == "localhost" || clean == "127.0.0.1") {
            let http_origin = format!("http://{clean}");
            if !connect_sources.contains(&http_origin) {
                connect_sources.push(http_origin.clone());
            }
            if !img_sources.contains(&http_origin) {
                img_sources.push(http_origin);
            }
        }
        let https_origin = format!("https://{clean}");
        if !connect_sources.contains(&https_origin) {
            connect_sources.push(https_origin.clone());
        }
        if !img_sources.contains(&https_origin) {
            img_sources.push(https_origin);
        }
        if manifest.network.allow_subdomains {
            let sub_origin = format!("https://*.{clean}");
            if !connect_sources.contains(&sub_origin) {
                connect_sources.push(sub_origin.clone());
            }
            if !img_sources.contains(&sub_origin) {
                img_sources.push(sub_origin);
            }
        }
    }

    format!(
        "default-src 'self' data: blob:; \
         script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline' blob: data:; \
         style-src 'self' 'unsafe-inline' data: blob:; \
         img-src {}; \
         font-src 'self' data: blob:; \
         media-src 'self' blob: data:; \
         worker-src 'self' blob: data:; \
         connect-src {}; \
         object-src 'none'; base-uri 'self'; frame-ancestors 'none'",
        img_sources.join(" "),
        connect_sources.join(" "),
    )
}

fn is_src_or_href_attr_before_quote(bytes: &[u8], quote_pos: usize) -> bool {
    let mut pos = quote_pos;
    while pos > 0 && bytes[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    if pos == 0 || bytes[pos - 1] != b'=' {
        return false;
    }
    pos -= 1;
    while pos > 0 && bytes[pos - 1].is_ascii_whitespace() {
        pos -= 1;
    }
    if pos >= 4
        && bytes[pos - 4..pos].eq_ignore_ascii_case(b"href")
        && (pos == 4 || !bytes[pos - 5].is_ascii_alphanumeric())
    {
        return true;
    }
    if pos >= 3
        && bytes[pos - 3..pos].eq_ignore_ascii_case(b"src")
        && (pos == 3 || !bytes[pos - 4].is_ascii_alphanumeric())
    {
        return true;
    }
    false
}

/// Zero-copy fast-path `/ui/` & `/assets/` HTML attribute rewriter using substring jumps.
/// Returns `Cow::Borrowed` immediately when no root `/ui/` or `/assets/` references exist.
pub fn rewrite_fapp_html_root_paths_cow<'a>(html: &'a str, app_prefix: &str) -> Cow<'a, str> {
    let prefix = app_prefix.trim_end_matches('/');
    if prefix.is_empty() || (!html.contains("/ui/") && !html.contains("/assets/")) {
        return Cow::Borrowed(html);
    }

    const PATTERNS: &[&str] = &["\"/ui/", "'/ui/", "\"/assets/", "'/assets/"];
    let bytes = html.as_bytes();
    let mut out: Option<String> = None;
    let mut copied_until = 0usize;
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        let Some((quote_pos, pat)) = PATTERNS
            .iter()
            .filter_map(|&p| html[cursor..].find(p).map(|rel| (cursor + rel, p)))
            .min_by_key(|&(pos, _)| pos)
        else {
            break;
        };

        if is_src_or_href_attr_before_quote(bytes, quote_pos) {
            let buf = out.get_or_insert_with(|| String::with_capacity(html.len() + 128));
            buf.push_str(&html[copied_until..=quote_pos]);
            buf.push_str(prefix);
            copied_until = quote_pos + 1;
        }
        cursor = quote_pos + pat.len();
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&html[copied_until..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(html),
    }
}

/// Rewrites leading-slash `/ui/` and `/assets/` paths inside HTML `src="..."`/`href="..."`
/// attributes (both double and single quotes) to `{app_prefix}/ui/` and `{app_prefix}/assets/`.
pub fn rewrite_fapp_html_root_paths(html: &str, app_prefix: &str) -> String {
    rewrite_fapp_html_root_paths_cow(html, app_prefix).into_owned()
}

fn to_js_string_literal(raw: &str) -> String {
    serde_json::to_string(raw)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace("</", "<\\/")
}

/// Builds the `<head>` bootstrap script injecting `window.__FABUSHI_ASSET_URL__` and
/// `window.__FABUSHI_HOST_BRIDGE__` (`fabushi.host.v1` JSON-RPC over loopback HTTP).
pub fn build_fapp_head_bridge_script(app_prefix: &str, rpc_url: &str) -> String {
    let base_with_slash = format!("{}/", app_prefix.trim_end_matches('/'));
    let base_lit = to_js_string_literal(&base_with_slash);
    let rpc_lit = to_js_string_literal(rpc_url);
    format!(
        r#"<script>
window.__FABUSHI_ASSET_URL__ = function(rel) {{
  return {base_lit} + String(rel || '').replace(/^\/+/, '');
}};
window.__FABUSHI_HOST_BRIDGE__ = function(req) {{
  return fetch({rpc_lit}, {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    body: JSON.stringify(req)
  }}).then(function(r) {{ return r.json(); }});
}};
</script>"#
    )
}

/// Converts an optional [`InteractivePluginSpec`] into a [`SceneTourBridgeHint`].
pub fn tour_hint_from_interactive(
    interactive: Option<&InteractivePluginSpec>,
) -> Option<SceneTourBridgeHint> {
    let Some(interactive) = interactive else {
        return Some(SceneTourBridgeHint {
            supported: Some(false),
            auto_play_on_feed: Some(false),
            mode: Some("none".to_string()),
            ..Default::default()
        });
    };
    if let Some(tour) = &interactive.tour {
        return Some(SceneTourBridgeHint {
            supported: Some(tour.supported),
            auto_play_on_feed: Some(tour.auto_play_on_feed),
            duration_secs: tour.duration_secs,
            loops: Some(tour.loops),
            mode: Some(tour.mode.as_str().to_string()),
            hotkey: tour.hotkey.clone(),
            trigger_selector: tour.trigger_selector.clone(),
            pause_selector: tour.pause_selector.clone(),
            stops_on_user_input: Some(tour.stops_on_user_input),
        });
    }
    if interactive.asset_kind == InteractiveAssetKind::UiPlugin {
        return Some(SceneTourBridgeHint {
            supported: Some(false),
            auto_play_on_feed: Some(false),
            mode: Some("none".to_string()),
            ..Default::default()
        });
    }
    None
}

/// Converts a `.fapp` manifest's `interactive.tour` metadata into a [`SceneTourBridgeHint`].
/// Pure `UiPlugin` apps without a declared tour explicitly disable tour auto-detection.
pub fn tour_hint_from_manifest(manifest: &FabushiAppManifestV1) -> Option<SceneTourBridgeHint> {
    tour_hint_from_interactive(manifest.interactive.as_ref())
}

/// Computes the effective `(SceneInteractionMode, autoplay_tour)` from optional interactive metadata.
pub fn resolve_effective_playback_from_interactive(
    interactive: Option<&InteractivePluginSpec>,
    query_interaction: Option<&str>,
    query_autoplay_tour: Option<&str>,
) -> (SceneInteractionMode, bool) {
    let declared_tour = interactive.and_then(|spec| spec.tour.as_ref());
    let tour_supported =
        declared_tour.is_some_and(|t| t.supported && t.mode != CameraTourMode::None);
    let is_pure_ui_plugin = interactive
        .is_none_or(|spec| spec.asset_kind == InteractiveAssetKind::UiPlugin && !tour_supported);

    let tour_explicitly_disabled =
        declared_tour.is_some_and(|t| !t.supported || t.mode == CameraTourMode::None);
    let autoplay_tour = if is_pure_ui_plugin || tour_explicitly_disabled {
        false
    } else if let Some(raw) = query_autoplay_tour {
        raw != "0" && !raw.eq_ignore_ascii_case("false")
    } else if let Some(tour) = declared_tour {
        tour.supported && tour.auto_play_on_feed
    } else {
        true
    };

    let interaction_mode = if let Some(raw) = query_interaction {
        SceneInteractionMode::parse_str(raw)
    } else if is_pure_ui_plugin || !autoplay_tour {
        SceneInteractionMode::Explore
    } else {
        SceneInteractionMode::Browse
    };

    (interaction_mode, autoplay_tour)
}

/// Computes the effective `(SceneInteractionMode, autoplay_tour)` for a `.fapp` HTML entrypoint.
pub fn resolve_effective_fapp_playback(
    manifest: &FabushiAppManifestV1,
    query_interaction: Option<&str>,
    query_autoplay_tour: Option<&str>,
) -> (SceneInteractionMode, bool) {
    resolve_effective_playback_from_interactive(
        manifest.interactive.as_ref(),
        query_interaction,
        query_autoplay_tour,
    )
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn detects_passive_cinema_keyboard_game_and_interactive_3d_accurately() {
        let passive_film = "<!doctype html><html><body><canvas></canvas><script>requestAnimationFrame(()=>{});</script></body></html>";
        let mut film_manifest = FabushiAppManifestV1::default();
        film_manifest.interactive = Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Scene3d,
            ..Default::default()
        });
        assert_eq!(
            detect_scene_runtime_capability(passive_film, Some(&film_manifest)),
            SceneRuntimeCapability::PassiveCinema
        );

        // Pinball City: game3d with pointermove + keydown -> MUST classify as KeyboardGame!
        let pinball_html = "<!doctype html><html><body><canvas></canvas><script>addEventListener('pointermove',()=>{});addEventListener('keydown',()=>{});</script></body></html>";
        let mut pinball_manifest = FabushiAppManifestV1::default();
        pinball_manifest.category = "game".to_string();
        pinball_manifest.interactive = Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Game3d,
            ..Default::default()
        });
        assert_eq!(
            detect_scene_runtime_capability(pinball_html, Some(&pinball_manifest)),
            SceneRuntimeCapability::KeyboardGame
        );

        // World Slices XL: scene3d with OrbitControls / pointermove -> Interactive3D!
        let orbit_html = "<!doctype html><html><body><canvas></canvas><script>new OrbitControls(cam, dom);</script></body></html>";
        assert_eq!(
            detect_scene_runtime_capability(orbit_html, Some(&film_manifest)),
            SceneRuntimeCapability::Interactive3D
        );

        // Animation2d with Space pause key but zero drag -> PassiveCinema!
        let anim_html = "<!doctype html><html><body><canvas></canvas><script>addEventListener('keydown',e=>{if(e.code==='Space')toggle();});</script></body></html>";
        let mut anim_manifest = FabushiAppManifestV1::default();
        anim_manifest.interactive = Some(InteractivePluginSpec {
            asset_kind: InteractiveAssetKind::Animation2d,
            ..Default::default()
        });
        assert_eq!(
            detect_scene_runtime_capability(anim_html, Some(&anim_manifest)),
            SceneRuntimeCapability::PassiveCinema
        );

        // Injected Fabushi bridge tail is ignored so passive films never false-positive.
        let with_bridge = format!(
            "{passive_film}\n<script>window.__FABUSHI_BRIDGE_CFG__={{}};</script><script>window.addEventListener('keydown',()=>{{}});</script>"
        );
        assert_eq!(
            detect_scene_runtime_capability(&with_bridge, Some(&film_manifest)),
            SceneRuntimeCapability::PassiveCinema
        );
    }
}
