#![cfg(test)]

//! Behavioral Node.js `vm` verification suite for WebGL2 Governor v4 (`SP-F01` & `SP-F02`):
//! coherent canvas/RT/viewport/uniform scaling, pre-draw hysteresis DRS, zero-overhead `crisp`
//! passthrough, sync-stall suppression, cubemap/R32F VRAM caps, all 12+ GLSL v4 evading loops,
//! oversized RT scaling, and shadow/cubemap cadence throttling.

use std::process::Command;

use super::tour_bridge::build_runtime_preload_shim_script;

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
fn webgl_governor_v4_enforces_sp_f01_and_sp_f02_invariants_in_node_vm() {
    if !node_available() {
        return;
    }
    let head = build_runtime_preload_shim_script();
    let scripts = extract_script_bodies(head);
    assert_eq!(scripts.len(), 2);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("shim.js"), &scripts[0]).expect("write shim");
    std::fs::write(dir.path().join("gov.js"), &scripts[1]).expect("write gov");
    let harness = dir.path().join("run_v4.js");
    std::fs::write(&harness, NODE_V4_HARNESS_JS).expect("write harness");

    let out = Command::new("node")
        .arg(&harness)
        .current_dir(dir.path())
        .output()
        .expect("run node v4 harness");
    assert!(
        out.status.success(),
        "Node WebGL2 v4 harness failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&out.stdout));
}

const NODE_V4_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');

const GL = {
  TEXTURE_2D: 0x0DE1, TEXTURE_CUBE_MAP: 0x8513, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
  TEXTURE0: 0x84C0, RENDERBUFFER: 0x8D41,
  FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
  COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
  DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC,
  RGBA32F: 0x8814, RGB32F: 0x8815, RGBA16F: 0x881A, RGB16F: 0x881B, RGBA8: 0x8058,
  R8: 0x8229, R16F: 0x822D, R32F: 0x822E, RG16F: 0x822F, RG32F: 0x8230, RED: 0x1903, RG: 0x8227,
  RGBA: 0x1908, UNSIGNED_BYTE: 0x1401, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31,
  COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82, VALIDATE_STATUS: 0x8B83,
  COLOR_BUFFER_BIT: 0x4000, DEPTH_BUFFER_BIT: 0x0100, TRIANGLES: 0x0004, NEAREST: 0x2600
};

function createV4Env(dprMode, aot) {
  let nowMs = 1000;
  let nextRafId = 1;
  const rafs = new Map();

  class MockGL {
    constructor(canvas, opts) {
      this.canvas = canvas;
      this.ctxAttrs = opts;
      this.calls = [];
      this.texDims = new Map();
      this.texTargetType = new Map();
      this.rbDims = new Map();
      this.boundTex2D = null;
      this.boundTexCube = null;
      this.boundRb = null;
      this.boundDrawFbo = null;
      this.boundReadFbo = null;
      this.invalidOpCount = 0;
      this.lastVp = null;
      this.lastScissor = null;
      this.shaderSources = new Map();
      this.compileFail = new Set();
      this.failText = null;
      this.nativeGetShaderParamCalls = 0;
      this.nativeGetProgParamCalls = 0;
      this.nativeBindFboCalls = 0;
      this.nativeClearCalls = 0;
      this.nativeDrawCalls = 0;
      this.uniforms = new Map();
      this.uniformRawArgs = new Map();
      this.locCounter = 0;
    }
    activeTexture() {}
    bindTexture(t, tex) {
      if (tex) {
        const prev = this.texTargetType.get(tex);
        if (prev && prev !== t) { this.invalidOpCount += 1; return; }
        this.texTargetType.set(tex, t);
      }
      if (t === GL.TEXTURE_2D) this.boundTex2D = tex;
      else if (t === GL.TEXTURE_CUBE_MAP) this.boundTexCube = tex;
    }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) {
      this.nativeBindFboCalls += 1;
      if (t === GL.FRAMEBUFFER) { this.boundDrawFbo = fbo; this.boundReadFbo = fbo; }
      else if (t === GL.DRAW_FRAMEBUFFER) this.boundDrawFbo = fbo;
      else if (t === GL.READ_FRAMEBUFFER) this.boundReadFbo = fbo;
      this.calls.push(['bindFramebuffer', t, fbo]);
    }
    deleteFramebuffer() {}
    texImage2D() {
      if (arguments.length === 9) {
        const [t, lvl, ifmt, w, h, border, fmt, type] = arguments;
        const key = t === GL.TEXTURE_2D ? this.boundTex2D : this.boundTexCube;
        if (key && this.texTargetType.get(key) === GL.TEXTURE_CUBE_MAP && t === GL.TEXTURE_2D) {
          this.invalidOpCount += 1;
          return;
        }
        if (key && lvl === 0) this.texDims.set(key, { t, ifmt, w, h, fmt, type });
        this.calls.push(['texImage2D', t, ifmt, w, h, type]);
      }
    }
    texSubImage2D() {}
    generateMipmap() {}
    texStorage2D(t, lvls, ifmt, w, h) {
      const key = t === GL.TEXTURE_2D ? this.boundTex2D : this.boundTexCube;
      if (key) this.texDims.set(key, { t, ifmt, w, h, lvls });
      this.calls.push(['texStorage2D', t, ifmt, w, h, lvls]);
    }
    renderbufferStorage(t, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples: 0 });
    }
    renderbufferStorageMultisample(t, s, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples: s });
    }
    framebufferTexture2D(t, att, tt, tex, lvl) { this.calls.push(['framebufferTexture2D', t, att, tt, tex]); }
    framebufferRenderbuffer(t, att, rbt, rb) { this.calls.push(['framebufferRenderbuffer', t, att, rb]); }
    checkFramebufferStatus(t) { this.calls.push(['checkFramebufferStatus', t]); return 0x8CD5; }
    readPixels() { this.calls.push(['readPixels']); }
    copyTexImage2D() {}
    copyTexSubImage2D() {}
    drawBuffers() {}
    blitFramebuffer(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
      this.calls.push(['blitFramebuffer', sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1]);
    }
    viewport(x, y, w, h) { this.lastVp = [x, y, w, h]; this.calls.push(['viewport', x, y, w, h]); }
    scissor(x, y, w, h) { this.lastScissor = [x, y, w, h]; this.calls.push(['scissor', x, y, w, h]); }
    clear(m) { this.nativeClearCalls += 1; this.calls.push(['clear', m]); }
    clearBufferfv() { this.nativeClearCalls += 1; }
    clearBufferiv() { this.nativeClearCalls += 1; }
    clearBufferuiv() { this.nativeClearCalls += 1; }
    clearBufferfi() { this.nativeClearCalls += 1; }
    drawArrays(m, f, c) { this.nativeDrawCalls += 1; this.calls.push(['drawArrays', m, f, c]); }
    drawElements(m, c, t, o) { this.nativeDrawCalls += 1; this.calls.push(['drawElements', m, c]); }
    drawRangeElements() { this.nativeDrawCalls += 1; }
    drawArraysInstanced() { this.nativeDrawCalls += 1; }
    drawElementsInstanced() { this.nativeDrawCalls += 1; }
    finish() {}
    flush() {}
    createShader(type) { return { id: Math.random(), type }; }
    shaderSource(sh, src) { this.shaderSources.set(sh, src); }
    compileShader(sh) {
      const s = this.shaderSources.get(sh) || '';
      if (this.failText && s.includes(this.failText)) this.compileFail.add(sh);
      else this.compileFail.delete(sh);
    }
    deleteShader() {}
    getShaderParameter(sh, pname) {
      this.nativeGetShaderParamCalls += 1;
      return pname === GL.COMPILE_STATUS ? !this.compileFail.has(sh) : true;
    }
    attachShader() {}
    detachShader() {}
    linkProgram() {}
    deleteProgram() {}
    getProgramParameter(p, pname) {
      this.nativeGetProgParamCalls += 1;
      return true;
    }
    getUniformLocation(p, name) { return { id: ++this.locCounter, name }; }
    uniform2f(loc, x, y) { this.uniforms.set(loc.name, [x, y]); }
    uniform2fv(loc, v) { this.uniformRawArgs.set(loc.name, Array.from(arguments)); this.uniforms.set(loc.name, [v[0], v[1]]); }
    uniform3f(loc, x, y, z) { this.uniforms.set(loc.name, [x, y, z]); }
    uniform3fv(loc, v) { this.uniformRawArgs.set(loc.name, Array.from(arguments)); this.uniforms.set(loc.name, [v[0], v[1], v[2]]); }
  }

  class MockCanvas {
    constructor(w, h) {
      this.tagName = 'CANVAS';
      this._w = w || 300; this._h = h || 150;
      this.widthSets = 0; this.heightSets = 0;
      this.isConnected = true; this.style = {};
    }
    get width() { return this._w; }
    set width(v) { this.widthSets += 1; this._w = v; }
    get height() { return this._h; }
    set height(v) { this.heightSets += 1; this._h = v; }
    getContext(type, opts) {
      if (String(type).toLowerCase() === '2d') return { fillRect: () => {} };
      return new MockGL(this, opts);
    }
  }

  const origDrawElements = MockGL.prototype.drawElements;
  const origViewport = MockGL.prototype.viewport;

  const sandbox = {
    console, Math, Object, Array, ArrayBuffer, Float32Array, Uint8Array, Map, Set, WeakMap,
    RegExp, Number, String, Boolean, Promise, JSON, Reflect, parseInt, parseFloat, isFinite, Infinity,
    Event: function(t) { this.type = t; },
    HTMLCanvasElement: MockCanvas,
    WebGL2RenderingContext: MockGL,
    performance: { now: () => nowMs },
    setTimeout: () => 1, clearTimeout: () => {},
    setInterval: () => 1, clearInterval: () => {},
    requestAnimationFrame: (cb) => { const id = nextRafId++; rafs.set(id, cb); return id; },
    cancelAnimationFrame: (id) => { rafs.delete(id); },
    devicePixelRatio: 2.0, innerWidth: 1280, innerHeight: 720,
    __FABUSHI_SHIM_CFG__: { muted: false, dprMode, preload: false, aot },
    addEventListener: () => {}, dispatchEvent: () => {},
    document: { addEventListener: () => {}, dispatchEvent: () => {}, querySelectorAll: () => [] }
  };
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  return {
    sandbox, MockGL, origDrawElements, origViewport,
    advanceMs: (dt) => { nowMs += dt; },
    tickRaf: (dt) => {
      nowMs += dt;
      const batch = Array.from(rafs.entries());
      rafs.clear();
      for (const [, cb] of batch) cb(nowMs);
    }
  };
}

// 1. SP-F01: Coherent canvas + offscreen RT + viewport/scissor/blitFramebuffer + uRes/uTexel + Pre-Draw DRS
{
  const aot = { staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95 };
  const env = createV4Env('auto', aot);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;

  // 2D canvas MUST NOT be scaled!
  const hud = new w.HTMLCanvasElement();
  hud.getContext('2d');
  hud.width = 1920; hud.height = 1080;
  assert.strictEqual(hud.width, 1920);
  assert.strictEqual(hud.height, 1080);

  // DPR-bypassing WebGL canvas (`1920x1080`) scales coherently to `960x540` in auto score 95!
  const cv = new w.HTMLCanvasElement();
  const gl = cv.getContext('webgl2', {});
  cv.width = 1920; cv.height = 1080;
  assert.strictEqual(cv.width, 960, '1920x1080 WebGL canvas capped to 960x540 pixel budget');
  assert.strictEqual(cv.height, 540);

  // Screen-proportional full-res + half-res offscreen RTs scale coherently!
  const rtFull = { id: 'rtFull' }, rtHalf = { id: 'rtHalf' }, rtDepth = { id: 'rtDepth' };
  gl.bindTexture(GL.TEXTURE_2D, rtFull);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1920, 1080, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(rtFull).w, gl.texDims.get(rtFull).h], [960, 540]);

  gl.bindTexture(GL.TEXTURE_2D, rtHalf);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, cv.width >> 1, cv.height >> 1, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(rtHalf).w, gl.texDims.get(rtHalf).h], [480, 270]);

  gl.bindRenderbuffer(GL.RENDERBUFFER, rtDepth);
  gl.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 1920, 1080);
  assert.deepStrictEqual([gl.rbDims.get(rtDepth).w, gl.rbDims.get(rtDepth).h], [960, 540]);

  // Viewport, scissor, blitFramebuffer, and resolution uniforms (`uRes`, `uTexel`, `iResolution`) remap coherently!
  gl.calls.length = 0;
  gl.viewport(0, 0, 1920, 1080);
  gl.scissor(0, 0, 1920, 1080);
  gl.blitFramebuffer(0, 0, 1920, 1080, 0, 0, 1920, 1080, GL.COLOR_BUFFER_BIT, GL.NEAREST);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'viewport'), ['viewport', 0, 0, 960, 540]);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'scissor'), ['scissor', 0, 0, 960, 540]);
  assert.deepStrictEqual(gl.calls.find(c => c[0] === 'blitFramebuffer'), ['blitFramebuffer', 0, 0, 960, 540, 0, 0, 960, 540]);

  const prog = { id: 'p1' };
  const uRes = gl.getUniformLocation(prog, 'uRes');
  const uTexel = gl.getUniformLocation(prog, 'uTexel');
  const iRes = gl.getUniformLocation(prog, 'iResolution');
  gl.uniform2f(uRes, 1920, 1080);
  gl.uniform2fv(uTexel, new Float32Array([1 / 1920, 1 / 1080]));
  gl.uniform3f(iRes, 1920, 1080, 1.0);
  assert.deepStrictEqual(gl.uniforms.get('uRes'), [960, 540]);
  assert.ok(Math.abs(gl.uniforms.get('uTexel')[0] - 1 / 960) < 1e-6);
  assert.ok(Math.abs(gl.uniforms.get('uTexel')[1] - 1 / 540) < 1e-6);
  assert.deepStrictEqual(gl.uniforms.get('iResolution'), [960, 540, 1.0]);

  // Pre-Draw Hysteresis DRS: 1.5s sustained >28.5ms -> 0 writes in recordFrame, commits pre-draw inside rAF!
  let drawsObserved = 0;
  let canvasWidthDuringDraw = 0;
  w.requestAnimationFrame(function frameCb() {
    drawsObserved += 1;
    canvasWidthDuringDraw = cv.width;
    w.requestAnimationFrame(frameCb);
  });
  const setsBeforeLow = cv.widthSets + cv.heightSets;
  // Run 1000ms (< 1500ms sustain) at 36ms/frame: MUST NOT transition yet!
  for (let i = 0; i < 28; i++) env.tickRaf(36);
  assert.strictEqual(gov.getStats().drsScale, 1.0, 'must not step down before 1.5s sustain');
  assert.strictEqual(cv.widthSets + cv.heightSets, setsBeforeLow);

  // Feed 600ms more directly to recordFrame without tickRaf: recordFrame MUST NOT mutate canvas!
  const setsBeforeDirect = cv.widthSets + cv.heightSets;
  for (let i = 0; i < 18; i++) { env.advanceMs(36); gov.recordFrame(36); }
  assert.strictEqual(cv.widthSets + cv.heightSets, setsBeforeDirect, 'recordFrame MUST NEVER mutate canvas!');

  // Next rAF tick commits DRS pre-draw BEFORE frameCb runs!
  env.tickRaf(36);
  assert.strictEqual(gov.getStats().drsScale, 0.78, 'pre-draw DRS stepped down to 0.78');
  assert.strictEqual(canvasWidthDuringDraw, cv.width, 'canvas resized strictly BEFORE draw callback');
  assert.strictEqual(cv.width, 748, '1920 * 0.5 * 0.78 = 748 even-aligned');
  assert.strictEqual(cv.height, 420);
  assert.deepStrictEqual([gl.texDims.get(rtFull).w, gl.texDims.get(rtFull).h], [748, 420], 'screen-prop RT synced on DRS');
  assert.deepStrictEqual([gl.texDims.get(rtHalf).w, gl.texDims.get(rtHalf).h], [374, 210], 'half-res RT synced on DRS');
  assert.deepStrictEqual([gl.rbDims.get(rtDepth).w, gl.rbDims.get(rtDepth).h], [748, 420], 'depth RB synced on DRS');

  // Cooldown >= 3.0s prevents oscillation even under continuous load!
  for (let i = 0; i < 60; i++) env.tickRaf(36); // 2160ms < 3000ms cooldown
  assert.strictEqual(gov.getStats().drsScale, 0.78, '3s cooldown prevents premature second step-down');

  // Upward recovery after >= 3s cooldown + >= 4s sustained headroom (< 13ms)!
  for (let i = 0; i < 50; i++) env.tickRaf(20); // finish cooldown cleanly
  for (let i = 0; i < 550; i++) env.tickRaf(8); // 4400ms at 8ms/f
  assert.strictEqual(gov.getStats().drsScale, 1.0, 'DRS recovers upward to 1.0 on sustained headroom');

  // Sync-stall suppression: non-rewritten LINK_STATUS / VALIDATE_STATUS / COMPILE_STATUS hit 0 native calls!
  const vs = gl.createShader(GL.VERTEX_SHADER);
  gl.shaderSource(vs, 'void main(){gl_Position=vec4(0.0);}');
  gl.compileShader(vs);
  gl.attachShader(prog, vs);
  gl.linkProgram(prog);
  assert.strictEqual(gl.getShaderParameter(vs, GL.COMPILE_STATUS), true);
  assert.strictEqual(gl.getProgramParameter(prog, GL.LINK_STATUS), true);
  assert.strictEqual(gl.getProgramParameter(prog, GL.VALIDATE_STATUS), true);
  assert.strictEqual(gl.nativeGetShaderParamCalls, 0, 'non-rewritten COMPILE_STATUS suppresses sync stall');
  assert.strictEqual(gl.nativeGetProgParamCalls, 0, 'non-rewritten LINK/VALIDATE_STATUS suppresses sync stall');
  assert.ok(gov.getStats().syncStallsSuppressed >= 3);

  // Cubemap RT cap (1024 -> 256 in auto when FBO-bound) + R32F/RG32F empty RT downgrade!
  const cubeFbo = { id: 'cubeFbo' }, cubeTex = { id: 'cube' }, r32Tex = { id: 'r32' }, rg32Tex = { id: 'rg32' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, cubeFbo);
  gl.bindTexture(GL.TEXTURE_CUBE_MAP, cubeTex);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 8, GL.RGBA32F, 1024, 1024);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  assert.deepStrictEqual([gl.texDims.get(cubeTex).w, gl.texDims.get(cubeTex).h], [256, 256]);
  assert.strictEqual(gl.texDims.get(cubeTex).ifmt, GL.RGBA16F);
  assert.ok(gov.getStats().cubeRtsClamped >= 1);

  gl.bindTexture(GL.TEXTURE_2D, r32Tex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.R32F, 256, 256, 0, GL.RED, GL.FLOAT, null);
  assert.strictEqual(gl.texDims.get(r32Tex).ifmt, GL.R16F);
  assert.strictEqual(gl.texDims.get(r32Tex).type, GL.HALF_FLOAT);

  const rgFbo = { id: 'rgFbo' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, rgFbo);
  gl.bindTexture(GL.TEXTURE_2D, rg32Tex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RG32F, 256, 256);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  assert.strictEqual(gl.texDims.get(rg32Tex).ifmt, GL.RG16F);
  const rgDataTex = { id: 'rgData' };
  gl.bindTexture(GL.TEXTURE_2D, rgDataTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RG32F, 256, 256);
  assert.strictEqual(gl.texDims.get(rgDataTex).ifmt, GL.RG32F, 'non-FBO texStorage2D RG32F DataTexture stays RG32F');
}

// 2. SP-F01: Zero-overhead crisp passthrough (untouched at boot + clean restore on setMode('crisp'))
{
  const envCrisp = createV4Env('crisp', { staticDprCap: 2.0, shadowMapCap: 4096, downgradeFloatRt: false, disableAa: false, msaaCap: 16, finishToFlush: true, capShaderLoops: false, gpuLoadScore: 95 });
  assert.strictEqual(envCrisp.MockGL.prototype.drawElements, envCrisp.origDrawElements, 'crisp boot MUST NOT wrap drawElements');
  assert.strictEqual(envCrisp.MockGL.prototype.viewport, envCrisp.origViewport, 'crisp boot MUST NOT wrap viewport');
  const cvC = new envCrisp.sandbox.HTMLCanvasElement();
  const glC = cvC.getContext('webgl2', { antialias: true });
  assert.strictEqual(glC.ctxAttrs.antialias, true, 'crisp preserves antialias');
  cvC.width = 1920; cvC.height = 1080;
  assert.strictEqual(cvC.width, 1920);
  assert.strictEqual(cvC.height, 1080);

  // Dynamic auto -> crisp restores native prototype methods!
  const envAuto = createV4Env('auto', { staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95 });
  assert.notStrictEqual(envAuto.MockGL.prototype.drawElements, envAuto.origDrawElements, 'auto wraps drawElements');
  envAuto.sandbox.__FABUSHI_WEBGL_GOVERNOR__.setMode('crisp');
  assert.strictEqual(envAuto.MockGL.prototype.drawElements, envAuto.origDrawElements, 'setMode(crisp) restores native drawElements');
  assert.strictEqual(envAuto.MockGL.prototype.viewport, envAuto.origViewport, 'setMode(crisp) restores native viewport');
}

// 3. SP-F02: All 12+ evading GLSL patterns + oversized 4096x2048 RT + shadow/cubemap cadence throttling
{
  const aot = { staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95 };
  const env = createV4Env('auto', aot);
  const w = env.sandbox;
  const gov = w.__FABUSHI_WEBGL_GOVERNOR__;

  const checkOpt = (label, src, expectSubstr) => {
    const out = gov.optimizeFragmentGlsl(src);
    assert.ok(out.includes(expectSubstr), label + ' expected `' + expectSubstr + '` in:\n' + out);
  };
  checkOpt('prismhold 0+uZero 90', 'uniform int uZero; void main(){ vec3 ro=vec3(0.),rd=vec3(1.); float s=0.; for (int i = 0 + uZero; i < 90; i++) { s += length(ro + rd * float(i)); } gl_FragColor=vec4(s); }', 'i < 24');
  checkOpt('prismhold 0+uZero 30 textureGrad', 'uniform int uZero; uniform sampler2D tNormal; void main(){ vec4 c=vec4(0.); for (int i = 0 + uZero; i < 30; i++) { c += textureGrad(tNormal, vec2(0.5), vec2(0.), vec2(0.)); } gl_FragColor=c; }', 'i < 24');
  checkOpt('two-hundred-ms uZero 214 SDF', 'uniform int uZero; void main(){ vec3 ro=vec3(0.),rd=vec3(1.); float t=0.; for (int i = uZero; i < 214; i++) { t += nearMap(ro + rd * t); } gl_FragColor=vec4(t); }', 'i < 48');
  checkOpt('two-hundred-ms uZero 2*N+40', 'uniform int uZero; const int N=8; void main(){ vec3 ro=vec3(0.),rd=vec3(1.); float t=0.; for (int it = uZero; it < 2 * N + 40; it++) { t += carSDF(ro + rd * t); } gl_FragColor=vec4(t); }', 'it < 24');
  checkOpt('mogged uN0 190 SDF', 'uniform int uN0; void main(){ vec3 ro=vec3(0.),rd=vec3(1.); float t=0.; for(int it=uN0; it<190; it++){ t += landH((ro + rd * t).xz); } gl_FragColor=vec4(t); }', 'it < 48');
  const voronoi27 = 'uniform int uN0; void main(){ vec3 ro=vec3(0.),rd=vec3(1.); float d=9.; for(int c=uN0;c<27;c++){ int z=c/9-1; int x=c%3-1; d=min(d,length(ro+rd+vec3(x,0,z))); } gl_FragColor=vec4(d); }';
  assert.strictEqual(gov.optimizeFragmentGlsl(voronoi27), voronoi27, '3x3x3 Voronoi 27-cell loop preserved');
  checkOpt('one-cut -16..16 conv', 'uniform sampler2D tSrc; void main(){ vec4 a=vec4(0.); for (int j = -16; j <= 16; j++) { a += texture(tSrc, vec2(float(j))); } gl_FragColor=a; }', 'j += 2');
  checkOpt('collision-orchestra -24..24 conv', 'uniform sampler2D tStreak; void main(){ vec4 a=vec4(0.); for (int i = -24; i <= 24; i++) { a += texture(tStreak, vec2(float(i))); } gl_FragColor=a; }', 'i += 2');
  checkOpt('one-cut 1..<28 smear', 'uniform vec2 uSmearDir; void main(){ vec4 a=vec4(0.); for (int k = 1; k < 28; k++) { a += vec4(uSmearDir, 0., 1.); } gl_FragColor=a; }', 'k < 24');
  checkOpt('vogel 1..<48 bokeh', 'uniform float uMaxCoC; void main(){ vec4 a=vec4(0.); for (int i = 1; i < 48; i++) { float r = sqrt(float(i) / 48.0) * uMaxCoC; a += vec4(r); } gl_FragColor=a; }', 'i += 2');
  checkOpt('vogel 1..<64 bokeh', 'uniform float uMaxCoC; void main(){ vec4 a=vec4(0.); for(int i=1;i<64;i++){ float r=sqrt(float(i)/64.)*uMaxCoC; a+=vec4(r); } gl_FragColor=a; }', 'i += 2');
  checkOpt('snow-globe spaced 16', 'uniform float shadowRadius; void main(){ float s=0.; for ( int vi = 0; vi < 16; vi ++ ) { float r = sqrt( ( float( vi ) + 0.5 ) / 16.0 ) * max( shadowRadius, 1.0 ); s += r; } gl_FragColor=vec4(s); }', 'vi += 2');
  checkOpt('snow-globe 400 loop', 'uniform float uMaxR; void main(){ float s=0.; for (int i = 0; i < 400; i++) { if (float(i) >= uMaxR) break; s += 1.; } gl_FragColor=vec4(s); }', 'i < 24');
  checkOpt('lanternfall SAMPLES+24', 'const int SAMPLES=16; uniform float uFog; void main(){ float s=0.; for(int i=0;i<SAMPLES+24;i++){ s += cloudDeck(vec3(float(i))); } gl_FragColor=vec4(s); }', 'i < 24');
  checkOpt('lanternfall 72 ++i', 'uniform float uFog; void main(){ float s=0.; for (int i = 0; i < 72; ++i) { s += cloudDeck(vec3(float(i))); } gl_FragColor=vec4(s); }', 'i < 24');
  checkOpt('impossible-house 600 BVH', 'uniform sampler2D uNodes; void main(){ int node=0; vec4 d=vec4(0.); for (int it = 0; it < 600; it++) { d += fetch(uNodes, node * 2); } gl_FragColor=d; }', 'it < 128');
  checkOpt('spectrum-slices 150 cloud', 'uniform int uCloudSteps; void main(){ float a=0.; for (int i = 0; i < 150; i++) { if (i >= uCloudSteps) break; a += cloudH(float(i)); } gl_FragColor=vec4(a); }', 'i < 24');
  checkOpt('the-pilot 200 cloud', 'uniform float uFog; void main(){ float T=1.0; for (int i = 0; i < 200; i++) { if (T < 0.012) break; T *= 0.98; } gl_FragColor=vec4(T); }', 'i < 24');

  // Oversized 4096x2048 RT -> 1024x512 in auto score 95, and auxiliary 896x576 scaled in auto score >= 80!
  const cv = new w.HTMLCanvasElement();
  const gl = cv.getContext('webgl2', {});
  const envTex = { id: 'env4k' }, auxTex = { id: 'aux896' };
  gl.bindTexture(GL.TEXTURE_2D, envTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 4096, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(envTex).w, gl.texDims.get(envTex).h], [1024, 512]);
  gl.bindTexture(GL.TEXTURE_2D, auxTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 896, 576, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(auxTex).w, gl.texDims.get(auxTex).h], [672, 432]);

  // Shadow pass cadence throttling: boot frames 0 & 1 render; frame 2 elides bind + skips clear & draw; flushShadows forces refresh!
  const shFbo = { id: 'shFbo' }, shDep = { id: 'shDep' };
  gl.bindTexture(GL.TEXTURE_2D, shDep);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2048, 2048);
  gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, shDep, 0);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);

  function runShadowFrame() {
    gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo);
    gl.clear(GL.DEPTH_BUFFER_BIT);
    gl.drawElements(GL.TRIANGLES, 300, 0, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);
    gov.recordFrame(16.6);
  }
  gl.nativeBindFboCalls = 0; gl.nativeClearCalls = 0; gl.nativeDrawCalls = 0;
  runShadowFrame(); // frame 0 -> renders (renderedCount = 1)
  runShadowFrame(); // frame 1 -> renders (renderedCount = 2)
  assert.strictEqual(gl.nativeDrawCalls, 2);
  assert.strictEqual(gl.nativeClearCalls, 2);
  assert.strictEqual(gov.getStats().shadowPassesSkipped, 0);

  const bindsBefore = gl.nativeBindFboCalls;
  runShadowFrame(); // frame 2 -> SKIPPED (cadence 2: elides bindFramebuffer + clear + draw + redundant null re-bind!)
  assert.strictEqual(gl.nativeDrawCalls, 2, 'skipped shadow pass MUST skip drawElements');
  assert.strictEqual(gl.nativeClearCalls, 2, 'skipped shadow pass MUST skip clear (zero black shadow flash)');
  assert.strictEqual(gl.nativeBindFboCalls, bindsBefore, 'skipped shadow pass MUST elide BOTH bindFramebuffer calls');
  assert.strictEqual(gov.getStats().shadowPassesSkipped, 1);

  runShadowFrame(); // frame 3 -> renders again (age = 2 >= cadence 2)
  assert.strictEqual(gl.nativeDrawCalls, 3);

  // flushShadows() immediately forces frame 4 to render instead of skipping!
  gov.flushShadows();
  runShadowFrame(); // frame 4 -> forced render!
  assert.strictEqual(gl.nativeDrawCalls, 4, 'flushShadows() immediately forces shadow refresh');

  // Structural/readback op during skipped frame 5 (age = 1 < 2) flushes the elided FBO bind cleanly!
  const bindsPreFlush = gl.nativeBindFboCalls;
  gl.bindFramebuffer(GL.FRAMEBUFFER, shFbo); // frame 5 -> elided!
  assert.strictEqual(gl.nativeBindFboCalls, bindsPreFlush, 'frame 5 shadow bind is elided');
  gl.checkFramebufferStatus(GL.FRAMEBUFFER);
  assert.strictEqual(gl.nativeBindFboCalls, bindsPreFlush + 1, 'checkFramebufferStatus flushes elided bind');
  // 4. P0-2 Regression: Cubemap FBO + DEPTH_COMPONENT24 RB -> 0 GL_INVALID_OPERATION & matching 256x256 GPU dims!
  {
    const envCube = createV4Env('auto', aot);
    const glC = new envCube.sandbox.HTMLCanvasElement().getContext('webgl2', {});
    for (const depthFirst of [true, false]) {
      const fbo = { id: 'cubeFbo_' + depthFirst }, cube = { id: 'cube_' + depthFirst }, dep = { id: 'dep_' + depthFirst };
      glC.bindTexture(GL.TEXTURE_CUBE_MAP, cube);
      glC.texImage2D(GL.TEXTURE_CUBE_MAP_POSITIVE_X, 0, GL.RGBA16F, 1024, 1024, 0, GL.RGBA, GL.HALF_FLOAT, null);
      glC.bindRenderbuffer(GL.RENDERBUFFER, dep);
      glC.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 1024, 1024);
      glC.bindFramebuffer(GL.FRAMEBUFFER, fbo);
      if (depthFirst) {
        glC.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, dep);
        glC.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_CUBE_MAP_POSITIVE_X, cube, 0);
      } else {
        glC.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_CUBE_MAP_POSITIVE_X, cube, 0);
        glC.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, dep);
      }
      assert.strictEqual(glC.invalidOpCount, 0, 'cubemap FBO sync MUST emit 0 GL_INVALID_OPERATION');
      assert.deepStrictEqual([glC.texDims.get(cube).w, glC.texDims.get(cube).h], [256, 256]);
      assert.deepStrictEqual([glC.rbDims.get(dep).w, glC.rbDims.get(dep).h], [256, 256], 'depth RB synced to 256x256 cubemap');
    }
  }

  // 5. P1-1 Regression: Pre-Draw DRS with cv.width/cv.height viewport + cached boot uRes + inverted-Y blit + 4-arg uniform2fv!
  {
    const envD = createV4Env('auto', aot);
    const wD = envD.sandbox, govD = wD.__FABUSHI_WEBGL_GOVERNOR__;
    const cvD = new wD.HTMLCanvasElement();
    const glD = cvD.getContext('webgl2', {});
    cvD.width = 1920; cvD.height = 1080;
    const bootW = cvD.width, bootH = cvD.height;
    assert.deepStrictEqual([bootW, bootH], [960, 540]);
    glD.viewport(0, 0, bootW, bootH);
    glD.scissor(0, 0, bootW, bootH);
    const pD = { id: 'pD' };
    const uResD = glD.getUniformLocation(pD, 'uRes');
    const uTexelD = glD.getUniformLocation(pD, 'uTexel');
    glD.uniform2f(uResD, bootW, bootH);
    assert.deepStrictEqual(glD.lastVp, [0, 0, 960, 540]);
    assert.deepStrictEqual(glD.uniforms.get('uRes'), [960, 540]);

    wD.requestAnimationFrame(function loop() { wD.requestAnimationFrame(loop); });
    for (let i = 0; i < 50; i++) envD.tickRaf(36); // > 1.5s sustain -> DRS 0.78 (748x420)
    assert.strictEqual(govD.getStats().drsScale, 0.78);
    assert.deepStrictEqual([cvD.width, cvD.height], [748, 420]);
    assert.deepStrictEqual(glD.lastVp, [0, 0, 748, 420], 'post-DRS viewport MUST be 748x420 (NOT double-scaled 374x210!)');
    assert.deepStrictEqual(glD.lastScissor, [0, 0, 748, 420], 'post-DRS scissor MUST be 748x420');

    glD.uniform2f(uResD, bootW, bootH);
    assert.deepStrictEqual(glD.uniforms.get('uRes'), [748, 420], 'cached boot uRes maps to 748x420 (NOT 374x210!)');
    glD.uniform2fv(uTexelD, new Float32Array([1 / bootW, 1 / bootH]));
    assert.ok(Math.abs(glD.uniforms.get('uTexel')[0] - 1 / 748) < 1e-6);
    assert.ok(Math.abs(glD.uniforms.get('uTexel')[1] - 1 / 420) < 1e-6);
    glD.viewport(0, 0, bootW, bootH);
    assert.deepStrictEqual(glD.lastVp, [0, 0, 748, 420], 'cached boot viewport call maps to 748x420');

    // Inverted-Y blitFramebuffer preserves signed ordering!
    glD.calls.length = 0;
    glD.blitFramebuffer(0, 1080, 1920, 0, 0, 0, 1920, 1080, GL.COLOR_BUFFER_BIT, GL.NEAREST);
    assert.deepStrictEqual(glD.calls.find(c => c[0] === 'blitFramebuffer'), ['blitFramebuffer', 0, 420, 748, 0, 0, 0, 748, 420]);

    // WebGL2 4-arg uniform2fv(loc, data, srcOffset, srcLength) passes through untouched!
    const v4 = new Float32Array([960, 540, 1, 2]);
    glD.uniform2fv(uResD, v4, 0, 2);
    assert.strictEqual(glD.uniformRawArgs.get('uRes').length, 4, '4-arg WebGL2 uniform2fv overload preserved');
  }

  // 6. P1-2 Regression: Three.js WebGLState viewport/scissor cache across skipped shadow pass -> bloomFbo + GL_READ_FRAMEBUFFER flush + attachShader cache clear!
  {
    const envT = createV4Env('auto', aot);
    const govT = envT.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const cvT = new envT.sandbox.HTMLCanvasElement();
    const glT = cvT.getContext('webgl2', {});
    cvT.width = 1920; cvT.height = 1080;

    // Simulate Three.js WebGLState caching currentViewport / currentScissor on JS side
    let cachedVp = null, cachedSc = null;
    const threeSetVp = (x, y, w, h) => {
      if (cachedVp && cachedVp[0] === x && cachedVp[1] === y && cachedVp[2] === w && cachedVp[3] === h) return;
      cachedVp = [x, y, w, h]; glT.viewport(x, y, w, h);
    };
    const threeSetSc = (x, y, w, h) => {
      if (cachedSc && cachedSc[0] === x && cachedSc[1] === y && cachedSc[2] === w && cachedSc[3] === h) return;
      cachedSc = [x, y, w, h]; glT.scissor(x, y, w, h);
    };

    const sFbo = { id: 'sFbo' }, sDep = { id: 'sDep' };
    glT.bindTexture(GL.TEXTURE_2D, sDep);
    glT.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 1024, 1024);
    glT.bindFramebuffer(GL.FRAMEBUFFER, sFbo);
    glT.framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, sDep, 0);

    const bFbo = { id: 'bFbo' }, bCol = { id: 'bCol' };
    glT.bindTexture(GL.TEXTURE_2D, bCol);
    glT.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1024, 1024, 0, GL.RGBA, GL.HALF_FLOAT, null);
    glT.bindFramebuffer(GL.FRAMEBUFFER, bFbo);
    glT.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, bCol, 0);
    glT.bindFramebuffer(GL.FRAMEBUFFER, null);
    assert.deepStrictEqual([glT.texDims.get(bCol).w, glT.texDims.get(bCol).h], [768, 768]);

    for (let f = 0; f < 3; f++) {
      glT.bindFramebuffer(GL.FRAMEBUFFER, sFbo);
      threeSetVp(0, 0, 1024, 1024); threeSetSc(0, 0, 1024, 1024);
      glT.clear(GL.DEPTH_BUFFER_BIT);
      glT.drawElements(GL.TRIANGLES, 120, 0, 0);

      // Bloom pass has identical 1024x1024 logical dims -> Three.js WebGLState ELIDES gl.viewport/scissor!
      glT.bindFramebuffer(GL.FRAMEBUFFER, bFbo);
      threeSetVp(0, 0, 1024, 1024); threeSetSc(0, 0, 1024, 1024);
      assert.deepStrictEqual(glT.lastVp, [0, 0, 768, 768], 'frame ' + f + ' bloomFbo MUST get [0,0,768,768] (NOT stale defaultFbo 960x540!)');
      assert.deepStrictEqual(glT.lastScissor, [0, 0, 768, 768], 'frame ' + f + ' bloomFbo scissor MUST get [0,0,768,768]');
      glT.drawElements(GL.TRIANGLES, 6, 0, 0);

      glT.bindFramebuffer(GL.FRAMEBUFFER, null);
      threeSetVp(0, 0, 1920, 1080); threeSetSc(0, 0, 1920, 1080);
      glT.drawElements(GL.TRIANGLES, 6, 0, 0);
      govT.recordFrame(16.6);
    }
    assert.strictEqual(govT.getStats().shadowPassesSkipped, 1);

    // GL_DRAW_FRAMEBUFFER after elided GL_FRAMEBUFFER flushes GL_READ_FRAMEBUFFER cleanly
    glT.bindFramebuffer(GL.FRAMEBUFFER, sFbo); // frame 3 renders -> force frame 4 skip
    glT.drawElements(GL.TRIANGLES, 12, 0, 0);
    glT.bindFramebuffer(GL.FRAMEBUFFER, null);
    govT.recordFrame(16.6);
    glT.bindFramebuffer(GL.FRAMEBUFFER, sFbo); // skipped! boundReadFbo=sFbo, realBoundReadFbo=null
    glT.bindFramebuffer(GL.DRAW_FRAMEBUFFER, bFbo);
    assert.strictEqual(glT.boundReadFbo, sFbo, 'GL_READ_FRAMEBUFFER flushed on subsequent GL_DRAW_FRAMEBUFFER bind');

    // attachShader/detachShader clears progParamCache
    const pr = { id: 'pr' }, sh1 = glT.createShader(GL.VERTEX_SHADER);
    glT.getProgramParameter(pr, 0x8B85 /* ATTACHED_SHADERS */);
    const callsBeforeAttach = glT.nativeGetProgParamCalls;
    glT.attachShader(pr, sh1);
    glT.getProgramParameter(pr, 0x8B85);
    assert.strictEqual(glT.nativeGetProgParamCalls, callsBeforeAttach + 1, 'attachShader clears progParamCache');
  }

  // 7. P1-3 Regression: Verbatim real lanternfall.fapp shaders optimized + verbatim snow-globe.fapp NOT darkened 50%!
  {
    const lanternVolumeReal = `
      uniform highp sampler3D gasNoise;
      vec3 radiance(vec3 p) { return vec3(textureLod(gasNoise, p, 0.0).r); }
      void main() {
        float n = floor(mix(6., float(SAMPLES) + 24., 1.0));
        float invN = 1. / n;
        vec3 light = vec3(0.);
        for(int i=0;i<SAMPLES+24;i++) {
          if(float(i)>=n) break;
          light += radiance(vec3(float(i) * invN));
        }
        gl_FragColor = vec4(light, 1.);
      }`;
    checkOpt('real lanternfall volume.js', lanternVolumeReal, 'i < 24');

    const lanternFoldReal = `
      vec4 skyFoldExposure(sampler2D frame, vec2 uv, vec2 velocity, vec2 curvature) {
        int taps = int(min(72., ceil(2. * length(velocity))));
        vec4 sum = vec4(0.); float norm = 0.;
        for (int i = 0; i < 72; ++i) {
          if (i >= taps) break;
          float t = (float(i) + 0.5) * (2. / float(taps)) - 1.;
          float w = 1. - .86 * t * t;
          sum += w * textureLod(frame, uv + t * velocity, 0.);
          norm += w;
        }
        return sum / max(.001, norm);
      }`;
    checkOpt('real lanternfall sky/fold/index.js', lanternFoldReal, 'i < 24');

    const snowGlobeReal = `
      uniform float shadowRadius;
      float getShadow(sampler2D shadowMap, vec2 shadowMapSize, vec3 shadowCoord) {
        vec2 texelSize = vec2( 1.0 ) / shadowMapSize;
        float phi = fract( 52.9829189 * fract( dot( gl_FragCoord.xy, vec2( 0.06711056, 0.00583715 ) ) ) ) * 6.2831853;
        float shadow = 0.0;
        for ( int vi = 0; vi < 16; vi ++ ) {
          float rr = sqrt( ( float( vi ) + 0.5 ) / 16.0 ) * max( shadowRadius, 1.0 );
          float th = float( vi ) * 2.39996323 + phi;
          shadow += texture2DCompare( shadowMap, shadowCoord.xy + vec2( cos( th ), sin( th ) ) * rr * texelSize, shadowCoord.z );
        }
        shadow /= 16.0;
        return shadow;
      }`;
    assert.strictEqual(
      gov.optimizeFragmentGlsl(snowGlobeReal),
      snowGlobeReal,
      'real snow-globe.fapp PCF_SOFT with fixed `shadow /= 16.0;` MUST NOT be strided (prevents 50% sunlight darkening!)'
    );
  }
}

// 8. P1-5 Performance Proof: WebGL2 Governor v4 hot-path wrapper overhead < 0.1ms/frame in BOTH auto AND crisp!
{
  function benchMode(mode) {
    const aot = { staticDprCap: mode === 'crisp' ? 2.0 : 0.88, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95 };
    const env = createV4Env(mode, aot);
    const cv = new env.sandbox.HTMLCanvasElement();
    const gl = cv.getContext('webgl2', {});
    cv.width = 1920; cv.height = 1080;
    const fbo = { id: 'fb' }, tex = { id: 'tx' }, prog = { id: 'pr' };
    gl.bindTexture(GL.TEXTURE_2D, tex);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 1024, 1024, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
    gl.bindFramebuffer(GL.FRAMEBUFFER, fbo);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tex, 0);
    gl.bindFramebuffer(GL.FRAMEBUFFER, null);
    const uRes = gl.getUniformLocation(prog, 'uRes');
    const uOther = gl.getUniformLocation(prog, 'uTime');
    // Disable call recording array growth during perf loop so we measure pure wrapper CPU cost!
    gl.calls = { push: () => {} };

    function runFrame() {
      gl.bindFramebuffer(GL.FRAMEBUFFER, fbo);
      gl.viewport(0, 0, 1024, 1024);
      for (let d = 0; d < 25; d++) {
        gl.activeTexture(GL.TEXTURE0);
        gl.bindTexture(GL.TEXTURE_2D, tex);
        gl.uniform2f(uOther, d, 1.0);
        gl.drawElements(GL.TRIANGLES, 120, 0, 0);
      }
      gl.bindFramebuffer(GL.FRAMEBUFFER, null);
      gl.viewport(0, 0, 1920, 1080);
      gl.uniform2f(uRes, 1920, 1080);
      for (let d = 0; d < 25; d++) {
        gl.drawArrays(GL.TRIANGLES, 0, 6);
      }
      env.sandbox.__FABUSHI_WEBGL_GOVERNOR__.recordFrame(16.6);
    }
    for (let w = 0; w < 300; w++) runFrame(); // V8 JIT warmup
    const FRAMES = 2000;
    const t0 = process.hrtime.bigint();
    for (let f = 0; f < FRAMES; f++) runFrame();
    const elapsedMs = Number(process.hrtime.bigint() - t0) / 1e6;
    return elapsedMs / FRAMES;
  }
  const autoMs = benchMode('auto');
  const crispMs = benchMode('crisp');
  console.log('WEBGL2_GOV_V4_OVERHEAD auto=' + autoMs.toFixed(4) + 'ms/f crisp=' + crispMs.toFixed(4) + 'ms/f');
  assert.ok(autoMs < 0.1, 'auto mode governor overhead MUST be < 0.1ms/frame, got ' + autoMs.toFixed(4) + 'ms/f');
  assert.ok(crispMs < 0.1, 'crisp mode governor overhead MUST be < 0.1ms/frame, got ' + crispMs.toFixed(4) + 'ms/f');
}

console.log('ALL WEBGL2 GOVERNOR V4 (SP-F01 + SP-F02) TESTS PASSED!');
"#;
