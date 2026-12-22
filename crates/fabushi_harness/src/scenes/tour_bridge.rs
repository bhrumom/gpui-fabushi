//! Unified Auto-Tour Detection, Audio/RAF/DPR Hygiene Preload Shim, and Seamless Interactive
//! Takeover JavaScript bridge (`window.__FABUSHI_SCENE_HOST__`) for live Fabushi scenes and
//! `.fapp` interactive assets.
//!
//! Works identically across macOS `WKWebView` and Linux/Windows `CefEngineSurface`.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::runtime_html::SceneInteractionMode;
use super::tour_bridge_js::scene_host_bridge_body;
use super::tour_bridge_shim_js::runtime_preload_shim_with_governor;

/// Adaptive `window.devicePixelRatio` & WebGL2 Governor budget injected before WebGL/Canvas boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SceneDprMode {
    /// Caps DPR at `1.25`, enables balanced WebGL2 Governor (anti-SS, 2K shadow cap, 2x MSAA, PID DRS).
    #[default]
    Auto,
    /// Preserves native display DPR (e.g. `2.0` on Retina) and disables WebGL2 Governor downgrades.
    Crisp,
    /// Forces `1.0` DPR with aggressive WebGL2 Governor (0x MSAA, 1K shadow cap, 1-in-6 far shadow).
    Turbo,
    /// Maximum theoretical-limit FPS mode: `1.0` DPR + 0.78x initial DRS (down to 0.55x), 0x MSAA,
    /// 1K shadow cap, 1-in-6 far shadow caching, and strict GLSL raymarch/SSR/AO step caps.
    Extreme,
}

impl SceneDprMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Crisp => "crisp",
            Self::Turbo => "turbo",
            Self::Extreme => "extreme",
        }
    }

    pub fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "crisp" | "native" | "2x" => Self::Crisp,
            "turbo" | "1x" | "fast" => Self::Turbo,
            "extreme" | "drs" | "max_fps" | "maxfps" => Self::Extreme,
            _ => Self::Auto,
        }
    }
}

/// Builds an injection-safe JS snippet that activates/resumes a scene view via
/// `window.__FABUSHI_SCENE_HOST__.resumeView({ muted, autoTour })`, falling back to
/// `window.__FABUSHI_CMD_QUEUE__` if evaluated before the `<head>` shim installs its stub.
pub fn scene_resume_view_js(muted: bool, auto_tour: bool) -> String {
    let muted_lit = if muted { "true" } else { "false" };
    let tour_lit = if auto_tour { "true" } else { "false" };
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.resumeView==='function'){{h.resumeView({{muted:{muted_lit},autoTour:{tour_lit}}});}}else{{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({{method:'resumeView',args:[{{muted:{muted_lit},autoTour:{tour_lit}}}]}});}}}}catch(_){{}}"
    )
}

/// Builds an injection-safe JS snippet that updates scene mute state via
/// `window.__FABUSHI_SCENE_HOST__.setMuted(muted)`, falling back to `window.__FABUSHI_CMD_QUEUE__`
/// if evaluated before the `<head>` shim installs its stub.
pub fn scene_set_muted_js(muted: bool) -> String {
    let muted_lit = if muted { "true" } else { "false" };
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setMuted==='function'){{h.setMuted({muted_lit});}}else{{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({{method:'setMuted',args:[{muted_lit}]}});}}}}catch(_){{}}"
    )
}

/// Queue-safe JS snippet clearing the preload flag so a mid-prewarm promoted slot never
/// self-suspends upon emitting `FirstFrameReady` (`SP-F05`).
pub fn scene_clear_preload_flag_js() -> &'static str {
    "try{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.clearPreloadFlag==='function'){h.clearPreloadFlag();}else{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({method:'clearPreloadFlag',args:[]});}}catch(_){}"
}

/// Queue-safe JS snippet toggling host-owned scroll so wheel/touch gestures pass through cleanly.
pub fn scene_set_host_scroll_ownership_js(owned: bool) -> &'static str {
    if owned {
        "try{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setHostScrollOwnership==='function'){h.setHostScrollOwnership(true);}else{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({method:'setHostScrollOwnership',args:[true]});}}catch(_){}"
    } else {
        "try{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setHostScrollOwnership==='function'){h.setHostScrollOwnership(false);}else{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({method:'setHostScrollOwnership',args:[false]});}}catch(_){}"
    }
}

/// Queue-safe JS snippet arming a swipe-lock deadline (`ms`, relative or epoch) to prevent double swipes.
pub fn scene_set_swipe_lock_until_js(ms: u64) -> String {
    format!(
        "try{{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setSwipeLockUntil==='function'){{h.setSwipeLockUntil({ms});}}else{{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({{method:'setSwipeLockUntil',args:[{ms}]}});}}}}catch(_){{}}"
    )
}

/// Queue-safe JS snippet marking intentional WebView eviction so `webglcontextlost` suppresses error telemetry.
pub fn scene_set_evicting_js(evicting: bool) -> &'static str {
    if evicting {
        "try{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setEvicting==='function'){h.setEvicting(true);}else{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({method:'setEvicting',args:[true]});}}catch(_){}"
    } else {
        "try{var h=window.__FABUSHI_SCENE_HOST__;if(h&&typeof h.setEvicting==='function'){h.setEvicting(false);}else{window.__FABUSHI_CMD_QUEUE__=window.__FABUSHI_CMD_QUEUE__||[];window.__FABUSHI_CMD_QUEUE__.push({method:'setEvicting',args:[false]});}}catch(_){}"
    }
}

/// Typed host-to-stage control commands dispatched to `window.__FABUSHI_SCENE_HOST__`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneControlCommand {
    Focus,
    Suspend,
    ResumeView,
    SetMuted(bool),
    SetDprMode(String),
    Restart,
    Interact,
    Browse,
    TourStart,
    TourPause,
    TourResume,
    TourToggle,
    TourRestart,
    TogglePause,
    Evict,
}

impl SceneControlCommand {
    /// Returns a compact, injection-safe JavaScript snippet invoking `window.__FABUSHI_SCENE_HOST__`.
    pub fn to_host_eval_js(&self) -> String {
        match self {
            Self::Focus => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.focus()".to_string(),
            Self::Suspend => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.suspend()".to_string(),
            Self::ResumeView => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.resumeView()".to_string(),
            Self::SetMuted(muted) => format!(
                "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.setMuted({})",
                if *muted { "true" } else { "false" }
            ),
            Self::SetDprMode(raw) => {
                let norm = SceneDprMode::parse_str(raw).as_str();
                format!("window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.setDprMode({norm:?})")
            }
            Self::Restart => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.restart()".to_string(),
            Self::Interact => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.interact()".to_string(),
            Self::Browse => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('browse')".to_string(),
            Self::TourStart => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('tour_start')".to_string(),
            Self::TourPause => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('tour_pause')".to_string(),
            Self::TourResume => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('tour_resume')".to_string(),
            Self::TourToggle => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('tour_toggle')".to_string(),
            Self::TourRestart => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('tour_restart')".to_string(),
            Self::TogglePause => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('toggle_pause')".to_string(),
            Self::Evict => "window.__FABUSHI_SCENE_HOST__&&window.__FABUSHI_SCENE_HOST__.command('evict')".to_string(),
        }
    }
}

/// Optional guided camera tour hints injected into the runtime JS bridge (typically derived from
/// a `.fapp` manifest's `interactive.tour` block).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneTourBridgeHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_play_on_feed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loops: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stops_on_user_input: Option<bool>,
}

/// Configuration passed to [`build_scene_host_bridge_script`].
#[derive(Debug, Clone)]
pub struct SceneHostBridgeConfig<'a> {
    pub scene_slug: &'a str,
    pub events_url: &'a str,
    pub autoplay_tour: bool,
    pub interaction_mode: SceneInteractionMode,
    pub tour_hint: Option<SceneTourBridgeHint>,
    pub is_playable_game: bool,
    pub initial_muted: bool,
    pub preload: bool,
    pub dpr_mode: SceneDprMode,
    pub capability: SceneRuntimeCapability,
}

/// Serializes `value` to inline-script-safe JSON (escaping `</` and Unicode line separators).
fn to_script_safe_json<T: Serialize>(value: &T, fallback: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| fallback.to_string())
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Returns the default idempotent preload shim + WebGL2 Governor injected immediately after `<head>`.
pub fn build_runtime_preload_shim_script() -> &'static str {
    runtime_preload_shim_with_governor()
}

/// Builds the preload shim + WebGL2 Governor configured with pre-boot mute, adaptive DPR mode,
/// and preload flag.
pub fn build_runtime_preload_shim_script_with_options(
    initial_muted: bool,
    dpr_mode: SceneDprMode,
    preload: bool,
) -> String {
    build_runtime_preload_shim_script_with_aot(initial_muted, dpr_mode, preload, None)
}

/// Builds the preload shim + WebGL2 Governor configured with pre-boot mute, DPR mode, preload flag,
/// and optional static-at-boot [`super::scene_profiler::AotGovernorConfig`].
pub fn build_runtime_preload_shim_script_with_aot(
    initial_muted: bool,
    dpr_mode: SceneDprMode,
    preload: bool,
    aot: Option<&super::scene_profiler::AotGovernorConfig>,
) -> String {
    let body = runtime_preload_shim_with_governor();
    if !initial_muted && dpr_mode == SceneDprMode::Auto && !preload && aot.is_none() {
        return body.to_string();
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ShimCfg<'a> {
        muted: bool,
        dpr_mode: &'a str,
        preload: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        aot: Option<&'a super::scene_profiler::AotGovernorConfig>,
    }
    let cfg = ShimCfg {
        muted: initial_muted,
        dpr_mode: dpr_mode.as_str(),
        preload,
        aot,
    };
    let cfg_json = to_script_safe_json(&cfg, "{}");
    let mut out = String::with_capacity(body.len() + cfg_json.len() + 48);
    out.push_str("<script>window.__FABUSHI_SHIM_CFG__=");
    out.push_str(&cfg_json);
    out.push_str(";</script>\n");
    out.push_str(body);
    out
}

/// Builds the non-invasive Fabushi Scene Host & Unified Auto-Tour / Keyboard Takeover / Preload
/// Self-Freeze script block defining `window.__FABUSHI_SCENE_HOST__`.
pub fn build_scene_host_bridge_script(cfg: &SceneHostBridgeConfig<'_>) -> String {
    let payload = json!({
        "slug": cfg.scene_slug,
        "eventsUrl": cfg.events_url,
        "autoplayTour": cfg.autoplay_tour,
        "interactionMode": cfg.interaction_mode.as_str(),
        "tourHint": cfg.tour_hint,
        "isPlayableGame": cfg.is_playable_game,
        "initialMuted": cfg.initial_muted,
        "preload": cfg.preload,
        "dprMode": cfg.dpr_mode.as_str(),
        "capability": cfg.capability.as_str(),
    });
    let cfg_json = to_script_safe_json(&payload, "{}");
    let body = scene_host_bridge_body();
    let mut out = String::with_capacity(body.len() + cfg_json.len() + 52);
    out.push_str("<script>window.__FABUSHI_BRIDGE_CFG__=");
    out.push_str(&cfg_json);
    out.push_str(";</script>\n");
    out.push_str(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_shim_instruments_early_queue_audio_hygiene_timers_dpr_and_honest_fps() {
        let shim = build_runtime_preload_shim_script();
        for needle in [
            "window.__FABUSHI_RUNTIME_SHIM__",
            "window.__FABUSHI_WEBGL_GOVERNOR__",
            "window.__FABUSHI_CMD_QUEUE__",
            "window.__FABUSHI_SCENE_HOST__",
            "__isEarlyStub",
            "replayTour",
            "releaseWebGl",
            "AudioContext",
            "webkitAudioContext",
            "latencyHint",
            "'playback'",
            "createDynamicsCompressor",
            "__fabushiMasterGain",
            "__fabushiResumeWrapped",
            "linearRampToValueAtTime",
            "suspendAllAudio",
            "resumeAllAudio",
            "freezeRaf",
            "setTimersFrozen",
            "nativeSetTimeout",
            "nativeSetInterval",
            "devicePixelRatio",
            "setDprMode",
            "markVisualReady",
            "rollingFps = null",
            "onFramesPainted",
            "performance.now",
        ] {
            assert!(shim.contains(needle), "shim missing `{needle}`");
        }
        assert!(
            !shim.contains("rollingFps = 60"),
            "shim must not hardcode fake 60 FPS before post-ready frames"
        );
        let configured =
            build_runtime_preload_shim_script_with_options(true, SceneDprMode::Turbo, true);
        assert!(configured.contains(r#""muted":true"#));
        assert!(configured.contains(r#""dprMode":"turbo""#));
        assert!(configured.contains(r#""preload":true"#));
        assert!(configured.contains("window.__FABUSHI_WEBGL_GOVERNOR__"));

        let extreme =
            build_runtime_preload_shim_script_with_options(false, SceneDprMode::Extreme, false);
        assert!(extreme.contains(r#""dprMode":"extreme""#));
        assert_eq!(SceneDprMode::parse_str("extreme"), SceneDprMode::Extreme);
        assert_eq!(SceneDprMode::parse_str("drs"), SceneDprMode::Extreme);
        assert_eq!(SceneDprMode::Extreme.as_str(), "extreme");
        assert!(
            SceneControlCommand::SetDprMode("extreme".into())
                .to_host_eval_js()
                .contains("setDprMode(\"extreme\")")
        );
    }

    #[test]
    fn host_bridge_includes_visual_ready_queue_drain_all_tour_drivers_and_preload_safety() {
        let script = build_scene_host_bridge_script(&SceneHostBridgeConfig {
            scene_slug: "world-slices-xl",
            events_url: "/s/tok/events",
            autoplay_tour: true,
            interaction_mode: SceneInteractionMode::Browse,
            tour_hint: Some(SceneTourBridgeHint {
                supported: Some(true),
                auto_play_on_feed: Some(true),
                duration_secs: Some(100.0),
                loops: Some(true),
                mode: Some("director_api".to_string()),
                hotkey: Some("KeyT".to_string()),
                trigger_selector: Some("#launch".to_string()),
                pause_selector: Some("#bPause".to_string()),
                stops_on_user_input: Some(true),
            }),
            is_playable_game: false,
            initial_muted: false,
            preload: true,
            dpr_mode: SceneDprMode::Auto,
            capability: SceneRuntimeCapability::Interactive3D,
        });
        for needle in [
            "window.__FABUSHI_SCENE_HOST__",
            "window.__FABUSHI_CMD_QUEUE__",
            "__isEarlyStub",
            "window.__FABUSHI_TOUR__",
            "window.director",
            "window.__controls",
            "window.live",
            "window.READY",
            "visualReady: true",
            "hasVisibleLoadingOverlay",
            "isButtonActionable",
            "isPlayButtonCurrentlyPlaying",
            "playBtnActivated",
            "scheduleTourDriverProbe",
            "wakeSceneAudioHooks",
            "tour_state_changed",
            "interaction_auto_takeover",
            "first_frame_ready",
            "fabushi:tour-state",
            "fabushi:scene-command",
            "pointerdown",
            "mousedown",
            "tour_start",
            "tour_pause",
            "tour_resume",
            "tour_toggle",
            "tour_restart",
            "resume_view",
            "resumeView",
            "replayTour",
            "releaseWebGl",
            "setDprMode",
            "suspend",
            "mute",
            "unmute",
            "KeyT",
            "\"capability\":\"interactive_3d\"",
        ] {
            assert!(script.contains(needle), "bridge missing `{needle}`");
        }
    }

    #[test]
    fn script_safe_json_and_queue_safe_contract_b_helpers_format_cleanly() {
        let script = build_scene_host_bridge_script(&SceneHostBridgeConfig {
            scene_slug: "x</script><img onerror=1>",
            events_url: "/s/tok/events",
            autoplay_tour: false,
            interaction_mode: SceneInteractionMode::Explore,
            tour_hint: None,
            is_playable_game: true,
            initial_muted: true,
            preload: false,
            dpr_mode: SceneDprMode::Crisp,
            capability: SceneRuntimeCapability::KeyboardGame,
        });
        assert!(!script.contains("x</script>"));
        assert!(script.contains(r#"x<\/script>"#));
        assert!(script.contains(r#""capability":"keyboard_game""#));
        assert!(
            SceneControlCommand::SetDprMode("turbo".into())
                .to_host_eval_js()
                .contains("setDprMode(\"turbo\")")
        );
        assert!(
            SceneControlCommand::Restart
                .to_host_eval_js()
                .contains("restart()")
        );
        assert!(
            SceneControlCommand::ResumeView
                .to_host_eval_js()
                .contains("resumeView()")
        );

        let resume_unmuted = scene_resume_view_js(false, true);
        assert!(resume_unmuted.contains("resumeView({muted:false,autoTour:true})"));
        assert!(resume_unmuted.contains("__FABUSHI_CMD_QUEUE__"));

        let resume_muted = scene_resume_view_js(true, false);
        assert!(resume_muted.contains("resumeView({muted:true,autoTour:false})"));

        let mute_on = scene_set_muted_js(true);
        assert!(mute_on.contains("setMuted(true)"));
        assert!(mute_on.contains("__FABUSHI_CMD_QUEUE__"));

        let mute_off = scene_set_muted_js(false);
        assert!(mute_off.contains("setMuted(false)"));
    }
}
