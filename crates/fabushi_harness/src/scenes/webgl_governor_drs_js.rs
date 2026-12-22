//! Coherent WebGL canvas backing-store budget, `getContext` hardening, zero-overhead `crisp`
//! toggle, pre-draw hysteresis adaptive DRS (`applyPendingDrsBeforeDraw`), post-draw telemetry
//! (`recordFrame`), and `window.__FABUSHI_WEBGL_GOVERNOR__` API export (`SP-F01`), assembled into
//! [`super::webgl_governor_js`].

pub(super) const WEBGL_GOVERNOR_DRS_JS: &str = r#"
  const nativeWidthDesc = canvasProto ? Object.getOwnPropertyDescriptor(canvasProto, 'width') : null;
  const nativeHeightDesc = canvasProto ? Object.getOwnPropertyDescriptor(canvasProto, 'height') : null;

  function readNativeCanvasSize(canvas) {
    const w = (nativeWidthDesc && nativeWidthDesc.get) ? (nativeWidthDesc.get.call(canvas) | 0) : (canvas.width | 0);
    const h = (nativeHeightDesc && nativeHeightDesc.get) ? (nativeHeightDesc.get.call(canvas) | 0) : (canvas.height | 0);
    return [w, h];
  }

  function writeNativeCanvasSize(canvas, targetW, targetH) {
    const cur = readNativeCanvasSize(canvas);
    if (nativeWidthDesc && nativeWidthDesc.set && cur[0] !== targetW) nativeWidthDesc.set.call(canvas, targetW);
    if (nativeHeightDesc && nativeHeightDesc.set && cur[1] !== targetH) nativeHeightDesc.set.call(canvas, targetH);
  }

  function syncCanvasDefaultFbo(canvas, origW, origH, actualW, actualH, preserveBootActual) {
    const gl = canvas && canvas.__fabushiGlCtx;
    if (!gl) return;
    const st = gl.__fabushiGlState || getCtxState(gl);
    const prev = st.defaultFbo;
    const bootActualW = (preserveBootActual && prev && prev.bootActualW > 0) ? prev.bootActualW : actualW;
    const bootActualH = (preserveBootActual && prev && prev.bootActualH > 0) ? prev.bootActualH : actualH;
    const scaled = actualW !== origW || actualH !== origH;
    st.defaultFbo = {
      origW: origW, origH: origH,
      bootActualW: bootActualW, bootActualH: bootActualH,
      actualW: actualW, actualH: actualH, scaled: scaled
    };
  }

  function applyCanvasDimensionBudget(canvas, origW, origH, isDrsUpdate) {
    canvas.__fabushiOrigW = origW;
    canvas.__fabushiOrigH = origH;
    const target = computeScaledCanvasDims(origW, origH);
    writeNativeCanvasSize(canvas, target.w, target.h);
    syncCanvasDefaultFbo(canvas, origW, origH, target.w, target.h, !!isDrsUpdate);
    return target;
  }

  if (canvasProto && nativeWidthDesc && nativeWidthDesc.set && nativeHeightDesc && nativeHeightDesc.set) {
    try {
      Object.defineProperty(canvasProto, 'width', {
        configurable: true,
        enumerable: nativeWidthDesc.enumerable,
        get: nativeWidthDesc.get,
        set: function(v) {
          const iv = v | 0;
          if (!policy.active || !this.__fabushiIsWebGlCanvas) {
            if (this.__fabushiIsWebGlCanvas) {
              this.__fabushiOrigW = iv;
              const curH = this.__fabushiOrigH != null ? this.__fabushiOrigH : readNativeCanvasSize(this)[1];
              syncCanvasDefaultFbo(this, iv, curH, iv, curH, false);
            }
            return nativeWidthDesc.set.call(this, v);
          }
          const origH = this.__fabushiOrigH != null ? this.__fabushiOrigH : readNativeCanvasSize(this)[1];
          applyCanvasDimensionBudget(this, iv, origH, false);
        }
      });
      Object.defineProperty(canvasProto, 'height', {
        configurable: true,
        enumerable: nativeHeightDesc.enumerable,
        get: nativeHeightDesc.get,
        set: function(v) {
          const iv = v | 0;
          if (!policy.active || !this.__fabushiIsWebGlCanvas) {
            if (this.__fabushiIsWebGlCanvas) {
              this.__fabushiOrigH = iv;
              const curW = this.__fabushiOrigW != null ? this.__fabushiOrigW : readNativeCanvasSize(this)[0];
              syncCanvasDefaultFbo(this, curW, iv, curW, iv, false);
            }
            return nativeHeightDesc.set.call(this, v);
          }
          const origW = this.__fabushiOrigW != null ? this.__fabushiOrigW : readNativeCanvasSize(this)[0];
          applyCanvasDimensionBudget(this, origW, iv, false);
        }
      });
    } catch (_) {}
  }

  function patchAllPrototypes() {
    if (typeof WebGL2RenderingContext === 'function') patchWebGlPrototype(WebGL2RenderingContext.prototype);
    if (typeof WebGLRenderingContext === 'function') patchWebGlPrototype(WebGLRenderingContext.prototype);
    webglContexts.forEach(function(gl) { try { patchWebGlPrototype(Object.getPrototypeOf(gl)); } catch (_) {} });
  }
  function unpatchAllPrototypes() {
    patchedProtos.forEach(function(p) { unpatchWebGlPrototype(p); });
  }

  // Zero-overhead crisp passthrough: ONLY patch WebGL prototypes when policy.active is true!
  if (policy.active) patchAllPrototypes();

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
        if (policy.active && policy.disableAa) opts.antialias = false;
        const ctx = nativeGetContext.call(this, type, opts);
        if (ctx) {
          const sameCtx = (this.__fabushiGlCtx === ctx);
          this.__fabushiIsWebGlCanvas = true;
          this.__fabushiGlCtx = ctx;
          webglCanvases.add(this);
          webglContexts.add(ctx);
          const st = ctx.__fabushiGlState || ctxStateMap.get(ctx);
          if (policy.active) patchWebGlPrototype(Object.getPrototypeOf(ctx));
          if (!(sameCtx && st && st.defaultFbo)) {
            const cur = readNativeCanvasSize(this);
            if (this.__fabushiOrigW == null) this.__fabushiOrigW = cur[0];
            if (this.__fabushiOrigH == null) this.__fabushiOrigH = cur[1];
            if (policy.active && cur[0] > 300 && cur[1] > 150 && ((cur[0] * cur[1]) > policy.maxCanvasPixels || drsScale < 0.995)) {
              applyCanvasDimensionBudget(this, cur[0], cur[1], false);
            } else {
              syncCanvasDefaultFbo(this, cur[0], cur[1], cur[0], cur[1], false);
            }
          }
        }
        return ctx;
      }
      return nativeGetContext.apply(this, arguments);
    };
  }

  function computeScreenPropTarget(meta, df) {
    if (meta.screenProp === 3) {
      if (!policy.active) return [meta.origW, meta.origH];
      const bw = meta.bootBaseW > 0 ? meta.bootBaseW : meta.origW;
      const bh = meta.bootBaseH > 0 ? meta.bootBaseH : meta.origH;
      if (drsScale >= 0.995) return [bw, bh];
      return [
        Math.min(bw, Math.max(128, Math.round(bw * drsScale) & ~1)),
        Math.min(bh, Math.max(72, Math.round(bh * drsScale) & ~1))
      ];
    }
    if (meta.screenProp === 2) return [Math.max(128, df.actualW >> 1), Math.max(128, df.actualH >> 1)];
    return [df.actualW, df.actualH];
  }

  function resizeTrackedScreenPropResources(gl, st, df) {
    const proto = Object.getPrototypeOf(gl);
    const resizeTex = proto && proto.__fabushiResizeMutableTex;
    const resizeRb = proto && proto.__fabushiResizeRenderbuffer;
    const immutableFboPeers = new Set();
    st.trackedFbos.forEach(function(fbo) {
      const fm = st.fboMeta.get(fbo);
      if (!fm) return;
      let hasImmut = !!(fm.depthAttachment && fm.depthAttachment.kind === 'tex' && !fm.depthAttachment.meta.mutable);
      if (!hasImmut) fm.colorAttachments.forEach(function(att) { if (att.isCube || (att.kind === 'tex' && !att.meta.mutable)) hasImmut = true; });
      if (hasImmut) {
        if (fm.depthAttachment) immutableFboPeers.add(fm.depthAttachment.obj);
        fm.colorAttachments.forEach(function(att) { immutableFboPeers.add(att.obj); });
      }
    });
    if (resizeTex) {
      st.screenPropTexs.forEach(function(tex) {
        if (immutableFboPeers.has(tex)) return;
        const meta = st.texMeta.get(tex);
        if (!meta || !meta.mutable || !meta.screenProp) return;
        const dims = computeScreenPropTarget(meta, df);
        resizeTex(gl, st, tex, meta, dims[0], dims[1]);
      });
    }
    if (resizeRb) {
      st.screenPropRbs.forEach(function(rb) {
        if (immutableFboPeers.has(rb)) return;
        const meta = st.rbMeta.get(rb);
        if (!meta || !meta.screenProp) return;
        const dims = computeScreenPropTarget(meta, df);
        resizeRb(gl, st, rb, meta, dims[0], dims[1]);
      });
    }
    st.trackedFbos.forEach(function(fbo) {
      const fm = st.fboMeta.get(fbo);
      if (fm) recomputeFboMeta(st, fm);
    });
  }

  function isPreReadyBootPhase() {
    return !(SHIM && typeof SHIM.isVisualReadyMarked === 'function' && SHIM.isVisualReadyMarked());
  }

  function noteGlDrawForGovernor(gl) {
    if (lastDrawStartMs > 0 && frameGlDrawCount === 0 && isPreReadyBootPhase()) {
      preReadyDrawingRafs += 1;
    }
    frameGlDrawCount += 1;
    lastDrawingGl = gl;
    if (isPreReadyBootPhase()) {
      if (firstPreReadyGlDrawMs === 0) firstPreReadyGlDrawMs = nativePerfNow();
      preReadyGlDrawCount += 1;
    }
  }

  function planPreReadyDrsStep(measuredMs, now) {
    if (!policy.active || webglCanvases.size === 0 || !isPreReadyBootPhase()) return;
    if (drsStepIdx > 0 || (now - lastDrsChangeMs) < DRS_COOLDOWN_MS) return;
    if (typeof measuredMs !== 'number' || !isFinite(measuredMs) || measuredMs < PRE_READY_HEAVY_MS) return;
    if (measuredMs > maxPreReadyFrameMs) maxPreReadyFrameMs = measuredMs;
    const targetIdx = measuredMs >= PRE_READY_SEVERE_MS
      ? (DRS_STEPS.length - 1)
      : Math.min(DRS_STEPS.length - 1, 2);
    if (targetIdx > pendingDrsStepIdx) {
      pendingDrsStepIdx = targetIdx;
    }
  }

  function checkPreReadyBootGlSpan(now) {
    if (!policy.active || webglCanvases.size === 0 || !isPreReadyBootPhase()) return;
    if (drsStepIdx > 0 || firstPreReadyGlDrawMs <= 0 || preReadyGlDrawCount < 1) return;
    if (preReadyDrawingRafs >= 12 && emaFrameMs !== null && emaFrameMs <= DRS_LOW_FPS_MS) return;
    if ((now - firstPreReadyGlDrawMs) >= PRE_READY_BOOT_GL_SEVERE_MS) {
      planPreReadyDrsStep(PRE_READY_SEVERE_MS, now);
    }
  }

  function commitPendingDrsResize() {
    if (pendingDrsStepIdx === drsStepIdx) return false;
    drsStepIdx = pendingDrsStepIdx;
    drsScale = DRS_STEPS[drsStepIdx];
    lastDrsChangeMs = nativePerfNow();
    lowSinceMs = 0;
    highSinceMs = 0;
    stats.drsTransitions += 1;
    webglCanvases.forEach(function(c) {
      if (c && c.isConnected === false) { webglCanvases.delete(c); return; }
      const origW = c.__fabushiOrigW != null ? c.__fabushiOrigW : readNativeCanvasSize(c)[0];
      const origH = c.__fabushiOrigH != null ? c.__fabushiOrigH : readNativeCanvasSize(c)[1];
      if (origW <= 300 || origH <= 150) return;
      applyCanvasDimensionBudget(c, origW, origH, true);
      const gl = c.__fabushiGlCtx;
      if (!gl) return;
      const st = gl.__fabushiGlState;
      if (!st || !st.defaultFbo) return;
      resizeTrackedScreenPropResources(gl, st, st.defaultFbo);
      const proto = Object.getPrototypeOf(gl);
      if (!st.boundDrawFbo && proto && proto.__fabushiNativeViewport && st.lastDefaultVp) {
        const vp = st.lastDefaultVp;
        const m = remapRect(vp[0], vp[1], vp[2], vp[3], st.defaultFbo);
        const tx = m ? m[0] : vp[0], ty = m ? m[1] : vp[1], tw = m ? m[2] : vp[2], th = m ? m[3] : vp[3];
        st.realVp = writeRect4(st.realVp, tx, ty, tw, th);
        proto.__fabushiNativeViewport.call(gl, tx, ty, tw, th);
      }
      if (!st.boundDrawFbo && proto && proto.__fabushiNativeScissor && st.lastDefaultScissor) {
        const sc = st.lastDefaultScissor;
        const m = remapRect(sc[0], sc[1], sc[2], sc[3], st.defaultFbo);
        const tx = m ? m[0] : sc[0], ty = m ? m[1] : sc[1], tw = m ? m[2] : sc[2], th = m ? m[3] : sc[3];
        st.realScissor = writeRect4(st.realScissor, tx, ty, tw, th);
        proto.__fabushiNativeScissor.call(gl, tx, ty, tw, th);
      }
    });
    return true;
  }

  // Strictly PRE-DRAW DRS commit invoked inside scheduleShimRaf right before cb(ts) draws!
  function applyPendingDrsBeforeDraw() {
    frameSeq += 1;
    frameSeqBumped = true;
    frameGlDrawCount = 0;
    lastDrawingGl = null;
    lastDrawStartMs = nativePerfNow();
    checkPreReadyBootGlSpan(lastDrawStartMs);
    commitPendingDrsResize();
  }

  // Pre-ready equilibrium DRS commit invoked right before first_frame_ready lifts the cover poster.
  function commitPreReadyDrs() {
    if (!policy.active || webglCanvases.size === 0 || !isPreReadyBootPhase()) return false;
    checkPreReadyBootGlSpan(nativePerfNow());
    return commitPendingDrsResize();
  }

  // Post-draw telemetry & hysteresis planner (NEVER mutates canvas.width or canvas.height!).
  function recordFrame(frameMs) {
    if (!frameSeqBumped) frameSeq += 1;
    frameSeqBumped = false;
    if (resumeGraceFrames > 0) resumeGraceFrames -= 1;
    const now = nativePerfNow();
    const drawElapsedMs = lastDrawStartMs > 0 ? Math.max(0, now - lastDrawStartMs) : 0;
    lastDrawStartMs = 0;
    if (skipNextTimingSample) { skipNextTimingSample = false; return; }
    const validFrame = typeof frameMs === 'number' && isFinite(frameMs) && frameMs > 0;
    const bootSampleMs = Math.max(
      (validFrame && frameMs <= 60000) ? frameMs : 0,
      (drawElapsedMs > 0 && drawElapsedMs <= 60000) ? drawElapsedMs : 0
    );
    if (bootSampleMs >= PRE_READY_HEAVY_MS && isPreReadyBootPhase()) {
      planPreReadyDrsStep(bootSampleMs, now);
    }
    const effectiveMs = (validFrame && frameMs <= 5000)
      ? frameMs
      : ((validFrame && frameMs <= 60000 && webglCanvases.size > 0)
          ? 250
          : ((!validFrame && drawElapsedMs > 0 && drawElapsedMs <= 5000) ? drawElapsedMs : 0));
    if (effectiveMs <= 0) return;
    const sample = Math.min(effectiveMs, 250);
    lastFrameMs = sample;
    emaFrameMs = emaFrameMs === null ? sample : (emaFrameMs * 0.85 + sample * 0.15);
    if (!policy.active || webglCanvases.size === 0) return;
    if ((now - lastDrsChangeMs) < DRS_COOLDOWN_MS) return;
    if (emaFrameMs > DRS_LOW_FPS_MS && drsStepIdx < DRS_STEPS.length - 1) {
      highSinceMs = 0;
      if (lowSinceMs === 0) lowSinceMs = now;
      else if ((now - lowSinceMs) >= DRS_DOWN_SUSTAIN_MS) pendingDrsStepIdx = drsStepIdx + 1;
    } else if (emaFrameMs < DRS_UP_FPS_MS && drsStepIdx > 0) {
      lowSinceMs = 0;
      if (highSinceMs === 0) highSinceMs = now;
      else if ((now - highSinceMs) >= DRS_UP_SUSTAIN_MS) pendingDrsStepIdx = drsStepIdx - 1;
    } else {
      lowSinceMs = 0;
      highSinceMs = 0;
    }
  }
  function resetTiming() { emaFrameMs = null; lastFrameMs = null; lowSinceMs = 0; highSinceMs = 0; lastDrawStartMs = 0; skipNextTimingSample = true; }
  function flushShadows() { shadowFlushEpoch += 1; }
  function markWarmResume() { if (policy.active) resumeGraceFrames = 2; }

  const GL_SYNC_GPU_COMMANDS_COMPLETE = 0x9117, GL_SYNC_STATUS = 0x9114, GL_UNSIGNALED = 0x9118;
  const GPU_FENCE_MAX_WAIT_MS = 12000;
  let activeGpuFence = null;

  function clearGpuFence() {
    const f = activeGpuFence;
    activeGpuFence = null;
    if (f && f.gl && f.sync && typeof f.gl.deleteSync === 'function') {
      try { f.gl.deleteSync(f.sync); } catch (_) {}
    }
  }

  function armGpuFenceAfterDraw() {
    const drew = frameGlDrawCount > 0;
    const gl = lastDrawingGl;
    frameGlDrawCount = 0;
    lastDrawingGl = null;
    if (!policy.active || drsStepIdx <= 0) {
      if (activeGpuFence) clearGpuFence();
      return false;
    }
    if (!drew || !gl) return !!activeGpuFence;
    if (typeof gl.fenceSync !== 'function' || typeof gl.getSyncParameter !== 'function' || typeof gl.deleteSync !== 'function') {
      return false;
    }
    if (typeof gl.isContextLost === 'function') {
      try { if (gl.isContextLost()) { clearGpuFence(); return false; } } catch (_) { clearGpuFence(); return false; }
    }
    clearGpuFence();
    try {
      const sync = gl.fenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
      if (!sync) return false;
      const proto = Object.getPrototypeOf(gl);
      const nativeFlush = (proto && proto.__fabushiOrigMethods && typeof proto.__fabushiOrigMethods.flush === 'function')
        ? proto.__fabushiOrigMethods.flush
        : (typeof gl.flush === 'function' ? gl.flush : null);
      if (nativeFlush) nativeFlush.call(gl);
      activeGpuFence = { gl: gl, sync: sync, createdAt: nativePerfNow() };
      return true;
    } catch (_) {
      clearGpuFence();
      return false;
    }
  }

  function isGpuFencePending() {
    const f = activeGpuFence;
    if (!f) return false;
    if (!policy.active || drsStepIdx <= 0 || (nativePerfNow() - f.createdAt) >= GPU_FENCE_MAX_WAIT_MS) {
      clearGpuFence();
      return false;
    }
    try {
      if (typeof f.gl.isContextLost === 'function' && f.gl.isContextLost()) { clearGpuFence(); return false; }
      if (f.gl.getSyncParameter(f.sync, GL_SYNC_STATUS) === GL_UNSIGNALED) return true;
    } catch (_) {}
    clearGpuFence();
    return false;
  }

  function resetCachedGpuBindings(st) {
    if (!st) return;
    st.realBoundDrawFbo = UNKNOWN_FBO;
    st.realBoundReadFbo = UNKNOWN_FBO;
    st.realVp = null;
    st.realScissor = null;
    st.skippingPass = false;
    st.elidedDrawFbo = null;
    st.vpSkipped = false;
    st.scissorSkipped = false;
    st.vpRemapped = false;
    st.scissorRemapped = false;
  }

  function setMode(nextMode) {
    const wasActive = policy.active;
    mode = normalizeMode(nextMode);
    policy = getPolicy(mode, mode === initialMode);
    drsStepIdx = 0; pendingDrsStepIdx = 0; drsScale = 1.0; maxPreReadyFrameMs = 0;
    firstPreReadyGlDrawMs = 0; preReadyGlDrawCount = 0; preReadyDrawingRafs = 0;
    frameGlDrawCount = 0; lastDrawingGl = null; resumeGraceFrames = 0;
    clearGpuFence();
    resetTiming();
    flushShadows();
    // Flush any elided shadow/cubemap FBO bind before changing wrappers or mode!
    webglContexts.forEach(function(gl) {
      const st = gl && gl.__fabushiGlState;
      const proto = gl ? Object.getPrototypeOf(gl) : null;
      if (st && proto && typeof proto.__fabushiFlushElidedBind === 'function') {
        proto.__fabushiFlushElidedBind(gl, st);
      }
    });
    if (policy.active) {
      patchAllPrototypes();
      if (!wasActive) {
        webglContexts.forEach(function(gl) { resetCachedGpuBindings(gl && gl.__fabushiGlState); });
      }
      webglCanvases.forEach(function(c) {
        if (c && c.isConnected === false) { webglCanvases.delete(c); return; }
        const cur = readNativeCanvasSize(c);
        const origW = c.__fabushiOrigW != null ? c.__fabushiOrigW : cur[0];
        const origH = c.__fabushiOrigH != null ? c.__fabushiOrigH : cur[1];
        if (origW <= 300 || origH <= 150) return;
        applyCanvasDimensionBudget(c, origW, origH, false);
        const gl = c.__fabushiGlCtx;
        if (!gl) return;
        const st = gl.__fabushiGlState || getCtxState(gl);
        if (!st || !st.defaultFbo) return;
        resizeTrackedScreenPropResources(gl, st, st.defaultFbo);
        const proto = Object.getPrototypeOf(gl);
        if (!st.boundDrawFbo && proto && proto.__fabushiNativeViewport) {
          const vp = st.lastDefaultVp || [0, 0, origW, origH];
          const m = remapRect(vp[0], vp[1], vp[2], vp[3], st.defaultFbo);
          const tx = m ? m[0] : vp[0], ty = m ? m[1] : vp[1], tw = m ? m[2] : vp[2], th = m ? m[3] : vp[3];
          st.realVp = writeRect4(st.realVp, tx, ty, tw, th);
          proto.__fabushiNativeViewport.call(gl, tx, ty, tw, th);
        }
        if (!st.boundDrawFbo && proto && proto.__fabushiNativeScissor && st.lastDefaultScissor) {
          const sc = st.lastDefaultScissor;
          const m = remapRect(sc[0], sc[1], sc[2], sc[3], st.defaultFbo);
          const tx = m ? m[0] : sc[0], ty = m ? m[1] : sc[1], tw = m ? m[2] : sc[2], th = m ? m[3] : sc[3];
          st.realScissor = writeRect4(st.realScissor, tx, ty, tw, th);
          proto.__fabushiNativeScissor.call(gl, tx, ty, tw, th);
        }
      });
    } else {
      webglCanvases.forEach(function(c) {
        if (c && c.isConnected === false) { webglCanvases.delete(c); return; }
        const cur = readNativeCanvasSize(c);
        const origW = c.__fabushiOrigW != null ? c.__fabushiOrigW : cur[0];
        const origH = c.__fabushiOrigH != null ? c.__fabushiOrigH : cur[1];
        if (origW > 0 && origH > 0) {
          writeNativeCanvasSize(c, origW, origH);
          syncCanvasDefaultFbo(c, origW, origH, origW, origH, false);
        }
        const gl = c.__fabushiGlCtx;
        if (!gl) return;
        const st = gl.__fabushiGlState;
        if (!st) return;
        if (st.defaultFbo) resizeTrackedScreenPropResources(gl, st, st.defaultFbo);
        const proto = Object.getPrototypeOf(gl);
        if (proto && proto.__fabushiNativeViewport) {
          const vp = !st.boundDrawFbo ? (st.lastDefaultVp || (origW > 0 && origH > 0 ? [0, 0, origW, origH] : null)) : st.lastRequestedVp;
          if (vp) proto.__fabushiNativeViewport.call(gl, vp[0], vp[1], vp[2], vp[3]);
        }
        if (proto && proto.__fabushiNativeScissor) {
          const sc = !st.boundDrawFbo ? st.lastDefaultScissor : st.lastRequestedScissor;
          if (sc) proto.__fabushiNativeScissor.call(gl, sc[0], sc[1], sc[2], sc[3]);
        }
      });
      webglContexts.forEach(function(gl) { resetCachedGpuBindings(gl && gl.__fabushiGlState); });
      unpatchAllPrototypes();
    }
  }

  window.__FABUSHI_WEBGL_GOVERNOR__ = {
    version: GOV_VERSION,
    setMode: setMode,
    getMode: function() { return mode; },
    isActive: function() { return policy.active; },
    getStaticDprCap: function() { return policy.staticDprCap; },
    recordFrame: recordFrame,
    applyPendingDrsBeforeDraw: applyPendingDrsBeforeDraw,
    commitPreReadyDrs: commitPreReadyDrs,
    resetTiming: resetTiming,
    flushShadows: flushShadows,
    markWarmResume: markWarmResume,
    armGpuFenceAfterDraw: armGpuFenceAfterDraw,
    isGpuFencePending: isGpuFencePending,
    clearGpuFence: clearGpuFence,
    optimizeFragmentGlsl: optimizeFragmentGlsl,
    getStats: function() {
      return {
        version: GOV_VERSION,
        mode: mode,
        active: policy.active,
        drsScale: drsScale,
        drsTransitions: stats.drsTransitions,
        staticDprCap: policy.staticDprCap,
        gpuLoadScore: policy.gpuLoadScore,
        frameMs: emaFrameMs !== null ? Math.round(emaFrameMs * 10) / 10 : (lastFrameMs !== null ? Math.round(lastFrameMs * 10) / 10 : null),
        shadowMapsClamped: stats.shadowMapsClamped,
        auxFbosScaled: stats.auxFbosScaled,
        cubeRtsClamped: stats.cubeRtsClamped,
        floatRtsDowngraded: stats.floatRtsDowngraded,
        msaaDowngraded: stats.msaaDowngraded,
        shadersOptimized: stats.shadersOptimized,
        shadowPassesSkipped: stats.shadowPassesSkipped,
        finishesFlushed: stats.finishesFlushed,
        syncStallsSuppressed: stats.syncStallsSuppressed,
        preserveDbDisabled: stats.preserveDbDisabled,
        canvasUploadsCoalesced: stats.canvasUploadsCoalesced
      };
    }
  };
"#;
