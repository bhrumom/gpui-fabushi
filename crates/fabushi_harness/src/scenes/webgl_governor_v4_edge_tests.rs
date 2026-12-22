#![cfg(test)]

//! Iteration 3 edge-case & adversarial regression suite for WebGL2 Governor v4 (`SP-F01` & `SP-F02`):
//! - `[P0-1]` `KHR_parallel_shader_compile` (`0x91B1`) & `DELETE_STATUS` (`0x8B80`) uncached polling
//! - `[P0-2]` Non-FBO `texStorage2D` (`TEXTURE_2D` & `TEXTURE_CUBE_MAP`) preserved vs FBO-bound scaled
//! - `[P1-1]` `planRtSize` Rule 3 no Frame-1 double-shrink on `cv.width/height` + unscaled-boot DRS FBO
//! - `[P1-2]` Dynamic `setMode` transitions (`auto->crisp->auto`, `auto->crisp`, `crisp->extreme`, `auto(DRS)->turbo`)
//! - `[P1-3]` Pre-`getContext('webgl2')` canvas scaling + `defaultFbo` init on `auto`/`turbo` windows
//! - `[P1-4]` `deleteFramebuffer` bind clear, in-place FBO texture/RB resize, manual mip `lvl > 0`
//! - `[P1-5]` `deleteShader` before `getProgramParameter(prog, LINK_STATUS)` self-heal
//! - `[P1-6]` Verbatim real fleet GLSL (`mogged`, `humanity-in-80-seconds`, `leviathan-engine-opus`,
//!   `landing-page-sonnet`, `one-cut` symmetric `convStride=3`, `galaxy-space-shooter-swarm` `tFeat`)
//! - `[Iter4]` `[P0-2-REMAINDER]` Three.js r180 / `lanternfall.fapp` lazy `texStorage2D`+`texSubImage2D`
//!   while `WebGLRenderTarget`/`EffectComposer` FBO is bound, raw WebGL2 `512x512` 2-attachment MRT FBO
//!   parity, re-entrant `canvas.getContext('webgl2')`, and `planRtSize` Rule 3 before Rule 2 (`2560x1440`).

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
fn webgl_governor_v4_iter3_edge_and_fleet_regressions_pass_in_node_vm() {
    if !node_available() {
        return;
    }
    let head = build_runtime_preload_shim_script();
    let scripts = extract_script_bodies(head);
    assert_eq!(scripts.len(), 2);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("shim.js"), &scripts[0]).expect("write shim");
    std::fs::write(dir.path().join("gov.js"), &scripts[1]).expect("write gov");
    let harness = dir.path().join("run_v4_edge.js");
    std::fs::write(&harness, NODE_V4_EDGE_HARNESS_JS).expect("write edge harness");

    let out = Command::new("node")
        .arg(&harness)
        .current_dir(dir.path())
        .output()
        .expect("run node v4 edge harness");
    assert!(
        out.status.success(),
        "Node WebGL2 v4 edge harness failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&out.stdout));
}

const NODE_V4_EDGE_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');

const GL = {
  TEXTURE_2D: 0x0DE1, TEXTURE_CUBE_MAP: 0x8513, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
  TEXTURE0: 0x84C0, RENDERBUFFER: 0x8D41,
  FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
  COLOR_ATTACHMENT0: 0x8CE0, COLOR_ATTACHMENT1: 0x8CE1, DEPTH_ATTACHMENT: 0x8D00,
  FRAMEBUFFER_COMPLETE: 0x8CD5, COLOR_BUFFER_BIT: 0x4000, DEPTH_BUFFER_BIT: 0x0100,
  DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC,
  RGBA16F: 0x881A, RGBA8: 0x8058, RG8: 0x822B, RG: 0x8227,
  RGBA: 0x1908, UNSIGNED_BYTE: 0x1401, HALF_FLOAT: 0x140B,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31,
  DELETE_STATUS: 0x8B80, COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
  COMPLETION_STATUS_KHR: 0x91B1
};

function createEdgeEnv(dprMode, aot, winW, winH) {
  let nowMs = 1000;
  let nextRafId = 1;
  const rafs = new Map();

  class MockGL {
    constructor(canvas, opts) {
      this.canvas = canvas;
      this.ctxAttrs = opts;
      this.texDims = new Map();
      this.texMipDims = new Map();
      this.rbDims = new Map();
      this.boundTex2D = null;
      this.boundTexCube = null;
      this.boundRb = null;
      this.boundDrawFbo = null;
      this.boundReadFbo = null;
      this.fboColorAtts = new Map();
      this.deletedFbos = new Set();
      this.lastVp = null;
      this.lastScissor = null;
      this.invalidOpCount = 0;
      this.invalidValueCount = 0;
      this.shaderSources = new Map();
      this.shaderDeleted = new Set();
      this.compileFail = new Set();
      this.failText = null;
      this.progAttached = new Map();
      this.progLinkedOk = new Map();
      this.completionSeq = new Map();
      this.nativeShaderParamPolls = 0;
      this.nativeProgParamPolls = 0;
      this.nextShaderId = 1;
    }
    activeTexture() {}
    bindTexture(t, tex) {
      if (t === GL.TEXTURE_2D) this.boundTex2D = tex;
      else if (t === GL.TEXTURE_CUBE_MAP) this.boundTexCube = tex;
    }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) {
      if (fbo && this.deletedFbos.has(fbo)) {
        this.invalidOpCount += 1;
        return;
      }
      if (t === GL.FRAMEBUFFER) { this.boundDrawFbo = fbo; this.boundReadFbo = fbo; }
      else if (t === GL.DRAW_FRAMEBUFFER) this.boundDrawFbo = fbo;
      else if (t === GL.READ_FRAMEBUFFER) this.boundReadFbo = fbo;
    }
    deleteFramebuffer(fbo) {
      if (!fbo) return;
      this.deletedFbos.add(fbo);
      if (this.boundDrawFbo === fbo) this.boundDrawFbo = null;
      if (this.boundReadFbo === fbo) this.boundReadFbo = null;
    }
    texImage2D() {
      if (arguments.length === 9) {
        const [t, lvl, ifmt, w, h, border, fmt, type] = arguments;
        const key = t === GL.TEXTURE_2D ? this.boundTex2D : this.boundTexCube;
        if (key) {
          if (lvl === 0) this.texDims.set(key, { t, ifmt, w, h, fmt, type });
          let mips = this.texMipDims.get(key);
          if (!mips) { mips = new Map(); this.texMipDims.set(key, mips); }
          mips.set(lvl, [w, h]);
        }
      }
    }
    texStorage2D(t, lvls, ifmt, w, h) {
      const key = t === GL.TEXTURE_2D ? this.boundTex2D : this.boundTexCube;
      if (key) this.texDims.set(key, { t, ifmt, w, h, lvls, immutable: true });
    }
    texSubImage2D(t, lvl, xoff, yoff, w, h) {
      const key = t === GL.TEXTURE_2D ? this.boundTex2D : this.boundTexCube;
      const d = key ? this.texDims.get(key) : null;
      if (d && (xoff + w > d.w || yoff + h > d.h)) this.invalidValueCount += 1;
    }
    generateMipmap() {}
    renderbufferStorage(t, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples: 0 });
    }
    renderbufferStorageMultisample(t, s, ifmt, w, h) {
      if (this.boundRb) this.rbDims.set(this.boundRb, { ifmt, w, h, samples: s });
    }
    framebufferTexture2D(t, att, tt, tex) {
      const fbo = t === GL.READ_FRAMEBUFFER ? this.boundReadFbo : this.boundDrawFbo;
      if (!fbo) return;
      let m = this.fboColorAtts.get(fbo);
      if (!m) { m = new Map(); this.fboColorAtts.set(fbo, m); }
      if (tex) m.set(att, tex);
      else m.delete(att);
    }
    framebufferRenderbuffer() {}
    checkFramebufferStatus(t) {
      const fbo = t === GL.READ_FRAMEBUFFER ? this.boundReadFbo : this.boundDrawFbo;
      const m = fbo ? this.fboColorAtts.get(fbo) : null;
      if (m && m.size > 1) {
        let refW = -1, refH = -1;
        for (const tex of m.values()) {
          const d = this.texDims.get(tex);
          if (!d) return 0x8CD6;
          if (refW < 0) { refW = d.w; refH = d.h; }
          else if (d.w !== refW || d.h !== refH) return 0x8CD6;
        }
      }
      return 0x8CD5;
    }
    readPixels() {}
    copyTexImage2D() {}
    copyTexSubImage2D() {}
    drawBuffers() {}
    blitFramebuffer() {}
    viewport(x, y, w, h) { this.lastVp = [x, y, w, h]; }
    scissor(x, y, w, h) { this.lastScissor = [x, y, w, h]; }
    clear() {}
    clearBufferfv() {}
    clearBufferiv() {}
    clearBufferuiv() {}
    clearBufferfi() {}
    drawArrays() {}
    drawElements() {}
    drawRangeElements() {}
    drawArraysInstanced() {}
    drawElementsInstanced() {}
    finish() {}
    flush() {}
    createShader(type) { return { id: this.nextShaderId++, type }; }
    shaderSource(sh, src) {
      if (this.shaderDeleted.has(sh)) { this.invalidOpCount += 1; return; }
      this.shaderSources.set(sh, src);
    }
    compileShader(sh) {
      if (this.shaderDeleted.has(sh)) { this.invalidOpCount += 1; return; }
      const s = this.shaderSources.get(sh) || '';
      if (this.failText && s.includes(this.failText)) this.compileFail.add(sh);
      else this.compileFail.delete(sh);
    }
    deleteShader(sh) { if (sh) this.shaderDeleted.add(sh); }
    getShaderParameter(sh, pname) {
      this.nativeShaderParamPolls += 1;
      if (pname === GL.COMPLETION_STATUS_KHR) {
        const seq = this.completionSeq.get(sh);
        return (seq && seq.length) ? seq.shift() : true;
      }
      if (pname === GL.DELETE_STATUS) return this.shaderDeleted.has(sh);
      if (pname === GL.COMPILE_STATUS) return !this.compileFail.has(sh);
      return true;
    }
    attachShader(p, sh) {
      let set = this.progAttached.get(p);
      if (!set) { set = new Set(); this.progAttached.set(p, set); }
      set.add(sh);
    }
    detachShader(p, sh) {
      const set = this.progAttached.get(p);
      if (set) set.delete(sh);
    }
    linkProgram(p) {
      const set = this.progAttached.get(p) || new Set();
      let ok = set.size > 0;
      set.forEach((sh) => { if (this.compileFail.has(sh)) ok = false; });
      this.progLinkedOk.set(p, ok);
    }
    deleteProgram(p) { this.progAttached.delete(p); this.progLinkedOk.delete(p); }
    getProgramParameter(p, pname) {
      this.nativeProgParamPolls += 1;
      if (pname === GL.COMPLETION_STATUS_KHR) {
        const seq = this.completionSeq.get(p);
        return (seq && seq.length) ? seq.shift() : true;
      }
      if (pname === GL.LINK_STATUS) return !!this.progLinkedOk.get(p);
      return true;
    }
    getUniformLocation(p, name) { return { name }; }
    uniform2f() {}
    uniform2fv() {}
    uniform3f() {}
    uniform3fv() {}
  }

  class MockCanvas {
    constructor(w, h) {
      this.tagName = 'CANVAS';
      this._w = w || 300; this._h = h || 150;
      this.isConnected = true; this.style = {};
    }
    get width() { return this._w; }
    set width(v) { this._w = v; }
    get height() { return this._h; }
    set height(v) { this._h = v; }
    getContext(type, opts) {
      if (String(type).toLowerCase() === '2d') return { fillRect: () => {} };
      if (!this._gl) this._gl = new MockGL(this, opts);
      return this._gl;
    }
  }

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
    devicePixelRatio: 2.0, innerWidth: winW || 1280, innerHeight: winH || 720,
    __FABUSHI_SHIM_CFG__: { muted: false, dprMode, preload: false, aot },
    addEventListener: () => {}, dispatchEvent: () => {},
    document: { addEventListener: () => {}, dispatchEvent: () => {}, querySelectorAll: () => [] }
  };
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  return {
    sandbox,
    tickRaf: (dt) => {
      nowMs += dt;
      const batch = Array.from(rafs.entries());
      rafs.clear();
      for (const [, cb] of batch) cb(nowMs);
    }
  };
}

const HEAVY_AOT = {
  staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true,
  disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true, gpuLoadScore: 95
};

// [P0-1] KHR_parallel_shader_compile (0x91B1) & DELETE_STATUS (0x8B80) MUST NEVER be cached!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gl = new env.sandbox.HTMLCanvasElement().getContext('webgl2', {});
  const prog = { id: 'p_async' }, sh = gl.createShader(GL.FRAGMENT_SHADER);
  gl.completionSeq.set(prog, [false, false, true]);
  gl.completionSeq.set(sh, [false, false, true]);

  const progPolls = [
    gl.getProgramParameter(prog, GL.COMPLETION_STATUS_KHR),
    gl.getProgramParameter(prog, GL.COMPLETION_STATUS_KHR),
    gl.getProgramParameter(prog, GL.COMPLETION_STATUS_KHR)
  ];
  assert.deepStrictEqual(progPolls, [false, false, true], 'program 0x91B1 MUST transition false->false->true');
  assert.strictEqual(gl.nativeProgParamPolls, 3, 'program 0x91B1 MUST hit native GL on every poll');

  const shPolls = [
    gl.getShaderParameter(sh, GL.COMPLETION_STATUS_KHR),
    gl.getShaderParameter(sh, GL.COMPLETION_STATUS_KHR),
    gl.getShaderParameter(sh, GL.COMPLETION_STATUS_KHR)
  ];
  assert.deepStrictEqual(shPolls, [false, false, true], 'shader 0x91B1 MUST transition false->false->true');
  assert.strictEqual(gl.nativeShaderParamPolls, 3, 'shader 0x91B1 MUST hit native GL on every poll');

  assert.strictEqual(gl.getShaderParameter(sh, GL.DELETE_STATUS), false);
  gl.deleteShader(sh);
  assert.strictEqual(gl.getShaderParameter(sh, GL.DELETE_STATUS), true, 'DELETE_STATUS MUST reflect live state');
}

// [P0-2] texStorage2D MUST NOT shrink non-FBO Texture/DataTexture/CubeTexture; FBO-bound & depth still scale!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gl = new env.sandbox.HTMLCanvasElement().getContext('webgl2', {});
  const dataTex = { id: 'lakesData' }, skyCube = { id: 'skyCube' };

  gl.bindTexture(GL.TEXTURE_2D, dataTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 2048, 4096);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 2048, 4096, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(dataTex).w, gl.texDims.get(dataTex).h], [2048, 4096], 'non-FBO 2D DataTexture kept unscaled');

  gl.bindTexture(GL.TEXTURE_CUBE_MAP, skyCube);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 1, GL.RGBA8, 1024, 1024);
  gl.texSubImage2D(GL.TEXTURE_CUBE_MAP_POSITIVE_X, 0, 0, 0, 1024, 1024, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(skyCube).w, gl.texDims.get(skyCube).h], [1024, 1024], 'non-FBO CubeTexture kept unscaled');
  assert.strictEqual(gl.invalidValueCount, 0, '0 GL_INVALID_VALUE on texSubImage2D');

  // FBO-bound texStorage2D color + cubemap + depth still scale cleanly!
  const rtFbo = { id: 'rtFbo' }, rtTex = { id: 'rtTex' }, rtCube = { id: 'rtCube' }, depTex = { id: 'depTex' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, rtFbo);
  gl.bindTexture(GL.TEXTURE_2D, rtTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA16F, 2048, 2048);
  assert.deepStrictEqual([gl.texDims.get(rtTex).w, gl.texDims.get(rtTex).h], [1024, 1024], 'FBO-bound 2D RT still scales');

  gl.bindTexture(GL.TEXTURE_CUBE_MAP, rtCube);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 8, GL.RGBA16F, 1024, 1024);
  assert.deepStrictEqual([gl.texDims.get(rtCube).w, gl.texDims.get(rtCube).h], [256, 256], 'FBO-bound cubemap RT still scales');

  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  gl.bindTexture(GL.TEXTURE_2D, depTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.DEPTH_COMPONENT32F, 2048, 2048);
  assert.deepStrictEqual([gl.texDims.get(depTex).w, gl.texDims.get(depTex).h], [1024, 1024], 'depth texStorage2D still scales');
}

// [P1-1] Rule 3: (a) cv.width/height FBO avoids Frame-1 double-shrink; (b) unscaled boot still DRS-tracks FBO!
{
  // (a) 1920x1080 boot-scaled to 960x540 -> FBO allocated via cv.width, cv.height stays 960x540 & tracks DRS to 748x420
  const envA = createEdgeEnv('auto', HEAVY_AOT);
  const cvA = new envA.sandbox.HTMLCanvasElement();
  const glA = cvA.getContext('webgl2', {});
  cvA.width = 1920; cvA.height = 1080;
  assert.deepStrictEqual([cvA.width, cvA.height], [960, 540]);
  const fboTexA = { id: 'fboTexA' };
  glA.bindTexture(GL.TEXTURE_2D, fboTexA);
  glA.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, cvA.width, cvA.height, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([glA.texDims.get(fboTexA).w, glA.texDims.get(fboTexA).h], [960, 540], 'MUST NOT double-shrink 960x540 -> 480x270 on Frame 1!');
  envA.sandbox.requestAnimationFrame(function loop() { envA.sandbox.requestAnimationFrame(loop); });
  for (let i = 0; i < 50; i++) envA.tickRaf(36);
  assert.deepStrictEqual([cvA.width, cvA.height], [748, 420]);
  assert.deepStrictEqual([glA.texDims.get(fboTexA).w, glA.texDims.get(fboTexA).h], [748, 420], 'screenProp=1 FBO tracks DRS to 748x420');

  // (b) Non-scaled 960x540 boot (`df.scaled === false`) tags FBO screenProp=1 & DRS shrinks BOTH canvas and FBO to 748x420!
  const envB = createEdgeEnv('auto', HEAVY_AOT);
  const cvB = new envB.sandbox.HTMLCanvasElement(960, 540);
  const glB = cvB.getContext('webgl2', {});
  assert.deepStrictEqual([cvB.width, cvB.height], [960, 540]);
  const fboTexB = { id: 'fboTexB' };
  glB.bindTexture(GL.TEXTURE_2D, fboTexB);
  glB.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 960, 540, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([glB.texDims.get(fboTexB).w, glB.texDims.get(fboTexB).h], [960, 540]);
  envB.sandbox.requestAnimationFrame(function loop() { envB.sandbox.requestAnimationFrame(loop); });
  for (let i = 0; i < 50; i++) envB.tickRaf(36);
  assert.deepStrictEqual([cvB.width, cvB.height], [748, 420], 'unscaled boot canvas steps down to 748x420');
  assert.deepStrictEqual([glB.texDims.get(fboTexB).w, glB.texDims.get(fboTexB).h], [748, 420], 'unscaled boot FBO also tracks DRS to 748x420');
}

// [P1-2] Dynamic setMode: auto->crisp->auto FBO bind fidelity, auto->crisp restore, crisp->extreme scale, auto(DRS)->turbo reset!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
  const cv = new env.sandbox.HTMLCanvasElement();
  const gl = cv.getContext('webgl2', {});
  cv.width = 1920; cv.height = 1080;
  const fboA = { id: 'fboA' }, colA = { id: 'colA' };
  gl.bindTexture(GL.TEXTURE_2D, colA);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1920, 1080, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.bindFramebuffer(GL.FRAMEBUFFER, fboA);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, colA, 0);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  gl.viewport(0, 0, 1920, 1080);
  assert.deepStrictEqual(gl.lastVp, [0, 0, 960, 540]);
  assert.deepStrictEqual([gl.texDims.get(colA).w, gl.texDims.get(colA).h], [960, 540]);

  // Bind fboA -> setMode('crisp') -> bind null natively -> setMode('auto') -> bind fboA MUST NOT be dropped!
  gl.bindFramebuffer(GL.FRAMEBUFFER, fboA);
  assert.strictEqual(gl.boundDrawFbo, fboA);
  gov.setMode('crisp');
  assert.deepStrictEqual([cv.width, cv.height], [1920, 1080], 'auto->crisp restores canvas to 1920x1080');
  assert.deepStrictEqual([gl.texDims.get(colA).w, gl.texDims.get(colA).h], [1920, 1080], 'auto->crisp restores screenProp FBO to 1920x1080');
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  assert.strictEqual(gl.boundDrawFbo, null);
  gov.setMode('auto');
  gl.bindFramebuffer(GL.FRAMEBUFFER, fboA);
  assert.strictEqual(gl.boundDrawFbo, fboA, 'auto->crisp->auto MUST NOT silently drop bindFramebuffer(fboA)');

  // auto -> crisp default viewport restoration when default FBO is bound
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  gl.viewport(0, 0, 1920, 1080);
  assert.deepStrictEqual(gl.lastVp, [0, 0, 960, 540]);
  gov.setMode('crisp');
  assert.deepStrictEqual(gl.lastVp, [0, 0, 1920, 1080], 'auto->crisp restores default GPU viewport to 1920x1080');

  // crisp -> extreme scales canvas <= 640x360!
  const envC = createEdgeEnv('crisp', { ...HEAVY_AOT, staticDprCap: 2.0, capShaderLoops: false });
  const cvC = new envC.sandbox.HTMLCanvasElement(1920, 1080);
  const glC = cvC.getContext('webgl2', {});
  assert.deepStrictEqual([cvC.width, cvC.height], [1920, 1080]);
  envC.sandbox.__FABUSHI_WEBGL_GOVERNOR__.setMode('extreme');
  assert.ok(cvC.width <= 640 && cvC.height <= 360, 'crisp->extreme MUST scale 1920x1080 to <= 640x360, got ' + cvC.width + 'x' + cvC.height);
  assert.deepStrictEqual(glC.lastVp, [0, 0, cvC.width, cvC.height], 'crisp->extreme syncs default viewport');

  // auto (DRS 0.50) -> turbo cleanly resets drsScale=1.0 and rescales to turbo budget (800x450)!
  const envD = createEdgeEnv('auto', HEAVY_AOT);
  const govD = envD.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
  const cvD = new envD.sandbox.HTMLCanvasElement();
  cvD.getContext('webgl2', {});
  cvD.width = 1920; cvD.height = 1080;
  envD.sandbox.requestAnimationFrame(function loop() { envD.sandbox.requestAnimationFrame(loop); });
  for (let s = 0; s < 3; s++) {
    for (let i = 0; i < 140; i++) envD.tickRaf(36);
  }
  assert.strictEqual(govD.getStats().drsScale, 0.5, 'reached DRS 0.50');
  govD.setMode('turbo');
  assert.strictEqual(govD.getStats().drsScale, 1.0, 'setMode(turbo) resets drsScale to 1.0');
  assert.deepStrictEqual([cvD.width, cvD.height], [800, 450], 'auto(DRS 0.50)->turbo rescales cleanly to 800x450');
}

// [P1-3] Pre-getContext('webgl2') canvas scaling + valid defaultFbo on auto (score=60) & turbo (score=50)!
{
  const envAuto = createEdgeEnv('auto', { ...HEAVY_AOT, staticDprCap: 1.0, gpuLoadScore: 60 }, 1920, 1080);
  const cv1 = new envAuto.sandbox.HTMLCanvasElement(1920, 1080);
  const gl1 = cv1.getContext('webgl2', {});
  assert.ok(cv1.width * cv1.height <= 1152 * 648, 'pre-getContext 1920x1080 auto score=60 scales down, got ' + cv1.width + 'x' + cv1.height);
  assert.ok(gl1.__fabushiGlState && gl1.__fabushiGlState.defaultFbo && gl1.__fabushiGlState.defaultFbo.origW === 1920);

  const envTurbo = createEdgeEnv('turbo', { ...HEAVY_AOT, staticDprCap: 1.0, gpuLoadScore: 50 }, 1280, 720);
  const cv2 = new envTurbo.sandbox.HTMLCanvasElement(1280, 720);
  const gl2 = cv2.getContext('webgl2', {});
  assert.ok(cv2.width * cv2.height <= 960 * 540, 'pre-getContext 1280x720 turbo score=50 scales down, got ' + cv2.width + 'x' + cv2.height);
  assert.ok(gl2.__fabushiGlState && gl2.__fabushiGlState.defaultFbo && gl2.__fabushiGlState.defaultFbo.origW === 1280);
}

// [P1-4] deleteFramebuffer stale bind, in-place FBO texture/RB resize, & manual mip lvl > 0!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gl = new env.sandbox.HTMLCanvasElement().getContext('webgl2', {});

  // 4a. deleteFramebuffer clears boundDrawFbo/boundReadFbo so DRAW_FRAMEBUFFER bind emits 0 GL_INVALID_OPERATION!
  const fbo1 = { id: 'f1' }, fbo2 = { id: 'f2' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, fbo1);
  gl.deleteFramebuffer(fbo1);
  gl.bindFramebuffer(GL.DRAW_FRAMEBUFFER, fbo2);
  assert.strictEqual(gl.invalidOpCount, 0, 'deleteFramebuffer MUST NOT leave stale boundReadFbo causing GL_INVALID_OPERATION');

  // 4b. In-place texImage2D resize updates attached fm metadata immediately!
  const fboR = { id: 'fboR' }, texR = { id: 'texR' };
  gl.bindTexture(GL.TEXTURE_2D, texR);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 512, 512, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.bindFramebuffer(GL.FRAMEBUFFER, fboR);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, texR, 0);
  assert.deepStrictEqual([gl.texDims.get(texR).w, gl.texDims.get(texR).h], [384, 384]);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2048, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(texR).w, gl.texDims.get(texR).h], [1024, 1024]);
  gl.viewport(0, 0, 2048, 2048);
  assert.deepStrictEqual(gl.lastVp, [0, 0, 1024, 1024], 'in-place FBO texture resize updates fm dims (NOT stale 1536x1536!)');

  // 4c. Manual mipmap lvl > 0 scales proportionally to baseMeta.actualW >> lvl!
  const mipTex = { id: 'mipTex' };
  gl.bindTexture(GL.TEXTURE_2D, mipTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2048, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.texImage2D(GL.TEXTURE_2D, 1, GL.RGBA16F, 1024, 1024, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.texImage2D(GL.TEXTURE_2D, 2, GL.RGBA16F, 512, 512, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual(gl.texMipDims.get(mipTex).get(0), [1024, 1024]);
  assert.deepStrictEqual(gl.texMipDims.get(mipTex).get(1), [512, 512], 'manual mip lvl=1 scaled to 512x512');
  assert.deepStrictEqual(gl.texMipDims.get(mipTex).get(2), [256, 256], 'manual mip lvl=2 scaled to 256x256');
}

// [P1-5] deleteShader BEFORE getProgramParameter(prog, LINK_STATUS) self-heals via replacement shader!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gl = new env.sandbox.HTMLCanvasElement().getContext('webgl2', {});
  const vs = gl.createShader(GL.VERTEX_SHADER);
  const fs = gl.createShader(GL.FRAGMENT_SHADER);
  const prog = { id: 'p_heal' };
  const origFs = 'uniform float uFog; void main(){ float a=0.; for (int i = 0; i < 150; i++) { a += cloudH(float(i)); } gl_FragColor=vec4(a); }';
  gl.failText = 'i < 24';
  gl.shaderSource(vs, 'void main(){ gl_Position = vec4(0.0); }');
  gl.compileShader(vs);
  gl.shaderSource(fs, origFs);
  gl.compileShader(fs);
  gl.attachShader(prog, vs);
  gl.attachShader(prog, fs);
  gl.linkProgram(prog);
  assert.strictEqual(gl.progLinkedOk.get(prog), false, 'initial link fails on rewritten shader');
  gl.deleteShader(vs);
  gl.deleteShader(fs);
  const ok = gl.getProgramParameter(prog, GL.LINK_STATUS);
  assert.strictEqual(ok, true, 'LINK_STATUS MUST self-heal after deleteShader');
  assert.strictEqual(gl.progLinkedOk.get(prog), true, 'program genuinely re-linked with original source');
  assert.strictEqual(gl.invalidOpCount, 0, 'replacement shader avoids invalid ops on deleted shader');
}

// [P1-6] Verbatim real fleet GLSL regressions (`mogged`, `humanity-in-80-seconds`, `leviathan-engine-opus`, `landing-page-sonnet`, `one-cut`, `galaxy-space-shooter-swarm`)!
{
  const envAuto = createEdgeEnv('auto', HEAVY_AOT);
  const govAuto = envAuto.sandbox.__FABUSHI_WEBGL_GOVERNOR__;

  const moggedReal = `
    uniform int uN0; uniform float tMax;
    void main() {
      vec3 ro = vec3(0.), rd = vec3(0.,0.,1.), p = vec3(0.), grad = vec3(0.), n = vec3(0.,0.,1.), Lu = vec3(0.);
      float t = 0., occ = 0.0, occS = 1.0, thick = 0.0, e = 0.001, mat = 0., m = 0.; int mode = 0, k = 0; bool hit = false;
      for(int it=uN0; it<190; it++){
        if(mode > 3) break;
        vec3 q; vec3 tet = vec3(0.0); float oh = 0.0;
        if(mode == 0) q = ro + rd*t;
        else if(mode == 1){ tet = vec3(1,-1,-1); q = p + tet*e; }
        else if(mode == 2){ oh = 0.025*float((k+1)*(k+1))*0.55 + 0.012; q = p + n*oh; }
        else q = p - n*0.02*float(k+1) + Lu*0.035*float(k+1);
        float d = mapAll(q, m);
        if(mode == 0){ if(d < 0.00030*t){ hit=true; mode=1; continue; } t += d*0.80; if(t > tMax || it > 150) mode = 4; }
        else if(mode == 2){ occ += max(oh - d, 0.0)*occS; occS *= 0.72; k++; }
      }
      gl_FragColor = vec4(occ);
    }`;
  const moggedOpt = govAuto.optimizeFragmentGlsl(moggedReal);
  assert.ok(moggedOpt.includes('it < 48'), 'real mogged.fapp ALIEN_GEO_FRAG MUST cap to sdfRaymarchCap 48 (NOT 8!):\n' + moggedOpt);
  assert.ok(!moggedOpt.includes('it < 8'), 'real mogged.fapp MUST NOT be crushed to aoCap 8');

  const humanityReal = `
    uniform vec3 uEye;
    float occ = 0.0;
    float shadow(vec3 p, vec3 L, float dmax, float jit){
      float res = 1.0, t = 0.16 + 0.10*jit;
      for(int i=0;i<56;i++){
        if(t > dmax) break;
        float h = map(p+L*t).x;
        res = min(res, 5.5*h/t);
        t += clamp(h*0.62, 0.07, 0.72);
      }
      return res;
    }
    void main() {
      vec3 rd = vec3(0.,0.,1.); float t = 20.0, te = 20.0;
      for(int i=0;i<150;i++){ vec3 p = uEye + rd*t; vec2 m = map(p); if(m.x < 0.006) break; t += m.x*0.80; }
      for(int i=0;i<70;i++){ vec3 p = uEye+rd*te; float d = emberD(p); if(d < 0.015) break; te += d*0.7; }
      gl_FragColor = vec4(t + te + occ);
    }`;
  const humOpt = govAuto.optimizeFragmentGlsl(humanityReal);
  assert.strictEqual((humOpt.match(/i < 48/g) || []).length, 3, 'real humanity-in-80-seconds 150/70/56 MUST all map to 48:\n' + humOpt);
  assert.ok(!humOpt.includes('i < 8'), 'real humanity-in-80-seconds MUST NOT be crushed to 8');

  const leviathanReal = `
    uniform sampler2D tCoc; uniform vec2 uTexel; uniform float uRad;
    void main() {
      vec3 acc = vec3(0.); float tot = 1.0, r = uRad, ang = 0.0, tmax = 24.0;
      for (int i = 0; i < 900; i++) {
        if (r >= tmax) break;
        vec2 tc = vUv + vec2(cos(ang), sin(ang)) * uTexel * r;
        vec4 s = texture2D(tCoc, tc);
        acc += s.rgb; tot += 1.0; r += uRad / r; ang += 2.39996;
      }
      gl_FragColor = vec4(acc / tot, 1.0);
    }`;
  const levOpt = govAuto.optimizeFragmentGlsl(leviathanReal);
  assert.ok(levOpt.includes('i < 24'), 'real leviathan-engine-opus 900 DoF MUST map to raymarchCap 24 (NOT 8!):\n' + levOpt);

  const landingSonnetReal = `
    uniform sampler2D uShadow;
    const vec2 POISSON[16] = vec2[](vec2(0.0));
    float shadowSoft(vec3 p, mat2 R, mat2 R2, float pen) {
      float occ = 0.0;
      for(int i = 0; i < 16; i++){
        occ += step(texture(uShadow, p.xy + R * POISSON[i] * pen).r, p.z - 0.002);
        occ += step(texture(uShadow, p.xy + R2 * POISSON[i] * pen * 0.62).r, p.z - 0.002);
      }
      return occ / 32.0;
    }`;
  assert.strictEqual(govAuto.optimizeFragmentGlsl(landingSonnetReal), landingSonnetReal, 'real landing-page-sonnet POISSON[i] + occ / 32.0 MUST stay untouched');

  const featGridReal = `
    uniform sampler2D tFeat; uniform ivec2 fsz; uniform vec2 uTexel;
    void main() {
      float maxBlock = 0.0;
      for (int y = 0; y < 18; y++) for (int x = 0; x < 32; x++) if (x < fsz.x && y < fsz.y) maxBlock = max(maxBlock, texelFetch(tFeat, ivec2(x, y), 0).r);
      gl_FragColor = vec4(maxBlock);
    }`;
  assert.strictEqual(govAuto.optimizeFragmentGlsl(featGridReal), featGridReal, 'real galaxy-space-shooter-swarm texelFetch(tFeat) 2D grid MUST stay untouched');

  const envTurbo = createEdgeEnv('turbo', { ...HEAVY_AOT, staticDprCap: 0.75 });
  const oneCutReal = `
    uniform sampler2D tColor; uniform vec2 tex;
    void main() {
      vec3 acc = vec3(0.);
      for (int j = -16; j <= 16; j++) {
        for (int i = -16; i <= 16; i++) {
          vec2 v = vec2(float(i), float(j)) * 0.05;
          float gw = exp(-3.125 * dot(v, v));
          acc += texture(tColor, vUv + vec2(float(i), float(j)) * tex).rgb * gw;
        }
      }
      gl_FragColor = vec4(acc, 1.0);
    }`;
  const oneCutOpt = envTurbo.sandbox.__FABUSHI_WEBGL_GOVERNOR__.optimizeFragmentGlsl(oneCutReal);
  assert.ok(oneCutOpt.includes('for (int j = -15; j <= 15; j += 3)'), 'turbo convStride=3 MUST start symmetrically at -15..<=15 hitting center 0:\n' + oneCutOpt);
  assert.ok(oneCutOpt.includes('for (int i = -15; i <= 15; i += 3)'), 'inner loop MUST also start symmetrically at -15..<=15 hitting center 0');
}

// [Iter4 P0-2-REMAINDER] lanternfall.fapp / Three.js r180 lazy texStorage2D+texSubImage2D while WebGLRenderTarget FBO is bound!
{
  const env = createEdgeEnv('auto', HEAVY_AOT, 540, 675);
  const cv = new env.sandbox.HTMLCanvasElement(1080, 1350);
  const gl = cv.getContext('webgl2', {});
  assert.deepStrictEqual([cv.width, cv.height], [644, 804], '1080x1350 portrait canvas scales to 644x804');

  // Step 1: Three.js setupRenderTarget(sensorFbo): mutable 64x80 color + 64x80 depth RB -> unbind
  const sensorFbo = { id: 'sensorFbo' }, sensorCol = { id: 'sensorCol' }, sensorDep = { id: 'sensorDep' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, sensorFbo);
  gl.bindTexture(GL.TEXTURE_2D, sensorCol);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 64, 80, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, sensorCol, 0);
  gl.bindRenderbuffer(GL.RENDERBUFFER, sensorDep);
  gl.renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 64, 80);
  gl.framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, sensorDep);
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);

  // Step 2: renderer.setRenderTarget(sensor) -> clear -> lazy material uploads inside renderer.render()
  gl.bindFramebuffer(GL.FRAMEBUFFER, sensorFbo);
  gl.clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT);

  const contactsData = { id: 'contacts_2048x4096' };
  gl.bindTexture(GL.TEXTURE_2D, contactsData);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RG8, 2048, 4096);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 2048, 4096, GL.RG, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(contactsData).w, gl.texDims.get(contactsData).h], [2048, 4096], 'lanternfall 2048x4096 DataTexture kept unscaled while sensorFbo bound');

  const canvasTex = { id: 'canvas_2048x2048' };
  gl.bindTexture(GL.TEXTURE_2D, canvasTex);
  gl.texStorage2D(GL.TEXTURE_2D, 11, GL.RGBA8, 2048, 2048);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 2048, 2048, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(canvasTex).w, gl.texDims.get(canvasTex).h], [2048, 2048], '2048x2048 CanvasTexture kept unscaled while sensorFbo bound');

  const skyCube = { id: 'skyCube_1024' };
  gl.bindTexture(GL.TEXTURE_CUBE_MAP, skyCube);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 1, GL.RGBA8, 1024, 1024);
  gl.texSubImage2D(GL.TEXTURE_CUBE_MAP_POSITIVE_X, 0, 0, 0, 1024, 1024, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(skyCube).w, gl.texDims.get(skyCube).h], [1024, 1024], '1024x1024 CubeTexture kept unscaled while sensorFbo bound');

  const screenCanvasTex = { id: 'screenCanvas_1080x1350' };
  gl.bindTexture(GL.TEXTURE_2D, screenCanvasTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 1080, 1350);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 1080, 1350, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(screenCanvasTex).w, gl.texDims.get(screenCanvasTex).h], [1080, 1350], '1080x1350 screen-sized CanvasTexture kept unscaled while sensorFbo bound');

  // Same check when rendering into a screen-sized EffectComposer FBO whose origW/origH matches the CanvasTexture!
  const composerFbo = { id: 'composerFbo' }, composerCol = { id: 'composerCol' }, screenCanvas2 = { id: 'screenCanvas2' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, composerFbo);
  gl.bindTexture(GL.TEXTURE_2D, composerCol);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1080, 1350, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, composerCol, 0);
  gl.clear(GL.COLOR_BUFFER_BIT);
  gl.bindTexture(GL.TEXTURE_2D, screenCanvas2);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 1080, 1350);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 1080, 1350, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(screenCanvas2).w, gl.texDims.get(screenCanvas2).h], [1080, 1350], 'screen-sized CanvasTexture kept unscaled even inside same-size EffectComposer FBO');
  assert.strictEqual(gl.invalidValueCount, 0, '0 GL_INVALID_VALUE across all Three.js lazy uploads');
}

// [Iter4 P0-2-REMAINDER] Raw WebGL2 512x512 2-attachment immutable MRT FBO parity (`att0 === att1 === 384x384`, FRAMEBUFFER_COMPLETE)!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const gl = new env.sandbox.HTMLCanvasElement().getContext('webgl2', {});
  const mrtFbo = { id: 'mrtFbo' }, att0 = { id: 'att0' }, att1 = { id: 'att1' }, lazy512 = { id: 'lazy512' };

  gl.bindFramebuffer(GL.FRAMEBUFFER, mrtFbo);
  gl.bindTexture(GL.TEXTURE_2D, att0);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 512, 512);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, att0, 0);
  gl.bindTexture(GL.TEXTURE_2D, att1);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA16F, 512, 512);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT1, GL.TEXTURE_2D, att1, 0);
  gl.drawBuffers([GL.COLOR_ATTACHMENT0, GL.COLOR_ATTACHMENT1]);
  assert.strictEqual(gl.checkFramebufferStatus(GL.FRAMEBUFFER), GL.FRAMEBUFFER_COMPLETE, 'raw WebGL2 512x512 MRT FBO MUST be FRAMEBUFFER_COMPLETE');
  assert.deepStrictEqual([gl.texDims.get(att0).w, gl.texDims.get(att0).h], [384, 384], 'MRT att0 scaled to 384x384');
  assert.deepStrictEqual([gl.texDims.get(att1).w, gl.texDims.get(att1).h], [384, 384], 'MRT att1 matches att0 at 384x384');

  // After drawBuffers/checkFramebufferStatus finalized building, a same-size 512x512 lazy upload stays unscaled!
  gl.bindTexture(GL.TEXTURE_2D, lazy512);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA8, 512, 512);
  gl.texSubImage2D(GL.TEXTURE_2D, 0, 0, 0, 512, 512, GL.RGBA, GL.UNSIGNED_BYTE, null);
  assert.deepStrictEqual([gl.texDims.get(lazy512).w, gl.texDims.get(lazy512).h], [512, 512], 'post-build 512x512 DataTexture kept unscaled');
  assert.strictEqual(gl.invalidValueCount, 0, '0 GL_INVALID_VALUE on post-build upload');
}

// [Iter4 P2-1] Re-entrant canvas.getContext('webgl2') on already-scaled 1920x1080 -> 960x540 canvas preserves origW/origH!
{
  const env = createEdgeEnv('auto', HEAVY_AOT);
  const cv = new env.sandbox.HTMLCanvasElement(1920, 1080);
  const gl1 = cv.getContext('webgl2', {});
  assert.deepStrictEqual([cv.width, cv.height], [960, 540]);
  const gl2 = cv.getContext('webgl2', {});
  assert.strictEqual(gl2, gl1, 're-entrant getContext returns same WebGL2 context');
  const df = gl1.__fabushiGlState.defaultFbo;
  assert.deepStrictEqual([df.origW, df.origH, df.actualW, df.actualH, df.scaled], [1920, 1080, 960, 540, true], 're-entrant getContext MUST preserve origW=1920, origH=1080');
  assert.deepStrictEqual([cv.__fabushiOrigW, cv.__fabushiOrigH], [1920, 1080]);
  env.sandbox.__FABUSHI_WEBGL_GOVERNOR__.setMode('crisp');
  assert.deepStrictEqual([cv.width, cv.height], [1920, 1080], 'setMode(crisp) restores full 1920x1080 after re-entrant getContext');
}

// [Iter4 P2-2] planRtSize Rule 3 before Rule 2: 2560x1440 screen-sized FBO tracks df.actualW/H + DRS while 4096x2048 hits Rule 2!
{
  const env = createEdgeEnv('auto', HEAVY_AOT, 1280, 720);
  const cv = new env.sandbox.HTMLCanvasElement(2560, 1440);
  const gl = cv.getContext('webgl2', {});
  assert.deepStrictEqual([cv.width, cv.height], [960, 540], '2560x1440 canvas scales to 960x540');

  const screenFboTex = { id: 'screen2560' }, envRtTex = { id: 'env4096' };
  gl.bindTexture(GL.TEXTURE_2D, screenFboTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2560, 1440, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(screenFboTex).w, gl.texDims.get(screenFboTex).h], [960, 540], '2560x1440 screen-sized FBO matches df.actualW/H (NOT Rule 2 1024x576!)');
  assert.strictEqual(gl.__fabushiGlState.texMeta.get(screenFboTex).screenProp, 1, '2560x1440 screen-sized FBO tags screenProp === 1');

  gl.bindTexture(GL.TEXTURE_2D, envRtTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 4096, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual([gl.texDims.get(envRtTex).w, gl.texDims.get(envRtTex).h], [1024, 512], '4096x2048 non-screen RT still clamps via Rule 2');
  assert.strictEqual(gl.__fabushiGlState.texMeta.get(envRtTex).screenProp, 0, '4096x2048 non-screen RT stays screenProp === 0');

  env.sandbox.requestAnimationFrame(function loop() { env.sandbox.requestAnimationFrame(loop); });
  for (let i = 0; i < 50; i++) env.tickRaf(36);
  assert.deepStrictEqual([cv.width, cv.height], [748, 420], '2560x1440 canvas DRS steps down to 748x420');
  assert.deepStrictEqual([gl.texDims.get(screenFboTex).w, gl.texDims.get(screenFboTex).h], [748, 420], '2560x1440 screen-sized FBO tracks DRS coherently to 748x420');
  assert.deepStrictEqual([gl.texDims.get(envRtTex).w, gl.texDims.get(envRtTex).h], [1024, 512], '4096x2048 non-screen RT unaffected by DRS');
}

console.log('ALL WEBGL2 GOVERNOR V4 ITER3+4 EDGE & FLEET REGRESSION TESTS PASSED!');
"#;
