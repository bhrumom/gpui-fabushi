//! Unified Scene Host, True Visual-Ready Handshake, Auto-Tour, Keyboard-Takeover, Preload
//! Self-Freeze, and Focus bridge JavaScript template (`window.__FABUSHI_SCENE_HOST__` and
//! `window.__fabushiSceneBridge`) injected before `</body>`.
//!
//! Assembled once via `OnceLock<String>` from core lifecycle/input/bridge controls here plus
//! tour-driver & zero-poll visual-ready detection in [`super::tour_bridge_ready_js`].

use std::sync::OnceLock;

use super::tour_bridge_ready_js::SCENE_HOST_BRIDGE_READY_JS;

/// Returns the assembled `<script>` body installing `window.__FABUSHI_SCENE_HOST__` and
/// `window.__fabushiSceneBridge`.
pub(super) fn scene_host_bridge_body() -> &'static str {
    static BODY: OnceLock<String> = OnceLock::new();
    BODY.get_or_init(|| {
        let mut out = String::with_capacity(
            SCENE_HOST_BRIDGE_CORE_JS.len() + SCENE_HOST_BRIDGE_READY_JS.len() + 48,
        );
        out.push_str("<script>\n(function() {\n");
        out.push_str(SCENE_HOST_BRIDGE_CORE_JS);
        out.push('\n');
        out.push_str(SCENE_HOST_BRIDGE_READY_JS);
        out.push_str("\n})();\n</script>");
        out
    })
    .as_str()
}

const SCENE_HOST_BRIDGE_CORE_JS: &str = r#"
  if (window.__FABUSHI_SCENE_HOST__ && !window.__FABUSHI_SCENE_HOST__.__isEarlyStub) return;
  const CFG = window.__FABUSHI_BRIDGE_CFG__ || {};
  const SLUG = String(CFG.slug || 'scene');
  const EVENTS_URL = String(CFG.eventsUrl || '');
  const AUTOPLAY_TOUR = !!CFG.autoplayTour;
  const TOUR_HINT = CFG.tourHint || null;
  const CAPABILITY = String(CFG.capability || 'interactive_3d');
  const IS_PASSIVE_CINEMA = CAPABILITY === 'passive_cinema';
  const IS_GAME = !!CFG.isPlayableGame || CAPABILITY === 'keyboard_game';
  const PRELOAD = !!CFG.preload;
  const SHIM = window.__FABUSHI_RUNTIME_SHIM__ || null;

  const rawNow = function() { return (SHIM && SHIM.nativePerfNow) ? SHIM.nativePerfNow() : Date.now(); };
  const rawSetTimeout = (SHIM && SHIM.nativeSetTimeout) || window.setTimeout.bind(window);
  const rawClearTimeout = (SHIM && SHIM.nativeClearTimeout) || window.clearTimeout.bind(window);
  const rawSetInterval = (SHIM && SHIM.nativeSetInterval) || window.setInterval.bind(window);
  const rawClearInterval = (SHIM && SHIM.nativeClearInterval) || window.clearInterval.bind(window);
  const rawRaf = (SHIM && SHIM.nativeRaf) || (typeof window.requestAnimationFrame === 'function' ? window.requestAnimationFrame.bind(window) : null);
  const rawCancelRaf = (SHIM && SHIM.nativeCancelRaf) || (typeof window.cancelAnimationFrame === 'function' ? window.cancelAnimationFrame.bind(window) : null);
  const bootOriginMs = (SHIM && typeof SHIM.getBootStartMs === 'function') ? SHIM.getBootStartMs() : rawNow();

  let interactionMode = IS_PASSIVE_CINEMA
    ? 'browse'
    : ((CFG.interactionMode === 'explore' || (IS_GAME && !AUTOPLAY_TOUR)) ? 'explore' : 'browse');
  let hostResumedFromPreload = !PRELOAD || !!(SHIM && typeof SHIM.isHostResumedFromPreload === 'function' && SHIM.isHostResumedFromPreload());
  let muted = (SHIM && typeof SHIM.isMuted === 'function') ? !!SHIM.isMuted() : !!(CFG.initialMuted || (PRELOAD && !hostResumedFromPreload));
  let suspended = !!(SHIM && typeof SHIM.isSuspendedState === 'function' && SHIM.isSuspendedState());
  let autoTourRequested = AUTOPLAY_TOUR;
  let hostOwnsScroll = false, swipeLockUntilMs = 0, isEvicting = false;
  let lastSwipeAt = 0, wheelAcc = 0, wheelTimer = null, touchY0 = null;
  let readyEmitted = false, firstFrameEmitted = false, visualReadyComplete = false;
  let visualWatchStarted = false, readyWatchGen = 0;
  let readyObserver = null, readyTransitionHandler = null, readyLoadHandler = null, readyRafId = null;
  let loaderDeadlineTimer = null, modFallbackTimer = null, readyPromiseTimer = null, safetyTimer = null;
  let errorCount = 0, tourInitialized = false, tourDriver = 'none', tourSupported = false;
  let tourState = (interactionMode === 'explore') ? 'interactive' : 'none';
  let tourDurationSecs = (TOUR_HINT && typeof TOUR_HINT.durationSecs === 'number' && TOUR_HINT.durationSecs > 0) ? TOUR_HINT.durationSecs : null;
  let tourElapsedSecs = 0, tourStartedAtMs = 0, userTookOver = false, lastTakeoverAt = 0;
  let tourMonitorTimer = null, tourProbeTimer = null, lastEmittedKey = '', lastEmittedStateKey = '', lastFpsEmitMs = 0;
  let preSuspendTourState = 'none', playBtnPaused = false, playBtnActivated = false;
  const tourLoops = !(TOUR_HINT && TOUR_HINT.loops === false);
  const stopsOnUserInput = !IS_PASSIVE_CINEMA && !(TOUR_HINT && TOUR_HINT.stopsOnUserInput === false);

  function isStillPreloading() { return PRELOAD && !hostResumedFromPreload; }
  function currentFps() { return SHIM && typeof SHIM.getRollingFps === 'function' ? SHIM.getRollingFps() : null; }
  function currentDpr() { return SHIM && typeof SHIM.getCurrentDpr === 'function' ? Math.round(SHIM.getCurrentDpr() * 100) / 100 : null; }
  function currentGovStats() { const g = window.__FABUSHI_WEBGL_GOVERNOR__; return (g && typeof g.getStats === 'function') ? g.getStats() : null; }
  function flushGovShadows() { const g = window.__FABUSHI_WEBGL_GOVERNOR__; if (g && typeof g.flushShadows === 'function') { try { g.flushShadows(); } catch (_) {} } }

  function applyShimActiveState(active) {
    if (!SHIM) return;
    if (active) {
      SHIM.setSuspendedState(false); SHIM.setDocumentHidden(false);
      SHIM.freezeRaf(false); SHIM.setTimersFrozen(false); SHIM.setMuted(muted);
      if (!muted) SHIM.resumeAllAudio();
    } else {
      SHIM.setSuspendedState(true); SHIM.setDocumentHidden(true);
      SHIM.freezeRaf(true); SHIM.setTimersFrozen(true); SHIM.suspendAllAudio();
    }
  }
  let lastAudioWakeMs = -1000;
  function wakeSceneAudioHooks() {
    if (muted || suspended || isStillPreloading()) return;
    const now = rawNow();
    if (now - lastAudioWakeMs < 150) return;
    lastAudioWakeMs = now;
    try {
      if (window.sound && typeof window.sound.start === 'function') window.sound.start();
      if (window.__sound && typeof window.__sound.start === 'function') window.__sound.start();
    } catch (_) {}
  }

  function postBridgeEvent(payload) {
    try {
      const mh = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fabushiScene;
      if (mh && typeof mh.postMessage === 'function') {
        mh.postMessage(JSON.stringify(payload));
        return;
      }
    } catch (_) {}
    if (!EVENTS_URL) return;
    try {
      fetch(EVENTS_URL, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload), keepalive: true
      }).catch(function() {});
    } catch (_) {}
  }
  function emit(kind, detail, extra) {
    postBridgeEvent(Object.assign({ slug: SLUG, kind: kind, detail: String(detail || '').slice(0, 512), capability: CAPABILITY }, extra || {}));
  }
  function emitError(message) {
    if (errorCount >= 5) return;
    errorCount += 1;
    emit('error', message || 'Unknown scene runtime error');
  }
  function govTelemetryFields(gs) {
    return {
      frame_ms: (gs && typeof gs.frameMs === 'number') ? gs.frameMs : null,
      drs_scale: (gs && typeof gs.drsScale === 'number') ? gs.drsScale : null,
      governor_active: !!(gs && gs.active)
    };
  }
  function signalReady(detail) {
    if (readyEmitted) return;
    readyEmitted = true;
    emit('ready', detail || 'live', Object.assign({ fps: currentFps(), dpr_scale: currentDpr(), capability: CAPABILITY }, govTelemetryFields(currentGovStats())));
    if (!isStillPreloading() && !suspended) focusStage();
  }
  function signalFirstFrameReady(reason) {
    if (firstFrameEmitted) return;
    firstFrameEmitted = true;
    visualReadyComplete = true;
    cleanupReadyWatch();
    const tag = String(reason || (isStillPreloading() ? 'preload' : 'live'));
    const bootMs = Math.max(0, Math.round(rawNow() - bootOriginMs));
    signalReady(tag);
    emit('first_frame_ready', tag, Object.assign({
      visualReady: true, reason: tag, bootMs: bootMs,
      fps: currentFps(), dpr_scale: currentDpr(), capability: CAPABILITY
    }, govTelemetryFields(currentGovStats())));
    if (isStillPreloading()) { suspendStage(); return; }
    if (suspended) return;
    applyShimActiveState(true); wakeSceneAudioHooks(); focusStage(); ensureTourAutoStarted();
  }
  function emitTourState(force) {
    const now = rawNow(), fps = currentFps(), dpr = currentDpr(), gs = currentGovStats();
    const frameMs = (gs && typeof gs.frameMs === 'number') ? gs.frameMs : null;
    const drsScale = (gs && typeof gs.drsScale === 'number') ? gs.drsScale : null;
    const govActive = !!(gs && gs.active);
    const fpsBucket = typeof fps === 'number' ? Math.round(fps / 5) * 5 : 0;
    const elapsedVal = (tourSupported && typeof tourElapsedSecs === 'number' && isFinite(tourElapsedSecs))
      ? Math.round(Math.max(0, tourElapsedSecs) * 10) / 10 : null;
    const durationVal = (typeof tourDurationSecs === 'number' && isFinite(tourDurationSecs) && tourDurationSecs > 0)
      ? Math.round(tourDurationSecs * 10) / 10 : null;
    const stateKey = String(tourSupported) + '|' + tourState + '|' + String(muted) + '|' + String(suspended) + '|' + String(dpr) + '|' + String(govActive);
    const fullKey = stateKey + '|' + String(fpsBucket);
    if (!force) {
      if (fullKey === lastEmittedKey) return;
      if (stateKey === lastEmittedStateKey && (now - lastFpsEmitMs) < 2500) return;
    }
    lastEmittedKey = fullKey; lastEmittedStateKey = stateKey; lastFpsEmitMs = now;
    postBridgeEvent({
      slug: SLUG, kind: 'tour_state_changed', detail: tourState,
      supported: !IS_PASSIVE_CINEMA && !!tourSupported, state: IS_PASSIVE_CINEMA ? 'none' : tourState,
      elapsed_secs: elapsedVal, duration_secs: durationVal, fps: fps, dpr_scale: dpr,
      frame_ms: frameMs, drs_scale: drsScale, governor_active: govActive, capability: CAPABILITY
    });
    try {
      window.dispatchEvent(new CustomEvent('fabushi:tour-state', {
        detail: {
          slug: SLUG, supported: !IS_PASSIVE_CINEMA && !!tourSupported, state: IS_PASSIVE_CINEMA ? 'none' : tourState,
          elapsedSecs: elapsedVal, durationSecs: durationVal, driver: tourDriver, fps: fps, dprScale: dpr,
          frameMs: frameMs, drsScale: drsScale, governorActive: govActive, governorStats: gs, capability: CAPABILITY
        }
      }));
    } catch (_) {}
  }
  function emitAutoTakeover(reason) { emit('interaction_auto_takeover', String(reason || 'canvas_input').slice(0, 128)); }
  function isEditableTarget(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || '').toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable;
  }
  function isUiButtonTarget(el) {
    if (!el || el.nodeType !== 1) return false;
    try { if (typeof el.closest === 'function') return !!el.closest('button,[role="button"],a,label'); } catch (_) {}
    return String(el.tagName || '').toLowerCase() === 'button';
  }
  function isSceneInExplore() { return interactionMode === 'explore'; }
  function focusStage() {
    if (isStillPreloading() || suspended) return;
    try { window.focus(); } catch (_) {}
    if (isEditableTarget(document.activeElement)) return;
    try {
      const canvas = document.querySelector('canvas');
      if (canvas) {
        if (!canvas.hasAttribute('tabindex')) canvas.setAttribute('tabindex', '0');
        if (!canvas.style.outline) canvas.style.outline = 'none';
        if (typeof canvas.focus === 'function') canvas.focus({ preventScroll: true });
      } else if (document.body && typeof document.body.focus === 'function') {
        if (!document.body.hasAttribute('tabindex')) document.body.setAttribute('tabindex', '-1');
        document.body.focus({ preventScroll: true });
      }
    } catch (_) {}
  }
  function triggerSwipe(dir) {
    const now = rawNow();
    if (now < swipeLockUntilMs || now - lastSwipeAt < 280) { wheelAcc = 0; return; }
    lastSwipeAt = now; wheelAcc = 0;
    emit(dir > 0 ? 'swipe_next' : 'swipe_prev', '');
  }
  function dispatchSceneCommand(command) {
    const detail = { command: command, mode: interactionMode, slug: SLUG };
    try { window.dispatchEvent(new CustomEvent('fabushi:scene-command', { detail: detail })); } catch (_) {}
    try { window.postMessage({ type: 'fabushi:scene-command', command: command, mode: interactionMode, slug: SLUG }, '*'); } catch (_) {}
  }
  function dispatchKeyEvent(type, key, code) {
    const evType = (type === 'keyup') ? 'keyup' : 'keydown';
    const init = { key: key, code: code || key, bubbles: true, cancelable: true };
    try { window.dispatchEvent(new KeyboardEvent(evType, init)); } catch (_) {}
    try {
      const target = (document.activeElement && document.activeElement !== document.body)
        ? document.activeElement : (document.querySelector('canvas') || document);
      if (target && target !== window) target.dispatchEvent(new KeyboardEvent(evType, init));
    } catch (_) {}
  }
  function dispatchSceneKey(key, code) {
    dispatchKeyEvent('keydown', key, code);
    rawSetTimeout(function() { dispatchKeyEvent('keyup', key, code); }, 24);
  }
  function parseHotkeySpec(raw) {
    const s = String(raw || 'KeyT').trim();
    if (!s) return { key: 't', code: 'KeyT' };
    if (/^Key([A-Za-z])$/.test(s)) { const c = s.slice(3).toLowerCase(); return { key: c, code: 'Key' + c.toUpperCase() }; }
    if (s.length === 1 && /[A-Za-z]/.test(s)) return { key: s.toLowerCase(), code: 'Key' + s.toUpperCase() };
    return { key: s, code: s };
  }
  function setMediaMuted(flag) {
    muted = !!flag;
    if (SHIM) SHIM.setMuted(muted);
    try { document.querySelectorAll('video,audio').forEach(function(m) { m.muted = muted; }); } catch (_) {}
    if (!muted) wakeSceneAudioHooks();
    emitTourState(false);
  }
  function clearPreloadFlag() {
    hostResumedFromPreload = true;
    if (SHIM && typeof SHIM.markHostResumedFromPreload === 'function') SHIM.markHostResumedFromPreload();
  }
  function setHostScrollOwnership(owned) {
    hostOwnsScroll = !!owned;
    if (hostOwnsScroll && wheelTimer !== null) { rawClearTimeout(wheelTimer); wheelTimer = null; wheelAcc = 0; }
  }
  function setSwipeLockUntil(ms) {
    const n = Number(ms);
    if (!isFinite(n) || n <= 0) { swipeLockUntilMs = 0; return; }
    wheelAcc = 0;
    if (wheelTimer !== null) { rawClearTimeout(wheelTimer); wheelTimer = null; }
    const now = rawNow();
    if (n >= 1e12) swipeLockUntilMs = now + Math.max(0, Math.min(10000, n - Date.now()));
    else if (n >= now) swipeLockUntilMs = Math.min(now + 10000, n);
    else swipeLockUntilMs = now + Math.min(10000, n);
  }
  function setEvicting(flag) { isEvicting = !!flag; }

  function suspendStage() {
    stopTourDriverProbe();
    stopTourMonitor();
    cleanupReadyWatch();
    if (wheelTimer !== null) { rawClearTimeout(wheelTimer); wheelTimer = null; wheelAcc = 0; }
    if (suspended) {
      applyShimActiveState(false);
      try { document.querySelectorAll('video,audio').forEach(function(m) { if (!m.paused) m.pause(); }); } catch (_) {}
      return;
    }
    suspended = true;
    preSuspendTourState = tourState;
    if (tourState === 'playing') invokeTourPause();
    applyShimActiveState(false);
    try { document.querySelectorAll('video,audio').forEach(function(m) { if (!m.paused) m.pause(); }); } catch (_) {}
  }
  function resumeStageView(opts) {
    clearPreloadFlag();
    isEvicting = false;
    if (opts && typeof opts === 'object') {
      if (typeof opts.muted === 'boolean') muted = opts.muted;
      if (typeof opts.autoTour === 'boolean') autoTourRequested = opts.autoTour;
    }
    const wasSuspended = suspended;
    suspended = false;
    if (wasSuspended && visualReadyComplete) {
      const g = window.__FABUSHI_WEBGL_GOVERNOR__;
      if (g && typeof g.markWarmResume === 'function') { try { g.markWarmResume(); } catch (_) {} }
    }
    applyShimActiveState(true);
    try {
      document.querySelectorAll('video,audio').forEach(function(m) { m.muted = muted; });
      const vid = document.querySelector('video');
      if (vid && autoTourRequested && vid.paused) vid.play().catch(function() {});
    } catch (_) {}
    wakeSceneAudioHooks();
    if (!firstFrameEmitted && !visualWatchStarted) startVisualReadyWatch();
    if (visualReadyComplete && !userTookOver) {
      const allowAuto = autoTourRequested && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false);
      if (allowAuto) {
        if (!tourInitialized || tourDriver === 'none' || tourDriver === 'pending' || tourState === 'none') ensureTourAutoStarted();
        else if (wasSuspended || preSuspendTourState === 'playing' || tourState === 'paused') invokeTourResume();
      } else {
        ensureTourMonitor();
      }
    } else if (visualReadyComplete) {
      ensureTourMonitor();
    }
    emitTourState(true); focusStage();
  }
  function restartStage() {
    flushGovShadows();
    const vid = document.querySelector('video');
    if (vid) { vid.currentTime = 0; vid.play().catch(function() {}); return; }
    if (tourSupported && !IS_GAME) { invokeTourStart(true); return; }
    if (window.__FABUSHI_TOUR__ && typeof window.__FABUSHI_TOUR__.start === 'function' && IS_GAME) {
      try { window.__FABUSHI_TOUR__.start(); } catch (_) {}
    }
    dispatchSceneKey('r', 'KeyR'); focusStage();
  }
  function releaseWebGlStage() {
    isEvicting = true;
    suspendStage();
    if (SHIM && typeof SHIM.loseWebGlContexts === 'function') SHIM.loseWebGlContexts();
  }

  window.addEventListener('error', function(e) {
    try {
      if (e && e.message) emitError(String(e.message) + (e.filename ? (' @ ' + e.filename + ':' + (e.lineno || 0)) : ''));
      else if (e && e.target && (e.target.src || e.target.href)) emitError('Failed to load ' + String(e.target.tagName || 'resource').toLowerCase() + ': ' + String(e.target.src || e.target.href));
    } catch (_) {}
  }, true);
  window.addEventListener('unhandledrejection', function(e) {
    try { const r = e && e.reason; emitError('Unhandled rejection: ' + (r && r.message ? r.message : String(r || 'Unhandled promise rejection'))); } catch (_) {}
  });
  window.addEventListener('webglcontextlost', function() {
    if (isEvicting) return;
    emitError('WebGL rendering context lost');
  }, true);

  window.addEventListener('wheel', function(e) {
    if (suspended || hostOwnsScroll) return;
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
    if (rawNow() < swipeLockUntilMs) {
      wheelAcc = 0;
      if (wheelTimer !== null) { rawClearTimeout(wheelTimer); wheelTimer = null; }
      return;
    }
    const dy = e.deltaMode === 1 ? e.deltaY * 32 : e.deltaY;
    if (Math.abs(dy) < 4) return;
    e.preventDefault(); e.stopPropagation();
    wheelAcc += dy;
    if (wheelTimer !== null) rawClearTimeout(wheelTimer);
    wheelTimer = rawSetTimeout(function() { wheelTimer = null; wheelAcc = 0; }, 180);
    if (Math.abs(wheelAcc) >= 64) triggerSwipe(wheelAcc > 0 ? 1 : -1);
  }, { passive: false, capture: true });
  window.addEventListener('touchstart', function(e) {
    if (hostOwnsScroll || (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME))) return;
    if (e.touches && e.touches.length) touchY0 = e.touches[0].clientY;
  }, { passive: true });
  window.addEventListener('touchend', function(e) {
    if (hostOwnsScroll || (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME))) return;
    if (touchY0 === null || !e.changedTouches || !e.changedTouches.length) return;
    const dy = touchY0 - e.changedTouches[0].clientY; touchY0 = null;
    if (Math.abs(dy) >= 52) triggerSwipe(dy > 0 ? 1 : -1);
  }, { passive: true });

  function isGameplayKey(e) {
    const c = e.code || '', k = e.key || '';
    return c === 'ArrowUp' || c === 'ArrowDown' || c === 'ArrowLeft' || c === 'ArrowRight'
      || k === 'ArrowUp' || k === 'ArrowDown' || k === 'ArrowLeft' || k === 'ArrowRight'
      || c === 'KeyW' || c === 'KeyA' || c === 'KeyS' || c === 'KeyD'
      || c === 'Space' || k === ' ' || c === 'Enter' || k === 'Enter'
      || c === 'ShiftLeft' || c === 'ShiftRight' || c === 'KeyZ' || c === 'Slash';
  }
  function isScrollPreventKey(e) {
    const c = e.code || '', k = e.key || '';
    return c === 'ArrowUp' || c === 'ArrowDown' || c === 'ArrowLeft' || c === 'ArrowRight'
      || k === 'ArrowUp' || k === 'ArrowDown' || k === 'ArrowLeft' || k === 'ArrowRight'
      || c === 'Space' || k === ' ';
  }
  window.addEventListener('keydown', function(e) {
    if (isEditableTarget(e.target)) return;
    const cmdMod = e.metaKey || e.ctrlKey;
    if (e.key === 'PageDown' || (!cmdMod && !e.altKey && e.key === ']') || (cmdMod && e.key === 'ArrowDown')) { e.preventDefault(); e.stopPropagation(); triggerSwipe(1); return; }
    if (e.key === 'PageUp' || (!cmdMod && !e.altKey && e.key === '[') || (cmdMod && e.key === 'ArrowUp')) { e.preventDefault(); e.stopPropagation(); triggerSwipe(-1); return; }
    if (cmdMod || e.altKey || IS_PASSIVE_CINEMA) return;
    if (isScrollPreventKey(e)) e.preventDefault();
    if (!isSceneInExplore() && stopsOnUserInput && tourState === 'playing' && isGameplayKey(e)) {
      const now = rawNow();
      if (now - lastTakeoverAt >= 80) { lastTakeoverAt = now; stopTourForTakeover('keyboard_input', true); }
    }
  }, true);

  function onStagePointerInput(e, reason) {
    if (!e || isEditableTarget(e.target) || IS_PASSIVE_CINEMA) return;
    focusStage();
    if (!visualReadyComplete || tourState !== 'playing' || isUiButtonTarget(e.target)) return;
    if (isSceneInExplore() || !stopsOnUserInput) return;
    const now = rawNow();
    if (now - lastTakeoverAt < 80) return;
    lastTakeoverAt = now;
    stopTourForTakeover(reason, true);
  }
  window.addEventListener('pointerdown', function(e) { onStagePointerInput(e, 'canvas_pointerdown'); }, true);
  window.addEventListener('mousedown', function(e) { onStagePointerInput(e, 'canvas_mousedown'); }, true);

  const hostApi = {
    focus: focusStage, suspend: suspendStage, suspendView: suspendStage,
    resumeView: resumeStageView, resume_view: resumeStageView,
    clearPreloadFlag: clearPreloadFlag,
    setHostScrollOwnership: setHostScrollOwnership,
    setSwipeLockUntil: setSwipeLockUntil,
    setEvicting: setEvicting,
    setMuted: setMediaMuted,
    setDprMode: function(mode) { if (SHIM && typeof SHIM.setDprMode === 'function') SHIM.setDprMode(mode); emitTourState(true); },
    restart: restartStage, replayTour: function() { invokeTourStart(true); }, releaseWebGl: releaseWebGlStage,
    interact: function() { stopTourForTakeover('host_command', false); }, dispatchKey: dispatchKeyEvent,
    setInteractionMode: function(nextMode) {
      if (IS_PASSIVE_CINEMA) return;
      interactionMode = (nextMode === 'explore') ? 'explore' : 'browse';
      emit('mode_changed', interactionMode);
      dispatchSceneCommand(interactionMode === 'explore' ? 'interact' : 'browse');
      if (interactionMode === 'explore') { if (tourState === 'playing') stopTourForTakeover('host_mode_explore', false); else focusStage(); }
    },
    getState: function() {
      const gs = currentGovStats();
      return {
        slug: SLUG, interactionMode: interactionMode, tourSupported: !IS_PASSIVE_CINEMA && tourSupported,
        tourState: IS_PASSIVE_CINEMA ? 'none' : tourState, driver: tourDriver, muted: muted, suspended: suspended,
        hostOwnsScroll: hostOwnsScroll, isEvicting: isEvicting,
        fps: currentFps(), dprMode: SHIM ? SHIM.getDprMode() : 'auto', dprScale: currentDpr(),
        frameMs: gs ? gs.frameMs : null, drsScale: gs ? gs.drsScale : null,
        governorActive: !!(gs && gs.active), governorStats: gs,
        firstFrameReady: firstFrameEmitted, visualReady: visualReadyComplete, capability: CAPABILITY
      };
    },
    command: function(rawCmd) {
      const cmd = String(rawCmd || '').toLowerCase();
      dispatchSceneCommand(cmd);
      const vid = document.querySelector('video');
      if (cmd === 'focus') focusStage();
      else if (cmd === 'tour_start') invokeTourStart(false);
      else if (cmd === 'tour_pause') invokeTourPause();
      else if (cmd === 'tour_resume') invokeTourResume();
      else if (cmd === 'tour_toggle') { if (tourState === 'playing') invokeTourPause(); else invokeTourResume(); }
      else if (cmd === 'tour_restart') invokeTourStart(true);
      else if (cmd === 'interact' || cmd === 'explore') stopTourForTakeover('host_command', false);
      else if (cmd === 'browse') { interactionMode = 'browse'; emit('mode_changed', 'browse'); }
      else if (cmd === 'mute') setMediaMuted(true);
      else if (cmd === 'unmute') setMediaMuted(false);
      else if (cmd === 'suspend') suspendStage();
      else if (cmd === 'resume_view') resumeStageView();
      else if (cmd === 'evict') releaseWebGlStage();
      else if (cmd === 'dpr_auto' || cmd === 'dpr_crisp' || cmd === 'dpr_turbo' || cmd === 'dpr_extreme') { if (SHIM) SHIM.setDprMode(cmd.slice(4)); emitTourState(true); }
      else if (cmd.startsWith('set_dpr:')) { if (SHIM) SHIM.setDprMode(cmd.slice(8)); emitTourState(true); }
      else if (cmd === 'pause') { if (vid) { vid.pause(); return; } if (tourSupported) { invokeTourPause(); } if (SHIM) SHIM.freezeRaf(true); if (!tourSupported) dispatchSceneKey(' ', 'Space'); }
      else if (cmd === 'resume' || cmd === 'play') { if (vid) { vid.play().catch(function() {}); return; } if (SHIM) SHIM.freezeRaf(false); if (tourSupported) { invokeTourResume(); return; } dispatchSceneKey(' ', 'Space'); }
      else if (cmd === 'toggle_pause') { if (vid) { if (vid.paused) vid.play().catch(function() {}); else vid.pause(); return; } if (tourSupported) { if (tourState === 'playing') { invokeTourPause(); if (SHIM) SHIM.freezeRaf(true); } else { if (SHIM) SHIM.freezeRaf(false); invokeTourResume(); } return; } if (SHIM) SHIM.freezeRaf(!SHIM.isRafFrozen()); dispatchSceneKey(' ', 'Space'); }
      else if (cmd === 'restart' || cmd === 'replay') restartStage();
      else if (cmd === 'gesture') dispatchSceneKey('g', 'KeyG');
    }
  };
  window.__FABUSHI_SCENE_HOST__ = hostApi;
  window.__fabushiSceneBridge = hostApi;
"#;
