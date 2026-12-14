//! Unit and behavioral verification tests for the WebGL2/Three.js Runtime Driver & Shader Governor.

use std::process::Command;

use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::runtime_html::{SceneInteractionMode, prepare_scene_html_with_options};
use super::tour_bridge::{
    SceneControlCommand, SceneDprMode, SceneHostBridgeConfig, build_runtime_preload_shim_script,
    build_runtime_preload_shim_script_with_options, build_scene_host_bridge_script,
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
fn webgl_governor_exports_modes_and_head_injection_ordering() {
    assert!(!WEBGL_GOVERNOR_CACHE_EPOCH.is_empty());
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
        "preserveDrawingBuffer",
        "powerPreference",
        "desynchronized",
        "texImage2D",
        "texStorage2D",
        "renderbufferStorage",
        "renderbufferStorageMultisample",
        "framebufferTexture2D",
        "framebufferRenderbuffer",
        "viewport",
        "scissor",
        "blitFramebuffer",
        "shaderSource",
        "compileShader",
        "GL_COMPILE_STATUS",
        "getStats",
        "flushShadows",
        "recordFrame",
        "drsScale",
        "frameMs",
        "shadowMapsClamped",
        "floatRtsDowngraded",
        "msaaDowngraded",
        "shadersOptimized",
        "shadowPassesSkipped",
        "preserveDbDisabled",
    ] {
        assert!(gov.contains(needle), "governor script missing `{needle}`");
    }

    let raw_html = "<!doctype html><html><head><title>Scene</title><script type=\"module\">import * as THREE from 'three';</script></head><body><canvas id=\"c\"></canvas></body></html>";
    let prepared = prepare_scene_html_with_options(
        raw_html,
        "/s/tok/vendor/three@0.180.0/three.module.js",
        None,
        &SceneHostBridgeConfig {
            scene_slug: "world-slices-xl-sonnet",
            events_url: "/s/tok/events",
            autoplay_tour: true,
            interaction_mode: SceneInteractionMode::Browse,
            tour_hint: None,
            is_playable_game: false,
            initial_muted: false,
            preload: false,
            dpr_mode: SceneDprMode::Extreme,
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
    assert!(prepared.contains(r#""dprMode":"extreme""#));
    assert!(prepared.contains("dpr_extreme"));
    assert!(prepared.contains("frame_ms"));
    assert!(prepared.contains("drs_scale"));
    assert!(prepared.contains("governor_active"));
}

#[test]
fn injected_js_scripts_pass_node_syntax_check() {
    if !node_available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let combined_head =
        build_runtime_preload_shim_script_with_options(true, SceneDprMode::Extreme, true);
    let default_head = build_runtime_preload_shim_script();
    let bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "world-slices-xl",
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
    for chunk in [default_head, combined_head.as_str(), bridge.as_str()] {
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
fn webgl_governor_enforces_all_runtime_invariants_in_node_harness() {
    if !node_available() {
        return;
    }
    let shim_with_gov = build_runtime_preload_shim_script();
    let bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "world-slices-xl-sonnet",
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
    assert_eq!(
        head_scripts.len(),
        2,
        "head shim bundle must contain preload shim + webgl governor"
    );
    let bridge_scripts = extract_script_bodies(&bridge);
    assert_eq!(bridge_scripts.len(), 2, "bridge must contain cfg + body");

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
  DEPTH_COMPONENT16: 0x81A5, DEPTH_COMPONENT32F: 0x8CAC,
  RGBA32F: 0x8814, RGBA16F: 0x881A, RGBA8: 0x8058, RGBA: 0x1908,
  R8: 0x8229, RED: 0x1903, UNSIGNED_BYTE: 0x1401, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, COMPILE_STATUS: 0x8B81,
  COLOR_BUFFER_BIT: 0x4000, DEPTH_BUFFER_BIT: 0x0100, NEAREST: 0x2600, TRIANGLES: 0x0004
};

function createEnv(dprMode, nativeDpr) {
  let nowMs = 1000;
  const listeners = Object.create(null);
  const fetchCalls = [];
  const intervals = [];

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
    }
    activeTexture(u) { this.calls.push(['activeTexture', u]); }
    bindTexture(t, tex) { if (t === GL.TEXTURE_2D) this.boundTex = tex; }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) { this.calls.push(['bindFramebuffer', t, fbo]); }
    deleteFramebuffer() {}
    colorMask(r, g, b, a) { this.calls.push(['colorMask', r, g, b, a]); }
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
    blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
      this.calls.push(['blitFramebuffer', sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1]);
    }
    clear(mask) { this.calls.push(['clear', mask]); }
    drawArrays(m, f, c) { this.calls.push(['drawArrays', m, f, c]); }
    drawElements(m, c, t, o) { this.calls.push(['drawElements', m, c]); }
    drawArraysInstanced() { this.calls.push(['drawArraysInstanced']); }
    drawElementsInstanced() { this.calls.push(['drawElementsInstanced']); }
    getUniformLocation(p, name) { return { prog: p, name }; }
    uniform2f(loc, x, y) { this.calls.push(['uniform2f', loc.name, x, y]); }
    uniform2fv(loc, v) { this.calls.push(['uniform2fv', loc.name, v[0], v[1]]); }
    createShader(type) { return { id: Math.random(), type }; }
    shaderSource(sh, src) {
      this.shaderSources.set(sh, src);
      this.calls.push(['shaderSource', sh, src]);
    }
    compileShader(sh) {
      const src = this.shaderSources.get(sh) || '';
      if (this.failNextCompiledText && src.includes(this.failNextCompiledText)) {
        this.compileFailures.add(sh);
      } else {
        this.compileFailures.delete(sh);
      }
      this.calls.push(['compileShader', sh, !this.compileFailures.has(sh)]);
    }
    getShaderParameter(sh, pname) {
      if (pname === GL.COMPILE_STATUS) return !this.compileFailures.has(sh);
      return true;
    }
  }

  class MockHTMLCanvasElement {
    constructor() {
      this._w = 300; this._h = 150;
      this.clientWidth = 1280; this.clientHeight = 720;
      this.isConnected = true; this.style = {};
    }
    get width() { return this._w; }
    set width(v) { this._w = v; }
    get height() { return this._h; }
    set height(v) { this._h = v; }
    hasAttribute() { return false; }
    setAttribute() {}
    focus() {}
    getContext(type, opts) {
      if (type === '2d') return { kind: '2d' };
      return new MockWebGL2RenderingContext(this, opts);
    }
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
    setTimeout: (fn) => { return 1; },
    clearTimeout: () => {},
    setInterval: (fn, ms) => { intervals.push({ fn, ms }); return intervals.length; },
    clearInterval: () => {},
    requestAnimationFrame: (cb) => 1,
    cancelAnimationFrame: () => {},
    fetch: (url, opts) => { fetchCalls.push({ url, body: JSON.parse(opts.body) }); return Promise.resolve(); },
    devicePixelRatio: nativeDpr,
    innerWidth: 1280,
    innerHeight: 720,
    __FABUSHI_SHIM_CFG__: { muted: false, dprMode, preload: false },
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
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  return { sandbox, ctx, fetchCalls, intervals, advanceMs: (dt) => { nowMs += dt; } };
}

// 1. Test AUTO mode: getContext hardening, anti-SS, RGBA32F->RGBA16F, MSAA 4->2, 4K->2K shadow coherence, temporal caching, GLSL rewrite + fallback
{
  const env = createEnv('auto', 2.0);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  assert.strictEqual(gov.getMode(), 'auto');
  assert.strictEqual(gov.isActive(), true);

  const canvas = new w.HTMLCanvasElement();
  const gl = canvas.getContext('webgl2', { preserveDrawingBuffer: true, antialias: true });
  assert.strictEqual(gl.ctxAttrs.preserveDrawingBuffer, false);
  assert.strictEqual(gl.ctxAttrs.powerPreference, 'high-performance');
  assert.strictEqual(gl.ctxAttrs.desynchronized, true);
  assert.strictEqual(gl.ctxAttrs.antialias, true, 'auto preserves AA');
  assert.strictEqual(gov.getStats().preserveDbDisabled, 1);

  // Canvas logical 1600x900 (1280*1.25)
  canvas.width = 1600; canvas.height = 900;
  assert.strictEqual(canvas.width, 1600);
  assert.strictEqual(canvas.height, 900);

  // Supersampled main RT 2000x1125 (ss=1.25) + 4x MSAA + sceneCopy RGBA32F
  const msFbo = { id: 'msMain' }, resFbo = { id: 'resMain' }, copyFbo = { id: 'copy' };
  const mainColorTex = { id: 'mainCol' }, mainDepthTex = { id: 'mainDep' }, copyTex = { id: 'copyCol' };
  const msColRb = { id: 'msColRb' }, msDepRb = { id: 'msDepRb' };

  gl.bindTexture(GL.TEXTURE_2D, mainColorTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2000, 1125, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.bindTexture(GL.TEXTURE_2D, mainDepthTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2000, 1125);
  gl.bindFramebuffer(GL.FRAMEBUFFER, resFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, mainColorTex, 0);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, mainDepthTex, 0);
  assert.strictEqual(gl.texDims.get(mainColorTex).w, 1600, 'supersampled color RT defeated to 1600');
  assert.strictEqual(gl.texDims.get(mainDepthTex).w, 1600, 'supersampled depth RT matches 1600');

  gl.bindFramebuffer(GL.FRAMEBUFFER, msFbo);
  gl.bindRenderbuffer(GL.RENDERBUFFER, msColRb);
  gl.renderbufferStorageMultisample(GL.RENDERBUFFER, 4, GL.RGBA16F, 2000, 1125);
  gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.RENDERBUFFER, msColRb);
  gl.bindRenderbuffer(GL.RENDERBUFFER, msDepRb);
  gl.renderbufferStorageMultisample(GL.RENDERBUFFER, 4, GL.DEPTH_COMPONENT32F, 2000, 1125);
  gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, msDepRb);
  assert.strictEqual(gl.rbDims.get(msColRb).samples, 2, 'auto caps MSAA 4 -> 2');
  assert.strictEqual(gl.rbDims.get(msColRb).w, 1600, 'MSAA RB width matches resolve FBO');
  assert.strictEqual(gl.rbDims.get(msDepRb).w, 1600, 'MSAA depth RB matches color RB');
  assert.strictEqual(gov.getStats().msaaDowngraded, 2);

  // blitFramebuffer remaps BOTH read and draw rects identically
  gl.calls.length = 0;
  gl.bindFramebuffer(GL.READ_FRAMEBUFFER, msFbo);
  gl.bindFramebuffer(GL.DRAW_FRAMEBUFFER, resFbo);
  gl.blitFramebuffer(0, 0, 2000, 1125, 0, 0, 2000, 1125, GL.COLOR_BUFFER_BIT, GL.NEAREST);
  const blitCall = gl.calls.find(c => c[0] === 'blitFramebuffer');
  assert.deepStrictEqual(blitCall, ['blitFramebuffer', 0, 0, 1600, 900, 0, 0, 1600, 900]);

  // viewport, scissor & uRes uniform remapped coherently on main FBO
  gl.calls.length = 0;
  gl.bindFramebuffer(GL.FRAMEBUFFER, resFbo);
  gl.viewport(0, 0, 2000, 1125);
  gl.scissor(0, 0, 2000, 1125);
  const uResLoc = gl.getUniformLocation({}, 'uRes');
  gl.uniform2f(uResLoc, 2000, 1125);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'viewport'), ['viewport', 0, 0, 1600, 900]);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'scissor'), ['scissor', 0, 0, 1600, 900]);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'uniform2f'), ['uniform2f', 'uRes', 1600, 900]);

  // sceneCopy RGBA32F -> RGBA16F downgrade
  gl.bindTexture(GL.TEXTURE_2D, copyTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 2000, 1125, 0, GL.RGBA, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(copyTex).ifmt, GL.RGBA16F);
  assert.strictEqual(gl.texDims.get(copyTex).type, GL.HALF_FLOAT);
  assert.strictEqual(gl.texDims.get(copyTex).w, 1600);
  assert.strictEqual(gov.getStats().floatRtsDowngraded, 1);

  // Depthless 2048x2048 normal bake RT MUST remain untouched 2048x2048
  const bakeTex = { id: 'bake' }, bakeFbo = { id: 'bakeFbo' };
  gl.bindTexture(GL.TEXTURE_2D, bakeTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 2048, 2048, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
  gl.bindFramebuffer(GL.FRAMEBUFFER, bakeFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, bakeTex, 0);
  assert.strictEqual(gl.texDims.get(bakeTex).w, 2048, 'depthless 2K normal bake untouched');

  // 4096x4096 CSM shadow FBO (R8 color + DEPTH_COMPONENT32F depth) -> BOTH coherently clamped to 2048x2048 in auto
  const shFbo = { id: 'csmFar' }, shCol = { id: 'shCol' }, shDep = { id: 'shDep' };
  gl.bindTexture(GL.TEXTURE_2D, shCol);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.R8, 4096, 4096, 0, GL.RED, GL.UNSIGNED_BYTE, null);
  gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, shCol, 0);
  gl.bindTexture(GL.TEXTURE_2D, shDep);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 4096, 4096);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shDep, 0);
  assert.strictEqual(gl.texDims.get(shDep).w, 2048, '4K far shadow clamped to 2K in auto');
  assert.strictEqual(gl.texDims.get(shCol).w, 2048, 'R8 color attachment synced to 2K to match depth');
  assert.strictEqual(gov.getStats().shadowMapsClamped, 1);

  // Temporal far-shadow cascade caching: 4 warm frames render, then 1-in-4 in auto
  let executedDraws = 0;
  for (let f = 0; f < 12; f++) {
    gov.recordFrame(16.6);
    gl.calls.length = 0;
    gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
    gl.clear(GL.DEPTH_BUFFER_BIT);
    gl.drawElements(GL.TRIANGLES, 300, 0, 0);
    if (gl.calls.some(c => c[0] === 'drawElements')) executedDraws += 1;
  }
  // 4 warm frames + 2 refreshes out of 8 post-warm frames = 6 executed, 6 skipped
  assert.strictEqual(executedDraws, 6, 'auto runs 4 warm + 1-in-4 far shadow passes');
  assert.strictEqual(gov.getStats().shadowPassesSkipped, 6);

  // Flush on user interaction forces immediate render
  gov.flushShadows();
  gov.recordFrame(16.6);
  gl.calls.length = 0;
  gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
  gl.clear(GL.DEPTH_BUFFER_BIT);
  gl.drawElements(GL.TRIANGLES, 300, 0, 0);
  assert.ok(gl.calls.some(c => c[0] === 'drawElements'), 'flushShadows forces immediate shadow render');

  // Surgical GLSL Shader Governor + crash-proof fallback
  const aoSrc = 'uniform sampler2D tDepth; uniform vec2 uTexel; void main(){ float occ=0.0; const int S = 14; for (int i = 0; i < S; i++) { occ += 0.1; } gl_FragColor = vec4(occ/float(S)); }';
  const cloudSrc = 'uniform float uSteps; void main(){ vec3 ro=vec3(0.0), rd=vec3(0.0,-1.0,0.0); float tt=0.0; for (int i = 0; i < 48; i++) { vec3 p = ro + rd*tt; if (p.y < cloudH(p.xz)) break; } gl_FragColor=vec4(1.0); }';
  const ssrSrc = 'uniform sampler2D uScene; void main(){ vec3 vW=vec3(0.0), R=reflect(vec3(0.0), vec3(0.0,1.0,0.0)); for (int i = 0; i < 26; i++) { vec3 q = vW + R*float(i); } gl_FragColor=vec4(1.0); }';
  const bakeSrc = 'uniform sampler2D uH; void main(){ ivec2 p = ivec2(gl_FragCoord.xy); float h = texelFetch(uH, p, 0).r; for (int i = 0; i < 96; i++) { h += 0.01; } gl_FragColor=vec4(h); }';

  const shAo = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shAo, aoSrc); gl.compileShader(shAo);
  assert.ok(gl.shaderSources.get(shAo).includes('const int S = 8;'), 'AO_FRAG capped 14->8 in auto');

  const shCloud = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shCloud, cloudSrc); gl.compileShader(shCloud);
  assert.ok(gl.shaderSources.get(shCloud).includes('i < 24;'), '48-step cloud raymarch capped -> 24 in auto');

  const shSsr = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shSsr, ssrSrc); gl.compileShader(shSsr);
  assert.ok(gl.shaderSources.get(shSsr).includes('i < 18;'), '26-step water SSR capped -> 18 in auto');

  const shBake = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shBake, bakeSrc); gl.compileShader(shBake);
  assert.ok(gl.shaderSources.get(shBake).includes('i < 96;'), 'texelFetch(uH) bake shader untouched');

  const shVert = gl.createShader(GL.VERTEX_SHADER);
  gl.shaderSource(shVert, cloudSrc); gl.compileShader(shVert);
  assert.ok(gl.shaderSources.get(shVert).includes('i < 48;'), 'vertex shader untouched');
  assert.strictEqual(gov.getStats().shadersOptimized, 3);

  // Crash-proof compile fallback test: force rewritten shader to fail compile -> restores exact original source!
  gl.failNextCompiledText = 'const int S = 8;';
  const shFail = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shFail, aoSrc);
  gl.compileShader(shFail);
  assert.strictEqual(gl.shaderSources.get(shFail), aoSrc, 'compile failure must revert to original unmodified GLSL');
  assert.strictEqual(gl.getShaderParameter(shFail, GL.COMPILE_STATUS), true);
  assert.strictEqual(gov.getStats().shadersOptimized, 3, 'reverted shader decrements shadersOptimized');
  gl.failNextCompiledText = null;

  // PID DRS controller: slow 32ms frames scale down smoothly; fast 8ms frames recover with hysteresis
  w.__FABUSHI_RUNTIME_SHIM__.markVisualReady();
  const initialDrs = gov.getStats().drsScale;
  for (let i = 0; i < 45; i++) { env.advanceMs(32); gov.recordFrame(32); }
  const loweredDrs = gov.getStats().drsScale;
  assert.ok(loweredDrs < initialDrs && loweredDrs >= 0.62, 'PID DRS scales down smoothly: ' + loweredDrs);
  assert.ok(canvas.width < 1600, 'canvas backing buffer dynamically scaled down by DRS');
  for (let i = 0; i < 120; i++) { env.advanceMs(8); gov.recordFrame(8); }
  const recoveredDrs = gov.getStats().drsScale;
  assert.ok(recoveredDrs > loweredDrs, 'PID DRS recovers when headroom returns: ' + recoveredDrs);
}

// 2. Test EXTREME mode: AA off on HiDPI, 0x MSAA, 1024 shadow cap, 1-in-6 far shadow, AO=6, Cloud=16, SSR=12
{
  const env = createEnv('extreme', 2.0);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  const canvas = new w.HTMLCanvasElement();
  const gl = canvas.getContext('webgl2', { preserveDrawingBuffer: true, antialias: true });
  assert.strictEqual(gl.ctxAttrs.antialias, false, 'extreme disables AA on HiDPI');
  assert.strictEqual(gl.ctxAttrs.desynchronized, true);
  assert.strictEqual(gov.getStats().drsScale, 0.78);

  const rb = { id: 'rb' };
  gl.bindRenderbuffer(GL.RENDERBUFFER, rb);
  gl.renderbufferStorageMultisample(GL.RENDERBUFFER, 4, GL.RGBA16F, 1280, 720);
  assert.strictEqual(gl.rbDims.get(rb).samples, 0, 'extreme caps MSAA to 0');

  const shDep = { id: 'shDep' };
  gl.bindTexture(GL.TEXTURE_2D, shDep);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2048, 2048);
  assert.strictEqual(gl.texDims.get(shDep).w, 1024, 'extreme caps 2K shadow to 1024');

  const shAo = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shAo, 'uniform sampler2D tDepth; void main(){ float occ=0.0; const int S = 14; for (int i = 0; i < S; i++) occ+=0.1; gl_FragColor=vec4(occ); }');
  assert.ok(gl.shaderSources.get(shAo).includes('const int S = 6;'), 'extreme caps AO S=14->6');
}

// 3. Test CRISP mode: disables desynchronized, AA, DRS, Float downgrade, MSAA cap, Shadow clamp, Shader rewrite
{
  const env = createEnv('crisp', 2.0);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;
  assert.strictEqual(gov.isActive(), false);
  const canvas = new w.HTMLCanvasElement();
  const gl = canvas.getContext('webgl2', { preserveDrawingBuffer: true, antialias: true });
  assert.strictEqual(gl.ctxAttrs.preserveDrawingBuffer, false, 'preserveDrawingBuffer still hardened');
  assert.strictEqual(gl.ctxAttrs.desynchronized, undefined, 'crisp does not inject desynchronized');
  assert.strictEqual(gl.ctxAttrs.antialias, true, 'crisp preserves AA');

  const tex = { id: 'f32' };
  gl.bindTexture(GL.TEXTURE_2D, tex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 2000, 1125, 0, GL.RGBA, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(tex).ifmt, GL.RGBA32F);
  assert.strictEqual(gl.texDims.get(tex).w, 2000);

  const shDep = { id: 'sh4k' };
  gl.bindTexture(GL.TEXTURE_2D, shDep);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 4096, 4096);
  assert.strictEqual(gl.texDims.get(shDep).w, 4096);

  const shAo = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(shAo, 'uniform sampler2D tDepth; void main(){ float occ=0.0; const int S = 14; for (int i = 0; i < S; i++) occ+=0.1; gl_FragColor=vec4(occ); }');
  assert.ok(gl.shaderSources.get(shAo).includes('const int S = 14;'), 'crisp leaves GLSL untouched');
}

// 4. Test tour_bridge_js telemetry integration + change-only POST /events deduplication + dpr_extreme command
{
  const env = createEnv('auto', 2.0);
  vm.runInContext(BRIDGE_CFG_SRC, env.ctx);
  vm.runInContext(BRIDGE_SRC, env.ctx);
  const host = env.sandbox.__FABUSHI_SCENE_HOST__;
  const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
  gov.recordFrame(16.4);
  host.command('dpr_extreme');
  const st = host.getState();
  assert.strictEqual(st.dprMode, 'extreme');
  assert.strictEqual(st.governorActive, true);
  assert.strictEqual(st.drsScale, 0.78);
  assert.strictEqual(st.frameMs, 16.4);

  const lastPost = env.fetchCalls[env.fetchCalls.length - 1].body;
  assert.strictEqual(lastPost.kind, 'tour_state_changed');
  assert.strictEqual(lastPost.drs_scale, 0.78);
  assert.strictEqual(lastPost.frame_ms, 16.4);
  assert.strictEqual(lastPost.governor_active, true);

  // Repeated steady monitor ticks MUST NOT emit redundant POST /events
  const countBefore = env.fetchCalls.length;
  const monitor = env.intervals.find(iv => iv.ms === 1000);
  if (monitor) {
    for (let i = 0; i < 5; i++) { env.advanceMs(1000); monitor.fn(); }
  }
  assert.strictEqual(env.fetchCalls.length, countBefore, 'zero redundant 1s POST /events churn when state unchanged');
}

console.log('ALL WEBGL2 GOVERNOR BEHAVIORAL INVARIANTS PASSED!');
"#;
