//! Unified Auto-Tour Detection, Audio/RAF Hygiene Preload Shim, and Seamless Interactive
//! Takeover JavaScript bridge (`window.__FABUSHI_SCENE_HOST__`) for live Fabushi scenes and
//! `.fapp` interactive assets.
//!
//! Works identically across macOS `WKWebView` and Linux/Windows `CefEngineSurface`.

use serde::{Deserialize, Serialize};

use super::runtime_html::SceneInteractionMode;

/// Optional guided camera tour hints injected into the runtime JS bridge (typically derived from
/// a `.fapp` manifest's `interactive.tour` block).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SceneTourBridgeHint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_play_on_feed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loops: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stops_on_user_input: Option<bool>,
}

/// Configuration passed to [`build_scene_host_bridge_script`].
#[derive(Debug, Clone)]
pub struct SceneHostBridgeConfig<'a> {
    pub scene_slug: &'a str,
    pub events_url: &'a str,
    pub autoplay_tour: bool,
    pub interaction_mode: SceneInteractionMode,
    pub tour_hint: Option<SceneTourBridgeHint>,
}

/// Serializes `value` to inline-script-safe JSON (escaping `</` and Unicode line separators).
fn to_script_safe_json<T: Serialize>(value: &T, fallback: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| fallback.to_string())
        .replace("</", "<\\/")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Returns a compact idempotent preload script injected before `</head>` (prior to scene scripts)
/// that lightly wraps `AudioContext`/`webkitAudioContext` and `requestAnimationFrame` for clean
/// offscreen suspension, mute/unmute, and zero-jump virtual-time freeze/resume.
pub fn build_runtime_preload_shim_script() -> &'static str {
    r#"<script>
(function() {
  if (window.__FABUSHI_RUNTIME_SHIM__) return;
  const audioContexts = new Set();
  let muted = false, rafFrozen = false, rafFrozenAt = 0, rafFrozenOffset = 0, rafCount = 0;
  let pendingRafs = [], nextShimId = 1;
  const idMap = new Map();
  function trackAudioContext(ctx) {
    if (!ctx) return;
    audioContexts.forEach(function(c) { if (c && c.state === 'closed') audioContexts.delete(c); });
    if (audioContexts.size < 16) audioContexts.add(ctx);
    if (muted && typeof ctx.suspend === 'function') { try { ctx.suspend().catch(function() {}); } catch (_) {} }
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
      cb(Math.max(0, ts - rafFrozenOffset));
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
      rafFrozenAt = performance.now();
    } else {
      rafFrozenOffset += Math.max(0, performance.now() - rafFrozenAt);
      rafFrozen = false;
      const batch = pendingRafs.splice(0, pendingRafs.length);
      if (nativeRaf) {
        for (let i = 0; i < batch.length; i++) {
          if (idMap.has(batch[i].id)) scheduleShimRaf(batch[i].id, batch[i].cb);
        }
      }
    }
  }
  window.__FABUSHI_RUNTIME_SHIM__ = {
    suspendAllAudio: suspendAllAudio,
    resumeAllAudio: resumeAllAudio,
    setMuted: function(flag) { muted = !!flag; if (muted) suspendAllAudio(); else resumeAllAudio(); },
    isMuted: function() { return muted; },
    freezeRaf: freezeRaf,
    isRafFrozen: function() { return rafFrozen; },
    hasActiveRaf: function() { return rafCount > 2; },
    nativeRaf: nativeRaf
  };
})();
</script>"#
}

/// Builds the non-invasive Fabushi Scene Host & Unified Auto-Tour / Seamless Interactive Takeover
/// script block defining `window.__FABUSHI_SCENE_HOST__`.
pub fn build_scene_host_bridge_script(cfg: &SceneHostBridgeConfig<'_>) -> String {
    let slug_json = to_script_safe_json(&cfg.scene_slug, "\"scene\"");
    let events_json = to_script_safe_json(&cfg.events_url, "\"\"");
    let mode_json = to_script_safe_json(&cfg.interaction_mode.as_str(), "\"browse\"");
    let autoplay_lit = if cfg.autoplay_tour { "true" } else { "false" };
    let hint_json = match &cfg.tour_hint {
        Some(hint) => to_script_safe_json(hint, "null"),
        None => "null".to_string(),
    };

    format!(
        r#"<script>
(function() {{
  if (window.__FABUSHI_SCENE_HOST__) return;
  const SLUG = {slug_json}, EVENTS_URL = {events_json}, AUTOPLAY_TOUR = {autoplay_lit}, TOUR_HINT = {hint_json};
  const SHIM = window.__FABUSHI_RUNTIME_SHIM__ || null;
  let interactionMode = {mode_json}, lastSwipeAt = 0, wheelAcc = 0, wheelTimer = null, touchY0 = null;
  let readyEmitted = false, errorCount = 0, tourInitialized = false, tourDriver = 'none', tourSupported = false;
  let tourState = (interactionMode === 'explore') ? 'interactive' : 'none';
  let tourDurationSecs = (TOUR_HINT && typeof TOUR_HINT.durationSecs === 'number' && TOUR_HINT.durationSecs > 0) ? TOUR_HINT.durationSecs : null;
  let tourElapsedSecs = 0, tourStartedAtMs = 0, userTookOver = false, lastTakeoverAt = 0;
  let tourMonitorTimer = null, lastEmittedTourKey = '', lastTourEmitMs = 0;
  let muted = false, suspended = false, preSuspendTourState = 'none', playBtnPaused = false;
  const tourLoops = !(TOUR_HINT && TOUR_HINT.loops === false);
  const stopsOnUserInput = !(TOUR_HINT && TOUR_HINT.stopsOnUserInput === false);

  function postBridgeEvent(payload) {{
    if (!EVENTS_URL) return;
    try {{
      fetch(EVENTS_URL, {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify(payload),
        keepalive: true
      }}).catch(function() {{}});
    }} catch (_) {{}}
  }}
  function emit(kind, detail) {{
    postBridgeEvent({{ slug: SLUG, kind: kind, detail: String(detail || '').slice(0, 512) }});
  }}
  function emitError(message) {{
    if (errorCount >= 5) return;
    errorCount += 1;
    emit('error', message || 'Unknown scene runtime error');
  }}
  function signalReady(detail) {{
    if (readyEmitted) return;
    readyEmitted = true;
    emit('ready', detail || 'live');
  }}
  function emitTourState(force) {{
    const now = performance.now();
    const elapsedVal = (tourSupported && typeof tourElapsedSecs === 'number' && isFinite(tourElapsedSecs))
      ? Math.round(Math.max(0, tourElapsedSecs) * 10) / 10 : null;
    const durationVal = (typeof tourDurationSecs === 'number' && isFinite(tourDurationSecs) && tourDurationSecs > 0)
      ? Math.round(tourDurationSecs * 10) / 10 : null;
    const key = String(tourSupported) + '|' + tourState + '|' + String(Math.floor(elapsedVal || 0));
    if (!force && key === lastEmittedTourKey && (now - lastTourEmitMs) < 950) return;
    lastEmittedTourKey = key;
    lastTourEmitMs = now;
    postBridgeEvent({{
      slug: SLUG, kind: 'tour_state_changed', detail: tourState,
      supported: !!tourSupported, state: tourState, elapsed_secs: elapsedVal, duration_secs: durationVal
    }});
    try {{
      window.dispatchEvent(new CustomEvent('fabushi:tour-state', {{
        detail: {{ slug: SLUG, supported: !!tourSupported, state: tourState, elapsedSecs: elapsedVal, durationSecs: durationVal, driver: tourDriver }}
      }}));
    }} catch (_) {{}}
  }}
  function emitAutoTakeover(reason) {{
    postBridgeEvent({{ slug: SLUG, kind: 'interaction_auto_takeover', detail: String(reason || 'canvas_input').slice(0, 128) }});
  }}
  function isEditableTarget(el) {{
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || '').toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable;
  }}
  function isSceneInExplore() {{ return interactionMode === 'explore'; }}
  function triggerSwipe(dir) {{
    const now = performance.now();
    if (now - lastSwipeAt < 320) return;
    lastSwipeAt = now;
    wheelAcc = 0;
    emit(dir > 0 ? 'swipe_next' : 'swipe_prev', '');
  }}
  function dispatchSceneCommand(command) {{
    const detail = {{ command: command, mode: interactionMode, slug: SLUG }};
    try {{ window.dispatchEvent(new CustomEvent('fabushi:scene-command', {{ detail: detail }})); }} catch (_) {{}}
    try {{ window.postMessage({{ type: 'fabushi:scene-command', command: command, mode: interactionMode, slug: SLUG }}, '*'); }} catch (_) {{}}
  }}
  function dispatchSceneKey(key, code) {{
    try {{ window.dispatchEvent(new KeyboardEvent('keydown', {{ key: key, code: code || key, bubbles: true, cancelable: true }})); }} catch (_) {{}}
  }}
  function parseHotkeySpec(raw) {{
    const s = String(raw || 'KeyT').trim();
    if (!s) return {{ key: 't', code: 'KeyT' }};
    if (/^Key([A-Za-z])$/.test(s)) {{ const c = s.slice(3).toLowerCase(); return {{ key: c, code: 'Key' + c.toUpperCase() }}; }}
    if (s.length === 1 && /[A-Za-z]/.test(s)) return {{ key: s.toLowerCase(), code: 'Key' + s.toUpperCase() }};
    return {{ key: s, code: s }};
  }}
  function isElementClickable(el) {{
    if (!el || typeof el.click !== 'function') return false;
    try {{ const st = window.getComputedStyle(el); return !(st && (st.display === 'none' || st.visibility === 'hidden')); }}
    catch (_) {{ return true; }}
  }}
  function findFirstElement(selectors, requireVisible) {{
    for (let i = 0; i < selectors.length; i++) {{
      const sel = String(selectors[i] || '').trim();
      if (!sel) continue;
      try {{
        const list = document.querySelectorAll(sel);
        for (let j = 0; j < list.length; j++) {{
          if (!requireVisible || isElementClickable(list[j])) return list[j];
        }}
      }} catch (_) {{}}
    }}
    return null;
  }}
  function findTriggerButton() {{
    const list = [];
    if (TOUR_HINT && TOUR_HINT.triggerSelector) list.push(TOUR_HINT.triggerSelector);
    list.push('[data-tour-start]', '#launch', '#play', '#m-film');
    return findFirstElement(list, true) || findFirstElement(list, false);
  }}
  function findPauseButton() {{
    const list = [];
    if (TOUR_HINT && TOUR_HINT.pauseSelector) list.push(TOUR_HINT.pauseSelector);
    list.push('[data-tour-pause]', '#bPause', '#toggle');
    return findFirstElement(list, true) || findFirstElement(list, false);
  }}
  function setMediaMuted(flag) {{
    muted = !!flag;
    if (SHIM) SHIM.setMuted(muted);
    try {{ document.querySelectorAll('video,audio').forEach(function(m) {{ m.muted = muted; }}); }} catch (_) {{}}
  }}
  function detectTourDriver() {{
    const hintMode = (TOUR_HINT && TOUR_HINT.mode) ? String(TOUR_HINT.mode).toLowerCase() : '';
    if (hintMode === 'none' || (TOUR_HINT && TOUR_HINT.supported === false)) {{ tourDriver = 'none'; tourSupported = false; return; }}
    if (window.__FABUSHI_TOUR__ && typeof window.__FABUSHI_TOUR__.start === 'function') {{
      tourDriver = 'fabushi_tour';
      tourSupported = true;
      if (typeof window.__FABUSHI_TOUR__.duration === 'number' && window.__FABUSHI_TOUR__.duration > 0) {{
        tourDurationSecs = window.__FABUSHI_TOUR__.duration;
      }}
      return;
    }}
    if (window.director && typeof window.director.startTour === 'function') {{
      tourDriver = 'director';
      tourSupported = true;
      if (!tourDurationSecs) tourDurationSecs = (typeof window.FLIGHT_SECONDS === 'number' && window.FLIGHT_SECONDS > 0) ? window.FLIGHT_SECONDS : 100;
      return;
    }}
    const triggerBtn = findTriggerButton();
    if (hintMode === 'play_button' || triggerBtn || (window.live && typeof window.live.perform === 'function')) {{
      tourDriver = triggerBtn ? 'play_button' : 'live_api';
      tourSupported = true;
      return;
    }}
    if (hintMode === 'hotkey' || (TOUR_HINT && TOUR_HINT.hotkey) || (!TOUR_HINT && typeof window.renderAt === 'function')) {{
      tourDriver = 'hotkey';
      tourSupported = true;
      if (!tourDurationSecs) tourDurationSecs = 60;
      return;
    }}
    const hasCanvas = !!document.querySelector('canvas');
    const rafRunning = SHIM ? SHIM.hasActiveRaf() : false;
    if (hintMode === 'auto_loop' || (AUTOPLAY_TOUR && hasCanvas && (typeof window.renderAt === 'function' || rafRunning))) {{
      tourDriver = 'auto_loop';
      tourSupported = true;
      return;
    }}
    tourDriver = 'none';
    tourSupported = false;
  }}
  function invokeTourStart(isRestart) {{
    if (!tourSupported) detectTourDriver();
    if (!tourSupported) {{ tourState = isSceneInExplore() ? 'interactive' : 'none'; emitTourState(true); return; }}
    if (SHIM) {{ SHIM.freezeRaf(false); if (!muted) SHIM.resumeAllAudio(); }}
    userTookOver = false; playBtnPaused = false; interactionMode = 'browse';
    emit('mode_changed', 'browse');
    tourStartedAtMs = performance.now();
    if (isRestart) tourElapsedSecs = 0;
    try {{
      if (tourDriver === 'fabushi_tour') {{
        if (isRestart && typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
        window.__FABUSHI_TOUR__.start();
      }} else if (tourDriver === 'director') {{
        window.director.startTour();
      }} else if (tourDriver === 'play_button') {{
        if (isRestart && window.live && typeof window.live.perform === 'function') window.live.perform('replay');
        else {{ const b = findTriggerButton(); if (b) b.click(); else if (window.live && typeof window.live.perform === 'function') window.live.perform('replay'); }}
      }} else if (tourDriver === 'live_api') {{
        if (window.live && typeof window.live.perform === 'function') window.live.perform('replay');
      }} else if (tourDriver === 'hotkey') {{
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
      }}
    }} catch (_) {{}}
    tourState = 'playing';
    ensureTourMonitor();
    emitTourState(true);
  }}
  function invokeTourPause() {{
    if (!tourSupported) {{ if (SHIM) SHIM.freezeRaf(true); return; }}
    try {{
      if (tourDriver === 'fabushi_tour') {{
        if (typeof window.__FABUSHI_TOUR__.pause === 'function') window.__FABUSHI_TOUR__.pause();
        else if (typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
      }} else if (tourDriver === 'director') {{
        if (typeof window.director.takeOver === 'function') window.director.takeOver();
      }} else if (tourDriver === 'play_button' || tourDriver === 'live_api') {{
        const pBtn = findPauseButton();
        if (pBtn && !playBtnPaused) {{ playBtnPaused = true; pBtn.click(); }}
        else if (SHIM) SHIM.freezeRaf(true);
      }} else if (SHIM) {{ SHIM.freezeRaf(true); }}
    }} catch (_) {{}}
    tourState = 'paused';
    emitTourState(true);
  }}
  function invokeTourResume() {{
    if (!tourSupported) detectTourDriver();
    if (!tourSupported) return;
    if (SHIM) {{ SHIM.freezeRaf(false); if (!muted) SHIM.resumeAllAudio(); }}
    userTookOver = false; interactionMode = 'browse';
    emit('mode_changed', 'browse');
    try {{
      if (tourDriver === 'fabushi_tour') {{
        if (typeof window.__FABUSHI_TOUR__.resume === 'function') window.__FABUSHI_TOUR__.resume();
        else window.__FABUSHI_TOUR__.start();
      }} else if (tourDriver === 'director') {{
        window.director.startTour();
      }} else if (tourDriver === 'play_button' || tourDriver === 'live_api') {{
        const pBtn = findPauseButton();
        if (pBtn && playBtnPaused) {{ playBtnPaused = false; pBtn.click(); }}
        else {{ const b = findTriggerButton(); if (b) b.click(); else if (window.live && typeof window.live.perform === 'function') window.live.perform('replay'); }}
      }} else if (tourDriver === 'hotkey') {{
        const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
        dispatchSceneKey(hk.key, hk.code);
        tourStartedAtMs = performance.now();
      }}
    }} catch (_) {{}}
    tourState = 'playing';
    ensureTourMonitor();
    emitTourState(true);
  }}
  function stopTourForTakeover(reason, emitTakeoverSignal) {{
    if (SHIM && SHIM.isRafFrozen()) SHIM.freezeRaf(false);
    try {{
      if (tourDriver === 'fabushi_tour') {{
        if (typeof window.__FABUSHI_TOUR__.stop === 'function') window.__FABUSHI_TOUR__.stop();
        else if (typeof window.__FABUSHI_TOUR__.pause === 'function') window.__FABUSHI_TOUR__.pause();
      }} else if (tourDriver === 'director') {{
        if (typeof window.director.takeOver === 'function') window.director.takeOver();
      }} else if (tourDriver === 'play_button' || tourDriver === 'live_api') {{
        if (playBtnPaused) {{ const pBtn = findPauseButton(); if (pBtn) pBtn.click(); playBtnPaused = false; }}
        dispatchSceneKey('e', 'KeyE');
      }}
    }} catch (_) {{}}
    userTookOver = true; interactionMode = 'explore'; tourState = 'interactive';
    emit('mode_changed', 'explore');
    dispatchSceneCommand('interact');
    if (emitTakeoverSignal) emitAutoTakeover(reason || 'canvas_pointer');
    emitTourState(true);
  }}
  function ensureTourMonitor() {{
    if (tourMonitorTimer !== null) return;
    tourMonitorTimer = setInterval(function() {{
      if (suspended || tourState !== 'playing' || !tourSupported) return;
      if (tourDriver === 'fabushi_tour' && window.__FABUSHI_TOUR__) {{
        if (typeof window.__FABUSHI_TOUR__.isPlaying === 'function' && !window.__FABUSHI_TOUR__.isPlaying()) {{
          if (tourLoops && !userTookOver) {{ try {{ window.__FABUSHI_TOUR__.start(); }} catch (_) {{}} tourStartedAtMs = performance.now(); tourElapsedSecs = 0; }}
          else {{ tourState = userTookOver ? 'interactive' : 'paused'; emitTourState(true); return; }}
        }} else tourElapsedSecs = (performance.now() - tourStartedAtMs) / 1000;
      }} else if (tourDriver === 'director' && window.director) {{
        const dMode = String(window.director.mode || '').toLowerCase();
        tourElapsedSecs = (typeof window.director.time === 'number' && isFinite(window.director.time))
          ? window.director.time : (performance.now() - tourStartedAtMs) / 1000;
        if (dMode && dMode !== 'tour') {{
          if (tourLoops && !userTookOver) {{ try {{ window.director.startTour(); }} catch (_) {{}} tourStartedAtMs = performance.now(); tourElapsedSecs = 0; }}
          else {{ tourState = 'interactive'; emitTourState(true); return; }}
        }}
      }} else {{
        tourElapsedSecs = (performance.now() - tourStartedAtMs) / 1000;
        if (tourDriver === 'hotkey' && tourDurationSecs && tourElapsedSecs >= tourDurationSecs && tourLoops && !userTookOver) {{
          const hk = parseHotkeySpec(TOUR_HINT && TOUR_HINT.hotkey ? TOUR_HINT.hotkey : 'KeyT');
          dispatchSceneKey(hk.key, hk.code);
          tourStartedAtMs = performance.now(); tourElapsedSecs = 0;
        }}
      }}
      emitTourState(false);
    }}, 500);
  }}
  function initTourEngine() {{
    if (tourInitialized) return;
    tourInitialized = true;
    detectTourDriver();
    if (AUTOPLAY_TOUR && !(TOUR_HINT && TOUR_HINT.autoPlayOnFeed === false) && !isSceneInExplore() && tourSupported) {{
      invokeTourStart(false);
    }} else {{
      tourState = isSceneInExplore() ? 'interactive' : (tourSupported ? 'paused' : 'none');
      emitTourState(true);
    }}
  }}

  window.addEventListener('error', function(e) {{
    try {{
      if (e && e.message) emitError(String(e.message) + (e.filename ? (' @ ' + e.filename + ':' + (e.lineno || 0)) : ''));
      else if (e && e.target && (e.target.src || e.target.href)) emitError('Failed to load ' + String(e.target.tagName || 'resource').toLowerCase() + ': ' + String(e.target.src || e.target.href));
    }} catch (_) {{}}
  }}, true);
  window.addEventListener('unhandledrejection', function(e) {{
    try {{ const r = e && e.reason; emitError('Unhandled rejection: ' + (r && r.message ? r.message : String(r || 'Unhandled promise rejection'))); }} catch (_) {{}}
  }});
  window.addEventListener('webglcontextlost', function() {{ emitError('WebGL rendering context lost'); }}, true);

  window.addEventListener('wheel', function(e) {{
    if (isSceneInExplore()) return;
    const dy = e.deltaMode === 1 ? e.deltaY * 32 : e.deltaY;
    if (Math.abs(dy) < 4) return;
    e.preventDefault();
    e.stopPropagation();
    wheelAcc += dy;
    clearTimeout(wheelTimer);
    wheelTimer = setTimeout(function() {{ wheelAcc = 0; }}, 180);
    if (Math.abs(wheelAcc) >= 56) triggerSwipe(wheelAcc > 0 ? 1 : -1);
  }}, {{ passive: false, capture: true }});
  window.addEventListener('touchstart', function(e) {{
    if (isSceneInExplore() || !e.touches || !e.touches.length) return;
    touchY0 = e.touches[0].clientY;
  }}, {{ passive: true }});
  window.addEventListener('touchend', function(e) {{
    if (isSceneInExplore() || touchY0 === null || !e.changedTouches || !e.changedTouches.length) return;
    const dy = touchY0 - e.changedTouches[0].clientY;
    touchY0 = null;
    if (Math.abs(dy) >= 52) triggerSwipe(dy > 0 ? 1 : -1);
  }}, {{ passive: true }});
  window.addEventListener('keydown', function(e) {{
    if (e.metaKey || e.ctrlKey || e.altKey || isEditableTarget(e.target)) return;
    if (e.key === 'PageDown' || (!isSceneInExplore() && e.key === 'ArrowDown')) {{ e.preventDefault(); triggerSwipe(1); }}
    else if (e.key === 'PageUp' || (!isSceneInExplore() && e.key === 'ArrowUp')) {{ e.preventDefault(); triggerSwipe(-1); }}
  }}, true);

  function onCanvasDirectInput(e, reason) {{
    if (!e || !e.isTrusted || isSceneInExplore() || !stopsOnUserInput) return;
    const target = e.target;
    if (!target || String(target.tagName || '').toLowerCase() !== 'canvas') return;
    const now = performance.now();
    if (now - lastTakeoverAt < 80) return;
    lastTakeoverAt = now;
    stopTourForTakeover(reason, true);
  }}
  window.addEventListener('pointerdown', function(e) {{ onCanvasDirectInput(e, 'canvas_pointerdown'); }}, true);
  window.addEventListener('mousedown', function(e) {{ onCanvasDirectInput(e, 'canvas_mousedown'); }}, true);

  window.__FABUSHI_SCENE_HOST__ = {{
    setInteractionMode: function(nextMode) {{
      interactionMode = (nextMode === 'explore') ? 'explore' : 'browse';
      emit('mode_changed', interactionMode);
      dispatchSceneCommand(interactionMode === 'explore' ? 'interact' : 'browse');
      if (interactionMode === 'explore' && tourState === 'playing') stopTourForTakeover('host_mode_explore', false);
    }},
    getState: function() {{
      return {{ slug: SLUG, interactionMode: interactionMode, tourSupported: tourSupported, tourState: tourState, driver: tourDriver, muted: muted, suspended: suspended }};
    }},
    command: function(rawCmd) {{
      const cmd = String(rawCmd || '').toLowerCase();
      dispatchSceneCommand(cmd);
      const vid = document.querySelector('video');
      if (cmd === 'tour_start') invokeTourStart(false);
      else if (cmd === 'tour_pause') invokeTourPause();
      else if (cmd === 'tour_resume') invokeTourResume();
      else if (cmd === 'tour_toggle') {{ if (tourState === 'playing') invokeTourPause(); else invokeTourResume(); }}
      else if (cmd === 'tour_restart') invokeTourStart(true);
      else if (cmd === 'interact' || cmd === 'explore') stopTourForTakeover('host_command', false);
      else if (cmd === 'browse') {{ interactionMode = 'browse'; emit('mode_changed', 'browse'); }}
      else if (cmd === 'mute') setMediaMuted(true);
      else if (cmd === 'unmute') setMediaMuted(false);
      else if (cmd === 'suspend') {{
        if (suspended) return;
        suspended = true; preSuspendTourState = tourState;
        if (tourState === 'playing') invokeTourPause();
        if (SHIM) {{ SHIM.freezeRaf(true); SHIM.suspendAllAudio(); }}
        try {{ document.querySelectorAll('video,audio').forEach(function(m) {{ if (!m.paused) m.pause(); }}); }} catch (_) {{}}
      }} else if (cmd === 'resume_view') {{
        if (!suspended) return;
        suspended = false;
        if (SHIM) {{ SHIM.freezeRaf(false); if (!muted) SHIM.resumeAllAudio(); }}
        if (vid && AUTOPLAY_TOUR && vid.paused) vid.play().catch(function() {{}});
        if (preSuspendTourState === 'playing' && !userTookOver) invokeTourResume();
      }} else if (cmd === 'pause') {{
        if (vid) {{ vid.pause(); return; }}
        if (tourSupported) {{ invokeTourPause(); return; }}
        if (SHIM) SHIM.freezeRaf(true);
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'resume' || cmd === 'play') {{
        if (vid) {{ vid.play().catch(function() {{}}); return; }}
        if (tourSupported) {{ invokeTourResume(); return; }}
        if (SHIM) SHIM.freezeRaf(false);
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'toggle_pause') {{
        if (vid) {{ if (vid.paused) vid.play().catch(function() {{}}); else vid.pause(); return; }}
        if (tourSupported) {{ if (tourState === 'playing') invokeTourPause(); else invokeTourResume(); return; }}
        if (SHIM) SHIM.freezeRaf(!SHIM.isRafFrozen());
        dispatchSceneKey(' ', 'Space');
      }} else if (cmd === 'restart' || cmd === 'replay') {{
        if (vid) {{ vid.currentTime = 0; vid.play().catch(function() {{}}); return; }}
        if (tourSupported) {{ invokeTourStart(true); return; }}
        dispatchSceneKey('r', 'KeyR');
      }} else if (cmd === 'gesture') dispatchSceneKey('g', 'KeyG');
    }}
  }};

  function waitForSceneReadyThenInit() {{
    const readyVal = window.ready;
    if (readyVal && typeof readyVal.then === 'function') {{
      let settled = false;
      const done = function() {{ if (settled) return; settled = true; setTimeout(initTourEngine, 60); }};
      readyVal.then(done, done);
      setTimeout(done, 6000);
      return;
    }}
    if (window.__ready === true) {{ setTimeout(initTourEngine, 60); return; }}
    let checks = 0;
    const poll = setInterval(function() {{
      checks += 1;
      if (window.__ready === true || (window.ready && typeof window.ready.then === 'function') || checks >= 20) {{
        clearInterval(poll);
        if (window.ready && typeof window.ready.then === 'function') waitForSceneReadyThenInit();
        else initTourEngine();
      }}
    }}, 120);
  }}
  function scheduleReadyOnFrame(stage) {{
    if (readyEmitted) return;
    if (AUTOPLAY_TOUR) {{ const vid = document.querySelector('video'); if (vid && vid.paused) vid.play().catch(function() {{}}); }}
    const raf = (SHIM && SHIM.nativeRaf) || window.requestAnimationFrame;
    if (typeof raf === 'function') raf(function() {{ raf(function() {{ signalReady(stage); waitForSceneReadyThenInit(); }}); }});
    else {{ signalReady(stage); waitForSceneReadyThenInit(); }}
  }}
  if (document.readyState === 'complete') scheduleReadyOnFrame('complete');
  else if (document.readyState === 'interactive') {{
    scheduleReadyOnFrame('interactive');
    window.addEventListener('load', function() {{ signalReady('load'); waitForSceneReadyThenInit(); }}, {{ once: true }});
  }} else {{
    document.addEventListener('DOMContentLoaded', function() {{ scheduleReadyOnFrame('dom_ready'); }}, {{ once: true }});
    window.addEventListener('load', function() {{ signalReady('load'); waitForSceneReadyThenInit(); }}, {{ once: true }});
  }}
  setTimeout(function() {{ signalReady('timer'); waitForSceneReadyThenInit(); }}, 1500);
}})();
</script>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_shim_instruments_audio_and_raf_idempotently() {
        let shim = build_runtime_preload_shim_script();
        assert!(shim.contains("window.__FABUSHI_RUNTIME_SHIM__"));
        assert!(shim.contains("AudioContext"));
        assert!(shim.contains("webkitAudioContext"));
        assert!(shim.contains("suspendAllAudio"));
        assert!(shim.contains("freezeRaf"));
    }

    #[test]
    fn host_bridge_includes_all_tour_drivers_commands_and_takeover() {
        let script = build_scene_host_bridge_script(&SceneHostBridgeConfig {
            scene_slug: "world-slices-xl",
            events_url: "/s/tok/events",
            autoplay_tour: true,
            interaction_mode: SceneInteractionMode::Browse,
            tour_hint: Some(SceneTourBridgeHint {
                supported: Some(true),
                auto_play_on_feed: Some(true),
                duration_secs: Some(100.0),
                loops: Some(true),
                mode: Some("hotkey".to_string()),
                hotkey: Some("KeyT".to_string()),
                trigger_selector: Some("#launch".to_string()),
                pause_selector: Some("#bPause".to_string()),
                stops_on_user_input: Some(true),
            }),
        });
        for needle in [
            "window.__FABUSHI_SCENE_HOST__",
            "window.__FABUSHI_TOUR__",
            "window.director",
            "window.live",
            "tour_state_changed",
            "interaction_auto_takeover",
            "fabushi:tour-state",
            "fabushi:scene-command",
            "pointerdown",
            "mousedown",
            "tour_start",
            "tour_pause",
            "tour_resume",
            "tour_toggle",
            "tour_restart",
            "resume_view",
            "suspend",
            "mute",
            "unmute",
            "KeyT",
        ] {
            assert!(script.contains(needle), "bridge missing `{needle}`");
        }
    }

    #[test]
    fn script_safe_json_neutralizes_closing_script_tags() {
        let script = build_scene_host_bridge_script(&SceneHostBridgeConfig {
            scene_slug: "x</script><img onerror=1>",
            events_url: "/s/tok/events",
            autoplay_tour: false,
            interaction_mode: SceneInteractionMode::Explore,
            tour_hint: None,
        });
        assert!(!script.contains("x</script>"));
        assert!(script.contains(r#"x<\/script>"#));
    }
}
