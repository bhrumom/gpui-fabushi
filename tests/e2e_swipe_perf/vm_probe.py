"""Genuine Node.js `vm` runtime probe engine for Fabushi injected scene JS.

Executes real extracted JavaScript (`tour_bridge_shim_js`, `webgl_governor_js`, `tour_bridge_js`)
— or synthetic mutated variants during `--self-audit` — inside `node:vm` against a deterministic
`VirtualClock`, `MockWebGL2RenderingContext`, `MockDOM`, `MockMutationObserver`, and
`MockWebKitBridge` to empirically assert SP-F01, SP-F02, SP-F05, and SP-F07 runtime contracts.
"""

from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any

from .common import REPO_ROOT, extract_scenes_js_bundle

NODE_VM_HARNESS_JS = r"""
'use strict';
const fs = require('fs');
const vm = require('vm');

const GL = {
  TEXTURE_2D: 0x0DE1, TEXTURE0: 0x84C0, RENDERBUFFER: 0x8D41,
  FRAMEBUFFER: 0x8D40, READ_FRAMEBUFFER: 0x8CA8, DRAW_FRAMEBUFFER: 0x8CA9,
  COLOR_ATTACHMENT0: 0x8CE0, DEPTH_ATTACHMENT: 0x8D00,
  DEPTH_COMPONENT: 0x1902, DEPTH_COMPONENT24: 0x81A6, DEPTH_COMPONENT32F: 0x8CAC,
  RGBA32F: 0x8814, RGB32F: 0x8815, RGBA16F: 0x881A, RGB16F: 0x881B, RGBA8: 0x8058,
  RGBA: 0x1908, RGB: 0x1907, UNSIGNED_BYTE: 0x1401, UNSIGNED_SHORT: 0x1403,
  UNSIGNED_INT: 0x1405, FLOAT: 0x1406, HALF_FLOAT: 0x140B,
  FRAGMENT_SHADER: 0x8B30, VERTEX_SHADER: 0x8B31, COMPILE_STATUS: 0x8B81, LINK_STATUS: 0x8B82,
  DEPTH_BUFFER_BIT: 0x0100, COLOR_BUFFER_BIT: 0x4000, TRIANGLES: 0x0004,
  MAX_TEXTURE_SIZE: 0x0D33, MAX_RENDERBUFFER_SIZE: 0x84E8, MAX_VIEWPORT_DIMS: 0x0D3A,
  VIEWPORT: 0x0BA2, SCISSOR_BOX: 0x0C10
};

const RealDate = Date;

function createSandbox(opts) {
  let nowMs = 1000;
  let nextTimerId = 1;
  let nextRafId = 1;
  const timers = new Map();
  const intervals = new Map();
  const rafQueue = new Map();
  const microtasks = [];
  const winListeners = new Map();
  const docListeners = new Map();
  const xpcEvents = [];
  const fetchEvents = [];
  const mutationObservers = [];
  let computedStyleCalls = 0;

  class MockDate extends RealDate {
    constructor(...args) {
      if (args.length === 0) super(nowMs);
      else super(...args);
    }
    static now() { return Math.floor(nowMs); }
  }

  function flushMicrotasks() {
    let steps = 0;
    while (microtasks.length > 0 && steps < 1024) {
      steps += 1;
      const fn = microtasks.shift();
      if (typeof fn === 'function') fn();
    }
  }

  function addEv(map, type, fn) {
    if (!map.has(type)) map.set(type, new Set());
    map.get(type).add(fn);
  }
  function remEv(map, type, fn) {
    if (map.has(type)) map.get(type).delete(fn);
  }
  function emitEv(map, type, ev) {
    const set = map.get(type);
    if (!set) return;
    for (const fn of Array.from(set)) {
      fn(ev);
    }
  }

  class Event {
    constructor(type, init) {
      this.type = type;
      this.defaultPrevented = false;
      this.propagationStopped = false;
      Object.assign(this, init || {});
    }
    preventDefault() { this.defaultPrevented = true; }
    stopPropagation() { this.propagationStopped = true; }
  }
  class CustomEvent extends Event {
    constructor(type, init) { super(type, init); this.detail = init ? init.detail : null; }
  }
  class KeyboardEvent extends Event {}

  class MockMutationObserver {
    constructor(cb) {
      this.cb = cb;
      this.observed = [];
      this.disconnected = false;
      mutationObservers.push(this);
    }
    observe(target, cfg) { this.observed.push({ target, cfg }); }
    disconnect() { this.disconnected = true; }
    trigger(records) {
      if (!this.disconnected) {
        this.cb(records || [], this);
        flushMicrotasks();
      }
    }
  }

  class MockWebGL2RenderingContext {
    constructor(canvas, ctxAttrs) {
      this.canvas = canvas;
      this.ctxAttrs = ctxAttrs || {};
      this.calls = [];
      this.drawCount = 0;
      this.shaderSources = new Map();
      this.boundTex = null;
      this.boundFbo = null;
      this.boundRb = null;
      this.boundProgram = null;
      this.texAllocations = [];
      this.viewportCalls = [];
      this.finishCalls = 0;
      this.flushCalls = 0;
    }
    get drawingBufferWidth() { return this.canvas.width; }
    get drawingBufferHeight() { return this.canvas.height; }
    isContextLost() { return false; }
    getParameter(pname) {
      if (pname === GL.MAX_TEXTURE_SIZE || pname === GL.MAX_RENDERBUFFER_SIZE) return 8192;
      if (pname === GL.MAX_VIEWPORT_DIMS) return new Int32Array([8192, 8192]);
      if (pname === GL.VIEWPORT) return new Int32Array([0, 0, this.canvas.width, this.canvas.height]);
      if (pname === 0x8869 || pname === 0x8872) return 16;
      return 0;
    }
    useProgram(p) { this.boundProgram = p || null; }
    texParameteri() {}
    pixelStorei() {}
    enable() {}
    disable() {}
    blendFunc() {}
    depthMask() {}
    colorMask() {}
    activeTexture(u) { this.calls.push(['activeTexture', u]); }
    bindTexture(t, tex) { if (t === GL.TEXTURE_2D) this.boundTex = tex; }
    deleteTexture() {}
    bindRenderbuffer(t, rb) { if (t === GL.RENDERBUFFER) this.boundRb = rb; }
    deleteRenderbuffer() {}
    bindFramebuffer(t, fbo) { this.boundFbo = fbo || null; this.calls.push(['bindFramebuffer', t, fbo]); }
    deleteFramebuffer() {}
    texImage2D() {
      if (arguments.length === 9) {
        this.texAllocations.push({
          fn: 'texImage2D', internalFmt: arguments[2], w: arguments[3], h: arguments[4],
          fmt: arguments[6], type: arguments[7], isNull: arguments[8] === null
        });
      }
    }
    texSubImage2D() {}
    texStorage2D(t, lvls, ifmt, w, h) {
      this.texAllocations.push({ fn: 'texStorage2D', internalFmt: ifmt, w, h, levels: lvls });
    }
    generateMipmap() {}
    renderbufferStorage(t, ifmt, w, h) {
      this.texAllocations.push({ fn: 'renderbufferStorage', internalFmt: ifmt, w, h, samples: 0 });
    }
    renderbufferStorageMultisample(t, samples, ifmt, w, h) {
      this.texAllocations.push({ fn: 'renderbufferStorageMultisample', internalFmt: ifmt, w, h, samples });
    }
    framebufferTexture2D() {}
    framebufferRenderbuffer() {}
    viewport(x, y, w, h) { this.viewportCalls.push([x, y, w, h]); }
    scissor() {}
    clear() {}
    drawElements() { this.drawCount += 1; }
    drawArrays() { this.drawCount += 1; }
    drawElementsInstanced() { this.drawCount += 1; }
    drawArraysInstanced() { this.drawCount += 1; }
    finish() { this.finishCalls += 1; }
    flush() { this.flushCalls += 1; }
    createShader(type) { return { __id: Math.random(), type }; }
    shaderSource(sh, src) { this.shaderSources.set(sh, src); }
    compileShader() {}
    getShaderParameter(sh, pname) { return pname === GL.COMPILE_STATUS ? true : 0; }
    attachShader() {}
    detachShader() {}
    createProgram() { return { __prog: true }; }
    linkProgram() {}
    getProgramParameter(p, pname) { return pname === GL.LINK_STATUS ? true : 0; }
    deleteProgram() {}
    getExtension(name) {
      if (name === 'WEBGL_lose_context') return { loseContext() {} };
      return {};
    }
  }
  Object.assign(MockWebGL2RenderingContext.prototype, GL);

  class MockElement {
    constructor(tag, id) {
      this.tagName = tag.toUpperCase();
      this.nodeName = this.tagName;
      this.nodeType = 1;
      this.id = id || '';
      this.className = '';
      this.hidden = false;
      this.isConnected = true;
      this.style = { opacity: '1', display: 'block', visibility: 'visible', width: '1280px', height: '720px' };
      this.attrs = new Map();
      this.children = [];
      this.classList = {
        _set: new Set(),
        add(c) { this._set.add(c); },
        remove(c) { this._set.delete(c); },
        contains(c) { return this._set.has(c); }
      };
    }
    hasAttribute(k) { return this.attrs.has(k); }
    getAttribute(k) { return this.attrs.get(k) || null; }
    setAttribute(k, v) { this.attrs.set(k, String(v)); }
    getBoundingClientRect() {
      const hidden = this.hidden || this.style.display === 'none' || this.style.opacity === '0';
      return hidden ? { width: 0, height: 0 } : { width: 1280, height: 720 };
    }
    focus() {}
    click() {}
    dispatchEvent() { return true; }
  }

  class HTMLCanvasElement extends MockElement {
    constructor() {
      super('canvas', 'main-canvas');
      this._w = 300;
      this._h = 150;
      this.widthMutations = [];
    }
    get width() { return this._w; }
    set width(v) { this._w = v | 0; this.widthMutations.push({ t: nowMs, w: this._w, h: this._h }); }
    get height() { return this._h; }
    set height(v) { this._h = v | 0; this.widthMutations.push({ t: nowMs, w: this._w, h: this._h }); }
    get clientWidth() { return 1280; }
    get clientHeight() { return 720; }
    getContext(kind, attrs) {
      if (kind === 'webgl2' || kind === 'webgl') {
        if (!this._gl) this._gl = new MockWebGL2RenderingContext(this, attrs);
        return this._gl;
      }
      return {};
    }
  }

  const origBindFbo = MockWebGL2RenderingContext.prototype.bindFramebuffer;
  const origViewport = MockWebGL2RenderingContext.prototype.viewport;
  const origScissor = MockWebGL2RenderingContext.prototype.scissor;
  const origActiveTex = MockWebGL2RenderingContext.prototype.activeTexture;
  const origBindTex = MockWebGL2RenderingContext.prototype.bindTexture;
  const origDrawElements = MockWebGL2RenderingContext.prototype.drawElements;

  const canvas = new HTMLCanvasElement();
  const loaderEl = new MockElement('div', 'loader');
  const body = new MockElement('body', 'body');
  body.children = [loaderEl, canvas];

  const documentObj = {
    readyState: opts.readyState || 'interactive',
    activeElement: body,
    body: body,
    documentElement: body,
    addEventListener(t, fn) { addEv(docListeners, t, fn); },
    removeEventListener(t, fn) { remEv(docListeners, t, fn); },
    dispatchEvent(ev) { emitEv(docListeners, ev.type, ev); flushMicrotasks(); return true; },
    querySelector(sel) {
      if (sel === 'canvas') return canvas;
      if (sel === 'script[type="module"]') return opts.hasModuleScript ? { tagName: 'SCRIPT' } : null;
      if (sel === 'video') return null;
      return null;
    },
    querySelectorAll(sel) {
      if (sel.includes('#loader')) return opts.withLoader ? [loaderEl] : [];
      if (sel === 'canvas') return [canvas];
      return [];
    },
    createElement(tag) {
      return tag.toLowerCase() === 'canvas' ? new HTMLCanvasElement() : new MockElement(tag);
    }
  };

  const sandbox = {
    console,
    Math, Number, String, Boolean, Object, Array, Map, Set, WeakMap, WeakSet, RegExp, Date: MockDate, JSON, Promise, Error,
    parseInt, parseFloat, isFinite, isNaN, ArrayBuffer, Uint8Array, Int32Array, Uint16Array, Uint32Array, Float32Array,
    Event, CustomEvent, KeyboardEvent,
    MutationObserver: MockMutationObserver,
    HTMLCanvasElement,
    WebGL2RenderingContext: MockWebGL2RenderingContext,
    WebGLRenderingContext: MockWebGL2RenderingContext,
    document: documentObj,
    performance: { now: () => nowMs },
    innerWidth: 1280,
    innerHeight: 720,
    devicePixelRatio: opts.nativeDpr || 2.0,
    location: { href: 'http://127.0.0.1:47301/s/tok/fapp/test/index.html', search: '' },
    navigator: { userAgent: 'FabushiTest/2.69' },
    webkit: {
      messageHandlers: {
        fabushiScene: {
          postMessage(raw) {
            try { xpcEvents.push(JSON.parse(raw)); } catch (_) { xpcEvents.push({ raw }); }
          }
        }
      }
    },
    fetch(url, init) {
      if (init && init.body) {
        try { fetchEvents.push(JSON.parse(init.body)); } catch (_) {}
      }
      return Promise.resolve({ ok: true });
    },
    getComputedStyle(el) {
      computedStyleCalls += 1;
      return {
        display: el.hidden ? 'none' : (el.style.display || 'block'),
        visibility: el.style.visibility || 'visible',
        opacity: el.style.opacity !== undefined ? String(el.style.opacity) : '1',
        pointerEvents: 'auto'
      };
    },
    requestAnimationFrame(cb) {
      const id = nextRafId++;
      rafQueue.set(id, cb);
      return id;
    },
    cancelAnimationFrame(id) { rafQueue.delete(id); },
    setTimeout(cb, ms) {
      const id = nextTimerId++;
      timers.set(id, { cb, at: nowMs + Math.max(0, Number(ms) || 0) });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
    setInterval(cb, ms) {
      const id = nextTimerId++;
      const step = Math.max(1, Number(ms) || 16);
      intervals.set(id, { cb, step, at: nowMs + step });
      return id;
    },
    clearInterval(id) { intervals.delete(id); },
    queueMicrotask(cb) { if (typeof cb === 'function') microtasks.push(cb); },
    addEventListener(t, fn) { addEv(winListeners, t, fn); },
    removeEventListener(t, fn) { remEv(winListeners, t, fn); },
    dispatchEvent(ev) { emitEv(winListeners, ev.type, ev); flushMicrotasks(); return true; },
    focus() {},
    postMessage() {},
  };
  sandbox.window = sandbox;
  sandbox.self = sandbox;
  sandbox.globalThis = sandbox;

  const ctx = vm.createContext(sandbox);

  function tickFrame(dtMs) {
    nowMs += dtMs;
    // Fire due timeouts
    for (const [id, t] of Array.from(timers.entries())) {
      if (t.at <= nowMs) {
        timers.delete(id);
        t.cb();
      }
    }
    flushMicrotasks();
    // Fire due intervals (1 tick per advance)
    for (const [id, iv] of Array.from(intervals.entries())) {
      if (iv.at <= nowMs) {
        iv.at = nowMs + iv.step;
        iv.cb();
      }
    }
    flushMicrotasks();
    // Fire queued rAFs
    const batch = Array.from(rafQueue.entries());
    rafQueue.clear();
    for (const [, cb] of batch) {
      cb(nowMs);
    }
    flushMicrotasks();
  }

  function advanceMs(totalMs, stepMs) {
    const step = stepMs || 16.67;
    let rem = totalMs;
    while (rem > 0) {
      const dt = Math.min(step, rem);
      tickFrame(dt);
      rem -= dt;
    }
  }

  return {
    ctx, sandbox, canvas, loaderEl, xpcEvents, fetchEvents,
    timers, intervals, rafQueue, winListeners, docListeners, mutationObservers,
    getNow: () => nowMs,
    getComputedStyleCalls: () => computedStyleCalls,
    resetComputedStyleCalls: () => { computedStyleCalls = 0; },
    flushMicrotasks, tickFrame, advanceMs,
    origProtos: {
      bindFramebuffer: origBindFbo,
      viewport: origViewport,
      scissor: origScissor,
      activeTexture: origActiveTex,
      bindTexture: origBindTex,
      drawElements: origDrawElements,
    }
  };
}

function getBridgeApi(sandbox) {
  return sandbox.__fabushiSceneBridge || sandbox.__FABUSHI_SCENE_HOST__ || null;
}

function bootScripts(env, payload, shimCfg, bridgeCfg) {
  env.sandbox.__FABUSHI_SHIM_CFG__ = shimCfg;
  env.sandbox.__FABUSHI_BRIDGE_CFG__ = bridgeCfg;
  if (payload.shim) { vm.runInContext(payload.shim, env.ctx, { filename: 'shim.js' }); env.flushMicrotasks(); }
  if (payload.gov) { vm.runInContext(payload.gov, env.ctx, { filename: 'gov.js' }); env.flushMicrotasks(); }
  if (payload.bridge) { vm.runInContext(payload.bridge, env.ctx, { filename: 'bridge.js' }); env.flushMicrotasks(); }
  env.flushMicrotasks();
}

async function drainAllMicrotasks(env) {
  for (let i = 0; i < 4; i++) {
    env.flushMicrotasks();
    await Promise.resolve();
  }
  env.flushMicrotasks();
}

async function runScenario(payload) {
  const scenario = payload.scenario;
  const cfg = payload.config || {};

  if (scenario === 'sanity') {
    const env = createSandbox({ nativeDpr: 2.0 });
    return { ok: true, now: env.getNow(), hasWebGL2: typeof env.sandbox.WebGL2RenderingContext === 'function' };
  }

  if (scenario === 'dpr_bypass_and_budget') {
    const mode = cfg.mode || 'auto';
    const isCrisp = mode === 'crisp';
    const env = createSandbox({ nativeDpr: 2.0 });
    bootScripts(env, payload, {
      muted: true, dprMode: mode, preload: false,
      aot: {
        gpuLoadScore: 96,
        staticDprCap: isCrisp ? 2.0 : (mode === 'extreme' ? 0.62 : (mode === 'turbo' ? 0.75 : 0.88)),
        shadowMapCap: isCrisp ? 4096 : 1024,
        downgradeFloatRt: !isCrisp,
        disableAa: !isCrisp,
        msaaCap: isCrisp ? 16 : 0,
        finishToFlush: true,
        capShaderLoops: !isCrisp
      }
    }, { slug: 'dpr-bypass', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: false });
    const gl = env.canvas.getContext('webgl2', { antialias: true, preserveDrawingBuffer: true });
    // Scene completely ignores window.devicePixelRatio and forces 1920x1080 backing buffer
    env.canvas.width = 1920;
    env.canvas.height = 1080;
    gl.viewport(0, 0, env.canvas.width, env.canvas.height);
    const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const stats = gov && typeof gov.getStats === 'function' ? gov.getStats() : null;
    const actualW = env.canvas.width;
    const actualH = env.canvas.height;
    const actualPixels = actualW * actualH;
    const vpLast = gl.viewportCalls[gl.viewportCalls.length - 1] || [0, 0, 0, 0];
    const vpPixels = vpLast[2] * vpLast[3];
    const effectivePixels = Math.min(actualPixels, vpPixels > 0 ? vpPixels : actualPixels);
    return {
      ok: true,
      mode,
      version: stats ? stats.version : null,
      actualW, actualH, actualPixels,
      vpLast, vpPixels, effectivePixels,
      budgetScaled: effectivePixels < 1920 * 1080 * 0.85,
      preserveDbDisabled: gl.ctxAttrs.preserveDrawingBuffer === false,
      antialiasDisabled: gl.ctxAttrs.antialias === false,
      stats
    };
  }

  if (scenario === 'adaptive_drs_hysteresis') {
    const env = createSandbox({ nativeDpr: 2.0 });
    bootScripts(env, payload, {
      muted: true, dprMode: 'auto', preload: false,
      aot: {
        gpuLoadScore: 95, staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true,
        disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true
      }
    }, { slug: 'drs-test', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: false });
    const gl = env.canvas.getContext('webgl2', {});
    env.canvas.width = 1126;
    env.canvas.height = 634;
    const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    let midDrawResizeCount = 0;
    let isDrawing = false;
    const origMutLen = () => env.canvas.widthMutations.length;
    // Register a scene rAF loop that draws and detects mid-draw width changes
    function onFrame() {
      const beforeMut = origMutLen();
      isDrawing = true;
      gl.drawElements(GL.TRIANGLES, 6, GL.UNSIGNED_SHORT, 0);
      if (origMutLen() !== beforeMut) midDrawResizeCount += 1;
      isDrawing = false;
      env.sandbox.requestAnimationFrame(onFrame);
    }
    env.sandbox.requestAnimationFrame(onFrame);
    // Prime visual ready so DRS monitors steady frames
    if (env.sandbox.__FABUSHI_RUNTIME_SHIM__ && env.sandbox.__FABUSHI_RUNTIME_SHIM__.markVisualReady) {
      env.sandbox.__FABUSHI_RUNTIME_SHIM__.markVisualReady();
    }
    const initStats = gov.getStats();
    const drsHistory = [initStats.drsScale];
    // Feed 2.4s of slow 45ms frames (~22 FPS < 35 FPS)
    for (let i = 0; i < 54; i++) {
      env.tickFrame(45);
      if (gov && typeof gov.recordFrame === 'function') gov.recordFrame(45);
      drsHistory.push(gov.getStats().drsScale);
    }
    const afterSlowDrs = gov.getStats().drsScale;
    const stepDownsDuringCooldown = new Set();
    // Next 2.0s still slow — cooldown >= 3s should prevent thrashing step-downs every frame
    const drsBeforeCooldownCheck = afterSlowDrs;
    let transitionsIn2s = 0;
    let prevDrs = drsBeforeCooldownCheck;
    for (let i = 0; i < 40; i++) {
      env.tickFrame(45);
      if (gov && typeof gov.recordFrame === 'function') gov.recordFrame(45);
      const cur = gov.getStats().drsScale;
      if (Math.abs(cur - prevDrs) > 0.001) {
        transitionsIn2s += 1;
        stepDownsDuringCooldown.add(cur);
        prevDrs = cur;
      }
    }
    return {
      ok: true,
      version: initStats.version,
      initialDrs: initStats.drsScale,
      afterSlowDrs,
      steppedDown: afterSlowDrs < initStats.drsScale - 0.01,
      midDrawResizeCount,
      transitionsIn2s,
      finalStats: gov.getStats()
    };
  }

  if (scenario === 'crisp_zero_overhead') {
    const env = createSandbox({ nativeDpr: 2.0 });
    bootScripts(env, payload, {
      muted: true, dprMode: 'crisp', preload: false,
      aot: {
        gpuLoadScore: 95, staticDprCap: 2.0, shadowMapCap: 4096, downgradeFloatRt: false,
        disableAa: false, msaaCap: 16, finishToFlush: true, capShaderLoops: false
      }
    }, { slug: 'crisp-test', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: false });
    const gl = env.canvas.getContext('webgl2', { antialias: true });
    const proto = Object.getPrototypeOf(gl);
    const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    return {
      ok: true,
      isActive: gov ? gov.isActive() : null,
      bindFramebufferUnwrapped: proto.bindFramebuffer === env.origProtos.bindFramebuffer && gl.bindFramebuffer === env.origProtos.bindFramebuffer,
      viewportUnwrapped: proto.viewport === env.origProtos.viewport && gl.viewport === env.origProtos.viewport,
      scissorUnwrapped: proto.scissor === env.origProtos.scissor && gl.scissor === env.origProtos.scissor,
      activeTextureUnwrapped: proto.activeTexture === env.origProtos.activeTexture && gl.activeTexture === env.origProtos.activeTexture,
      bindTextureUnwrapped: proto.bindTexture === env.origProtos.bindTexture && gl.bindTexture === env.origProtos.bindTexture,
      drawElementsUnwrapped: proto.drawElements === env.origProtos.drawElements && gl.drawElements === env.origProtos.drawElements,
    };
  }

  if (scenario === 'glsl_evasion_12_patterns') {
    const env = createSandbox({ nativeDpr: 2.0 });
    bootScripts(env, payload, {
      muted: true, dprMode: 'auto', preload: false,
      aot: {
        gpuLoadScore: 96, staticDprCap: 0.88, shadowMapCap: 1024, downgradeFloatRt: true,
        disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true
      }
    }, { slug: 'glsl-test', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: false });
    const gov = env.sandbox.__FABUSHI_WEBGL_GOVERNOR__;
    const opt = (src) => gov.optimizeFragmentGlsl(src);

    const cases = {
      uZeroPlus: opt(`precision highp float; uniform int uZero; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for (int i = 0 + uZero; i < 90; i++) { float t = float(i); c += raymarch(ro + rd * t); } gl_FragColor=vec4(c,1.); }`),
      uZeroDirect: opt(`precision highp float; uniform int uZero; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for (int i = uZero; i < 214; i++) { c += volumetric(ro + rd * float(i)); } gl_FragColor=vec4(c,1.); }`),
      uN0Direct: opt(`precision highp float; uniform int uN0; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for (int it = uN0; it < 190; it++) { c += raymarch(ro + rd * float(it)); } gl_FragColor=vec4(c,1.); }`),
      symConv16: opt(`precision highp float; uniform sampler2D tDepth; uniform vec2 uTexel; void main(){ float occ=0.; for (int j = -16; j <= 16; j++) { for (int i = -16; i <= 16; i++) { occ += texture2D(tDepth, vec2(float(i),float(j))*uTexel).r; } } gl_FragColor=vec4(occ); }`),
      symConv24: opt(`precision highp float; uniform sampler2D tDepth; uniform vec2 uTexel; void main(){ float occ=0.; for (int i = -24; i <= 24; i++) { occ += texture2D(tDepth, vec2(float(i),0.)*uTexel).r; } gl_FragColor=vec4(occ); }`),
      oneToLt48: opt(`precision highp float; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for (int i = 1; i < 48; i++) { c += cloudDeck(ro + rd * float(i)); } gl_FragColor=vec4(c,1.); }`),
      spacedLoop: opt(`precision highp float; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for ( int vi = 0 ; vi < 400 ; vi ++ ) { c += cloud(ro + rd * float(vi)); } gl_FragColor=vec4(c,1.); }`),
      exprSamplesPlus: opt(`precision highp float; const int SAMPLES = 48; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); for (int i = 0; i < SAMPLES + 24; i++) { c += volumetric(ro + rd * float(i)); } gl_FragColor=vec4(c,1.); }`),
      bvhNodes: opt(`precision highp float; uniform sampler2D uNodes; void main(){ vec3 col=vec3(0.); for (int i = 0; i < 600; i++) { vec4 n = fetch(uNodes, i); col += n.rgb; } gl_FragColor=vec4(col,1.); }`),
      preserveLights: opt(`precision highp float; uniform vec4 uLights[32]; uniform vec3 ro, rd; void main(){ vec3 c=vec3(0.); float t=tMax; for (int i = 0; i < 32; i++) { c += uLights[i].rgb; } gl_FragColor=vec4(c,1.); }`),
      preserveSimple: opt(`precision highp float; void main(){ float x=0.; for (int i = 0; i < 6; i++) { x += float(i); } gl_FragColor=vec4(x); }`),
    };

    // Also test oversized RT clamping (4096x2048 HalfFloat RT in auto mode) + boundary allocations
    const gl = env.canvas.getContext('webgl2', {});
    const bigTex = { __tex: 'big' };
    gl.bindTexture(GL.TEXTURE_2D, bigTex);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 4096, 2048, 0, GL.RGBA, GL.HALF_FLOAT, null);
    const bigAlloc = gl.texAllocations[gl.texAllocations.length - 1] || null;

    // 1D 256x1 RGBA32F data LUT must be preserved untouched
    const lutTex = { __tex: 'lut1d' };
    gl.bindTexture(GL.TEXTURE_2D, lutTex);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 256, 1, 0, GL.RGBA, GL.FLOAT, null);
    const lutAlloc = gl.texAllocations[gl.texAllocations.length - 1] || null;

    // 2D 1024x1024 RGBA32F RT must downgrade to RGBA16F
    const rtFloatTex = { __tex: 'rt2dFloat' };
    gl.bindTexture(GL.TEXTURE_2D, rtFloatTex);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.RGBA32F, 1024, 1024, 0, GL.RGBA, GL.FLOAT, null);
    const rtFloatAlloc = gl.texAllocations[gl.texAllocations.length - 1] || null;

    // 4096x4096 DEPTH_COMPONENT24 shadow map must clamp <= 1024x1024
    const shadowTex = { __tex: 'shadow4k' };
    gl.bindTexture(GL.TEXTURE_2D, shadowTex);
    gl.texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT24, 4096, 4096, 0, GL.DEPTH_COMPONENT, GL.UNSIGNED_INT, null);
    const shadowAlloc = gl.texAllocations[gl.texAllocations.length - 1] || null;

    // Vertex shader with 64-iteration bone loop must remain 100% untouched
    const vs = gl.createShader(GL.VERTEX_SHADER);
    const vsSrc = 'attribute vec3 pos; uniform vec3 bones[64]; void main() { vec3 p = pos; for (int i = 0; i < 64; i++) { p += bones[i]; } gl_Position = vec4(p, 1.0); }';
    gl.shaderSource(vs, vsSrc);

    return {
      ok: true,
      cases,
      uZeroPlusCapped: !/<\s*90\b/.test(cases.uZeroPlus),
      uZeroDirectCapped: !/<\s*214\b/.test(cases.uZeroDirect),
      uN0DirectCapped: !/<\s*190\b/.test(cases.uN0Direct),
      symConv16Capped: !/<=\s*16\b/.test(cases.symConv16) || /\+=\s*[2-9]/.test(cases.symConv16),
      symConv24Capped: !/<=\s*24\b/.test(cases.symConv24) || /\+=\s*[2-9]/.test(cases.symConv24),
      oneToLt48Capped: !/<\s*48\b/.test(cases.oneToLt48),
      spacedLoopCapped: !/<\s*400\b/.test(cases.spacedLoop),
      exprSamplesCapped: !/SAMPLES\s*\+\s*24/.test(cases.exprSamplesPlus) || /const\s+int\s+SAMPLES\s*=\s*(?:[1-9]|1\d|2[0-4])\s*;/.test(cases.exprSamplesPlus),
      bvhNodesCapped: !/<\s*600\b/.test(cases.bvhNodes),
      lightsPreserved: /<\s*32\b/.test(cases.preserveLights),
      simplePreserved: /<\s*6\b/.test(cases.preserveSimple),
      bigRtAlloc: bigAlloc,
      bigRtClamped: !!(bigAlloc && (bigAlloc.w < 4096 || bigAlloc.h < 2048)),
      lut1dPreserved: !!(lutAlloc && lutAlloc.w === 256 && lutAlloc.h === 1 && lutAlloc.internalFmt === GL.RGBA32F),
      rt2dFloatDowngraded: !!(rtFloatAlloc && rtFloatAlloc.internalFmt === GL.RGBA16F),
      shadowMap4kClamped: !!(shadowAlloc && shadowAlloc.w <= 1024 && shadowAlloc.h <= 1024),
      vertexShaderUntouched: gl.shaderSources.get(vs) === vsSrc,
      govStats: gov.getStats()
    };
  }

  if (scenario === 'bridge_fast_ready_and_lifecycle') {
    const env = createSandbox({ nativeDpr: 2.0, withLoader: true, hasModuleScript: true, readyState: 'interactive' });
    bootScripts(env, payload, {
      muted: true, dprMode: 'auto', preload: true,
      aot: { gpuLoadScore: 80, staticDprCap: 1.0, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true }
    }, { slug: 'bridge-test', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: true });
    await drainAllMicrotasks(env);

    const api = getBridgeApi(env.sandbox);
    // 1. Mid-prewarm promotion BEFORE Frame 1 finishes: strictly require clearPreloadFlag()
    const hasClearPreload = !!(api && typeof api.clearPreloadFlag === 'function');
    if (hasClearPreload) api.clearPreloadFlag();

    // Register a scene frame so paintedFrames advances
    env.sandbox.requestAnimationFrame(() => {});
    // Advance 300ms while loader is visible and check MutationObserver vs 30ms polling reflows
    env.resetComputedStyleCalls();
    env.advanceMs(300, 30);
    const styleCallsWhileLoading = env.getComputedStyleCalls();
    const hasMutationObserver = env.mutationObservers.length > 0;

    // Dismiss loader & notify MutationObserver
    env.loaderEl.style.opacity = '0';
    env.loaderEl.hidden = true;
    for (const mo of env.mutationObservers) mo.trigger([{ type: 'attributes', target: env.loaderEl }]);
    await drainAllMicrotasks(env);
    env.advanceMs(100, 16);

    const firstFrameEvents = env.xpcEvents.filter(e => e.kind === 'first_frame_ready');
    const stAfterPromote = api && typeof api.getState === 'function' ? api.getState() : null;

    // 2. setEvicting(true) suppresses false webglcontextlost error
    const errBefore = env.xpcEvents.filter(e => e.kind === 'error').length;
    const hasSetEvicting = !!(api && typeof api.setEvicting === 'function');
    if (hasSetEvicting) api.setEvicting(true);
    env.sandbox.dispatchEvent(new env.sandbox.Event('webglcontextlost'));
    const errAfterEvict = env.xpcEvents.filter(e => e.kind === 'error').length;

    // 3. setHostScrollOwnership(true) disables JS wheel swipe
    const swipesBefore = env.xpcEvents.filter(e => e.kind === 'swipe_next' || e.kind === 'swipe_prev').length;
    const hasHostScroll = !!(api && typeof api.setHostScrollOwnership === 'function');
    if (hasHostScroll) api.setHostScrollOwnership(true);
    env.sandbox.dispatchEvent(new env.sandbox.Event('wheel', { deltaY: 160, deltaMode: 0 }));
    const swipesAfterHostOwn = env.xpcEvents.filter(e => e.kind === 'swipe_next' || e.kind === 'swipe_prev').length;

    // 4. setSwipeLockUntil blocks momentum double-jump when host ownership is off
    const hasSwipeLock = !!(api && typeof api.setSwipeLockUntil === 'function');
    if (hasHostScroll) api.setHostScrollOwnership(false);
    if (hasSwipeLock) api.setSwipeLockUntil(env.getNow() + 500);
    env.sandbox.dispatchEvent(new env.sandbox.Event('wheel', { deltaY: 180, deltaMode: 0 }));
    const swipesDuringLock = env.xpcEvents.filter(e => e.kind === 'swipe_next' || e.kind === 'swipe_prev').length;

    return {
      ok: true,
      hasMutationObserver,
      styleCallsWhileLoading,
      firstFrameReadyWithoutOnload: firstFrameEvents.length > 0,
      hasClearPreload,
      notSelfSuspendedAfterPromote: !!(
        hasClearPreload
        && firstFrameEvents.length > 0
        && stAfterPromote
        && stAfterPromote.suspended === false
      ),
      hasSetEvicting,
      evictSuppressedContextLost: hasSetEvicting && (errAfterEvict === errBefore),
      hasHostScroll,
      hostScrollBlockedJsWheel: hasHostScroll && (swipesAfterHostOwn === swipesBefore),
      hasSwipeLock,
      swipeLockBlockedMomentum: hasSwipeLock && (swipesDuringLock === swipesAfterHostOwn),
    };
  }

  if (scenario === 'pause_zero_gpu_and_storm') {
    const env = createSandbox({ nativeDpr: 2.0, withLoader: false, hasModuleScript: false, readyState: 'complete' });
    bootScripts(env, payload, {
      muted: true, dprMode: 'auto', preload: false,
      aot: { gpuLoadScore: 80, staticDprCap: 1.0, shadowMapCap: 1024, downgradeFloatRt: true, disableAa: true, msaaCap: 0, finishToFlush: true, capShaderLoops: true }
    }, { slug: 'storm-test', eventsUrl: '/s/t/events', autoplayTour: true, interactionMode: 'browse', preload: false });
    const api = getBridgeApi(env.sandbox);
    const gl = env.canvas.getContext('webgl2', {});
    let sceneRafTicks = 0;
    function sceneLoop() {
      sceneRafTicks += 1;
      gl.drawElements(GL.TRIANGLES, 12, GL.UNSIGNED_SHORT, 0);
      env.sandbox.requestAnimationFrame(sceneLoop);
    }
    env.sandbox.requestAnimationFrame(sceneLoop);
    env.advanceMs(100, 16);

    // Pause and verify strictly 0 rAF and 0 GL draws over 2000ms
    const suspendFn = api && (api.suspendView || api.suspend);
    const resumeFn = api && (api.resumeView || api.resume_view);
    suspendFn.call(api);
    const ticksAtPause = sceneRafTicks;
    const drawsAtPause = gl.drawCount;
    env.advanceMs(2000, 16.67);
    const pausedRafTicks = sceneRafTicks - ticksAtPause;
    const pausedGlDraws = gl.drawCount - drawsAtPause;

    // Resume and verify Frame 1 delivered within <= 1 rAF tick
    const ticksBeforeResume = sceneRafTicks;
    resumeFn.call(api);
    env.tickFrame(16.67);
    const resumedFrame1Ticks = sceneRafTicks - ticksBeforeResume;

    // Record baseline timers/intervals/listeners, then run 50-swipe pause/resume storm
    const baseTimers = env.timers.size;
    const baseIntervals = env.intervals.size;
    const countListeners = (m) => Array.from(m.values()).reduce((a, s) => a + s.size, 0);
    const baseWinListeners = countListeners(env.winListeners);
    const baseDocListeners = countListeners(env.docListeners);
    for (let i = 0; i < 50; i++) {
      suspendFn.call(api);
      env.advanceMs(50, 16.67);
      resumeFn.call(api);
      env.advanceMs(50, 16.67);
    }
    // Let transient short timeouts settle
    env.advanceMs(300, 30);
    const afterTimers = env.timers.size;
    const afterIntervals = env.intervals.size;
    const afterWinListeners = countListeners(env.winListeners);
    const afterDocListeners = countListeners(env.docListeners);

    return {
      ok: true,
      pausedRafTicks,
      pausedGlDraws,
      resumedFrame1Ticks,
      baseTimers, afterTimers,
      baseIntervals, afterIntervals,
      baseWinListeners, afterWinListeners,
      baseDocListeners, afterDocListeners,
      timerLeakDelta: afterTimers - baseTimers,
      intervalLeakDelta: afterIntervals - baseIntervals,
      listenerLeakDelta: (afterWinListeners - baseWinListeners) + (afterDocListeners - baseDocListeners),
    };
  }

  throw new Error('Unknown vm_probe scenario: ' + scenario);
}

const input = JSON.parse(fs.readFileSync(0, 'utf8'));
(async () => {
  try {
    const result = await runScenario(input);
    process.stdout.write(JSON.stringify(result));
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, error: String(err && err.stack ? err.stack : err) }));
    process.exit(1);
  }
})();
"""


def run_node_vm_probe(
    scenario: str,
    *,
    repo_root: Path = REPO_ROOT,
    shim_js: str | None = None,
    gov_js: str | None = None,
    bridge_js: str | None = None,
    config: dict[str, Any] | None = None,
    timeout: int = 30,
) -> dict[str, Any]:
    """Run a deterministic behavioral probe in `node:vm` against real or custom JS payloads."""
    if scenario != "sanity" and (shim_js is None or gov_js is None or bridge_js is None):
        extracted = extract_scenes_js_bundle(repo_root)
        shim_js = extracted["shim"] if shim_js is None else shim_js
        gov_js = extracted["gov"] if gov_js is None else gov_js
        bridge_js = extracted["bridge"] if bridge_js is None else bridge_js

    payload = {
        "scenario": scenario,
        "shim": shim_js or "",
        "gov": gov_js or "",
        "bridge": bridge_js or "",
        "config": config or {},
    }
    proc = subprocess.run(
        ["node", "-e", NODE_VM_HARNESS_JS],
        input=json.dumps(payload),
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if not proc.stdout.strip():
        raise RuntimeError(
            f"node vm_probe `{scenario}` produced empty stdout (rc={proc.returncode}): {proc.stderr.strip()}"
        )
    data = json.loads(proc.stdout)
    if proc.returncode != 0 or not data.get("ok"):
        raise RuntimeError(f"node vm_probe `{scenario}` error: {data.get('error') or proc.stderr.strip()}")
    return data
