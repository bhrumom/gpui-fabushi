//! Unified Fabushi Code Scenes & Interactive `.fapp` Runtime Kernel (`fabushi_harness::scenes`).
//!
//! Single authoritative Layer-1 engine shared by Desktop, Server, and Agents:
//! - Complete offline Three.js r180 ES module pair (`three.module.min.js` + `three.core.min.js`)
//!   plus 27 transitive `examples/jsm/*` addon modules (`THREE_R180_MIT_LICENSE`)
//! - Fail-closed URL & HTML bundle validation
//! - Sandboxed loopback scene & multi-file `.fapp` runtime server (`127.0.0.1:0` with 128-bit
//!   CSPRNG path token) supporting live interactive HTML/Canvas/WebGL/WebGPU/Three.js scenes,
//!   verified offline `.fapp` UI plugins + `fabushi.host.v1` JSON-RPC, video toggle, unified
//!   Auto-Tour Detection & Seamless Interactive Takeover bridge, and JS/WebGL error telemetry
//! - Host-verified `fabushi_scene_publish` Bot tool specification & argument validator

pub mod disk_cache;
mod fapp_cache;
pub mod fapp_serve;
mod fapp_serve_helpers;
mod fapp_serve_profile;
pub mod origin_store;
pub mod poster_cache;
mod prepared_disk_cache;
pub mod ram_stream;
mod ram_stream_aot;
mod ram_stream_hydrate;
pub mod runtime_html;
pub mod runtime_server;
mod runtime_server_handlers;
pub mod scene_profiler;
pub mod tools;
pub mod tour_bridge;
mod tour_bridge_js;
mod tour_bridge_ready_js;
mod tour_bridge_shim_js;
pub mod vendor;
mod webgl_governor_drs_js;
pub mod webgl_governor_glsl_js;
pub mod webgl_governor_js;
mod webgl_governor_patch_js;
mod webgl_governor_shader_patch_js;
#[cfg(test)]
mod bridge_lifecycle_tests;
#[cfg(test)]
mod webgl_governor_tests;
#[cfg(test)]
mod webgl_governor_v4_edge_tests;
#[cfg(test)]
mod webgl_governor_v4_fleet_tests;
#[cfg(test)]
mod webgl_governor_v4_m4_tests;
#[cfg(test)]
mod webgl_governor_v4_tests;

pub use disk_cache::{
    DEFAULT_SCENE_DISK_CACHE_MAX_BYTES, DEFAULT_SCENE_DISK_CACHE_MAX_ENTRIES,
    MAX_SCENE_DISK_CACHE_ENTRY_BYTES, SceneDiskCache, SceneDiskCacheEntry, SceneDiskCacheKey,
    SceneDiskCacheMeta,
};
pub use fapp_serve::{
    FappRpcHandler, SceneRuntimeCapability, build_fapp_head_bridge_script,
    build_fapp_loopback_csp, detect_scene_runtime_capability, resolve_effective_fapp_playback,
    rewrite_fapp_html_root_paths, rewrite_fapp_html_root_paths_cow, tour_hint_from_manifest,
};
pub use poster_cache::{
    DEFAULT_POSTER_DISK_MAX_BYTES, DEFAULT_POSTER_RAM_MAX_BYTES, MAX_POSTER_ENTRY_BYTES,
    ScenePosterCache,
};
pub use crate::apps::package::PreHashedFappBytes;
pub use ram_stream::{
    BIDIRECTIONAL_PREHYDRATE_WINDOW, MAX_RAM_FAPP_ENTRIES, MAX_RAM_FAPP_STORE_BYTES,
    MAX_RAM_STREAM_ASSET_BYTES, MAX_SINGLE_RTT_FAPP_ARCHIVE_BYTES, RamFappMountStore,
    RamFetchedFappArchive, RamMountedApp, RamMountedAppSummary, RamMountedAsset,
    RamStreamMountSpec, RamStreamedAsset, RemoteFappAppHint, RemoteFappArchiveFetcher,
    RemoteFappArchiveFetcherWithSha, RemoteFappMountRequest, RemoteStreamAssetFetcher,
    bidirectional_neighbor_indices, select_bidirectional_window, should_prefer_single_rtt_archive,
};
pub use runtime_html::{
    SceneInteractionMode, prepare_scene_html_for_runtime,
    prepare_scene_html_for_runtime_with_options, prepare_scene_html_with_options,
    render_video_stage_html, rewrite_threejs_vendor_urls, rewrite_threejs_vendor_urls_cow,
};
pub use runtime_server::{
    DynamicSceneRegistration, LocalSceneRuntimeServer, SceneBridgeEvent, SceneBridgeEventKind,
    SceneRuntimeUrlOptions,
};
pub use scene_profiler::{
    AotGovernorConfig, MAX_MULTI_FILE_PROFILE_JS_FILES, MAX_MULTI_FILE_PROFILE_TOTAL_BYTES,
    MULTI_FILE_PROFILE_INDEX_THRESHOLD_BYTES, ScenePerfProfile, compute_aot_governor_config,
    is_profileable_bundle_js_asset, profile_scene_chunks, profile_scene_html,
    profile_scene_html_with_assets, profile_verified_fapp_package,
};
pub use tools::{
    MAX_SCENE_TOOL_CONTROLS_HINT_CHARS, MAX_SCENE_TOOL_DESCRIPTION_CHARS,
    MAX_SCENE_TOOL_DURATION_SECS, MAX_SCENE_TOOL_SUBTITLE_CHARS, MAX_SCENE_TOOL_TAG_CHARS,
    MAX_SCENE_TOOL_TAGS, MAX_SCENE_TOOL_TECH_STACK, MAX_SCENE_TOOL_TITLE_CHARS,
    ParsedSceneToolCall, SCENE_TOOL_NAME_PUBLISH, SCENE_TOOL_NAMES, SCENE_TOOL_SCENE_NAME,
    ScenePublishArgs, SceneToolSpec, is_scene_tool, normalize_scene_runtime_kind,
    parse_scene_publish_args, parse_scene_tool_call, register_scene_tools_into_catalog,
    scene_tool_specs,
};
pub use tour_bridge::{
    SceneControlCommand, SceneDprMode, SceneHostBridgeConfig, SceneTourBridgeHint,
    build_runtime_preload_shim_script, build_runtime_preload_shim_script_with_aot,
    build_runtime_preload_shim_script_with_options, build_scene_host_bridge_script,
    scene_clear_preload_flag_js, scene_resume_view_js, scene_set_evicting_js,
    scene_set_host_scroll_ownership_js, scene_set_muted_js, scene_set_swipe_lock_until_js,
};
pub use vendor::{
    BUNDLED_THREE_R180_ADDON_PATHS, THREE_R180_ADDONS_PREFIX, THREE_R180_MIT_LICENSE,
    THREE_R180_VENDOR_PREFIX, bundled_three_r180_addon_paths, bundled_three_r180_core_js,
    bundled_three_r180_module_js, prewarm_vendor_three_assets, resolve_vendor_three_addon,
    resolve_vendor_three_asset, three_core_js_bytes, three_module_js_bytes,
};
pub use webgl_governor_js::{WEBGL_GOVERNOR_CACHE_EPOCH, build_webgl_governor_script};

/// Maximum accepted scene HTML bundle size (2 MiB).
pub const MAX_SCENE_HTML_BUNDLE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum slug length.
pub const MAX_SCENE_SLUG_LEN: usize = 64;

/// Sanitizes a human title or raw slug into a safe URL-friendly lowercase kebab-case slug.
pub fn sanitize_scene_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SCENE_SLUG_LEN));
    let mut prev_dash = true;
    for ch in raw.trim().chars() {
        if out.len() >= MAX_SCENE_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "code-scene".to_string()
    } else {
        out
    }
}

/// Validates an external scene resource URL (`video_url`, `cover_image_url`, `source_repo_url`).
///
/// Allows either:
/// - Strict relative server asset paths under `/api/v1/fabushi/scenes/assets/` or `/api/v1/media/`
/// - Public HTTP(S) URLs vetted fail-closed via `browser_policy::is_public_http_url` (blocking
///   private LAN, loopback, IMDS, `file://`, `javascript:`, `data:`, and credentialed URLs).
pub fn validate_scene_resource_url(raw: &str, field_name: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field_name} cannot be empty"));
    }
    if trimmed.len() > 2048 {
        return Err(format!("{field_name} exceeds maximum length of 2048 bytes"));
    }
    if trimmed.starts_with("/api/v1/fabushi/scenes/assets/")
        || trimmed.starts_with("/api/v1/media/")
    {
        if trimmed.contains("..") || trimmed.contains('\\') || trimmed.chars().any(char::is_control)
        {
            return Err(format!("{field_name} contains unsafe relative path tokens"));
        }
        return Ok(trimmed.to_string());
    }
    if !browser_policy::is_public_http_url(trimmed) {
        return Err(format!(
            "{field_name} must be a public http(s) URL (private/loopback/local schemes blocked)"
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates a user-submitted or Bot-submitted HTML scene bundle before storing or rendering it.
pub fn validate_scene_html_bundle(html: &str) -> Result<String, String> {
    let trimmed = html.trim();
    if trimmed.is_empty() {
        return Err("html_bundle cannot be empty".to_string());
    }
    if trimmed.len() > MAX_SCENE_HTML_BUNDLE_BYTES {
        return Err(format!(
            "html_bundle exceeds maximum size of {} bytes",
            MAX_SCENE_HTML_BUNDLE_BYTES
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let looks_like_html = lower.contains("<html")
        || lower.contains("<!doctype")
        || lower.contains("<canvas")
        || lower.contains("<script")
        || lower.contains("<svg")
        || lower.contains("<div");
    if !looks_like_html {
        return Err(
            "html_bundle must contain valid HTML markup (e.g. <!doctype html>, <canvas>, or <script>)"
                .to_string(),
        );
    }
    // Block raw file:// links or host-bridge injection attempts inside untrusted community scenes.
    if lower.contains("file:///") || lower.contains("fabushi-app://") {
        return Err(
            "html_bundle may not reference local file:// or fabushi-app:// URIs".to_string(),
        );
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_slug_normalizes_and_bounds() {
        assert_eq!(
            sanitize_scene_slug("Harmonic Wave Field (WebGL2)!"),
            "harmonic-wave-field-webgl2"
        );
        assert_eq!(sanitize_scene_slug("   ---   "), "code-scene");
        let long = "a".repeat(120);
        assert_eq!(sanitize_scene_slug(&long).len(), MAX_SCENE_SLUG_LEN);
    }

    #[test]
    fn validate_scene_url_blocks_ssrf_and_allows_public_and_safe_assets() {
        assert!(
            validate_scene_resource_url("https://example.com/demos/wave-garden", "source_repo_url")
                .is_ok()
        );
        assert!(
            validate_scene_resource_url("/api/v1/media/scenes/wave-poster.jpg", "cover_image_url")
                .is_ok()
        );
        assert!(validate_scene_resource_url("http://127.0.0.1:8080/x", "video_url").is_err());
        assert!(
            validate_scene_resource_url("http://169.254.169.254/latest", "video_url").is_err()
        );
        assert!(validate_scene_resource_url("file:///etc/passwd", "video_url").is_err());
        assert!(
            validate_scene_resource_url("/api/v1/fabushi/scenes/assets/../secret", "cover")
                .is_err()
        );
    }

    #[test]
    fn validate_html_bundle_accepts_scene_and_rejects_invalid() {
        assert!(
            validate_scene_html_bundle(
                "<!doctype html><html><body><canvas></canvas></body></html>"
            )
            .is_ok()
        );
        assert!(validate_scene_html_bundle("").is_err());
        assert!(validate_scene_html_bundle("plain text without markup").is_err());
        assert!(
            validate_scene_html_bundle("<script>fetch('file:///etc/passwd')</script>").is_err()
        );
    }
}
