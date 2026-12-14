//! Static-at-Boot Zero-Flicker AOT WebGL2 Turbo Governor (`window.__FABUSHI_WEBGL_GOVERNOR__`).
//!
//! Injected in `<head>` immediately after [`super::tour_bridge_shim_js`] and BEFORE any scene or
//! Three.js script executes. Governed by static AOT profile (`window.__FABUSHI_SHIM_CFG__.aot`)
//! + `dprMode: 'extreme' | 'turbo' | 'auto' | 'crisp'`:
//! 1. **Zero-Flicker `getContext` Hardening**: forces `preserveDrawingBuffer: false` and
//!    `powerPreference: 'high-performance'`, NEVER injects `desynchronized: true` (preserving
//!    compositor vsync double-buffering), and disables `antialias` per AOT budget.
//! 2. **Zero Runtime Backbuffer Clears**: resolution scaling is applied ONCE via
//!    `window.devicePixelRatio` BEFORE Three.js/scene boot (so default canvas, all offscreen RTs,
//!    Three.js `WebGLState.viewport`, and screen-resolution uniforms stay 100% coherent with ZERO
//!    post-draw `canvas.width/height` mutations or PID black flashes).
//! 3. **Creation-Time GPU Resource Governance**: clamps oversized square shadow/depth maps
//!    (`>= 1024` -> `aot.shadowMapCap`) with paired FBO color attachment + viewport/scissor sync,
//!    downgrades full-screen `RGBA32F`/`RGB32F` color RTs to `RGBA16F`/`RGB16F`, and caps offscreen
//!    MSAA sample counts (`aot.msaaCap`).
//! 4. **Non-Blocking `gl.finish` -> `gl.flush` + Parallel Async Shader Compilation**: replaces
//!    synchronous `gl.finish()` GPU pipeline stalls with `gl.flush()`, NEVER calls synchronous
//!    `gl.getShaderParameter(COMPILE_STATUS)` inside `compileShader` (preserving multi-core
//!    `KHR_parallel_shader_compile`), and lazily self-heals rewritten GLSL ONLY if the scene itself
//!    observes a compile/link failure.

/// Cache epoch tag invalidated whenever WebGL2 Governor injection semantics change.
pub const WEBGL_GOVERNOR_CACHE_EPOCH: &str = "webgl-gov-v2-static-aot";

/// Returns the standalone `<script>` payload installing `window.__FABUSHI_WEBGL_GOVERNOR__`.
pub fn build_webgl_governor_script() -> &'static str {
    WEBGL_GOVERNOR_SCRIPT_BODY
}

pub(super) const WEBGL_GOVERNOR_SCRIPT_BODY: &str = r#"<script>
(function() {
  if (window.__FABUSHI_WEBGL_GOVERNOR__) return;
  const SHIM = window.__FABUSHI_RUNTIME_SHIM__ || null;
  const CFG = window.__FABUSHI_SHIM_CFG__ || {};
  const AOT = (CFG && CFG.aot && typeof CFG.aot === 'object') ? CFG.aot : null;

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

  function getPolicy(m, useAotExact) {
    if (useAotExact && AOT) {
      const isCrisp = m === 'crisp';
      return {
        mode: m,
        active: !isCrisp,
        staticDprCap: (typeof AOT.staticDprCap === 'number' && AOT.staticDprCap > 0) ? AOT.staticDprCap : (isCrisp ? nativeDpr : 1.25),
        maxShadow: (typeof AOT.shadowMapCap === 'number' && AOT.shadowMapCap >= 256) ? AOT.shadowMapCap : (isCrisp ? 4096 : 2048),
        downgradeFloatRt: !!AOT.downgradeFloatRt,
        disableAa: !!AOT.disableAa,
        maxMsaa: (typeof AOT.msaaCap === 'number' && AOT.msaaCap >= 0) ? AOT.msaaCap : (isCrisp ? 16 : 2),
        finishToFlush: AOT.finishToFlush !== false,
        shaderOpt: !!AOT.capShaderLoops,
        raymarchCap: m === 'extreme' ? 16 : (m === 'turbo' ? 20 : 24),
        ssrCap: m === 'extreme' ? 12 : (m === 'turbo' ? 14 : 18),
        aoCap: m === 'extreme' ? 6 : 8,
        gpuLoadScore: aotScore
      };
    }
    if (m === 'crisp') {
      return {
        mode: 'crisp', active: false, staticDprCap: Math.max(2.0, nativeDpr),
        maxShadow: 4096, downgradeFloatRt: false, disableAa: false, maxMsaa: 16,
        finishToFlush: true, shaderOpt: false, raymarchCap: 1024, ssrCap: 1024, aoCap: 1024,
        gpuLoadScore: aotScore
      };
    }
    if (m === 'extreme') {
      return {
        mode: 'extreme', active: true, staticDprCap: aotScore >= 55 ? 0.75 : 0.9,
        maxShadow: 512, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, raymarchCap: 16, ssrCap: 12, aoCap: 6,
        gpuLoadScore: aotScore
      };
    }
    if (m === 'turbo') {
      return {
        mode: 'turbo', active: true, staticDprCap: aotScore >= 75 ? 0.85 : 1.0,
        maxShadow: 1024, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, raymarchCap: 20, ssrCap: 14, aoCap: 8,
        gpuLoadScore: aotScore
      };
    }
    if (aotScore >= 55) {
      return {
        mode: 'auto', active: true, staticDprCap: 1.0,
        maxShadow: 1024, downgradeFloatRt: true, disableAa: true, maxMsaa: 0,
        finishToFlush: true, shaderOpt: true, raymarchCap: 24, ssrCap: 18, aoCap: 8,
        gpuLoadScore: aotScore
      };
    }
    return {
      mode: 'auto', active: true, staticDprCap: 1.25,
      maxShadow: 2048, downgradeFloatRt: true, disableAa: false, maxMsaa: 2,
      finishToFlush: true, shaderOpt: true, raymarchCap: 24, ssrCap: 18, aoCap: 8,
      gpuLoadScore: aotScore
    };
  }

  let mode = initialMode;
  let policy = getPolicy(mode, true);
  let emaFrameMs = null, lastFrameMs = null;

  const stats = {
    shadowMapsClamped: 0, floatRtsDowngraded: 0, msaaDowngraded: 0,
    shadersOptimized: 0, shadowPassesSkipped: 0, finishesFlushed: 0, preserveDbDisabled: 0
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
  const GL_HALF_FLOAT = 0x140B;
  const GL_FRAGMENT_SHADER = 0x8B30, GL_COMPILE_STATUS = 0x8B81, GL_LINK_STATUS = 0x8B82;

  function isDepthFormat(fmt) {
    return fmt === GL_DEPTH_COMPONENT || fmt === GL_DEPTH_STENCIL
      || fmt === GL_DEPTH_COMPONENT16 || fmt === GL_DEPTH_COMPONENT24
      || fmt === GL_DEPTH_COMPONENT32F || fmt === GL_DEPTH24_STENCIL8 || fmt === GL_DEPTH32F_STENCIL8;
  }
  function isColorAttachment(att) { return att >= GL_COLOR_ATTACHMENT0 && att <= GL_COLOR_ATTACHMENT15; }
  function isDepthAttachment(att) { return att === GL_DEPTH_ATTACHMENT || att === GL_DEPTH_STENCIL_ATTACHMENT; }
  function isPow2(v) { return v > 0 && (v & (v - 1)) === 0; }
  function isScreenSpaceRt(w, h) {
    if (w < 256 || h < 144) return false;
    return !(w === h && isPow2(w));
  }

  const ctxStateMap = new WeakMap();
  const canvasProto = typeof HTMLCanvasElement === 'function' ? HTMLCanvasElement.prototype : null;

  function getCtxState(gl) {
    let st = ctxStateMap.get(gl);
    if (!st) {
      st = {
        activeUnit: 0, boundTex2D: Object.create(null), boundRb: null,
        boundDrawFbo: null, boundReadFbo: null,
        texMeta: new WeakMap(), rbMeta: new WeakMap(), fboMeta: new WeakMap(),
        shaders: new WeakMap(), programShaders: new WeakMap()
      };
      ctxStateMap.set(gl, st);
    }
    return st;
  }
  function planShadowSize(origW, origH, isDepth) {
    if (policy.active && isDepth && origW === origH && origW >= 1024 && origW > policy.maxShadow) {
      return { w: policy.maxShadow, h: policy.maxShadow, shadowClamped: true };
    }
    return { w: origW, h: origH, shadowClamped: false };
  }
  function getOrCreateFboMeta(st, fbo) {
    let fm = st.fboMeta.get(fbo);
    if (!fm) {
      fm = { colorAttachments: new Map(), depthAttachment: null, origW: 0, origH: 0, actualW: 0, actualH: 0 };
      st.fboMeta.set(fbo, fm);
    }
    return fm;
  }
  function recomputeFboMeta(fm) {
    const ref = fm.depthAttachment || (fm.colorAttachments.size > 0 ? fm.colorAttachments.values().next().value : null);
    if (!ref) { fm.origW = fm.origH = fm.actualW = fm.actualH = 0; return; }
    fm.origW = ref.meta.origW; fm.origH = ref.meta.origH;
    fm.actualW = ref.meta.actualW; fm.actualH = ref.meta.actualH;
  }
  function getFboDims(st, fbo) {
    if (!fbo) return null;
    const fm = st.fboMeta.get(fbo);
    return (fm && fm.origW > 0 && fm.origH > 0 && (fm.actualW !== fm.origW || fm.actualH !== fm.origH))
      ? { origW: fm.origW, origH: fm.origH, actualW: fm.actualW, actualH: fm.actualH }
      : null;
  }
  function remapRect(x, y, w, h, dims) {
    if (!dims) return null;
    if (x === 0 && y === 0 && w === dims.actualW && h === dims.actualH) return null;
    if (x === 0 && y === 0 && w === dims.origW && h === dims.origH) return [0, 0, dims.actualW, dims.actualH];
    const sx = dims.actualW / dims.origW, sy = dims.actualH / dims.origH;
    return [Math.round(x * sx), Math.round(y * sy), Math.max(1, Math.round(w * sx)), Math.max(1, Math.round(h * sy))];
  }

  // Ultra-conservative fragment shader loop governor for high-iteration integer literal loops.
  // Never queries COMPILE_STATUS inside compileShader so parallel compilation stays 100% async.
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
    const nBindFbo = proto.bindFramebuffer, nDelFbo = proto.deleteFramebuffer;
    const nTexImg2D = proto.texImage2D, nTexStor2D = proto.texStorage2D;
    const nRbStor = proto.renderbufferStorage, nRbStorMs = proto.renderbufferStorageMultisample;
    const nFboTex2D = proto.framebufferTexture2D, nFboRb = proto.framebufferRenderbuffer;
    const nViewport = proto.viewport, nScissor = proto.scissor;
    const nFinish = proto.finish, nFlush = proto.flush;
    const nCreateSh = proto.createShader, nShSrc = proto.shaderSource, nCompileSh = proto.compileShader;
    const nGetShParam = proto.getShaderParameter;
    const nAttachSh = proto.attachShader, nDetachSh = proto.detachShader;
    const nLinkProg = proto.linkProgram, nGetProgParam = proto.getProgramParameter, nDelProg = proto.deleteProgram;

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
    function syncClampedShadowFbo(gl, st, fm) {
      const dm = fm.depthAttachment ? fm.depthAttachment.meta : null;
      if (!dm || dm.actualW <= 0 || (dm.actualW === dm.origW && dm.actualH === dm.origH)) return;
      fm.colorAttachments.forEach(function(att) {
        if (att.meta.origW === dm.origW && att.meta.origH === dm.origH
          && (att.meta.actualW !== dm.actualW || att.meta.actualH !== dm.actualH)) {
          if (att.kind === 'tex') resizeMutableTex(gl, st, att.obj, att.meta, dm.actualW, dm.actualH);
          else if (att.kind === 'rb') resizeRenderbuffer(gl, st, att.obj, att.meta, dm.actualW, dm.actualH);
        }
      });
    }
    function revertShaderToOriginal(gl, st, shader) {
      const meta = shader ? st.shaders.get(shader) : null;
      if (!meta || !meta.rewritten || typeof meta.originalSource !== 'string' || !nShSrc || !nCompileSh) return false;
      meta.rewritten = false;
      if (stats.shadersOptimized > 0) stats.shadersOptimized -= 1;
      nShSrc.call(gl, shader, meta.originalSource);
      nCompileSh.call(gl, shader);
      return true;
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

    if (nFinish && nFlush) {
      proto.finish = function() {
        if (policy.finishToFlush) {
          stats.finishesFlushed += 1;
          return nFlush.call(this);
        }
        return nFinish.call(this);
      };
    }

    if (nTexImg2D) {
      proto.texImage2D = function() {
        if (arguments.length >= 9 && arguments[0] === GL_TEXTURE_2D && arguments[1] === 0 && arguments[8] == null) {
          const st = getCtxState(this);
          let internalFmt = arguments[2], type = arguments[7];
          const origW = arguments[3] | 0, origH = arguments[4] | 0, border = arguments[5] | 0, fmt = arguments[6];
          const isDepth = isDepthFormat(internalFmt) || isDepthFormat(fmt);
          if (policy.downgradeFloatRt && !isDepth && (internalFmt === GL_RGBA32F || internalFmt === GL_RGB32F) && isScreenSpaceRt(origW, origH)) {
            internalFmt = (internalFmt === GL_RGBA32F) ? GL_RGBA16F : GL_RGB16F;
            type = GL_HALF_FLOAT;
            stats.floatRtsDowngraded += 1;
          }
          const plan = planShadowSize(origW, origH, isDepth);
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
          let effFmt = internalFmt;
          if (policy.downgradeFloatRt && !isDepth && (effFmt === GL_RGBA32F || effFmt === GL_RGB32F) && isScreenSpaceRt(origW, origH)) {
            effFmt = (effFmt === GL_RGBA32F) ? GL_RGBA16F : GL_RGB16F;
            stats.floatRtsDowngraded += 1;
          }
          const plan = planShadowSize(origW, origH, isDepth);
          if (plan.shadowClamped) stats.shadowMapsClamped += 1;
          const tex = st.boundTex2D[st.activeUnit];
          if (tex) st.texMeta.set(tex, { origW: origW, origH: origH, actualW: plan.w, actualH: plan.h, isDepth: isDepth, mutable: false, internalFormat: effFmt, format: effFmt, type: 0, border: 0 });
          return nTexStor2D.call(this, target, levels, effFmt, plan.w, plan.h);
        }
        return nTexStor2D.call(this, target, levels, internalFmt, width, height);
      };
    }
    function allocRb(gl, target, samples, internalFmt, width, height, multisample) {
      const st = getCtxState(gl), origW = width | 0, origH = height | 0, isDepth = isDepthFormat(internalFmt);
      let effFmt = internalFmt;
      if (policy.downgradeFloatRt && !isDepth && (effFmt === GL_RGBA32F || effFmt === GL_RGB32F) && isScreenSpaceRt(origW, origH)) {
        effFmt = (effFmt === GL_RGBA32F) ? GL_RGBA16F : GL_RGB16F;
        stats.floatRtsDowngraded += 1;
      }
      const plan = planShadowSize(origW, origH, isDepth);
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
      syncClampedShadowFbo(gl, st, fm);
      recomputeFboMeta(fm);
    }
    if (nFboTex2D) proto.framebufferTexture2D = function(t, a, tt, tex, lvl) { const r = nFboTex2D.call(this, t, a, tt, tex, lvl); attachToFbo(this, t, a, 'tex', tex); return r; };
    if (nFboRb) proto.framebufferRenderbuffer = function(t, a, rbt, rb) { const r = nFboRb.call(this, t, a, rbt, rb); attachToFbo(this, t, a, 'rb', rb); return r; };

    if (nViewport) proto.viewport = function(x, y, w, h) {
      const st = getCtxState(this);
      const m = remapRect(x, y, w, h, getFboDims(st, st.boundDrawFbo));
      return m ? nViewport.call(this, m[0], m[1], m[2], m[3]) : nViewport.call(this, x, y, w, h);
    };
    if (nScissor) proto.scissor = function(x, y, w, h) {
      const st = getCtxState(this);
      const m = remapRect(x, y, w, h, getFboDims(st, st.boundDrawFbo));
      return m ? nScissor.call(this, m[0], m[1], m[2], m[3]) : nScissor.call(this, x, y, w, h);
    };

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
    // Lazy self-heal only when the scene itself checks COMPILE_STATUS or LINK_STATUS (zero sync stall in compileShader!).
    if (nGetShParam) proto.getShaderParameter = function(shader, pname) {
      const res = nGetShParam.call(this, shader, pname);
      if (pname === GL_COMPILE_STATUS && !res) {
        const st = getCtxState(this);
        if (revertShaderToOriginal(this, st, shader)) {
          return nGetShParam.call(this, shader, pname);
        }
      }
      return res;
    };
    if (nAttachSh) proto.attachShader = function(program, shader) {
      if (program && shader) {
        const st = getCtxState(this);
        let set = st.programShaders.get(program);
        if (!set) { set = new Set(); st.programShaders.set(program, set); }
        set.add(shader);
      }
      return nAttachSh.call(this, program, shader);
    };
    if (nDetachSh) proto.detachShader = function(program, shader) {
      if (program && shader) {
        const set = getCtxState(this).programShaders.get(program);
        if (set) set.delete(shader);
      }
      return nDetachSh.call(this, program, shader);
    };
    if (nDelProg) proto.deleteProgram = function(program) {
      if (program) getCtxState(this).programShaders.delete(program);
      return nDelProg.call(this, program);
    };
    if (nGetProgParam && nLinkProg) proto.getProgramParameter = function(program, pname) {
      const res = nGetProgParam.call(this, program, pname);
      if (pname === GL_LINK_STATUS && !res && program) {
        const st = getCtxState(this);
        const attached = st.programShaders.get(program);
        if (attached && attached.size > 0) {
          let reverted = false;
          attached.forEach((sh) => { if (revertShaderToOriginal(this, st, sh)) reverted = true; });
          if (reverted) {
            nLinkProg.call(this, program);
            return nGetProgParam.call(this, program, pname);
          }
        }
      }
      return res;
    };
  }

  if (typeof WebGL2RenderingContext === 'function') patchWebGlPrototype(WebGL2RenderingContext.prototype);
  if (typeof WebGLRenderingContext === 'function') patchWebGlPrototype(WebGLRenderingContext.prototype);

  // Zero-flicker canvas getContext hardening: always preserves compositor vsync double-buffering.
  if (canvasProto && typeof canvasProto.getContext === 'function') {
    const nativeGetContext = canvasProto.getContext;
    canvasProto.getContext = function(type, attrs) {
      const kind = String(type || '').toLowerCase();
      if (kind === 'webgl2' || kind === 'webgl' || kind === 'experimental-webgl') {
        const opts = Object.assign({}, attrs || {});
        if (opts.preserveDrawingBuffer === true) stats.preserveDbDisabled += 1;
        opts.preserveDrawingBuffer = false;
        opts.powerPreference = 'high-performance';
        if (opts.desynchronized) opts.desynchronized = false;
        if (policy.disableAa) opts.antialias = false;
        const ctx = nativeGetContext.call(this, type, opts);
        if (ctx) patchWebGlPrototype(Object.getPrototypeOf(ctx));
        return ctx;
      }
      return nativeGetContext.apply(this, arguments);
    };
  }

  // Telemetry-only frame timing recorder (NEVER mutates canvas.width or canvas.height!).
  function recordFrame(frameMs) {
    if (typeof frameMs !== 'number' || !isFinite(frameMs) || frameMs <= 0 || frameMs > 250) return;
    lastFrameMs = frameMs;
    emaFrameMs = emaFrameMs === null ? frameMs : (emaFrameMs * 0.85 + frameMs * 0.15);
  }
  function resetTiming() { emaFrameMs = null; lastFrameMs = null; }
  function flushShadows() {}

  function setMode(nextMode) {
    mode = normalizeMode(nextMode);
    policy = getPolicy(mode, mode === initialMode);
    resetTiming();
  }

  window.__FABUSHI_WEBGL_GOVERNOR__ = {
    version: 'webgl-gov-v2-static-aot',
    setMode: setMode,
    getMode: function() { return mode; },
    isActive: function() { return policy.active; },
    getStaticDprCap: function() { return policy.staticDprCap; },
    recordFrame: recordFrame,
    resetTiming: resetTiming,
    flushShadows: flushShadows,
    optimizeFragmentGlsl: optimizeFragmentGlsl,
    getStats: function() {
      return {
        version: 'webgl-gov-v2-static-aot',
        mode: mode,
        active: policy.active,
        drsScale: 1.0,
        staticDprCap: policy.staticDprCap,
        gpuLoadScore: policy.gpuLoadScore,
        frameMs: emaFrameMs !== null ? Math.round(emaFrameMs * 10) / 10 : (lastFrameMs !== null ? Math.round(lastFrameMs * 10) / 10 : null),
        shadowMapsClamped: stats.shadowMapsClamped,
        floatRtsDowngraded: stats.floatRtsDowngraded,
        msaaDowngraded: stats.msaaDowngraded,
        shadersOptimized: stats.shadersOptimized,
        shadowPassesSkipped: 0,
        finishesFlushed: stats.finishesFlushed,
        preserveDbDisabled: stats.preserveDbDisabled
      };
    }
  };
})();
</script>"#;
