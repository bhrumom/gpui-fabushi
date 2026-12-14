//! Unit and behavioral verification tests for the Static-at-Boot Zero-Flicker AOT WebGL2 Turbo
//! Governor, `window.devicePixelRatio` override, `gl.finish -> gl.flush` non-blocking intercept,
//! async parallel shader compilation, and `fabushiScene` XPC bridge transport.

use std::process::Command;

use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::runtime_html::{SceneInteractionMode, prepare_scene_html_with_options};
use super::scene_profiler::{compute_aot_governor_config, profile_scene_html};
use super::tour_bridge::{
    SceneControlCommand, SceneDprMode, SceneHostBridgeConfig, build_runtime_preload_shim_script,
    build_runtime_preload_shim_script_with_aot, build_runtime_preload_shim_script_with_options,
    build_scene_host_bridge_script,
};
use super::webgl_governor_js::{WEBGL_GOVERNOR_CACHE_EPOCH, build_webgl_governor_script};

fn extract_script_bodies(html_fragment: &str) -> Vec<String> {
    let mut bodies = Vec::new();
    let mut rest = html_fragment;
    while let Some(start) = rest.find("<script>") {
        let after_open = &rest[start + "<script>".len()..];
        let Some(end) = after_open.find("</script>") else {
            break;
        };
        bodies.push(after_open[..end].to_string());
        rest = &after_open[end + "</script>".len()..];
    }
    bodies
}

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn static_aot_governor_exports_zero_flicker_invariants_and_head_ordering() {
    assert_eq!(WEBGL_GOVERNOR_CACHE_EPOCH, "webgl-gov-v2-static-aot");
    assert_eq!(SceneDprMode::Extreme.as_str(), "extreme");
    assert_eq!(SceneDprMode::parse_str("extreme"), SceneDprMode::Extreme);
    assert_eq!(SceneDprMode::parse_str("DRS"), SceneDprMode::Extreme);
    assert_eq!(SceneDprMode::parse_str("max_fps"), SceneDprMode::Extreme);
    assert_eq!(
        serde_json::to_string(&SceneDprMode::Extreme).unwrap(),
        "\"extreme\""
    );
    assert_eq!(
        serde_json::from_str::<SceneDprMode>("\"extreme\"").unwrap(),
        SceneDprMode::Extreme
    );
    assert!(
        SceneControlCommand::SetDprMode("extreme".into())
            .to_host_eval_js()
            .contains("setDprMode(\"extreme\")")
    );

    let gov = build_webgl_governor_script();
    for needle in [
        "window.__FABUSHI_WEBGL_GOVERNOR__",
        "webgl-gov-v2-static-aot",
        "preserveDrawingBuffer",
        "powerPreference",
        "texImage2D",
        "texStorage2D",
        "renderbufferStorage",
        "renderbufferStorageMultisample",
        "framebufferTexture2D",
        "framebufferRenderbuffer",
        "viewport",
        "scissor",
        "shaderSource",
        "getShaderParameter",
        "getProgramParameter",
        "proto.finish",
        "finishesFlushed",
        "getStats",
        "recordFrame",
        "staticDprCap",
        "shadowMapsClamped",
        "floatRtsDowngraded",
        "msaaDowngraded",
        "shadersOptimized",
        "preserveDbDisabled",
    ] {
        assert!(gov.contains(needle), "governor script missing `{needle}`");
    }

    // Hard zero-flicker anti-regression assertions!
    for forbidden in [
        "desynchronized = true",
        "desynchronized: true",
        "rescaleWebGlCanvases",
        "applyCanvasBackbufferScale",
        "evaluateShadowPassSkip",
        "proto.compileShader =",
    ] {
        assert!(
            !gov.contains(forbidden),
            "governor MUST NOT reintroduce flicker/stall primitive `{forbidden}`"
        );
    }

    let raw_html = concat!(
        "<!doctype html><html><head><title>Scene</title>",
        "<script type=\"module\">import * as THREE from 'three';",
        "const r = new THREE.WebGLRenderer({ preserveDrawingBuffer: true, antialias: true });",
        "const dr = new G1(4096, 4096, { depthTexture: new Go(4096, 4096) });",
        "const ext = gl.getExtension('EXT_color_buffer_float'); function traceViewRay(){} const bloom=1; gl.finish();",
        "</script></head><body><canvas id=\"c\"></canvas></body></html>"
    );
    let prepared = prepare_scene_html_with_options(
        raw_html,
        "/s/tok/vendor/three@0.180.0/three.module.js",
        None,
        &SceneHostBridgeConfig {
            scene_slug: "world-slices-xxl",
            events_url: "/s/tok/events",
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

    let cfg_pos = prepared
        .find("window.__FABUSHI_SHIM_CFG__=")
        .expect("missing shim cfg");
    let shim_pos = prepared
        .find("window.__FABUSHI_RUNTIME_SHIM__")
        .expect("missing runtime shim");
    let gov_pos = prepared
        .find("window.__FABUSHI_WEBGL_GOVERNOR__")
        .expect("missing webgl governor");
    let scene_script_pos = prepared
        .find("import * as THREE")
        .expect("missing scene script");
    assert!(cfg_pos < shim_pos, "cfg must execute before shim");
    assert!(shim_pos < gov_pos, "shim must execute before governor");
    assert!(
        gov_pos < scene_script_pos,
        "governor MUST execute before any scene/Three.js script"
    );
    assert!(prepared.contains(r#""aot":{"#), "must inject AOT config");
    assert!(prepared.contains(r#""staticDprCap":1.0"#));
    assert!(prepared.contains(r#""shadowMapCap":1024"#));
    assert!(prepared.contains(r#""finishToFlush":true"#));
    assert!(prepared.contains("fabushiScene"));
    assert!(prepared.contains("dpr_extreme"));
}

#[test]
fn injected_js_scripts_pass_node_syntax_check() {
    if !node_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let profile = profile_scene_html("<script>new THREE.WebGLRenderer({antialias:true}); gl.finish();</script>");
    let aot = compute_aot_governor_config(&profile, "auto");
    let with_aot =
        build_runtime_preload_shim_script_with_aot(false, SceneDprMode::Auto, false, Some(&aot));
    let combined_head =
        build_runtime_preload_shim_script_with_options(true, SceneDprMode::Extreme, true);
    let default_head = build_runtime_preload_shim_script();
    let bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "world-slices-xxl",
        events_url: "/s/tok/events",
        autoplay_tour: true,
        interaction_mode: SceneInteractionMode::Browse,
        tour_hint: None,
        is_playable_game: false,
        initial_muted: false,
        preload: false,
        dpr_mode: SceneDprMode::Auto,
        capability: SceneRuntimeCapability::Interactive3D,
    });

    let mut idx = 0usize;
    for chunk in [default_head, combined_head.as_str(), with_aot.as_str(), bridge.as_str()] {
        let scripts = extract_script_bodies(chunk);
        assert!(!scripts.is_empty(), "expected at least one <script> block");
        for js in scripts {
            let path = dir.path().join(format!("script_{idx}.js"));
            idx += 1;
            std::fs::write(&path, &js).expect("write js");
            let out = Command::new("node")
                .args(["--check", path.to_str().expect("utf8 path")])
                .output()
                .expect("run node --check");
            assert!(
                out.status.success(),
                "node --check failed for script_{idx}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn static_aot_governor_enforces_all_zero_flicker_invariants_in_node_harness() {
    if !node_available() {
        return;
    }
    let shim_with_gov = build_runtime_preload_shim_script();
    let bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "world-slices-xxl",
        events_url: "/s/tok/events",
        autoplay_tour: true,
        interaction_mode: SceneInteractionMode::Browse,
        tour_hint: None,
        is_playable_game: false,
        initial_muted: false,
        preload: false,
        dpr_mode: SceneDprMode::Auto,
        capability: SceneRuntimeCapability::Interactive3D,
    });
    let head_scripts = extract_script_bodies(shim_with_gov);
    assert_eq!(head_scripts.len(), 2);
    let bridge_scripts = extract_script_bodies(&bridge);
    assert_eq!(bridge_scripts.len(), 2);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("shim.js"), &head_scripts[0]).expect("write shim");
    std::fs::write(dir.path().join("gov.js"), &head_scripts[1]).expect("write gov");
    std::fs::write(dir.path().join("bridge_cfg.js"), &bridge_scripts[0]).expect("write cfg");
    std::fs::write(dir.path().join("bridge.js"), &bridge_scripts[1]).expect("write bridge");

    let harness_path = dir.path().join("run_harness.js");
    std::fs::write(&harness_path, NODE_GOVERNOR_HARNESS_JS).expect("write harness");

    let out = Command::new("node")
        .arg(&harness_path)
        .current_dir(dir.path())
        .output()
        .expect("execute node governor harness");
    assert!(
        out.status.success(),
        "Node behavioral governor test failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const NODE_GOVERNOR_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');
const BRIDGE_CFG_SRC = fs.readFileSync('bridge_cfg.js', 'utf8');
const BRIDGE_SRC = fs.readFileSync('bridge.js', 'utf8');

const GL = {
  TEXTURE_2D: 0x0DE1, TEXTURE0: 0x84C0, RENDERBUFFER: 0x8D41,
  FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
  COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
  DEPTH_COMPONENT32F: 0x8CAC, RGBA32F: 0x8814, RGBA16F: 0x881A, RGBA8: 0x8058,
  RGBA: 0x1908, R8: 0x8229, RED: 0x1903, UNSIGNED_BYTE: 0x1401, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
  DEPTH_BUFFER_BIT: 0x0100, TRIANGLES: 0x0004
};

function createEnv(dprMode, nativeDpr, aot, withWebkitXpc) {
  let nowMs = 1000;
  const listeners = Object.create(null);
  const fetchCalls = [];
  const xpcCalls = [];
  const intervals = [];
  const rafQueue = [];

  class MockWebGL2RenderingContext {
    constructor(canvas, opts) {
      this.canvas = canvas;
      this.ctxAttrs = opts;
      this.calls = [];
      this.shaderSources = new Map();
      this.compileFailures = new Set();
      this.failNextCompiledText = null;
      this.texDims = new Map();
      this.rbDims = new Map();
      this.boundTex = null;
      this.boundRb = null;
      this.finishCalls = 0;
      this.flushCalls = 0;
      this.getShaderParamCalls = 0;
    }
    activeTexture(u) { this.calls.push(['activeTexture', u]); }
    bindTexture(t, tex) { if (t === GL.TEXTURE_2D) this.boundTex = tex; }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) { this.calls.push(['bindFramebuffer', t, fbo]); }
    deleteFramebuffer() {}
    texImage2D(t, lvl, ifmt, w, h, border, fmt, type, pixels) {
      if (this.boundTex) this.texDims.set(this.boundTex, { ifmt, w, h, fmt, type });
      this.calls.push(['texImage2D', ifmt, w, h, fmt, type, pixels === null]);
    }
    texStorage2D(t, lvls, ifmt, w, h) {
      if (this.boundTex) this.texDims.set(this.boundTex, { ifmt, w, h });
      this.calls.push(['texStorage2D', ifmt, w, h]);
    }
    renderbufferStorage(t, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples: 0 });
      this.calls.push(['renderbufferStorage', ifmt, w, h]);
    }
    renderbufferStorageMultisample(t, samples, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples });
      this.calls.push(['renderbufferStorageMultisample', samples, ifmt, w, h]);
    }
    framebufferTexture2D(t, att, tt, tex, lvl) { this.calls.push(['framebufferTexture2D', t, att, tex]); }
    framebufferRenderbuffer(t, att, rbt, rb) { this.calls.push(['framebufferRenderbuffer', t, att, rb]); }
    viewport(x, y, w, h) { this.calls.push(['viewport', x, y, w, h]); }
    scissor(x, y, w, h) { this.calls.push(['scissor', x, y, w, h]); }
    clear(mask) { this.calls.push(['clear', mask]); }
    drawElements(m, c, t, o) { this.calls.push(['drawElements', m, c]); }
    finish() { this.finishCalls += 1; }
    flush() { this.flushCalls += 1; }
    createShader(type) { return { id: Math.random(), type }; }
    shaderSource(sh, src) { this.shaderSources.set(sh, src); }
    compileShader(sh) {
      const src = this.shaderSources.get(sh) || '';
      if (this.failNextCompiledText && src.includes(this.failNextCompiledText)) this.compileFailures.add(sh);
      else this.compileFailures.delete(sh);
    }
    getShaderParameter(sh, pname) {
      this.getShaderParamCalls += 1;
      if (pname === GL.COMPILE_STATUS) return !this.compileFailures.has(sh);
      return true;
    }
    attachShader() {}
    detachShader() {}
    deleteProgram() {}
    linkProgram() {}
    getProgramParameter(p, pname) { return true; }
  }

  class MockHTMLCanvasElement {
    constructor() {
      this._w = 300; this._h = 150;
      this.widthSets = 0; this.heightSets = 0;
      this.clientWidth = 1280; this.clientHeight = 720;
      this.isConnected = true; this.style = {};
    }
    get width() { return this._w; }
    set width(v) { this.widthSets += 1; this._w = v; }
    get height() { return this._h; }
    set height(v) { this.heightSets += 1; this._h = v; }
    hasAttribute() { return false; }
    setAttribute() {}
    focus() {}
    getContext(type, opts) { return new MockWebGL2RenderingContext(this, opts); }
  }

  const sandbox = {
    console, Math, Object, Array, Map, Set, WeakMap, RegExp, Number, String, Boolean, Promise, JSON, Reflect,
    parseInt, parseFloat, isFinite,
    Event: function(t) { this.type = t; },
    CustomEvent: function(t, init) { this.type = t; this.detail = init && init.detail; },
    KeyboardEvent: function(t, init) { this.type = t; Object.assign(this, init || {}); },
    HTMLCanvasElement: MockHTMLCanvasElement,
    WebGL2RenderingContext: MockWebGL2RenderingContext,
    performance: { now: () => nowMs },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: (fn, ms) => { intervals.push({ fn, ms }); return intervals.length; },
    clearInterval: () => {},
    requestAnimationFrame: (cb) => { rafQueue.push(cb); return rafQueue.length; },
    cancelAnimationFrame: () => {},
    fetch: (url, opts) => { fetchCalls.push({ url, body: JSON.parse(opts.body) }); return Promise.resolve(); },
    devicePixelRatio: nativeDpr,
    innerWidth: 1280,
    innerHeight: 720,
    __FABUSHI_SHIM_CFG__: { muted: false, dprMode, preload: false, aot: aot || undefined },
    addEventListener: (ev, fn) => { (listeners[ev] = listeners[ev] || []).push(fn); },
    dispatchEvent: (ev) => { (listeners[ev.type] || []).forEach(fn => fn(ev)); },
    focus: () => {},
    postMessage: () => {},
    document: {
      readyState: 'complete',
      body: { children: [], hasAttribute: () => false, setAttribute: () => {}, focus: () => {} },
      activeElement: null,
      addEventListener: () => {},
      dispatchEvent: () => {},
      querySelector: () => null,
      querySelectorAll: () => []
    }
  };
  if (withWebkitXpc) {
    sandbox.webkit = { messageHandlers: { fabushiScene: { postMessage: (msg) => xpcCalls.push(JSON.parse(msg)) } } };
  }
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  return { sandbox, ctx, fetchCalls, xpcCalls, intervals, rafQueue, advanceMs: (dt) => { nowMs += dt; } };
}

// 1. Heavy scene AOT (world-slices-xxl profile): DPR=1.0, shadow=1024, NO desynchronized, NO PID resize, gl.finish->flush, async compileShader
{
  const heavyAot = {
    staticDprCap: 1.0, shadowMapCap: 1024, downgradeFloatRt: true,
    disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 86
  };
  const env = createEnv('auto', 2.0, heavyAot, false);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  assert.strictEqual(w.devicePixelRatio, 1.0, 'heavy scene DPR statically capped to 1.0 before boot');

  const canvas = new w.HTMLCanvasElement();
  const gl = canvas.getContext('webgl2', { preserveDrawingBuffer: true, antialias: true, desynchronized: true });
  assert.strictEqual(gl.ctxAttrs.preserveDrawingBuffer, false);
  assert.strictEqual(gl.ctxAttrs.powerPreference, 'high-performance');
  assert.strictEqual(gl.ctxAttrs.desynchronized, false, 'MUST NEVER allow desynchronized: true');
  assert.strictEqual(gl.ctxAttrs.antialias, false, 'heavy AOT disables AA');

  // Canvas set once by scene; 60 slow frames MUST NOT mutate canvas.width or canvas.height!
  canvas.width = 1280; canvas.height = 720;
  const setsBefore = canvas.widthSets + canvas.heightSets;
  for (let i = 0; i < 60; i++) { env.advanceMs(35); gov.recordFrame(35); }
  assert.strictEqual(canvas.widthSets + canvas.heightSets, setsBefore, 'zero runtime canvas reallocations!');
  assert.strictEqual(canvas.width, 1280);
  assert.strictEqual(canvas.height, 720);

  // gl.finish() redirects to gl.flush() without stalling GPU pipeline
  gl.finish();
  gl.finish();
  assert.strictEqual(gl.finishCalls, 0);
  assert.strictEqual(gl.flushCalls, 2);
  assert.strictEqual(gov.getStats().finishesFlushed, 2);

  // 2048x2048 shadow map clamped to 1024x1024 + paired R8 color synced + viewport remapped
  const shFbo = { id: 'sh' }, shCol = { id: 'shCol' }, shDep = { id: 'shDep' };
  gl.bindTexture(GL.TEXTURE_2D, shCol);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.R8, 2048, 2048, 0, GL.RED, GL.UNSIGNED_BYTE, null);
  gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, shCol, 0);
  gl.bindTexture(GL.TEXTURE_2D, shDep);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2048, 2048);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shDep, 0);
  assert.strictEqual(gl.texDims.get(shDep).w, 1024);
  assert.strictEqual(gl.texDims.get(shCol).w, 1024);
  gl.calls.length = 0;
  gl.viewport(0, 0, 2048, 2048);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'viewport'), ['viewport', 0, 0, 1024, 1024]);

  // Shadow draws NEVER skipped (zero 15 Hz shadow strobing!)
  for (let f = 0; f < 10; f++) {
    gl.calls.length = 0;
    gl.clear(GL.DEPTH_BUFFER_BIT);
    gl.drawElements(GL.TRIANGLES, 300, 0, 0);
    assert.ok(gl.calls.some(c => c[0] === 'drawElements'), 'shadow pass must never be skipped');
  }
  assert.strictEqual(gov.getStats().shadowPassesSkipped, 0);

  // Full-screen RGBA32F downgraded to RGBA16F
  const hdrTex = { id: 'hdr' };
  gl.bindTexture(GL.TEXTURE_2D, hdrTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 1280, 720, 0, GL.RGBA, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(hdrTex).ifmt, GL.RGBA16F);
  assert.strictEqual(gl.texDims.get(hdrTex).type, GL.HALF_FLOAT);

  // Parallel shader compile: compileShader MUST NOT call getShaderParameter synchronously!
  const aoSrc = 'uniform sampler2D tDepth; void main(){ float occ=0.0; const int S = 14; for (int i = 0; i < S; i++) occ+=0.1; gl_FragColor=vec4(occ); }';
  const sh = gl.createShader(GL.FRAGMENT_SHADER);
  gl.failNextCompiledText = 'const int S = 8;';
  gl.shaderSource(sh, aoSrc);
  gl.compileShader(sh);
  assert.strictEqual(gl.getShaderParamCalls, 0, 'compileShader MUST stay 100% async!');
  // Lazy self-heal ONLY when scene checks COMPILE_STATUS:
  assert.strictEqual(gl.getShaderParameter(sh, GL.COMPILE_STATUS), true);
  assert.strictEqual(gl.shaderSources.get(sh), aoSrc, 'reverts to original GLSL on lazy status check');
}

// 2. macOS WKScriptMessageHandler fabushiScene XPC preference + pause/resume rAF freeze
{
  const env = createEnv('auto', 2.0, null, true);
  vm.runInContext(BRIDGE_CFG_SRC, env.ctx);
  vm.runInContext(BRIDGE_SRC, env.ctx);
  const host = env.sandbox.__FABUSHI_SCENE_HOST__;
  const shim = env.sandbox.__FABUSHI_RUNTIME_SHIM__;

  host.command('pause');
  assert.strictEqual(shim.isRafFrozen(), true, 'pause freezes rAF');
  host.command('resume');
  assert.strictEqual(shim.isRafFrozen(), false, 'resume unfreezes rAF');

  host.command('dpr_extreme');
  assert.ok(env.xpcCalls.length > 0, 'must route bridge events over fabushiScene XPC when available');
  assert.strictEqual(env.fetchCalls.length, 0, 'must not duplicate via HTTP fetch when XPC handled it');
  assert.strictEqual(env.xpcCalls[env.xpcCalls.length - 1].kind, 'tour_state_changed');
}

console.log('ALL STATIC AOT ZERO-FLICKER WEBGL2 INVARIANTS PASSED!');
"#;
