//! Unified Scene Host, True Visual-Ready Handshake, Auto-Tour, Keyboard-Takeover, Preload
//! Self-Freeze, and Focus bridge JavaScript template (`window.__FABUSHI_SCENE_HOST__`) injected
//! before `</body>`.
//!
//! Reads `window.__FABUSHI_BRIDGE_CFG__` emitted right before it by [`super::tour_bridge`] and
//! drains any early commands queued in `window.__FABUSHI_CMD_QUEUE__` by the `<head>` shim.

pub(super) const SCENE_HOST_BRIDGE_BODY: &str = r#"<script>
(function() {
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
  const bootOriginMs = (SHIM && typeof SHIM.getBootStartMs === 'function') ? SHIM.getBootStartMs() : rawNow();

  let interactionMode = IS_PASSIVE_CINEMA
    ? 'browse'
    : ((CFG.interactionMode === 'explore' || (IS_GAME && !AUTOPLAY_TOUR)) ? 'explore' : 'browse');
  let hostResumedFromPreload = !PRELOAD || !!(SHIM && typeof SHIM.isHostResumedFromPreload === 'function' && SHIM.isHostResumedFromPreload());
  let muted = (SHIM && typeof SHIM.isMuted === 'function') ? !!SHIM.isMuted() : !!(CFG.initialMuted || (PRELOAD && !hostResumedFromPreload));
  let suspended = !!(SHIM && typeof SHIM.isSuspendedState === 'function' && SHIM.isSuspendedState());
  let autoTourRequested = AUTOPLAY_TOUR;
  let lastSwipeAt = 0, wheelAcc = 0, wheelTimer = null, touchY0 = null;
  let readyEmitted = false, firstFrameEmitted = false, visualReadyComplete = false;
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
    if (now - lastSwipeAt < 280) return;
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
  function isButtonActionable(el) {
    if (!el || !el.isConnected || typeof el.click !== 'function') return false;
    if (el.disabled || el.hidden || el.hasAttribute('disabled') || el.hasAttribute('hidden')) return false;
    try {
      const st = window.getComputedStyle(el);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.pointerEvents === 'none') return false;
      const op = parseFloat(st.opacity);
      if (isFinite(op) && op <= 0.05) return false;
      const r = el.getBoundingClientRect();
      return r.width > 0 && r.height > 0;
    } catch (_) { return true; }
  }
  function isPlayButtonCurrentlyPlaying(el) {
    if (!el) return false;
    try {
      if ((el.classList && el.classList.contains('playing')) || el.getAttribute('aria-pressed') === 'true') return true;
      const label = (String(el.textContent || '') + ' ' + String(el.getAttribute('aria-label') || '') + ' ' + String(el.getAttribute('title') || '')).toLowerCase();
      if (/(pause|stop|暂停|停止|⏸|❚❚)/.test(label) && !/(play|start|播放|▶)/.test(label)) return true;
    } catch (_) {}
    return false;
  }
  function findFirstActionableElement(selectors) {
    for (let i = 0; i < selectors.length; i++) {
      const sel = String(selectors[i] || '').trim();
      if (!sel) continue;
      try {
        const list = document.querySelectorAll(sel);
        for (let j = 0; j < list.length; j++) { if (isButtonActionable(list[j])) return list[j]; }
      } catch (_) {}
    }
    return null;
  }
  function findTriggerButton() {
    const list = [];
    if (TOUR_HINT && TOUR_HINT.triggerSelector) list.push(TOUR_HINT.triggerSelector);
    list.push('[data-tour-start]', '#launch', '#play', '#m-film');
    return findFirstActionableElement(list);
  }
  function findPauseButton() {
    const list = [];
    if (TOUR_HINT && TOUR_HINT.pauseSelector) list.push(TOUR_HINT.pauseSelector);
    list.push('[data-tour-pause]', '#bPause', '#toggle');
    return findFirstActionableElement(list);
  }
  function setMediaMuted(flag) {
    muted = !!flag;
    if (SHIM) SHIM.setMuted(muted);
    try { document.querySelectorAll('video,audio').forEach(function(m) { m.muted = muted; }); } catch (_) {}
    if (!muted) wakeSceneAudioHooks();
    emitTourState(false);
  }
  function getDirectorHandle() {
    if (window.director && typeof window.director.startTour === 'function') return window.director;
    if (window.__controls && typeof window.__controls.startTour === 'function') return window.__controls;
    return null;
  }
  function detectTourDriver() {
    const hintMode = (TOUR_HINT && TOUR_HINT.mode) ? String(TOUR_HINT.mode).toLowerCase() : '';
    if (hintMode === 'none' || (TOUR_HINT && TOUR_HINT.supported === false)) { tourDriver = 'none'; tourSupported = false; return 'none'; }
    if (window.__FABUSHI_TOUR__ && typeof window.__FABUSHI_TOUR__.start === 'function') {
      tourDriver = 'fabushi_tour'; tourSupported = true;
      if (typeof window.__FABUSHI_TOUR__.duration === 'number' && window.__FABUSHI_TOUR__.duration > 0) tourDurationSecs = window.__FABUSHI_TOUR__.duration;
      return tourDriver;
    }
    if (hintMode === 'custom_hook') { tourDriver = 'pending'; tourSupported = true; return 'pending'; }
    if (getDirectorHandle()) {
      tourDriver = 'director'; tourSupported = true;
      if (!tourDurationSecs) tourDurationSecs = (typeof window.FLIGHT_SECONDS === 'number' && window.FLIGHT_SECONDS > 0) ? window.FLIGHT_SECONDS : 100;
      return tourDriver;
    }
    if (hintMode === 'director_api') { tourDriver = 'pending'; tourSupported = true; return 'pending'; }
    // Honor explicit hotkey mode BEFORE generic trigger buttons (fixes every-hour-at-once #play hijack).
    if (hintMode === 'hotkey') { tourDriver = 'hotkey'; tourSupported = true; if (!tourDurationSecs) tourDurationSecs = 60; return tourDriver; }
    if (hintMode === 'play_button') {
      const btn = findTriggerButton();
      if (btn) { tourDriver = 'play_button'; tourSupported = true; return tourDriver; }
      if (window.live && typeof window.live.perform === 'function') { tourDriver = 'live_api'; tourSupported = true; return tourDriver; }
      tourDriver = 'pending'; tourSupported = true; return 'pending';
    }
    if (hintMode === 'auto_loop') { tourDriver = 'auto_loop'; tourSupported = true; return tourDriver; }
    const triggerBtn = findTriggerButton();
    if (triggerBtn || (window.live && typeof window.live.perform === 'function')) {
      tourDriver = triggerBtn ? 'play_button' : 'live_api'; tourSupported = true; return tourDriver;
    }
    if ((TOUR_HINT && TOUR_HINT.hotkey) || (!TOUR_HINT && typeof window.renderAt === 'function')) {
      tourDriver = 'hotkey'; tourSupported = true; if (!tourDurationSecs) tourDurationSecs = 60; return tourDriver;
    }
    if (autoTourRequested && document.querySelector('canvas') && (typeof window.renderAt === 'function' || (SHIM && SHIM.hasActiveRaf()))) {
      tourDriver = 'auto_loop'; tourSupported = true; return tourDriver;
    }
    tourDriver = 'none'; tourSupported = false; return 'none';
  }
  function clickPlayTriggerSafely(isRestart) {
    if (isRestart && window.live && typeof window.live.perform === 'function') { window.live.perform('replay'); playBtnActivated = true; return true; }
    const b = findTriggerButton();
    if (b) {
      if (!isRestart && (playBtnActivated || isPlayButtonCurrentlyPlaying(b))) { playBtnActivated = true; return true; }
      b.click(); playBtnActivated = true; return true;
    }
    if (window.live && typeof window.live.perform === 'function') { window.live.perform('replay'); playBtnActivated = true; return true; }
    return false;
  }
  function invokeTourStart(isRestart) {
    if (isStillPreloading() || suspended) return;
    if (!tourSupported || tourDriver === 'none' || tourDriver === 'pending') detectTourDriver();
    if (!tourSupported || tourDriver === 'none') { tourState = isSceneInExplore() ? 'interactive' : 'none'; emitTourState(true); return; }
    if (tourDriver === 'pending') { scheduleTourDriverProbe(); return; }
    applyShimActiveState(true);
    userTookOver = false; playBtnPaused = false; interactionMode = 'browse';
    emit('mode_changed', 'browse');
    tourStartedAtMs = rawNow();
    if (isRestart) tourElapsedSecs = 0;
    try {
      const dir = getDirectorHandle();
      if (tourDriver === 'fabushi_tour') {
        if (isRestart && typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
        window.__FABUSHI_TOUR__.start();
      } else if (tourDriver === 'director' && dir) {
        dir.startTour();
      } else if (tourDriver === 'play_button') {
        if (!clickPlayTriggerSafely(isRestart)) { scheduleTourDriverProbe(); return; }
      } else if (tourDriver === 'live_api') {
        if (window.live && typeof window.live.perform === 'function') window.live.perform('replay');
      } else if (tourDriver === 'hotkey') {
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
      }
    } catch (_) {}
    wakeSceneAudioHooks();
    tourInitialized = true; tourState = 'playing';
    ensureTourMonitor(); emitTourState(true);
  }
  function invokeTourPause() {
    if (!tourSupported || tourDriver === 'none' || tourDriver === 'pending') { if (SHIM) SHIM.freezeRaf(true); return; }
    try {
      const dir = getDirectorHandle();
      if (tourDriver === 'fabushi_tour') {
        if (typeof window.__FABUSHI_TOUR__.pause === 'function') window.__FABUSHI_TOUR__.pause();
        else if (typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
      } else if (tourDriver === 'director' && dir) {
        if (typeof dir.takeOver === 'function') dir.takeOver();
      } else if (tourDriver === 'play_button' || tourDriver === 'live_api') {
        const pBtn = findPauseButton();
        if (pBtn && !playBtnPaused) { playBtnPaused = true; pBtn.click(); }
        else if (SHIM) SHIM.freezeRaf(true);
      } else if (SHIM) { SHIM.freezeRaf(true); }
    } catch (_) {}
    tourState = 'paused'; emitTourState(true);
  }
  function invokeTourResume() {
    if (isStillPreloading() || suspended) return;
    if (!tourSupported || tourDriver === 'none' || tourDriver === 'pending') detectTourDriver();
    if (!tourSupported || tourDriver === 'none') return;
    if (tourDriver === 'pending') { scheduleTourDriverProbe(); return; }
    applyShimActiveState(true);
    userTookOver = false; interactionMode = 'browse';
    emit('mode_changed', 'browse');
    try {
      const dir = getDirectorHandle();
      if (tourDriver === 'fabushi_tour') {
        if (typeof window.__FABUSHI_TOUR__.resume === 'function') window.__FABUSHI_TOUR__.resume();
        else window.__FABUSHI_TOUR__.start();
      } else if (tourDriver === 'director' && dir) {
        dir.startTour();
      } else if (tourDriver === 'play_button' || tourDriver === 'live_api') {
        const pBtn = findPauseButton();
        if (pBtn && playBtnPaused) { playBtnPaused = false; pBtn.click(); }
        else if (!playBtnActivated) { clickPlayTriggerSafely(false); }
        // If already activated and only rAF-frozen, do NOT click toggle #play a second time!
      } else if (tourDriver === 'hotkey') {
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
        tourStartedAtMs = rawNow();
      }
    } catch (_) {}
    wakeSceneAudioHooks();
    tourInitialized = true; tourState = 'playing';
    ensureTourMonitor(); emitTourState(true);
  }
  function stopTourForTakeover(reason, emitTakeoverSignal) {
    if (IS_PASSIVE_CINEMA) return;
    if (SHIM && !suspended) {
      if (SHIM.isRafFrozen()) SHIM.freezeRaf(false);
      if (SHIM.areTimersFrozen && SHIM.areTimersFrozen()) SHIM.setTimersFrozen(false);
    }
    try {
      const dir = getDirectorHandle();
      if (tourDriver === 'fabushi_tour') {
        if (typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
        else if (typeof window.__FABUSHI_TOUR__.pause === 'function') window.__FABUSHI_TOUR__.pause();
      } else if (tourDriver === 'director' && dir) {
        if (typeof dir.takeOver === 'function') dir.takeOver();
      } else if (tourDriver === 'play_button' || tourDriver === 'live_api') {
        if (playBtnPaused) { const pBtn = findPauseButton(); if (pBtn) pBtn.click(); playBtnPaused = false; }
      }
    } catch (_) {}
    userTookOver = true; interactionMode = 'explore'; tourState = 'interactive'; flushGovShadows();
    emit('mode_changed', 'explore'); dispatchSceneCommand('interact');
    if (emitTakeoverSignal) emitAutoTakeover(reason || 'canvas_pointer');
    emitTourState(true); focusStage();
  }
  function stopTourDriverProbe() {
    if (tourProbeTimer !== null) { rawClearInterval(tourProbeTimer); tourProbeTimer = null; }
  }
  function scheduleTourDriverProbe() {
    if (tourProbeTimer !== null || isStillPreloading() || suspended || userTookOver) return;
    const deadline = rawNow() + 15000;
    tourProbeTimer = rawSetInterval(function() {
      if (isStillPreloading() || suspended || userTookOver) { stopTourDriverProbe(); return; }
      const drv = detectTourDriver();
      if (drv !== 'pending' && drv !== 'none') { stopTourDriverProbe(); invokeTourStart(false); return; }
      if (rawNow() >= deadline) {
        stopTourDriverProbe();
        if (TOUR_HINT && TOUR_HINT.hotkey && !userTookOver && !suspended && !isStillPreloading()) {
          tourDriver = 'hotkey'; tourSupported = true; invokeTourStart(false);
        } else { emitTourState(true); }
      }
    }, 120);
  }
  function ensureTourAutoStarted() {
    if (isStillPreloading() || suspended || userTookOver || !visualReadyComplete) return;
    const allowAuto = autoTourRequested && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false);
    const drv = detectTourDriver();
    if (IS_PASSIVE_CINEMA) {
      interactionMode = 'browse';
      if (allowAuto && tourSupported) {
        if (drv === 'pending') scheduleTourDriverProbe();
        else if (tourState !== 'playing') invokeTourStart(false);
      } else { tourState = tourSupported ? 'playing' : 'none'; ensureTourMonitor(); emitTourState(true); }
      return;
    }
    if (allowAuto && !isSceneInExplore() && tourSupported) {
      if (drv === 'pending') scheduleTourDriverProbe();
      else if (tourState !== 'playing') invokeTourStart(false);
    } else {
      tourState = isSceneInExplore() ? 'interactive' : (tourSupported ? 'paused' : 'none');
      ensureTourMonitor(); emitTourState(true);
    }
  }
  function suspendStage() {
    stopTourDriverProbe();
    if (suspended) { applyShimActiveState(false); return; }
    suspended = true;
    preSuspendTourState = tourState;
    if (tourState === 'playing') invokeTourPause();
    applyShimActiveState(false);
    try { document.querySelectorAll('video,audio').forEach(function(m) { if (!m.paused) m.pause(); }); } catch (_) {}
  }
  function resumeStageView(opts) {
    hostResumedFromPreload = true;
    if (SHIM && typeof SHIM.markHostResumedFromPreload === 'function') SHIM.markHostResumedFromPreload();
    if (opts && typeof opts === 'object') {
      if (typeof opts.muted === 'boolean') muted = opts.muted;
      if (typeof opts.autoTour === 'boolean') autoTourRequested = opts.autoTour;
    }
    const wasSuspended = suspended;
    suspended = false;
    applyShimActiveState(true);
    try {
      document.querySelectorAll('video,audio').forEach(function(m) { m.muted = muted; });
      const vid = document.querySelector('video');
      if (vid && autoTourRequested && vid.paused) vid.play().catch(function() {});
    } catch (_) {}
    wakeSceneAudioHooks();
    if (visualReadyComplete && !userTookOver) {
      const allowAuto = autoTourRequested && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false);
      if (allowAuto) {
        if (!tourInitialized || tourDriver === 'none' || tourDriver === 'pending' || tourState === 'none') ensureTourAutoStarted();
        else if (wasSuspended || preSuspendTourState === 'playing' || tourState === 'paused') invokeTourResume();
      }
    }
    flushGovShadows(); emitTourState(true); focusStage();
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
    suspendStage();
    if (SHIM && typeof SHIM.loseWebGlContexts === 'function') SHIM.loseWebGlContexts();
  }
  function ensureTourMonitor() {
    if (tourMonitorTimer !== null) return;
    tourMonitorTimer = rawSetInterval(function() {
      if (suspended || isStillPreloading()) return;
      if (tourState === 'playing' && tourSupported) {
        const dir = getDirectorHandle();
        if (tourDriver === 'fabushi_tour' && window.__FABUSHI_TOUR__) {
          if (typeof window.__FABUSHI_TOUR__.isPlaying === 'function' && !window.__FABUSHI_TOUR__.isPlaying()) {
            if (tourLoops && !userTookOver) { try { window.__FABUSHI_TOUR__.start(); } catch (_) {} tourStartedAtMs = rawNow(); tourElapsedSecs = 0; }
            else { tourState = userTookOver ? 'interactive' : 'paused'; emitTourState(true); return; }
          } else tourElapsedSecs = (rawNow() - tourStartedAtMs) / 1000;
        } else if (tourDriver === 'director' && dir) {
          const dMode = String(dir.mode || '').toLowerCase();
          tourElapsedSecs = (typeof dir.time === 'number' && isFinite(dir.time)) ? dir.time : (rawNow() - tourStartedAtMs) / 1000;
          if (dMode && dMode !== 'tour') {
            if (tourLoops && !userTookOver) { try { dir.startTour(); } catch (_) {} tourStartedAtMs = rawNow(); tourElapsedSecs = 0; }
            else { tourState = 'interactive'; emitTourState(true); return; }
          }
        } else {
          tourElapsedSecs = (rawNow() - tourStartedAtMs) / 1000;
          if (tourDriver === 'hotkey' && tourDurationSecs && tourElapsedSecs >= tourDurationSecs && tourLoops && !userTookOver) {
            const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
            dispatchSceneKey(hk.key, hk.code);
            tourStartedAtMs = rawNow(); tourElapsedSecs = 0;
          }
        }
      }
      emitTourState(false);
    }, 1000);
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
  window.addEventListener('webglcontextlost', function() { emitError('WebGL rendering context lost'); }, true);

  window.addEventListener('wheel', function(e) {
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
    const dy = e.deltaMode === 1 ? e.deltaY * 32 : e.deltaY;
    if (Math.abs(dy) < 4) return;
    e.preventDefault(); e.stopPropagation();
    wheelAcc += dy;
    rawClearTimeout(wheelTimer);
    wheelTimer = rawSetTimeout(function() { wheelAcc = 0; }, 180);
    if (Math.abs(wheelAcc) >= 64) triggerSwipe(wheelAcc > 0 ? 1 : -1);
  }, { passive: false, capture: true });
  window.addEventListener('touchstart', function(e) {
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
    if (e.touches && e.touches.length) touchY0 = e.touches[0].clientY;
  }, { passive: true });
  window.addEventListener('touchend', function(e) {
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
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
    focus: focusStage, suspend: suspendStage, resumeView: resumeStageView, resume_view: resumeStageView,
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

  // Replay any host commands queued by the <head> early stub before </body> finished parsing.
  if (Array.isArray(window.__FABUSHI_CMD_QUEUE__) && window.__FABUSHI_CMD_QUEUE__.length) {
    const queued = window.__FABUSHI_CMD_QUEUE__.splice(0, window.__FABUSHI_CMD_QUEUE__.length);
    for (let i = 0; i < queued.length; i++) {
      const item = queued[i];
      if (item && typeof hostApi[item.method] === 'function') {
        try { hostApi[item.method].apply(hostApi, item.args || []); } catch (_) {}
      }
    }
  }

  // Deterministic Fast True Visual-Ready Detector:
  // 1) Immediate microtask check -> 2) window.ready/__ready/READY -> 3) loader overlays dismissed -> 4) 1 real post-ready rAF.
  function getReadySignal() {
    if (window.ready && typeof window.ready.then === 'function') return { kind: 'promise', value: window.ready };
    if (window.ready === true || window.__ready === true || window.READY === true) return { kind: 'done' };
    if (typeof window.__ready === 'number' && window.__ready > 0) return { kind: 'done' };
    return null;
  }
  function isOverlayDismissed(el) {
    if (!el || !el.isConnected || el.hidden) return true;
    try {
      if (el.style && el.style.opacity === '0') return true;
      if (el.classList && (el.classList.contains('done') || el.classList.contains('hidden') || el.classList.contains('fade-out'))) return true;
      const st = window.getComputedStyle(el);
      if (!st || st.display === 'none' || st.visibility === 'hidden') return true;
      const op = parseFloat(st.opacity);
      if (isFinite(op) && op <= 0.05) return true;
      const r = el.getBoundingClientRect();
      return r.width <= 0 || r.height <= 0;
    } catch (_) { return true; }
  }
  function hasVisibleLoadingOverlay() {
    try {
      const explicit = document.querySelectorAll('#load,#loader,#loading,#boot,#splash,#curtain,#preloader,[data-loading],[data-loader]');
      for (let i = 0; i < explicit.length; i++) { if (!isOverlayDismissed(explicit[i])) return true; }
      const vw = Math.max(1, window.innerWidth || 1), vh = Math.max(1, window.innerHeight || 1);
      const children = document.body ? document.body.children : [];
      const re = /^(load|loader|loading|boot|splash|preloader|curtain)$/i;
      for (let i = 0; i < children.length; i++) {
        const el = children[i], id = String(el.id || '').trim(), cls = typeof el.className === 'string' ? el.className.trim() : '';
        if ((!re.test(id) && !re.test(cls)) || isOverlayDismissed(el)) continue;
        const r = el.getBoundingClientRect();
        if (r.width >= vw * 0.35 && r.height >= vh * 0.25) return true;
      }
    } catch (_) {}
    return false;
  }

  let visualWatchStarted = false;
  function startVisualReadyWatch() {
    if (visualWatchStarted || firstFrameEmitted) return;
    visualWatchStarted = true;
    const hardDeadline = rawNow() + 18000;
    let settled = false;

    function commitPostReadyFrame(reason) {
      if (settled || firstFrameEmitted) return;
      settled = true;
      if (SHIM && typeof SHIM.markVisualReady === 'function') SHIM.markVisualReady();
      if (typeof rawRaf === 'function') rawRaf(function() { signalFirstFrameReady(reason); });
      else signalFirstFrameReady(reason);
    }
    function hasPaintedCanvas() {
      return !!(SHIM && typeof SHIM.getPaintedFrames === 'function' && SHIM.getPaintedFrames() >= 1 && document.querySelector('canvas'));
    }
    function waitLoaderDismissThenPaint(reason) {
      if (settled || firstFrameEmitted) return;
      if (!hasVisibleLoadingOverlay()) { commitPostReadyFrame(reason); return; }
      const poll = rawSetInterval(function() {
        if (settled || firstFrameEmitted) { rawClearInterval(poll); return; }
        if (!hasVisibleLoadingOverlay() || rawNow() >= hardDeadline) {
          rawClearInterval(poll);
          commitPostReadyFrame(hasVisibleLoadingOverlay() ? 'loader_timeout' : reason);
        }
      }, 30);
    }
    function awaitReadyThenLoader() {
      if (settled || firstFrameEmitted) return;
      const sig = getReadySignal();
      if (sig && sig.kind === 'promise') {
        let done = false;
        const next = function(tag) { if (done) return; done = true; waitLoaderDismissThenPaint(tag); };
        sig.value.then(function() { next(isStillPreloading() ? 'preload' : 'live'); }, function() { next('ready_rejected'); });
        rawSetTimeout(function() { next('ready_timeout'); }, Math.max(1000, hardDeadline - rawNow()));
        return;
      }
      if (sig && sig.kind === 'done') { waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return; }
      if (!document.querySelector('script[type="module"]')) { waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return; }
      if (document.readyState === 'complete' && !hasVisibleLoadingOverlay() && hasPaintedCanvas()) {
        waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return;
      }
      const modLoadingDeadline = Math.min(hardDeadline, rawNow() + 6000);
      let completeSince = document.readyState === 'complete' ? rawNow() : 0;
      let modPoll = 0;
      const finishMod = function() {
        if (settled || firstFrameEmitted) return;
        if (modPoll) rawClearInterval(modPoll);
        waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live');
      };
      if (SHIM && typeof SHIM.onFramesPainted === 'function') {
        SHIM.onFramesPainted(1, function() {
          if (!settled && !firstFrameEmitted && !getReadySignal() && document.readyState === 'complete' && !hasVisibleLoadingOverlay() && document.querySelector('canvas')) finishMod();
        }, false);
      }
      if (settled || firstFrameEmitted) return;
      modPoll = rawSetInterval(function() {
        if (settled || firstFrameEmitted) { rawClearInterval(modPoll); return; }
        if (getReadySignal()) { rawClearInterval(modPoll); awaitReadyThenLoader(); return; }
        const now = rawNow();
        if (document.readyState === 'complete') {
          if (completeSince === 0) completeSince = now;
          if ((!hasVisibleLoadingOverlay() && (hasPaintedCanvas() || now - completeSince >= 150)) || now - completeSince >= 900) finishMod();
        } else if (now >= modLoadingDeadline) finishMod();
      }, 25);
    }
    if (typeof queueMicrotask === 'function') queueMicrotask(awaitReadyThenLoader);
    else rawSetTimeout(awaitReadyThenLoader, 0);
    rawSetTimeout(function() { if (!firstFrameEmitted) commitPostReadyFrame('safety_timeout'); }, 18000);
  }

  function onDomReady() {
    if (muted) setMediaMuted(true);
    if (autoTourRequested && !isStillPreloading()) {
      const vid = document.querySelector('video');
      if (vid && vid.paused) vid.play().catch(function() {});
    }
    startVisualReadyWatch();
  }
  if (document.readyState === 'complete' || document.readyState === 'interactive') onDomReady();
  else document.addEventListener('DOMContentLoaded', onDomReady, { once: true });
  window.addEventListener('load', startVisualReadyWatch, { once: true });
})();
</script>"#;
