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
    assert_eq!(WEBGL_GOVERNOR_CACHE_EPOCH, "webgl-gov-v4-adaptive-120hz");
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
        "webgl-gov-v4-adaptive-120hz",
        "preserveDrawingBuffer",
        "powerPreference",
        "texImage2D",
        "texSubImage2D",
        "generateMipmap",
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
        "auxFbosScaled",
        "floatRtsDowngraded",
        "msaaDowngraded",
        "shadersOptimized",
        "preserveDbDisabled",
        "canvasUploadsCoalesced",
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
  DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC,
  RGBA32F: 0x8814, RGB32F: 0x8815, RGBA16F: 0x881A, RGB16F: 0x881B, RGBA8: 0x8058,
  RGBA: 0x1908, RGB: 0x1907, R8: 0x8229, RED: 0x1903,
  UNSIGNED_BYTE: 0x1401, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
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
      this.texUploadCalls = 0;
      this.texSubUploadCalls = 0;
      this.mipmapCalls = 0;
      this.getShaderParamCalls = 0;
    }
    activeTexture(u) { this.calls.push(['activeTexture', u]); }
    bindTexture(t, tex) { if (t === GL.TEXTURE_2D) this.boundTex = tex; }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) { this.calls.push(['bindFramebuffer', t, fbo]); }
    deleteFramebuffer() {}
    texImage2D() {
      this.texUploadCalls += 1;
      if (arguments.length === 9) {
        const [t, lvl, ifmt, w, h, border, fmt, type, pixels] = arguments;
        if (this.boundTex && lvl === 0) this.texDims.set(this.boundTex, { ifmt, w, h, fmt, type, hasData: pixels !== null });
        this.calls.push(['texImage2D', ifmt, w, h, fmt, type, pixels === null]);
      } else {
        this.calls.push(['texImage2D6', arguments[2], arguments[3], arguments[4]]);
      }
    }
    texSubImage2D() {
      this.texSubUploadCalls += 1;
      this.calls.push(['texSubImage2D', arguments.length]);
    }
    generateMipmap(t) {
      this.mipmapCalls += 1;
      this.calls.push(['generateMipmap', t]);
    }
    texStorage2D(t, lvls, ifmt, w, h) {
      if (this.boundTex) this.texDims.set(this.boundTex, { ifmt, w, h, lvls });
      this.calls.push(['texStorage2D', ifmt, w, h, lvls]);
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
    constructor(w, h) {
      this.tagName = 'CANVAS';
      this._w = w || 300; this._h = h || 150;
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
    getContext(type, opts) {
      if (String(type).toLowerCase() === '2d') return { fillRect: () => {} };
      return new MockWebGL2RenderingContext(this, opts);
    }
  }

  const sandbox = {
    console, Math, Object, Array, ArrayBuffer, Float32Array, Uint8Array, Map, Set, WeakMap, RegExp, Number, String, Boolean, Promise, JSON, Reflect,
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

// 1. Heavy scene AOT: DPR=1.0, shadow=1024, RGBA32F/RGB32F blind-spot fixes, Canvas2D coalescer, optimizeFragmentGlsl v3
{
  const heavyAot = {
    staticDprCap: 1.0, shadowMapCap: 1024, downgradeFloatRt: true,
    disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 86
  };
  const env = createEnv('auto', 2.0, heavyAot, false);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  assert.strictEqual(gov.version, 'webgl-gov-v4-adaptive-120hz');
  assert.strictEqual(w.devicePixelRatio, 1.0, 'heavy scene DPR statically capped to 1.0 before boot');

  const canvas = new w.HTMLCanvasElement();
  const gl = canvas.getContext('webgl2', { preserveDrawingBuffer: true, antialias: true, desynchronized: true });
  assert.strictEqual(gl.ctxAttrs.preserveDrawingBuffer, false);
  assert.strictEqual(gl.ctxAttrs.powerPreference, 'high-performance');
  assert.strictEqual(gl.ctxAttrs.desynchronized, false, 'MUST NEVER allow desynchronized: true');
  assert.strictEqual(gl.ctxAttrs.antialias, false, 'heavy AOT disables AA');

  canvas.width = 1280; canvas.height = 720;
  const setsBefore = canvas.widthSets + canvas.heightSets;
  for (let i = 0; i < 60; i++) { env.advanceMs(35); gov.recordFrame(35); }
  assert.strictEqual(canvas.widthSets + canvas.heightSets, setsBefore, 'zero runtime canvas reallocations!');

  // gl.finish() redirects to gl.flush() without stalling GPU pipeline
  gl.finish(); gl.finish();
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

  // RGBA32F/RGB32F blind-spot fix: 2x2 boot stubs AND 512x512/1024x1024 pow2 square empty RTs downgrade,
  // while 1D LUTs (256x1 / 1x256) and non-null CPU Float32Array uploads remain untouched!
  const stub2x2 = { id: '2x2' }, pow512 = { id: '512' }, rb1024 = { id: 'rb1024' }, lut1d = { id: 'lut' }, cpuTex = { id: 'cpu' };
  gl.bindTexture(GL.TEXTURE_2D, stub2x2);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 2, 2, 0, GL.RGBA, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(stub2x2).ifmt, GL.RGBA16F);
  assert.strictEqual(gl.texDims.get(stub2x2).type, GL.HALF_FLOAT);

  const powFbo = { id: 'powFbo' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, powFbo);
  gl.bindTexture(GL.TEXTURE_2D, pow512);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGB32F, 512, 512);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  assert.strictEqual(gl.texDims.get(pow512).ifmt, GL.RGB16F);
  const nonFboStorage = { id: 'nonFbo32f' };
  gl.bindTexture(GL.TEXTURE_2D, nonFboStorage);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGB32F, 512, 512);
  assert.strictEqual(gl.texDims.get(nonFboStorage).ifmt, GL.RGB32F, 'non-FBO texStorage2D float DataTexture stays 32F');

  gl.bindRenderbuffer(GL.RENDERBUFFER, rb1024);
  gl.renderbufferStorage(GL.RENDERBUFFER, GL.RGBA32F, 1024, 1024);
  assert.strictEqual(gl.rbDims.get(rb1024).ifmt, GL.RGBA16F);

  gl.bindTexture(GL.TEXTURE_2D, lut1d);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 256, 1, 0, GL.RGBA, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(lut1d).ifmt, GL.RGBA32F, '1D LUT must NOT be downgraded');

  gl.bindTexture(GL.TEXTURE_2D, cpuTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 32, 32, 0, GL.RGBA, GL.FLOAT, new Float32Array(32 * 32 * 4));
  assert.strictEqual(gl.texDims.get(cpuTex).ifmt, GL.RGBA32F, 'non-null CPU Float32Array data must stay untouched');
  assert.strictEqual(gl.texDims.get(cpuTex).type, GL.FLOAT);

  // Dynamic Large Canvas2D -> WebGL Texture Upload Coalescer (1536x1152 >= 512x384):
  // First 2 uploads allowed unconditionally; subsequent uploads within 160ms coalesced + generateMipmap skipped!
  const hudCanvas = new w.HTMLCanvasElement(1536, 1152);
  const hudTex = { id: 'hudTex' };
  gl.bindTexture(GL.TEXTURE_2D, hudTex);
  const upBefore = gl.texUploadCalls, subBefore = gl.texSubUploadCalls, mipBefore = gl.mipmapCalls;
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, GL.RGBA, GL.UNSIGNED_BYTE, hudCanvas);
  gl.generateMipmap(GL.TEXTURE_2D);
  env.advanceMs(16);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, GL.RGBA, GL.UNSIGNED_BYTE, hudCanvas);
  gl.generateMipmap(GL.TEXTURE_2D);
  assert.strictEqual(gl.texUploadCalls - upBefore, 1, 'upload #1 allowed');
  assert.strictEqual(gl.texSubUploadCalls - subBefore, 1, 'upload #2 allowed');
  assert.strictEqual(gl.mipmapCalls - mipBefore, 2, 'mipmaps allowed on uncoalesced uploads');

  for (let f = 0; f < 8; f++) {
    env.advanceMs(16); // +128ms total (< 160ms)
    gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, GL.RGBA, GL.UNSIGNED_BYTE, hudCanvas);
    gl.generateMipmap(GL.TEXTURE_2D);
  }
  assert.strictEqual(gl.texSubUploadCalls - subBefore, 1, '8 rapid frames coalesced!');
  assert.strictEqual(gl.mipmapCalls - mipBefore, 2, 'generateMipmap skipped on coalesced frames!');
  assert.strictEqual(gov.getStats().canvasUploadsCoalesced, 8);

  env.advanceMs(40); // total 168ms >= 160ms -> next upload allowed!
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, GL.RGBA, GL.UNSIGNED_BYTE, hudCanvas);
  gl.generateMipmap(GL.TEXTURE_2D);
  assert.strictEqual(gl.texSubUploadCalls - subBefore, 2, 'upload after >= 160ms allowed');
  assert.strictEqual(gl.mipmapCalls - mipBefore, 3, 'generateMipmap resumes on fresh upload');

  // optimizeFragmentGlsl v3: governs >= 12 loops (`0..<N` AND `1..<=N`), skips `uLights[...]` and `/N.`
  const ao12 = gov.optimizeFragmentGlsl(
    'uniform sampler2D tDepth; void main(){ float occ=0.0, s=0.0; for (int j = 0; j < 12; j++) { occ += 0.1; s += 1.0; } gl_FragColor=vec4(occ/s); }'
  );
  assert.ok(ao12.includes('for (int j = 0; j < 8; j++)'), '12-tap SSAO governed to 8 in auto: ' + ao12);

  const cloud14 = gov.optimizeFragmentGlsl(
    'uniform float uFog; void main(){ vec3 p=vec3(0.0); float acc=0.0; for (int j = 0; j < 14; j++) { acc += cloudDeck(p); } gl_FragColor=vec4(acc); }'
  );
  assert.ok(cloud14.includes('for (int j = 0; j < 12; j++)'), '14-step cloud governed to 12 in auto: ' + cloud14);

  const ssr15 = gov.optimizeFragmentGlsl(
    'void main(){ vec3 p=vec3(0.0); float hit=0.0; for (int i = 1; i <= 15; i++) { hit += traceViewRay(p); } gl_FragColor=vec4(hit); }'
  );
  assert.ok(ssr15.includes('for (int i = 1; i <= 12; i++)'), '15-step 1..<=15 SSR governed: ' + ssr15);

  const ssrDiv15 = 'void main(){ vec3 p=vec3(0.0); float hit=0.0; for (int i = 1; i <= 15; i++) { float t = float(i)/15.; hit += traceViewRay(p*t); } gl_FragColor=vec4(hit); }';
  assert.strictEqual(gov.optimizeFragmentGlsl(ssrDiv15), ssrDiv15, 'loop dividing by /15. MUST stay untouched');

  const aoDiv12 = 'uniform sampler2D tDepth; void main(){ float occ=0.0; for (int j = 0; j < 12; j++) { float r = (float(j)+1.)/12.; occ += r; } gl_FragColor=vec4(occ); }';
  assert.strictEqual(gov.optimizeFragmentGlsl(aoDiv12), aoDiv12, 'loop dividing by /12. MUST stay untouched');

  const lightLoop = 'uniform vec3 uLights[16]; void main(){ vec3 c=vec3(0.0); for (int i = 0; i < 16; i++) { c += uLights[i] * traceViewRay(c); } gl_FragColor=vec4(c,1.0); }';
  assert.strictEqual(gov.optimizeFragmentGlsl(lightLoop), lightLoop, 'uLights[i] loop MUST stay untouched');

  // Parallel shader compile: compileShader MUST NOT call getShaderParameter synchronously!
  const aoSrc = 'uniform sampler2D tDepth; void main(){ float occ=0.0; const int S = 14; for (int i = 0; i < S; i++) occ+=0.1; gl_FragColor=vec4(occ); }';
  const sh = gl.createShader(GL.FRAGMENT_SHADER);
  gl.failNextCompiledText = 'const int S = 8;';
  gl.shaderSource(sh, aoSrc);
  gl.compileShader(sh);
  assert.strictEqual(gl.getShaderParamCalls, 0, 'compileShader MUST stay 100% async!');
  assert.strictEqual(gl.getShaderParameter(sh, GL.COMPILE_STATUS), true);
  assert.strictEqual(gl.shaderSources.get(sh), aoSrc, 'reverts to original GLSL on lazy status check');
}

// 2. Ultra-heavy extreme mode: 0.62 DPR tier + Auxiliary Offscreen Color+Depth FBO 0.5x scaling (min 256)
{
  const ultraExtremeAot = {
    staticDprCap: 0.62, shadowMapCap: 512, downgradeFloatRt: true,
    disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95
  };
  const env = createEnv('extreme', 2.0, ultraExtremeAot, false);
  const w = env.sandbox;
  const shim = w.__FABUSHI_RUNTIME_SHIM__;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  assert.strictEqual(w.devicePixelRatio, 0.62);

  const canvas = new w.HTMLCanvasElement(794, 446);
  const gl = canvas.getContext('webgl2', {});

  // Planar mirror auxiliary FBO (896x576 -> 448x288 paired color + depth + viewport/scissor remap)
  const mirFbo = { id: 'mir' }, mirCol = { id: 'mirCol' }, mirDep = { id: 'mirDep' };
  gl.bindTexture(GL.TEXTURE_2D, mirCol);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 896, 576, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
  gl.bindRenderbuffer(GL.RENDERBUFFER, mirDep);
  gl.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 896, 576);
  gl.bindFramebuffer(GL.FRAMEBUFFER, mirFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, mirCol, 0);
  gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, mirDep);
  assert.deepStrictEqual([gl.texDims.get(mirCol).w, gl.texDims.get(mirCol).h], [448, 288]);
  assert.deepStrictEqual([gl.rbDims.get(mirDep).w, gl.rbDims.get(mirDep).h], [448, 288]);
  gl.calls.length = 0;
  gl.viewport(0, 0, 896, 576);
  gl.scissor(0, 0, 896, 576);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'viewport'), ['viewport', 0, 0, 448, 288]);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'scissor'), ['scissor', 0, 0, 448, 288]);

  // 448x288 auxiliary FBO clamps to min 256x256; main post-process FBO matches canvas budget (640x360) and is NOT halved!
  const smallAux = { id: 'smallAux' }, mainRt = { id: 'mainRt' };
  gl.bindTexture(GL.TEXTURE_2D, smallAux);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 448, 288, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(smallAux).w, gl.texDims.get(smallAux).h], [256, 256]);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  gl.bindTexture(GL.TEXTURE_2D, mainRt);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 794, 446, 0, GL.RGBA, GL.FLOAT, null);
  assert.deepStrictEqual([canvas.width, canvas.height], [640, 360]);
  assert.deepStrictEqual([gl.texDims.get(mainRt).w, gl.texDims.get(mainRt).h], [640, 360]);
  assert.strictEqual(gl.texDims.get(mainRt).ifmt, GL.RGBA16F);

  // Dynamic mode switching honors ultra-heavy tiers (turbo=0.75, auto=0.88, crisp=2.0)
  shim.setDprMode('turbo');
  assert.strictEqual(w.devicePixelRatio, 0.75);
  shim.setDprMode('auto');
  assert.strictEqual(w.devicePixelRatio, 0.88);
  shim.setDprMode('crisp');
  assert.strictEqual(w.devicePixelRatio, 2.0);
  assert.strictEqual(gov.isActive(), false);
}

// 3. macOS WKScriptMessageHandler fabushiScene XPC preference + pause/resume rAF freeze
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

console.log('ALL STATIC AOT ZERO-FLICKER WEBGL2 V3 INVARIANTS PASSED!');
"#;
