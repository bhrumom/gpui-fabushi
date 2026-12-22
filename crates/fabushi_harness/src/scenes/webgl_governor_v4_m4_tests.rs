#![cfg(test)]

//! Universal hardware-agnostic WebGL2 Governor v4 & Ready-Bridge tests (`SP-F14`):
//! 1. Frame-time-driven pre-ready equilibrium DRS (`>= 180ms -> 0.50`, `>= 100ms -> 0.62`,
//!    `< 100ms -> 1.0`, zero steady reallocs during 3s cooldown, post-ready `40ms` hysteresis
//!    `1.5s / 3.0s / 4.0s` preserved, `crisp` & 2D canvases untouched).
//! 2. Aspect-ratio-preserving portrait scaling (`507x634` -> `254x316`, `400x800` -> `240x480`).
//! 3. `getShaderInfoLog` & `getProgramInfoLog` sync-IPC suppression, rewritten/failed passthrough,
//!    and clean `crisp` prototype restore.
//! 4. `readyLoadHandler` unpainted-canvas guard, `#asc-boot` + `<svg id="ring" aria-hidden="true">`
//!    overlay detection, and warm `resumeView()` shadow-pass retention.

use std::process::Command;

use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::{
    SceneDprMode, SceneHostBridgeConfig, build_runtime_preload_shim_script_with_options,
    build_scene_host_bridge_script,
};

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
fn webgl_governor_v4_preready_drs_infolog_and_ready_bridge_pass_in_node_vm() {
    if !node_available() {
        return;
    }
    let head = build_runtime_preload_shim_script_with_options(false, SceneDprMode::Auto, false);
    let bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "m4-universal",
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
    let hs = extract_script_bodies(&head);
    let bs = extract_script_bodies(&bridge);
    assert_eq!(hs.len(), 2);
    assert_eq!(bs.len(), 2);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("shim.js"), &hs[0]).unwrap();
    std::fs::write(dir.path().join("gov.js"), &hs[1]).unwrap();
    std::fs::write(dir.path().join("bcfg.js"), &bs[0]).unwrap();
    std::fs::write(dir.path().join("bridge.js"), &bs[1]).unwrap();
    let harness = dir.path().join("run_m4.js");
    std::fs::write(&harness, NODE_M4_HARNESS_JS).unwrap();

    let out = Command::new("node")
        .arg(&harness)
        .current_dir(dir.path())
        .output()
        .expect("run node m4 harness");
    assert!(
        out.status.success(),
        "Node M4 harness failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&out.stdout));
}

const NODE_M4_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');
const BCFG_SRC = fs.readFileSync('bcfg.js', 'utf8');
const BRIDGE_SRC = fs.readFileSync('bridge.js', 'utf8');

const GL = {
  TEXTURE_2D: 0x0DE1, RENDERBUFFER: 0x8D41, FRAMEBUFFER: 0x8D40,
  COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
  RGBA: 0x1908, RGBA8: 0x8058, RGBA16F: 0x881A, UNSIGNED_BYTE: 0x1401, HALF_FLOAT: 0x140B,
  DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC, DEPTH_BUFFER_BIT: 0x0100,
  TRIANGLES: 0x0004, FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31,
  COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
  SYNC_STATUS: 0x9114, UNSIGNALED: 0x9118, SIGNALED: 0x9119
};

const HEAVY_AOT = {
  gpuLoadScore: 95, staticDprCap: 0.88, shadowMapCap: 1024,
  downgradeFloatRt: true, disableAa: true, msaaCap: 0,
  finishToFlush: true, capShaderLoops: true
};

function createEnv(opts = {}) {
  let nowMs = 1000, nextId = 1, nextRaf = 1;
  const rafs = new Map(), timeouts = new Map(), intervals = new Map();
  const winL = Object.create(null), docL = Object.create(null);
  const events = [], observers = [];

  class MockMO {
    constructor(cb) { this.cb = cb; this.connected = false; observers.push(this); }
    observe() { this.connected = true; }
    disconnect() { this.connected = false; }
    trigger() { if (this.connected) this.cb([]); }
  }
  class MockGL {
    constructor(canvas) {
      this.canvas = canvas;
      this.shaderSources = new Map();
      this.compileFail = new Set();
      this.progFail = new Set();
      this.failText = null;
      this.nativeShaderLogCalls = 0;
      this.nativeProgLogCalls = 0;
      this.nativeDrawCalls = 0;
      this.nativeFlushCalls = 0;
      this.boundTex = null;
      this.boundRb = null;
      this.texDims = new Map();
      this.rbDims = new Map();
      this.contextLost = false;
      if (opts.withFenceSync) {
        this.fenceSyncCalls = 0;
        this.deleteSyncCalls = 0;
        this.fenceStatus = GL.UNSIGNALED;
        this.fenceSync = () => { this.fenceSyncCalls += 1; return { id: this.fenceSyncCalls }; };
        this.getSyncParameter = (_s, p) => p === GL.SYNC_STATUS ? this.fenceStatus : 0;
        this.deleteSync = () => { this.deleteSyncCalls += 1; };
      }
    }
    activeTexture() {}
    bindTexture(t, tex) { if (t === GL.TEXTURE_2D) this.boundTex = tex; }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer() {}
    deleteFramebuffer() {}
    texImage2D() {
      if (arguments.length === 9 && this.boundTex) {
        this.texDims.set(this.boundTex, { w: arguments[3], h: arguments[4], ifmt: arguments[2] });
      }
    }
    texStorage2D(_t, _l, ifmt, w, h) {
      if (this.boundTex) this.texDims.set(this.boundTex, { w, h, ifmt });
    }
    renderbufferStorage(_t, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { w, h, ifmt });
    }
    framebufferTexture2D() {}
    framebufferRenderbuffer() {}
    viewport() {}
    scissor() {}
    clear() {}
    flush() { this.nativeFlushCalls += 1; }
    finish() {}
    isContextLost() { return this.contextLost; }
    drawElements() { this.nativeDrawCalls += 1; }
    createShader(type) { return { id: Math.random(), type }; }
    shaderSource(sh, src) { this.shaderSources.set(sh, src); }
    compileShader(sh) {
      const s = this.shaderSources.get(sh) || '';
      if (this.failText && s.includes(this.failText)) this.compileFail.add(sh);
      else this.compileFail.delete(sh);
    }
    deleteShader() {}
    getShaderParameter(sh, p) { return p === GL.COMPILE_STATUS ? !this.compileFail.has(sh) : true; }
    getShaderInfoLog(sh) { this.nativeShaderLogCalls += 1; return 'SH_LOG:' + (this.compileFail.has(sh) ? 'ERR' : 'OK'); }
    attachShader() {}
    detachShader() {}
    linkProgram() {}
    deleteProgram() {}
    getProgramParameter(p, pname) { return pname === GL.LINK_STATUS ? !this.progFail.has(p) : true; }
    getProgramInfoLog(p) { this.nativeProgLogCalls += 1; return 'PR_LOG:' + (this.progFail.has(p) ? 'ERR' : 'OK'); }
  }
  class MockCanvas {
    constructor(w, h) {
      this.tagName = 'CANVAS'; this.nodeName = 'CANVAS'; this.isConnected = true; this.style = {};
      this._w = w || 300; this._h = h || 150;
      this.nativeResizeSets = 0; this.steadyResizeSets = 0; this.inSteady = false;
    }
    get width() { return this._w; }
    set width(v) { this._w = v | 0; this.nativeResizeSets += 1; if (this.inSteady) this.steadyResizeSets += 1; }
    get height() { return this._h; }
    set height(v) { this._h = v | 0; this.nativeResizeSets += 1; if (this.inSteady) this.steadyResizeSets += 1; }
    hasAttribute() { return false; }
    setAttribute() {}
    focus() {}
    getContext(kind) {
      if (String(kind).toLowerCase() === '2d') return { fillRect() {} };
      if (!this._gl) this._gl = new MockGL(this);
      return this._gl;
    }
  }
  const origShLog = MockGL.prototype.getShaderInfoLog;
  const origPrLog = MockGL.prototype.getProgramInfoLog;
  const mainCanvas = new MockCanvas(opts.w || 1280, opts.h || 720);
  const overlays = opts.overlays || [];
  const ringEl = opts.ringEl || null;

  const sandbox = {
    console, Math, Object, Array, Float32Array, Uint8Array, Map, Set, WeakMap, RegExp,
    Number, String, Boolean, Promise, JSON, Reflect, parseInt, parseFloat, isFinite, Infinity,
    queueMicrotask: (fn) => Promise.resolve().then(fn),
    MutationObserver: MockMO,
    Event: function(t) { this.type = t; },
    CustomEvent: function(t, i) { this.type = t; this.detail = i && i.detail; },
    KeyboardEvent: function(t, i) { this.type = t; Object.assign(this, i || {}); },
    HTMLCanvasElement: MockCanvas, WebGL2RenderingContext: MockGL,
    performance: { now: () => nowMs }, Date: { now: () => nowMs },
    setTimeout: (fn, ms) => { const id = nextId++; timeouts.set(id, { fn, at: nowMs + (ms || 0) }); return id; },
    clearTimeout: (id) => { timeouts.delete(id); },
    setInterval: (fn, ms) => { const id = nextId++; intervals.set(id, { fn, step: ms || 16, at: nowMs + (ms || 16) }); return id; },
    clearInterval: (id) => { intervals.delete(id); },
    requestAnimationFrame: (cb) => { const id = nextRaf++; rafs.set(id, cb); return id; },
    cancelAnimationFrame: (id) => { rafs.delete(id); },
    getComputedStyle: (el) => el._computed || el.style || {},
    devicePixelRatio: 2.0, innerWidth: 1280, innerHeight: 720,
    fetch: (_u, init) => { events.push(JSON.parse(init.body)); return Promise.resolve(); },
    addEventListener: (t, fn) => { (winL[t] = winL[t] || []).push(fn); },
    removeEventListener: (t, fn) => { if (winL[t]) winL[t] = winL[t].filter(f => f !== fn); },
    dispatchEvent: (ev) => { (winL[ev.type] || []).forEach(fn => fn(ev)); },
    focus() {}, postMessage() {},
    __FABUSHI_SHIM_CFG__: { muted: false, dprMode: opts.dprMode || 'auto', preload: false, aot: opts.aot || HEAVY_AOT },
    document: {
      readyState: opts.readyState || 'interactive',
      body: { children: overlays, hasAttribute: () => false, setAttribute() {}, focus() {} },
      documentElement: {}, activeElement: null,
      addEventListener: (t, fn) => { (docL[t] = docL[t] || []).push(fn); },
      removeEventListener: (t, fn) => { if (docL[t]) docL[t] = docL[t].filter(f => f !== fn); },
      querySelector: (sel) => {
        if (sel === 'canvas') return opts.noCanvas ? null : mainCanvas;
        if (sel === 'script[type="module"]') return opts.esModule ? { type: 'module' } : null;
        if (sel === 'svg#ring') return ringEl;
        return null;
      },
      querySelectorAll: (sel) => {
        if (sel === 'canvas') return opts.noCanvas ? [] : [mainCanvas];
        if (sel.includes('#asc-boot')) return overlays;
        return [];
      }
    }
  };
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  if (opts.withBridge) {
    vm.runInContext(BCFG_SRC, ctx);
    vm.runInContext(BRIDGE_SRC, ctx);
  }
  return {
    sandbox, MockGL, MockCanvas, mainCanvas, events, observers, origShLog, origPrLog, rafs, timeouts,
    advanceMs: (dt) => { nowMs += dt; },
    fireWin: (t) => { (winL[t] || []).forEach(fn => fn({ type: t })); },
    runDueTimeouts: (dt) => {
      if (dt) nowMs += dt;
      for (const [id, item] of Array.from(timeouts.entries())) {
        if (item.at <= nowMs && timeouts.has(id)) {
          timeouts.delete(id);
          item.fn();
        }
      }
    },
    tickRaf: (dt) => {
      nowMs += dt;
      const batch = Array.from(rafs.entries());
      rafs.clear();
      for (const [, cb] of batch) cb(nowMs);
    }
  };
}

async function runAll() {
  // 1. Universal frame-time-driven pre-ready equilibrium DRS (ZERO renderer-string sniffing!)
  // 1a. Slow boot Frame 1 (220ms >= 180ms) commits equilibrium drsScale=0.50 BEFORE first_frame_ready -> 0 steady reallocs!
  {
    const env = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const w = env.sandbox, gov = w.__FABUSHI_WEBGL_GOVERNOR__, cv = env.mainCanvas;
    cv.getContext('webgl2');
    await Promise.resolve();
    let drsAtFirstFrameEvent = null;
    w.fetch = (_u, init) => {
      const ev = JSON.parse(init.body);
      env.events.push(ev);
      if (ev.kind === 'first_frame_ready') drsAtFirstFrameEvent = gov.getStats().drsScale;
      return Promise.resolve();
    };
    w.requestAnimationFrame(function loop() {
      env.advanceMs(220); // simulated 220ms heavy Frame 1 render on any struggling GPU
      w.requestAnimationFrame(loop);
    });
    env.tickRaf(16);
    assert.strictEqual(drsAtFirstFrameEvent, 0.50, 'severe boot frame (>=180ms) MUST lock 0.50 BEFORE first_frame_ready');
    assert.deepStrictEqual([cv.width, cv.height], [480, 270], '1280x720 score-95 canvas settled at 480x270 before cover lift');
    cv.inSteady = true;
    for (let i = 0; i < 12; i++) env.tickRaf(220); // 2.64s steady window
    assert.strictEqual(cv.steadyResizeSets, 0, 'ZERO steady-state canvas resize reallocations after pre-ready DRS');
    assert.strictEqual(gov.getStats().drsScale, 0.50);
  }

  // 1b. Heavy boot Frame 1 (120ms >= 100ms, < 180ms) -> 0.62 BEFORE first_frame_ready + 3s cooldown keeps steady reallocs = 0!
  {
    const env = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const w = env.sandbox, gov = w.__FABUSHI_WEBGL_GOVERNOR__, cv = env.mainCanvas;
    cv.getContext('webgl2');
    await Promise.resolve();
    w.requestAnimationFrame(function loop() {
      env.advanceMs(120);
      w.requestAnimationFrame(loop);
    });
    env.tickRaf(16);
    assert.strictEqual(gov.getStats().drsScale, 0.62, 'heavy boot frame (100..180ms) commits 0.62 before first_frame_ready');
    cv.inSteady = true;
    for (let i = 0; i < 10; i++) env.tickRaf(120); // 2.4s < 3.0s cooldown
    assert.strictEqual(cv.steadyResizeSets, 0, '3s cooldown keeps steady reallocations at 0');
  }

  // 1c. Fast boot Frame 1 (12ms) stays 1.0, and post-ready 40ms frames obey exact 1.5s sustain / 3.0s cooldown / 4.0s recovery!
  {
    const env = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1920, h: 1080 });
    const w = env.sandbox, gov = w.__FABUSHI_WEBGL_GOVERNOR__, cv = env.mainCanvas;
    cv.getContext('webgl2');
    await Promise.resolve();
    w.requestAnimationFrame(function loop() { w.requestAnimationFrame(loop); });
    env.tickRaf(12);
    assert.strictEqual(gov.getStats().drsScale, 1.0, 'fast GPU (<100ms) stays at full drsScale=1.0');
    for (let i = 0; i < 30; i++) env.tickRaf(40); // 1200ms < 1500ms sustain
    assert.strictEqual(gov.getStats().drsScale, 1.0, 'post-ready 40ms frames MUST NOT step down before 1.5s sustain');
    for (let i = 0; i < 12; i++) env.tickRaf(40); // crosses 1500ms sustain
    assert.strictEqual(gov.getStats().drsScale, 0.78, 'post-ready 40ms frames step to 0.78 after 1.5s sustain');
    for (let i = 0; i < 50; i++) env.tickRaf(40); // 2000ms < 3000ms cooldown
    assert.strictEqual(gov.getStats().drsScale, 0.78, '3.0s cooldown prevents thrash');
    for (let i = 0; i < 60; i++) env.tickRaf(20); // clear cooldown
    for (let i = 0; i < 550; i++) env.tickRaf(8); // >= 4.0s sustained headroom (<13ms)
    assert.strictEqual(gov.getStats().drsScale, 1.0, 'upward recovery restores 1.0 after >=4.0s headroom');
  }

  // 1d. Crisp mode & 2D canvases (neon-snake) NEVER engage pre-ready DRS!
  {
    const envCrisp = createEnv({ withBridge: true, dprMode: 'crisp', esModule: true, w: 1920, h: 1080, aot: { ...HEAVY_AOT, staticDprCap: 2.0, capShaderLoops: false } });
    envCrisp.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    envCrisp.sandbox.requestAnimationFrame(() => { envCrisp.advanceMs(250); });
    envCrisp.tickRaf(16);
    assert.strictEqual(envCrisp.sandbox.__FABUSHI_WEBGL_GOVERNOR__.getStats().drsScale, 1.0, 'crisp stays 1.0');
    assert.deepStrictEqual([envCrisp.mainCanvas.width, envCrisp.mainCanvas.height], [1920, 1080]);

    const env2d = createEnv({ withBridge: true, esModule: true, w: 1280, h: 720 });
    env2d.mainCanvas.getContext('2d');
    await Promise.resolve();
    env2d.sandbox.requestAnimationFrame(() => { env2d.advanceMs(250); });
    env2d.tickRaf(16);
    assert.strictEqual(env2d.sandbox.__FABUSHI_WEBGL_GOVERNOR__.getStats().drsScale, 1.0, '2D canvas ignores WebGL DRS');
    assert.deepStrictEqual([env2d.mainCanvas.width, env2d.mainCanvas.height], [1280, 720]);
  }
  console.log('PASS [1] Universal frame-time-driven pre-ready equilibrium DRS & hysteresis');

  // 2. Aspect-ratio-preserving portrait scaling (507x634 & 400x800 at drsScale=0.50)
  {
    const envP = createEnv({ withBridge: true, esModule: true, w: 507, h: 634 });
    const cvP = envP.mainCanvas, govP = envP.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    cvP.getContext('webgl2');
    await Promise.resolve();
    envP.sandbox.requestAnimationFrame(() => { envP.advanceMs(220); });
    envP.tickRaf(16);
    assert.strictEqual(govP.getStats().drsScale, 0.50);
    assert.deepStrictEqual([cvP.width, cvP.height], [254, 316], '507x634 portrait scales cleanly to 254x316 (NOT distorted 320x316!)');
    assert.ok(Math.abs((cvP.width / cvP.height) - (507 / 634)) < 0.01, '4:5 portrait aspect ratio preserved');

    // Narrow 400x800 portrait clamps min axis to 240 proportionally -> exact 240x480 (1:2 preserved)!
    const cvN = new envP.MockCanvas(400, 800);
    cvN.getContext('webgl2');
    assert.deepStrictEqual([cvN.width, cvN.height], [240, 480], '400x800 portrait clamps uniformly to 240x480 (min>=240, exact 1:2)');
  }
  console.log('PASS [2] Aspect-ratio-preserving portrait scaling');

  // 3. getShaderInfoLog & getProgramInfoLog sync-IPC suppression, rewritten/failed passthrough, and crisp restore
  {
    const env = createEnv({ dprMode: 'auto' });
    const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const gl = env.mainCanvas.getContext('webgl2');
    const vs = gl.createShader(GL.VERTEX_SHADER);
    const fsSimple = gl.createShader(GL.FRAGMENT_SHADER);
    const progOk = { id: 'p_ok' };
    gl.shaderSource(vs, 'void main(){ gl_Position = vec4(0.0); }');
    gl.shaderSource(fsSimple, 'void main(){ gl_FragColor = vec4(1.0); }');
    gl.attachShader(progOk, vs); gl.attachShader(progOk, fsSimple);
    gl.linkProgram(progOk);

    const sup0 = gov.getStats().syncStallsSuppressed;
    assert.strictEqual(gl.getShaderInfoLog(vs), '', 'non-rewritten VS InfoLog suppressed to empty string');
    assert.strictEqual(gl.getShaderInfoLog(fsSimple), '', 'non-rewritten FS InfoLog suppressed to empty string');
    assert.strictEqual(gl.getProgramInfoLog(progOk), '', 'non-rewritten Program InfoLog suppressed to empty string');
    assert.strictEqual(gl.nativeShaderLogCalls, 0, '0 native getShaderInfoLog IPC calls for healthy shaders');
    assert.strictEqual(gl.nativeProgLogCalls, 0, '0 native getProgramInfoLog IPC calls for healthy program');
    assert.strictEqual(gov.getStats().syncStallsSuppressed, sup0 + 3, 'syncStallsSuppressed incremented by 3');

    // Rewritten fragment shader + its program MUST pass through to native InfoLog!
    const fsRew = gl.createShader(GL.FRAGMENT_SHADER);
    const progRew = { id: 'p_rew' };
    gl.shaderSource(fsRew, 'uniform float uFog; void main(){ float a=0.; for (int i = 0; i < 150; i++) { a += cloudH(float(i)); } gl_FragColor=vec4(a); }');
    gl.attachShader(progRew, vs); gl.attachShader(progRew, fsRew);
    gl.linkProgram(progRew);
    assert.strictEqual(gl.getShaderInfoLog(fsRew), 'SH_LOG:OK', 'rewritten shader delegates to real getShaderInfoLog');
    assert.strictEqual(gl.getProgramInfoLog(progRew), 'PR_LOG:OK', 'program with rewritten shader delegates to real getProgramInfoLog');
    assert.strictEqual(gl.nativeShaderLogCalls, 1);
    assert.strictEqual(gl.nativeProgLogCalls, 1);

    // Genuine link failure after revert marks progFailed so getProgramInfoLog delegates to real log!
    gl.progFail.add(progRew);
    assert.strictEqual(gl.getProgramParameter(progRew, GL.LINK_STATUS), false);
    assert.strictEqual(gl.getProgramInfoLog(progRew), 'PR_LOG:ERR', 'failed program delegates to real getProgramInfoLog');

    // setMode('crisp') restores exact native prototypes!
    gov.setMode('crisp');
    assert.strictEqual(env.MockGL.prototype.getShaderInfoLog, env.origShLog, 'crisp restores native getShaderInfoLog');
    assert.strictEqual(env.MockGL.prototype.getProgramInfoLog, env.origPrLog, 'crisp restores native getProgramInfoLog');
  }
  console.log('PASS [3] getShaderInfoLog & getProgramInfoLog suppression + crisp restore');

  // 4. readyLoadHandler unpainted-canvas guard, <svg id="ring" aria-hidden="true">, #asc-boot/.asc-hide, and warm resume shadow retention
  {
    // 4a. Unpainted canvas + window.load + <svg id="ring" aria-hidden="true"> (spectrum-slices pattern)
    const ring = {
      id: 'ring', tagName: 'SVG', isConnected: true, hidden: false,
      style: { display: 'block', opacity: '1' },
      _computed: { display: 'block', visibility: 'visible', opacity: '1', pointerEvents: 'none' },
      hasAttribute: (a) => a === 'aria-hidden',
      getAttribute: (a) => a === 'aria-hidden' ? 'true' : null
    };
    const envS = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', ringEl: ring });
    await Promise.resolve();
    // window.load fires BEFORE canvas has painted -> MUST NOT emit first_frame_ready!
    envS.fireWin('load');
    assert.strictEqual(envS.events.some(e => e.kind === 'first_frame_ready'), false, 'window.load MUST NOT fire first_frame_ready before canvas paints');
    // Frame 1 paints while <svg id="ring" aria-hidden="true"> is still visible -> MUST still wait!
    envS.sandbox.requestAnimationFrame(() => {});
    envS.tickRaf(16);
    assert.strictEqual(envS.events.some(e => e.kind === 'first_frame_ready'), false, '<svg id="ring" aria-hidden="true"> blocks first_frame_ready while visible');
    // Hide #ring -> MutationObserver settles immediately!
    ring.style.display = 'none';
    ring._computed.display = 'none';
    envS.observers.forEach(o => o.trigger());
    assert.strictEqual(envS.events.some(e => e.kind === 'first_frame_ready'), true, 'hiding #ring immediately emits first_frame_ready');

    // 4b. #asc-boot overlay (galaxy-space-shooter-swarm pattern) dismissed via .asc-hide in 0ms!
    const bootClasses = new Set();
    const ascBoot = {
      id: 'asc-boot', tagName: 'DIV', isConnected: true, hidden: false,
      style: {}, _computed: { display: 'flex', visibility: 'visible', opacity: '1', pointerEvents: 'auto' },
      classList: { contains: (c) => bootClasses.has(c) },
      hasAttribute: () => false, getAttribute: () => null,
      getBoundingClientRect: () => ({ width: 1280, height: 720 })
    };
    const envG = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', overlays: [ascBoot] });
    await Promise.resolve();
    envG.sandbox.requestAnimationFrame(() => {});
    envG.tickRaf(16);
    envG.fireWin('load');
    assert.strictEqual(envG.events.some(e => e.kind === 'first_frame_ready'), false, '#asc-boot blocks premature first_frame_ready');
    bootClasses.add('asc-hide');
    envG.observers.forEach(o => o.trigger());
    assert.strictEqual(envG.events.some(e => e.kind === 'first_frame_ready'), true, '.asc-hide resolves #asc-boot immediately in 0ms');

    // 4c. Warm resumeView() preserves warm shadow cadence (no unnecessary flushGovShadows), while restart() flushes!
    const envR = createEnv({ withBridge: true, esModule: false, readyState: 'complete' });
    const bridge = envR.sandbox.__fabushiSceneBridge, gov = envR.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const gl = envR.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    envR.tickRaf(16);
    const shFbo = { id: 'sh' }, shDep = { id: 'dep' };
    gl.bindTexture(GL.TEXTURE_2D, shDep);
    gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2048, 2048);
    gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shDep, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);
    const drawShadow = () => {
      gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo); gl.clear(GL.DEPTH_BUFFER_BIT);
      gl.drawElements(GL.TRIANGLES, 60, 0, 0); gl.bindFramebuffer(GL.FRAMEBUFFER, null);
      gov.recordFrame(16.6);
    };
    drawShadow(); drawShadow(); // warm up frames 0 & 1
    assert.strictEqual(gl.nativeDrawCalls, 2);
    bridge.suspendView();
    bridge.resumeView();
    drawShadow(); // frame 2 right after warm resume -> MUST remain throttled (no shadow flush on resume!)
    assert.strictEqual(gl.nativeDrawCalls, 2, 'warm resumeView() MUST reuse warm shadow map instead of forcing Frame-1 re-bake');
    bridge.restart();
    drawShadow(); // after restart() -> MUST flush & re-render shadow map!
    assert.strictEqual(gl.nativeDrawCalls, 3, 'restart() still flushes shadow map');
  }
  console.log('PASS [4] readyLoadHandler, #ring/#asc-boot overlays, and warm resume shadow retention');

  // 5. Fix A1: Out-of-rAF boot-GL span >= 1200ms locks 0.50 pre-ready (0 steady reallocs); < 1200ms & fast 60fps preloader stay 1.0!
  {
    // 5a. Out-of-rAF boot draw + 3200ms shader/render span + empty yieldFrame rAF -> 0.50 before first_frame_ready!
    const envSlow = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const w = envSlow.sandbox, gov = w.__FABUSHI_WEBGL_GOVERNOR__, cv = envSlow.mainCanvas;
    const gl = cv.getContext('webgl2');
    await Promise.resolve();
    let drsAtReady = null;
    w.fetch = (_u, init) => {
      const ev = JSON.parse(init.body);
      envSlow.events.push(ev);
      if (ev.kind === 'first_frame_ready') drsAtReady = gov.getStats().drsScale;
      return Promise.resolve();
    };
    gl.drawElements(GL.TRIANGLES, 300, 0, 0); // Frame 0 drawn outside rAF
    envSlow.advanceMs(3200);                  // 3200ms >= 1200ms boot-GL span
    w.requestAnimationFrame(function idle() { w.requestAnimationFrame(idle); }); // 0ms empty yieldFrame
    envSlow.tickRaf(1);
    assert.strictEqual(drsAtReady, 0.50, 'out-of-rAF boot-GL span >=1200ms MUST lock 0.50 before first_frame_ready');
    assert.deepStrictEqual([cv.width, cv.height], [480, 270]);
    cv.inSteady = true;
    for (let i = 0; i < 12; i++) envSlow.tickRaf(200);
    assert.strictEqual(cv.steadyResizeSets, 0, 'ZERO steady reallocs after boot-GL span pre-ready DRS');

    // 5b. Fast out-of-rAF boot (< 1200ms, e.g. one-cut 589ms) stays 1.0!
    const envFast = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const glF = envFast.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    glF.drawElements(GL.TRIANGLES, 60, 0, 0);
    envFast.advanceMs(600);
    envFast.sandbox.requestAnimationFrame(() => {});
    envFast.tickRaf(12);
    assert.strictEqual(envFast.sandbox.__FABUSHI_WEBGL_GOVERNOR__.getStats().drsScale, 1.0, 'boot-GL span <1200ms stays 1.0');

    // 5c. Fast 60fps animated WebGL loading overlay (>=12 smooth drawing rAFs over >1200ms) stays 1.0!
    const envAnim = createEnv({ withBridge: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const glA = envAnim.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    envAnim.sandbox.requestAnimationFrame(function anim() {
      glA.drawElements(GL.TRIANGLES, 30, 0, 0);
      envAnim.sandbox.requestAnimationFrame(anim);
    });
    for (let i = 0; i < 80; i++) envAnim.tickRaf(16); // 1280ms at 60fps
    assert.strictEqual(envAnim.sandbox.__FABUSHI_WEBGL_GOVERNOR__.getStats().drsScale, 1.0, 'smooth 60fps animated preloader stays 1.0');
  }
  console.log('PASS [5] Out-of-rAF boot-GL span pre-ready DRS (>=1200ms vs <1200ms vs 60fps preloader)');

  // 6. Fix A2: Mutable screen-aspect offscreen FBO DRS (screenProp: 3), crisp restore, and immutableFboPeers guard
  {
    const aot77 = { ...HEAVY_AOT, gpuLoadScore: 77, staticDprCap: 1.0 };
    const env = createEnv({ dprMode: 'auto', aot: aot77, w: 1280, h: 720 });
    const w = env.sandbox, gov = w.__FABUSHI_WEBGL_GOVERNOR__, cv = env.mainCanvas;
    const gl = cv.getContext('webgl2');
    const tMut = { id: 'tMut' }, rbMut = { id: 'rbMut' }, fboMut = { id: 'fboMut' };
    gl.bindTexture(GL.TEXTURE_2D, tMut);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 832, 468, 0, GL.RGBA, GL.HALF_FLOAT, null);
    gl.bindRenderbuffer(GL.RENDERBUFFER, rbMut);
    gl.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 832, 468);
    gl.bindFramebuffer(GL.FRAMEBUFFER, fboMut);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tMut, 0);
    gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, rbMut);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);
    assert.deepStrictEqual([gl.texDims.get(tMut).w, gl.texDims.get(tMut).h], [832, 468], 'screenProp:3 exact at drs=1.0');
    assert.deepStrictEqual([gl.rbDims.get(rbMut).w, gl.rbDims.get(rbMut).h], [832, 468]);

    // Peer FBO with immutable texStorage2D color + mutable depth RB MUST NOT resize on DRS!
    const tImmut = { id: 'tImmut' }, rbPeer = { id: 'rbPeer' }, fboImmut = { id: 'fboImmut' };
    gl.bindTexture(GL.TEXTURE_2D, tImmut);
    gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 832, 468);
    gl.bindFramebuffer(GL.FRAMEBUFFER, fboImmut);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tImmut, 0);
    gl.bindRenderbuffer(GL.RENDERBUFFER, rbPeer);
    gl.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 832, 468);
    gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, rbPeer);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);

    // Trigger pre-ready severe DRS -> 0.50
    w.requestAnimationFrame(() => { env.advanceMs(220); });
    env.tickRaf(16);
    gov.commitPreReadyDrs();
    assert.strictEqual(gov.getStats().drsScale, 0.50);
    assert.deepStrictEqual([gl.texDims.get(tMut).w, gl.texDims.get(tMut).h], [416, 234], 'screenProp:3 mutable tex scales to 416x234');
    assert.deepStrictEqual([gl.rbDims.get(rbMut).w, gl.rbDims.get(rbMut).h], [416, 234], 'screenProp:3 depth RB scales coherently to 416x234');
    assert.deepStrictEqual([gl.rbDims.get(rbPeer).w, gl.rbDims.get(rbPeer).h], [832, 468], 'immutableFboPeers blocks peer RB resize');

    // crisp restores exact origW x origH
    gov.setMode('crisp');
    assert.deepStrictEqual([gl.texDims.get(tMut).w, gl.texDims.get(tMut).h], [832, 468], 'crisp restores screenProp:3 tex');
    assert.deepStrictEqual([gl.rbDims.get(rbMut).w, gl.rbDims.get(rbMut).h], [832, 468], 'crisp restores screenProp:3 RB');

    // Rule 4 + screenProp:3 (score=90, 691x389): exact 518x292 at drs=1.0 -> 258x146 at drs=0.50 -> 691x389 in crisp!
    const env90 = createEnv({ dprMode: 'auto', aot: { ...HEAVY_AOT, gpuLoadScore: 90 }, w: 1280, h: 720 });
    const gl90 = env90.mainCanvas.getContext('webgl2'), gov90 = env90.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const t90 = { id: 't90' };
    gl90.bindTexture(GL.TEXTURE_2D, t90);
    gl90.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 691, 389, 0, GL.RGBA, GL.HALF_FLOAT, null);
    assert.deepStrictEqual([gl90.texDims.get(t90).w, gl90.texDims.get(t90).h], [518, 292], 'Rule 4 + screenProp:3 exact at drs=1.0');
    env90.sandbox.requestAnimationFrame(() => { env90.advanceMs(220); });
    env90.tickRaf(16); gov90.commitPreReadyDrs();
    assert.deepStrictEqual([gl90.texDims.get(t90).w, gl90.texDims.get(t90).h], [258, 146], 'Rule 4 + screenProp:3 scales at drs=0.50');
    gov90.setMode('crisp');
    assert.deepStrictEqual([gl90.texDims.get(t90).w, gl90.texDims.get(t90).h], [691, 389], 'Rule 4 + screenProp:3 restores in crisp');
  }
  console.log('PASS [6] screenProp:3 mutable screen-aspect FBO DRS, crisp restore & immutableFboPeers guard');

  // 7. Fix A3: <=1024 RGBA8+depth shadow FBO detection (RGBA16F untouched) + markWarmResume() renderedCount===1 reuse
  {
    const env = createEnv({ withBridge: true, esModule: false, readyState: 'complete', w: 1280, h: 720 });
    const bridge = env.sandbox.__fabushiSceneBridge, gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const gl = env.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    env.tickRaf(16);

    // Three.js 1024x1024 shadow map (RGBA8 dummy color + DEPTH_COMPONENT32F)
    const shFbo = { id: 'sh1024' }, shCol = { id: 'shCol' }, shDep = { id: 'shDep' };
    gl.bindTexture(GL.TEXTURE_2D, shCol);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 1024, 1024, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
    gl.bindTexture(GL.TEXTURE_2D, shDep);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT32F, 1024, 1024, 0, GL.DEPTH_COMPONENT32F, GL.UNSIGNED_BYTE, null);
    gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, shCol, 0);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shDep, 0);

    // Non-shadow 1024x1024 RGBA16F bloom/reflection FBO (MUST NOT be throttled!)
    const blFbo = { id: 'bl1024' }, blCol = { id: 'blCol' }, blDep = { id: 'blDep' };
    gl.bindTexture(GL.TEXTURE_2D, blCol);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1024, 1024, 0, GL.RGBA, GL.HALF_FLOAT, null);
    gl.bindTexture(GL.TEXTURE_2D, blDep);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT32F, 1024, 1024, 0, GL.DEPTH_COMPONENT32F, GL.UNSIGNED_BYTE, null);
    gl.bindFramebuffer(GL.FRAMEBUFFER, blFbo);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, blCol, 0);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, blDep, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);

    const drawPass = (fbo) => {
      gl.bindFramebuffer(GL.FRAMEBUFFER, fbo); gl.clear(GL.DEPTH_BUFFER_BIT);
      gl.drawElements(GL.TRIANGLES, 120, 0, 0); gl.bindFramebuffer(GL.FRAMEBUFFER, null);
    };
    // Single boot render (renderedCount === 1) BEFORE suspend!
    drawPass(shFbo); drawPass(blFbo); gov.recordFrame(16.6);
    assert.strictEqual(gl.nativeDrawCalls, 2);

    bridge.suspendView();
    bridge.resumeView(); // calls gov.markWarmResume() -> resumeGraceFrames = 2
    // Resume Frame 1: 1024x1024 shadow FBO skipped (reuses warm render!), RGBA16F bloom FBO still draws!
    drawPass(shFbo); drawPass(blFbo); gov.recordFrame(16.6);
    assert.strictEqual(gl.nativeDrawCalls, 3, 'Resume Frame 1 reuses 1024x1024 RGBA8 shadow map (renderedCount=1) while drawing RGBA16F FBO');
    // Resume Frame 2: grace frame 2 still reuses warm shadow map!
    drawPass(shFbo); drawPass(blFbo); gov.recordFrame(16.6);
    assert.strictEqual(gl.nativeDrawCalls, 4, 'Resume Frame 2 still reuses warm shadow map');
    // Resume Frame 3: grace expired -> refreshes shadow map cleanly!
    drawPass(shFbo); gov.recordFrame(16.6);
    assert.strictEqual(gl.nativeDrawCalls, 5, 'Resume Frame 3 refreshes shadow map after grace window');

    // Warm resume followed immediately by restart() MUST flush and re-bake on Frame 1!
    bridge.suspendView();
    bridge.resumeView();
    bridge.restart();
    drawPass(shFbo); gov.recordFrame(16.6);
    assert.strictEqual(gl.nativeDrawCalls, 6, 'restart() overrides warm-resume grace via shadowFlushEpoch');
  }
  console.log('PASS [7] 1024x1024 RGBA8+depth shadow detection, RGBA16F preservation & markWarmResume() reuse');

  // 8. Fix A4: WebGL2 non-blocking fenceSync swapchain pacing + zero-leak freezeRaf(true) cancellation
  {
    const env = createEnv({ withBridge: true, withFenceSync: true, esModule: true, readyState: 'interactive', w: 1280, h: 720 });
    const w = env.sandbox, bridge = w.__fabushiSceneBridge, gov = w.__FABUSHI_WEBGL_GOVERNOR__;
    const gl = env.mainCanvas.getContext('webgl2');
    await Promise.resolve();
    // Lock drsScale = 0.50 (drsStepIdx > 0) via severe boot frame
    let frames = 0;
    w.requestAnimationFrame(function loop() {
      frames += 1;
      if (frames === 1) env.advanceMs(220);
      gl.drawElements(GL.TRIANGLES, 100, 0, 0);
      w.requestAnimationFrame(loop);
    });
    env.tickRaf(16); // Frame 1 locks DRS=0.50 pre-ready inside notifyFramePainted, then arms fenceSync!
    assert.strictEqual(frames, 1);
    assert.strictEqual(gov.getStats().drsScale, 0.50);
    assert.strictEqual(gl.fenceSyncCalls, 1, 'fenceSync armed immediately after drawing frame under DRS');
    assert.strictEqual(gl.nativeFlushCalls, 1, 'non-blocking native gl.flush() called with fenceSync');
    assert.strictEqual(env.rafs.size, 0, 'next rAF held while GPU fence is UNSIGNALED (0 empty nativeRaf ticks)');
    assert.strictEqual(env.timeouts.size, 1, 'single poll timer active while fence UNSIGNALED');

    // Still UNSIGNALED across 4ms, 4ms, 16ms polls -> stays deferred
    env.runDueTimeouts(4); env.runDueTimeouts(4); env.runDueTimeouts(16);
    assert.strictEqual(env.rafs.size, 0, 'remains deferred while UNSIGNALED');
    assert.strictEqual(gl.deleteSyncCalls, 0);

    // Signal GPU fence -> next poll deletes sync, clears timer, schedules Frame 2 cleanly!
    gl.fenceStatus = GL.SIGNALED;
    env.runDueTimeouts(16);
    assert.strictEqual(gl.deleteSyncCalls, 1, 'signaled GPU sync deleted (0 GPU leaks)');
    assert.strictEqual(env.timeouts.size, 0, 'poll timer cleared after fence signals');
    assert.strictEqual(env.rafs.size, 1, 'Frame 2 scheduled immediately once GPU fence signals');

    // Frame 2 arms a new UNSIGNALED fence, then suspendView() (freezeRaf(true)) cancels cleanly!
    gl.fenceStatus = GL.UNSIGNALED;
    env.tickRaf(16);
    assert.strictEqual(frames, 2);
    assert.strictEqual(gl.fenceSyncCalls, 2);
    assert.strictEqual(env.rafs.size, 0);
    assert.strictEqual(env.timeouts.size, 1);

    bridge.suspendView();
    assert.strictEqual(gl.deleteSyncCalls, 2, 'freezeRaf(true) deletes pending GPU sync immediately');
    assert.strictEqual(env.timeouts.size, 0, 'freezeRaf(true) cancels fence poll timer (0 paused timers)');
    assert.strictEqual(env.rafs.size, 0, 'freezeRaf(true) leaves 0 native rAFs (0 paused ticks)');

    bridge.resumeView();
    assert.strictEqual(env.rafs.size, 1, 'resumeView() immediately reschedules paused loop with 0 delay');
  }
  console.log('PASS [8] WebGL2 non-blocking fenceSync swapchain pacing & clean freezeRaf(true) cancellation');
}

runAll().catch(err => { console.error(err); process.exit(1); });
"#;

