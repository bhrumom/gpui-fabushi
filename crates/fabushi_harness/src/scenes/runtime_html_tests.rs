#![cfg(test)]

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

#[test]
fn warm_prepared_cache_and_token_patch_latency_is_sub_millisecond() {
    use std::time::Instant;
    use super::super::fapp_cache::{PreparedHtmlCacheKey, PreparedResponseCache};
    use super::super::fapp_serve_helpers::SceneRuntimeCapability;

    let heavy_html = format!(
        concat!(
            "<!doctype html><html><head><title>Perf Scene</title>",
            r#"<script type="importmap">{{"imports":{{"three":"https://cdn.jsdelivr.net/npm/three@0.174.0/build/three.module.js"}}}}</script>"#,
            "</head><body><canvas id=\"c\"></canvas><script type=\"module\">",
            "const r = new THREE.WebGLRenderer({{ preserveDrawingBuffer: true }});",
            "{}</script></body></html>"
        ),
        "new ShaderMaterial({fragmentShader:'void main(){gl_FragColor=vec4(1.);}'});\n".repeat(120)
    );
    let session_tok = "0123456789abcdef0123456789abcdef";
    let vendor_tpl = format!("/s/{PREPARED_TOKEN_PLACEHOLDER}/vendor/three@0.180.0/three.module.js");
    let events_tpl = format!("/s/{PREPARED_TOKEN_PLACEHOLDER}/events");
    let prepared = prepare_scene_html_with_options(
        &heavy_html,
        &vendor_tpl,
        None,
        &SceneHostBridgeConfig {
            scene_slug: "warm-cache-proof",
            events_url: &events_tpl,
            autoplay_tour: true,
            interaction_mode: SceneInteractionMode::Browse,
            tour_hint: None,
            is_playable_game: false,
            initial_muted: false,
            preload: false,
            dpr_mode: SceneDprMode::Auto,
            capability: SceneRuntimeCapability::Interactive3D,
        },
    );
    let out = finalize_prepared_html(
        prepared,
        session_tok,
        true,
        "\"etag-1\"".into(),
        "default-src 'self'".into(),
    );
    let tpl = out.disk_template.expect("disk template offsets");
    let cache = PreparedResponseCache::default();
    let key = PreparedHtmlCacheKey {
        app_or_slug: "io.fabushi.warm-cache-proof".into(),
        slot: "ram",
        sha256: "a".repeat(64),
        interaction: SceneInteractionMode::Browse,
        autoplay_tour: true,
        muted: false,
        preload: false,
        dpr: SceneDprMode::Auto,
    };
    cache.insert_html(key.clone(), out.cached);

    // Warm up 5 iterations, then measure 100 warm L1 cache hits + 100 warm O(K) token patches!
    for _ in 0..5 {
        assert!(cache.get_html(&key).is_some());
    }
    let mut l1_us = Vec::with_capacity(100);
    let mut patch_us = Vec::with_capacity(100);
    let mut scratch = tpl.template_bytes.clone();
    for _ in 0..100 {
        let t0 = Instant::now();
        let hit = cache.get_html(&key).expect("warm L1 cache hit");
        l1_us.push(t0.elapsed().as_micros());
        assert!(!hit.body.is_empty());

        scratch.copy_from_slice(&tpl.template_bytes);
        let t1 = Instant::now();
        assert!(patch_token_offsets_in_place(&mut scratch, &tpl.token_offsets, session_tok));
        patch_us.push(t1.elapsed().as_micros());
    }
    l1_us.sort_unstable();
    patch_us.sort_unstable();
    let l1_avg = l1_us.iter().sum::<u128>() / l1_us.len() as u128;
    let l1_p95 = l1_us[94];
    let patch_avg = patch_us.iter().sum::<u128>() / patch_us.len() as u128;
    let patch_p95 = patch_us[94];
    eprintln!("WARM_L1_CACHE_US avg={l1_avg}us p95={l1_p95}us | PATCH_TOKEN_US avg={patch_avg}us p95={patch_p95}us");
    assert!(l1_avg < 200 && l1_p95 < 1000, "L1 cache hit too slow: avg={l1_avg}us p95={l1_p95}us");
    assert!(patch_avg < 200 && patch_p95 < 1000, "O(K) token patch too slow: avg={patch_avg}us p95={patch_p95}us");
}
