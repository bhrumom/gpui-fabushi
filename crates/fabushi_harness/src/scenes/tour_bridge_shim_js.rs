//! Preload runtime shim (`window.__FABUSHI_RUNTIME_SHIM__`) injected immediately after `<head>`.
//!
//! Reads optional `window.__FABUSHI_SHIM_CFG__` (`{ muted, dprMode, preload }`) and provides:
//! - Pre-boot `AudioContext` / `webkitAudioContext` tracking & mute suppression (zero audio pop)
//! - Adaptive `window.devicePixelRatio` capping (`auto` 1.5x -> 1.0x on <45fps, `turbo` 1.0x, `crisp` native)
//! - Virtualized `requestAnimationFrame` + `performance.now()` freeze/resume (zero `THREE.Clock` jump)
//! - Painted frame counting for `first_frame_ready` pre-warm handshakes
//! - Clean `document.hidden` / `visibilitychange` emulation & WebGL context eviction helper

pub(super) const RUNTIME_PRELOAD_SHIM_BODY: &str = r#"<script>
(function() {
  if (window.__FABUSHI_RUNTIME_SHIM__) return;
  const cfg = window.__FABUSHI_SHIM_CFG__ || {};
  const nativePerfNow = typeof performance !== 'undefined' && typeof performance.now === 'function'
    ? performance.now.bind(performance)
    : function() { return Date.now(); };
  const audioContexts = new Set();
  let muted = !!(cfg.muted || cfg.preload);
  let rafFrozen = false, rafFrozenAt = 0, rafFrozenOffset = 0, rafCount = 0;
  let pendingRafs = [], nextShimId = 1, paintedFrames = 0;
  const idMap = new Map();
  const frameWaiters = [];

  const nativeDpr = Math.max(1, Number(window.devicePixelRatio) || 1);
  let dprMode = (cfg.dprMode === 'turbo' || cfg.dprMode === 'crisp') ? cfg.dprMode : 'auto';
  let autoSteppedDown = false;
  let currentDpr = computeEffectiveDpr();
  let fpsWindowStart = nativePerfNow(), fpsWindowFrames = 0, rollingFps = 60, lowFpsSince = 0;
  let hiddenOverride = !!cfg.preload;

  function computeEffectiveDpr() {
    if (dprMode === 'turbo') return 1;
    if (dprMode === 'crisp') return nativeDpr;
    if (autoSteppedDown) return 1;
    return Math.min(nativeDpr, 1.5);
  }
  function applyDprOverride(emitResize) {
    const next = computeEffectiveDpr();
    const changed = Math.abs(next - currentDpr) > 0.01;
    currentDpr = next;
    try {
      Object.defineProperty(window, 'devicePixelRatio', {
        configurable: true,
        get: function() { return currentDpr; }
      });
    } catch (_) {}
    if (changed && emitResize) {
      try { window.dispatchEvent(new Event('resize')); } catch (_) {}
    }
    return changed;
  }
  applyDprOverride(false);

  function setDocumentHidden(flag) {
    const next = !!flag;
    if (hiddenOverride === next) return;
    hiddenOverride = next;
    try {
      Object.defineProperty(document, 'hidden', { configurable: true, get: function() { return hiddenOverride; } });
      Object.defineProperty(document, 'visibilityState', {
        configurable: true,
        get: function() { return hiddenOverride ? 'hidden' : 'visible'; }
      });
      document.dispatchEvent(new Event('visibilitychange'));
    } catch (_) {}
  }

  function trackAudioContext(ctx) {
    if (!ctx) return;
    audioContexts.forEach(function(c) { if (c && c.state === 'closed') audioContexts.delete(c); });
    if (audioContexts.size < 16) audioContexts.add(ctx);
    if (muted && typeof ctx.suspend === 'function') {
      try { ctx.suspend().catch(function() {}); } catch (_) {}
    }
  }
  function wrapAudioCtor(name) {
    const Native = window[name];
    if (typeof Native !== 'function') return;
    try {
      const Wrapped = function(...args) {
        const inst = Reflect.construct(Native, args, new.target || Native);
        trackAudioContext(inst);
        return inst;
      };
      Wrapped.prototype = Native.prototype;
      Object.setPrototypeOf(Wrapped, Native);
      window[name] = Wrapped;
    } catch (_) {}
  }
  wrapAudioCtor('AudioContext');
  wrapAudioCtor('webkitAudioContext');

  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    try {
      performance.now = function() {
        const raw = rafFrozen ? rafFrozenAt : nativePerfNow();
        return Math.max(0, raw - rafFrozenOffset);
      };
    } catch (_) {}
  }

  function notifyFramePainted() {
    paintedFrames += 1;
    const now = nativePerfNow();
    fpsWindowFrames += 1;
    const dt = now - fpsWindowStart;
    if (dt >= 500) {
      rollingFps = Math.max(1, Math.min(240, Math.round((fpsWindowFrames * 1000) / dt)));
      fpsWindowFrames = 0;
      fpsWindowStart = now;
      if (!rafFrozen && dprMode === 'auto' && !autoSteppedDown && currentDpr > 1.01) {
        if (rollingFps < 45) {
          if (lowFpsSince === 0) lowFpsSince = now;
          else if (now - lowFpsSince >= 1500) {
            autoSteppedDown = true;
            applyDprOverride(true);
          }
        } else {
          lowFpsSince = 0;
        }
      }
    }
    for (let i = frameWaiters.length - 1; i >= 0; i--) {
      if (paintedFrames >= frameWaiters[i].target) {
        const cb = frameWaiters[i].cb;
        frameWaiters.splice(i, 1);
        try { cb(paintedFrames); } catch (_) {}
      }
    }
  }

  const nativeRaf = typeof window.requestAnimationFrame === 'function' ? window.requestAnimationFrame.bind(window) : null;
  const nativeCancelRaf = typeof window.cancelAnimationFrame === 'function' ? window.cancelAnimationFrame.bind(window) : null;
  function scheduleShimRaf(shimId, cb) {
    const nativeId = nativeRaf(function(ts) {
      idMap.delete(shimId);
      if (rafFrozen) {
        pendingRafs.push({ id: shimId, cb: cb });
        idMap.set(shimId, { queued: true, nativeId: 0 });
        return;
      }
      try { cb(Math.max(0, ts - rafFrozenOffset)); }
      finally { notifyFramePainted(); }
    });
    idMap.set(shimId, { queued: false, nativeId: nativeId });
  }
  if (nativeRaf && nativeCancelRaf) {
    window.requestAnimationFrame = function(cb) {
      rafCount += 1;
      const shimId = nextShimId++;
      if (rafFrozen) {
        pendingRafs.push({ id: shimId, cb: cb });
        idMap.set(shimId, { queued: true, nativeId: 0 });
        return shimId;
      }
      scheduleShimRaf(shimId, cb);
      return shimId;
    };
    window.cancelAnimationFrame = function(id) {
      const entry = idMap.get(id);
      if (!entry) { nativeCancelRaf(id); return; }
      idMap.delete(id);
      if (entry.queued) pendingRafs = pendingRafs.filter(function(item) { return item.id !== id; });
      else nativeCancelRaf(entry.nativeId);
    };
  }
  function suspendAllAudio() {
    audioContexts.forEach(function(ctx) {
      if (ctx && ctx.state === 'running' && typeof ctx.suspend === 'function') {
        try { ctx.suspend().catch(function() {}); } catch (_) {}
      }
    });
  }
  function resumeAllAudio() {
    if (muted) return;
    audioContexts.forEach(function(ctx) {
      if (ctx && ctx.state === 'suspended' && typeof ctx.resume === 'function') {
        try { ctx.resume().catch(function() {}); } catch (_) {}
      }
    });
  }
  function freezeRaf(freeze) {
    const next = !!freeze;
    if (next === rafFrozen) return;
    if (next) {
      rafFrozen = true;
      rafFrozenAt = nativePerfNow();
      lowFpsSince = 0;
    } else {
      rafFrozenOffset += Math.max(0, nativePerfNow() - rafFrozenAt);
      rafFrozen = false;
      fpsWindowStart = nativePerfNow();
      fpsWindowFrames = 0;
      lowFpsSince = 0;
      const batch = pendingRafs.splice(0, pendingRafs.length);
      if (nativeRaf) {
        for (let i = 0; i < batch.length; i++) {
          if (idMap.has(batch[i].id)) scheduleShimRaf(batch[i].id, batch[i].cb);
        }
      }
    }
  }
  function loseWebGlContexts() {
    try {
      document.querySelectorAll('canvas').forEach(function(c) {
        const gl = c.getContext && (c.getContext('webgl2') || c.getContext('webgl'));
        const ext = gl && gl.getExtension && gl.getExtension('WEBGL_lose_context');
        if (ext && typeof ext.loseContext === 'function') ext.loseContext();
      });
    } catch (_) {}
  }

  window.__FABUSHI_RUNTIME_SHIM__ = {
    suspendAllAudio: suspendAllAudio,
    resumeAllAudio: resumeAllAudio,
    setMuted: function(flag) { muted = !!flag; if (muted) suspendAllAudio(); else resumeAllAudio(); },
    isMuted: function() { return muted; },
    freezeRaf: freezeRaf,
    isRafFrozen: function() { return rafFrozen; },
    hasActiveRaf: function() { return rafCount > 2; },
    nativeRaf: nativeRaf,
    nativePerfNow: nativePerfNow,
    setDprMode: function(mode) {
      const m = String(mode || 'auto').toLowerCase();
      dprMode = (m === 'turbo' || m === 'crisp') ? m : 'auto';
      autoSteppedDown = false;
      lowFpsSince = 0;
      applyDprOverride(true);
    },
    getDprMode: function() { return dprMode; },
    getCurrentDpr: function() { return currentDpr; },
    getRollingFps: function() { return rollingFps; },
    getPaintedFrames: function() { return paintedFrames; },
    onFramesPainted: function(targetCount, cb) {
      if (paintedFrames >= targetCount) { try { cb(paintedFrames); } catch (_) {} return; }
      frameWaiters.push({ target: targetCount, cb: cb });
    },
    setDocumentHidden: setDocumentHidden,
    loseWebGlContexts: loseWebGlContexts
  };
})();
</script>"#;
