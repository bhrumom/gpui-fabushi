//! Preload runtime shim (`window.__FABUSHI_RUNTIME_SHIM__`) injected immediately after `<head>`.
//!
//! Reads optional `window.__FABUSHI_SHIM_CFG__` (`{ muted, dprMode, preload }`) and provides:
//! - Early `<head>` command queue (`window.__FABUSHI_CMD_QUEUE__`) + stub `window.__FABUSHI_SCENE_HOST__`
//!   so host commands (`resumeView`, `suspend`, `setMuted`, `replayTour`, `releaseWebGl`) are never
//!   dropped while multi-megabyte HTML/module payloads are still parsing
//! - Crack-free `AudioContext` / `webkitAudioContext` hygiene: upgrades `latencyHint` to `'playback'`,
//!   routes `destination` through a per-context `masterGain` + soft `DynamicsCompressorNode` limiter,
//!   ramps gain smoothly (20–25ms) before suspend/after resume, and gates `AudioContext.prototype.resume()`
//!   so scenes & `visibilitychange` handlers cannot bypass mute/parked state
//! - Non-destructive `window.devicePixelRatio` capping (`auto` <= 1.25x, `turbo`/`extreme` 1.0x, `crisp` native)
//!   with zero mid-playback `resize` churn
//! - Deep WebGL2/Three.js Runtime Driver & Shader Governor (`window.__FABUSHI_WEBGL_GOVERNOR__`)
//!   injected immediately after the preload shim in `<head>` before any scene/Three.js script
//! - Virtualized `requestAnimationFrame` + `performance.now()` + parked-only timer freezing
//! - Honest post-ready FPS sampling & real frame-time feed to the WebGL2 Governor PID DRS loop
//! - Clean `document.hidden` / `visibilitychange` emulation & WebGL context eviction helper

use std::sync::OnceLock;

use super::webgl_governor_js::build_webgl_governor_script;

/// Returns the combined `<head>` preload shim + WebGL2/Three.js Governor script payload.
pub(super) fn runtime_preload_shim_with_governor() -> &'static str {
    static COMBINED: OnceLock<String> = OnceLock::new();
    COMBINED
        .get_or_init(|| {
            let gov = build_webgl_governor_script();
            let mut out = String::with_capacity(RUNTIME_PRELOAD_SHIM_BODY.len() + gov.len() + 2);
            out.push_str(RUNTIME_PRELOAD_SHIM_BODY);
            out.push('\n');
            out.push_str(gov);
            out
        })
        .as_str()
}

pub(super) const RUNTIME_PRELOAD_SHIM_BODY: &str = r#"<script>
(function() {
  if (window.__FABUSHI_RUNTIME_SHIM__) return;
  const cfg = window.__FABUSHI_SHIM_CFG__ || {};
  const nativePerfNow = typeof performance !== 'undefined' && typeof performance.now === 'function'
    ? performance.now.bind(performance)
    : function() { return Date.now(); };
  const nativeRaf = typeof window.requestAnimationFrame === 'function' ? window.requestAnimationFrame.bind(window) : null;
  const nativeCancelRaf = typeof window.cancelAnimationFrame === 'function' ? window.cancelAnimationFrame.bind(window) : null;
  const nativeSetTimeout = window.setTimeout.bind(window);
  const nativeClearTimeout = window.clearTimeout.bind(window);
  const nativeSetInterval = window.setInterval.bind(window);
  const nativeClearInterval = window.clearInterval.bind(window);
  const bootStartMs = nativePerfNow();

  const audioContexts = new Set();
  let muted = !!(cfg.muted || cfg.preload);
  let shimSuspended = false;
  let hostResumedFromPreload = !cfg.preload;
  let visualReadyMarked = false;
  let rafFrozen = false, rafFrozenAt = 0, rafFrozenOffset = 0, rafCount = 0;
  let pendingRafs = [], nextShimId = 1000001, paintedFrames = 0, postReadyFrames = 0;
  let lastFrameTs = -1, inRafDispatch = false, fencePollTimer = null;
  let postRafQueued = [], fenceDeferredRafs = [];
  const idMap = new Map();
  const frameWaiters = [];

  const nativeDpr = Math.max(1, Number(window.devicePixelRatio) || 1);
  const aotCfg = (cfg && cfg.aot && typeof cfg.aot === 'object') ? cfg.aot : null;
  const aotLoadScore = (aotCfg && typeof aotCfg.gpuLoadScore === 'number') ? aotCfg.gpuLoadScore : 0;
  function normalizeDprMode(raw) {
    const m = String(raw || 'auto').trim().toLowerCase();
    if (m === 'extreme' || m === 'drs' || m === 'max_fps' || m === 'maxfps') return 'extreme';
    if (m === 'turbo' || m === '1x' || m === 'fast') return 'turbo';
    if (m === 'crisp' || m === 'native' || m === '2x') return 'crisp';
    return 'auto';
  }
  const initialDprMode = normalizeDprMode(cfg.dprMode);
  let dprMode = initialDprMode;
  let currentDpr = computeEffectiveDpr();
  let fpsWindowStart = nativePerfNow(), fpsWindowFrames = 0, rollingFps = null, prevPaintedNow = 0;

  function computeEffectiveDpr() {
    if (dprMode === initialDprMode && aotCfg && typeof aotCfg.staticDprCap === 'number' && aotCfg.staticDprCap > 0) {
      return Math.min(nativeDpr, aotCfg.staticDprCap);
    }
    if (dprMode === 'crisp') return Math.min(nativeDpr, 2.0);
    if (dprMode === 'extreme') return Math.min(nativeDpr, aotLoadScore >= 88 ? 0.62 : (aotLoadScore >= 55 ? 0.72 : 0.9));
    if (dprMode === 'turbo') return Math.min(nativeDpr, aotLoadScore >= 88 ? 0.75 : (aotLoadScore >= 55 ? 0.85 : 1.0));
    if (aotLoadScore >= 88) return Math.min(nativeDpr, 0.88);
    if (aotLoadScore >= 55) return Math.min(nativeDpr, 1.0);
    if (aotCfg && aotLoadScore < 30) return Math.min(nativeDpr, 1.5);
    return Math.min(nativeDpr, 1.25);
  }
  function applyDprOverride(emitResize, forceResize) {
    const next = computeEffectiveDpr();
    const changed = Math.abs(next - currentDpr) > 0.01;
    currentDpr = next;
    try {
      Object.defineProperty(window, 'devicePixelRatio', {
        configurable: true,
        get: function() { return currentDpr; }
      });
    } catch (_) {}
    if ((changed || forceResize) && emitResize) {
      try { window.dispatchEvent(new Event('resize')); } catch (_) {}
    }
    return changed;
  }
  applyDprOverride(false, false);

  // Define document.hidden / visibilityState upfront as visible during prewarm boot so
  // setDocumentHidden(true) always transitions cleanly when parking after True Visual Ready.
  let hiddenOverride = false;
  let hiddenPropsDefined = false;
  function ensureHiddenProps() {
    if (hiddenPropsDefined) return;
    hiddenPropsDefined = true;
    try {
      Object.defineProperty(document, 'hidden', { configurable: true, get: function() { return hiddenOverride; } });
      Object.defineProperty(document, 'visibilityState', {
        configurable: true,
        get: function() { return hiddenOverride ? 'hidden' : 'visible'; }
      });
    } catch (_) {}
  }
  ensureHiddenProps();
  function setDocumentHidden(flag) {
    ensureHiddenProps();
    const next = !!flag;
    if (hiddenOverride === next) return;
    hiddenOverride = next;
    try { document.dispatchEvent(new Event('visibilitychange')); } catch (_) {}
  }

  // Crack-free WebAudio bus: upgrade latencyHint -> 'playback', route destination -> masterGain -> limiter,
  // ramp gain smoothly over 20-25ms, and gate AudioContext.prototype.resume() while muted or suspended.
  const NativeAudioNode = typeof AudioNode === 'function' ? AudioNode : null;
  const nativeConnect = NativeAudioNode && NativeAudioNode.prototype && typeof NativeAudioNode.prototype.connect === 'function'
    ? NativeAudioNode.prototype.connect : null;
  const nativeDisconnect = NativeAudioNode && NativeAudioNode.prototype && typeof NativeAudioNode.prototype.disconnect === 'function'
    ? NativeAudioNode.prototype.disconnect : null;

  if (nativeConnect) {
    try {
      NativeAudioNode.prototype.connect = function(dest) {
        if (dest && this && this.context && dest === this.context.__fabushiRealDest
          && this !== this.context.__fabushiMasterGain && this !== this.context.__fabushiLimiter) {
          const nextArgs = Array.prototype.slice.call(arguments);
          nextArgs[0] = this.context.__fabushiMasterGain;
          nativeConnect.apply(this, nextArgs);
          return dest;
        }
        return nativeConnect.apply(this, arguments);
      };
    } catch (_) {}
  }
  if (nativeDisconnect) {
    try {
      NativeAudioNode.prototype.disconnect = function(dest) {
        if (arguments.length >= 1 && dest && this && this.context && dest === this.context.__fabushiRealDest
          && this !== this.context.__fabushiMasterGain && this !== this.context.__fabushiLimiter) {
          const nextArgs = Array.prototype.slice.call(arguments);
          nextArgs[0] = this.context.__fabushiMasterGain;
          try { return nativeDisconnect.apply(this, nextArgs); } catch (_) {}
        }
        return nativeDisconnect.apply(this, arguments);
      };
    } catch (_) {}
  }

  function rampGain(ctx, target, durationSecs) {
    const gainNode = ctx && ctx.__fabushiMasterGain;
    if (!gainNode || !gainNode.gain) return;
    try {
      const g = gainNode.gain;
      const now = Number.isFinite(ctx.currentTime) ? ctx.currentTime : 0;
      const cur = Number.isFinite(g.value) ? Math.max(0.0001, g.value) : 0.0001;
      g.cancelScheduledValues(now);
      g.setValueAtTime(cur, now);
      g.linearRampToValueAtTime(target, now + durationSecs);
    } catch (_) {}
  }

  function nativeCtxResume(ctx) {
    const fn = ctx && ctx.__fabushiNativeResume;
    return typeof fn === 'function' ? fn.call(ctx) : Promise.resolve();
  }
  function nativeCtxSuspend(ctx) {
    const fn = ctx && ctx.__fabushiNativeSuspend;
    return typeof fn === 'function' ? fn.call(ctx) : Promise.resolve();
  }

  function smoothSuspendContext(ctx) {
    if (!ctx || ctx.state === 'closed') return;
    if (ctx.__fabushiSuspendTimer) {
      nativeClearTimeout(ctx.__fabushiSuspendTimer);
      ctx.__fabushiSuspendTimer = null;
    }
    if (ctx.state !== 'running') return;
    ctx.__fabushiWantsResume = true;
    rampGain(ctx, 0.0001, 0.02);
    ctx.__fabushiSuspendTimer = nativeSetTimeout(function() {
      ctx.__fabushiSuspendTimer = null;
      if ((muted || shimSuspended) && ctx.state === 'running') {
        try { nativeCtxSuspend(ctx).catch(function() {}); } catch (_) {}
      }
    }, 25);
  }

  function smoothResumeContext(ctx) {
    if (!ctx || ctx.state === 'closed' || muted || shimSuspended) return;
    if (ctx.__fabushiSuspendTimer) {
      nativeClearTimeout(ctx.__fabushiSuspendTimer);
      ctx.__fabushiSuspendTimer = null;
    }
    const doFadeIn = function() {
      if (muted || shimSuspended || ctx.state === 'closed') return;
      const gainNode = ctx.__fabushiMasterGain;
      if (gainNode && gainNode.gain) {
        try {
          const now = Number.isFinite(ctx.currentTime) ? ctx.currentTime : 0;
          const cur = Number.isFinite(gainNode.gain.value)
            ? Math.max(0.0001, Math.min(1.0, gainNode.gain.value)) : 0.0001;
          if (cur >= 0.99) return;
          gainNode.gain.cancelScheduledValues(now);
          gainNode.gain.setValueAtTime(cur, now);
          gainNode.gain.linearRampToValueAtTime(1.0, now + 0.025);
        } catch (_) {}
      }
    };
    if (ctx.state === 'suspended') {
      try {
        const p = nativeCtxResume(ctx);
        if (p && typeof p.then === 'function') p.then(doFadeIn, function() {});
        else doFadeIn();
      } catch (_) {}
    } else {
      doFadeIn();
    }
  }

  function installAudioBus(ctx) {
    if (!ctx || ctx.__fabushiMasterGain || !nativeConnect) return;
    try {
      const realDest = ctx.destination;
      const masterGain = ctx.createGain();
      let limiter = null;
      if (typeof ctx.createDynamicsCompressor === 'function') {
        limiter = ctx.createDynamicsCompressor();
        limiter.threshold.value = -1.5;
        limiter.knee.value = 6;
        limiter.ratio.value = 8;
        limiter.attack.value = 0.003;
        limiter.release.value = 0.12;
        nativeConnect.call(masterGain, limiter);
        nativeConnect.call(limiter, realDest);
      } else {
        nativeConnect.call(masterGain, realDest);
      }
      const startGain = (muted || shimSuspended) ? 0.0001 : 1.0;
      masterGain.gain.value = startGain;
      try { masterGain.gain.setValueAtTime(startGain, ctx.currentTime || 0); } catch (_) {}
      ctx.__fabushiRealDest = realDest;
      ctx.__fabushiMasterGain = masterGain;
      ctx.__fabushiLimiter = limiter;
      ctx.__fabushiSuspendTimer = null;
      ctx.__fabushiWantsResume = false;
    } catch (_) {}
  }

  function trackAudioContext(ctx) {
    if (!ctx) return;
    audioContexts.forEach(function(c) { if (c && c.state === 'closed') audioContexts.delete(c); });
    if (audioContexts.size < 16) audioContexts.add(ctx);
    installAudioBus(ctx);
    if (muted || shimSuspended) {
      ctx.__fabushiWantsResume = true;
      try { nativeCtxSuspend(ctx).catch(function() {}); } catch (_) {}
    }
  }

  function wrapAudioCtor(name) {
    const Native = window[name];
    if (typeof Native !== 'function') return;
    try {
      const proto = Native.prototype;
      const nativeRes = proto && typeof proto.resume === 'function' ? proto.resume : null;
      const nativeSus = proto && typeof proto.suspend === 'function' ? proto.suspend : null;
      const nativeClose = proto && typeof proto.close === 'function' ? proto.close : null;
      if (nativeRes && !proto.__fabushiResumeWrapped) {
        proto.__fabushiResumeWrapped = true;
        proto.resume = function() {
          if (this && audioContexts.has(this)) {
            if (muted || shimSuspended) {
              this.__fabushiWantsResume = true;
              return Promise.resolve();
            }
            if (this.__fabushiSuspendTimer) {
              nativeClearTimeout(this.__fabushiSuspendTimer);
              this.__fabushiSuspendTimer = null;
            }
            const self = this;
            const res = nativeRes.call(self);
            const fade = function() { if (!muted && !shimSuspended) rampGain(self, 1.0, 0.025); };
            if (res && typeof res.then === 'function') return res.then(function(v) { fade(); return v; });
            fade();
            return res;
          }
          return nativeRes.apply(this, arguments);
        };
      }
      if (nativeClose && !proto.__fabushiCloseWrapped) {
        proto.__fabushiCloseWrapped = true;
        proto.close = function() {
          if (this) {
            if (this.__fabushiSuspendTimer) {
              nativeClearTimeout(this.__fabushiSuspendTimer);
              this.__fabushiSuspendTimer = null;
            }
            audioContexts.delete(this);
          }
          return nativeClose.apply(this, arguments);
        };
      }
      const Wrapped = function(...args) {
        const nextArgs = args.slice();
        if (nextArgs.length === 0 || nextArgs[0] == null) {
          nextArgs[0] = { latencyHint: 'playback' };
        } else if (typeof nextArgs[0] === 'object') {
          const opts = Object.assign({}, nextArgs[0]);
          if (!opts.latencyHint || opts.latencyHint === 'interactive') opts.latencyHint = 'playback';
          nextArgs[0] = opts;
        }
        const inst = Reflect.construct(Native, nextArgs, new.target || Native);
        inst.__fabushiNativeResume = nativeRes;
        inst.__fabushiNativeSuspend = nativeSus;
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

  function suspendAllAudio() {
    audioContexts.forEach(function(ctx) { smoothSuspendContext(ctx); });
  }
  function resumeAllAudio() {
    if (muted || shimSuspended) return;
    audioContexts.forEach(function(ctx) {
      if (ctx && ctx.state !== 'closed' && (ctx.state === 'suspended' || ctx.__fabushiWantsResume)) {
        smoothResumeContext(ctx);
      }
    });
  }

  // Virtualized performance.now() synchronized with rAF freeze/resume.
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    try {
      performance.now = function() {
        const raw = rafFrozen ? rafFrozenAt : nativePerfNow();
        return Math.max(0, raw - rafFrozenOffset);
      };
    } catch (_) {}
  }

  // Parked-only timer deferral (NEVER blocks timers during boot or active playback).
  // Shim handles start at 1000001 so scene clearTimeout/clearInterval can NEVER alias native bridge timers.
  const SHIM_HANDLE_BASE = 1000000;
  let timersFrozen = false;
  let nextTimerHandle = SHIM_HANDLE_BASE + 1;
  const timeoutEntries = new Map();
  const deferredTimeouts = [];
  const intervalEntries = new Map();

  function invokeTimerTarget(fn, args) {
    if (typeof fn === 'function') fn.apply(window, args);
    else if (typeof fn === 'string') { try { (0, eval)(fn); } catch (_) {} }
  }
  function scheduleWrappedTimeout(handle, fn, delay, args) {
    const fireAt = nativePerfNow() + delay;
    const entry = { id: handle, fn: fn, delay: delay, remaining: delay, fireAt: fireAt, args: args, nativeId: 0, queued: false };
    timeoutEntries.set(handle, entry);
    const nativeId = nativeSetTimeout(function() {
      const cur = timeoutEntries.get(handle);
      if (!cur || cur.nativeId !== nativeId) return;
      if (timersFrozen) {
        cur.nativeId = 0;
        if (!cur.queued) {
          cur.remaining = 0;
          cur.queued = true;
          deferredTimeouts.push(cur);
        }
        return;
      }
      timeoutEntries.delete(handle);
      invokeTimerTarget(cur.fn, cur.args);
    }, delay);
    entry.nativeId = nativeId;
  }
  function startWrappedInterval(entry) {
    entry.nativeId = nativeSetInterval(function() {
      if (!intervalEntries.has(entry.id) || timersFrozen) return;
      invokeTimerTarget(entry.fn, entry.args);
    }, entry.delay);
  }
  function clearWrappedTimer(id, nativeClear) {
    const tEntry = timeoutEntries.get(id);
    if (tEntry) {
      timeoutEntries.delete(id);
      if (tEntry.nativeId) nativeClearTimeout(tEntry.nativeId);
      return;
    }
    const iEntry = intervalEntries.get(id);
    if (iEntry) {
      intervalEntries.delete(id);
      if (iEntry.nativeId) nativeClearInterval(iEntry.nativeId);
      return;
    }
    if (typeof id === 'number' && id > 0 && id < SHIM_HANDLE_BASE) nativeClear(id);
  }
  window.setTimeout = function(fn, delay) {
    const args = Array.prototype.slice.call(arguments, 2);
    const ms = Math.max(0, Number(delay) || 0);
    const handle = nextTimerHandle++;
    if (timersFrozen) {
      const entry = { id: handle, fn: fn, delay: ms, remaining: ms, fireAt: 0, args: args, nativeId: 0, queued: true };
      timeoutEntries.set(handle, entry);
      deferredTimeouts.push(entry);
      return handle;
    }
    scheduleWrappedTimeout(handle, fn, ms, args);
    return handle;
  };
  window.clearTimeout = function(id) { clearWrappedTimer(id, nativeClearTimeout); };
  window.setInterval = function(fn, delay) {
    const args = Array.prototype.slice.call(arguments, 2);
    const ms = Math.max(0, Number(delay) || 0);
    const handle = nextTimerHandle++;
    const entry = { id: handle, fn: fn, delay: ms, args: args, nativeId: 0 };
    intervalEntries.set(handle, entry);
    if (!timersFrozen) startWrappedInterval(entry);
    return handle;
  };
  window.clearInterval = function(id) { clearWrappedTimer(id, nativeClearInterval); };
  function setTimersFrozen(freeze) {
    const next = !!freeze;
    if (next === timersFrozen) return;
    timersFrozen = next;
    if (timersFrozen) {
      const now = nativePerfNow();
      timeoutEntries.forEach(function(entry) {
        if (!entry.queued && entry.nativeId) {
          nativeClearTimeout(entry.nativeId);
          entry.nativeId = 0;
          entry.remaining = Math.max(0, (entry.fireAt || now) - now);
          entry.queued = true;
          deferredTimeouts.push(entry);
        }
      });
      intervalEntries.forEach(function(entry) {
        if (entry.nativeId) {
          nativeClearInterval(entry.nativeId);
          entry.nativeId = 0;
        }
      });
    } else {
      const due = deferredTimeouts.splice(0, deferredTimeouts.length);
      for (let i = 0; i < due.length; i++) {
        const entry = due[i];
        if (timeoutEntries.has(entry.id) && entry.queued) {
          entry.queued = false;
          const rem = typeof entry.remaining === 'number' ? entry.remaining : entry.delay;
          scheduleWrappedTimeout(entry.id, entry.fn, Math.min(rem, 50), entry.args);
        }
      }
      intervalEntries.forEach(function(entry) {
        if (!entry.nativeId) startWrappedInterval(entry);
      });
    }
  }

  // Honest post-ready FPS & frame counter (deduplicated per vsync timestamp).
  function notifyFramePainted(ts) {
    const now = nativePerfNow();
    const sameVsync = typeof ts === 'number' && lastFrameTs >= 0 && Math.abs(ts - lastFrameTs) < 1.0;
    if (!sameVsync) {
      if (typeof ts === 'number') lastFrameTs = ts;
      const frameDt = prevPaintedNow > 0 ? (now - prevPaintedNow) : 0;
      prevPaintedNow = now;
      paintedFrames += 1;
      const gov = window.__FABUSHI_WEBGL_GOVERNOR__;
      if (gov && typeof gov.recordFrame === 'function') {
        try { gov.recordFrame(frameDt); } catch (_) {}
      }
      if (visualReadyMarked && !rafFrozen) {
        postReadyFrames += 1;
        fpsWindowFrames += 1;
        const dt = now - fpsWindowStart;
        if (dt >= 500) {
          rollingFps = Math.max(1, Math.min(240, Math.round((fpsWindowFrames * 1000) / dt)));
          fpsWindowFrames = 0;
          fpsWindowStart = now;
        }
      }
    }
    for (let i = frameWaiters.length - 1; i >= 0; i--) {
      const waiter = frameWaiters[i];
      const count = waiter.postReady ? postReadyFrames : paintedFrames;
      if (count >= waiter.target) {
        frameWaiters.splice(i, 1);
        try { waiter.cb(count); } catch (_) {}
      }
    }
  }

  function queueRafEntry(list, shimId, cb, queued) {
    list.push({ id: shimId, cb: cb });
    idMap.set(shimId, { queued: !!queued, deferred: !queued, nativeId: 0, cb: cb });
    return shimId;
  }
  function dispatchRafBatch(batch, toPending) {
    for (let i = 0; i < batch.length; i++) {
      if (!idMap.has(batch[i].id)) continue;
      if (toPending) queueRafEntry(pendingRafs, batch[i].id, batch[i].cb, true);
      else if (nativeRaf) scheduleShimRaf(batch[i].id, batch[i].cb);
    }
  }
  function clearFenceTimer() { if (fencePollTimer !== null) { nativeClearTimeout(fencePollTimer); fencePollTimer = null; } }
  function isGovFencePending() {
    const g = window.__FABUSHI_WEBGL_GOVERNOR__;
    if (g && typeof g.isGpuFencePending === 'function') { try { return !!g.isGpuFencePending(); } catch (_) {} }
    return false;
  }
  function drainFenceDeferredRafs() {
    clearFenceTimer();
    dispatchRafBatch(fenceDeferredRafs.splice(0, fenceDeferredRafs.length), rafFrozen);
  }
  function startFencePoll(attempt) {
    if (fencePollTimer !== null || rafFrozen || fenceDeferredRafs.length === 0) return;
    const step = attempt || 0;
    fencePollTimer = nativeSetTimeout(function() {
      fencePollTimer = null;
      if (rafFrozen || fenceDeferredRafs.length === 0) { if (rafFrozen) drainFenceDeferredRafs(); return; }
      if (isGovFencePending()) startFencePoll(step + 1); else drainFenceDeferredRafs();
    }, step < 2 ? 4 : 16);
  }
  function cancelFenceDeferral(moveToPending) {
    clearFenceTimer();
    const g = window.__FABUSHI_WEBGL_GOVERNOR__;
    if (g && typeof g.clearGpuFence === 'function') { try { g.clearGpuFence(); } catch (_) {} }
    dispatchRafBatch(fenceDeferredRafs.splice(0, fenceDeferredRafs.length).concat(postRafQueued.splice(0, postRafQueued.length)), moveToPending);
  }
  function flushPostRafQueue() {
    const batch = postRafQueued.splice(0, postRafQueued.length);
    if (rafFrozen) { dispatchRafBatch(batch, true); return; }
    const g = window.__FABUSHI_WEBGL_GOVERNOR__;
    let armed = false;
    if (g && typeof g.armGpuFenceAfterDraw === 'function') { try { armed = !!g.armGpuFenceAfterDraw(); } catch (_) {} }
    if (armed && isGovFencePending()) {
      for (let i = 0; i < batch.length; i++) { if (idMap.has(batch[i].id)) fenceDeferredRafs.push(batch[i]); }
      if (fenceDeferredRafs.length > 0) startFencePoll(0);
      return;
    }
    if (fenceDeferredRafs.length > 0) drainFenceDeferredRafs();
    dispatchRafBatch(batch, false);
  }

  function scheduleShimRaf(shimId, cb) {
    const entry = { queued: false, deferred: false, nativeId: 0, cb: cb };
    idMap.set(shimId, entry);
    const nativeId = nativeRaf(function(ts) {
      const cur = idMap.get(shimId);
      if (!cur || cur.nativeId !== nativeId) return;
      idMap.delete(shimId);
      if (rafFrozen) { queueRafEntry(pendingRafs, shimId, cb, true); return; }
      const gov = window.__FABUSHI_WEBGL_GOVERNOR__;
      if (gov && typeof gov.applyPendingDrsBeforeDraw === 'function') { try { gov.applyPendingDrsBeforeDraw(); } catch (_) {} }
      const prevDispatch = inRafDispatch;
      inRafDispatch = true;
      try { cb(Math.max(0, ts - rafFrozenOffset)); }
      finally { inRafDispatch = prevDispatch; notifyFramePainted(ts); if (!inRafDispatch) flushPostRafQueue(); }
    });
    entry.nativeId = nativeId;
  }
  if (nativeRaf && nativeCancelRaf) {
    window.requestAnimationFrame = function(cb) {
      rafCount += 1;
      const shimId = nextShimId++;
      if (rafFrozen) return queueRafEntry(pendingRafs, shimId, cb, true);
      if (inRafDispatch) return queueRafEntry(postRafQueued, shimId, cb, false);
      if (fencePollTimer !== null || isGovFencePending()) {
        queueRafEntry(fenceDeferredRafs, shimId, cb, false);
        startFencePoll(0);
        return shimId;
      }
      scheduleShimRaf(shimId, cb);
      return shimId;
    };
    window.cancelAnimationFrame = function(id) {
      const entry = idMap.get(id);
      if (!entry) { if (typeof id === 'number' && id > 0 && id < SHIM_HANDLE_BASE) nativeCancelRaf(id); return; }
      idMap.delete(id);
      if (entry.queued) pendingRafs = pendingRafs.filter(function(item) { return item.id !== id; });
      else if (entry.deferred) {
        postRafQueued = postRafQueued.filter(function(item) { return item.id !== id; });
        fenceDeferredRafs = fenceDeferredRafs.filter(function(item) { return item.id !== id; });
        if (fenceDeferredRafs.length === 0) clearFenceTimer();
      } else if (entry.nativeId) nativeCancelRaf(entry.nativeId);
    };
  }

  function freezeRaf(freeze) {
    const next = !!freeze;
    if (next === rafFrozen) return;
    prevPaintedNow = 0;
    const gov = window.__FABUSHI_WEBGL_GOVERNOR__;
    if (gov && typeof gov.resetTiming === 'function') { try { gov.resetTiming(); } catch (_) {} }
    if (next) {
      rafFrozen = true; rafFrozenAt = nativePerfNow(); rollingFps = null; fpsWindowFrames = 0;
      cancelFenceDeferral(true);
      idMap.forEach(function(entry, shimId) {
        if (!entry.queued && !entry.deferred && entry.nativeId) {
          if (nativeCancelRaf) nativeCancelRaf(entry.nativeId);
          entry.queued = true; entry.nativeId = 0;
          pendingRafs.push({ id: shimId, cb: entry.cb });
        }
      });
    } else {
      rafFrozenOffset += Math.max(0, nativePerfNow() - rafFrozenAt);
      rafFrozen = false; fpsWindowStart = nativePerfNow(); fpsWindowFrames = 0;
      dispatchRafBatch(pendingRafs.splice(0, pendingRafs.length), false);
    }
  }

  function loseWebGlContexts() {
    cancelFenceDeferral(rafFrozen);
    try {
      document.querySelectorAll('canvas').forEach(function(c) {
        const gl = c.getContext && (c.getContext('webgl2') || c.getContext('webgl'));
        const ext = gl && gl.getExtension && gl.getExtension('WEBGL_lose_context');
        if (ext && typeof ext.loseContext === 'function') ext.loseContext();
      });
    } catch (_) {}
  }

  function setMuted(flag) {
    muted = !!flag;
    if (muted) suspendAllAudio();
    else if (!shimSuspended) resumeAllAudio();
  }

  window.__FABUSHI_RUNTIME_SHIM__ = {
    suspendAllAudio: suspendAllAudio,
    resumeAllAudio: resumeAllAudio,
    setMuted: setMuted,
    isMuted: function() { return muted; },
    setSuspendedState: function(flag) { shimSuspended = !!flag; },
    isSuspendedState: function() { return shimSuspended; },
    freezeRaf: freezeRaf,
    isRafFrozen: function() { return rafFrozen; },
    setTimersFrozen: setTimersFrozen,
    areTimersFrozen: function() { return timersFrozen; },
    hasActiveRaf: function() { return rafCount > 2; },
    nativeRaf: nativeRaf,
    nativeCancelRaf: nativeCancelRaf,
    nativePerfNow: nativePerfNow,
    nativeSetTimeout: nativeSetTimeout,
    nativeClearTimeout: nativeClearTimeout,
    nativeSetInterval: nativeSetInterval,
    nativeClearInterval: nativeClearInterval,
    getBootStartMs: function() { return bootStartMs; },
    isHostResumedFromPreload: function() { return hostResumedFromPreload; },
    markHostResumedFromPreload: function() { hostResumedFromPreload = true; },
    markVisualReady: function() {
      if (visualReadyMarked) return;
      visualReadyMarked = true;
      postReadyFrames = 0;
      fpsWindowStart = nativePerfNow();
      fpsWindowFrames = 0;
      rollingFps = null;
    },
    isVisualReadyMarked: function() { return visualReadyMarked; },
    setDprMode: function(mode) {
      const prevMode = dprMode;
      dprMode = normalizeDprMode(mode);
      const gov = window.__FABUSHI_WEBGL_GOVERNOR__;
      if (gov && typeof gov.setMode === 'function') { try { gov.setMode(dprMode); } catch (_) {} }
      if (fencePollTimer !== null) cancelFenceDeferral(rafFrozen);
      applyDprOverride(true, prevMode !== dprMode);
    },
    getDprMode: function() { return dprMode; },
    getNativeDpr: function() { return nativeDpr; },
    getCurrentDpr: function() { return currentDpr; },
    getRollingFps: function() { return (visualReadyMarked && !rafFrozen) ? rollingFps : null; },
    getPaintedFrames: function() { return paintedFrames; },
    getPostReadyFrames: function() { return postReadyFrames; },
    onFramesPainted: function(targetCount, cb, postReadyOnly) {
      const postReady = !!postReadyOnly;
      const cur = postReady ? postReadyFrames : paintedFrames;
      if (cur >= targetCount) { try { cb(cur); } catch (_) {} return; }
      frameWaiters.push({ target: targetCount, cb: cb, postReady: postReady });
    },
    setDocumentHidden: setDocumentHidden,
    loseWebGlContexts: loseWebGlContexts
  };

  // Early <head> command queue & urgent-state stub so host calls before </body> are NEVER lost.
  const queue = window.__FABUSHI_CMD_QUEUE__ = Array.isArray(window.__FABUSHI_CMD_QUEUE__)
    ? window.__FABUSHI_CMD_QUEUE__ : [];
  function enqueue(method, args) {
    if (queue.length < 64) queue.push({ method: method, args: args || [] });
  }
  if (!window.__FABUSHI_SCENE_HOST__) {
    const earlyResume = function(opts) {
      hostResumedFromPreload = true;
      shimSuspended = false;
      if (opts && typeof opts === 'object' && typeof opts.muted === 'boolean') setMuted(opts.muted);
      setDocumentHidden(false);
      freezeRaf(false);
      setTimersFrozen(false);
      if (!muted) resumeAllAudio();
      enqueue('resumeView', [opts]);
    };
    const earlySuspend = function() {
      shimSuspended = true;
      setDocumentHidden(true);
      freezeRaf(true);
      setTimersFrozen(true);
      suspendAllAudio();
      enqueue('suspend', []);
    };
    const earlyRelease = function() {
      shimSuspended = true;
      setDocumentHidden(true);
      freezeRaf(true);
      setTimersFrozen(true);
      suspendAllAudio();
      loseWebGlContexts();
      enqueue('releaseWebGl', []);
    };
    window.__FABUSHI_SCENE_HOST__ = {
      __isEarlyStub: true,
      resumeView: earlyResume,
      resume_view: earlyResume,
      suspend: earlySuspend,
      suspendView: earlySuspend,
      clearPreloadFlag: function() { hostResumedFromPreload = true; enqueue('clearPreloadFlag', []); },
      setHostScrollOwnership: function(owned) { enqueue('setHostScrollOwnership', [!!owned]); },
      setSwipeLockUntil: function(ms) { enqueue('setSwipeLockUntil', [ms]); },
      setEvicting: function(flag) { enqueue('setEvicting', [!!flag]); },
      setMuted: function(m) { setMuted(!!m); enqueue('setMuted', [!!m]); },
      setDprMode: function(mode) { window.__FABUSHI_RUNTIME_SHIM__.setDprMode(mode); enqueue('setDprMode', [mode]); },
      replayTour: function() { enqueue('replayTour', []); },
      restart: function() { enqueue('restart', []); },
      releaseWebGl: earlyRelease,
      focus: function() { enqueue('focus', []); },
      interact: function() { enqueue('interact', []); },
      setInteractionMode: function(mode) { enqueue('setInteractionMode', [mode]); },
      dispatchKey: function(t, k, c) { enqueue('dispatchKey', [t, k, c]); },
      command: function(rawCmd) {
        const c = String(rawCmd || '').toLowerCase();
        if (c === 'suspend') { earlySuspend(); return; }
        if (c === 'resume_view') { earlyResume(); return; }
        if (c === 'mute') { setMuted(true); enqueue('setMuted', [true]); return; }
        if (c === 'unmute') { setMuted(false); enqueue('setMuted', [false]); return; }
        if (c === 'evict') { earlyRelease(); return; }
        enqueue('command', [rawCmd]);
      },
      getState: function() {
        return {
          slug: 'booting', earlyStub: true, muted: muted, suspended: shimSuspended,
          fps: null, dprMode: dprMode, dprScale: currentDpr, firstFrameReady: false
        };
      }
    };
    window.__fabushiSceneBridge = window.__FABUSHI_SCENE_HOST__;
  }
})();
</script>"#;
