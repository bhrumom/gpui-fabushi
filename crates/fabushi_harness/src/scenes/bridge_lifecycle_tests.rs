#![cfg(test)]

//! Behavioral Node.js `vm` virtual-clock test suite for `SP-F05`:
//! - Zero-poll `MutationObserver` + Frame-1 `FirstFrameReady` (zero 30ms `setInterval`, zero `window.onload` stall)
//! - `window.__fabushiSceneBridge === window.__FABUSHI_SCENE_HOST__` alias (early stub & full bridge)
//! - Mid-prewarm promotion via `clearPreloadFlag()` (zero self-suspend)
//! - `setHostScrollOwnership`, `setSwipeLockUntil`, `setEvicting` / `releaseWebGl` suppressing `webglcontextlost`
//! - Strict `0` active native rAFs / `0` active native timeouts / `0` active native intervals when paused
//! - `<= 1` rAF tick resume and `0` leaked timers/observers across 50 rapid pause/resume cycles

use std::process::Command;

use super::fapp_serve_helpers::SceneRuntimeCapability;
use super::runtime_html::SceneInteractionMode;
use super::tour_bridge::{
    SceneDprMode, SceneHostBridgeConfig, build_runtime_preload_shim_script_with_options,
    build_scene_host_bridge_script, scene_clear_preload_flag_js, scene_set_evicting_js,
    scene_set_host_scroll_ownership_js, scene_set_swipe_lock_until_js,
};

fn extract_script_bodies(html_fragment: &str) -> Vec<String> {
    let mut bodies = Vec::new();
    let mut rest = html_fragment;
    while let Some(start) = rest.find("<script>") {
        let after_open = &rest[start + "<script>".len()..];
        let Some(end) = after_open.find("</script>") else {
            break;
        };
        bodies.push(after_open[..end].to_string());
        rest = &after_open[end + "</script>".len()..];
    }
    bodies
}

fn node_available() -> bool {
    Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn sp_f05_rust_js_helpers_format_queue_safe_snippets() {
    let clear = scene_clear_preload_flag_js();
    assert!(clear.contains("clearPreloadFlag") && clear.contains("__FABUSHI_CMD_QUEUE__"));

    let scroll_on = scene_set_host_scroll_ownership_js(true);
    let scroll_off = scene_set_host_scroll_ownership_js(false);
    assert!(scroll_on.contains("setHostScrollOwnership(true)"));
    assert!(scroll_off.contains("setHostScrollOwnership(false)"));

    let lock = scene_set_swipe_lock_until_js(500);
    assert!(lock.contains("setSwipeLockUntil(500)") && lock.contains("__FABUSHI_CMD_QUEUE__"));

    let evict_on = scene_set_evicting_js(true);
    let evict_off = scene_set_evicting_js(false);
    assert!(evict_on.contains("setEvicting(true)"));
    assert!(evict_off.contains("setEvicting(false)"));
}

#[test]
fn sp_f05_bridge_lifecycle_zero_active_when_paused_and_fast_ready_in_node_vm() {
    if !node_available() {
        return;
    }
    let preload_head = build_runtime_preload_shim_script_with_options(true, SceneDprMode::Auto, true);
    let preload_bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "lifecycle-demo",
        events_url: "/s/tok/events",
        autoplay_tour: true,
        interaction_mode: SceneInteractionMode::Browse,
        tour_hint: None,
        is_playable_game: false,
        initial_muted: true,
        preload: true,
        dpr_mode: SceneDprMode::Auto,
        capability: SceneRuntimeCapability::Interactive3D,
    });
    let live_head = build_runtime_preload_shim_script_with_options(false, SceneDprMode::Auto, false);
    let live_bridge = build_scene_host_bridge_script(&SceneHostBridgeConfig {
        scene_slug: "live-demo",
        events_url: "/s/tok/events",
        autoplay_tour: true,
        interaction_mode: SceneInteractionMode::Browse,
        tour_hint: None,
        is_playable_game: false,
        initial_muted: false,
        preload: false,
        dpr_mode: SceneDprMode::Auto,
        capability: SceneRuntimeCapability::Interactive3D,
    });

    let dir = tempfile::tempdir().expect("tempdir");
    let ph = extract_script_bodies(&preload_head);
    let pb = extract_script_bodies(&preload_bridge);
    let lh = extract_script_bodies(&live_head);
    let lb = extract_script_bodies(&live_bridge);
    assert_eq!(ph.len(), 3);
    assert_eq!(pb.len(), 2);
    assert_eq!(lh.len(), 2);
    assert_eq!(lb.len(), 2);

    std::fs::write(dir.path().join("preload_cfg.js"), &ph[0]).unwrap();
    std::fs::write(dir.path().join("shim.js"), &ph[1]).unwrap();
    std::fs::write(dir.path().join("gov.js"), &ph[2]).unwrap();
    std::fs::write(dir.path().join("preload_bcfg.js"), &pb[0]).unwrap();
    std::fs::write(dir.path().join("bridge.js"), &pb[1]).unwrap();
    std::fs::write(dir.path().join("live_bcfg.js"), &lb[0]).unwrap();

    let harness = dir.path().join("run_lifecycle.js");
    std::fs::write(&harness, NODE_LIFECYCLE_HARNESS_JS).unwrap();

    let out = Command::new("node")
        .arg(&harness)
        .current_dir(dir.path())
        .output()
        .expect("run node lifecycle harness");
    assert!(
        out.status.success(),
        "Node SP-F05 lifecycle harness failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

const NODE_LIFECYCLE_HARNESS_JS: &str = r#"
const assert = require('assert');
const fs = require('fs');
const vm = require('vm');

const PRELOAD_CFG = fs.readFileSync('preload_cfg.js', 'utf8');
const SHIM_SRC = fs.readFileSync('shim.js', 'utf8');
const GOV_SRC = fs.readFileSync('gov.js', 'utf8');
const PRELOAD_BCFG = fs.readFileSync('preload_bcfg.js', 'utf8');
const LIVE_BCFG = fs.readFileSync('live_bcfg.js', 'utf8');
const BRIDGE_SRC = fs.readFileSync('bridge.js', 'utf8');

function createClockEnv(opts) {
  let nowMs = 1000;
  let nextTimerId = 1, nextRafId = 1;
  const timeouts = new Map();
  const intervals = new Map();
  const rafs = new Map();
  const winListeners = Object.create(null);
  const docListeners = Object.create(null);
  const events = [];
  const observers = [];
  let setIntervalCalls = 0;

  class MockMutationObserver {
    constructor(cb) { this.cb = cb; this.connected = false; observers.push(this); }
    observe() { this.connected = true; }
    disconnect() { this.connected = false; }
    trigger() { if (this.connected) this.cb([]); }
  }

  let loseCtxCalled = 0;
  let webglDrawCalls = 0;
  const mockGl = {
    drawElements: () => { webglDrawCalls += 1; },
    getExtension: (name) => name === 'WEBGL_lose_context' ? { loseContext: () => { loseCtxCalled += 1; } } : null
  };
  const canvasEl = {
    tagName: 'CANVAS', isConnected: true, style: {},
    hasAttribute: () => false, setAttribute: () => {}, focus: () => {},
    getContext: () => mockGl
  };

  let loaderEl = opts.withLoader ? {
    id: 'loader', tagName: 'DIV', isConnected: true, hidden: false,
    style: { display: 'block', opacity: '1' },
    classList: { _set: new Set(), add(c) { this._set.add(c); }, contains(c) { return this._set.has(c); } },
    hasAttribute: () => false, getAttribute: () => null,
    getBoundingClientRect: () => ({ width: 1280, height: 720 })
  } : null;

  const sandbox = {
    console, Math, Object, Array, Map, Set, WeakMap, RegExp, Number, String, Boolean, Promise, JSON, Reflect,
    parseInt, parseFloat, isFinite, queueMicrotask: (fn) => Promise.resolve().then(fn),
    MutationObserver: MockMutationObserver,
    Event: function(t) { this.type = t; },
    CustomEvent: function(t, init) { this.type = t; this.detail = init && init.detail; },
    KeyboardEvent: function(t, init) { this.type = t; Object.assign(this, init || {}); },
    performance: { now: () => nowMs },
    Date: { now: () => nowMs },
    setTimeout: (fn, ms) => {
      const id = nextTimerId++;
      timeouts.set(id, { fn, fireAt: nowMs + Math.max(0, Number(ms) || 0) });
      return id;
    },
    clearTimeout: (id) => { timeouts.delete(id); },
    setInterval: (fn, ms) => {
      setIntervalCalls += 1;
      const id = nextTimerId++;
      const step = Math.max(1, Number(ms) || 1);
      intervals.set(id, { fn, step, fireAt: nowMs + step });
      return id;
    },
    clearInterval: (id) => { intervals.delete(id); },
    requestAnimationFrame: (cb) => { const id = nextRafId++; rafs.set(id, cb); return id; },
    cancelAnimationFrame: (id) => { rafs.delete(id); },
    getComputedStyle: (el) => el.style || {},
    devicePixelRatio: 1.0, innerWidth: 1280, innerHeight: 720,
    fetch: (_url, init) => { events.push(JSON.parse(init.body)); return Promise.resolve(); },
    addEventListener: (ev, fn) => { (winListeners[ev] = winListeners[ev] || []).push(fn); },
    removeEventListener: (ev, fn) => { if (winListeners[ev]) winListeners[ev] = winListeners[ev].filter(f => f !== fn); },
    dispatchEvent: (ev) => { (winListeners[ev.type] || []).forEach(fn => fn(ev)); },
    focus: () => {}, postMessage: () => {},
    document: {
      readyState: opts.readyState || 'interactive',
      body: { children: loaderEl ? [loaderEl] : [], hasAttribute: () => false, setAttribute: () => {}, focus: () => {} },
      documentElement: {},
      activeElement: null,
      addEventListener: (ev, fn) => { (docListeners[ev] = docListeners[ev] || []).push(fn); },
      removeEventListener: (ev, fn) => { if (docListeners[ev]) docListeners[ev] = docListeners[ev].filter(f => f !== fn); },
      dispatchEvent: (ev) => { (docListeners[ev.type] || []).forEach(fn => fn(ev)); },
      querySelector: (sel) => {
        if (sel === 'canvas') return canvasEl;
        if (sel === 'script[type="module"]') return opts.esModule ? { type: 'module' } : null;
        return null;
      },
      querySelectorAll: (sel) => {
        if (sel === 'canvas') return [canvasEl];
        if (loaderEl && sel.includes('#loader')) return [loaderEl];
        return [];
      }
    }
  };
  sandbox.window = sandbox;
  const ctx = vm.createContext(sandbox);
  return {
    sandbox, ctx, timeouts, intervals, rafs, events, observers, loaderEl, mockGl,
    getNow: () => nowMs,
    getLoseCtxCalled: () => loseCtxCalled,
    getWebglDrawCalls: () => webglDrawCalls,
    getConnectedObservers: () => observers.filter(o => o.connected).length,
    getSetIntervalCalls: () => setIntervalCalls,
    fireWinEvent: (type, ev) => { (winListeners[type] || []).forEach(fn => fn(ev)); },
    tickRaf: (dt) => {
      nowMs += dt;
      const batch = Array.from(rafs.entries());
      rafs.clear();
      for (const [, cb] of batch) cb(nowMs);
    },
    advanceClock: (totalMs, stepMs) => {
      const step = stepMs || 16;
      for (let elapsed = 0; elapsed < totalMs; elapsed += step) {
        nowMs += step;
        for (const [id, t] of Array.from(timeouts.entries())) {
          if (timeouts.has(id) && nowMs >= t.fireAt) { timeouts.delete(id); t.fn(); }
        }
        for (const [id, iv] of Array.from(intervals.entries())) {
          if (intervals.has(id) && nowMs >= iv.fireAt) { iv.fireAt += iv.step; iv.fn(); }
        }
      }
    }
  };
}

async function runAll() {
  // 1. Zero-poll MutationObserver + Frame-1 immediate FirstFrameReady (NO window.onload stall, NO 30ms setInterval!)
  {
    const env = createClockEnv({ esModule: true, readyState: 'interactive', withLoader: true });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    // Early stub MUST alias window.__fabushiSceneBridge === window.__FABUSHI_SCENE_HOST__!
    assert.strictEqual(env.sandbox.__fabushiSceneBridge, env.sandbox.__FABUSHI_SCENE_HOST__);

    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    assert.strictEqual(env.sandbox.__fabushiSceneBridge, env.sandbox.__FABUSHI_SCENE_HOST__);
    assert.strictEqual(typeof env.sandbox.__fabushiSceneBridge.suspendView, 'function');
    assert.strictEqual(typeof env.sandbox.__fabushiSceneBridge.clearPreloadFlag, 'function');
    assert.strictEqual(typeof env.sandbox.__fabushiSceneBridge.setHostScrollOwnership, 'function');
    assert.strictEqual(typeof env.sandbox.__fabushiSceneBridge.setSwipeLockUntil, 'function');
    assert.strictEqual(typeof env.sandbox.__fabushiSceneBridge.setEvicting, 'function');

    // Flush microtask so awaitReadyThenLoader starts
    await Promise.resolve();
    assert.strictEqual(env.getSetIntervalCalls(), 0, 'MUST NOT spawn 30ms/25ms setInterval reflow polling!');
    assert.ok(env.observers.some(o => o.connected), 'MutationObserver must watch loader dismissal');

    // Scene paints Frame 1 while readyState is STILL 'interactive' (window.onload NEVER fires!)
    env.sandbox.requestAnimationFrame(() => {});
    env.tickRaf(16);
    // Still blocked by visible #loader
    assert.strictEqual(env.events.some(e => e.kind === 'first_frame_ready'), false);

    // Dismiss #loader via style.opacity = '0' and notify MutationObserver -> immediate FirstFrameReady!
    env.loaderEl.style.opacity = '0';
    env.observers.forEach(o => o.trigger());
    assert.strictEqual(env.events.some(e => e.kind === 'first_frame_ready'), true, 'emits FirstFrameReady on Frame 1 + loader dismiss WITHOUT window.onload!');
    assert.strictEqual(env.observers.some(o => o.connected), false, 'MutationObserver disconnected on settle');
  }

  // 2. Mid-prewarm promotion via clearPreloadFlag() prevents self-suspension on FirstFrameReady
  {
    const env = createClockEnv({ esModule: true, readyState: 'interactive', withLoader: false });
    vm.runInContext(PRELOAD_CFG, env.ctx);
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    // Call clearPreloadFlag() BEFORE full bridge loads (exercises early command queue!)
    env.sandbox.__fabushiSceneBridge.clearPreloadFlag();
    vm.runInContext(PRELOAD_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();

    let frames = 0;
    env.sandbox.requestAnimationFrame(function loop() { frames += 1; env.sandbox.requestAnimationFrame(loop); });
    env.tickRaf(16);
    assert.strictEqual(env.events.some(e => e.kind === 'first_frame_ready'), true);
    assert.strictEqual(env.sandbox.__fabushiSceneBridge.getState().suspended, false, 'promoted slot MUST NOT self-suspend!');
    assert.strictEqual(env.sandbox.__FABUSHI_RUNTIME_SHIM__.isRafFrozen(), false);
    env.tickRaf(16);
    assert.strictEqual(frames, 2, 'promoted slot keeps animating');
  }

  // 3. Strict 0 active rAF / 0 WebGL draw calls / 0 timers / 0 observers when paused,
  //    <= 1 tick resume, and 0 leaks across 50 rapid pause/resume cycles
  {
    const env = createClockEnv({ esModule: false, readyState: 'complete', withLoader: false });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();
    env.tickRaf(16); // emit FirstFrameReady

    const bridge = env.sandbox.__fabushiSceneBridge;
    const gl = env.mockGl;
    let rafTicks = 0, timeoutFires = 0, intervalFires = 0;
    env.sandbox.requestAnimationFrame(function anim() {
      rafTicks += 1;
      gl.drawElements();
      env.sandbox.requestAnimationFrame(anim);
    });
    env.sandbox.setTimeout(() => { timeoutFires += 1; }, 100);
    env.sandbox.setInterval(() => { intervalFires += 1; }, 50);

    // Pause -> MUST immediately cancel ALL native rAFs, ALL native timeouts, ALL native intervals, 0 observers!
    bridge.suspendView();
    assert.strictEqual(env.rafs.size, 0, 'strictly 0 active native rAFs when paused');
    assert.strictEqual(env.timeouts.size, 0, 'strictly 0 active native timeouts when paused');
    assert.strictEqual(env.intervals.size, 0, 'strictly 0 active native intervals when paused');
    assert.strictEqual(env.getConnectedObservers(), 0, 'strictly 0 connected MutationObservers when paused');

    // Advancing clock 5,000ms while paused MUST execute ZERO callbacks and ZERO WebGL draw calls!
    const r0 = rafTicks, d0 = env.getWebglDrawCalls(), t0 = timeoutFires, i0 = intervalFires;
    env.advanceClock(5000, 50);
    env.tickRaf(16);
    assert.strictEqual(rafTicks, r0, '0 rAF callbacks while paused');
    assert.strictEqual(env.getWebglDrawCalls(), d0, 'strictly 0 WebGL draw calls while paused');
    assert.strictEqual(timeoutFires, t0, '0 timeout callbacks while paused');
    assert.strictEqual(intervalFires, i0, '0 interval callbacks while paused');

    // Resume -> renders on the VERY NEXT single rAF tick (<= 1 tick)!
    bridge.resumeView();
    assert.strictEqual(env.rafs.size, 1, 'exactly 1 native rAF queued on resume');
    env.tickRaf(16);
    assert.strictEqual(rafTicks, r0 + 1, 'scene resumes within <= 1 rAF tick!');
    assert.strictEqual(env.getWebglDrawCalls(), d0 + 1, 'WebGL draw resumes immediately on next rAF tick');
    env.advanceClock(100, 25);
    assert.ok(timeoutFires > t0, 'deferred timeout fires after resume');
    assert.ok(intervalFires > i0, 'frozen interval resumes cleanly');

    // 50 rapid pause/resume cycles -> strictly 0 leaked timers, 0 leaked rAFs, 0 leaked observers!
    for (let c = 0; c < 50; c++) {
      bridge.suspendView();
      assert.strictEqual(env.rafs.size, 0, 'cycle ' + c + ' paused: 0 rAFs');
      assert.strictEqual(env.timeouts.size, 0, 'cycle ' + c + ' paused: 0 timeouts');
      assert.strictEqual(env.intervals.size, 0, 'cycle ' + c + ' paused: 0 intervals');
      assert.strictEqual(env.getConnectedObservers(), 0, 'cycle ' + c + ' paused: 0 connected MutationObservers');
      bridge.resumeView();
    }
    assert.strictEqual(env.rafs.size, 1, 'zero duplicate rAFs after 50 cycles');
    assert.ok(env.intervals.size <= 2, 'zero leaked intervals after 50 cycles (got ' + env.intervals.size + ')');
    assert.strictEqual(env.getConnectedObservers(), 0, 'zero leaked MutationObservers after 50 cycles');

    // Scroll ownership, swipe lock, and setEvicting / releaseWebGl context-loss suppression!
    const swipeCount = () => env.events.filter(e => e.kind === 'swipe_next' || e.kind === 'swipe_prev').length;
    const errorCount = () => env.events.filter(e => e.kind === 'error').length;

    bridge.setHostScrollOwnership(true);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 120, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(swipeCount(), 0, 'host scroll ownership suppresses wheel swipe');
    bridge.setHostScrollOwnership(false);

    bridge.setSwipeLockUntil(500);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 120, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(swipeCount(), 0, 'swipe lock suppresses wheel swipe during lock window');
    env.advanceClock(600, 100);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 120, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(swipeCount(), 1, 'wheel swipe works after swipe lock expires');

    bridge.setEvicting(true);
    env.fireWinEvent('webglcontextlost', { type: 'webglcontextlost' });
    assert.strictEqual(errorCount(), 0, 'setEvicting(true) suppresses webglcontextlost error');
    bridge.setEvicting(false);
    env.fireWinEvent('webglcontextlost', { type: 'webglcontextlost' });
    assert.strictEqual(errorCount(), 1, 'unexpected webglcontextlost still reports error when not evicting');

    bridge.releaseWebGl();
    env.fireWinEvent('webglcontextlost', { type: 'webglcontextlost' });
    assert.strictEqual(errorCount(), 1, 'releaseWebGl sets isEvicting=true and suppresses context-loss error');
  }

  // 4. P0-1 Regression: Early-stub queued resumeView, suspendView, and releaseWebGl replay cleanly with ZERO TDZ ReferenceError!
  {
    // 4a. Early-stub resumeView({ muted: false, autoTour: true }) BEFORE full bridge loads
    const env = createClockEnv({ esModule: true, readyState: 'interactive', withLoader: false });
    vm.runInContext(PRELOAD_CFG, env.ctx);
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    env.sandbox.__fabushiSceneBridge.resumeView({ muted: false, autoTour: true });
    assert.strictEqual(env.sandbox.__FABUSHI_CMD_QUEUE__.length, 1);

    vm.runInContext(PRELOAD_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    assert.strictEqual(env.sandbox.__FABUSHI_CMD_QUEUE__.length, 0, 'early command queue drained');
    const st = env.sandbox.__fabushiSceneBridge.getState();
    assert.strictEqual(st.suspended, false);
    assert.strictEqual(st.muted, false);
    assert.ok(
      env.events.some(e => e.kind === 'tour_state_changed'),
      'early-stub resumeView MUST reach emitTourState(true) without TDZ crash (events=' + JSON.stringify(env.events) + ')'
    );
    assert.strictEqual(env.events.some(e => e.kind === 'error'), false, 'zero errors on early resumeView replay');
    await Promise.resolve();
    env.sandbox.requestAnimationFrame(() => {});
    env.tickRaf(16);
    assert.ok(env.events.some(e => e.kind === 'first_frame_ready'), 'early resumed scene emits first_frame_ready cleanly');
  }
  {
    // 4b. Early-stub suspendView() BEFORE full bridge loads
    const env = createClockEnv({ esModule: true, readyState: 'interactive', withLoader: true });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    env.sandbox.__fabushiSceneBridge.suspendView();
    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();
    assert.strictEqual(env.sandbox.__fabushiSceneBridge.getState().suspended, true, 'early suspendView leaves bridge suspended');
    assert.strictEqual(env.rafs.size, 0, 'early suspendView leaves 0 active native rAFs');
    assert.strictEqual(env.timeouts.size, 0, 'early suspendView leaves 0 active native timeouts');
    assert.strictEqual(env.intervals.size, 0, 'early suspendView leaves 0 active native intervals');
    assert.strictEqual(env.getConnectedObservers(), 0, 'early suspendView leaves 0 connected MutationObservers');
    assert.strictEqual(env.events.some(e => e.kind === 'error'), false, 'zero errors on early suspendView replay');
  }
  {
    // 4c. Early-stub releaseWebGl() BEFORE full bridge loads
    const env = createClockEnv({ esModule: false, readyState: 'complete', withLoader: false });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    env.sandbox.__fabushiSceneBridge.releaseWebGl();
    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();
    const st = env.sandbox.__fabushiSceneBridge.getState();
    assert.strictEqual(st.suspended, true, 'early releaseWebGl leaves bridge suspended');
    assert.strictEqual(st.isEvicting, true, 'early releaseWebGl replays isEvicting=true without TDZ crash');
    assert.ok(env.getLoseCtxCalled() >= 1, 'early releaseWebGl invokes WEBGL_lose_context.loseContext()');
    assert.strictEqual(env.rafs.size, 0, 'early releaseWebGl leaves 0 active native rAFs');
    assert.strictEqual(env.timeouts.size, 0, 'early releaseWebGl leaves 0 active native timeouts');
    assert.strictEqual(env.intervals.size, 0, 'early releaseWebGl leaves 0 active native intervals');
    assert.strictEqual(env.getConnectedObservers(), 0, 'early releaseWebGl leaves 0 connected observers');
  }

  // 5. P2-2 Regression: readyRafId is tracked and cancelled by cleanupReadyWatch() on suspendView()
  {
    const env = createClockEnv({ esModule: false, readyState: 'complete', withLoader: false });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    // Flush microtask -> commitPostReadyFrame schedules readyRafId (1 pending native rAF before canvas painted)
    await Promise.resolve();
    assert.strictEqual(env.rafs.size, 1, '1-frame readyRafId scheduled before canvas paints');
    env.sandbox.__fabushiSceneBridge.suspendView();
    assert.strictEqual(env.rafs.size, 0, 'suspendView() MUST cancel pending readyRafId immediately');
    assert.strictEqual(env.timeouts.size, 0, 'suspendView() leaves 0 timers');
    env.tickRaf(16);
    assert.strictEqual(env.events.some(e => e.kind === 'first_frame_ready'), false, 'cancelled readyRafId must not fire while suspended');
    env.sandbox.__fabushiSceneBridge.resumeView();
    await Promise.resolve();
    env.tickRaf(16);
    assert.strictEqual(env.events.some(e => e.kind === 'first_frame_ready'), true, 'resuming cleanly restarts ready watch and emits first_frame_ready');
  }

  // 6. P1-7 Regression: setSwipeLockUntil trackpad inertia MUST NOT cause double-swipe on post-lock delta,
  //    AND wheel events while suspended MUST NOT schedule a stray wheelTimer!
  {
    const env = createClockEnv({ esModule: false, readyState: 'complete', withLoader: false });
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    vm.runInContext(LIVE_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();
    env.tickRaf(16);
    const bridge = env.sandbox.__fabushiSceneBridge;
    const swipeCount = () => env.events.filter(e => e.kind === 'swipe_next' || e.kind === 'swipe_prev').length;

    // Probe 3.4A: lock until t=now+200 (now=1016 -> lock until 1216); large inertia dy=200 at t+150 (blocked),
    // tiny incidental dy=5 at t+210 (after expiry) MUST produce 0 swipes!
    const tStart = env.getNow();
    bridge.setSwipeLockUntil(tStart + 200);
    env.advanceClock(150, 50);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 200, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(swipeCount(), 0, 'blocked wheel during swipe lock emits 0 swipes');
    env.advanceClock(60, 60);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 5, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(swipeCount(), 0, 'tiny post-lock wheel delta MUST NOT inherit pre-lock wheelAcc inertia!');

    // Probe 3.4B: wheel while suspended MUST schedule 0 timers and emit 0 swipes!
    bridge.suspendView();
    assert.strictEqual(env.timeouts.size, 0);
    env.fireWinEvent('wheel', { deltaMode: 0, deltaY: 160, preventDefault: () => {}, stopPropagation: () => {} });
    assert.strictEqual(env.timeouts.size, 0, 'wheel while suspended MUST NOT schedule wheelTimer');
    assert.strictEqual(swipeCount(), 0, 'wheel while suspended emits 0 swipes');
  }

  // 7. Reviewer 2 P2-1 Regression: Same-tick [resumeView, suspendView, resumeView] early queue on ES-module
  //    scene with active loader leaves strictly 0 leaked modFallbackTimer timers after suspendView()!
  {
    const env = createClockEnv({ esModule: true, readyState: 'interactive', withLoader: true });
    vm.runInContext(PRELOAD_CFG, env.ctx);
    vm.runInContext(SHIM_SRC, env.ctx);
    vm.runInContext(GOV_SRC, env.ctx);
    env.sandbox.__fabushiSceneBridge.resumeView({ muted: false, autoTour: true });
    env.sandbox.__fabushiSceneBridge.suspendView();
    env.sandbox.__fabushiSceneBridge.resumeView({ muted: false, autoTour: true });
    vm.runInContext(PRELOAD_BCFG, env.ctx);
    vm.runInContext(BRIDGE_SRC, env.ctx);
    await Promise.resolve();
    assert.ok(env.timeouts.size <= 2, 'same-tick triple toggle must not duplicate timers (got ' + env.timeouts.size + ')');
    env.sandbox.__fabushiSceneBridge.suspendView();
    assert.strictEqual(env.timeouts.size, 0, 'suspendView after same-tick [resume, suspend, resume] MUST leave 0 leaked timers');
    assert.strictEqual(env.rafs.size, 0, '0 active rAFs after suspendView');
    assert.strictEqual(env.getConnectedObservers(), 0, '0 connected MutationObservers after suspendView');
  }

  console.log('ALL SP-F05 BRIDGE LIFECYCLE TESTS PASSED!');
}

runAll().catch(err => { console.error(err); process.exit(1); });
"#;
