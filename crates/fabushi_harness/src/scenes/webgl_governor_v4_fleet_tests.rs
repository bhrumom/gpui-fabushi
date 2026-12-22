#![cfg(test)]

//! Iteration 5 & 6 real-fleet WebGL2/GLSL regression suite (`SP-F01` & `SP-F02`):
//! - `[C1-P0-1]` `proto.texStorage2D` float-RT downgrade gated strictly on `buildingFbo` in both
//!   `GL_TEXTURE_2D` and `GL_TEXTURE_CUBE_MAP` so non-FBO CPU `FloatType` `DataTexture`s
//!   (`the-strike.fapp` 24-bit packed RGB + `uBvh` + `uLightGrid`, `impossible-house.fapp`
//!   `uNodes`/`uTris`/`uAttr`) retain exact `GL_RGBA32F`/`GL_R32F` storage while immutable float
//!   FBO RTs still downgrade to `16F`.
//! - `[C1-P1-1]` `planRtSize` Rule 2 requires `origW >= 256 && origH >= 256` and never upscales
//!   either axis, preserving `impossible-house.fapp` `2048x40` thin vertex-GI bake strips while
//!   clamping 2D oversized RTs (`4096x2048` -> `1536x768` in `auto`, `1024x512` in `turbo`).
//! - `[C1-P1-2]` `loopIsBvh` matches `bvhFetch`/`uBvh`/`stack[` so `the-strike.fapp` `traceBVH`
//!   caps at `bvhCap` (`128`/`96`/`64`) instead of `raymarchCap` (`24`/`20`/`16`).
//! - `[I5-C1-P1-1]` `proto.readPixels` remaps & resamples scaled FBO readbacks (`music-box-city`
//!   `512->384`, `blockworld-hdr-opus` `1024->768`, `ouroboros` `1536->1152`, `HALF_FLOAT` nearest,
//!   `1x1` direct picking, 8-arg `dstOffset`, `PACK_ALIGNMENT`, PBO numeric offset passthrough).
//! - `[I5-C1-P1-2]` `planRtSize` Rule 2 requires power-of-two dimensions so NPOT tiled GPGPU
//!   `texelFetch` atlases (`the-page-that-woke-up` `4048x1760`) remain exact across all modes.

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
fn webgl_governor_v4_iter5_fleet_float_strip_and_bvh_regressions_pass_in_node_vm() {
    if !node_available() {
        return;
    }
    let head = build_runtime_preload_shim_script();
    let scripts = extract_script_bodies(head);
    assert_eq!(scripts.len(), 2);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("shim.js"), &scripts[0]).expect("write shim");
    std::fs::write(dir.path().join("gov.js"), &scripts[1]).expect("write gov");
    let harness = dir.path().join("run_v4_fleet.js");
    std::fs::write(&harness, NODE_V4_FLEET_HARNESS_JS).expect("write fleet harness");

    let out = Command::new("node")
        .arg(&harness)
        .current_dir(dir.path())
        .output()
        .expect("run node v4 fleet harness");
    assert!(
        out.status.success(),
        "Node WebGL2 v4 iter5 fleet harness failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    eprint!("{}", String::from_utf8_lossy(&out.stdout));
}

const NODE_V4_FLEET_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');

const GL = {
  TEXTURE_2D: 0x0DE1, TEXTURE_CUBE_MAP: 0x8513, TEXTURE_CUBE_MAP_POSITIVE_X: 0x8515,
  TEXTURE0: 0x84C0, FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
  COLOR_ATTACHMENT0: 0x8CE0, FRAMEBUFFER_COMPLETE: 0x8CD5, COLOR_BUFFER_BIT: 0x4000,
  RGBA8: 0x8058, RGBA32F: 0x8814, RGBA16F: 0x881A, R32F: 0x822E, R16F: 0x822D,
  RGBA: 0x1908, RGB: 0x1907, RGBA_INTEGER: 0x8D99,
  UNSIGNED_BYTE: 0x1401, FLOAT: 0x1406, HALF_FLOAT: 0x140B, PACK_ALIGNMENT: 0x0D05,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31,
  COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82
};

function createFleetEnv(dprMode, aot) {
  class MockGL {
    constructor(canvas, opts) {
      this.canvas = canvas;
      this.ctxAttrs = opts;
      this.boundTex2D = null;
      this.boundTexCube = null;
      this.boundDrawFbo = null;
      this.boundReadFbo = null;
      this.packAlignment = 4;
      this.storageLog = [];
      this.imageLog = [];
      this.vpLog = [];
      this.readLog = [];
      this.texDims = new Map();
      this.fboTex = new Map();
      this.fboPattern = new Map();
      this.shaderSources = new Map();
    }
    activeTexture() {}
    bindTexture(t, tex) {
      if (t === GL.TEXTURE_2D) this.boundTex2D = tex;
      else if (t === GL.TEXTURE_CUBE_MAP) this.boundTexCube = tex;
    }
    deleteTexture() {}
    bindFramebuffer(t, fbo) {
      if (t === GL.FRAMEBUFFER) { this.boundDrawFbo = fbo; this.boundReadFbo = fbo; }
      else if (t === GL.DRAW_FRAMEBUFFER) this.boundDrawFbo = fbo;
      else if (t === GL.READ_FRAMEBUFFER) this.boundReadFbo = fbo;
    }
    deleteFramebuffer() {}
    pixelStorei(pname, val) {
      if (pname === GL.PACK_ALIGNMENT) this.packAlignment = val | 0;
    }
    getParameter(pname) {
      if (pname === GL.PACK_ALIGNMENT) return this.packAlignment;
      return 0;
    }
    texStorage2D(target, levels, internalFmt, w, h) {
      const obj = target === GL.TEXTURE_CUBE_MAP ? this.boundTexCube : this.boundTex2D;
      this.storageLog.push({ target, levels, internalFmt, w, h, obj });
      if (obj) this.texDims.set(obj, { w, h });
    }
    texSubImage2D() {}
    texImage2D() {
      const obj = this.boundTex2D;
      this.imageLog.push({
        target: arguments[0], level: arguments[1], internalFmt: arguments[2],
        w: arguments[3], h: arguments[4], fmt: arguments[6], type: arguments[7],
        pixels: arguments[8], obj
      });
      if (obj && arguments[0] === GL.TEXTURE_2D && (arguments[1] | 0) === 0) {
        this.texDims.set(obj, { w: arguments[3] | 0, h: arguments[4] | 0 });
      }
    }
    framebufferTexture2D(target, att, _tt, tex) {
      const fbo = target === GL.READ_FRAMEBUFFER ? this.boundReadFbo : this.boundDrawFbo;
      if (fbo && att === GL.COLOR_ATTACHMENT0) this.fboTex.set(fbo, tex);
    }
    checkFramebufferStatus() { return GL.FRAMEBUFFER_COMPLETE; }
    readPixels(x, y, w, h, fmt, type, dst, dstOffset) {
      const off = arguments.length >= 8 ? (dstOffset | 0) : 0;
      this.readLog.push({ x, y, w, h, fmt, type, isPbo: typeof dst === 'number', dstOffset: off });
      if (typeof dst === 'number' || !ArrayBuffer.isView(dst)) return;
      const tex = this.boundReadFbo ? this.fboTex.get(this.boundReadFbo) : null;
      const d = tex ? this.texDims.get(tex) : { w: this.canvas.width, h: this.canvas.height };
      const aw = d ? d.w : 0, ah = d ? d.h : 0;
      const ch = (fmt === GL.RGBA || fmt === GL.RGBA_INTEGER) ? 4 : (fmt === GL.RGB ? 3 : 1);
      const bpe = dst.BYTES_PER_ELEMENT || 1;
      const a = this.packAlignment > bpe ? this.packAlignment : bpe;
      const stride = ((w * ch * bpe + a - 1) & ~(a - 1)) / bpe;
      const pat = this.boundReadFbo ? this.fboPattern.get(this.boundReadFbo) : null;
      for (let dy = 0; dy < h; dy++) {
        const py = y + dy;
        const row = off + dy * stride;
        for (let dx = 0; dx < w; dx++) {
          const px = x + dx;
          const idx = row + dx * ch;
          if (px < 0 || py < 0 || px >= aw || py >= ah) {
            for (let c = 0; c < ch; c++) dst[idx + c] = 0;
          } else if (pat) {
            for (let c = 0; c < ch; c++) dst[idx + c] = pat(px, py, aw, ah, c);
          } else if (type === GL.FLOAT) {
            dst[idx] = (px + 0.5) / aw;
            if (ch > 1) dst[idx + 1] = (py + 0.5) / ah;
            if (ch > 2) dst[idx + 2] = 0.5;
            if (ch > 3) dst[idx + 3] = 1.0;
          } else if (type === GL.UNSIGNED_BYTE) {
            dst[idx] = Math.round(((px + 0.5) / aw) * 255);
            if (ch > 1) dst[idx + 1] = Math.round(((py + 0.5) / ah) * 255);
            if (ch > 2) dst[idx + 2] = 128;
            if (ch > 3) dst[idx + 3] = 255;
          } else {
            for (let c = 0; c < ch; c++) dst[idx + c] = ((px + py + c) & 1) ? 0x3C00 : 0xBC00;
          }
        }
      }
    }
    clear() {}
    drawArrays() {}
    viewport(x, y, w, h) { this.vpLog.push([x, y, w, h]); }
    scissor() {}
    createShader(type) { return { type }; }
    shaderSource(sh, src) { this.shaderSources.set(sh, src); }
    compileShader() {}
    getShaderParameter(_sh, pname) { return pname === GL.COMPILE_STATUS ? true : false; }
    getExtension() { return null; }
  }

  class MockCanvas {
    constructor(w, h) {
      this._w = w; this._h = h;
      this.tagName = 'CANVAS'; this.nodeName = 'CANVAS';
      this.style = {};
    }
    get width() { return this._w; }
    set width(v) { this._w = v | 0; }
    get height() { return this._h; }
    set height(v) { this._h = v | 0; }
    getContext(kind, opts) {
      if (kind === 'webgl2') {
        if (!this._gl) this._gl = new MockGL(this, opts || {});
        return this._gl;
      }
      return null;
    }
  }

  const sandbox = {
    console, Math, Number, String, Boolean, Array, Object, Map, Set, WeakMap, RegExp, Date,
    parseInt, parseFloat, isFinite, isNaN, Promise, setTimeout, clearTimeout, setInterval, clearInterval,
    performance: { now: () => 1000 },
    HTMLCanvasElement: MockCanvas,
    WebGL2RenderingContext: MockGL,
    WebGLRenderingContext: function MockGL1() {},
    document: { hidden: false, addEventListener() {}, createElement() { return new MockCanvas(300, 150); } },
    navigator: {},
    location: { search: '' },
    devicePixelRatio: 2,
    innerWidth: 1280,
    innerHeight: 720,
    requestAnimationFrame() { return 1; },
    cancelAnimationFrame() {},
    addEventListener() {},
    removeEventListener() {},
    __FABUSHI_SHIM_CFG__: {
      preload: false,
      dprMode: dprMode,
      aot: aot
    }
  };
  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;
  const ctx = vm.createContext(sandbox);
  vm.runInContext(SHIM_SRC, ctx);
  vm.runInContext(GOV_SRC, ctx);
  return { sandbox, MockCanvas };
}

// =========================================================================
// 1. [C1-P0-1] texStorage2D float downgrade gated strictly on buildingFbo
// =========================================================================
{
  const { sandbox, MockCanvas } = createFleetEnv('auto', {
    gpuLoadScore: 87, staticDprCap: 0.95, shadowMapCap: 1024,
    downgradeFloatRt: true, disableAa: true, msaaCap: 0,
    finishToFlush: true, capShaderLoops: true
  });
  const cv = new MockCanvas(1280, 720);
  const gl = cv.getContext('webgl2');

  // 1a. Non-FBO CPU FloatType DataTextures (the-strike uBvh/triData 2048x32 RGBA32F, uLightGrid 48x936 R32F)
  const bvhTex = { name: 'uBvh' };
  gl.bindTexture(GL.TEXTURE_2D, bvhTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA32F, 2048, 32);

  const gridTex = { name: 'uLightGrid' };
  gl.bindTexture(GL.TEXTURE_2D, gridTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.R32F, 48, 936);

  // 1b. Non-FBO CubeTexture RGBA32F
  const envCube = { name: 'envCube' };
  gl.bindTexture(GL.TEXTURE_CUBE_MAP, envCube);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 1, GL.RGBA32F, 512, 512);

  // 1c. Lazy DataTexture upload while a previously-rendered mutable FBO is bound (Three.js r180 pattern)
  const primeFbo = { name: 'primeFbo' };
  const primeTex = { name: 'primeColor' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, primeFbo);
  gl.bindTexture(GL.TEXTURE_2D, primeTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 1024, 512, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, primeTex, 0);
  gl.checkFramebufferStatus(GL.FRAMEBUFFER);
  // Now lazy CPU Float32 DataTexture upload while primeFbo is still bound!
  const lazyAttrTex = { name: 'uAttr' };
  gl.bindTexture(GL.TEXTURE_2D, lazyAttrTex);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA32F, 2048, 16);

  // 1d. Genuine immutable float FBO RT construction (buildingFbo === true) MUST still downgrade to 16F!
  const immFbo = { name: 'immFbo' };
  const immColor = { name: 'immColor' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, immFbo);
  gl.bindTexture(GL.TEXTURE_2D, immColor);
  gl.texStorage2D(GL.TEXTURE_2D, 1, GL.RGBA32F, 512, 512);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, immColor, 0);

  const immCubeFbo = { name: 'immCubeFbo' };
  const immCube = { name: 'immCube' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, immCubeFbo);
  gl.bindTexture(GL.TEXTURE_CUBE_MAP, immCube);
  gl.texStorage2D(GL.TEXTURE_CUBE_MAP, 1, GL.RGBA32F, 512, 512);

  const byName = Object.fromEntries(gl.storageLog.map(e => [e.obj.name, e]));
  assert.strictEqual(byName.uBvh.internalFmt, GL.RGBA32F, 'non-FBO RGBA32F DataTexture MUST stay RGBA32F');
  assert.strictEqual(byName.uBvh.w, 2048);
  assert.strictEqual(byName.uBvh.h, 32);
  assert.strictEqual(byName.uLightGrid.internalFmt, GL.R32F, 'non-FBO R32F DataTexture MUST stay R32F');
  assert.strictEqual(byName.uLightGrid.w, 48);
  assert.strictEqual(byName.uLightGrid.h, 936);
  assert.strictEqual(byName.envCube.internalFmt, GL.RGBA32F, 'non-FBO RGBA32F CubeTexture MUST stay RGBA32F');
  assert.strictEqual(byName.envCube.w, 512);
  assert.strictEqual(byName.uAttr.internalFmt, GL.RGBA32F, 'lazy RGBA32F DataTexture under mutable FBO MUST stay RGBA32F');
  assert.strictEqual(byName.uAttr.w, 2048);
  assert.strictEqual(byName.uAttr.h, 16);

  assert.strictEqual(byName.immColor.internalFmt, GL.RGBA16F, 'buildingFbo=true RGBA32F 2D RT MUST downgrade to RGBA16F');
  assert.strictEqual(byName.immColor.w, 384, 'buildingFbo=true 512x512 aux RT scales 0.75x in heavy auto');
  assert.strictEqual(byName.immCube.internalFmt, GL.RGBA16F, 'buildingFbo=true RGBA32F Cube RT MUST downgrade to RGBA16F');
  assert.strictEqual(byName.immCube.w, 256, 'buildingFbo=true 512x512 Cube RT clamps to maxCubeRt=256');
  assert.strictEqual(sandbox.__FABUSHI_WEBGL_GOVERNOR__.getStats().floatRtsDowngraded, 2, 'only the 2 FBO float RTs counted');
  console.log('PASS [C1-P0-1] texStorage2D float downgrade gated on buildingFbo');
}

// =========================================================================
// 2. [C1-P1-1] planRtSize Rule 2 thin-strip guard & no-upscale
// =========================================================================
for (const [mode, expectedEnvW, expectedEnvH] of [['auto', 1536, 768], ['turbo', 1024, 512], ['extreme', 512, 256]]) {
  const { MockCanvas } = createFleetEnv(mode, {
    gpuLoadScore: 79, staticDprCap: 1.0, shadowMapCap: 1024,
    downgradeFloatRt: true, disableAa: true, msaaCap: 0,
    finishToFlush: true, capShaderLoops: true
  });
  const cv = new MockCanvas(1280, 720);
  const gl = cv.getContext('webgl2');

  // 2a. impossible-house.fapp 2048x40 thin vertex GI bake strip MUST stay exact 2048x40!
  const bakeStrip = { name: 'bakeStrip' };
  gl.bindTexture(GL.TEXTURE_2D, bakeStrip);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 2048, 40, 0, GL.RGBA, GL.FLOAT, null);

  // 2b. Vertical thin strip 40x2048 MUST stay exact 40x2048!
  const vStrip = { name: 'vStrip' };
  gl.bindTexture(GL.TEXTURE_2D, vStrip);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 40, 2048, 0, GL.RGBA, GL.FLOAT, null);

  // 2c. Standard 2D 4096x2048 env/G-buffer RT MUST still clamp via Rule 2!
  const envRt = { name: 'envRt' };
  gl.bindTexture(GL.TEXTURE_2D, envRt);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 4096, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);

  // 2d. Wide 2048x256 RT MUST never upscale height past 256!
  const wideRt = { name: 'wideRt' };
  gl.bindTexture(GL.TEXTURE_2D, wideRt);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2048, 256, 0, GL.RGBA, GL.HALF_FLOAT, null);

  const byName = Object.fromEntries(gl.imageLog.map(e => [e.obj.name, e]));
  assert.strictEqual(byName.bakeStrip.w, 2048, mode + ': 2048x40 strip width preserved');
  assert.strictEqual(byName.bakeStrip.h, 40, mode + ': 2048x40 strip height NOT upscaled');
  assert.strictEqual(byName.vStrip.w, 40, mode + ': 40x2048 strip width preserved');
  assert.strictEqual(byName.vStrip.h, 2048, mode + ': 40x2048 strip height preserved');
  assert.strictEqual(byName.envRt.w, expectedEnvW, mode + ': 4096x2048 env RT width clamped');
  assert.strictEqual(byName.envRt.h, expectedEnvH, mode + ': 4096x2048 env RT height clamped');
  assert.ok(byName.wideRt.h <= 256, mode + ': 2048x256 height never upscaled');
}
console.log('PASS [C1-P1-1] planRtSize Rule 2 preserves thin strips & clamps 2D oversized RTs');

// =========================================================================
// 3. [C1-P1-2] loopIsBvh matches bvhFetch/uBvh/stack[ (the-strike.fapp traceBVH)
// =========================================================================
const STRIKE_TRACE_BVH_FS = `#version 300 es
precision highp float;
uniform sampler2D uBvh;
out vec4 fragColor;
vec4 bvhFetch(int idx) { return texelFetch(uBvh, ivec2(idx & 2047, idx >> 11), 0); }
float traceBVH(vec3 ro, vec3 rd, float tmax, bool anyOnly, out int hitTri) {
  hitTri = -1;
  vec3 inv = 1.0 / (rd + vec3(1e-9));
  int stack[32];
  int sp = 0;
  int node = 0;
  float best = tmax;
  vec4 n0 = bvhFetch(0), n1 = bvhFetch(1);
  for (int iter = 0; iter < 220; iter++) {
    n0 = bvhFetch(node * 2);
    n1 = bvhFetch(node * 2 + 1);
    int count = int(n1.w);
    int first = int(n0.w);
    if (count > 0) {
      if (sp == 0) break;
      node = stack[--sp];
    } else {
      node = first;
      if (sp < 31) stack[sp++] = first + 1;
    }
  }
  return best;
}
void main() { int tri; float t = traceBVH(vec3(0.0), vec3(0.0,0.0,-1.0), 100.0, false, tri); fragColor = vec4(t); }
`;

for (const [mode, expectedCap] of [['auto', 128], ['turbo', 96], ['extreme', 64]]) {
  const { MockCanvas } = createFleetEnv(mode, {
    gpuLoadScore: 87, staticDprCap: 0.95, shadowMapCap: 1024,
    downgradeFloatRt: true, disableAa: true, msaaCap: 0,
    finishToFlush: true, capShaderLoops: true
  });
  const cv = new MockCanvas(1280, 720);
  const gl = cv.getContext('webgl2');
  const fs = gl.createShader(GL.FRAGMENT_SHADER);
  gl.shaderSource(fs, STRIKE_TRACE_BVH_FS);
  const out = gl.shaderSources.get(fs);
  const needle = 'for (int iter = 0; iter < ' + expectedCap + '; iter++)';
  assert.ok(out.includes(needle), mode + ': expected `' + needle + '`, got:\n' + out);
  assert.ok(!out.includes('iter < 24') && !out.includes('iter < 20') && !out.includes('iter < 16'),
    mode + ': traceBVH MUST NOT be crushed to raymarchCap');
}
console.log('PASS [C1-P1-2] loopIsBvh caps the-strike.fapp traceBVH at 128/96/64');

// =========================================================================
// 4. [I5-C1-P1-1] proto.readPixels remap & resample on Rule-4-scaled FBOs
// =========================================================================
for (const [mode, cases] of [
  ['auto', [
    { name: 'music-box-city', score: 95, orig: 512, actual: 384, type: GL.UNSIGNED_BYTE, isFloat: false },
    { name: 'blockworld-hdr-opus', score: 100, orig: 1024, actual: 768, type: GL.UNSIGNED_BYTE, isFloat: false },
    { name: 'ouroboros', score: 100, orig: 1536, actual: 1152, type: GL.FLOAT, isFloat: true }
  ]],
  ['extreme', [
    { name: 'music-box-city', score: 95, orig: 512, actual: 256, type: GL.UNSIGNED_BYTE, isFloat: false },
    { name: 'blockworld-hdr-opus', score: 102, orig: 1024, actual: 512, type: GL.UNSIGNED_BYTE, isFloat: false },
    { name: 'ouroboros', score: 100, orig: 1536, actual: 768, type: GL.FLOAT, isFloat: true }
  ]]
]) {
  for (const tc of cases) {
    const { MockCanvas } = createFleetEnv(mode, {
      gpuLoadScore: Math.min(100, tc.score), staticDprCap: 0.88, shadowMapCap: 1024,
      downgradeFloatRt: true, disableAa: true, msaaCap: 0,
      finishToFlush: true, capShaderLoops: true
    });
    const cv = new MockCanvas(1280, 720);
    const gl = cv.getContext('webgl2');
    const fbo = { name: tc.name + '_fbo' };
    const tex = { name: tc.name + '_tex' };
    gl.bindFramebuffer(GL.FRAMEBUFFER, fbo);
    gl.bindTexture(GL.TEXTURE_2D, tex);
    gl.texImage2D(GL.TEXTURE_2D, 0, tc.isFloat ? GL.RGBA32F : GL.RGBA8, tc.orig, tc.orig, 0, GL.RGBA, tc.type, null);
    gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tex, 0);
    assert.deepStrictEqual(gl.texDims.get(tex), { w: tc.actual, h: tc.actual },
      mode + '/' + tc.name + ': Rule 4 scaled backing FBO');

    const buf = tc.isFloat ? new Float32Array(tc.orig * tc.orig * 4) : new Uint8Array(tc.orig * tc.orig * 4);
    gl.readPixels(0, 0, tc.orig, tc.orig, GL.RGBA, tc.type, buf);
    const lastRead = gl.readLog[gl.readLog.length - 1];
    assert.deepStrictEqual([lastRead.x, lastRead.y, lastRead.w, lastRead.h], [0, 0, tc.actual, tc.actual],
      mode + '/' + tc.name + ': native readPixels remapped to actual FBO dims');

    // Verify 0 zeroed-out boundary pixels across the entire buffer!
    let zeroAlpha = 0;
    for (let i = 3; i < buf.length; i += 4) {
      if (buf[i] === 0) zeroAlpha++;
    }
    assert.strictEqual(zeroAlpha, 0, mode + '/' + tc.name + ': ZERO OOB-zeroed pixels');

    // Verify corners (0,0), (orig-1, orig-1) and exact center (orig/2, orig/2) gradient fidelity
    const pxAt = (x, y) => {
      const idx = (y * tc.orig + x) * 4;
      return [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]];
    };
    const c0 = pxAt(0, 0), cMid = pxAt(tc.orig >> 1, tc.orig >> 1), cMax = pxAt(tc.orig - 1, tc.orig - 1);
    if (tc.isFloat) {
      assert.ok(Math.abs(c0[0] - 0.5 / tc.actual) < 1e-4 && Math.abs(c0[3] - 1.0) < 1e-5, mode + '/' + tc.name + ': (0,0) float corner');
      const expMid = ((tc.orig >> 1) + 0.5) / tc.orig;
      assert.ok(Math.abs(cMid[0] - expMid) < 1e-4 && Math.abs(cMid[1] - expMid) < 1e-4 && Math.abs(cMid[3] - 1.0) < 1e-5,
        mode + '/' + tc.name + ': center bilinear float exact (' + cMid[0] + ' vs ' + expMid + ')');
      assert.ok(cMax[0] > 0.99 && cMax[1] > 0.99 && Math.abs(cMax[3] - 1.0) < 1e-5, mode + '/' + tc.name + ': (orig-1,orig-1) float corner');
    } else {
      assert.ok(c0[0] <= 2 && c0[1] <= 2 && c0[3] === 255, mode + '/' + tc.name + ': (0,0) u8 corner');
      assert.ok(Math.abs(cMid[0] - 128) <= 2 && Math.abs(cMid[1] - 128) <= 2 && cMid[2] === 128 && cMid[3] === 255,
        mode + '/' + tc.name + ': center bilinear u8 fidelity');
      assert.ok(cMax[0] >= 253 && cMax[1] >= 253 && cMax[2] === 128 && cMax[3] === 255,
        mode + '/' + tc.name + ': (orig-1,orig-1) u8 corner NOT black');
    }
  }
}

// 4d-4h. HALF_FLOAT bit-pattern preservation, 1x1 direct picking, 8-arg dstOffset, PBO passthrough, RGB PACK_ALIGNMENT
{
  const { MockCanvas } = createFleetEnv('auto', {
    gpuLoadScore: 95, staticDprCap: 0.88, shadowMapCap: 1024,
    downgradeFloatRt: true, disableAa: true, msaaCap: 0,
    finishToFlush: true, capShaderLoops: true
  });
  const cv = new MockCanvas(1280, 720);
  const gl = cv.getContext('webgl2');
  const fbo = { name: 'hf_fbo' };
  const tex = { name: 'hf_tex' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, fbo);
  gl.bindTexture(GL.TEXTURE_2D, tex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 512, 512, 0, GL.RGBA, GL.HALF_FLOAT, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, tex, 0);

  // 4d. HALF_FLOAT (0x140B, Uint16Array): exact nearest-neighbor bit patterns (0x3C00 / 0xBC00, NEVER 0x7C00 Inf!)
  const hfBuf = new Uint16Array(512 * 512 * 4);
  gl.readPixels(0, 0, 512, 512, GL.RGBA, GL.HALF_FLOAT, hfBuf);
  for (let i = 0; i < hfBuf.length; i++) {
    assert.ok(hfBuf[i] === 0x3C00 || hfBuf[i] === 0xBC00,
      'HALF_FLOAT bit pattern MUST remain exact (got 0x' + hfBuf[i].toString(16) + ' at ' + i + ')');
  }

  // 4e. 1x1 pixel picking: direct remapped read (no tmp allocation) + edge clamp
  const pick = new Uint8Array(4);
  gl.readPixels(256, 128, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE, pick);
  const pickCall = gl.readLog[gl.readLog.length - 1];
  assert.deepStrictEqual([pickCall.x, pickCall.y, pickCall.w, pickCall.h], [192, 96, 1, 1],
    '1x1 pick forwards exact remapped (192, 96, 1, 1) directly');
  assert.strictEqual(pick[3], 255, '1x1 pick returns live pixel');

  const edgePick = new Uint8Array(4);
  gl.readPixels(511, 511, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE, edgePick);
  const edgeCall = gl.readLog[gl.readLog.length - 1];
  assert.deepStrictEqual([edgeCall.x, edgeCall.y, edgeCall.w, edgeCall.h], [383, 383, 1, 1],
    '1x1 corner pick clamped strictly inside actualW/H');
  assert.strictEqual(edgePick[3], 255);

  // 4f. WebGL2 8-arg dstOffset (resampled full read + 1x1 direct read)
  const offBuf = new Uint8Array(64 + 512 * 512 * 4);
  offBuf.fill(0xA5, 0, 64);
  gl.readPixels(0, 0, 512, 512, GL.RGBA, GL.UNSIGNED_BYTE, offBuf, 64);
  for (let i = 0; i < 64; i++) assert.strictEqual(offBuf[i], 0xA5, 'dstOffset prefix untouched');
  const lastOffPx = 64 + (511 * 512 + 511) * 4;
  assert.ok(offBuf[lastOffPx] >= 253 && offBuf[lastOffPx + 3] === 255, 'dstOffset resampled far corner populated');

  const pickOffBuf = new Uint8Array(12);
  pickOffBuf.fill(0x5A);
  gl.readPixels(256, 128, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE, pickOffBuf, 8);
  assert.strictEqual(pickOffBuf[7], 0x5A, '1x1 dstOffset prefix untouched');
  assert.strictEqual(pickOffBuf[11], 255, '1x1 dstOffset pixel written at offset 8');

  // 4g. PBO numeric offset overload passthrough without throwing
  gl.readPixels(0, 0, 512, 512, GL.RGBA, GL.UNSIGNED_BYTE, 0);
  const pboCall = gl.readLog[gl.readLog.length - 1];
  assert.strictEqual(pboCall.isPbo, true, 'PBO numeric offset forwarded cleanly to native readPixels');

  // 4h. RGB Uint8Array with non-4-aligned width & default PACK_ALIGNMENT=4
  const rgbFbo = { name: 'rgb_fbo' }, rgbTex = { name: 'rgb_tex' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, rgbFbo);
  gl.bindTexture(GL.TEXTURE_2D, rgbTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 402, 300, 0, GL.RGBA, GL.UNSIGNED_BYTE, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, rgbTex, 0);
  const dstStride = (402 * 3 + 3) & ~3; // 1208 bytes
  const rgbBuf = new Uint8Array(dstStride * 300);
  gl.readPixels(0, 0, 402, 300, GL.RGB, GL.UNSIGNED_BYTE, rgbBuf);
  const lastRgb = 299 * dstStride + 401 * 3;
  assert.ok(rgbBuf[lastRgb] >= 252 && rgbBuf[lastRgb + 1] >= 252 && rgbBuf[lastRgb + 2] === 128,
    'RGB PACK_ALIGNMENT=4 resampled far corner exact');
}
console.log('PASS [I5-C1-P1-1] proto.readPixels remap & resample verified (u8/f32/HALF_FLOAT/1x1/dstOffset/PBO/RGB-align)');

// =========================================================================
// 5. [I5-C1-P1-2] planRtSize Rule 2 power-of-two guard (the-page-that-woke-up)
// =========================================================================
for (const [mode, expectedMoggedW, expectedMoggedH] of [['auto', 1536, 768], ['turbo', 1024, 512], ['extreme', 512, 256]]) {
  const { MockCanvas } = createFleetEnv(mode, {
    gpuLoadScore: 78, staticDprCap: 1.0, shadowMapCap: 1024,
    downgradeFloatRt: true, disableAa: true, msaaCap: 0,
    finishToFlush: true, capShaderLoops: true
  });
  const cv = new MockCanvas(1280, 720);
  const gl = cv.getContext('webgl2');

  // 5a. the-page-that-woke-up NPOT 4048x1760 (23*176 x 10*176) particle-track atlas MUST stay exact across all modes!
  const trackFbo = { name: 'trackFbo' };
  const trackTex = { name: 'trackAtlas' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, trackFbo);
  gl.bindTexture(GL.TEXTURE_2D, trackTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 4048, 1760, 0, GL.RGBA, GL.FLOAT, null);
  gl.framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, trackTex, 0);
  gl.viewport(176, 0, 176, 176);

  assert.deepStrictEqual(gl.texDims.get(trackTex), { w: 4048, h: 1760 },
    mode + ': the-page-that-woke-up 4048x1760 NPOT atlas MUST NOT shrink');
  assert.deepStrictEqual(gl.vpLog[gl.vpLog.length - 1], [176, 0, 176, 176],
    mode + ': viewport(176,0,176,176) stays exact with zero uOffset desync');

  // 5b. mogged POT 4096x2048 MUST still clamp via Rule 2!
  const moggedTex = { name: 'moggedEnv' };
  gl.bindFramebuffer(GL.FRAMEBUFFER, null);
  gl.bindTexture(GL.TEXTURE_2D, moggedTex);
  gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 4096, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
  assert.deepStrictEqual(gl.texDims.get(moggedTex), { w: expectedMoggedW, h: expectedMoggedH },
    mode + ': mogged POT 4096x2048 still clamps cleanly');

  // 5c. 2560x1440 screen FBO on 2560x1440 canvas routes through Rule 3 (screenProp === 1)
  const cv2k = new MockCanvas(2560, 1440);
  const gl2k = cv2k.getContext('webgl2');
  const screenTex = { name: 'screen2k' };
  gl2k.bindTexture(GL.TEXTURE_2D, screenTex);
  gl2k.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 2560, 1440, 0, GL.RGBA, GL.HALF_FLOAT, null);
  const meta2k = gl2k.__fabushiGlState.texMeta.get(screenTex);
  assert.strictEqual(meta2k.screenProp, 1, mode + ': 2560x1440 screen FBO routes through Rule 3');
  assert.strictEqual(meta2k.actualW, gl2k.__fabushiGlState.defaultFbo.actualW, mode + ': 2560x1440 tracks df.actualW');
  assert.strictEqual(meta2k.actualH, gl2k.__fabushiGlState.defaultFbo.actualH, mode + ': 2560x1440 tracks df.actualH');
}
console.log('PASS [I5-C1-P1-2] planRtSize Rule 2 POT guard preserves 4048x1760 NPOT atlas & clamps POT 4096x2048');
"#;
