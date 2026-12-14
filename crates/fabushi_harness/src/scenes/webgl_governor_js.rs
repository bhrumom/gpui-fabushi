//! Deep WebGL2/Three.js Runtime Driver & Shader Governor (`window.__FABUSHI_WEBGL_GOVERNOR__`).
//!
//! Injected in `<head>` immediately after [`super::tour_bridge_shim_js`] and BEFORE any scene or
//! Three.js script executes. Governed by `dprMode: 'extreme' | 'turbo' | 'auto' | 'crisp'`:
//! 1. **Canvas `getContext` Hardening**: forces `preserveDrawingBuffer: false` on live Swipe Feed
//!    contexts, keeps `powerPreference: 'high-performance'`, adds `desynchronized: true` outside
//!    `crisp`, and disables `antialias` in `extreme`/`turbo` on HiDPI displays.
//! 2. **Closed-Loop PID Dynamic Resolution Scaling (DRS) + Anti-Supersampling Defeat**:
//!    intercepts `HTMLCanvasElement` `width`/`height` and `WebGL2RenderingContext.prototype`
//!    (`texImage2D`, `texStorage2D`, `renderbufferStorage`, `renderbufferStorageMultisample`,
//!    `viewport`, `scissor`, `framebufferTexture2D`, `framebufferRenderbuffer`, `blitFramebuffer`)
//!    with a coherent per-context FBO/attachment size map (zero `FRAMEBUFFER_INCOMPLETE_ATTACHMENT`
//!    or `blitFramebuffer` dimension mismatches), defeats `ss > 1.0` supersampling, auto-downgrades
//!    `RGBA32F` full-screen non-depth color RTs to `RGBA16F`, caps offscreen MSAA samples (`0` in
//!    `extreme`/`turbo`, `<= 2` in `auto`, native in `crisp`), and clamps large square shadow/depth
//!    maps (`>= 2048` -> `1024` in `extreme`/`turbo`, `2048` in `auto`, native in `crisp`).
//! 3. **Temporal Far-Shadow Cascade Caching**: detects large depth-only shadow passes (`>= 1024`
//!    square, throttles `>= 2048` original far cascades after 4 warm frames to 1-in-4 in `auto`
//!    and 1-in-6 in `turbo`/`extreme`, flushing immediately on input takeover or resize).
//! 4. **Crash-Proof Surgical GLSL Shader Governor**: caps runaway offline-recorder raymarch/SSR/AO
//!    fragment loop bounds in `extreme`/`turbo`/`auto` (disabled in `crisp`) and wraps
//!    `gl.compileShader` so any compile error transparently retries with unmodified original GLSL.

/// Cache epoch tag invalidated whenever WebGL2 Governor injection semantics change.
pub const WEBGL_GOVERNOR_CACHE_EPOCH: &str = "webgl-gov-v1";

/// Returns the standalone `<script>` payload installing `window.__FABUSHI_WEBGL_GOVERNOR__`.
pub fn build_webgl_governor_script() -> &'static str {
    WEBGL_GOVERNOR_SCRIPT_BODY
}

pub(super) const WEBGL_GOVERNOR_SCRIPT_BODY: &str = r#"<script>
(function() {
  if (window.__FABUSHI_WEBGL_GOVERNOR__) return;
  const SHIM = window.__FABUSHI_RUNTIME_SHIM__ || null;
  const CFG = window.__FABUSHI_SHIM_CFG__ || {};
  const rawNow = (SHIM && typeof SHIM.nativePerfNow === 'function')
    ? SHIM.nativePerfNow
    : (typeof performance !== 'undefined' && typeof performance.now === 'function'
      ? performance.now.bind(performance) : function() { return Date.now(); });

  function normalizeMode(raw) {
    const m = String(raw || 'auto').trim().toLowerCase();
    if (m === 'extreme' || m === 'drs' || m === 'max_fps' || m === 'maxfps') return 'extreme';
    if (m === 'turbo' || m === '1x' || m === 'fast') return 'turbo';
    if (m === 'crisp' || m === 'native' || m === '2x') return 'crisp';
    return 'auto';
  }
  function getPolicy(m) {
    if (m === 'crisp') {
      return { mode: 'crisp', active: false, desynchronized: false, disableAa: false,
        drsMin: 1.0, drsMax: 1.0, drsInit: 1.0, targetMs: 16.6, downgradeFloatRt: false,
        maxMsaa: 1024, maxShadow: 65536, farShadowEveryN: 1, shaderOpt: false,
        raymarchCap: 1024, ssrCap: 1024, aoCap: 1024 };
    }
    if (m === 'extreme') {
      return { mode: 'extreme', active: true, desynchronized: true, disableAa: true,
        drsMin: 0.55, drsMax: 0.90, drsInit: 0.78, targetMs: 16.0, downgradeFloatRt: true,
        maxMsaa: 0, maxShadow: 1024, farShadowEveryN: 6, shaderOpt: true,
        raymarchCap: 16, ssrCap: 12, aoCap: 6 };
    }
    if (m === 'turbo') {
      return { mode: 'turbo', active: true, desynchronized: true, disableAa: true,
        drsMin: 0.58, drsMax: 1.0, drsInit: 0.90, targetMs: 16.6, downgradeFloatRt: true,
        maxMsaa: 0, maxShadow: 1024, farShadowEveryN: 6, shaderOpt: true,
        raymarchCap: 20, ssrCap: 14, aoCap: 8 };
    }
    return { mode: 'auto', active: true, desynchronized: true, disableAa: false,
      drsMin: 0.62, drsMax: 1.0, drsInit: 1.0, targetMs: 16.6, downgradeFloatRt: true,
      maxMsaa: 2, maxShadow: 2048, farShadowEveryN: 4, shaderOpt: true,
      raymarchCap: 24, ssrCap: 18, aoCap: 8 };
  }

  const nativeDpr = (SHIM && typeof SHIM.getNativeDpr === 'function')
    ? Math.max(1, Number(SHIM.getNativeDpr()) || 1)
    : Math.max(1, Number(window.devicePixelRatio) || 1);
  let mode = normalizeMode((SHIM && typeof SHIM.getDprMode === 'function') ? SHIM.getDprMode() : CFG.dprMode);
  let policy = getPolicy(mode);
  let drsScale = policy.drsInit;
  let frameId = 0, shadowFlushUntilFrame = 0, emaFrameMs = null, lastFrameMs = null;
  let settledFrames = 0, slowStreak = 0, fastStreak = 0, integralErr = 0, prevNormErr = 0, lastDrsAdjustMs = 0;

  const stats = {
    shadowMapsClamped: 0, floatRtsDowngraded: 0, msaaDowngraded: 0,
    shadersOptimized: 0, shadowPassesSkipped: 0, preserveDbDisabled: 0
  };

  // Canonical WebGL2 constants.
  const GL_TEXTURE_2D = 0x0DE1, GL_TEXTURE0 = 0x84C0, GL_RENDERBUFFER = 0x8D41;
  const GL_FRAMEBUFFER = 0x8D40, GL_READ_FRAMEBUFFER = 0x8CA8, GL_DRAW_FRAMEBUFFER = 0x8CA9;
  const GL_COLOR_ATTACHMENT0 = 0x8CE0, GL_COLOR_ATTACHMENT15 = 0x8CEF;
  const GL_DEPTH_ATTACHMENT = 0x8D00, GL_DEPTH_STENCIL_ATTACHMENT = 0x821A;
  const GL_DEPTH_COMPONENT = 0x1902, GL_DEPTH_STENCIL = 0x84F9;
  const GL_DEPTH_COMPONENT16 = 0x81A5, GL_DEPTH_COMPONENT24 = 0x81A6, GL_DEPTH_COMPONENT32F = 0x8CAC;
  const GL_DEPTH24_STENCIL8 = 0x88F0, GL_DEPTH32F_STENCIL8 = 0x8CAD;
  const GL_RGBA32F = 0x8814, GL_RGB32F = 0x8815, GL_RGBA16F = 0x881A, GL_RGB16F = 0x881B;
  const GL_R8 = 0x8229, GL_RED = 0x1903, GL_HALF_FLOAT = 0x140B;
  const GL_FRAGMENT_SHADER = 0x8B30, GL_COMPILE_STATUS = 0x8B81;

  function isDepthFormat(fmt) {
    return fmt === GL_DEPTH_COMPONENT || fmt === GL_DEPTH_STENCIL
      || fmt === GL_DEPTH_COMPONENT16 || fmt === GL_DEPTH_COMPONENT24
      || fmt === GL_DEPTH_COMPONENT32F || fmt === GL_DEPTH24_STENCIL8 || fmt === GL_DEPTH32F_STENCIL8;
  }
  function isColorAttachment(att) { return att >= GL_COLOR_ATTACHMENT0 && att <= GL_COLOR_ATTACHMENT15; }
  function isDepthAttachment(att) { return att === GL_DEPTH_ATTACHMENT || att === GL_DEPTH_STENCIL_ATTACHMENT; }
  function isPow2(v) { return v > 0 && (v & (v - 1)) === 0; }
  function clamp(v, lo, hi) { return v < lo ? lo : (v > hi ? hi : v); }
  function effectiveDpr() {
    if (SHIM && typeof SHIM.getCurrentDpr === 'function') return Math.max(0.5, Number(SHIM.getCurrentDpr()) || 1);
    if (mode === 'crisp') return nativeDpr;
    if (mode === 'turbo' || mode === 'extreme') return 1;
    return Math.min(nativeDpr, 1.25);
  }

  const canvasMetaMap = new WeakMap();
  const webglCanvases = new Set();
  const ctxStateMap = new WeakMap();
  const canvasProto = typeof HTMLCanvasElement === 'function' ? HTMLCanvasElement.prototype : null;
  const widthDesc = canvasProto ? Object.getOwnPropertyDescriptor(canvasProto, 'width') : null;
  const heightDesc = canvasProto ? Object.getOwnPropertyDescriptor(canvasProto, 'height') : null;

  function getCanvasMeta(canvas) {
    let m = canvasMetaMap.get(canvas);
    if (!m) {
      const w = widthDesc && widthDesc.get ? Number(widthDesc.get.call(canvas)) || 0 : Number(canvas.width) || 0;
      const h = heightDesc && heightDesc.get ? Number(heightDesc.get.call(canvas)) || 0 : Number(canvas.height) || 0;
      m = { isWebGl: false, reqW: w, reqH: h, actualW: w, actualH: h };
      canvasMetaMap.set(canvas, m);
    }
    return m;
  }
  function getViewportCap(canvas) {
    const cssW = (canvas && Number(canvas.clientWidth) > 0) ? Number(canvas.clientWidth)
      : (typeof window.innerWidth === 'number' && window.innerWidth > 0 ? window.innerWidth : 0);
    const cssH = (canvas && Number(canvas.clientHeight) > 0) ? Number(canvas.clientHeight)
      : (typeof window.innerHeight === 'number' && window.innerHeight > 0 ? window.innerHeight : 0);
    const dpr = effectiveDpr();
    return { capW: cssW > 0 ? Math.max(64, Math.round(cssW * dpr)) : 0, capH: cssH > 0 ? Math.max(64, Math.round(cssH * dpr)) : 0 };
  }
  function computeCanvasScaledDims(canvas, reqW, reqH) {
    if (!policy.active || reqW <= 0 || reqH <= 0) return { w: reqW, h: reqH };
    const cap = getViewportCap(canvas);
    let ssFactor = 1.0;
    if (cap.capW > 0 && cap.capH > 0 && (reqW > cap.capW || reqH > cap.capH)) {
      ssFactor = Math.min(cap.capW / reqW, cap.capH / reqH);
    }
    const scale = Math.min(1.0, ssFactor * drsScale);
    if (scale >= 0.995) return { w: reqW, h: reqH };
    return { w: Math.max(2, Math.round(reqW * scale)), h: Math.max(2, Math.round(reqH * scale)) };
  }
  function applyCanvasBackbufferScale(canvas) {
    if (!canvas || !widthDesc || !heightDesc || !widthDesc.set || !heightDesc.set) return;
    const cm = getCanvasMeta(canvas);
    if (!cm.isWebGl || (cm.reqW <= 0 && cm.reqH <= 0)) return;
    const rw = cm.reqW > 0 ? cm.reqW : cm.reqH;
    const rh = cm.reqH > 0 ? cm.reqH : cm.reqW;
    const next = computeCanvasScaledDims(canvas, rw, rh);
    if (cm.reqW > 0 && next.w !== cm.actualW) {
      cm.actualW = next.w;
      try { widthDesc.set.call(canvas, next.w); } catch (_) {}
    }
    if (cm.reqH > 0 && next.h !== cm.actualH) {
      cm.actualH = next.h;
      try { heightDesc.set.call(canvas, next.h); } catch (_) {}
    }
  }
  function rescaleWebGlCanvases() {
    webglCanvases.forEach(function(c) {
      if (c && c.isConnected === false && !c.__fabushiDetachedOk) return;
      applyCanvasBackbufferScale(c);
    });
  }

  if (canvasProto && widthDesc && heightDesc && widthDesc.configurable && heightDesc.configurable) {
    try {
      Object.defineProperty(canvasProto, 'width', {
        configurable: true, enumerable: widthDesc.enumerable,
        get: function() { return widthDesc.get.call(this); },
        set: function(val) {
          const n = Math.max(0, Number(val) | 0), cm = getCanvasMeta(this);
          cm.reqW = n;
          if (!cm.isWebGl || !policy.active || n <= 0) { cm.actualW = n; widthDesc.set.call(this, n); return; }
          applyCanvasBackbufferScale(this);
        }
      });
      Object.defineProperty(canvasProto, 'height', {
        configurable: true, enumerable: heightDesc.enumerable,
        get: function() { return heightDesc.get.call(this); },
        set: function(val) {
          const n = Math.max(0, Number(val) | 0), cm = getCanvasMeta(this);
          cm.reqH = n;
          if (!cm.isWebGl || !policy.active || n <= 0) { cm.actualH = n; heightDesc.set.call(this, n); return; }
          applyCanvasBackbufferScale(this);
        }
      });
    } catch (_) {}
  }

  function getCtxState(gl) {
    let st = ctxStateMap.get(gl);
    if (!st) {
      st = {
        canvas: gl && gl.canvas ? gl.canvas : null,
        activeUnit: 0, boundTex2D: Object.create(null), boundRb: null,
        boundDrawFbo: null, boundReadFbo: null, colorMaskZero: false,
        sawDefaultDrawInFrame: false, sawShadowInFrame: false,
        texMeta: new WeakMap(), rbMeta: new WeakMap(), fboMeta: new WeakMap(),
        shaders: new WeakMap(), uniformNames: new WeakMap()
      };
      ctxStateMap.set(gl, st);
    }
    return st;
  }
  function isScreenSpaceRt(st, w, h) {
    if (w < 256 || h < 144) return false;
    if (w === h && isPow2(w)) {
      const cm = st.canvas ? getCanvasMeta(st.canvas) : null;
      if (!cm || cm.reqW <= 0 || cm.reqH <= 0) return false;
      return Math.abs(cm.reqW - cm.reqH) <= Math.max(cm.reqW, cm.reqH) * 0.12;
    }
    return true;
  }
  function planAllocSize(st, origW, origH, isDepth) {
    if (!policy.active || origW <= 0 || origH <= 0) return { w: origW, h: origH, shadowClamped: false };
    if (isDepth && origW === origH && origW >= 2048 && origW > policy.maxShadow) {
      return { w: policy.maxShadow, h: policy.maxShadow, shadowClamped: true };
    }
    if (isScreenSpaceRt(st, origW, origH)) {
      const cap = getViewportCap(st.canvas);
      const cm = st.canvas ? getCanvasMeta(st.canvas) : null;
      const capW = cap.capW > 0 ? cap.capW : (cm && cm.reqW > 0 ? cm.reqW : origW);
      const capH = cap.capH > 0 ? cap.capH : (cm && cm.reqH > 0 ? cm.reqH : origH);
      const ssFactor = (origW > capW || origH > capH) ? Math.min(capW / origW, capH / origH) : 1.0;
      const scale = Math.min(1.0, ssFactor * drsScale);
      if (scale < 0.995) {
        return { w: Math.max(2, Math.round(origW * scale)), h: Math.max(2, Math.round(origH * scale)), shadowClamped: false };
      }
    }
    return { w: origW, h: origH, shadowClamped: false };
  }
  function getOrCreateFboMeta(st, fbo) {
    let fm = st.fboMeta.get(fbo);
    if (!fm) {
      fm = { colorAttachments: new Map(), depthAttachment: null, origW: 0, origH: 0, actualW: 0, actualH: 0,
        isShadowFbo: false, shadowOrigSize: 0, warmFrames: 0, passIndex: 0, lastSeenFrame: -1, skipCurrentPass: false };
      st.fboMeta.set(fbo, fm);
    }
    return fm;
  }
  function isDummyShadowColorFmt(fmt) { return fmt === GL_R8 || fmt === GL_RED; }
  function recomputeFboMeta(fm) {
    let ref = fm.depthAttachment || (fm.colorAttachments.size > 0 ? fm.colorAttachments.values().next().value : null);
    if (!ref) { fm.origW = fm.origH = fm.actualW = fm.actualH = 0; fm.isShadowFbo = false; fm.shadowOrigSize = 0; return; }
    fm.origW = ref.meta.origW; fm.origH = ref.meta.origH;
    fm.actualW = ref.meta.actualW; fm.actualH = ref.meta.actualH;
    let onlyDummyColor = true;
    fm.colorAttachments.forEach(function(att) {
      if (!isDummyShadowColorFmt(att.meta.internalFormat) && !isDummyShadowColorFmt(att.meta.format)) onlyDummyColor = false;
    });
    const isDepthOnlyLike = !!fm.depthAttachment && (fm.colorAttachments.size === 0 || onlyDummyColor);
    fm.isShadowFbo = isDepthOnlyLike && fm.origW === fm.origH && fm.origW >= 1024;
    fm.shadowOrigSize = fm.isShadowFbo ? fm.origW : 0;
  }
  function getTargetDims(st, fbo) {
    if (fbo) {
      const fm = st.fboMeta.get(fbo);
      return (fm && fm.origW > 0 && fm.origH > 0) ? { origW: fm.origW, origH: fm.origH, actualW: fm.actualW, actualH: fm.actualH } : null;
    }
    if (st.canvas) {
      const cm = getCanvasMeta(st.canvas);
      if (cm.reqW > 0 && cm.reqH > 0) return { origW: cm.reqW, origH: cm.reqH, actualW: cm.actualW, actualH: cm.actualH };
    }
    return null;
  }
  function remapRect(x, y, w, h, dims) {
    if (!dims || (dims.actualW === dims.origW && dims.actualH === dims.origH)) return null;
    if (x === 0 && y === 0 && w === dims.actualW && h === dims.actualH) return null;
    if (x === 0 && y === 0 && w === dims.origW && h === dims.origH) return [0, 0, dims.actualW, dims.actualH];
    const sx = dims.actualW / dims.origW, sy = dims.actualH / dims.origH;
    return [Math.round(x * sx), Math.round(y * sy), Math.max(1, Math.round(w * sx)), Math.max(1, Math.round(h * sy))];
  }
  function remapBlitCoords(x0, y0, x1, y1, dims) {
    if (!dims || (dims.actualW === dims.origW && dims.actualH === dims.origH)) return [x0, y0, x1, y1];
    if (x0 === 0 && y0 === 0 && x1 === dims.actualW && y1 === dims.actualH) return [x0, y0, x1, y1];
    if (x0 === 0 && y0 === 0 && x1 === dims.origW && y1 === dims.origH) return [0, 0, dims.actualW, dims.actualH];
    const sx = dims.actualW / dims.origW, sy = dims.actualH / dims.origH;
    return [Math.round(x0 * sx), Math.round(y0 * sy), Math.round(x1 * sx), Math.round(y1 * sy)];
  }

  // Safe surgical GLSL fragment shader optimizer (disabled in crisp; compileShader retries original on error).
  function optimizeFragmentGlsl(src) {
    if (!policy.shaderOpt || typeof src !== 'string' || src.length < 64) return src;
    if (/\btexelFetch\s*\(\s*uH\b/.test(src)) return src;
    const isAo = /\b(tDepth|uTexel|viewPosAt|ssao|hbao|occlusion)\b/i.test(src) || /\bocc\b/.test(src);
    const isRaymarch = /\b(raymarch|cloudH|cloud|volumetric|uSteps|uSSRSteps|uVolSteps|uContactSteps|phaseHG|uScene|viewDist|reflect\s*\(|uMaxCoC|uFog|sunVis|ro\s*\+\s*rd|origin\s*\+\s*R|vW\s*\+\s*R|tEnd|tMax|maxD)\b/.test(src);
    if (!isAo && !isRaymarch) return src;
    let out = src;
    if (isAo) {
      out = out.replace(/\bconst\s+int\s+(S|NS|SAMPLES|AO_SAMPLES)\s*=\s*(\d+)\s*;/g, function(full, name, numStr) {
        const n = parseInt(numStr, 10);
        if (n < 10 || n <= policy.aoCap || new RegExp('\\[\\s*' + name + '\\s*\\]').test(out)) return full;
        return 'const int ' + name + ' = ' + policy.aoCap + ';';
      });
    }
    if (isRaymarch) {
      out = out.replace(/\bconst\s+int\s+(STEPS|N|MAX_STEPS|MARCH_STEPS|RAY_STEPS)\s*=\s*(\d+)\s*;/g, function(full, name, numStr) {
        const n = parseInt(numStr, 10);
        if (n < 24 || n <= policy.raymarchCap || new RegExp('\\[\\s*' + name + '\\s*\\]').test(out)) return full;
        return 'const int ' + name + ' = ' + policy.raymarchCap + ';';
      });
    }
    out = out.replace(
      /\bfor\s*\(\s*int\s+([A-Za-z_]\w*)\s*=\s*0\s*;\s*\1\s*<\s*(\d+)\s*;\s*(\+\+\1|\1\+\+|\1\s*\+=\s*1)\s*\)/g,
      function(full, v, numStr, inc, offset) {
        const n = parseInt(numStr, 10);
        if (n < 24) return full;
        const after = out.slice(offset + full.length, offset + full.length + 200);
        if (/\bu(L0|Point|CrA|CrB|Light|Lights)\w*\s*\[/.test(after)) return full;
        const cap = n >= 36 ? policy.raymarchCap : policy.ssrCap;
        return n > cap ? ('for (int ' + v + ' = 0; ' + v + ' < ' + cap + '; ' + inc + ')') : full;
      }
    );
    return out;
  }

  function patchWebGlPrototype(proto) {
    if (!proto || proto.__fabushiWebGlGovPatched) return;
    proto.__fabushiWebGlGovPatched = true;
    const nActiveTex = proto.activeTexture, nBindTex = proto.bindTexture, nDelTex = proto.deleteTexture;
    const nBindRb = proto.bindRenderbuffer, nDelRb = proto.deleteRenderbuffer;
    const nBindFbo = proto.bindFramebuffer, nDelFbo = proto.deleteFramebuffer, nColorMask = proto.colorMask;
    const nTexImg2D = proto.texImage2D, nTexStor2D = proto.texStorage2D;
    const nRbStor = proto.renderbufferStorage, nRbStorMs = proto.renderbufferStorageMultisample;
    const nFboTex2D = proto.framebufferTexture2D, nFboRb = proto.framebufferRenderbuffer;
    const nViewport = proto.viewport, nScissor = proto.scissor, nBlit = proto.blitFramebuffer;
    const nClear = proto.clear, nDrawArr = proto.drawArrays, nDrawEl = proto.drawElements;
    const nDrawArrInst = proto.drawArraysInstanced, nDrawElInst = proto.drawElementsInstanced;
    const nCreateSh = proto.createShader, nShSrc = proto.shaderSource;
    const nCompileSh = proto.compileShader, nGetShParam = proto.getShaderParameter;
    const nGetUniLoc = proto.getUniformLocation, nUni2f = proto.uniform2f, nUni2fv = proto.uniform2fv;

    function resizeMutableTex(gl, st, tex, meta, targetW, targetH) {
      if (!nTexImg2D || !nBindTex || !meta.mutable || (meta.actualW === targetW && meta.actualH === targetH)) return;
      const prevTex = st.boundTex2D[st.activeUnit] || null;
      try {
        nBindTex.call(gl, GL_TEXTURE_2D, tex);
        nTexImg2D.call(gl, GL_TEXTURE_2D, 0, meta.internalFormat, targetW, targetH, meta.border || 0, meta.format, meta.type, null);
        meta.actualW = targetW; meta.actualH = targetH;
      } catch (_) {} finally { try { nBindTex.call(gl, GL_TEXTURE_2D, prevTex); } catch (_) {} }
    }
    function resizeRenderbuffer(gl, st, rb, meta, targetW, targetH) {
      if (!nBindRb || !nRbStor || (meta.actualW === targetW && meta.actualH === targetH)) return;
      const prevRb = st.boundRb || null;
      try {
        nBindRb.call(gl, GL_RENDERBUFFER, rb);
        if (meta.samples > 0 && nRbStorMs) nRbStorMs.call(gl, GL_RENDERBUFFER, meta.samples, meta.internalFormat, targetW, targetH);
        else nRbStor.call(gl, GL_RENDERBUFFER, meta.internalFormat, targetW, targetH);
        meta.actualW = targetW; meta.actualH = targetH;
      } catch (_) {} finally { try { nBindRb.call(gl, GL_RENDERBUFFER, prevRb); } catch (_) {} }
    }
    function syncFboAttachments(gl, st, fm) {
      let targetW = 0, targetH = 0, targetOrigW = 0, targetOrigH = 0;
      if (fm.depthAttachment && fm.depthAttachment.meta.actualW > 0) {
        const dm = fm.depthAttachment.meta;
        targetW = dm.actualW; targetH = dm.actualH; targetOrigW = dm.origW; targetOrigH = dm.origH;
      } else {
        fm.colorAttachments.forEach(function(att) {
          if (att.meta.actualW > 0 && (targetW === 0 || att.meta.actualW < targetW)) {
            targetW = att.meta.actualW; targetH = att.meta.actualH; targetOrigW = att.meta.origW; targetOrigH = att.meta.origH;
          }
        });
      }
      if (targetW <= 0 || targetH <= 0) return;
      const syncOne = function(att) {
        if (att.meta.origW === targetOrigW && att.meta.origH === targetOrigH
          && (att.meta.actualW !== targetW || att.meta.actualH !== targetH)) {
          if (att.kind === 'tex') resizeMutableTex(gl, st, att.obj, att.meta, targetW, targetH);
          else if (att.kind === 'rb') resizeRenderbuffer(gl, st, att.obj, att.meta, targetW, targetH);
        }
      };
      fm.colorAttachments.forEach(syncOne);
      if (fm.depthAttachment) syncOne(fm.depthAttachment);
    }
    function evaluateShadowPassSkip(st, isClear) {
      const fbo = st.boundDrawFbo;
      if (!fbo) { if (!isClear && st.sawShadowInFrame) st.sawDefaultDrawInFrame = true; return false; }
      const fm = st.fboMeta.get(fbo);
      if (!fm) return false;
      if (!fm.isShadowFbo && !(st.colorMaskZero && fm.origW === fm.origH && fm.origW >= 1024)) return false;
      if (fm.shadowOrigSize === 0) fm.shadowOrigSize = fm.origW;
      if (isClear && st.sawDefaultDrawInFrame) { frameId += 1; st.sawDefaultDrawInFrame = false; st.sawShadowInFrame = false; }
      st.sawShadowInFrame = true;
      if (fm.lastSeenFrame !== frameId) {
        fm.lastSeenFrame = frameId;
        if (!policy.active || policy.farShadowEveryN <= 1 || fm.shadowOrigSize < 2048
          || fm.warmFrames < 4 || frameId <= shadowFlushUntilFrame) {
          fm.skipCurrentPass = false; fm.warmFrames += 1; return false;
        }
        fm.passIndex = (fm.passIndex || 0) + 1;
        if ((fm.passIndex % policy.farShadowEveryN) !== 0) {
          fm.skipCurrentPass = true; stats.shadowPassesSkipped += 1; return true;
        }
        fm.skipCurrentPass = false; return false;
      }
      return !!fm.skipCurrentPass;
    }

    if (nActiveTex) proto.activeTexture = function(u) { getCtxState(this).activeUnit = Math.max(0, (u - GL_TEXTURE0) | 0); return nActiveTex.call(this, u); };
    if (nBindTex) proto.bindTexture = function(t, tex) { if (t === GL_TEXTURE_2D) { const st = getCtxState(this); st.boundTex2D[st.activeUnit] = tex || null; } return nBindTex.call(this, t, tex); };
    if (nDelTex) proto.deleteTexture = function(tex) { if (tex) getCtxState(this).texMeta.delete(tex); return nDelTex.call(this, tex); };
    if (nBindRb) proto.bindRenderbuffer = function(t, rb) { if (t === GL_RENDERBUFFER) getCtxState(this).boundRb = rb || null; return nBindRb.call(this, t, rb); };
    if (nDelRb) proto.deleteRenderbuffer = function(rb) { if (rb) getCtxState(this).rbMeta.delete(rb); return nDelRb.call(this, rb); };
    if (nBindFbo) proto.bindFramebuffer = function(t, fbo) {
      const st = getCtxState(this), val = fbo || null;
      if (t === GL_FRAMEBUFFER) { st.boundDrawFbo = val; st.boundReadFbo = val; }
      else if (t === GL_DRAW_FRAMEBUFFER) st.boundDrawFbo = val;
      else if (t === GL_READ_FRAMEBUFFER) st.boundReadFbo = val;
      return nBindFbo.call(this, t, fbo);
    };
    if (nDelFbo) proto.deleteFramebuffer = function(fbo) { if (fbo) getCtxState(this).fboMeta.delete(fbo); return nDelFbo.call(this, fbo); };
    if (nColorMask) proto.colorMask = function(r, g, b, a) { getCtxState(this).colorMaskZero = (!r && !g && !b && !a); return nColorMask.call(this, r, g, b, a); };

    if (nTexImg2D) {
      proto.texImage2D = function() {
        if (arguments.length >= 9 && arguments[0] === GL_TEXTURE_2D && arguments[1] === 0 && arguments[8] == null) {
          const st = getCtxState(this);
          let internalFmt = arguments[2], type = arguments[7];
          const origW = arguments[3] | 0, origH = arguments[4] | 0, border = arguments[5] | 0, fmt = arguments[6];
          const isDepth = isDepthFormat(internalFmt) || isDepthFormat(fmt);
          if (policy.downgradeFloatRt && !isDepth && (internalFmt === GL_RGBA32F || internalFmt === GL_RGB32F) && isScreenSpaceRt(st, origW, origH)) {
            internalFmt = (internalFmt === GL_RGBA32F) ? GL_RGBA16F : GL_RGB16F;
            type = GL_HALF_FLOAT;
            stats.floatRtsDowngraded += 1;
          }
          const plan = planAllocSize(st, origW, origH, isDepth);
          if (plan.shadowClamped) stats.shadowMapsClamped += 1;
          const tex = st.boundTex2D[st.activeUnit];
          if (tex) st.texMeta.set(tex, { origW: origW, origH: origH, actualW: plan.w, actualH: plan.h, isDepth: isDepth, mutable: true, internalFormat: internalFmt, format: fmt, type: type, border: border });
          const nextArgs = Array.prototype.slice.call(arguments);
          nextArgs[2] = internalFmt; nextArgs[3] = plan.w; nextArgs[4] = plan.h; nextArgs[7] = type;
          return nTexImg2D.apply(this, nextArgs);
        }
        return nTexImg2D.apply(this, arguments);
      };
    }
    if (nTexStor2D) {
      proto.texStorage2D = function(target, levels, internalFmt, width, height) {
        if (target === GL_TEXTURE_2D) {
          const st = getCtxState(this), origW = width | 0, origH = height | 0, isDepth = isDepthFormat(internalFmt);
          let actualW = origW, actualH = origH;
          if (isDepth) {
            const plan = planAllocSize(st, origW, origH, true);
            actualW = plan.w; actualH = plan.h;
            if (plan.shadowClamped) stats.shadowMapsClamped += 1;
          }
          const tex = st.boundTex2D[st.activeUnit];
          if (tex) st.texMeta.set(tex, { origW: origW, origH: origH, actualW: actualW, actualH: actualH, isDepth: isDepth, mutable: false, internalFormat: internalFmt, format: internalFmt, type: 0, border: 0 });
          return nTexStor2D.call(this, target, levels, internalFmt, actualW, actualH);
        }
        return nTexStor2D.call(this, target, levels, internalFmt, width, height);
      };
    }
    function allocRb(gl, target, samples, internalFmt, width, height, multisample) {
      const st = getCtxState(gl), origW = width | 0, origH = height | 0, isDepth = isDepthFormat(internalFmt);
      let effFmt = internalFmt;
      if (policy.downgradeFloatRt && !isDepth && (effFmt === GL_RGBA32F || effFmt === GL_RGB32F) && isScreenSpaceRt(st, origW, origH)) {
        effFmt = (effFmt === GL_RGBA32F) ? GL_RGBA16F : GL_RGB16F;
        stats.floatRtsDowngraded += 1;
      }
      const plan = planAllocSize(st, origW, origH, isDepth);
      if (plan.shadowClamped) stats.shadowMapsClamped += 1;
      let effSamples = multisample ? (samples | 0) : 0;
      if (multisample && policy.active && effSamples > policy.maxMsaa) {
        effSamples = policy.maxMsaa;
        stats.msaaDowngraded += 1;
      }
      if (st.boundRb) st.rbMeta.set(st.boundRb, { origW: origW, origH: origH, actualW: plan.w, actualH: plan.h, isDepth: isDepth, internalFormat: effFmt, format: effFmt, samples: effSamples });
      if (!multisample || (effSamples === 0 && nRbStor)) return nRbStor.call(gl, target, effFmt, plan.w, plan.h);
      return nRbStorMs.call(gl, target, effSamples, effFmt, plan.w, plan.h);
    }
    if (nRbStor) proto.renderbufferStorage = function(t, fmt, w, h) { return allocRb(this, t, 0, fmt, w, h, false); };
    if (nRbStorMs) proto.renderbufferStorageMultisample = function(t, s, fmt, w, h) { return allocRb(this, t, s, fmt, w, h, true); };

    function attachToFbo(gl, target, attachment, kind, obj) {
      const st = getCtxState(gl), fbo = (target === GL_READ_FRAMEBUFFER) ? st.boundReadFbo : st.boundDrawFbo;
      if (!fbo) return;
      const fm = getOrCreateFboMeta(st, fbo);
      const meta = obj ? (kind === 'tex' ? st.texMeta.get(obj) : st.rbMeta.get(obj)) : null;
      if (isColorAttachment(attachment)) {
        if (meta) fm.colorAttachments.set(attachment, { kind: kind, obj: obj, meta: meta });
        else fm.colorAttachments.delete(attachment);
      } else if (isDepthAttachment(attachment)) {
        fm.depthAttachment = meta ? { kind: kind, obj: obj, meta: meta } : null;
      }
      syncFboAttachments(gl, st, fm);
      recomputeFboMeta(fm);
    }
    if (nFboTex2D) proto.framebufferTexture2D = function(t, a, tt, tex, lvl) { const r = nFboTex2D.call(this, t, a, tt, tex, lvl); attachToFbo(this, t, a, 'tex', tex); return r; };
    if (nFboRb) proto.framebufferRenderbuffer = function(t, a, rbt, rb) { const r = nFboRb.call(this, t, a, rbt, rb); attachToFbo(this, t, a, 'rb', rb); return r; };

    if (nViewport) proto.viewport = function(x, y, w, h) {
      const m = remapRect(x, y, w, h, getTargetDims(getCtxState(this), getCtxState(this).boundDrawFbo));
      return m ? nViewport.call(this, m[0], m[1], m[2], m[3]) : nViewport.call(this, x, y, w, h);
    };
    if (nScissor) proto.scissor = function(x, y, w, h) {
      const m = remapRect(x, y, w, h, getTargetDims(getCtxState(this), getCtxState(this).boundDrawFbo));
      return m ? nScissor.call(this, m[0], m[1], m[2], m[3]) : nScissor.call(this, x, y, w, h);
    };
    if (nBlit) proto.blitFramebuffer = function(sx0, sy0, sx1, sy1, dx0, dy0, dx1, dy1, mask, filter) {
      const st = getCtxState(this);
      const s = remapBlitCoords(sx0, sy0, sx1, sy1, getTargetDims(st, st.boundReadFbo));
      const d = remapBlitCoords(dx0, dy0, dx1, dy1, getTargetDims(st, st.boundDrawFbo));
      return nBlit.call(this, s[0], s[1], s[2], s[3], d[0], d[1], d[2], d[3], mask, filter);
    };
    if (nClear) proto.clear = function(mask) { if (evaluateShadowPassSkip(getCtxState(this), true)) return; return nClear.call(this, mask); };
    function wrapDraw(fn) { return function() { if (evaluateShadowPassSkip(getCtxState(this), false)) return; return fn.apply(this, arguments); }; }
    if (nDrawArr) proto.drawArrays = wrapDraw(nDrawArr);
    if (nDrawEl) proto.drawElements = wrapDraw(nDrawEl);
    if (nDrawArrInst) proto.drawArraysInstanced = wrapDraw(nDrawArrInst);
    if (nDrawElInst) proto.drawElementsInstanced = wrapDraw(nDrawElInst);

    if (nGetUniLoc) proto.getUniformLocation = function(p, name) { const l = nGetUniLoc.call(this, p, name); if (l && typeof name === 'string') getCtxState(this).uniformNames.set(l, name); return l; };
    function remapResUniform(st, loc, x, y) {
      const uName = loc ? st.uniformNames.get(loc) : null;
      if (!uName || !/(res|resolution|viewport|outsize|screensize|size|dim)/i.test(uName) || /(texel|shadow)/i.test(uName)) return null;
      const dims = getTargetDims(st, st.boundDrawFbo);
      if (dims && (dims.actualW !== dims.origW || dims.actualH !== dims.origH) && Math.abs(x - dims.origW) <= 1.5 && Math.abs(y - dims.origH) <= 1.5) {
        return [dims.actualW, dims.actualH];
      }
      return null;
    }
    if (nUni2f) proto.uniform2f = function(loc, x, y) { const m = remapResUniform(getCtxState(this), loc, x, y); return m ? nUni2f.call(this, loc, m[0], m[1]) : nUni2f.call(this, loc, x, y); };
    if (nUni2fv) proto.uniform2fv = function(loc, v) { const m = (v && v.length >= 2) ? remapResUniform(getCtxState(this), loc, v[0], v[1]) : null; return m ? nUni2fv.call(this, loc, m) : nUni2fv.apply(this, arguments); };

    if (nCreateSh) proto.createShader = function(type) { const sh = nCreateSh.call(this, type); if (sh) getCtxState(this).shaders.set(sh, { type: type, originalSource: null, rewritten: false }); return sh; };
    if (nShSrc) proto.shaderSource = function(shader, source) {
      const meta = shader ? getCtxState(this).shaders.get(shader) : null;
      if (meta && meta.type === GL_FRAGMENT_SHADER && typeof source === 'string' && policy.shaderOpt) {
        meta.originalSource = source;
        const opt = optimizeFragmentGlsl(source);
        if (opt !== source) { meta.rewritten = true; stats.shadersOptimized += 1; return nShSrc.call(this, shader, opt); }
        meta.rewritten = false;
      }
      return nShSrc.call(this, shader, source);
    };
    if (nCompileSh) proto.compileShader = function(shader) {
      nCompileSh.call(this, shader);
      const meta = shader ? getCtxState(this).shaders.get(shader) : null;
      if (meta && meta.rewritten && nGetShParam && nShSrc) {
        let ok = true;
        try { ok = !!nGetShParam.call(this, shader, GL_COMPILE_STATUS); } catch (_) { ok = true; }
        if (!ok && typeof meta.originalSource === 'string') {
          meta.rewritten = false;
          if (stats.shadersOptimized > 0) stats.shadersOptimized -= 1;
          nShSrc.call(this, shader, meta.originalSource);
          nCompileSh.call(this, shader);
        }
      }
    };
  }

  if (typeof WebGL2RenderingContext === 'function') patchWebGlPrototype(WebGL2RenderingContext.prototype);
  if (typeof WebGLRenderingContext === 'function') patchWebGlPrototype(WebGLRenderingContext.prototype);

  // Canvas getContext hardening (preserveDrawingBuffer: false, powerPreference, desynchronized, antialias).
  if (canvasProto && typeof canvasProto.getContext === 'function') {
    const nativeGetContext = canvasProto.getContext;
    canvasProto.getContext = function(type, attrs) {
      const kind = String(type || '').toLowerCase();
      if (kind === 'webgl2' || kind === 'webgl' || kind === 'experimental-webgl') {
        const opts = Object.assign({}, attrs || {});
        if (opts.preserveDrawingBuffer === true) stats.preserveDbDisabled += 1;
        opts.preserveDrawingBuffer = false;
        opts.powerPreference = 'high-performance';
        const addedDesync = policy.desynchronized && opts.desynchronized !== false;
        if (addedDesync) opts.desynchronized = true;
        if (policy.disableAa && (mode === 'extreme' || nativeDpr > 1)) opts.antialias = false;
        let ctx = null;
        try { ctx = nativeGetContext.call(this, type, opts); } catch (_) { ctx = null; }
        if (!ctx && addedDesync) { delete opts.desynchronized; ctx = nativeGetContext.call(this, type, opts); }
        if (ctx) {
          patchWebGlPrototype(Object.getPrototypeOf(ctx));
          const cm = getCanvasMeta(this);
          cm.isWebGl = true;
          webglCanvases.add(this);
          applyCanvasBackbufferScale(this);
          getCtxState(ctx).canvas = this;
        }
        return ctx;
      }
      return nativeGetContext.apply(this, arguments);
    };
  }

  function flushShadows() { shadowFlushUntilFrame = frameId + 2; }
  function resetPidState() { slowStreak = 0; fastStreak = 0; integralErr = 0; prevNormErr = 0; }

  function recordFrame(frameMs) {
    frameId += 1;
    if (typeof frameMs !== 'number' || !isFinite(frameMs) || frameMs <= 0 || frameMs > 250) return;
    lastFrameMs = frameMs;
    emaFrameMs = emaFrameMs === null ? frameMs : (emaFrameMs * 0.82 + frameMs * 0.18);
    if (!policy.active) { drsScale = 1.0; return; }
    settledFrames += 1;
    const ready = (SHIM && typeof SHIM.isVisualReadyMarked === 'function') ? SHIM.isVisualReadyMarked() : (settledFrames >= 8);
    if (!ready || settledFrames < 8) return;
    const target = policy.targetMs;
    if (emaFrameMs > target + 2.0) { slowStreak += 1; fastStreak = 0; }
    else if (emaFrameMs < target - 2.8) { fastStreak += 1; slowStreak = 0; }
    else { slowStreak = 0; fastStreak = 0; integralErr *= 0.85; return; }
    const now = rawNow();
    if (lastDrsAdjustMs > 0 && (now - lastDrsAdjustMs) < 220 && slowStreak < 8 && fastStreak < 28) return;
    const shouldDown = slowStreak >= 5 && drsScale > policy.drsMin + 0.005;
    const shouldUp = fastStreak >= 20 && drsScale < policy.drsMax - 0.005;
    if (!shouldDown && !shouldUp) return;
    const normErr = clamp((target - emaFrameMs) / target, -0.75, 0.5);
    integralErr = clamp(integralErr + normErr * 0.25, -0.6, 0.6);
    const deriv = normErr - prevNormErr;
    prevNormErr = normErr;
    const rawDelta = 0.10 * normErr + 0.02 * integralErr + 0.03 * deriv;
    const delta = shouldDown ? clamp(rawDelta, -0.07, -0.02) : clamp(rawDelta, 0.01, 0.03);
    const nextScale = clamp(Math.round((drsScale + delta) * 100) / 100, policy.drsMin, policy.drsMax);
    if (Math.abs(nextScale - drsScale) >= 0.01) {
      drsScale = nextScale; lastDrsAdjustMs = now; slowStreak = 0; fastStreak = 0;
      rescaleWebGlCanvases();
    }
  }

  function setMode(nextMode) {
    mode = normalizeMode(nextMode);
    policy = getPolicy(mode);
    drsScale = policy.drsInit;
    resetPidState();
    flushShadows();
    rescaleWebGlCanvases();
  }

  if (typeof window.addEventListener === 'function') {
    window.addEventListener('resize', flushShadows, { passive: true });
    window.addEventListener('pointerdown', flushShadows, { passive: true, capture: true });
    window.addEventListener('wheel', flushShadows, { passive: true, capture: true });
    window.addEventListener('keydown', flushShadows, { passive: true, capture: true });
  }

  window.__FABUSHI_WEBGL_GOVERNOR__ = {
    version: 'webgl-gov-v1',
    setMode: setMode,
    getMode: function() { return mode; },
    isActive: function() { return policy.active; },
    recordFrame: recordFrame,
    resetTiming: resetPidState,
    flushShadows: flushShadows,
    optimizeFragmentGlsl: optimizeFragmentGlsl,
    getStats: function() {
      return {
        mode: mode, active: policy.active,
        drsScale: Math.round(drsScale * 100) / 100,
        frameMs: emaFrameMs !== null ? Math.round(emaFrameMs * 10) / 10 : (lastFrameMs !== null ? Math.round(lastFrameMs * 10) / 10 : null),
        shadowMapsClamped: stats.shadowMapsClamped,
        floatRtsDowngraded: stats.floatRtsDowngraded,
        msaaDowngraded: stats.msaaDowngraded,
        shadersOptimized: stats.shadersOptimized,
        shadowPassesSkipped: stats.shadowPassesSkipped,
        preserveDbDisabled: stats.preserveDbDisabled
      };
    }
  };
})();
</script>"#;
