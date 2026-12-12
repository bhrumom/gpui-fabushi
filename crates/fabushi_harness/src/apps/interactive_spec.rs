//! Interactive Plugin, Game, and 3D Asset Package Specification & Packager
//! (`fabushi_harness::apps::interactive_spec`).
//!
//! Defines the canonical `manifest.interactive` & `manifest.interactive.tour` schema mirrored in
//! `gpui_telegram_proto`, static HTML/JS interactive & camera-tour detection, offline Three.js
//! r180 vendor URL normalization, and deterministic `.fapp` packaging.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::category::{is_game_miniapp_category, normalize_miniapp_category};
use super::manifest::{
    AppAuthorSpec, AppCapabilitiesSpec, AppDistributionKind, AppEntrypointsSpec, AppNetworkPolicy,
    AppPlatform, AppSourceTrack, AppStoreListingSpec, AppTrustTier, FABUSHI_APP_SCHEMA_V1,
    FABUSHI_HOST_API_VERSION, FabushiAppManifestV1, ManifestError, validate_safe_archive_rel_path,
};
use super::package::{
    FappPackageBuilder, generate_ed25519_keypair, sha256_hex, signing_key_from_hex,
};

/// Canonical offline Three.js r180 vendor path prefix served by `LocalSceneRuntimeServer`.
pub const CANONICAL_THREE_VENDOR_PREFIX: &str = "/vendor/three@0.180.0";

fn default_true() -> bool { true }

/// High-level interactive asset taxonomy for Fabushi UI plugins, 3D worlds, games, and animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveAssetKind {
    #[default]
    UiPlugin,
    #[serde(alias = "scene_3d")]
    Scene3d,
    #[serde(alias = "game_3d")]
    Game3d,
    #[serde(alias = "game_2d")]
    Game2d,
    #[serde(alias = "animation_2d")]
    Animation2d,
    WebGame,
}

impl InteractiveAssetKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UiPlugin => "ui_plugin", Self::Scene3d => "scene3d", Self::Game3d => "game3d",
            Self::Game2d => "game2d", Self::Animation2d => "animation2d", Self::WebGame => "web_game",
        }
    }
    pub const fn display_label_zh(self) -> &'static str {
        match self {
            Self::UiPlugin => "UI 插件", Self::Scene3d => "3D 场景", Self::Game3d => "3D 游戏",
            Self::Game2d => "2D 游戏", Self::Animation2d => "2D 动画", Self::WebGame => "在线 Web 游戏",
        }
    }
    pub const fn is_3d(self) -> bool { matches!(self, Self::Scene3d | Self::Game3d) }
    pub const fn is_game(self) -> bool { matches!(self, Self::Game3d | Self::Game2d | Self::WebGame) }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ui_plugin" | "ui-plugin" | "uiplugin" | "ui" => Some(Self::UiPlugin),
            "scene3d" | "scene_3d" | "scene-3d" | "3d" | "3d_scene" | "3d-scene" => Some(Self::Scene3d),
            "game3d" | "game_3d" | "game-3d" | "3d_game" | "3d-game" => Some(Self::Game3d),
            "game2d" | "game_2d" | "game-2d" | "2d_game" | "2d-game" => Some(Self::Game2d),
            "animation2d" | "animation_2d" | "animation-2d" | "2d_animation" | "2d-animation" => Some(Self::Animation2d),
            "web_game" | "web-game" | "webgame" => Some(Self::WebGame),
            _ => None,
        }
    }
}

/// Primary rendering engine used by an interactive Fabushi plugin or 3D asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum InteractiveRenderEngine {
    #[default]
    Dom,
    #[serde(alias = "threejs")]
    ThreeJs,
    #[serde(alias = "webgl2", alias = "web_gl_2")]
    WebGl2,
    #[serde(alias = "webgpu")]
    WebGpu,
    #[serde(alias = "canvas_2d")]
    Canvas2d,
    WasmUi,
}

impl InteractiveRenderEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dom => "dom", Self::ThreeJs => "three_js", Self::WebGl2 => "web_gl2",
            Self::WebGpu => "web_gpu", Self::Canvas2d => "canvas2d", Self::WasmUi => "wasm_ui",
        }
    }
    pub const fn is_3d(self) -> bool { matches!(self, Self::ThreeJs | Self::WebGl2 | Self::WebGpu) }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dom" | "html" => Some(Self::Dom),
            "three_js" | "threejs" | "three.js" | "three" => Some(Self::ThreeJs),
            "web_gl2" | "webgl2" | "webgl" | "web_gl_2" => Some(Self::WebGl2),
            "web_gpu" | "webgpu" => Some(Self::WebGpu),
            "canvas2d" | "canvas_2d" | "canvas" => Some(Self::Canvas2d),
            "wasm_ui" | "wasm-ui" | "wasm" => Some(Self::WasmUi),
            _ => None,
        }
    }
}

/// Strategy used by the Fabushi runtime to start, loop, pause, and hand off camera tours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CameraTourMode {
    #[default]
    None,
    AutoDetect,
    DirectorApi,
    Hotkey,
    PlayButton,
    AutoLoop,
    CustomHook,
}

impl CameraTourMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none", Self::AutoDetect => "auto_detect",
            Self::DirectorApi => "director_api", Self::Hotkey => "hotkey",
            Self::PlayButton => "play_button", Self::AutoLoop => "auto_loop",
            Self::CustomHook => "custom_hook",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None), "auto_detect" | "autodetect" => Some(Self::AutoDetect),
            "director_api" | "directorapi" => Some(Self::DirectorApi), "hotkey" => Some(Self::Hotkey),
            "play_button" | "playbutton" => Some(Self::PlayButton),
            "auto_loop" | "autoloop" => Some(Self::AutoLoop),
            "custom_hook" | "customhook" => Some(Self::CustomHook),
            _ => None,
        }
    }
}

/// Guided camera trajectory / automated flythrough declaration (`manifest.interactive.tour`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraTourSpec {
    #[serde(default)] pub supported: bool,
    #[serde(default)] pub auto_play_on_feed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub duration_secs: Option<f32>,
    #[serde(default)] pub loops: bool,
    #[serde(default)] pub mode: CameraTourMode,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub trigger_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub pause_selector: Option<String>,
    #[serde(default = "default_true")] pub stops_on_user_input: bool,
}

impl Default for CameraTourSpec {
    fn default() -> Self {
        Self {
            supported: false, auto_play_on_feed: false, duration_secs: None, loops: false,
            mode: CameraTourMode::None, hotkey: None, trigger_selector: None,
            pause_selector: None, stops_on_user_input: true,
        }
    }
}

/// Interactive UI plugin, game, and 3D/2D asset metadata (`manifest.interactive`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractivePluginSpec {
    #[serde(default = "default_true")] pub has_ui: bool,
    #[serde(default = "default_true")] pub swipe_feed_eligible: bool,
    #[serde(default)] pub asset_kind: InteractiveAssetKind,
    #[serde(default)] pub render_engine: InteractiveRenderEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub recommended_aspect: Option<String>,
    #[serde(default)] pub offline_ready: bool,
    #[serde(default)] pub requires_pointer_lock: bool,
    #[serde(default)] pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub cover_asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub controls_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub source_attribution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tour: Option<CameraTourSpec>,
}

impl Default for InteractivePluginSpec {
    fn default() -> Self {
        Self {
            has_ui: true, swipe_feed_eligible: true, asset_kind: InteractiveAssetKind::UiPlugin,
            render_engine: InteractiveRenderEngine::Dom, recommended_aspect: None,
            offline_ready: false, requires_pointer_lock: false, has_audio: false,
            cover_asset: None, controls_hint: None, source_attribution: None, tour: None,
        }
    }
}

/// Returns `true` when `manifest` exposes a renderable UI surface (backwards-compatible with
/// legacy manifests lacking `manifest.interactive`).
pub fn manifest_has_ui(manifest: &FabushiAppManifestV1) -> bool {
    if let Some(spec) = &manifest.interactive { return spec.has_ui; }
    manifest.entry.web_index.as_deref().is_some_and(|s| !s.trim().is_empty())
        || manifest.entry.web_dir.as_deref().is_some_and(|s| !s.trim().is_empty())
        || manifest.distribution_kind == AppDistributionKind::HostedUrl
        || manifest.entry.fallback_web_url.as_deref().is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `manifest` is eligible to appear directly in the "刷一刷" swipe feed.
pub fn manifest_is_swipe_feed_eligible(manifest: &FabushiAppManifestV1) -> bool {
    match &manifest.interactive {
        Some(spec) => spec.has_ui && spec.swipe_feed_eligible,
        None => manifest_has_ui(manifest),
    }
}

fn contains_forbidden_control(input: &str) -> bool {
    input.chars().any(|c| {
        browser_policy::is_bidi_control(c)
            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}')
    })
}

fn validate_opt_text(
    field: &'static str,
    val: &Option<String>,
    max_chars: usize,
    require_non_empty: bool,
) -> Result<(), ManifestError> {
    if let Some(raw) = val {
        if (require_non_empty && raw.trim().is_empty())
            || raw.chars().count() > max_chars
            || contains_forbidden_control(raw)
        {
            return Err(ManifestError::InvalidListing {
                field,
                reason: format!("invalid value (max {max_chars} chars, no BiDi/control chars)"),
            });
        }
    }
    Ok(())
}

/// Validates `manifest.interactive` fields (safe cover path, positive finite tour duration,
/// clean metadata strings without BiDi/control smuggling).
pub fn validate_interactive_spec(spec: &InteractivePluginSpec) -> Result<(), ManifestError> {
    if let Some(cover) = &spec.cover_asset {
        validate_safe_archive_rel_path(cover).map_err(|reason| ManifestError::UnsafeRelativePath {
            field: "interactive.coverAsset".to_string(), path: cover.clone(), reason,
        })?;
    }
    validate_opt_text("interactive.recommendedAspect", &spec.recommended_aspect, 32, true)?;
    validate_opt_text("interactive.controlsHint", &spec.controls_hint, 240, false)?;
    validate_opt_text("interactive.sourceAttribution", &spec.source_attribution, 240, false)?;
    if let Some(tour) = &spec.tour {
        if let Some(dur) = tour.duration_secs {
            if !dur.is_finite() || dur <= 0.0 {
                return Err(ManifestError::InvalidListing {
                    field: "interactive.tour.durationSecs",
                    reason: "must be a positive finite number".to_string(),
                });
            }
        }
        validate_opt_text("interactive.tour.hotkey", &tour.hotkey, 32, true)?;
        validate_opt_text("interactive.tour.triggerSelector", &tour.trigger_selector, 256, true)?;
        validate_opt_text("interactive.tour.pauseSelector", &tour.pause_selector, 256, true)?;
    }
    Ok(())
}

/// Rewrites external Three.js CDN URLs (`cdn.jsdelivr.net`, `unpkg.com`, `esm.sh`) for ANY
/// version (`three@<ver>`) to offline canonical `/vendor/three@0.180.0/...` paths.
pub fn normalize_threejs_vendor_urls_for_fapp(html: &str) -> String {
    const PREFIXES: &[&str] = &["https://cdn.jsdelivr.net/npm/three@", "https://unpkg.com/three@", "https://esm.sh/three@"];
    const SUBPATHS: &[(&str, &str)] = &[
        ("/build/three.module.min.js", "/three.module.min.js"),
        ("/build/three.module.js", "/three.module.js"),
        ("/build/three.core.min.js", "/three.core.min.js"),
        ("/build/three.core.js", "/three.core.js"),
        ("/examples/jsm/", "/examples/jsm/"),
        ("/addons/", "/examples/jsm/"),
    ];
    let mut out = String::with_capacity(html.len());
    let (mut cursor, bytes) = (0usize, html.as_bytes());
    while cursor < html.len() {
        let Some((match_idx, prefix)) = PREFIXES.iter()
            .filter_map(|&p| html[cursor..].find(p).map(|rel| (cursor + rel, p)))
            .min_by_key(|&(idx, _)| idx)
        else { out.push_str(&html[cursor..]); break; };
        out.push_str(&html[cursor..match_idx]);
        let ver_start = match_idx + prefix.len();
        let mut ver_end = ver_start;
        while ver_end < bytes.len() && (bytes[ver_end].is_ascii_alphanumeric() || matches!(bytes[ver_end], b'.' | b'-' | b'_')) {
            ver_end += 1;
        }
        if ver_end == ver_start { out.push_str(prefix); cursor = ver_start; continue; }
        let tail = &html[ver_end..];
        if let Some((src, dst)) = SUBPATHS.iter().find(|(src, _)| tail.starts_with(src)) {
            out.push_str(CANONICAL_THREE_VENDOR_PREFIX);
            out.push_str(dst);
            cursor = ver_end + src.len();
        } else if tail.starts_with("/examples/jsm\"") || tail.starts_with("/examples/jsm'") || tail.starts_with("/examples/jsm`") {
            out.push_str(CANONICAL_THREE_VENDOR_PREFIX);
            out.push_str("/examples/jsm");
            cursor = ver_end + "/examples/jsm".len();
        } else if prefix == "https://esm.sh/three@" && (tail.starts_with('"') || tail.starts_with('\'') || tail.starts_with('`')) {
            out.push_str(CANONICAL_THREE_VENDOR_PREFIX);
            out.push_str("/three.module.js");
            cursor = ver_end;
        } else {
            out.push_str(&html[match_idx..ver_end]);
            cursor = ver_end;
        }
    }
    out
}

fn has_external_runtime_dependency(lower: &str) -> bool {
    const CDNS: &[&str] = &["https://cdn.jsdelivr.net/", "https://unpkg.com/", "https://esm.sh/", "https://cdnjs.cloudflare.com/", "https://cdn.skypack.dev/"];
    CDNS.iter().any(|cdn| lower.contains(cdn)) || lower.split("<script").skip(1).any(|chunk| {
        chunk.find('>').is_some_and(|end| {
            let a = &chunk[..end];
            a.contains("src=\"http://") || a.contains("src=\"https://") || a.contains("src='http://") || a.contains("src='https://")
        })
    })
}

fn extract_js_duration_secs(html: &str) -> Option<f32> {
    const MARKERS: &[&str] = &[
        "FLIGHT_SECONDS", "TOUR_DURATION", "TOUR_SECONDS", "FILM_DURATION", "FILM_SECONDS",
        "DURATION_SECS", "LOOP_DURATION", "LOOP_SECONDS", "TOTAL_DURATION", "const LOOP", "let LOOP", "var LOOP",
    ];
    let bytes = html.as_bytes();
    for &marker in MARKERS {
        let mut from = 0usize;
        while let Some(rel) = html[from..].find(marker) {
            let idx = from + rel;
            from = idx + marker.len();
            if idx > 0 && (bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_') { continue; }
            let mut pos = idx + marker.len();
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() { pos += 1; }
            if pos >= bytes.len() || !matches!(bytes[pos], b'=' | b':') { continue; }
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() { pos += 1; }
            let (start, mut saw_dot) = (pos, false);
            while pos < bytes.len() {
                if bytes[pos].is_ascii_digit() { pos += 1; }
                else if bytes[pos] == b'.' && !saw_dot { saw_dot = true; pos += 1; }
                else { break; }
            }
            if pos > start && let Ok(val) = html[start..pos].parse::<f32>() && val.is_finite() && (1.0..=3600.0).contains(&val) {
                return Some(val);
            }
        }
    }
    None
}

fn has_dom_id(html: &str, id: &str) -> bool {
    html.contains(&format!("id=\"{id}\"")) || html.contains(&format!("id='{id}'")) || html.contains(&format!("#{id}"))
}

fn detect_render_engine(html: &str, lower: &str) -> InteractiveRenderEngine {
    let has_three = ["three.module", "from 'three'", "from \"three\"", "\"three\":", "'three':", "three/addons/", "/vendor/three@", "npm/three@"]
        .iter().any(|m| lower.contains(m)) || html.contains("THREE.WebGLRenderer") || html.contains("THREE.Scene") || html.contains("new THREE.");
    let has_webgpu = html.contains("navigator.gpu") || html.contains("createRenderPipeline") || html.contains("WebGPURenderer");
    if has_webgpu && (!has_three || html.contains("WebGPURenderer")) { InteractiveRenderEngine::WebGpu }
    else if has_three { InteractiveRenderEngine::ThreeJs }
    else if ["getcontext('webgl2'", "getcontext(\"webgl2\"", "getcontext('webgl'", "getcontext(\"webgl\"", "#version 300 es"].iter().any(|m| lower.contains(m)) || html.contains("gl.createShader") { InteractiveRenderEngine::WebGl2 }
    else if html.contains("WebAssembly.instantiate") || lower.contains("logic/plugin.wasm") || lower.contains("application/wasm") { InteractiveRenderEngine::WasmUi }
    else if lower.contains("getcontext('2d'") || lower.contains("getcontext(\"2d\"") || lower.contains("<canvas") { InteractiveRenderEngine::Canvas2d }
    else { InteractiveRenderEngine::Dom }
}

fn detect_camera_tour(html: &str, lower: &str, engine: InteractiveRenderEngine, is_game_like: bool) -> Option<CameraTourSpec> {
    let duration_secs = extract_js_duration_secs(html);
    let has_t = html.contains("KeyT") || lower.contains("key === 't'") || lower.contains("key === \"t\"") || lower.contains("key == 't'") || lower.contains("key == \"t\"");
    let has_start_tour = html.contains("startTour");
    let has_render_at = html.contains("renderAt(") || html.contains("window.renderAt");
    let pause_vec: Vec<&str> = ["#bPause", "#toggle", "#pause"].into_iter().filter(|sel| has_dom_id(html, &sel[1..])).collect();
    let pause_selector = (!pause_vec.is_empty()).then(|| pause_vec.join(", "));
    let make = |mode, hotkey, trigger_selector| Some(CameraTourSpec {
        supported: true, auto_play_on_feed: true, duration_secs, loops: true, mode, hotkey,
        trigger_selector, pause_selector: pause_selector.clone(), stops_on_user_input: true,
    });
    if html.contains("__FABUSHI_TOUR__") { return make(CameraTourMode::CustomHook, has_t.then(|| "KeyT".into()), None); }
    if (html.contains("window.director") || html.contains("director.startTour")) && has_start_tour {
        return make(CameraTourMode::DirectorApi, has_t.then(|| "KeyT".into()), None);
    }
    let mut triggers = Vec::new();
    if has_dom_id(html, "launch") { triggers.push("#launch"); }
    if has_dom_id(html, "m-film") { triggers.push("#m-film"); }
    if lower.contains("data-tour-start") { triggers.push("[data-tour-start]"); }
    let has_tour_ctx = !triggers.is_empty() || has_render_at || has_start_tour || pause_selector.is_some()
        || has_dom_id(html, "bExplore") || has_dom_id(html, "bReplay") || lower.contains("tour") || lower.contains("cinematic");
    if has_dom_id(html, "play") && (engine.is_3d() || has_tour_ctx) && !is_game_like { triggers.push("#play"); }
    if !triggers.is_empty() { return make(CameraTourMode::PlayButton, has_t.then(|| "KeyT".into()), Some(triggers.join(", "))); }
    if has_start_tour || (has_t && engine.is_3d() && (lower.contains("tour") || duration_secs.is_some())) {
        return make(CameraTourMode::Hotkey, Some("KeyT".into()), None);
    }
    if has_render_at || (engine.is_3d() && !is_game_like && html.contains("requestAnimationFrame")) {
        return make(CameraTourMode::AutoLoop, None, None);
    }
    None
}

fn default_controls_hint(
    kind: InteractiveAssetKind,
    requires_pointer_lock: bool,
    tour: Option<&CameraTourSpec>,
) -> Option<String> {
    if let Some(t) = tour.filter(|t| t.supported) {
        return match t.mode {
            CameraTourMode::DirectorApi | CameraTourMode::Hotkey | CameraTourMode::CustomHook => {
                Some("自动游览中 · 拖动/滚轮随时接管视角 · T 重播游览".into())
            }
            CameraTourMode::PlayButton => Some("自动游览中 · 拖动接管交互 · Space 暂停/继续".into()),
            CameraTourMode::AutoLoop | CameraTourMode::AutoDetect => {
                Some("3D 实时场景 · 自动运镜播放 · 拖动即可交互".into())
            }
            CameraTourMode::None => None,
        };
    }
    match kind {
        InteractiveAssetKind::Game3d if requires_pointer_lock => Some("点击画面开始 · WASD 移动 · 鼠标控制视角".into()),
        InteractiveAssetKind::Game3d => Some("点击画面互动 · 鼠标/键盘操控".into()),
        InteractiveAssetKind::Game2d => Some("方向键 / WASD 或触控操控".into()),
        InteractiveAssetKind::Animation2d => Some("2D 实时互动动画".into()),
        InteractiveAssetKind::Scene3d => Some("拖动旋转视角 · 滚轮缩放".into()),
        InteractiveAssetKind::UiPlugin | InteractiveAssetKind::WebGame => None,
    }
}

/// Statically inspects HTML/JS content to infer an [`InteractivePluginSpec`], including render
/// engine, asset kind, pointer lock, WebAudio, offline readiness, and camera tour control hooks.
pub fn detect_interactive_spec_from_html(
    html: &str,
    category_hint: Option<&str>,
) -> InteractivePluginSpec {
    let lower = html.to_ascii_lowercase();
    let render_engine = detect_render_engine(html, &lower);
    let requires_pointer_lock = html.contains("requestPointerLock");
    let has_audio = ["AudioContext", "webkitAudioContext", "OfflineAudioContext", "new Audio(", "createOscillator"]
        .iter().any(|m| html.contains(m)) || lower.contains("<audio");
    let offline_ready = !has_external_runtime_dependency(&lower);

    let explicit_kind = category_hint.and_then(InteractiveAssetKind::parse);
    let is_game_hint = category_hint.is_some_and(is_game_miniapp_category)
        || explicit_kind.is_some_and(InteractiveAssetKind::is_game);
    let has_guided_tour = html.contains("__FABUSHI_TOUR__") || html.contains("startTour")
        || html.contains("FLIGHT_SECONDS") || has_dom_id(html, "m-film");
    let has_game_mechanics = ["gameover", "game_over", "highscore", "bestscore", "spawnenemy", "pinball", "snake"]
        .iter().any(|m| lower.contains(m)) && !has_guided_tour;
    let is_game_like = is_game_hint || has_game_mechanics;

    let asset_kind = if let Some(kind) = explicit_kind {
        kind
    } else if is_game_like {
        if render_engine.is_3d() { InteractiveAssetKind::Game3d } else { InteractiveAssetKind::Game2d }
    } else if render_engine.is_3d() {
        InteractiveAssetKind::Scene3d
    } else if render_engine == InteractiveRenderEngine::Canvas2d
        && (html.contains("requestAnimationFrame") || html.contains("renderAt("))
    {
        InteractiveAssetKind::Animation2d
    } else {
        InteractiveAssetKind::UiPlugin
    };

    let tour = detect_camera_tour(html, &lower, render_engine, is_game_like);
    let recommended_aspect = if lower.contains("4:5") || lower.contains("4/5") || lower.contains("4 / 5") {
        Some("4:5".into())
    } else if lower.contains("9:16") || lower.contains("9/16") {
        Some("9:16".into())
    } else if lower.contains("16:9") || lower.contains("16/9") || render_engine.is_3d() {
        Some("16:9".into())
    } else {
        None
    };
    let controls_hint = default_controls_hint(asset_kind, requires_pointer_lock, tour.as_ref());

    InteractivePluginSpec {
        has_ui: true, swipe_feed_eligible: true, asset_kind, render_engine, recommended_aspect,
        offline_ready, requires_pointer_lock, has_audio, cover_asset: None, controls_hint,
        source_attribution: None, tour,
    }
}

/// Optional Ed25519 signing configuration for [`build_interactive_fapp_package`].
#[derive(Debug, Clone)]
pub struct InteractiveSigningConfig {
    pub signing_key_hex: Option<String>,
    pub key_id: String,
}

/// Packaging input for [`build_interactive_fapp_package`].
#[derive(Debug, Clone)]
pub struct InteractivePackageInput {
    pub app_id: String, pub slug: String, pub name: String, pub version: String,
    pub description: String, pub category: String, pub author_name: String,
    pub author_url: Option<String>, pub creator_bot_user_id: Option<i64>,
    pub icon_emoji: Option<String>, pub license: Option<String>,
    pub trust_tier: AppTrustTier, pub source_track: AppSourceTrack,
    pub tags: Vec<String>, pub html_content: String, pub cover_png: Option<Vec<u8>>,
    pub extra_files: BTreeMap<String, Vec<u8>>,
    pub asset_kind_override: Option<InteractiveAssetKind>,
    pub interactive_override: Option<InteractivePluginSpec>,
    pub source_attribution: Option<String>, pub allow_hosts: Vec<String>,
    pub normalize_threejs_vendor: bool, pub signing: Option<InteractiveSigningConfig>,
}

impl Default for InteractivePackageInput {
    fn default() -> Self {
        Self {
            app_id: String::new(), slug: String::new(), name: String::new(),
            version: "1.0.0".into(), description: String::new(), category: "entertainment".into(),
            author_name: "Fabushi Creator".into(), author_url: None, creator_bot_user_id: None,
            icon_emoji: None, license: Some("MIT".into()), trust_tier: AppTrustTier::LocalDev,
            source_track: AppSourceTrack::BotCoCreated, tags: Vec::new(),
            html_content: String::new(), cover_png: None, extra_files: BTreeMap::new(),
            asset_kind_override: None, interactive_override: None, source_attribution: None,
            allow_hosts: Vec::new(), normalize_threejs_vendor: true, signing: None,
        }
    }
}

/// Built deterministic `.fapp` interactive package output.
#[derive(Debug, Clone)]
pub struct BuiltInteractiveFapp {
    pub manifest: FabushiAppManifestV1, pub interactive: InteractivePluginSpec,
    pub fapp_bytes: Vec<u8>, pub package_sha256: String,
    pub public_key_hex: Option<String>, pub key_id: Option<String>,
}

fn default_emoji_for_kind(kind: InteractiveAssetKind) -> &'static str {
    match kind {
        InteractiveAssetKind::Scene3d => "🌍", InteractiveAssetKind::Game3d => "🎮",
        InteractiveAssetKind::Game2d => "🕹️", InteractiveAssetKind::Animation2d => "🎬",
        InteractiveAssetKind::WebGame => "🌐", InteractiveAssetKind::UiPlugin => "✨",
    }
}

/// Builds a deterministic, integrity-hashed, optionally Ed25519-signed `.fapp` archive for any
/// interactive UI plugin, 3D scene/world, 3D/2D game, or 2D animation.
pub fn build_interactive_fapp_package(
    input: &InteractivePackageInput,
) -> Result<BuiltInteractiveFapp, String> {
    if input.html_content.trim().is_empty() { return Err("html_content cannot be empty".into()); }
    let normalized_html = if input.normalize_threejs_vendor {
        normalize_threejs_vendor_urls_for_fapp(&input.html_content)
    } else {
        input.html_content.clone()
    };
    let cat_hint = (!input.category.trim().is_empty()).then_some(input.category.as_str());
    let mut interactive = input
        .interactive_override
        .clone()
        .unwrap_or_else(|| detect_interactive_spec_from_html(&normalized_html, cat_hint));
    if let Some(kind) = input.asset_kind_override { interactive.asset_kind = kind; }
    if let Some(attr) = input.source_attribution.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        interactive.source_attribution = Some(attr.to_string());
    }
    let cover_rel_path = if input.cover_png.is_some() {
        let path = interactive.cover_asset.clone().unwrap_or_else(|| "assets/cover.png".into());
        let clean = validate_safe_archive_rel_path(&path)
            .map_err(|e| format!("invalid interactive cover_asset path `{path}`: {e}"))?;
        interactive.cover_asset = Some(clean.clone());
        Some(clean)
    } else { None };

    let category = if input.category.trim().is_empty() {
        if interactive.asset_kind.is_game() { "game".into() }
        else if interactive.asset_kind.is_3d() || interactive.asset_kind == InteractiveAssetKind::Animation2d { "entertainment".into() }
        else { "productivity".into() }
    } else { normalize_miniapp_category(&input.category) };

    let signing_material = if let Some(sig) = &input.signing {
        let key_id = sig.key_id.trim();
        if key_id.is_empty() { return Err("signing.key_id cannot be empty".into()); }
        let sk = match &sig.signing_key_hex {
            Some(seed) => signing_key_from_hex(seed).map_err(|e| format!("invalid signing key: {e}"))?,
            None => generate_ed25519_keypair().map_err(|e| format!("failed to generate keypair: {e}"))?.0,
        };
        let pub_hex = hex::encode(sk.verifying_key().to_bytes());
        Some((sk, key_id.to_string(), pub_hex))
    } else if input.trust_tier != AppTrustTier::LocalDev {
        return Err(format!("trust tier `{}` requires Ed25519 signing config", input.trust_tier.as_str()));
    } else { None };

    let clean_tagline: String = input.description.trim().chars()
        .filter(|c| !c.is_control() && !browser_policy::is_bidi_control(*c)).take(120).collect();
    let mut tags: Vec<String> = input.tags.iter().map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && t.chars().count() <= 32 && !contains_forbidden_control(t))
        .take(12).collect();
    if tags.is_empty() { tags.extend([category.clone(), interactive.asset_kind.as_str().into()]); }

    let manifest = FabushiAppManifestV1 {
        schema: FABUSHI_APP_SCHEMA_V1.into(), id: input.app_id.trim().into(),
        slug: input.slug.trim().into(), name: input.name.trim().into(),
        version: if input.version.trim().is_empty() { "1.0.0".into() } else { input.version.trim().into() },
        description: input.description.trim().into(),
        author: AppAuthorSpec {
            name: if input.author_name.trim().is_empty() { "Fabushi Creator".into() } else { input.author_name.trim().into() },
            url: input.author_url.clone(),
            public_key_id: signing_material.as_ref().map(|(_, kid, _)| kid.clone()),
            creator_bot_user_id: input.creator_bot_user_id.filter(|&id| id > 0),
        },
        license: input.license.clone().or_else(|| Some("MIT".into())),
        icon_emoji: input.icon_emoji.clone().filter(|s| !s.trim().is_empty())
            .or_else(|| Some(default_emoji_for_kind(interactive.asset_kind).into())),
        category, trust_tier: input.trust_tier,
        min_host_api: FABUSHI_HOST_API_VERSION.into(), target_host_api: FABUSHI_HOST_API_VERSION.into(),
        platforms: vec![AppPlatform::Desktop, AppPlatform::Ios, AppPlatform::Android, AppPlatform::Web, AppPlatform::Extension],
        entry: AppEntrypointsSpec {
            web_dir: Some("ui/web".into()), web_index: Some("ui/web/index.html".into()),
            ..AppEntrypointsSpec::default()
        },
        capabilities: AppCapabilitiesSpec { required: Vec::new(), optional: vec!["theme.read".into(), "storage.local".into()] },
        network: AppNetworkPolicy { allow_hosts: input.allow_hosts.clone(), allow_subdomains: false, allow_localhost: false },
        listing: Some(AppStoreListingSpec {
            tagline: (!clean_tagline.is_empty()).then_some(clean_tagline),
            tags, screenshots: cover_rel_path.iter().cloned().collect(),
            source_track: input.source_track, allow_remix: true, ..AppStoreListingSpec::default()
        }),
        interactive: Some(interactive.clone()),
        ..FabushiAppManifestV1::default()
    };

    let mut builder = FappPackageBuilder::new(manifest.clone())
        .map_err(|e| format!("interactive manifest validation failed: {e}"))?;
    builder.add_file("ui/web/index.html", normalized_html.into_bytes())
        .map_err(|e| format!("failed to add ui/web/index.html: {e}"))?;
    if let (Some(path), Some(bytes)) = (&cover_rel_path, &input.cover_png) {
        builder.add_file(path, bytes.clone())
            .map_err(|e| format!("failed to add cover asset `{path}`: {e}"))?;
    }
    for (rel_path, bytes) in &input.extra_files {
        if rel_path.trim() == "ui/web/index.html" { continue; }
        let lp = rel_path.to_ascii_lowercase();
        let payload = if input.normalize_threejs_vendor && (lp.ends_with(".js") || lp.ends_with(".mjs") || lp.ends_with(".html")) {
            std::str::from_utf8(bytes).map(|t| normalize_threejs_vendor_urls_for_fapp(t).into_bytes()).unwrap_or_else(|_| bytes.clone())
        } else { bytes.clone() };
        builder.add_file(rel_path, payload)
            .map_err(|e| format!("failed to add extra asset `{rel_path}`: {e}"))?;
    }

    let (fapp_bytes, public_key_hex, key_id) = match signing_material {
        Some((sk, kid, pub_hex)) => (
            builder.build_signed(&sk, &kid).map_err(|e| format!("failed to build signed .fapp: {e}"))?,
            Some(pub_hex), Some(kid),
        ),
        None => (
            builder.build_unsigned().map_err(|e| format!("failed to build unsigned .fapp: {e}"))?,
            None, None,
        ),
    };
    let package_sha256 = sha256_hex(&fapp_bytes);
    Ok(BuiltInteractiveFapp { manifest, interactive, fapp_bytes, package_sha256, public_key_hex, key_id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::installer::{build_strict_csp, infer_mime_type};
    use crate::apps::package::{FappVerificationPolicy, inspect_and_verify_fapp};
    use crate::apps::validate_manifest;

    #[test]
    fn normalizes_all_threejs_cdn_versions_and_addons_offline() {
        let html = r#"<script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js","min":"https://unpkg.com/three@0.187.0/build/three.module.min.js","core":"https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.core.min.js","three/addons/":"https://cdn.jsdelivr.net/npm/three@0.174.0/examples/jsm/","esm":"https://esm.sh/three@0.185.1"}}</script>"#;
        let out = normalize_threejs_vendor_urls_for_fapp(html);
        assert!(out.contains(r#""three":"/vendor/three@0.180.0/three.module.js""#));
        assert!(out.contains(r#""min":"/vendor/three@0.180.0/three.module.min.js""#));
        assert!(out.contains(r#""core":"/vendor/three@0.180.0/three.core.min.js""#));
        assert!(out.contains(r#""three/addons/":"/vendor/three@0.180.0/examples/jsm/""#));
        assert!(out.contains(r#""esm":"/vendor/three@0.180.0/three.module.js""#));
        assert!(!out.contains("cdn.jsdelivr.net") && !out.contains("unpkg.com") && !out.contains("esm.sh"));
    }

    #[test]
    fn detects_director_hotkey_playbutton_autoloop_custom_and_games() {
        let sonnet = r#"<script type="importmap">{"imports":{"three":"/vendor/three@0.180.0/three.module.js"}}</script><canvas id="c"></canvas><script>const FLIGHT_SECONDS = 100; new AudioContext(); window.director = { startTour() {} }; if (e.code === 'KeyT') director.startTour(); c.requestPointerLock();</script>"#;
        let s = detect_interactive_spec_from_html(sonnet, None);
        assert_eq!((s.asset_kind, s.render_engine, s.offline_ready, s.has_audio, s.requires_pointer_lock), (InteractiveAssetKind::Scene3d, InteractiveRenderEngine::ThreeJs, true, true, true));
        let t = s.tour.expect("director tour");
        assert_eq!((t.mode, t.duration_secs, t.hotkey.as_deref()), (CameraTourMode::DirectorApi, Some(100.0), Some("KeyT")));

        let gemini = r#"<script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js"}}</script><script>const TOUR_DURATION = 100; function startTour(){} if (e.key === 't') startTour();</script>"#;
        let g = detect_interactive_spec_from_html(gemini, None);
        assert!(!g.offline_ready && g.tour.as_ref().unwrap().mode == CameraTourMode::Hotkey);

        let play = r#"<button id="launch">Play</button><button id="bPause">Pause</button><script>import * as THREE from '/vendor/three@0.180.0/three.module.js'; // 4:5</script>"#;
        let p = detect_interactive_spec_from_html(play, None);
        assert_eq!((p.recommended_aspect.as_deref(), p.tour.as_ref().unwrap().mode), (Some("4:5"), CameraTourMode::PlayButton));
        assert_eq!((p.tour.as_ref().unwrap().trigger_selector.as_deref(), p.tour.as_ref().unwrap().pause_selector.as_deref()), (Some("#launch"), Some("#bPause")));

        let autoloop = r#"<canvas id="c"></canvas><script>c.getContext('webgl2'); const LOOP = 24; window.renderAt = t => {};</script>"#;
        let a = detect_interactive_spec_from_html(autoloop, None);
        assert_eq!((a.render_engine, a.tour.as_ref().unwrap().mode, a.tour.as_ref().unwrap().duration_secs), (InteractiveRenderEngine::WebGl2, CameraTourMode::AutoLoop, Some(24.0)));

        let custom = r#"<script>window.__FABUSHI_TOUR__ = { start(){} }; navigator.gpu.requestAdapter();</script>"#;
        let c = detect_interactive_spec_from_html(custom, None);
        assert_eq!((c.render_engine, c.tour.as_ref().unwrap().mode), (InteractiveRenderEngine::WebGpu, CameraTourMode::CustomHook));

        assert_eq!(detect_interactive_spec_from_html("<script>WebAssembly.instantiate(b);</script>", None).render_engine, InteractiveRenderEngine::WasmUi);

        let snake = r#"<canvas id="g"></canvas><script>g.getContext('2d'); let highScore = 0; let gameOver = false;</script>"#;
        let k = detect_interactive_spec_from_html(snake, Some("game"));
        assert_eq!((k.asset_kind, k.render_engine, k.tour.is_none()), (InteractiveAssetKind::Game2d, InteractiveRenderEngine::Canvas2d, true));
    }

    #[test]
    fn builds_verifies_signed_interactive_fapp_and_checks_csp_mime() {
        let html = r#"<!doctype html><html><body><script type="importmap">{"imports":{"three":"https://cdn.jsdelivr.net/npm/three@0.180.0/build/three.module.js"}}</script><canvas id="c"></canvas><script type="module">const FLIGHT_SECONDS = 60; window.director = { startTour() {} };</script></body></html>"#;
        let mut extra = BTreeMap::new();
        extra.insert("ui/web/helper.js".into(), b"export const U='https://cdn.jsdelivr.net/npm/three@0.174.0/examples/jsm/';".to_vec());
        let built = build_interactive_fapp_package(&InteractivePackageInput {
            app_id: "io.fabushi.showcase.world-slices-xl".into(), slug: "world-slices-xl".into(),
            name: "World Slices XL".into(), description: "8-country floating world disc".into(),
            trust_tier: AppTrustTier::Community, html_content: html.into(),
            cover_png: Some(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            extra_files: extra, source_attribution: Some("RezAIT00/agent-demos".into()),
            signing: Some(InteractiveSigningConfig { signing_key_hex: None, key_id: "showcase-1".into() }),
            ..InteractivePackageInput::default()
        }).expect("build interactive fapp");

        assert!(built.manifest.has_ui() && built.manifest.is_swipe_feed_eligible() && built.interactive.offline_ready);
        let verified = inspect_and_verify_fapp(&built.fapp_bytes, &FappVerificationPolicy::default().allow_self_signed_community(true)).expect("verify fapp");
        assert!(verified.security_scan.passed && verified.files.contains_key("assets/cover.png"));
        assert!(std::str::from_utf8(&verified.files["ui/web/helper.js"]).unwrap().contains("/vendor/three@0.180.0/examples/jsm/"));

        let csp = build_strict_csp(&built.manifest);
        assert!(csp.contains("worker-src 'self' fabushi-app: blob: data:;"));
        assert!(csp.contains("media-src 'self' fabushi-app: blob: data:;"));
        assert_eq!(infer_mime_type("a.glb"), "model/gltf-binary");
        assert_eq!(infer_mime_type("a.wgsl"), "text/plain; charset=utf-8");
        assert_eq!(infer_mime_type("a.ogg"), "audio/ogg");
        assert_eq!(infer_mime_type("a.woff2"), "font/woff2");
    }

    #[test]
    fn validates_interactive_spec_has_ui_and_compact_engine_aliases() {
        let spec: InteractivePluginSpec = serde_json::from_str(
            r#"{"assetKind":"scene3d","renderEngine":"threejs","coverAsset":"assets/cover.png","tour":{"supported":true,"autoPlayOnFeed":true,"durationSecs":45.0,"mode":"director_api"}}"#,
        ).expect("alias deserialize");
        assert_eq!(spec.render_engine, InteractiveRenderEngine::ThreeJs);
        assert!(spec.has_ui && spec.swipe_feed_eligible && spec.tour.as_ref().unwrap().stops_on_user_input);

        let headless = FabushiAppManifestV1::default();
        assert!(!headless.has_ui() && !headless.is_swipe_feed_eligible());

        let mut m = FabushiAppManifestV1 {
            id: "io.fabushi.test-scene".into(), slug: "test-scene".into(), name: "Test Scene".into(),
            author: AppAuthorSpec { name: "Tester".into(), ..AppAuthorSpec::default() },
            interactive: Some(spec), ..FabushiAppManifestV1::default()
        };
        assert!(m.has_ui() && m.is_swipe_feed_eligible() && validate_manifest(&m).is_ok());
        m.interactive.as_mut().unwrap().cover_asset = Some("../escape.png".into());
        assert!(validate_manifest(&m).is_err());
        m.interactive.as_mut().unwrap().cover_asset = Some("assets/cover.png".into());
        m.interactive.as_mut().unwrap().tour.as_mut().unwrap().duration_secs = Some(-5.0);
        assert!(validate_manifest(&m).is_err());
        m.interactive.as_mut().unwrap().tour.as_mut().unwrap().duration_secs = Some(f32::NAN);
        assert!(validate_manifest(&m).is_err());
    }
}
