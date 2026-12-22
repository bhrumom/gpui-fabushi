//! Adaptive 120Hz WebGL2 Governor v4 (`window.__FABUSHI_WEBGL_GOVERNOR__`).
//!
//! Injected in `<head>` immediately after [`super::tour_bridge_shim_js`] and BEFORE any scene or
//! Three.js script executes. Governed by static AOT profile (`window.__FABUSHI_SHIM_CFG__.aot`)
//! + `dprMode: 'extreme' | 'turbo' | 'auto' | 'crisp'`:
//! 1. **Zero-Flicker Coherent Resolution & Pre-Draw Hysteresis DRS (`SP-F01`)**: closes the
//!    48/106 DPR bypass via coherent WebGL canvas backing-store + screen-proportional offscreen RT
//!    + `viewport`/`scissor`/`blitFramebuffer` + `uRes`/`uTexel` uniform scaling (never scaling 2D
//!    HUD canvases); applies hysteresis DRS transitions strictly **pre-draw** before `cb(ts)` runs.
//! 2. **Zero-Overhead `crisp` Passthrough (`SP-F01`)**: skips wrapping hot WebGL2 prototype methods
//!    when `mode === 'crisp'` and cleanly restores original prototypes on `setMode('crisp')`.
//! 3. **Sync-Stall Suppression & VRAM Governance (`SP-F01`)**: converts `gl.finish()` -> `gl.flush()`,
//!    caches `getProgramParameter`/`getShaderParameter` (bypassing non-rewritten Three.js
//!    `checkShaderErrors` stalls while preserving rewritten-shader self-heal), caps cubemap RTs,
//!    and downgrades `RGBA32F`/`RGB32F`/`R32F`/`RG32F` empty 2D RTs to 16-bit half-float.
//! 4. **Hardened GLSL v4, Oversized RT & Shadow/Cubemap Cadence (`SP-F02`)**: catches all 12+
//!    evading fragment loops, scales oversized RTs (`>= 2048`) & `auto`/`turbo`/`extreme` auxiliary
//!    FBOs, and elides skipped shadow/cubemap passes (`bindFramebuffer` + `clear` + `draw*`).

use std::sync::OnceLock;

use super::webgl_governor_drs_js::WEBGL_GOVERNOR_DRS_JS;
use super::webgl_governor_glsl_js::WEBGL_GOVERNOR_GLSL_JS;
use super::webgl_governor_patch_js::WEBGL_GOVERNOR_PATCH_JS;
use super::webgl_governor_shader_patch_js::WEBGL_GOVERNOR_SHADER_PATCH_JS;

/// Cache epoch tag invalidated whenever WebGL2 Governor injection semantics change.
pub const WEBGL_GOVERNOR_CACHE_EPOCH: &str = "webgl-gov-v4-adaptive-120hz";

/// Returns the assembled standalone `<script>` payload installing `window.__FABUSHI_WEBGL_GOVERNOR__`.
pub fn build_webgl_governor_script() -> &'static str {
    static SCRIPT: OnceLock<String> = OnceLock::new();
    SCRIPT
        .get_or_init(|| {
            let mut out = String::with_capacity(
                WEBGL_GOVERNOR_CORE_JS.len()
                    + WEBGL_GOVERNOR_GLSL_JS.len()
                    + WEBGL_GOVERNOR_SHADER_PATCH_JS.len()
                    + WEBGL_GOVERNOR_PATCH_JS.len()
                    + WEBGL_GOVERNOR_DRS_JS.len()
                    + 80,
            );
            out.push_str("<script>\n(function() {\n");
            out.push_str(WEBGL_GOVERNOR_CORE_JS);
            out.push('\n');
            out.push_str(WEBGL_GOVERNOR_GLSL_JS);
            out.push('\n');
            out.push_str(WEBGL_GOVERNOR_SHADER_PATCH_JS);
            out.push('\n');
            out.push_str(WEBGL_GOVERNOR_PATCH_JS);
            out.push('\n');
            out.push_str(WEBGL_GOVERNOR_DRS_JS);
            out.push_str("\n})();\n</script>");
            out
        })
        .as_str()
}

const WEBGL_GOVERNOR_CORE_JS: &str = r#"
  if (window.__FABUSHI_WEBGL_GOVERNOR__) return;
  const GOV_VERSION = 'webgl-gov-v4-adaptive-120hz';
  const SHIM = window.__FABUSHI_RUNTIME_SHIM__ || null;
  const CFG = window.__FABUSHI_SHIM_CFG__ || {};
  const AOT = (CFG && CFG.aot && typeof CFG.aot === 'object') ? CFG.aot : null;
  const nativePerfNow = (SHIM && typeof SHIM.nativePerfNow === 'function')
    ? SHIM.nativePerfNow
    : (typeof performance !== 'undefined' && typeof performance.now === 'function'
        ? performance.now.bind(performance)
        : Date.now);

  function normalizeMode(raw) {
    const m = String(raw || 'auto').trim().toLowerCase();
    if (m === 'extreme' || m === 'drs' || m === 'max_fps' || m === 'maxfps') return 'extreme';
    if (m === 'turbo' || m === '1x' || m === 'fast') return 'turbo';
    if (m === 'crisp' || m === 'native' || m === '2x') return 'crisp';
    return 'auto';
  }
  const initialMode = normalizeMode((SHIM && typeof SHIM.getDprMode === 'function') ? SHIM.getDprMode() : CFG.dprMode);
  const nativeDpr = (SHIM && typeof SHIM.getNativeDpr === 'function')
    ? Math.max(1, Number(SHIM.getNativeDpr()) || 1)
    : Math.max(1, Number(window.devicePixelRatio) || 1);
  const aotScore = (AOT && typeof AOT.gpuLoadScore === 'number') ? AOT.gpuLoadScore : 0;

  function computeBudgets(m, score) {
    if (m === 'crisp') {
      return {
        maxCanvasPixels: Infinity, maxRtDim: 4096, maxCubeRt: 2048,
        raymarchCap: 1024, sdfRaymarchCap: 1024, bvhCap: 1024, ssrCap: 1024, aoCap: 1024,
        convStride: 1, shadowCadence: 1, cubeCadence: 1
      };
    }
    if (m === 'extreme') {
      return {
        maxCanvasPixels: score >= 88 ? (640 * 360) : (800 * 450),
        maxRtDim: 512, maxCubeRt: 128,
        raymarchCap: 16, sdfRaymarchCap: 28, bvhCap: 64, ssrCap: 8, aoCap: 6,
        convStride: 3, shadowCadence: 4, cubeCadence: 8
      };
    }
    if (m === 'turbo') {
      return {
        maxCanvasPixels: score >= 88 ? (800 * 450) : (960 * 540),
        maxRtDim: 1024, maxCubeRt: 256,
        raymarchCap: 20, sdfRaymarchCap: 36, bvhCap: 96, ssrCap: 10, aoCap: 8,
        convStride: 3, shadowCadence: 3, cubeCadence: 6
      };
    }
    if (score >= 88) {
      return {
        maxCanvasPixels: 960 * 540, maxRtDim: 1024, maxCubeRt: 256,
        raymarchCap: 24, sdfRaymarchCap: 48, bvhCap: 128, ssrCap: 12, aoCap: 8,
        convStride: 2, shadowCadence: 2, cubeCadence: 4
      };
    }
    if (score >= 55) {
      return {
        maxCanvasPixels: 1152 * 648, maxRtDim: 1536, maxCubeRt: 256,
        raymarchCap: 24, sdfRaymarchCap: 48, bvhCap: 128, ssrCap: 12, aoCap: 8,
        convStride: 2, shadowCadence: 2, cubeCadence: 4
      };
    }
    if (AOT && score < 30) {
      return {
        maxCanvasPixels: 1920 * 1080, maxRtDim: 2048, maxCubeRt: 512,
        raymarchCap: 24, sdfRaymarchCap: 48, bvhCap: 128, ssrCap: 12, aoCap: 8,
        convStride: 2, shadowCadence: 1, cubeCadence: 2
      };
    }
    return {
      maxCanvasPixels: 1280 * 720, maxRtDim: 2048, maxCubeRt: 512,
      raymarchCap: 24, sdfRaymarchCap: 48, bvhCap: 128, ssrCap: 12, aoCap: 8,
      convStride: 2, shadowCadence: 1, cubeCadence: 2
    };
  }

  function getPolicy(m, useAotExact) {
    const b = computeBudgets(m, aotScore);
    if (useAotExact && AOT) {
      const isCrisp = m === 'crisp';
      return Object.assign({
        mode: m,
        active: !isCrisp,
        staticDprCap: (typeof AOT.staticDprCap === 'number' && AOT.staticDprCap > 0) ? AOT.staticDprCap : (isCrisp ? 2.0 : 1.25),
        maxShadow: (typeof AOT.shadowMapCap === 'number' && AOT.shadowMapCap >= 256) ? AOT.shadowMapCap : (isCrisp ? 4096 : 2048),
        downgradeFloatRt: !!AOT.downgradeFloatRt,
        disableAa: !!AOT.disableAa,
        maxMsaa: (typeof AOT.msaaCap === 'number' && AOT.msaaCap >= 0) ? AOT.msaaCap : (isCrisp ? 16 : 2),
        finishToFlush: AOT.finishToFlush !== false,
        shaderOpt: !!AOT.capShaderLoops,
        gpuLoadScore: aotScore
      }, b);
    }
    if (m === 'crisp') {
      return Object.assign({
        mode: 'crisp', active: false, staticDprCap: 2.0,
        maxShadow: 4096, downgradeFloatRt: false, disableAa: false, maxMsaa: 16,
        finishToFlush: true, shaderOpt: false, gpuLoadScore: aotScore
      }, b);
    }
    if (m === 'extreme') {
      return Object.assign({
        mode: 'extreme', active: true,
        staticDprCap: aotScore >= 88 ? 0.62 : (aotScore >= 55 ? 0.72 : 0.9),
        maxShadow: 512, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, gpuLoadScore: aotScore
      }, b);
    }
    if (m === 'turbo') {
      return Object.assign({
        mode: 'turbo', active: true,
        staticDprCap: aotScore >= 88 ? 0.75 : (aotScore >= 55 ? 0.85 : 1.0),
        maxShadow: 1024, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, gpuLoadScore: aotScore
      }, b);
    }
    if (aotScore >= 88) {
      return Object.assign({
        mode: 'auto', active: true, staticDprCap: 0.88,
        maxShadow: 1024, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, gpuLoadScore: aotScore
      }, b);
    }
    if (aotScore >= 55) {
      return Object.assign({
        mode: 'auto', active: true, staticDprCap: 1.0,
        maxShadow: 1024, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, gpuLoadScore: aotScore
      }, b);
    }
    if (AOT && aotScore < 30) {
      return Object.assign({
        mode: 'auto', active: true, staticDprCap: 1.5,
        maxShadow: 2048, downgradeFloatRt: false, disableAa: false, maxMsaa: 2,
        finishToFlush: true, shaderOpt: false, gpuLoadScore: aotScore
      }, b);
    }
    return Object.assign({
      mode: 'auto', active: true, staticDprCap: 1.25,
      maxShadow: 2048, downgradeFloatRt: true, disableAa: false, maxMsaa: 2,
      finishToFlush: true, shaderOpt: true, gpuLoadScore: aotScore
    }, b);
  }

  let mode = initialMode;
  let policy = getPolicy(mode, true);
  let emaFrameMs = null, lastFrameMs = null;
  let frameSeq = 0, frameSeqBumped = false, shadowFlushEpoch = 1, skipNextTimingSample = false;

  const DRS_STEPS = [1.0, 0.78, 0.62, 0.50];
  const DRS_LOW_FPS_MS = 28.5, DRS_DOWN_SUSTAIN_MS = 1500;
  const DRS_UP_FPS_MS = 13.0, DRS_UP_SUSTAIN_MS = 4000, DRS_COOLDOWN_MS = 3000;
  const PRE_READY_SEVERE_MS = 180.0, PRE_READY_HEAVY_MS = 100.0, PRE_READY_BOOT_GL_SEVERE_MS = 1200.0;
  let drsStepIdx = 0, pendingDrsStepIdx = 0, drsScale = 1.0;
  let lastDrsChangeMs = -1e9, lowSinceMs = 0, highSinceMs = 0;
  let lastDrawStartMs = 0, maxPreReadyFrameMs = 0;
  let firstPreReadyGlDrawMs = 0, preReadyGlDrawCount = 0, preReadyDrawingRafs = 0;
  let frameGlDrawCount = 0, lastDrawingGl = null, resumeGraceFrames = 0;

  const stats = {
    shadowMapsClamped: 0, auxFbosScaled: 0, cubeRtsClamped: 0, floatRtsDowngraded: 0,
    msaaDowngraded: 0, shadersOptimized: 0, shadowPassesSkipped: 0, finishesFlushed: 0,
    syncStallsSuppressed: 0, preserveDbDisabled: 0, canvasUploadsCoalesced: 0, drsTransitions: 0
  };

  // Canonical WebGL2 constants.
  const GL_TEXTURE_2D = 0x0DE1, GL_TEXTURE0 = 0x84C0, GL_RENDERBUFFER = 0x8D41;
  const GL_TEXTURE_CUBE_MAP = 0x8513, GL_TEXTURE_CUBE_MAP_POSITIVE_X = 0x8515, GL_TEXTURE_CUBE_MAP_NEGATIVE_Z = 0x851A;
  const GL_FRAMEBUFFER = 0x8D40, GL_READ_FRAMEBUFFER = 0x8CA8, GL_DRAW_FRAMEBUFFER = 0x8CA9;
  const GL_COLOR_ATTACHMENT0 = 0x8CE0, GL_COLOR_ATTACHMENT15 = 0x8CEF;
  const GL_DEPTH_ATTACHMENT = 0x8D00, GL_DEPTH_STENCIL_ATTACHMENT = 0x821A;
  const GL_DEPTH_COMPONENT = 0x1902, GL_DEPTH_STENCIL = 0x84F9;
  const GL_DEPTH_COMPONENT16 = 0x81A5, GL_DEPTH_COMPONENT24 = 0x81A6, GL_DEPTH_COMPONENT32F = 0x8CAC;
  const GL_DEPTH24_STENCIL8 = 0x88F0, GL_DEPTH32F_STENCIL8 = 0x8CAD;
  const GL_RGBA = 0x1908, GL_RGBA8 = 0x8058;
  const GL_RGBA32F = 0x8814, GL_RGB32F = 0x8815, GL_RGBA16F = 0x881A, GL_RGB16F = 0x881B;
  const GL_R8 = 0x8229, GL_R16F = 0x822D, GL_R32F = 0x822E, GL_RG16F = 0x822F, GL_RG32F = 0x8230, GL_RED = 0x1903;
  const GL_HALF_FLOAT = 0x140B;
  const GL_FRAGMENT_SHADER = 0x8B30, GL_DELETE_STATUS = 0x8B80, GL_COMPILE_STATUS = 0x8B81;
  const GL_LINK_STATUS = 0x8B82, GL_VALIDATE_STATUS = 0x8B83, GL_COMPLETION_STATUS_KHR = 0x91B1;
  const UNKNOWN_FBO = {};

  const CANVAS_COALESCE_MIN_PIXELS = 196608; // 512 * 384
  const CANVAS_COALESCE_INTERVAL_MS = 160;

  function isDepthFormat(fmt) {
    return fmt === GL_DEPTH_COMPONENT || fmt === GL_DEPTH_STENCIL
      || fmt === GL_DEPTH_COMPONENT16 || fmt === GL_DEPTH_COMPONENT24
      || fmt === GL_DEPTH_COMPONENT32F || fmt === GL_DEPTH24_STENCIL8 || fmt === GL_DEPTH32F_STENCIL8;
  }
  function isCubeFaceTarget(t) { return t >= GL_TEXTURE_CUBE_MAP_POSITIVE_X && t <= GL_TEXTURE_CUBE_MAP_NEGATIVE_Z; }
  function isColorAttachment(att) { return att >= GL_COLOR_ATTACHMENT0 && att <= GL_COLOR_ATTACHMENT15; }
  function isDepthAttachment(att) { return att === GL_DEPTH_ATTACHMENT || att === GL_DEPTH_STENCIL_ATTACHMENT; }
  function isSingleChannelRedFormat(fmt) { return fmt === GL_R8 || fmt === GL_R16F || fmt === GL_R32F || fmt === GL_RED; }
  function isDowngradableFloatColorRt(w, h) { return w >= 2 && h >= 2 && !(h === 1 || w === 1); }
  function downgradeFloatFormat(internalFmt, type) {
    if (internalFmt === GL_RGBA32F) return { internalFmt: GL_RGBA16F, type: GL_HALF_FLOAT, downgraded: true };
    if (internalFmt === GL_RGB32F) return { internalFmt: GL_RGB16F, type: GL_HALF_FLOAT, downgraded: true };
    if (internalFmt === GL_R32F) return { internalFmt: GL_R16F, type: GL_HALF_FLOAT, downgraded: true };
    if (internalFmt === GL_RG32F) return { internalFmt: GL_RG16F, type: GL_HALF_FLOAT, downgraded: true };
    return { internalFmt: internalFmt, type: type, downgraded: false };
  }
  function isLargeCanvasSource(src) {
    if (!src || typeof src !== 'object') return false;
    if (ArrayBuffer.isView(src) || (typeof ArrayBuffer === 'function' && src instanceof ArrayBuffer)) return false;
    const isCanvas = (typeof HTMLCanvasElement === 'function' && src instanceof HTMLCanvasElement)
      || (typeof OffscreenCanvas === 'function' && src instanceof OffscreenCanvas)
      || (typeof src.getContext === 'function' && (src.tagName === 'CANVAS' || src.nodeName === 'CANVAS'));
    if (!isCanvas) return false;
    const w = Number(src.width) || 0, h = Number(src.height) || 0;
    return (w * h) >= CANVAS_COALESCE_MIN_PIXELS;
  }

  const ctxStateMap = new WeakMap();
  const canvasProto = typeof HTMLCanvasElement === 'function' ? HTMLCanvasElement.prototype : null;

  function getCtxState(gl) {
    let st = gl && gl.__fabushiGlState;
    if (st) return st;
    st = ctxStateMap.get(gl);
    if (!st) {
      st = {
        activeUnit: 0, boundTex2D: Object.create(null), boundTexCube: Object.create(null),
        boundRb: null, boundDrawFbo: null, boundReadFbo: null,
        realBoundDrawFbo: null, realBoundReadFbo: null,
        elidedDrawFbo: null, elidedTarget: 0, skippingPass: false,
        hasScaledFbo: false, hasCoalescedCanvas: false,
        defaultFbo: null, lastDefaultVp: null, lastDefaultScissor: null,
        lastRequestedVp: null, lastRequestedScissor: null,
        realVp: null, realScissor: null,
        vpSkipped: false, scissorSkipped: false, vpRemapped: false, scissorRemapped: false,
        texMeta: new WeakMap(), rbMeta: new WeakMap(), fboMeta: new WeakMap(),
        canvasTexState: new WeakMap(),
        shaders: new WeakMap(), programShaders: new WeakMap(),
        shaderParamCache: new WeakMap(), progParamCache: new WeakMap(),
        progFailed: new WeakMap(),
        resUniformLocs: new WeakMap(),
        screenPropTexs: new Set(), screenPropRbs: new Set(), trackedFbos: new Set()
      };
      ctxStateMap.set(gl, st);
      try { Object.defineProperty(gl, '__fabushiGlState', { value: st, configurable: true }); } catch (_) {}
    }
    return st;
  }

  function computeScaledCanvasDims(origW, origH) {
    if (!policy.active || origW <= 300 || origH <= 150) return { w: origW, h: origH, scaled: false };
    const px = origW * origH;
    const bootScale = px > policy.maxCanvasPixels ? Math.sqrt(policy.maxCanvasPixels / px) : 1.0;
    let effScale = Math.min(1.0, bootScale * Math.max(0.45, drsScale));
    if (effScale >= 0.995) return { w: origW, h: origH, scaled: false };
    if (origW < origH) {
      const minAxis = Math.min(origW, origH);
      if (minAxis * effScale < 240) {
        effScale = Math.min(1.0, 240 / minAxis);
      }
      const aw = Math.min(origW, Math.max(2, Math.round(origW * effScale) & ~1));
      const ah = Math.min(origH, Math.max(2, Math.round(origH * effScale) & ~1));
      return { w: aw, h: ah, scaled: (aw < origW || ah < origH) };
    }
    const aw = Math.min(origW, Math.max(320, Math.round(origW * effScale) & ~1));
    const ah = Math.min(origH, Math.max(180, Math.round(origH * effScale) & ~1));
    return { w: aw, h: ah, scaled: (aw < origW || ah < origH) };
  }

  function hasUnscaledImmutableColor(st, origW, origH) {
    if (!st || !st.boundDrawFbo) return false;
    const fm = st.fboMeta.get(st.boundDrawFbo);
    if (!fm || fm.colorAttachments.size === 0) return false;
    let found = false;
    fm.colorAttachments.forEach(function(att) {
      if (att.kind === 'tex' && !att.meta.mutable
        && att.meta.origW === origW && att.meta.origH === origH
        && att.meta.actualW === origW && att.meta.actualH === origH) {
        found = true;
      }
    });
    return found;
  }

  function isAuxOffscreenRtSize(gl, st, origW, origH) {
    if (!policy.active) return false;
    if (mode !== 'extreme' && mode !== 'turbo' && !(mode === 'auto' && policy.gpuLoadScore >= 80)) return false;
    if (origW < 384 || origW > 2048 || origH < 256 || origH > 2048) return false;
    const cw = (gl && gl.canvas && gl.canvas.width > 300) ? (gl.canvas.width | 0) : 0;
    const ch = (gl && gl.canvas && gl.canvas.height > 150) ? (gl.canvas.height | 0) : 0;
    if (cw > 0 && ch > 0 && Math.abs(origW - cw) <= 2 && Math.abs(origH - ch) <= 2) return false;
    const df = st && st.defaultFbo;
    if (df && ((Math.abs(origW - df.origW) <= 4 && Math.abs(origH - df.origH) <= 4)
      || (Math.abs(origW - df.actualW) <= 4 && Math.abs(origH - df.actualH) <= 4))) return false;
    const dpr = Number(window.devicePixelRatio) || 1;
    const vw = Math.round((Number(window.innerWidth) || 0) * dpr);
    const vh = Math.round((Number(window.innerHeight) || 0) * dpr);
    if (vw > 0 && vh > 0 && Math.abs(origW - vw) <= 2 && Math.abs(origH - vh) <= 2) return false;
    return true;
  }

  function planRtSize(gl, st, origW, origH, isDepth, allowAuxColor) {
    // Rule 1: square shadow/depth maps >= 1024 -> maxShadow
    if (policy.active && isDepth && origW === origH && origW >= 1024 && origW > policy.maxShadow) {
      return { w: policy.maxShadow, h: policy.maxShadow, shadowClamped: true, auxScaled: false, screenProp: 0 };
    }
    // Rule 3 (before Rule 2): screen-proportional RTs matching the WebGL canvas backing store (scaled AND unscaled boots).
    // Evaluated BEFORE Rule 2 (`>= 2048`) so screen-sized FBOs on 2560x1440+ canvases track `df.actualW/H` & DRS cleanly,
    // and matching actualW/H & bootActualW/H (`screenProp: 1`) BEFORE half-res (`screenProp: 2`) prevents Frame-1 double-shrink.
    const df = st && st.defaultFbo;
    if (policy.active && df && df.origW > 0 && df.origH > 0) {
      const matchActual = Math.abs(origW - df.actualW) <= 4 && Math.abs(origH - df.actualH) <= 4;
      const matchBoot = df.bootActualW > 0 && df.bootActualH > 0
        && Math.abs(origW - df.bootActualW) <= 4 && Math.abs(origH - df.bootActualH) <= 4;
      const matchOrig = Math.abs(origW - df.origW) <= 4 && Math.abs(origH - df.origH) <= 4;
      if (matchActual || matchBoot || matchOrig) {
        const shrunk = df.actualW < origW || df.actualH < origH;
        return { w: df.actualW, h: df.actualH, shadowClamped: false, auxScaled: shrunk, screenProp: 1 };
      }
      const ahw = Math.max(128, df.actualW >> 1), ahh = Math.max(128, df.actualH >> 1);
      const bhw = df.bootActualW > 0 ? (df.bootActualW >> 1) : 0;
      const bhh = df.bootActualH > 0 ? (df.bootActualH >> 1) : 0;
      const hw = df.origW >> 1, hh = df.origH >> 1;
      const matchHalfActual = origW >= 128 && Math.abs(origW - (df.actualW >> 1)) <= 4 && Math.abs(origH - (df.actualH >> 1)) <= 4;
      const matchHalfBoot = bhw >= 128 && Math.abs(origW - bhw) <= 4 && Math.abs(origH - bhh) <= 4;
      const matchHalfOrig = origW >= 256 && Math.abs(origW - hw) <= 4 && Math.abs(origH - hh) <= 4;
      if (matchHalfActual || matchHalfBoot || matchHalfOrig) {
        const shrunk = ahw < origW || ahh < origH;
        return { w: ahw, h: ahh, shadowClamped: false, auxScaled: shrunk, screenProp: 2 };
      }
    }
    // Rule 2: non-screen power-of-two oversized 2D RTs >= 2048 in either dimension (e.g. 4096x2048 env/G-buffer RTs);
    // require power-of-two dimensions >= 256 so thin 1D-packed strips (2048x40) and NPOT tiled GPGPU texelFetch
    // atlases (e.g. 4048x1760 = 23*176 x rows*176) are never shrunk or desynced, and clamp each axis <= origW/origH.
    if (policy.active && origW >= 256 && origH >= 256
      && (origW & (origW - 1)) === 0 && (origH & (origH - 1)) === 0
      && (origW >= 2048 || origH >= 2048) && Math.max(origW, origH) > policy.maxRtDim) {
      if (!hasUnscaledImmutableColor(st, origW, origH)) {
        const s = policy.maxRtDim / Math.max(origW, origH);
        const sw = Math.min(origW, Math.max(256, Math.round(origW * s) & ~1));
        const sh = Math.min(origH, Math.max(256, Math.round(origH * s) & ~1));
        if (sw < origW || sh < origH) {
          return { w: sw, h: sh, shadowClamped: false, auxScaled: true, screenProp: 0 };
        }
      }
    }
    // Rule 4: auxiliary offscreen FBOs in extreme (0.5x), turbo (0.65x), and heavy auto (score >= 80, 0.75x)
    let baseW = origW, baseH = origH, auxRule4 = false;
    if ((isDepth || allowAuxColor) && isAuxOffscreenRtSize(gl, st, origW, origH)) {
      if (hasUnscaledImmutableColor(st, origW, origH)) {
        return { w: origW, h: origH, shadowClamped: false, auxScaled: false, screenProp: 0 };
      }
      const scale = mode === 'extreme' ? 0.5 : (mode === 'turbo' ? 0.65 : 0.75);
      const sw = mode === 'extreme' ? Math.max(256, Math.round(origW * scale)) : Math.max(256, Math.round(origW * scale) & ~1);
      const sh = mode === 'extreme' ? Math.max(256, Math.round(origH * scale)) : Math.max(256, Math.round(origH * scale) & ~1);
      if (sw < origW || sh < origH) {
        baseW = sw; baseH = sh; auxRule4 = true;
      }
    }
    // Rule 5 (screenProp: 3): mutable non-square screen-aspect offscreen FBOs track drsScale cleanly.
    if (policy.active && df && df.origW > 0 && df.origH > 0
      && (isDepth || allowAuxColor) && !hasUnscaledImmutableColor(st, origW, origH)
      && origW >= 256 && origH >= 144 && Math.abs(origW - origH) > 4) {
      const dfAsp = df.origW / df.origH;
      if (Math.abs((origW / origH) - dfAsp) / dfAsp <= 0.08) {
        let tw = baseW, th = baseH;
        if (drsScale < 0.995) {
          tw = Math.min(baseW, Math.max(128, Math.round(baseW * drsScale) & ~1));
          th = Math.min(baseH, Math.max(72, Math.round(baseH * drsScale) & ~1));
        }
        return {
          w: tw, h: th, shadowClamped: false,
          auxScaled: auxRule4 || tw < origW || th < origH,
          screenProp: 3, bootBaseW: baseW, bootBaseH: baseH
        };
      }
    }
    if (auxRule4) {
      return { w: baseW, h: baseH, shadowClamped: false, auxScaled: true, screenProp: 0 };
    }
    return { w: origW, h: origH, shadowClamped: false, auxScaled: false, screenProp: 0 };
  }

  function evaluateCanvasUploadCoalesce(st, tex, src) {
    if (!tex) return false;
    if (!policy.active || !isLargeCanvasSource(src)) {
      if (st.hasCoalescedCanvas) {
        const prev = st.canvasTexState.get(tex);
        if (prev) prev.skipMipmap = false;
      }
      return false;
    }
    let cs = st.canvasTexState.get(tex);
    if (!cs) {
      cs = { uploads: 0, lastUploadMs: -1e9, skipMipmap: false };
      st.canvasTexState.set(tex, cs);
    }
    const now = nativePerfNow();
    if (cs.uploads < 2 || (now - cs.lastUploadMs) >= CANVAS_COALESCE_INTERVAL_MS) {
      cs.uploads += 1;
      cs.lastUploadMs = now;
      cs.skipMipmap = false;
      return false;
    }
    cs.skipMipmap = true;
    st.hasCoalescedCanvas = true;
    stats.canvasUploadsCoalesced += 1;
    return true;
  }

  function getOrCreateFboMeta(st, fbo) {
    let fm = st.fboMeta.get(fbo);
    if (!fm) {
      fm = {
        colorAttachments: new Map(), depthAttachment: null,
        origW: 0, origH: 0, actualW: 0, actualH: 0,
        isShadowFbo: false, isCubeFaceFbo: false, building: true,
        renderedCount: 0, lastRenderedFrame: -999, lastFlushEpoch: 0
      };
      st.fboMeta.set(fbo, fm);
      st.trackedFbos.add(fbo);
    }
    return fm;
  }
  function recomputeFboMeta(st, fm) {
    let anyCube = false, allSingleRed = fm.colorAttachments.size > 0;
    fm.colorAttachments.forEach(function(att) {
      if (att.isCube) anyCube = true;
      if (!isSingleChannelRedFormat(att.meta.internalFormat)) allSingleRed = false;
    });
    fm.isCubeFaceFbo = anyCube;
    let isSquareRgba8Shadow = false;
    if (!anyCube && fm.depthAttachment !== null && fm.colorAttachments.size === 1) {
      const dm = fm.depthAttachment.meta;
      const c0 = fm.colorAttachments.values().next().value;
      const cm = c0 && c0.meta;
      if (dm && cm && !dm.screenProp && !cm.screenProp
        && dm.origW >= 512 && dm.origW === dm.origH && (dm.origW & (dm.origW - 1)) === 0
        && cm.origW === dm.origW && cm.origH === dm.origH
        && (cm.internalFormat === GL_RGBA8 || cm.internalFormat === GL_RGBA)) {
        isSquareRgba8Shadow = true;
      }
    }
    fm.isShadowFbo = !anyCube && fm.depthAttachment !== null
      && (fm.colorAttachments.size === 0 || allSingleRed || !!fm.depthAttachment.meta.shadowClamped || isSquareRgba8Shadow);
    const ref = fm.depthAttachment || (fm.colorAttachments.size > 0 ? fm.colorAttachments.values().next().value : null);
    if (!ref) { fm.origW = fm.origH = fm.actualW = fm.actualH = 0; return; }
    fm.origW = ref.meta.origW; fm.origH = ref.meta.origH;
    fm.actualW = ref.meta.actualW; fm.actualH = ref.meta.actualH;
    if (fm.origW > 0 && fm.origH > 0 && (fm.actualW !== fm.origW || fm.actualH !== fm.origH)) {
      st.hasScaledFbo = true;
    }
  }
  function shouldThrottleFboPass(fm) {
    if (!fm || (!fm.isShadowFbo && !fm.isCubeFaceFbo)) return false;
    if (fm.lastFlushEpoch !== shadowFlushEpoch) return false;
    const base = fm.isCubeFaceFbo ? policy.cubeCadence : policy.shadowCadence;
    const maxC = fm.isCubeFaceFbo ? 8 : 4;
    const eff = ((emaFrameMs !== null && emaFrameMs > 24) || drsStepIdx > 0) ? Math.min(maxC, base * 2) : base;
    if (eff <= 1) return false;
    if (resumeGraceFrames > 0 && fm.renderedCount >= 1) return true;
    if (fm.renderedCount < 2) return false;
    const age = frameSeq - fm.lastRenderedFrame;
    return age > 0 && age < eff;
  }
  function getFboDims(st, fbo) {
    if (!fbo || !st.hasScaledFbo) return null;
    const fm = st.fboMeta.get(fbo);
    return (fm && fm.origW > 0 && fm.origH > 0 && (fm.actualW !== fm.origW || fm.actualH !== fm.origH)) ? fm : null;
  }
  function getActiveTargetDims(st, fbo) {
    if (fbo) return getFboDims(st, fbo);
    return (st.defaultFbo && st.defaultFbo.scaled) ? st.defaultFbo : null;
  }
  function writeRect4(arr, x, y, w, h) {
    if (!arr) return [x, y, w, h];
    arr[0] = x; arr[1] = y; arr[2] = w; arr[3] = h;
    return arr;
  }
  function normalizeDefaultRect(x, y, w, h, df) {
    if (df && df.origW > 0 && df.origH > 0 && x === 0 && y === 0) {
      if ((Math.abs(w - df.actualW) <= 2 && Math.abs(h - df.actualH) <= 2)
        || (df.bootActualW > 0 && df.bootActualH > 0 && Math.abs(w - df.bootActualW) <= 2 && Math.abs(h - df.bootActualH) <= 2)) {
        return [0, 0, df.origW, df.origH];
      }
    }
    return [x, y, w, h];
  }
  function remapRect(x, y, w, h, dims) {
    if (!dims || dims.origW <= 0 || dims.origH <= 0) return null;
    if (x === 0 && y === 0) {
      if (Math.abs(w - dims.actualW) <= 2 && Math.abs(h - dims.actualH) <= 2) {
        return (w === dims.actualW && h === dims.actualH) ? null : [0, 0, dims.actualW, dims.actualH];
      }
      if (dims.bootActualW > 0 && dims.bootActualH > 0
        && Math.abs(w - dims.bootActualW) <= 2 && Math.abs(h - dims.bootActualH) <= 2) {
        return [0, 0, dims.actualW, dims.actualH];
      }
      if (Math.abs(w - dims.origW) <= 2 && Math.abs(h - dims.origH) <= 2) {
        return [0, 0, dims.actualW, dims.actualH];
      }
    }
    const sx = dims.actualW / dims.origW, sy = dims.actualH / dims.origH;
    return [Math.round(x * sx), Math.round(y * sy), Math.max(1, Math.round(w * sx)), Math.max(1, Math.round(h * sy))];
  }
  function remapBlitCoords(x0, y0, x1, y1, dims) {
    const flipX = x1 < x0, flipY = y1 < y0;
    const minX = flipX ? x1 : x0, minY = flipY ? y1 : y0;
    const w = Math.abs(x1 - x0), h = Math.abs(y1 - y0);
    const r = remapRect(minX, minY, w, h, dims);
    if (!r) return [x0, y0, x1, y1];
    const rx0 = r[0], ry0 = r[1], rx1 = r[0] + r[2], ry1 = r[1] + r[3];
    return [flipX ? rx1 : rx0, flipY ? ry1 : ry0, flipX ? rx0 : rx1, flipY ? ry0 : ry1];
  }
  function resampleReadPixels(tmp, dst, dstOff, sw, sh, rw, rh, ch, tmpStride, dstStride, isFloat, isU8) {
    const scX = sw / rw, scY = sh / rh, maxX = sw - 1, maxY = sh - 1;
    if (isFloat || isU8) {
      for (let dy = 0; dy < rh; dy++) {
        let v = (dy + 0.5) * scY - 0.5;
        if (v < 0) v = 0; else if (v > maxY) v = maxY;
        const y0 = v | 0, y1 = y0 < maxY ? y0 + 1 : maxY, wy1 = v - y0, wy0 = 1 - wy1;
        const r0 = y0 * tmpStride, r1 = y1 * tmpStride, dRow = dstOff + dy * dstStride;
        for (let dx = 0; dx < rw; dx++) {
          let u = (dx + 0.5) * scX - 0.5;
          if (u < 0) u = 0; else if (u > maxX) u = maxX;
          const x0 = u | 0, x1 = x0 < maxX ? x0 + 1 : maxX, wx1 = u - x0, wx0 = 1 - wx1;
          const i00 = r0 + x0 * ch, i10 = r0 + x1 * ch, i01 = r1 + x0 * ch, i11 = r1 + x1 * ch, di = dRow + dx * ch;
          for (let c = 0; c < ch; c++) {
            const val = (tmp[i00 + c] * wx0 + tmp[i10 + c] * wx1) * wy0 + (tmp[i01 + c] * wx0 + tmp[i11 + c] * wx1) * wy1;
            dst[di + c] = isU8 ? ((val + 0.5) | 0) : val;
          }
        }
      }
    } else {
      for (let dy = 0; dy < rh; dy++) {
        const sRow = Math.min(maxY, Math.floor((dy + 0.5) * scY)) * tmpStride, dRow = dstOff + dy * dstStride;
        for (let dx = 0; dx < rw; dx++) {
          const si = sRow + Math.min(maxX, Math.floor((dx + 0.5) * scX)) * ch, di = dRow + dx * ch;
          for (let c = 0; c < ch; c++) dst[di + c] = tmp[si + c];
        }
      }
    }
  }
  function getUniformTargetDims(st) {
    if (!st) return null;
    const df = (st.defaultFbo && st.defaultFbo.scaled) ? st.defaultFbo : null;
    if (st.boundDrawFbo) {
      const fd = getFboDims(st, st.boundDrawFbo);
      if (fd) {
        if (df && fd.origW === df.origW && fd.origH === df.origH && fd.actualW === df.actualW && fd.actualH === df.actualH) {
          return df;
        }
        return fd;
      }
    }
    return df;
  }
  function remapResPair(dims, tag, x, y) {
    if (!dims || dims.origW <= 0 || dims.origH <= 0 || dims.actualW <= 0 || dims.actualH <= 0) return null;
    if (!tag.isInv) {
      if (Math.abs(x - dims.actualW) <= 2 && Math.abs(y - dims.actualH) <= 2) return [dims.actualW, dims.actualH];
      if (dims.bootActualW > 0 && dims.bootActualH > 0
        && Math.abs(x - dims.bootActualW) <= 2 && Math.abs(y - dims.bootActualH) <= 2) {
        return [dims.actualW, dims.actualH];
      }
      if (Math.abs(x - dims.origW) <= 2 && Math.abs(y - dims.origH) <= 2) return [dims.actualW, dims.actualH];
      if (dims.bootActualW > 0 && dims.bootActualH > 0) {
        const bhw = dims.bootActualW >> 1, bhh = dims.bootActualH >> 1;
        if (bhw >= 128 && Math.abs(x - bhw) <= 2 && Math.abs(y - bhh) <= 2) {
          return [Math.max(1, dims.actualW >> 1), Math.max(1, dims.actualH >> 1)];
        }
      }
      const hw = dims.origW >> 1, hh = dims.origH >> 1;
      if (hw >= 128 && Math.abs(x - hw) <= 2 && Math.abs(y - hh) <= 2) {
        return [Math.max(1, dims.actualW >> 1), Math.max(1, dims.actualH >> 1)];
      }
    } else if (x > 0 && y > 0) {
      const iaw = 1 / dims.actualW, iah = 1 / dims.actualH;
      if (Math.abs(x - iaw) / iaw < 0.005 && Math.abs(y - iah) / iah < 0.005) return [iaw, iah];
      if (dims.bootActualW > 0 && dims.bootActualH > 0) {
        const ibw = 1 / dims.bootActualW, ibh = 1 / dims.bootActualH;
        if (Math.abs(x - ibw) / ibw < 0.005 && Math.abs(y - ibh) / ibh < 0.005) return [iaw, iah];
      }
      const iw = 1 / dims.origW, ih = 1 / dims.origH;
      if (Math.abs(x - iw) / iw < 0.005 && Math.abs(y - ih) / ih < 0.005) return [iaw, iah];
      if (dims.bootActualW > 0 && dims.bootActualH > 0) {
        const bhw = Math.max(1, dims.bootActualW >> 1), bhh = Math.max(1, dims.bootActualH >> 1);
        const ibhw = 1 / bhw, ibhh = 1 / bhh;
        if (Math.abs(x - ibhw) / ibhw < 0.005 && Math.abs(y - ibhh) / ibhh < 0.005) {
          return [1 / Math.max(1, dims.actualW >> 1), 1 / Math.max(1, dims.actualH >> 1)];
        }
      }
      const hw = Math.max(1, dims.origW >> 1), hh = Math.max(1, dims.origH >> 1);
      const ihw = 1 / hw, ihh = 1 / hh;
      if (Math.abs(x - ihw) / ihw < 0.005 && Math.abs(y - ihh) / ihh < 0.005) {
        return [1 / Math.max(1, dims.actualW >> 1), 1 / Math.max(1, dims.actualH >> 1)];
      }
    }
    return null;
  }
"#;
