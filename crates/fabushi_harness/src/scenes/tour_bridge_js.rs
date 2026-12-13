//! Unified Scene Host, Auto-Tour, Keyboard-Takeover, Preload Self-Freeze, and Focus bridge
//! JavaScript template (`window.__FABUSHI_SCENE_HOST__`) injected before `</body>`.
//!
//! Reads `window.__FABUSHI_BRIDGE_CFG__` emitted right before it by [`super::tour_bridge`].

pub(super) const SCENE_HOST_BRIDGE_BODY: &str = r#"<script>
(function() {
  if (window.__FABUSHI_SCENE_HOST__) return;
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

  let interactionMode = IS_PASSIVE_CINEMA
    ? 'browse'
    : ((CFG.interactionMode === 'explore' || (IS_GAME && !AUTOPLAY_TOUR)) ? 'explore' : 'browse');
  let lastSwipeAt = 0, wheelAcc = 0, wheelTimer = null, touchY0 = null;
  let readyEmitted = false, firstFrameEmitted = false, hostResumedFromPreload = !PRELOAD;
  let errorCount = 0, tourInitialized = false, tourDriver = 'none', tourSupported = false;
  let tourState = (interactionMode === 'explore') ? 'interactive' : 'none';
  let tourDurationSecs = (TOUR_HINT && typeof TOUR_HINT.durationSecs === 'number' && TOUR_HINT.durationSecs > 0) ? TOUR_HINT.durationSecs : null;
  let tourElapsedSecs = 0, tourStartedAtMs = 0, userTookOver = false, lastTakeoverAt = 0;
  let tourMonitorTimer = null, lastEmittedKey = '', lastFpsEmitMs = 0;
  let muted = !!(CFG.initialMuted || PRELOAD), suspended = false, preSuspendTourState = 'none', playBtnPaused = false;
  const tourLoops = !(TOUR_HINT && TOUR_HINT.loops === false);
  const stopsOnUserInput = !IS_PASSIVE_CINEMA && !(TOUR_HINT && TOUR_HINT.stopsOnUserInput === false);

  function currentFps() { return SHIM && typeof SHIM.getRollingFps === 'function' ? SHIM.getRollingFps() : null; }
  function currentDpr() { return SHIM && typeof SHIM.getCurrentDpr === 'function' ? Math.round(SHIM.getCurrentDpr() * 100) / 100 : null; }

  function postBridgeEvent(payload) {
    if (!EVENTS_URL) return;
    try {
      fetch(EVENTS_URL, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
        keepalive: true
      }).catch(function() {});
    } catch (_) {}
  }
  function emit(kind, detail, extra) {
    const body = Object.assign({ slug: SLUG, kind: kind, detail: String(detail || '').slice(0, 512), capability: CAPABILITY }, extra || {});
    postBridgeEvent(body);
  }
  function emitError(message) {
    if (errorCount >= 5) return;
    errorCount += 1;
    emit('error', message || 'Unknown scene runtime error');
  }
  function signalReady(detail) {
    if (readyEmitted) return;
    readyEmitted = true;
    emit('ready', detail || 'live', { fps: currentFps(), dpr_scale: currentDpr(), capability: CAPABILITY });
    if (!PRELOAD) focusStage();
  }
  function signalFirstFrameReady(detail) {
    if (firstFrameEmitted) return;
    firstFrameEmitted = true;
    emit('first_frame_ready', detail || (PRELOAD ? 'preload' : 'live'), { fps: currentFps(), dpr_scale: currentDpr(), capability: CAPABILITY });
    if (PRELOAD && !hostResumedFromPreload) {
      suspendStage();
    }
  }
  function emitTourState(force) {
    const now = rawNow();
    const fps = currentFps();
    const dpr = currentDpr();
    const fpsBucket = typeof fps === 'number' ? Math.round(fps / 5) * 5 : 0;
    const elapsedVal = (tourSupported && typeof tourElapsedSecs === 'number' && isFinite(tourElapsedSecs))
      ? Math.round(Math.max(0, tourElapsedSecs) * 10) / 10 : null;
    const durationVal = (typeof tourDurationSecs === 'number' && isFinite(tourDurationSecs) && tourDurationSecs > 0)
      ? Math.round(tourDurationSecs * 10) / 10 : null;
    const stateKey = String(tourSupported) + '|' + tourState + '|' + String(muted) + '|' + String(suspended) + '|' + String(dpr);
    const fullKey = stateKey + '|' + String(fpsBucket);
    if (!force) {
      if (fullKey === lastEmittedKey) return;
      if (stateKey === lastEmittedKey.split('|').slice(0, 5).join('|') && (now - lastFpsEmitMs) < 2000) return;
    }
    lastEmittedKey = fullKey;
    lastFpsEmitMs = now;
    postBridgeEvent({
      slug: SLUG, kind: 'tour_state_changed', detail: tourState,
      supported: !IS_PASSIVE_CINEMA && !!tourSupported, state: IS_PASSIVE_CINEMA ? 'none' : tourState,
      elapsed_secs: elapsedVal, duration_secs: durationVal,
      fps: fps, dpr_scale: dpr, capability: CAPABILITY
    });
    try {
      window.dispatchEvent(new CustomEvent('fabushi:tour-state', {
        detail: {
          slug: SLUG, supported: !IS_PASSIVE_CINEMA && !!tourSupported, state: IS_PASSIVE_CINEMA ? 'none' : tourState,
          elapsedSecs: elapsedVal, durationSecs: durationVal,
          driver: tourDriver, fps: fps, dprScale: dpr, capability: CAPABILITY
        }
      }));
    } catch (_) {}
  }
  function emitAutoTakeover(reason) {
    emit('interaction_auto_takeover', String(reason || 'canvas_input').slice(0, 128));
  }
  function isEditableTarget(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || '').toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable;
  }
  function isSceneInExplore() { return interactionMode === 'explore'; }
  function focusStage() {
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
    lastSwipeAt = now;
    wheelAcc = 0;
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
    setTimeout(function() { dispatchKeyEvent('keyup', key, code); }, 24);
  }
  function parseHotkeySpec(raw) {
    const s = String(raw || 'KeyT').trim();
    if (!s) return { key: 't', code: 'KeyT' };
    if (/^Key([A-Za-z])$/.test(s)) { const c = s.slice(3).toLowerCase(); return { key: c, code: 'Key' + c.toUpperCase() }; }
    if (s.length === 1 && /[A-Za-z]/.test(s)) return { key: s.toLowerCase(), code: 'Key' + s.toUpperCase() };
    return { key: s, code: s };
  }
  function isElementClickable(el) {
    if (!el || typeof el.click !== 'function') return false;
    try { const st = window.getComputedStyle(el); return !(st && (st.display === 'none' || st.visibility === 'hidden')); }
    catch (_) { return true; }
  }
  function findFirstElement(selectors, requireVisible) {
    for (let i = 0; i < selectors.length; i++) {
      const sel = String(selectors[i] || '').trim();
      if (!sel) continue;
      try {
        const list = document.querySelectorAll(sel);
        for (let j = 0; j < list.length; j++) {
          if (!requireVisible || isElementClickable(list[j])) return list[j];
        }
      } catch (_) {}
    }
    return null;
  }
  function findTriggerButton() {
    const list = [];
    if (TOUR_HINT && TOUR_HINT.triggerSelector) list.push(TOUR_HINT.triggerSelector);
    list.push('[data-tour-start]', '#launch', '#play', '#m-film');
    return findFirstElement(list, true) || findFirstElement(list, false);
  }
  function findPauseButton() {
    const list = [];
    if (TOUR_HINT && TOUR_HINT.pauseSelector) list.push(TOUR_HINT.pauseSelector);
    list.push('[data-tour-pause]', '#bPause', '#toggle');
    return findFirstElement(list, true) || findFirstElement(list, false);
  }
  function setMediaMuted(flag) {
    muted = !!flag;
    if (SHIM) SHIM.setMuted(muted);
    try { document.querySelectorAll('video,audio').forEach(function(m) { m.muted = muted; }); } catch (_) {}
    emitTourState(false);
  }
  function getDirectorHandle() {
    if (window.director && typeof window.director.startTour === 'function') return window.director;
    if (window.__controls && typeof window.__controls.startTour === 'function') return window.__controls;
    return null;
  }
  function detectTourDriver() {
    const hintMode = (TOUR_HINT && TOUR_HINT.mode) ? String(TOUR_HINT.mode).toLowerCase() : '';
    if (hintMode === 'none' || (TOUR_HINT && TOUR_HINT.supported === false)) { tourDriver = 'none'; tourSupported = false; return; }
    if (window.__FABUSHI_TOUR__ && typeof window.__FABUSHI_TOUR__.start === 'function') {
      tourDriver = 'fabushi_tour';
      tourSupported = true;
      if (typeof window.__FABUSHI_TOUR__.duration === 'number' && window.__FABUSHI_TOUR__.duration > 0) {
        tourDurationSecs = window.__FABUSHI_TOUR__.duration;
      }
      return;
    }
    if (getDirectorHandle()) {
      tourDriver = 'director';
      tourSupported = true;
      if (!tourDurationSecs) tourDurationSecs = (typeof window.FLIGHT_SECONDS === 'number' && window.FLIGHT_SECONDS > 0) ? window.FLIGHT_SECONDS : 100;
      return;
    }
    const triggerBtn = findTriggerButton();
    if (hintMode === 'play_button' || triggerBtn || (window.live && typeof window.live.perform === 'function')) {
      tourDriver = triggerBtn ? 'play_button' : 'live_api';
      tourSupported = true;
      return;
    }
    if (hintMode === 'hotkey' || (TOUR_HINT && TOUR_HINT.hotkey) || (!TOUR_HINT && typeof window.renderAt === 'function')) {
      tourDriver = 'hotkey';
      tourSupported = true;
      if (!tourDurationSecs) tourDurationSecs = 60;
      return;
    }
    const hasCanvas = !!document.querySelector('canvas');
    const rafRunning = SHIM ? SHIM.hasActiveRaf() : false;
    if (hintMode === 'auto_loop' || (AUTOPLAY_TOUR && hasCanvas && (typeof window.renderAt === 'function' || rafRunning))) {
      tourDriver = 'auto_loop';
      tourSupported = true;
      return;
    }
    tourDriver = 'none';
    tourSupported = false;
  }
  function invokeTourStart(isRestart) {
    if (!tourSupported) detectTourDriver();
    if (!tourSupported) { tourState = isSceneInExplore() ? 'interactive' : 'none'; emitTourState(true); return; }
    if (SHIM) { SHIM.freezeRaf(false); if (!muted) SHIM.resumeAllAudio(); }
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
        if (isRestart && window.live && typeof window.live.perform === 'function') window.live.perform('replay');
        else { const b = findTriggerButton(); if (b) b.click(); else if (window.live && typeof window.live.perform === 'function') window.live.perform('replay'); }
      } else if (tourDriver === 'live_api') {
        if (window.live && typeof window.live.perform === 'function') window.live.perform('replay');
      } else if (tourDriver === 'hotkey') {
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
      }
    } catch (_) {}
    tourState = 'playing';
    ensureTourMonitor();
    emitTourState(true);
  }
  function invokeTourPause() {
    if (!tourSupported) { if (SHIM) SHIM.freezeRaf(true); return; }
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
    tourState = 'paused';
    emitTourState(true);
  }
  function invokeTourResume() {
    if (!tourSupported) detectTourDriver();
    if (!tourSupported) return;
    if (SHIM) { SHIM.freezeRaf(false); if (!muted) SHIM.resumeAllAudio(); }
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
        else { const b = findTriggerButton(); if (b) b.click(); else if (window.live && typeof window.live.perform === 'function') window.live.perform('replay'); }
      } else if (tourDriver === 'hotkey') {
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
        tourStartedAtMs = rawNow();
      }
    } catch (_) {}
    tourState = 'playing';
    ensureTourMonitor();
    emitTourState(true);
  }
  function stopTourForTakeover(reason, emitTakeoverSignal) {
    if (IS_PASSIVE_CINEMA) return;
    if (SHIM && SHIM.isRafFrozen()) SHIM.freezeRaf(false);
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
    userTookOver = true; interactionMode = 'explore'; tourState = 'interactive';
    emit('mode_changed', 'explore');
    dispatchSceneCommand('interact');
    if (emitTakeoverSignal) emitAutoTakeover(reason || 'canvas_pointer');
    emitTourState(true);
    focusStage();
  }
  function suspendStage() {
    if (suspended) return;
    suspended = true;
    preSuspendTourState = tourState;
    if (tourState === 'playing') invokeTourPause();
    if (SHIM) {
      SHIM.setDocumentHidden(true);
      SHIM.freezeRaf(true);
      SHIM.suspendAllAudio();
    }
    try { document.querySelectorAll('video,audio').forEach(function(m) { if (!m.paused) m.pause(); }); } catch (_) {}
  }
  function resumeStageView() {
    hostResumedFromPreload = true;
    if (suspended) {
      suspended = false;
      if (SHIM) {
        SHIM.setDocumentHidden(false);
        SHIM.freezeRaf(false);
        if (!muted) SHIM.resumeAllAudio();
      }
      const vid = document.querySelector('video');
      if (vid && AUTOPLAY_TOUR && vid.paused) vid.play().catch(function() {});
      if (preSuspendTourState === 'playing' && !userTookOver) invokeTourResume();
      emitTourState(true);
    } else if (SHIM) {
      SHIM.setDocumentHidden(false);
      if (!muted) SHIM.resumeAllAudio();
    }
    focusStage();
  }
  function restartStage() {
    const vid = document.querySelector('video');
    if (vid) { vid.currentTime = 0; vid.play().catch(function() {}); return; }
    if (tourSupported && !IS_GAME) { invokeTourStart(true); return; }
    if (window.__FABUSHI_TOUR__ && typeof window.__FABUSHI_TOUR__.start === 'function' && IS_GAME) {
      try { window.__FABUSHI_TOUR__.start(); } catch (_) {}
    }
    dispatchSceneKey('r', 'KeyR');
    focusStage();
  }
  function ensureTourMonitor() {
    if (tourMonitorTimer !== null) return;
    tourMonitorTimer = setInterval(function() {
      if (suspended) return;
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
  function initTourEngine() {
    if (tourInitialized) return;
    tourInitialized = true;
    detectTourDriver();
    if (IS_PASSIVE_CINEMA) {
      interactionMode = 'browse';
      tourState = tourSupported ? 'playing' : 'none';
      if (AUTOPLAY_TOUR && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false) && tourSupported) {
        invokeTourStart(false);
      } else {
        ensureTourMonitor();
        emitTourState(true);
      }
      return;
    }
    if (AUTOPLAY_TOUR && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false) && !isSceneInExplore() && tourSupported) {
      invokeTourStart(false);
    } else {
      tourState = isSceneInExplore() ? 'interactive' : (tourSupported ? 'paused' : 'none');
      ensureTourMonitor();
      emitTourState(true);
    }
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
    e.preventDefault();
    e.stopPropagation();
    wheelAcc += dy;
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(function() { wheelAcc = 0; }, 180);
    if (Math.abs(wheelAcc) >= 64) triggerSwipe(wheelAcc > 0 ? 1 : -1);
  }, { passive: false, capture: true });
  window.addEventListener('touchstart', function(e) {
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
    if (!e.touches || !e.touches.length) return;
    touchY0 = e.touches[0].clientY;
  }, { passive: true });
  window.addEventListener('touchend', function(e) {
    if (!IS_PASSIVE_CINEMA && (isSceneInExplore() || IS_GAME)) return;
    if (touchY0 === null || !e.changedTouches || !e.changedTouches.length) return;
    const dy = touchY0 - e.changedTouches[0].clientY;
    touchY0 = null;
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
    if (e.key === 'PageDown' || (!cmdMod && !e.altKey && e.key === ']') || (cmdMod && e.key === 'ArrowDown')) {
      e.preventDefault(); e.stopPropagation(); triggerSwipe(1); return;
    }
    if (e.key === 'PageUp' || (!cmdMod && !e.altKey && e.key === '[') || (cmdMod && e.key === 'ArrowUp')) {
      e.preventDefault(); e.stopPropagation(); triggerSwipe(-1); return;
    }
    if (cmdMod || e.altKey) return;
    if (IS_PASSIVE_CINEMA) return;
    if (isScrollPreventKey(e)) e.preventDefault();
    if (!isSceneInExplore() && stopsOnUserInput && isGameplayKey(e)) {
      const now = rawNow();
      if (now - lastTakeoverAt >= 80) {
        lastTakeoverAt = now;
        stopTourForTakeover('keyboard_input', true);
      }
    }
  }, true);

  function onStagePointerInput(e, reason) {
    if (!e || isEditableTarget(e.target)) return;
    if (IS_PASSIVE_CINEMA) return;
    focusStage();
    if (isSceneInExplore() || !stopsOnUserInput) return;
    const now = rawNow();
    if (now - lastTakeoverAt < 80) return;
    lastTakeoverAt = now;
    stopTourForTakeover(reason, true);
  }
  window.addEventListener('pointerdown', function(e) { onStagePointerInput(e, 'canvas_pointerdown'); }, true);
  window.addEventListener('mousedown', function(e) { onStagePointerInput(e, 'canvas_mousedown'); }, true);

  window.__FABUSHI_SCENE_HOST__ = {
    focus: focusStage,
    suspend: suspendStage,
    resumeView: resumeStageView,
    resume_view: resumeStageView,
    setMuted: setMediaMuted,
    setDprMode: function(mode) {
      if (SHIM && typeof SHIM.setDprMode === 'function') SHIM.setDprMode(mode);
      emitTourState(true);
    },
    restart: restartStage,
    interact: function() { stopTourForTakeover('host_command', false); },
    dispatchKey: dispatchKeyEvent,
    setInteractionMode: function(nextMode) {
      if (IS_PASSIVE_CINEMA) return;
      interactionMode = (nextMode === 'explore') ? 'explore' : 'browse';
      emit('mode_changed', interactionMode);
      dispatchSceneCommand(interactionMode === 'explore' ? 'interact' : 'browse');
      if (interactionMode === 'explore') {
        if (tourState === 'playing') stopTourForTakeover('host_mode_explore', false);
        else focusStage();
      }
    },
    getState: function() {
      return {
        slug: SLUG, interactionMode: interactionMode, tourSupported: !IS_PASSIVE_CINEMA && tourSupported,
        tourState: IS_PASSIVE_CINEMA ? 'none' : tourState, driver: tourDriver, muted: muted, suspended: suspended,
        fps: currentFps(), dprMode: SHIM ? SHIM.getDprMode() : 'auto',
        dprScale: currentDpr(), firstFrameReady: firstFrameEmitted, capability: CAPABILITY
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
      else if (cmd === 'evict') { suspendStage(); if (SHIM) SHIM.loseWebGlContexts(); }
      else if (cmd === 'dpr_auto' || cmd === 'dpr_crisp' || cmd === 'dpr_turbo') {
        if (SHIM) SHIM.setDprMode(cmd.slice(4));
        emitTourState(true);
      } else if (cmd.startsWith('set_dpr:')) {
        if (SHIM) SHIM.setDprMode(cmd.slice(8));
        emitTourState(true);
      } else if (cmd === 'pause') {
        if (vid) { vid.pause(); return; }
        if (tourSupported) { invokeTourPause(); return; }
        if (SHIM) SHIM.freezeRaf(true);
        dispatchSceneKey(' ', 'Space');
      } else if (cmd === 'resume' || cmd === 'play') {
        if (vid) { vid.play().catch(function() {}); return; }
        if (tourSupported) { invokeTourResume(); return; }
        if (SHIM) SHIM.freezeRaf(false);
        dispatchSceneKey(' ', 'Space');
      } else if (cmd === 'toggle_pause') {
        if (vid) { if (vid.paused) vid.play().catch(function() {}); else vid.pause(); return; }
        if (tourSupported) { if (tourState === 'playing') invokeTourPause(); else invokeTourResume(); return; }
        if (SHIM) SHIM.freezeRaf(!SHIM.isRafFrozen());
        dispatchSceneKey(' ', 'Space');
      } else if (cmd === 'restart' || cmd === 'replay') restartStage();
      else if (cmd === 'gesture') dispatchSceneKey('g', 'KeyG');
    }
  };

  function waitForSceneReadyThenInit() {
    const readyVal = window.ready;
    if (readyVal && typeof readyVal.then === 'function') {
      let settled = false;
      const done = function() { if (settled) return; settled = true; setTimeout(initTourEngine, 40); };
      readyVal.then(done, done);
      setTimeout(done, 4000);
      return;
    }
    if (window.__ready === true) { setTimeout(initTourEngine, 40); return; }
    let checks = 0;
    const poll = setInterval(function() {
      checks += 1;
      if (window.__ready === true || (window.ready && typeof window.ready.then === 'function') || checks >= 16) {
        clearInterval(poll);
        if (window.ready && typeof window.ready.then === 'function') waitForSceneReadyThenInit();
        else initTourEngine();
      }
    }, 100);
  }
  function scheduleFirstFrameSignal() {
    if (SHIM && typeof SHIM.onFramesPainted === 'function') {
      SHIM.onFramesPainted(2, function() { signalFirstFrameReady(PRELOAD ? 'preload' : 'live'); });
    }
    const raf = (SHIM && SHIM.nativeRaf) || window.requestAnimationFrame;
    if (!PRELOAD) {
      if (typeof raf === 'function') {
        raf(function() { raf(function() { signalFirstFrameReady('live'); }); });
      }
      setTimeout(function() { signalFirstFrameReady('timer'); }, 1500);
      return;
    }
    function finishPreloadCheck() {
      if (firstFrameEmitted) return;
      if (SHIM && SHIM.getPaintedFrames() >= 2) {
        signalFirstFrameReady('preload');
        return;
      }
      setTimeout(function() {
        if (firstFrameEmitted) return;
        if (!SHIM || !SHIM.hasActiveRaf()) {
          if (typeof raf === 'function') raf(function() { signalFirstFrameReady('preload'); });
          else signalFirstFrameReady('preload');
        }
      }, 280);
    }
    const readyVal = window.ready;
    if (readyVal && typeof readyVal.then === 'function') {
      readyVal.then(finishPreloadCheck, finishPreloadCheck);
    } else {
      finishPreloadCheck();
    }
    setTimeout(function() { signalFirstFrameReady('timer'); }, 3500);
  }
  function scheduleReadyOnFrame(stage) {
    if (readyEmitted) return;
    if (muted) setMediaMuted(true);
    if (AUTOPLAY_TOUR && !PRELOAD) { const vid = document.querySelector('video'); if (vid && vid.paused) vid.play().catch(function() {}); }
    const raf = (SHIM && SHIM.nativeRaf) || window.requestAnimationFrame;
    if (typeof raf === 'function') raf(function() { raf(function() { signalReady(stage); waitForSceneReadyThenInit(); }); });
    else { signalReady(stage); waitForSceneReadyThenInit(); }
    scheduleFirstFrameSignal();
  }
  if (document.readyState === 'complete') scheduleReadyOnFrame('complete');
  else if (document.readyState === 'interactive') {
    scheduleReadyOnFrame('interactive');
    window.addEventListener('load', function() { signalReady('load'); waitForSceneReadyThenInit(); }, { once: true });
  } else {
    document.addEventListener('DOMContentLoaded', function() { scheduleReadyOnFrame('dom_ready'); }, { once: true });
    window.addEventListener('load', function() { signalReady('load'); waitForSceneReadyThenInit(); }, { once: true });
  }
  setTimeout(function() { signalReady('timer'); waitForSceneReadyThenInit(); }, 1500);
})();
</script>"#;
