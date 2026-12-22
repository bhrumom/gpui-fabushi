//! Tour driver detection/control and zero-poll `MutationObserver` + Frame-1 visual-ready
//! handshake (`SP-F05`) assembled into [`super::tour_bridge_js`].
//!
//! Replaces the legacy 30ms `getComputedStyle` reflow `setInterval` and 25ms `window.onload`
//! `modPoll` with:
//! - Cheap inline/attribute fast-path check in `isOverlayDismissed` before touching computed styles
//! - Single `MutationObserver` + `transitionend` listener + single bounded deadline timer
//! - Immediate Frame-1 readiness via `SHIM.onFramesPainted(1, ...)` without stalling on `window.onload`
//! - Full cleanup (`cleanupReadyWatch()`) called on settle AND on `suspendStage()` (zero leaked timers!)

pub(super) const SCENE_HOST_BRIDGE_READY_JS: &str = r#"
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
  function stopTourMonitor() {
    if (tourMonitorTimer !== null) { rawClearInterval(tourMonitorTimer); tourMonitorTimer = null; }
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
  function ensureTourMonitor() {
    if (tourMonitorTimer !== null || suspended || isStillPreloading()) return;
    tourMonitorTimer = rawSetInterval(function() {
      if (suspended || isStillPreloading()) { stopTourMonitor(); return; }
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

  // Zero-Poll Event-Driven True Visual-Ready Detector (`SP-F05`):
  // 1) Immediate microtask check -> 2) window.ready/__ready/READY -> 3) MutationObserver + transitionend
  //    loader dismiss (0 setInterval reflow polling!) -> 4) immediate Frame-1 ready (0 window.onload stall!).
  function getReadySignal() {
    if (window.ready && typeof window.ready.then === 'function') return { kind: 'promise', value: window.ready };
    if (window.ready === true || window.__ready === true || window.READY === true) return { kind: 'done' };
    if (typeof window.__ready === 'number' && window.__ready > 0) return { kind: 'done' };
    return null;
  }
  function isOverlayDismissed(el) {
    if (!el || !el.isConnected || el.hidden) return true;
    try {
      if (el.hasAttribute && (el.hasAttribute('hidden') || el.getAttribute('aria-hidden') === 'true')) return true;
      if (el.style) {
        if (el.style.display === 'none' || el.style.visibility === 'hidden'
          || el.style.opacity === '0' || el.style.pointerEvents === 'none') return true;
      }
      if (el.classList && (el.classList.contains('done') || el.classList.contains('hidden')
        || el.classList.contains('fade-out') || el.classList.contains('loaded')
        || el.classList.contains('dismissed') || el.classList.contains('asc-hide'))) return true;
      if (typeof window.getComputedStyle === 'function') {
        const st = window.getComputedStyle(el);
        if (!st || st.display === 'none' || st.visibility === 'hidden') return true;
        const op = parseFloat(st.opacity);
        if (isFinite(op) && op <= 0.05) return true;
        if (st.pointerEvents === 'none' && isFinite(op) && op < 0.99) return true;
      }
      if (typeof el.getBoundingClientRect === 'function') {
        const r = el.getBoundingClientRect();
        return r.width <= 0 || r.height <= 0;
      }
      return false;
    } catch (_) { return true; }
  }
  function isSpinnerVisible(el) {
    if (!el || !el.isConnected || el.hidden) return false;
    try {
      if (el.hasAttribute && el.hasAttribute('hidden')) return false;
      if (el.style && (el.style.display === 'none' || el.style.visibility === 'hidden' || el.style.opacity === '0')) return false;
      if (typeof window.getComputedStyle === 'function') {
        const st = window.getComputedStyle(el);
        if (!st || st.display === 'none' || st.visibility === 'hidden') return false;
        const op = parseFloat(st.opacity);
        if (isFinite(op) && op <= 0.01) return false;
      }
      return true;
    } catch (_) { return false; }
  }
  function hasVisibleLoadingOverlay() {
    try {
      const explicit = document.querySelectorAll('#load,#loader,#loading,#boot,#asc-boot,[id$="-boot"],#splash,#curtain,#preloader,[data-loading],[data-loader]');
      for (let i = 0; i < explicit.length; i++) { if (!isOverlayDismissed(explicit[i])) return true; }
      const ring = typeof document.querySelector === 'function' ? document.querySelector('svg#ring') : null;
      if (ring && isSpinnerVisible(ring)) return true;
      const vw = Math.max(1, window.innerWidth || 1), vh = Math.max(1, window.innerHeight || 1);
      const children = document.body ? document.body.children : [];
      const re = /^(load|loader|loading|boot|splash|preloader|curtain)$|-boot$/i;
      for (let i = 0; i < children.length; i++) {
        const el = children[i], id = String(el.id || '').trim(), cls = typeof el.className === 'string' ? el.className.trim() : '';
        if ((!re.test(id) && !re.test(cls)) || isOverlayDismissed(el)) continue;
        if (typeof el.getBoundingClientRect !== 'function') return true;
        const r = el.getBoundingClientRect();
        if (r.width >= vw * 0.35 && r.height >= vh * 0.25) return true;
      }
    } catch (_) {}
    return false;
  }

  function cleanupReadyWatch() {
    readyWatchGen += 1;
    if (readyObserver) { try { readyObserver.disconnect(); } catch (_) {} readyObserver = null; }
    if (readyTransitionHandler && document && typeof document.removeEventListener === 'function') {
      try { document.removeEventListener('transitionend', readyTransitionHandler, true); } catch (_) {}
      readyTransitionHandler = null;
    }
    if (readyLoadHandler && typeof window.removeEventListener === 'function') {
      try { window.removeEventListener('load', readyLoadHandler); } catch (_) {}
      readyLoadHandler = null;
    }
    if (readyRafId !== null) {
      if (typeof rawCancelRaf === 'function') { try { rawCancelRaf(readyRafId); } catch (_) {} }
      readyRafId = null;
    }
    if (loaderDeadlineTimer !== null) { rawClearTimeout(loaderDeadlineTimer); loaderDeadlineTimer = null; }
    if (modFallbackTimer !== null) { rawClearTimeout(modFallbackTimer); modFallbackTimer = null; }
    if (readyPromiseTimer !== null) { rawClearTimeout(readyPromiseTimer); readyPromiseTimer = null; }
    if (safetyTimer !== null) { rawClearTimeout(safetyTimer); safetyTimer = null; }
    if (!firstFrameEmitted) visualWatchStarted = false;
  }

  function startVisualReadyWatch() {
    if (visualWatchStarted || firstFrameEmitted || suspended) return;
    visualWatchStarted = true;
    const myGen = ++readyWatchGen;
    const hardDeadline = rawNow() + 18000;
    let settled = false;
    function isStale() { return settled || firstFrameEmitted || suspended || myGen !== readyWatchGen; }

    function finalizeVisualReady(reason) {
      const gov = window.__FABUSHI_WEBGL_GOVERNOR__;
      if (gov && typeof gov.commitPreReadyDrs === 'function') {
        try { gov.commitPreReadyDrs(); } catch (_) {}
      }
      if (SHIM && typeof SHIM.markVisualReady === 'function') SHIM.markVisualReady();
      signalFirstFrameReady(reason);
    }
    function commitPostReadyFrame(reason) {
      if (settled || firstFrameEmitted || myGen !== readyWatchGen) return;
      settled = true;
      cleanupReadyWatch();
      if (hasPaintedCanvas()) {
        finalizeVisualReady(reason);
      } else if (typeof rawRaf === 'function') {
        readyRafId = rawRaf(function() {
          readyRafId = null;
          if (!suspended) finalizeVisualReady(reason);
        });
      } else {
        finalizeVisualReady(reason);
      }
    }
    function hasPaintedCanvas() {
      return !!(SHIM && typeof SHIM.getPaintedFrames === 'function' && SHIM.getPaintedFrames() >= 1 && document.querySelector('canvas'));
    }
    function attachDomReadyObserver(checkFn) {
      if (readyObserver) { try { readyObserver.disconnect(); } catch (_) {} readyObserver = null; }
      const root = document.body || document.documentElement;
      if (typeof MutationObserver === 'function' && root) {
        try {
          readyObserver = new MutationObserver(checkFn);
          readyObserver.observe(root, {
            attributes: true, attributeFilter: ['style', 'class', 'hidden', 'aria-hidden'],
            childList: true, subtree: true
          });
        } catch (_) { readyObserver = null; }
      }
      if (!readyTransitionHandler && document && typeof document.addEventListener === 'function') {
        readyTransitionHandler = checkFn;
        try { document.addEventListener('transitionend', readyTransitionHandler, true); } catch (_) {}
      }
    }
    function waitLoaderDismissThenPaint(reason) {
      if (isStale()) return;
      if (!hasVisibleLoadingOverlay()) { commitPostReadyFrame(reason); return; }
      const checkOverlay = function() {
        if (isStale()) return;
        if (!hasVisibleLoadingOverlay()) commitPostReadyFrame(reason);
      };
      attachDomReadyObserver(checkOverlay);
      if (loaderDeadlineTimer !== null) rawClearTimeout(loaderDeadlineTimer);
      loaderDeadlineTimer = rawSetTimeout(function() {
        loaderDeadlineTimer = null;
        if (isStale()) return;
        commitPostReadyFrame(hasVisibleLoadingOverlay() ? 'loader_timeout' : reason);
      }, Math.max(50, hardDeadline - rawNow()));
    }
    function awaitReadyThenLoader() {
      if (isStale()) return;
      const sig = getReadySignal();
      if (sig && sig.kind === 'promise') {
        let done = false;
        const next = function(tag) { if (done || isStale()) return; done = true; waitLoaderDismissThenPaint(tag); };
        sig.value.then(function() { next(isStillPreloading() ? 'preload' : 'live'); }, function() { next('ready_rejected'); });
        if (readyPromiseTimer !== null) rawClearTimeout(readyPromiseTimer);
        readyPromiseTimer = rawSetTimeout(function() { readyPromiseTimer = null; next('ready_timeout'); }, Math.max(1000, hardDeadline - rawNow()));
        return;
      }
      if (sig && sig.kind === 'done') { waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return; }
      if (!document.querySelector('script[type="module"]')) { waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return; }
      if (!hasVisibleLoadingOverlay() && hasPaintedCanvas()) {
        waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live'); return;
      }
      const finishMod = function() {
        if (isStale()) return;
        if (modFallbackTimer !== null) { rawClearTimeout(modFallbackTimer); modFallbackTimer = null; }
        waitLoaderDismissThenPaint(isStillPreloading() ? 'preload' : 'live');
      };
      const tryFastModCheck = function() {
        if (isStale()) return;
        if (getReadySignal()) { awaitReadyThenLoader(); return; }
        if (!hasVisibleLoadingOverlay() && hasPaintedCanvas()) finishMod();
      };
      // Frame-1 immediate readiness for ES module scenes: NEVER stalls on window.onload!
      if (SHIM && typeof SHIM.onFramesPainted === 'function') {
        SHIM.onFramesPainted(1, tryFastModCheck, false);
      }
      if (isStale()) return;
      attachDomReadyObserver(tryFastModCheck);
      readyLoadHandler = function() {
        readyLoadHandler = null;
        if (isStale()) return;
        if (getReadySignal()) { awaitReadyThenLoader(); return; }
        if (!hasVisibleLoadingOverlay() && (!document.querySelector('canvas') || hasPaintedCanvas())) finishMod();
      };
      if (document.readyState === 'complete') {
        if (!hasVisibleLoadingOverlay() && !document.querySelector('canvas')) finishMod();
      } else if (typeof window.addEventListener === 'function') {
        window.addEventListener('load', readyLoadHandler, { once: true });
      }
      if (modFallbackTimer !== null) rawClearTimeout(modFallbackTimer);
      modFallbackTimer = rawSetTimeout(function() {
        modFallbackTimer = null;
        finishMod();
      }, Math.min(6000, Math.max(500, hardDeadline - rawNow())));
    }
    if (typeof queueMicrotask === 'function') queueMicrotask(awaitReadyThenLoader);
    else rawSetTimeout(awaitReadyThenLoader, 0);
    if (safetyTimer !== null) rawClearTimeout(safetyTimer);
    safetyTimer = rawSetTimeout(function() {
      safetyTimer = null;
      if (!isStale()) commitPostReadyFrame('safety_timeout');
    }, 18000);
  }

  function onDomReady() {
    if (muted) setMediaMuted(true);
    if (autoTourRequested && !isStillPreloading() && !suspended) {
      const vid = document.querySelector('video');
      if (vid && vid.paused) vid.play().catch(function() {});
    }
    startVisualReadyWatch();
  }
  // Replay any host commands queued by the <head> early stub ONLY after all bridge bindings
  // and ready-watch helpers are initialized (zero TDZ ReferenceError!).
  if (Array.isArray(window.__FABUSHI_CMD_QUEUE__) && window.__FABUSHI_CMD_QUEUE__.length) {
    const queued = window.__FABUSHI_CMD_QUEUE__.splice(0, window.__FABUSHI_CMD_QUEUE__.length);
    for (let i = 0; i < queued.length; i++) {
      const item = queued[i];
      if (item && typeof hostApi[item.method] === 'function') {
        try { hostApi[item.method].apply(hostApi, item.args || []); } catch (_) {}
      }
    }
  }

  if (document.readyState === 'complete' || document.readyState === 'interactive') onDomReady();
  else document.addEventListener('DOMContentLoaded', onDomReady, { once: true });
  window.addEventListener('load', startVisualReadyWatch, { once: true });
"#;
