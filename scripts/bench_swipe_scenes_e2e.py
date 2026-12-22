#!/usr/bin/env python3
"""Authentic Chrome 158 WebGL2 End-to-End Performance Benchmark for Fabushi "刷一刷" Scenes.

Compiles and launches `tests/e2e_swipe_perf/scene_bench_server.rs` against the live
`target/debug/libfabushi_harness.rlib` (the exact same LocalSceneRuntimeServer, Fapp verification,
RAM mount, URL generation, and WebGL2 Governor code path used by Desktop), then drives real
Google Chrome (ANGLE/Vulkan SwiftShader WebGL2) at Retina 1280x720@2x via Playwright to measure
empirical boot latency, warm-resume latency, per-frame GPU workload, CPU rAF/longtask stalls,
VRAM footprint, and multi-scene switch-cycle leak deltas.
"""

from __future__ import annotations

import argparse
import atexit
import datetime as dt
import hashlib
import json
import math
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CATALOG = REPO_ROOT / "assets" / "market_plugins" / "catalog.json"
DEFAULT_PLUGINS_DIR = REPO_ROOT / "assets" / "market_plugins"
SERVER_SRC = REPO_ROOT / "tests" / "e2e_swipe_perf" / "scene_bench_server.rs"

DEFAULT_20_SCENES = [
    "world-slices-xl-sonnet",
    "world-slices-xl-gemini",
    "world-slices-xxl",
    "time-slices-xl",
    "galaxy-space-shooter-swarm",
    "prismhold-realms",
    "dark-fantasy-castle",
    "photoreal-ship",
    "ultra-realistic-blockworld-sonnet",
    "snow-globe",
    "spectrum-slices",
    "impossible-house",
    "ultra-realistic-blockworld-opus",
    "lanternfall",
    "first-light",
    "the-pilot",
    "mogged",
    "two-hundred-ms",
    "one-cut",
    "neon-snake",
]

SWITCH_CYCLE_PREFERRED = [
    "dark-fantasy-castle",
    "photoreal-ship",
    "snow-globe",
    "spectrum-slices",
    "impossible-house",
    "neon-snake",
]

CHROME_WEBGL2_ARGS = [
    # SwiftShader WebGL2 (authentic ANGLE/Vulkan software rasterizer)
    "--use-gl=angle",
    "--use-angle=swiftshader",
    "--enable-webgl",
    "--enable-unsafe-swiftshader",
    "--ignore-gpu-blocklist",
    # Container / OOM / /dev/shm / V8 & cache caps
    "--no-sandbox",
    "--disable-setuid-sandbox",
    "--disable-dev-shm-usage",
    "--js-flags=--max-old-space-size=768",
    "--disable-gpu-shader-disk-cache",
    "--disk-cache-size=33554432",
    "--media-cache-size=16777216",
    "--renderer-process-limit=2",
    "--num-raster-threads=1",
    # Eliminate crashpad stalls, background bloat, and audio threads
    "--disable-crash-reporter",
    "--disable-breakpad",
    "--disable-extensions",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-sync",
    "--disable-default-apps",
    "--no-first-run",
    "--metrics-recording-only",
    "--mute-audio",
    # Benchmark timing fidelity (keep active rAF unthrottled)
    "--autoplay-policy=no-user-gesture-required",
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
]

# Non-invasive bottom-layer init script injected BEFORE <head> executes.
# Hooks WebGL2/WebGL1 prototypes, rAF, canvas resize setters, PerformanceObserver(longtask),
# and bridge event transport BEFORE tour_bridge_shim_js and webgl_governor_js run, so it
# observes the actual driver-level GL workload surviving the WebGL2 Governor without altering
# rendered visuals or interfering with governor hooks.
PROBE_INIT_JS = r"""
(() => {
  if (window.__FABUSHI_BENCH__) return;

  const realPerfNow = performance.now.bind(performance);
  const realRaf = window.requestAnimationFrame.bind(window);
  const realCancelRaf = window.cancelAnimationFrame.bind(window);
  const realSetTimeout = window.setTimeout.bind(window);
  const realClearTimeout = window.clearTimeout.bind(window);

  const state = {
    phase: 'boot', // 'boot' | 'steady' | 'paused' | 'idle'
    domReadyMs: null,
    firstGlDrawMs: null,
    firstFrameReadyMs: null,
    firstFrameReadyReason: null,
    bridgeEvents: [],
    steadyStartMs: null,
    steadyEndMs: null,

    // Frame accumulator
    curFrame: null,
    lastFrameStartNow: null,
    steadyFrames: [],
    totalRafTicks: 0,
    totalGlDraws: 0,

    // Pause window counters
    pausedRafCallbacks: 0,
    pausedGlDraws: 0,
    pauseStartMs: null,
    pauseEndMs: null,

    // Next-frame waiter for warm resume measurement
    nextFrameWaiter: null,

    // Shaders & sync stalls
    shaderCompileCount: 0,
    compileShaderCount: 0,
    linkProgramCount: 0,
    shaderCompileTotalMs: 0,
    steadyShaderCompileCount: 0,
    steadySyncStalls: {
      finish: 0,
      readPixels: 0,
      getShaderParameter: 0,
      getProgramParameter: 0,
    },
    bootSyncStalls: {
      finish: 0,
      readPixels: 0,
      getShaderParameter: 0,
      getProgramParameter: 0,
    },

    // Canvas resize reallocations during steady-state
    steadyCanvasResizeReallocs: 0,

    // Long tasks
    longTasks: [],

    // Live VRAM across all contexts
    liveVramBytes: 0,
    peakVramBytes: 0,
    ctxCounter: 0,
    contexts: [],
  };

  function recordVramDelta(delta) {
    if (!delta || !Number.isFinite(delta)) return;
    state.liveVramBytes = Math.max(0, state.liveVramBytes + delta);
    if (state.liveVramBytes > state.peakVramBytes) {
      state.peakVramBytes = state.liveVramBytes;
    }
  }

  // DOM ready marker
  if (document.readyState === 'interactive' || document.readyState === 'complete') {
    state.domReadyMs = realPerfNow();
  } else {
    document.addEventListener('DOMContentLoaded', () => {
      if (state.domReadyMs === null) state.domReadyMs = realPerfNow();
    }, { once: true });
  }

  // LongTask PerformanceObserver (> 50ms)
  try {
    if (typeof PerformanceObserver === 'function') {
      const obs = new PerformanceObserver((list) => {
        const entries = list.getEntries();
        for (let i = 0; i < entries.length; i++) {
          if (state.longTasks.length >= 2048) break;
          const e = entries[i];
          state.longTasks.push({ startTime: e.startTime, duration: e.duration });
        }
      });
      obs.observe({ type: 'longtask', buffered: true });
    }
  } catch (_) {}

  // Observe bridge events non-invasively via fetch / sendBeacon / custom events
  function inspectBridgePayload(raw) {
    try {
      const obj = typeof raw === 'string' ? JSON.parse(raw) : raw;
      if (!obj || typeof obj !== 'object') return;
      const now = realPerfNow();
      const kind = String(obj.kind || '').toLowerCase();
      if (state.bridgeEvents.length < 128) {
        state.bridgeEvents.push({ t: now, kind: kind, detail: obj.detail || '' });
      }
      if (kind === 'first_frame_ready' && state.firstFrameReadyMs === null) {
        state.firstFrameReadyMs = now;
        state.firstFrameReadyReason = String(obj.reason || obj.detail || 'bridge');
      }
    } catch (_) {}
  }

  if (typeof window.fetch === 'function') {
    const nativeFetch = window.fetch.bind(window);
    window.fetch = function(input, init) {
      try {
        const url = typeof input === 'string' ? input : (input && input.url ? String(input.url) : '');
        if (url.includes('/events') && init && init.body) {
          inspectBridgePayload(init.body);
        }
      } catch (_) {}
      return nativeFetch.apply(this, arguments);
    };
  }
  if (typeof navigator !== 'undefined' && typeof navigator.sendBeacon === 'function') {
    const nativeBeacon = navigator.sendBeacon.bind(navigator);
    navigator.sendBeacon = function(url, data) {
      try {
        if (String(url || '').includes('/events') && data) {
          inspectBridgePayload(data);
        }
      } catch (_) {}
      return nativeBeacon.apply(this, arguments);
    };
  }

  // Canvas backing-buffer resize reallocation tracker
  try {
    const proto = HTMLCanvasElement.prototype;
    for (const prop of ['width', 'height']) {
      const desc = Object.getOwnPropertyDescriptor(proto, prop);
      if (desc && typeof desc.set === 'function' && typeof desc.get === 'function') {
        Object.defineProperty(proto, prop, {
          configurable: true,
          enumerable: desc.enumerable,
          get: desc.get,
          set: function(v) {
            if (state.phase === 'steady') {
              state.steadyCanvasResizeReallocs += 1;
            }
            return desc.set.call(this, v);
          },
        });
      }
    }
  } catch (_) {}

  // Frame lifecycle helpers
  function createFrame(ts, startNow, dtMs) {
    return {
      ts: ts,
      startNow: startNow,
      dtMs: dtMs,
      cpuMs: 0,
      draws: 0,
      tris: 0,
      fboSwitches: 0,
      shadedPixels: 0,
      lastPassKey: null,
      texUploads: 0,
      texUploadBytes: 0,
      inSteady: state.phase === 'steady',
    };
  }

  function finalizeFrame(frame) {
    if (!frame) return;
    if (frame.inSteady && state.phase === 'steady') {
      state.steadyFrames.push({
        dtMs: frame.dtMs,
        cpuMs: frame.cpuMs,
        draws: frame.draws,
        tris: frame.tris,
        fboSwitches: frame.fboSwitches,
        shadedPixels: frame.shadedPixels,
        texUploads: frame.texUploads,
        texUploadBytes: frame.texUploadBytes,
      });
    }
  }

  function ensureFrameForDraw(now) {
    if (!state.curFrame) {
      state.curFrame = createFrame(now, now, null);
    }
    return state.curFrame;
  }

  // Bottom-layer rAF hook (captured as `nativeRaf` by tour_bridge_shim_js)
  window.requestAnimationFrame = function(cb) {
    return realRaf(function(ts) {
      const now = realPerfNow();
      state.totalRafTicks += 1;

      if (state.phase === 'paused') {
        state.pausedRafCallbacks += 1;
      }

      const isNewVsync = !state.curFrame || Math.abs(ts - state.curFrame.ts) >= 0.5;
      if (isNewVsync) {
        if (state.curFrame) {
          finalizeFrame(state.curFrame);
        }
        const dtMs = state.lastFrameStartNow !== null ? (now - state.lastFrameStartNow) : null;
        state.lastFrameStartNow = now;
        state.curFrame = createFrame(ts, now, dtMs);
      }

      const frameRef = state.curFrame;
      const drawsBefore = state.totalGlDraws;
      const t0 = realPerfNow();
      try {
        cb(ts);
      } finally {
        const t1 = realPerfNow();
        frameRef.cpuMs += (t1 - t0);
        if (state.nextFrameWaiter) {
          const waiter = state.nextFrameWaiter;
          state.nextFrameWaiter = null;
          try {
            waiter(t1, state.totalGlDraws > drawsBefore);
          } catch (_) {}
        }
      }
    });
  };
  window.cancelAnimationFrame = function(id) {
    return realCancelRaf(id);
  };

  // WebGL format bytes-per-pixel table
  const GL_TEXTURE_2D = 0x0DE1;
  const GL_TEXTURE_3D = 0x806F;
  const GL_TEXTURE_2D_ARRAY = 0x8C1A;
  const GL_TEXTURE_CUBE_MAP = 0x8513;
  const GL_TEXTURE_CUBE_MAP_POS_X = 0x8515;
  const GL_TEXTURE_CUBE_MAP_NEG_Z = 0x851A;
  const GL_TEXTURE0 = 0x84C0;
  const GL_RENDERBUFFER = 0x8D41;
  const GL_FRAMEBUFFER = 0x8D40;
  const GL_DRAW_FRAMEBUFFER = 0x8CA9;
  const GL_ARRAY_BUFFER = 0x8892;
  const GL_ELEMENT_ARRAY_BUFFER = 0x8893;
  const GL_UNIFORM_BUFFER = 0x8A11;
  const GL_TRANSFORM_FEEDBACK_BUFFER = 0x8C8E;
  const GL_COPY_READ_BUFFER = 0x8F36;
  const GL_COPY_WRITE_BUFFER = 0x8F37;
  const GL_PIXEL_PACK_BUFFER = 0x88EB;
  const GL_PIXEL_UNPACK_BUFFER = 0x88EC;

  function bytesPerPixel(internalFormat, format, type) {
    switch (internalFormat) {
      case 0x8814: case 0x8D70: case 0x8D82: return 16; // RGBA32F/UI/I
      case 0x8815: case 0x8D71: case 0x8D83: return 12; // RGB32F/UI/I
      case 0x881A: case 0x8D76: case 0x8D88: case 0x8230: case 0x823B: case 0x823C: return 8; // RGBA16F, RG32F
      case 0x881B: case 0x8D77: case 0x8D89: return 6;  // RGB16F
      case 0x822F: case 0x822E: case 0x8235: case 0x8236: return 4; // RG16F, R32F
      case 0x822D: case 0x8233: case 0x8234: return 2;  // R16F
      case 0x8C3A: case 0x8C3D: case 0x8059: case 0x906F: return 4; // R11F_G11F_B10F, RGB9_E5, RGB10_A2
      case 0x8058: case 0x8C43: case 0x8F97: case 0x8D7C: case 0x8D8E: return 4; // RGBA8, SRGB8_ALPHA8
      case 0x8051: case 0x8C41: case 0x8F96: return 3;  // RGB8, SRGB8
      case 0x822B: case 0x8F95: return 2;               // RG8
      case 0x8229: case 0x8F94: return 1;               // R8
      case 0x8056: case 0x8057: case 0x8D62: return 2;  // RGBA4, RGB5_A1, RGB565
      case 0x8CAD: return 8;                            // DEPTH32F_STENCIL8
      case 0x8CAC: case 0x88F0: case 0x81A6: return 4;  // DEPTH32F, DEPTH24_STENCIL8, DEPTH24
      case 0x81A5: return 2;                            // DEPTH16
      case 0x8D48: return 1;                            // STENCIL_INDEX8
    }
    const fmt = format || internalFormat;
    let channels = 4;
    if (fmt === 0x1907) channels = 3; // RGB
    else if (fmt === 0x8227 || fmt === 0x190A) channels = 2; // RG, LUMINANCE_ALPHA
    else if (fmt === 0x1903 || fmt === 0x1906 || fmt === 0x1909 || fmt === 0x1902) channels = 1; // RED, ALPHA, LUMINANCE, DEPTH
    if (type === 0x1406 || type === 0x1404 || type === 0x1405) return channels * 4; // FLOAT/INT/UINT
    if (type === 0x140B || type === 0x8D61 || type === 0x1402 || type === 0x1403) return channels * 2; // HALF_FLOAT/SHORT
    if (type === 0x8363 || type === 0x8033 || type === 0x8034) return 2; // 565 / 4444 / 5551
    return channels;
  }

  function triCount(mode, count) {
    const n = count | 0;
    if (n <= 0) return 0;
    if (mode === 4) return Math.floor(n / 3); // TRIANGLES
    if (mode === 5 || mode === 6) return Math.max(0, n - 2); // TRIANGLE_STRIP / FAN
    return 0;
  }

  function domSourceDims(src) {
    if (!src || typeof src !== 'object') return [0, 0];
    const w = Number(src.videoWidth || src.naturalWidth || src.width || 0) || 0;
    const h = Number(src.videoHeight || src.naturalHeight || src.height || 0) || 0;
    return [w, h];
  }

  const ctxMetaMap = new WeakMap();
  function getCtxMeta(gl) {
    let m = ctxMetaMap.get(gl);
    if (!m) {
      const id = ++state.ctxCounter;
      const cw = (gl && gl.canvas) ? (gl.canvas.width | 0) : 0;
      const ch = (gl && gl.canvas) ? (gl.canvas.height | 0) : 0;
      m = {
        id: id,
        gl: gl,
        activeUnit: 0,
        boundTex2D: Object.create(null),
        boundTexCube: Object.create(null),
        boundTex3D: Object.create(null),
        boundRb: null,
        boundDrawFbo: null,
        boundBufs: Object.create(null),
        fboIds: new WeakMap(),
        nextFboId: 1,
        viewportW: cw,
        viewportH: ch,
        texBytes: new Map(),
        rbBytes: new Map(),
        bufBytes: new Map(),
        drawCount: 0,
      };
      ctxMetaMap.set(gl, m);
      state.contexts.push(m);
    }
    return m;
  }

  function getFboId(m, fbo) {
    if (!fbo) return 0;
    let fid = m.fboIds.get(fbo);
    if (!fid) {
      fid = m.nextFboId++;
      m.fboIds.set(fbo, fid);
    }
    return fid;
  }

  function updateResourceBytes(map, key, newBytes) {
    if (!key) return;
    const prev = map.get(key) || 0;
    const clean = Math.max(0, Math.round(newBytes || 0));
    map.set(key, clean);
    recordVramDelta(clean - prev);
  }

  function deleteResourceBytes(map, key) {
    if (!key) return;
    const prev = map.get(key) || 0;
    if (prev > 0) {
      map.delete(key);
      recordVramDelta(-prev);
    } else {
      map.delete(key);
    }
  }

  function recordDraw(gl, drawCalls, triangles) {
    const now = realPerfNow();
    if (state.firstGlDrawMs === null) {
      state.firstGlDrawMs = now;
    }
    state.totalGlDraws += drawCalls;
    if (state.phase === 'paused') {
      state.pausedGlDraws += drawCalls;
    }
    const m = getCtxMeta(gl);
    m.drawCount += drawCalls;
    const frame = ensureFrameForDraw(now);
    frame.draws += drawCalls;
    frame.tris += triangles;

    let vw = m.viewportW;
    let vh = m.viewportH;
    if ((vw <= 0 || vh <= 0) && gl && gl.canvas) {
      vw = gl.canvas.width | 0;
      vh = gl.canvas.height | 0;
    }
    const fid = getFboId(m, m.boundDrawFbo);
    const passKey = m.id + ':' + fid + ':' + vw + 'x' + vh;
    if (frame.lastPassKey !== passKey) {
      frame.lastPassKey = passKey;
      if (vw > 0 && vh > 0) {
        frame.shadedPixels += (vw * vh);
      }
    }
  }

  function recordTexUpload(bytes) {
    const frame = ensureFrameForDraw(realPerfNow());
    frame.texUploads += 1;
    frame.texUploadBytes += Math.max(0, Math.round(bytes || 0));
  }

  function recordSyncStall(kind) {
    if (state.phase === 'steady') {
      state.steadySyncStalls[kind] += 1;
    } else if (state.phase === 'boot') {
      state.bootSyncStalls[kind] += 1;
    }
  }

  function patchWebGlProto(proto) {
    if (!proto || proto.__fabushiBenchPatched) return;
    proto.__fabushiBenchPatched = true;

    const origActiveTex = proto.activeTexture;
    const origBindTex = proto.bindTexture;
    const origDelTex = proto.deleteTexture;
    const origBindRb = proto.bindRenderbuffer;
    const origDelRb = proto.deleteRenderbuffer;
    const origBindFbo = proto.bindFramebuffer;
    const origBindBuf = proto.bindBuffer;
    const origBufData = proto.bufferData;
    const origDelBuf = proto.deleteBuffer;
    const origViewport = proto.viewport;

    const origDrawArrays = proto.drawArrays;
    const origDrawElements = proto.drawElements;
    const origDrawRangeElements = proto.drawRangeElements;
    const origDrawArraysInst = proto.drawArraysInstanced;
    const origDrawElementsInst = proto.drawElementsInstanced;

    const origTexImg2D = proto.texImage2D;
    const origTexSubImg2D = proto.texSubImage2D;
    const origTexStor2D = proto.texStorage2D;
    const origTexStor3D = proto.texStorage3D;
    const origTexImg3D = proto.texImage3D;
    const origCompTexImg2D = proto.compressedTexImage2D;
    const origGenMipmap = proto.generateMipmap;

    const origRbStor = proto.renderbufferStorage;
    const origRbStorMs = proto.renderbufferStorageMultisample;

    const origFinish = proto.finish;
    const origReadPixels = proto.readPixels;
    const origCompileShader = proto.compileShader;
    const origLinkProgram = proto.linkProgram;
    const origGetShParam = proto.getShaderParameter;
    const origGetProgParam = proto.getProgramParameter;
    const origGetExtension = proto.getExtension;

    if (origActiveTex) {
      proto.activeTexture = function(u) {
        getCtxMeta(this).activeUnit = Math.max(0, (u - GL_TEXTURE0) | 0);
        return origActiveTex.call(this, u);
      };
    }
    if (origBindTex) {
      proto.bindTexture = function(target, tex) {
        const m = getCtxMeta(this);
        if (target === GL_TEXTURE_2D) m.boundTex2D[m.activeUnit] = tex || null;
        else if (target === GL_TEXTURE_CUBE_MAP) m.boundTexCube[m.activeUnit] = tex || null;
        else if (target === GL_TEXTURE_3D || target === GL_TEXTURE_2D_ARRAY) m.boundTex3D[m.activeUnit] = tex || null;
        return origBindTex.call(this, target, tex);
      };
    }
    if (origDelTex) {
      proto.deleteTexture = function(tex) {
        if (tex) deleteResourceBytes(getCtxMeta(this).texBytes, tex);
        return origDelTex.call(this, tex);
      };
    }
    if (origBindRb) {
      proto.bindRenderbuffer = function(target, rb) {
        if (target === GL_RENDERBUFFER) getCtxMeta(this).boundRb = rb || null;
        return origBindRb.call(this, target, rb);
      };
    }
    if (origDelRb) {
      proto.deleteRenderbuffer = function(rb) {
        if (rb) deleteResourceBytes(getCtxMeta(this).rbBytes, rb);
        return origDelRb.call(this, rb);
      };
    }
    if (origBindBuf) {
      proto.bindBuffer = function(target, buf) {
        getCtxMeta(this).boundBufs[target] = buf || null;
        return origBindBuf.call(this, target, buf);
      };
    }
    if (origBufData) {
      proto.bufferData = function(target, sizeOrData) {
        const m = getCtxMeta(this);
        const buf = m.boundBufs[target];
        if (buf) {
          let bytes = 0;
          if (typeof sizeOrData === 'number') bytes = sizeOrData;
          else if (sizeOrData && typeof sizeOrData.byteLength === 'number') bytes = sizeOrData.byteLength;
          updateResourceBytes(m.bufBytes, buf, bytes);
        }
        return origBufData.apply(this, arguments);
      };
    }
    if (origDelBuf) {
      proto.deleteBuffer = function(buf) {
        if (buf) deleteResourceBytes(getCtxMeta(this).bufBytes, buf);
        return origDelBuf.call(this, buf);
      };
    }
    if (origBindFbo) {
      proto.bindFramebuffer = function(target, fbo) {
        if (target === GL_FRAMEBUFFER || target === GL_DRAW_FRAMEBUFFER) {
          const m = getCtxMeta(this);
          const nextFbo = fbo || null;
          if (nextFbo !== m.boundDrawFbo) {
            m.boundDrawFbo = nextFbo;
            const frame = ensureFrameForDraw(realPerfNow());
            frame.fboSwitches += 1;
          }
        }
        return origBindFbo.call(this, target, fbo);
      };
    }
    if (origViewport) {
      proto.viewport = function(x, y, w, h) {
        const m = getCtxMeta(this);
        m.viewportW = w | 0;
        m.viewportH = h | 0;
        return origViewport.call(this, x, y, w, h);
      };
    }

    // Draw calls
    if (origDrawArrays) {
      proto.drawArrays = function(mode, first, count) {
        recordDraw(this, 1, triCount(mode, count));
        return origDrawArrays.call(this, mode, first, count);
      };
    }
    if (origDrawElements) {
      proto.drawElements = function(mode, count, type, offset) {
        recordDraw(this, 1, triCount(mode, count));
        return origDrawElements.call(this, mode, count, type, offset);
      };
    }
    if (origDrawRangeElements) {
      proto.drawRangeElements = function(mode, start, end, count, type, offset) {
        recordDraw(this, 1, triCount(mode, count));
        return origDrawRangeElements.call(this, mode, start, end, count, type, offset);
      };
    }
    if (origDrawArraysInst) {
      proto.drawArraysInstanced = function(mode, first, count, instanceCount) {
        recordDraw(this, 1, triCount(mode, count) * Math.max(0, instanceCount | 0));
        return origDrawArraysInst.call(this, mode, first, count, instanceCount);
      };
    }
    if (origDrawElementsInst) {
      proto.drawElementsInstanced = function(mode, count, type, offset, instanceCount) {
        recordDraw(this, 1, triCount(mode, count) * Math.max(0, instanceCount | 0));
        return origDrawElementsInst.call(this, mode, count, type, offset, instanceCount);
      };
    }

    // Texture allocations & uploads
    function boundTexForTarget(m, target) {
      if (target === GL_TEXTURE_2D) return m.boundTex2D[m.activeUnit] || null;
      if (target >= GL_TEXTURE_CUBE_MAP_POS_X && target <= GL_TEXTURE_CUBE_MAP_NEG_Z) {
        return m.boundTexCube[m.activeUnit] || null;
      }
      if (target === GL_TEXTURE_3D || target === GL_TEXTURE_2D_ARRAY) {
        return m.boundTex3D[m.activeUnit] || null;
      }
      return null;
    }

    if (origTexImg2D) {
      proto.texImage2D = function() {
        const argc = arguments.length;
        const target = arguments[0];
        const level = arguments[1] | 0;
        const internalFmt = arguments[2];
        const m = getCtxMeta(this);
        const tex = boundTexForTarget(m, target);
        const isCubeFace = target >= GL_TEXTURE_CUBE_MAP_POS_X && target <= GL_TEXTURE_CUBE_MAP_NEG_Z;
        let w = 0, h = 0, bpp = 4, hasUpload = false;
        if (argc === 6) {
          const [dw, dh] = domSourceDims(arguments[5]);
          w = dw; h = dh;
          bpp = bytesPerPixel(internalFmt, arguments[3], arguments[4]);
          hasUpload = arguments[5] != null;
        } else if (argc >= 9) {
          w = arguments[3] | 0;
          h = arguments[4] | 0;
          bpp = bytesPerPixel(internalFmt, arguments[6], arguments[7]);
          hasUpload = arguments[8] != null;
        }
        const levelBytes = Math.max(0, w * h * bpp);
        if (hasUpload && levelBytes > 0) {
          recordTexUpload(levelBytes);
        }
        if (tex && level === 0 && levelBytes > 0) {
          const mult = isCubeFace ? 6 : 1;
          updateResourceBytes(m.texBytes, tex, levelBytes * mult);
        }
        return origTexImg2D.apply(this, arguments);
      };
    }

    if (origTexSubImg2D) {
      proto.texSubImage2D = function() {
        const argc = arguments.length;
        let w = 0, h = 0, bpp = 4;
        if (argc === 7) {
          const [dw, dh] = domSourceDims(arguments[6]);
          w = dw; h = dh;
          bpp = bytesPerPixel(arguments[4], arguments[4], arguments[5]);
        } else if (argc >= 9) {
          w = arguments[4] | 0;
          h = arguments[5] | 0;
          bpp = bytesPerPixel(arguments[6], arguments[6], arguments[7]);
        }
        recordTexUpload(w * h * bpp);
        return origTexSubImg2D.apply(this, arguments);
      };
    }

    if (origTexStor2D) {
      proto.texStorage2D = function(target, levels, internalFmt, width, height) {
        const m = getCtxMeta(this);
        const tex = target === GL_TEXTURE_CUBE_MAP
          ? (m.boundTexCube[m.activeUnit] || null)
          : (m.boundTex2D[m.activeUnit] || null);
        if (tex) {
          const bpp = bytesPerPixel(internalFmt, internalFmt, 0);
          let total = 0;
          let lw = Math.max(1, width | 0);
          let lh = Math.max(1, height | 0);
          const lvls = Math.max(1, levels | 0);
          for (let i = 0; i < lvls; i++) {
            total += lw * lh * bpp;
            lw = Math.max(1, lw >> 1);
            lh = Math.max(1, lh >> 1);
          }
          if (target === GL_TEXTURE_CUBE_MAP) total *= 6;
          updateResourceBytes(m.texBytes, tex, total);
        }
        return origTexStor2D.call(this, target, levels, internalFmt, width, height);
      };
    }

    if (origTexStor3D) {
      proto.texStorage3D = function(target, levels, internalFmt, width, height, depth) {
        const m = getCtxMeta(this);
        const tex = m.boundTex3D[m.activeUnit] || null;
        if (tex) {
          const bpp = bytesPerPixel(internalFmt, internalFmt, 0);
          let total = 0;
          let lw = Math.max(1, width | 0);
          let lh = Math.max(1, height | 0);
          const d = Math.max(1, depth | 0);
          const lvls = Math.max(1, levels | 0);
          for (let i = 0; i < lvls; i++) {
            total += lw * lh * d * bpp;
            lw = Math.max(1, lw >> 1);
            lh = Math.max(1, lh >> 1);
          }
          updateResourceBytes(m.texBytes, tex, total);
        }
        return origTexStor3D.call(this, target, levels, internalFmt, width, height, depth);
      };
    }

    if (origTexImg3D) {
      proto.texImage3D = function() {
        const target = arguments[0];
        const level = arguments[1] | 0;
        const internalFmt = arguments[2];
        const w = arguments[3] | 0;
        const h = arguments[4] | 0;
        const d = arguments[5] | 0;
        const fmt = arguments[7];
        const type = arguments[8];
        const src = arguments[9];
        const bpp = bytesPerPixel(internalFmt, fmt, type);
        const bytes = Math.max(0, w * h * d * bpp);
        if (src != null && bytes > 0) recordTexUpload(bytes);
        const m = getCtxMeta(this);
        const tex = boundTexForTarget(m, target);
        if (tex && level === 0 && bytes > 0) updateResourceBytes(m.texBytes, tex, bytes);
        return origTexImg3D.apply(this, arguments);
      };
    }

    if (origCompTexImg2D) {
      proto.compressedTexImage2D = function() {
        const target = arguments[0];
        const level = arguments[1] | 0;
        const data = arguments[6];
        const bytes = (data && typeof data.byteLength === 'number') ? data.byteLength : 0;
        if (bytes > 0) {
          recordTexUpload(bytes);
          const m = getCtxMeta(this);
          const tex = boundTexForTarget(m, target);
          if (tex && level === 0) updateResourceBytes(m.texBytes, tex, bytes);
        }
        return origCompTexImg2D.apply(this, arguments);
      };
    }

    if (origGenMipmap) {
      proto.generateMipmap = function(target) {
        const m = getCtxMeta(this);
        const tex = target === GL_TEXTURE_CUBE_MAP
          ? (m.boundTexCube[m.activeUnit] || null)
          : (m.boundTex2D[m.activeUnit] || null);
        if (tex) {
          const cur = m.texBytes.get(tex) || 0;
          if (cur > 0) updateResourceBytes(m.texBytes, tex, Math.round(cur * 1.333));
        }
        return origGenMipmap.call(this, target);
      };
    }

    // Renderbuffers
    if (origRbStor) {
      proto.renderbufferStorage = function(target, internalFmt, w, h) {
        const m = getCtxMeta(this);
        if (m.boundRb) {
          updateResourceBytes(m.rbBytes, m.boundRb, (w | 0) * (h | 0) * bytesPerPixel(internalFmt, internalFmt, 0));
        }
        return origRbStor.call(this, target, internalFmt, w, h);
      };
    }
    if (origRbStorMs) {
      proto.renderbufferStorageMultisample = function(target, samples, internalFmt, w, h) {
        const m = getCtxMeta(this);
        if (m.boundRb) {
          const s = Math.max(1, samples | 0);
          updateResourceBytes(m.rbBytes, m.boundRb, (w | 0) * (h | 0) * bytesPerPixel(internalFmt, internalFmt, 0) * s);
        }
        return origRbStorMs.call(this, target, samples, internalFmt, w, h);
      };
    }

    // Sync GPU stalls & shader compilation
    if (origFinish) {
      proto.finish = function() {
        recordSyncStall('finish');
        return origFinish.call(this);
      };
    }
    if (origReadPixels) {
      proto.readPixels = function() {
        recordSyncStall('readPixels');
        return origReadPixels.apply(this, arguments);
      };
    }
    if (origCompileShader) {
      proto.compileShader = function(shader) {
        const t0 = realPerfNow();
        try {
          return origCompileShader.call(this, shader);
        } finally {
          const dt = realPerfNow() - t0;
          state.shaderCompileCount += 1;
          state.compileShaderCount += 1;
          state.shaderCompileTotalMs += dt;
          if (state.phase === 'steady') state.steadyShaderCompileCount += 1;
        }
      };
    }
    if (origLinkProgram) {
      proto.linkProgram = function(program) {
        const t0 = realPerfNow();
        try {
          return origLinkProgram.call(this, program);
        } finally {
          const dt = realPerfNow() - t0;
          state.shaderCompileCount += 1;
          state.linkProgramCount += 1;
          state.shaderCompileTotalMs += dt;
          if (state.phase === 'steady') state.steadyShaderCompileCount += 1;
        }
      };
    }
    if (origGetShParam) {
      proto.getShaderParameter = function(shader, pname) {
        recordSyncStall('getShaderParameter');
        return origGetShParam.call(this, shader, pname);
      };
    }
    if (origGetProgParam) {
      proto.getProgramParameter = function(program, pname) {
        recordSyncStall('getProgramParameter');
        return origGetProgParam.call(this, program, pname);
      };
    }

    // Multi-draw / instanced extensions
    if (origGetExtension) {
      proto.getExtension = function(name) {
        const ext = origGetExtension.call(this, name);
        if (!ext || ext.__fabushiBenchExtWrapped) return ext;
        const gl = this;
        if (name === 'ANGLE_instanced_arrays' && typeof ext.drawArraysInstancedANGLE === 'function') {
          ext.__fabushiBenchExtWrapped = true;
          const da = ext.drawArraysInstancedANGLE.bind(ext);
          const de = ext.drawElementsInstancedANGLE.bind(ext);
          ext.drawArraysInstancedANGLE = function(mode, first, count, primcount) {
            recordDraw(gl, 1, triCount(mode, count) * Math.max(0, primcount | 0));
            return da(mode, first, count, primcount);
          };
          ext.drawElementsInstancedANGLE = function(mode, count, type, offset, primcount) {
            recordDraw(gl, 1, triCount(mode, count) * Math.max(0, primcount | 0));
            return de(mode, count, type, offset, primcount);
          };
        } else if (name === 'WEBGL_multi_draw') {
          ext.__fabushiBenchExtWrapped = true;
          if (typeof ext.multiDrawArraysWEBGL === 'function') {
            const orig = ext.multiDrawArraysWEBGL.bind(ext);
            ext.multiDrawArraysWEBGL = function(mode, firsts, fOff, counts, cOff, drawcount) {
              let tris = 0;
              for (let i = 0; i < drawcount; i++) tris += triCount(mode, counts[cOff + i]);
              recordDraw(gl, Math.max(1, drawcount | 0), tris);
              return orig.apply(this, arguments);
            };
          }
          if (typeof ext.multiDrawElementsWEBGL === 'function') {
            const orig = ext.multiDrawElementsWEBGL.bind(ext);
            ext.multiDrawElementsWEBGL = function(mode, counts, cOff, type, offsets, oOff, drawcount) {
              let tris = 0;
              for (let i = 0; i < drawcount; i++) tris += triCount(mode, counts[cOff + i]);
              recordDraw(gl, Math.max(1, drawcount | 0), tris);
              return orig.apply(this, arguments);
            };
          }
          if (typeof ext.multiDrawArraysInstancedWEBGL === 'function') {
            const orig = ext.multiDrawArraysInstancedWEBGL.bind(ext);
            ext.multiDrawArraysInstancedWEBGL = function(mode, firsts, fOff, counts, cOff, insts, iOff, drawcount) {
              let tris = 0;
              for (let i = 0; i < drawcount; i++) {
                tris += triCount(mode, counts[cOff + i]) * Math.max(0, insts[iOff + i] | 0);
              }
              recordDraw(gl, Math.max(1, drawcount | 0), tris);
              return orig.apply(this, arguments);
            };
          }
          if (typeof ext.multiDrawElementsInstancedWEBGL === 'function') {
            const orig = ext.multiDrawElementsInstancedWEBGL.bind(ext);
            ext.multiDrawElementsInstancedWEBGL = function(mode, counts, cOff, type, offsets, oOff, insts, iOff, drawcount) {
              let tris = 0;
              for (let i = 0; i < drawcount; i++) {
                tris += triCount(mode, counts[cOff + i]) * Math.max(0, insts[iOff + i] | 0);
              }
              recordDraw(gl, Math.max(1, drawcount | 0), tris);
              return orig.apply(this, arguments);
            };
          }
        }
        return ext;
      };
    }
  }

  if (typeof WebGL2RenderingContext === 'function') patchWebGlProto(WebGL2RenderingContext.prototype);
  if (typeof WebGLRenderingContext === 'function') patchWebGlProto(WebGLRenderingContext.prototype);

  function getPrimaryCanvasInfo() {
    let bestCanvas = null;
    let bestScore = -1;
    for (let i = 0; i < state.contexts.length; i++) {
      const m = state.contexts[i];
      if (m.gl && m.gl.canvas) {
        const sc = m.drawCount * 1e9 + (m.gl.canvas.width * m.gl.canvas.height);
        if (sc > bestScore) {
          bestScore = sc;
          bestCanvas = m.gl.canvas;
        }
      }
    }
    if (!bestCanvas) {
      const all = document.querySelectorAll('canvas');
      for (let i = 0; i < all.length; i++) {
        const c = all[i];
        const area = (c.width || 0) * (c.height || 0);
        if (area > bestScore) {
          bestScore = area;
          bestCanvas = c;
        }
      }
    }
    return {
      width: bestCanvas ? (bestCanvas.width | 0) : 0,
      height: bestCanvas ? (bestCanvas.height | 0) : 0,
      clientWidth: bestCanvas ? (bestCanvas.clientWidth | 0) : 0,
      clientHeight: bestCanvas ? (bestCanvas.clientHeight | 0) : 0,
      reportedDpr: Number(window.devicePixelRatio) || 1,
    };
  }

  function invokeHostSuspend() {
    const h = window.__FABUSHI_SCENE_HOST__ || window.__fabushiSceneBridge;
    if (!h) return false;
    if (typeof h.suspend === 'function') { h.suspend(); return true; }
    if (typeof h.suspendView === 'function') { h.suspendView(); return true; }
    if (typeof h.command === 'function') { h.command('suspend'); return true; }
    return false;
  }

  function invokeHostResume() {
    const h = window.__FABUSHI_SCENE_HOST__ || window.__fabushiSceneBridge;
    if (!h) return false;
    if (typeof h.resumeView === 'function') { h.resumeView({ muted: true, autoTour: true }); return true; }
    if (typeof h.command === 'function') { h.command('resume_view'); return true; }
    return false;
  }

  window.__FABUSHI_BENCH__ = {
    realPerfNow: realPerfNow,
    realSetTimeout: realSetTimeout,

    getBootState: function() {
      let hostReady = false;
      try {
        const h = window.__FABUSHI_SCENE_HOST__ || window.__fabushiSceneBridge;
        if (h && typeof h.getState === 'function') {
          const st = h.getState();
          hostReady = !!(st && st.firstFrameReady);
        }
      } catch (_) {}
      if (hostReady && state.firstFrameReadyMs === null) {
        state.firstFrameReadyMs = realPerfNow();
        state.firstFrameReadyReason = 'host_state_poll';
      }
      return {
        domReadyMs: state.domReadyMs,
        firstGlDrawMs: state.firstGlDrawMs,
        firstFrameReadyMs: state.firstFrameReadyMs,
        firstFrameReadyReason: state.firstFrameReadyReason,
        totalRafTicks: state.totalRafTicks,
        totalGlDraws: state.totalGlDraws,
      };
    },

    beginSteadySample: function() {
      state.steadyFrames = [];
      state.steadyCanvasResizeReallocs = 0;
      state.steadyShaderCompileCount = 0;
      state.steadySyncStalls = { finish: 0, readPixels: 0, getShaderParameter: 0, getProgramParameter: 0 };
      state.curFrame = null;
      state.steadyStartMs = realPerfNow();
      state.steadyEndMs = null;
      state.phase = 'steady';
    },

    getSteadyFrameCount: function() {
      return state.steadyFrames.length;
    },

    endSteadySample: function() {
      const now = realPerfNow();
      if (state.curFrame && state.curFrame.inSteady) {
        if (state.steadyFrames.length === 0 && (state.curFrame.draws > 0 || state.curFrame.cpuMs > 0)) {
          if (state.curFrame.dtMs === null) {
            state.curFrame.dtMs = Math.max(1, now - state.curFrame.startNow);
          }
          finalizeFrame(state.curFrame);
        }
      }
      state.steadyEndMs = now;
      state.phase = 'idle';

      const readyAnchor = state.firstFrameReadyMs !== null ? state.firstFrameReadyMs : state.steadyStartMs;
      const postReadyLongTasks = state.longTasks.filter(
        (t) => t.startTime >= readyAnchor && t.startTime <= now && t.duration >= 50
      );
      const bootLongTasks = state.longTasks.filter(
        (t) => t.startTime < readyAnchor && t.duration >= 50
      );

      let liveShimAot = null;
      try {
        if (window.__FABUSHI_SHIM_CFG__ && window.__FABUSHI_SHIM_CFG__.aot) {
          liveShimAot = window.__FABUSHI_SHIM_CFG__.aot;
        }
      } catch (_) {}
      let liveGovStats = null;
      try {
        if (window.__FABUSHI_WEBGL_GOVERNOR__ && typeof window.__FABUSHI_WEBGL_GOVERNOR__.getStats === 'function') {
          liveGovStats = window.__FABUSHI_WEBGL_GOVERNOR__.getStats();
        }
      } catch (_) {}

      return {
        domReadyMs: state.domReadyMs,
        firstGlDrawMs: state.firstGlDrawMs,
        firstFrameReadyMs: state.firstFrameReadyMs,
        firstFrameReadyReason: state.firstFrameReadyReason,
        sampleWindowMs: state.steadyStartMs !== null ? (now - state.steadyStartMs) : 0,
        frames: state.steadyFrames.slice(),
        canvas: getPrimaryCanvasInfo(),
        syncStallsBreakdown: Object.assign({}, state.steadySyncStalls),
        bootSyncStallsBreakdown: Object.assign({}, state.bootSyncStalls),
        shaderCompileCount: state.shaderCompileCount,
        compileShaderCount: state.compileShaderCount,
        linkProgramCount: state.linkProgramCount,
        shaderCompileTotalMs: state.shaderCompileTotalMs,
        steadyShaderCompileCount: state.steadyShaderCompileCount,
        canvasResizeReallocations: state.steadyCanvasResizeReallocs,
        postReadyLongTasks: postReadyLongTasks,
        bootLongTasks: bootLongTasks,
        estimatedVramBytes: state.liveVramBytes,
        peakVramBytes: state.peakVramBytes,
        liveShimAot: liveShimAot,
        liveGovStats: liveGovStats,
        totalRafTicks: state.totalRafTicks,
        totalGlDraws: state.totalGlDraws,
      };
    },

    suspendHost: function() {
      return invokeHostSuspend();
    },

    beginPauseWindow: function() {
      state.pausedRafCallbacks = 0;
      state.pausedGlDraws = 0;
      state.pauseStartMs = realPerfNow();
      state.pauseEndMs = null;
      state.phase = 'paused';
    },

    endPauseWindow: function() {
      state.pauseEndMs = realPerfNow();
      state.phase = 'idle';
      return {
        pausedRafCallbacks: state.pausedRafCallbacks,
        pausedGlDraws: state.pausedGlDraws,
        pauseWindowMs: state.pauseStartMs !== null ? (state.pauseEndMs - state.pauseStartMs) : 0,
      };
    },

    measureWarmResumeOnce: function(timeoutMs) {
      const limit = Number(timeoutMs) || 4000;
      return new Promise((resolve) => {
        let done = false;
        const t0 = realPerfNow();
        const timer = realSetTimeout(() => {
          if (done) return;
          done = true;
          state.nextFrameWaiter = null;
          resolve({ ms: null, hadGlDraw: false, timedOut: true });
        }, limit);
        state.nextFrameWaiter = function(hitNow, hadGlDraw) {
          if (done) return;
          done = true;
          realClearTimeout(timer);
          resolve({ ms: Math.max(0, hitNow - t0), hadGlDraw: !!hadGlDraw, timedOut: false });
        };
        const invoked = invokeHostResume();
        if (!invoked && !done) {
          done = true;
          realClearTimeout(timer);
          state.nextFrameWaiter = null;
          resolve({ ms: null, hadGlDraw: false, timedOut: false, noHost: true });
        }
      });
    },

    getVramSnapshot: function() {
      return {
        estimatedVramBytes: state.liveVramBytes,
        peakVramBytes: state.peakVramBytes,
      };
    },
  };
})();
"""


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    if len(ordered) == 1:
        return round(float(ordered[0]), 3)
    k = (len(ordered) - 1) * (p / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return round(float(ordered[int(k)]), 3)
    return round(float(ordered[f] + (ordered[c] - ordered[f]) * (k - f)), 3)


def summarize_dist(values: list[float]) -> dict[str, float | None]:
    if not values:
        return {"p50": None, "p95": None, "p99": None, "mean": None}
    return {
        "p50": percentile(values, 50),
        "p95": percentile(values, 95),
        "p99": percentile(values, 99),
        "mean": round(float(statistics.fmean(values)), 3),
    }


def summarize_mean_p95(values: list[float]) -> dict[str, float | None]:
    if not values:
        return {"mean": None, "p95": None}
    return {
        "mean": round(float(statistics.fmean(values)), 3),
        "p95": percentile(values, 95),
    }


def read_workspace_version() -> str:
    cargo_toml = REPO_ROOT / "Cargo.toml"
    text = cargo_toml.read_text(encoding="utf-8")
    in_ws_pkg = False
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("["):
            in_ws_pkg = s == "[workspace.package]"
            continue
        if in_ws_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', s)
            if m:
                return m.group(1)
    return "unknown"


def read_git_head() -> tuple[str, str]:
    try:
        full = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=str(REPO_ROOT), text=True
        ).strip()
        short = subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(REPO_ROOT), text=True
        ).strip()
        return full, short
    except Exception:
        return "unknown", "unknown"


def find_chrome_executable() -> str:
    for candidate in [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        shutil.which("google-chrome"),
        shutil.which("chromium"),
    ]:
        if candidate and os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    raise RuntimeError("Google Chrome executable not found (expected /usr/bin/google-chrome)")


def get_chrome_cli_version(chrome_path: str) -> str:
    try:
        return subprocess.check_output([chrome_path, "--version"], text=True).strip()
    except Exception:
        return "unknown"


def query_harness_artifacts(rebuild: bool) -> dict[str, Any]:
    """Build (or verify fresh) `fabushi_harness --lib` and extract exact rlib/native link paths."""
    base_cmd = [
        "flock",
        "/tmp/cargo_build.lock",
        "env",
        "CARGO_BUILD_JOBS=4",
        "cargo",
        "build",
        "-p",
        "fabushi_harness",
        "--lib",
        "--message-format=json",
    ]
    # Always try --offline first (safe on offline devboxes even when rebuild=True); fall back online if needed.
    cmd_attempts = [base_cmd + ["--offline"], base_cmd]

    proc = None
    for cmd in cmd_attempts:
        proc = subprocess.run(cmd, cwd=str(REPO_ROOT), capture_output=True, text=True)
        if proc.returncode == 0:
            break
    assert proc is not None
    if proc.returncode != 0:
        raise RuntimeError(f"cargo build -p fabushi_harness --lib failed:\n{proc.stderr}")

    externs: dict[str, str] = {}
    dep_dirs: list[str] = []
    dep_dirs_seen: set[str] = set()
    native_paths: list[str] = []
    native_seen: set[str] = set()

    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        reason = obj.get("reason")
        if reason == "compiler-artifact":
            target = obj.get("target") or {}
            crate_name = str(target.get("name") or "").replace("-", "_")
            for fname in obj.get("filenames") or []:
                if fname.endswith(".rlib"):
                    parent = str(Path(fname).parent)
                    if parent not in dep_dirs_seen:
                        dep_dirs_seen.add(parent)
                        dep_dirs.append(parent)
                    if crate_name in ("fabushi_harness", "tokio", "serde_json"):
                        externs[crate_name] = fname
                elif fname.endswith((".so", ".dylib")):
                    parent = str(Path(fname).parent)
                    if parent not in dep_dirs_seen:
                        dep_dirs_seen.add(parent)
                        dep_dirs.append(parent)
        elif reason == "build-script-executed":
            for lp in obj.get("linked_paths") or []:
                if lp not in native_seen:
                    native_seen.add(lp)
                    native_paths.append(lp)

    for required in ("fabushi_harness", "tokio", "serde_json"):
        if required not in externs:
            raise RuntimeError(f"Missing `{required}` .rlib in cargo JSON build output")
    return {
        "externs": externs,
        "dep_dirs": dep_dirs,
        "native_paths": native_paths,
    }


def atomic_write_json(path: Path, payload: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.parent / f".{path.name}.tmp.{os.getpid()}"
    data = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    with open(tmp_path, "w", encoding="utf-8") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp_path, path)


def discover_cgroup_v2_dir() -> Path | None:
    try:
        cg_text = Path("/proc/self/cgroup").read_text(encoding="utf-8", errors="replace")
        for line in cg_text.splitlines():
            if line.startswith("0::"):
                rel = line.split("::", 1)[1].strip().lstrip("/")
                cand = Path("/sys/fs/cgroup") / rel if rel else Path("/sys/fs/cgroup")
                cur = cand
                while True:
                    if (cur / "memory.current").is_file():
                        return cur
                    if cur == Path("/sys/fs/cgroup") or cur.parent == cur:
                        break
                    cur = cur.parent
    except Exception:
        pass
    return None


def _read_int_file(path: Path) -> int | None:
    try:
        raw = path.read_text(encoding="utf-8").strip()
        if raw.isdigit():
            return int(raw)
    except Exception:
        pass
    return None


def count_lingering_chrome() -> tuple[int, list[int]]:
    my_uid = os.getuid()
    my_pid = os.getpid()
    pids: list[int] = []
    proc_root = Path("/proc")
    try:
        for entry in proc_root.iterdir():
            name = entry.name
            if not name.isdigit():
                continue
            pid = int(name)
            if pid == my_pid:
                continue
            try:
                status_text = (entry / "status").read_text(encoding="utf-8", errors="replace")
                uid_ok = False
                for line in status_text.splitlines():
                    if line.startswith("Uid:"):
                        parts = line.split()
                        if len(parts) >= 2 and int(parts[1]) == my_uid:
                            uid_ok = True
                        break
                if not uid_ok:
                    continue
                cmdline_raw = (entry / "cmdline").read_bytes()
                if not cmdline_raw:
                    continue
                argv0 = cmdline_raw.split(b"\x00", 1)[0].decode("utf-8", errors="replace")
                base = os.path.basename(argv0).lower()
                if base in ("chrome", "google-chrome", "google-chrome-stable", "chromium", "headless_shell", "chrome_crashpad_handler"):
                    pids.append(pid)
            except (FileNotFoundError, ProcessLookupError, PermissionError, OSError):
                continue
    except Exception:
        pass
    return len(pids), pids


def read_host_memory_telemetry() -> dict[str, Any]:
    cg_dir = discover_cgroup_v2_dir()
    cur_bytes = _read_int_file(cg_dir / "memory.current") if cg_dir else None
    peak_bytes = _read_int_file(cg_dir / "memory.peak") if cg_dir else None
    max_bytes = _read_int_file(cg_dir / "memory.max") if cg_dir else None
    anon_bytes: int | None = None
    file_bytes: int | None = None
    if cg_dir and (cg_dir / "memory.stat").is_file():
        try:
            for line in (cg_dir / "memory.stat").read_text(encoding="utf-8").splitlines():
                parts = line.split()
                if len(parts) == 2 and parts[1].isdigit():
                    if parts[0] == "anon":
                        anon_bytes = int(parts[1])
                    elif parts[0] == "file":
                        file_bytes = int(parts[1])
        except Exception:
            pass
    try:
        shm_usage = shutil.disk_usage("/dev/shm")
        shm_used_mb = round(shm_usage.used / (1024.0 * 1024.0), 2)
        shm_total_mb = round(shm_usage.total / (1024.0 * 1024.0), 2)
    except Exception:
        shm_used_mb = 0.0
        shm_total_mb = 0.0
    lingering_count, lingering_pids = count_lingering_chrome()
    mib = 1024.0 * 1024.0
    return {
        "cgroup_dir": str(cg_dir) if cg_dir else None,
        "cgroup_cur_mb": round(cur_bytes / mib, 2) if cur_bytes is not None else 0.0,
        "cgroup_peak_mb": round(peak_bytes / mib, 2) if peak_bytes is not None else 0.0,
        "cgroup_max_mb": round(max_bytes / mib, 2) if max_bytes is not None else None,
        "anon_mb": round(anon_bytes / mib, 2) if anon_bytes is not None else 0.0,
        "file_mb": round(file_bytes / mib, 2) if file_bytes is not None else 0.0,
        "shm_used_mb": shm_used_mb,
        "shm_total_mb": shm_total_mb,
        "lingering_chrome": lingering_count,
        "lingering_chrome_pids": lingering_pids,
    }


def kill_process_group(pgid: int, grace_sec: float = 2.0) -> None:
    if pgid <= 0:
        return
    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        return
    except PermissionError:
        return
    deadline = time.monotonic() + grace_sec
    while time.monotonic() < deadline:
        try:
            os.killpg(pgid, 0)
        except ProcessLookupError:
            return
        except PermissionError:
            return
        time.sleep(0.1)
    try:
        os.killpg(pgid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


class MemoryGuardAbort(RuntimeError):
    pass


def preflight_memory_guard(next_label: str, anon_limit_mb: float = 4096.0) -> dict[str, Any]:
    mem = read_host_memory_telemetry()
    if mem["lingering_chrome"] > 0 or mem["anon_mb"] > anon_limit_mb:
        print(
            f"[mem-guard] before {next_label}: anon={mem['anon_mb']:.0f}MB "
            f"lingering_chrome={mem['lingering_chrome']} — reaping stale chrome processes...",
            file=sys.stderr,
            flush=True,
        )
        for pid in mem["lingering_chrome_pids"]:
            try:
                os.kill(pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
        deadline = time.monotonic() + 5.0
        escalated = False
        while time.monotonic() < deadline:
            time.sleep(0.5)
            mem = read_host_memory_telemetry()
            if mem["lingering_chrome"] == 0 and mem["anon_mb"] <= anon_limit_mb:
                break
            if not escalated and time.monotonic() >= deadline - 3.0 and mem["lingering_chrome"] > 0:
                escalated = True
                for pid in mem["lingering_chrome_pids"]:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except (ProcessLookupError, PermissionError):
                        pass
        mem = read_host_memory_telemetry()
        if mem["anon_mb"] > anon_limit_mb:
            raise MemoryGuardAbort(
                f"Pre-flight OOM guard triggered before `{next_label}`: "
                f"cgroup anon={mem['anon_mb']:.1f}MiB > {anon_limit_mb:.0f}MiB "
                f"(cgroup_cur={mem['cgroup_cur_mb']:.1f}MiB, lingering_chrome={mem['lingering_chrome']}). "
                f"Aborting cleanly; all completed checkpoints are safely preserved on disk."
            )
    return mem


def compute_server_cache_fingerprint() -> dict[str, Any]:
    src_hash = hashlib.sha256(SERVER_SRC.read_bytes()).hexdigest()
    rlib_path = REPO_ROOT / "target" / "debug" / "libfabushi_harness.rlib"
    rlib_stat = rlib_path.stat() if rlib_path.is_file() else None
    harness_root = REPO_ROOT / "crates" / "fabushi_harness"
    max_src_mtime_ns = 0
    for cand in [harness_root / "Cargo.toml", *(harness_root / "src").rglob("*.rs")]:
        try:
            st = cand.stat()
            if st.st_mtime_ns > max_src_mtime_ns:
                max_src_mtime_ns = st.st_mtime_ns
        except OSError:
            pass
    return {
        "server_src_sha256": src_hash,
        "rlib_exists": rlib_stat is not None,
        "rlib_mtime_ns": rlib_stat.st_mtime_ns if rlib_stat else 0,
        "rlib_size": rlib_stat.st_size if rlib_stat else 0,
        "harness_src_max_mtime_ns": max_src_mtime_ns,
    }


def compile_scene_bench_server(out_dir: Path, artifacts: dict[str, Any]) -> Path:
    externs = artifacts["externs"]
    out_dir.mkdir(parents=True, exist_ok=True)
    out_bin = out_dir / "scene_bench_server"
    tmp_bin = out_dir / f".scene_bench_server.tmp.{os.getpid()}"
    has_mold = shutil.which("mold") is not None
    linker_flags = ["-C", "linker=clang", "-C", "debuginfo=0", "-C", "strip=debuginfo"]
    if has_mold:
        linker_flags += ["-C", "link-arg=-fuse-ld=mold", "-C", "link-arg=-Wl,--threads=2"]

    cmd = [
        "flock",
        "/tmp/cargo_build.lock",
        "rustc",
        "--edition",
        "2024",
        str(SERVER_SRC),
        "--extern",
        f"fabushi_harness={externs['fabushi_harness']}",
        "--extern",
        f"tokio={externs['tokio']}",
        "--extern",
        f"serde_json={externs['serde_json']}",
    ]
    for d in artifacts["dep_dirs"]:
        cmd += ["-L", f"dependency={d}"]
    for lp in artifacts["native_paths"]:
        cmd += ["-L", lp]
    cmd += [*linker_flags, "-o", str(tmp_bin)]

    proc = subprocess.run(cmd, cwd=str(REPO_ROOT), capture_output=True, text=True)
    if proc.returncode != 0:
        tmp_bin.unlink(missing_ok=True)
        raise RuntimeError(f"Failed to compile {SERVER_SRC}:\n{proc.stderr}")
    os.replace(tmp_bin, out_bin)
    return out_bin


def ensure_cached_scene_bench_server(cache_dir: Path, rebuild_harness: bool) -> Path:
    cache_dir.mkdir(parents=True, exist_ok=True)
    cached_bin = cache_dir / "scene_bench_server"
    fp_path = cache_dir / "fingerprint.json"
    cur_fp = compute_server_cache_fingerprint()
    harness_fresh = cur_fp["rlib_exists"] and cur_fp["rlib_mtime_ns"] >= cur_fp["harness_src_max_mtime_ns"]

    if not rebuild_harness and harness_fresh and cached_bin.is_file() and os.access(cached_bin, os.X_OK) and fp_path.is_file():
        try:
            saved_fp = json.loads(fp_path.read_text(encoding="utf-8"))
            if (
                saved_fp.get("server_src_sha256") == cur_fp["server_src_sha256"]
                and saved_fp.get("rlib_mtime_ns") == cur_fp["rlib_mtime_ns"]
                and saved_fp.get("rlib_size") == cur_fp["rlib_size"]
            ):
                print(
                    f"[bench] reusing cached stripped scene_bench_server ({cached_bin.stat().st_size / (1024 * 1024):.1f} MiB)",
                    file=sys.stderr,
                    flush=True,
                )
                return cached_bin
        except Exception:
            pass

    print("[bench] querying fabushi_harness artifacts & compiling stripped scene_bench_server...", file=sys.stderr, flush=True)
    artifacts = query_harness_artifacts(rebuild_harness or not harness_fresh)
    out_bin = compile_scene_bench_server(cache_dir, artifacts)
    atomic_write_json(fp_path, compute_server_cache_fingerprint())
    print(
        f"[bench] compiled stripped scene_bench_server ({out_bin.stat().st_size / (1024 * 1024):.1f} MiB)",
        file=sys.stderr,
        flush=True,
    )
    return out_bin


def probe_chrome_webgl2_on_page(page: Any) -> dict[str, Any]:
    page.goto("about:blank", timeout=15000)
    info = page.evaluate(
        """() => {
          const c = document.createElement('canvas');
          c.width = 4;
          c.height = 4;
          const gl = c.getContext('webgl2');
          if (!gl) return { ok: false };
          const dbg = gl.getExtension('WEBGL_debug_renderer_info');
          const out = {
            ok: true,
            version: gl.getParameter(gl.VERSION),
            renderer: dbg ? gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL) : gl.getParameter(gl.RENDERER),
            vendor: dbg ? gl.getParameter(dbg.UNMASKED_VENDOR_WEBGL) : gl.getParameter(gl.VENDOR),
            maxTextureSize: gl.getParameter(gl.MAX_TEXTURE_SIZE),
            userAgent: navigator.userAgent,
          };
          const lc = gl.getExtension('WEBGL_lose_context');
          if (lc) { try { lc.loseContext(); } catch (_) {} }
          return out;
        }"""
    )
    if not info or not info.get("ok"):
        raise RuntimeError("Chrome WebGL2 context unavailable under SwiftShader flags")
    return info


def make_empty_failure_record(
    scene_meta: dict[str, Any],
    fail_status: str,
    console_errors: list[str] | None = None,
    page_errors: list[str] | None = None,
    *,
    hung_gpu_killed: bool = False,
    elapsed_ms: float = 0.0,
) -> dict[str, Any]:
    return {
        "slug": scene_meta["slug"],
        "app_id": scene_meta["app_id"],
        "catalog_rank": scene_meta.get("catalog_rank"),
        "fapp_size_bytes": scene_meta.get("fapp_size_bytes"),
        "aot_gpu_load_score": scene_meta.get("aot_gpu_load_score"),
        "aot_profile": scene_meta.get("aot_profile"),
        "live_shim_aot": None,
        "live_governor_stats": None,
        "nav_to_dom_ready_ms": None,
        "nav_to_first_gl_draw_ms": None,
        "nav_to_first_frame_ready_ms": None,
        "first_frame_ready_fallback": True,
        "first_frame_ready_reason": fail_status,
        "warm_resume_to_frame1_ms": {"p50": None, "p95": None, "p99": None, "samples": []},
        "paused_raf_callbacks": 0,
        "paused_gl_draws": 0,
        "pause_window_ms": 0.0,
        "draw_calls_per_frame": {"mean": None, "p95": None},
        "triangles_per_frame": {"mean": None, "p95": None},
        "fbo_switches_per_frame": {"mean": None, "p95": None},
        "shaded_pixels_per_frame": {"mean": None, "p95": None},
        "canvas_backing_width": 0,
        "canvas_backing_height": 0,
        "reported_dpr": 1.0,
        "tex_uploads_per_frame": {"mean": None, "p95": None},
        "tex_upload_bytes_per_frame": {"mean": None, "p95": None},
        "sync_gpu_stalls": 0,
        "sync_gpu_stalls_breakdown": {},
        "boot_sync_stalls_breakdown": {},
        "shader_compile_count": 0,
        "compile_shader_count": 0,
        "link_program_count": 0,
        "shader_compile_total_ms": 0.0,
        "steady_shader_compile_count": 0,
        "canvas_resize_reallocations": 0,
        "js_raf_cpu_ms": {"p50": None, "p95": None, "p99": None},
        "longtask_count": 0,
        "longtask_total_ms": 0.0,
        "boot_longtask_count": 0,
        "boot_longtask_total_ms": 0.0,
        "frame_ms": {"p50": None, "p95": None, "p99": None, "mean": None},
        "fps": {"p50": None, "mean": None},
        "frames_sampled": 0,
        "sample_window_ms": 0.0,
        "estimated_vram_bytes": 0,
        "peak_vram_bytes": 0,
        "console_errors": list(console_errors or []),
        "page_errors": list(page_errors or []),
        "hung_gpu_killed": hung_gpu_killed,
        "elapsed_ms": round(float(elapsed_ms), 2),
        "status": fail_status,
    }


def benchmark_single_scene(
    ctx: Any,
    scene_meta: dict[str, Any],
    sample_ms: int,
    nav_timeout_ms: int,
    resume_trials: int = 5,
) -> tuple[dict[str, Any], dict[str, Any]]:
    t_scene_start = time.monotonic()
    url = scene_meta["url"]
    console_errors: list[str] = []
    page_errors: list[str] = []

    ctx.set_default_timeout(15000)
    ctx.set_default_navigation_timeout(nav_timeout_ms)

    probe_page = ctx.pages[0] if ctx.pages else ctx.new_page()
    gl_probe = probe_chrome_webgl2_on_page(probe_page)

    page = ctx.new_page()
    if probe_page is not page:
        try:
            probe_page.close()
        except Exception:
            pass

    page.add_init_script(PROBE_INIT_JS)
    page.on(
        "console",
        lambda msg: console_errors.append(msg.text[:300])
        if msg.type == "error" and len(console_errors) < 30
        else None,
    )
    page.on(
        "pageerror",
        lambda err: page_errors.append(str(err)[:300])
        if len(page_errors) < 30
        else None,
    )

    status = "ok"
    first_frame_fallback = False

    def fail_rec(fail_status: str) -> tuple[dict[str, Any], dict[str, Any]]:
        return (
            make_empty_failure_record(
                scene_meta,
                fail_status,
                console_errors,
                page_errors,
                hung_gpu_killed=False,
                elapsed_ms=(time.monotonic() - t_scene_start) * 1000.0,
            ),
            gl_probe,
        )

    t_nav_start = time.monotonic()
    try:
        page.goto(url, wait_until="domcontentloaded", timeout=nav_timeout_ms)
    except Exception as exc:
        err_str = str(exc)
        page_errors.append(f"goto_error: {err_str[:260]}")
        return fail_rec("timeout" if "Timeout" in err_str else "error")

    # Wait for real first_frame_ready event using wait_for_function (enforces hard Playwright
    # timeout even if a module script stalls the renderer main thread!).
    # If the bridge fires a premature timeout (`safety_timeout` / `ready_timeout` /
    # `loader_timeout`) while totalRafTicks <= 1, keep waiting up to nav_timeout_ms so
    # heavy scenes still booting (terrain workers / shader warmup) record genuine draws.
    elapsed_ms = (time.monotonic() - t_nav_start) * 1000.0
    remaining_ms = max(1000, int(nav_timeout_ms - elapsed_ms))
    try:
        page.wait_for_function(
            """() => {
              const b = window.__FABUSHI_BENCH__ && window.__FABUSHI_BENCH__.getBootState();
              if (!b || b.firstFrameReadyMs === null) return false;
              const r = String(b.firstFrameReadyReason || '');
              const premature = (r === 'safety_timeout' || r === 'ready_timeout' || r === 'loader_timeout');
              if (premature && (b.totalRafTicks || 0) <= 1) return false;
              return true;
            }""",
            polling=100,
            timeout=remaining_ms,
        )
    except Exception:
        first_frame_fallback = True
        status = "timeout"
        try:
            page.wait_for_function("() => true", polling=100, timeout=3000)
        except Exception:
            page_errors.append("main_thread_blocked_at_timeout")
            return fail_rec("timeout")

    try:
        boot_state = page.evaluate("() => window.__FABUSHI_BENCH__.getBootState()")
    except Exception as exc:
        page_errors.append(f"post_boot_eval_error: {str(exc)[:240]}")
        return fail_rec("timeout")

    if boot_state.get("firstFrameReadyMs") is None:
        first_frame_fallback = True
        status = "timeout"

    # If status == "timeout" after boot, only collect steady-state if page responds within 3s.
    if status == "timeout":
        try:
            page.wait_for_function("() => true", polling=100, timeout=3000)
        except Exception:
            page_errors.append("main_thread_unresponsive_before_steady")
            return fail_rec("timeout")

    # Short settle after ready before steady-state window
    page.wait_for_timeout(300)

    # Steady-state measurement window
    try:
        page.evaluate("() => window.__FABUSHI_BENCH__.beginSteadySample()")
        page.wait_for_timeout(sample_ms)

        # For very slow scenes on SwiftShader (e.g. < 2 FPS), wait up to 12s for >= 2 frames
        # (or up to 3s for >= 4 frames) using wait_for_function with hard timeout.
        steady_count = page.evaluate("() => window.__FABUSHI_BENCH__.getSteadyFrameCount()")
        if steady_count < 2:
            try:
                page.wait_for_function(
                    "() => window.__FABUSHI_BENCH__.getSteadyFrameCount() >= 2",
                    polling=200,
                    timeout=12000,
                )
            except Exception:
                pass
            steady_count = page.evaluate("() => window.__FABUSHI_BENCH__.getSteadyFrameCount()")
        if 2 <= steady_count < 4:
            try:
                page.wait_for_function(
                    "() => window.__FABUSHI_BENCH__.getSteadyFrameCount() >= 4",
                    polling=200,
                    timeout=3000,
                )
            except Exception:
                pass
        steady = page.evaluate("() => window.__FABUSHI_BENCH__.endSteadySample()")
    except Exception as exc:
        page_errors.append(f"steady_eval_error: {str(exc)[:240]}")
        return fail_rec("timeout")

    frames = steady.get("frames") or []

    # Pause verification + bounded Warm Resume Latency trials (skip if frames_sampled == 0)
    pause_stats = {"pausedRafCallbacks": 0, "pausedGlDraws": 0, "pauseWindowMs": 0.0}
    resume_samples: list[float] = []
    if len(frames) > 0:
        try:
            page.evaluate("() => window.__FABUSHI_BENCH__.suspendHost()")
            page.wait_for_timeout(150)  # allow any single in-flight rAF tick to drain
            page.evaluate("() => window.__FABUSHI_BENCH__.beginPauseWindow()")
            page.wait_for_timeout(500)
            pause_stats = page.evaluate("() => window.__FABUSHI_BENCH__.endPauseWindow()")

            resume_budget_deadline = time.monotonic() + 15.0
            for trial in range(resume_trials):
                if time.monotonic() >= resume_budget_deadline:
                    break
                if trial > 0:
                    page.evaluate("() => window.__FABUSHI_BENCH__.suspendHost()")
                    page.wait_for_timeout(120)
                    if time.monotonic() >= resume_budget_deadline:
                        break
                res = page.evaluate("() => window.__FABUSHI_BENCH__.measureWarmResumeOnce(6000)")
                if res and res.get("ms") is not None:
                    resume_samples.append(round(float(res["ms"]), 3))
                if time.monotonic() >= resume_budget_deadline:
                    break
                page.wait_for_timeout(120)
        except Exception as exc:
            page_errors.append(f"pause_resume_error: {str(exc)[:240]}")

    # Compute statistics from sampled steady-state frames
    dt_vals = [float(f["dtMs"]) for f in frames if f.get("dtMs") is not None and f["dtMs"] > 0]
    cpu_vals = [float(f["cpuMs"]) for f in frames if f.get("cpuMs") is not None]
    draw_vals = [float(f["draws"]) for f in frames]
    tri_vals = [float(f["tris"]) for f in frames]
    fbo_vals = [float(f["fboSwitches"]) for f in frames]
    pix_vals = [float(f["shadedPixels"]) for f in frames]
    tex_up_vals = [float(f["texUploads"]) for f in frames]
    tex_bytes_vals = [float(f["texUploadBytes"]) for f in frames]

    frame_ms_dist = summarize_dist(dt_vals)
    fps_p50 = round(1000.0 / frame_ms_dist["p50"], 2) if frame_ms_dist["p50"] and frame_ms_dist["p50"] > 0 else None
    fps_mean = round(1000.0 / frame_ms_dist["mean"], 2) if frame_ms_dist["mean"] and frame_ms_dist["mean"] > 0 else None

    js_raf_dist_full = summarize_dist(cpu_vals)
    js_raf_cpu_ms = {
        "p50": js_raf_dist_full["p50"],
        "p95": js_raf_dist_full["p95"],
        "p99": js_raf_dist_full["p99"],
    }

    warm_dist_full = summarize_dist(resume_samples)
    warm_resume_to_frame1_ms = {
        "p50": warm_dist_full["p50"],
        "p95": warm_dist_full["p95"],
        "p99": warm_dist_full["p99"],
        "samples": resume_samples,
    }

    sync_bd = steady.get("syncStallsBreakdown") or {}
    sync_total = sum(int(sync_bd.get(k, 0)) for k in ("finish", "readPixels", "getShaderParameter", "getProgramParameter"))

    post_lt = steady.get("postReadyLongTasks") or []
    boot_lt = steady.get("bootLongTasks") or []

    # Prefer live server-injected AOT gpuLoadScore (automatically reflects SP-M1 multi-file profiling!)
    live_shim_aot = steady.get("liveShimAot")
    aot_gpu_load_score = (
        int(live_shim_aot["gpuLoadScore"])
        if isinstance(live_shim_aot, dict) and isinstance(live_shim_aot.get("gpuLoadScore"), (int, float))
        else scene_meta.get("aot_gpu_load_score")
    )

    canvas_info = steady.get("canvas") or {}

    record = {
        "slug": scene_meta["slug"],
        "app_id": scene_meta["app_id"],
        "catalog_rank": scene_meta.get("catalog_rank"),
        "fapp_size_bytes": scene_meta.get("fapp_size_bytes"),
        "aot_gpu_load_score": aot_gpu_load_score,
        "aot_profile": scene_meta.get("aot_profile"),
        "live_shim_aot": live_shim_aot,
        "live_governor_stats": steady.get("liveGovStats"),
        "nav_to_dom_ready_ms": round(float(steady["domReadyMs"]), 3) if steady.get("domReadyMs") is not None else None,
        "nav_to_first_gl_draw_ms": round(float(steady["firstGlDrawMs"]), 3) if steady.get("firstGlDrawMs") is not None else None,
        "nav_to_first_frame_ready_ms": round(float(steady["firstFrameReadyMs"]), 3) if steady.get("firstFrameReadyMs") is not None else None,
        "first_frame_ready_fallback": first_frame_fallback,
        "first_frame_ready_reason": steady.get("firstFrameReadyReason"),
        "warm_resume_to_frame1_ms": warm_resume_to_frame1_ms,
        "paused_raf_callbacks": int(pause_stats.get("pausedRafCallbacks", 0)),
        "paused_gl_draws": int(pause_stats.get("pausedGlDraws", 0)),
        "pause_window_ms": round(float(pause_stats.get("pauseWindowMs", 0.0)), 2),
        "draw_calls_per_frame": summarize_mean_p95(draw_vals),
        "triangles_per_frame": summarize_mean_p95(tri_vals),
        "fbo_switches_per_frame": summarize_mean_p95(fbo_vals),
        "shaded_pixels_per_frame": summarize_mean_p95(pix_vals),
        "canvas_backing_width": int(canvas_info.get("width", 0)),
        "canvas_backing_height": int(canvas_info.get("height", 0)),
        "reported_dpr": round(float(canvas_info.get("reportedDpr", 1.0)), 3),
        "tex_uploads_per_frame": summarize_mean_p95(tex_up_vals),
        "tex_upload_bytes_per_frame": summarize_mean_p95(tex_bytes_vals),
        "sync_gpu_stalls": sync_total,
        "sync_gpu_stalls_breakdown": sync_bd,
        "boot_sync_stalls_breakdown": steady.get("bootSyncStallsBreakdown") or {},
        "shader_compile_count": int(steady.get("shaderCompileCount", 0)),
        "compile_shader_count": int(steady.get("compileShaderCount", 0)),
        "link_program_count": int(steady.get("linkProgramCount", 0)),
        "shader_compile_total_ms": round(float(steady.get("shaderCompileTotalMs", 0.0)), 3),
        "steady_shader_compile_count": int(steady.get("steadyShaderCompileCount", 0)),
        "canvas_resize_reallocations": int(steady.get("canvasResizeReallocations", 0)),
        "js_raf_cpu_ms": js_raf_cpu_ms,
        "longtask_count": len(post_lt),
        "longtask_total_ms": round(sum(float(x.get("duration", 0.0)) for x in post_lt), 3),
        "boot_longtask_count": len(boot_lt),
        "boot_longtask_total_ms": round(sum(float(x.get("duration", 0.0)) for x in boot_lt), 3),
        "frame_ms": frame_ms_dist,
        "fps": {"p50": fps_p50, "mean": fps_mean},
        "frames_sampled": len(frames),
        "sample_window_ms": round(float(steady.get("sampleWindowMs", 0.0)), 2),
        "estimated_vram_bytes": int(steady.get("estimatedVramBytes", 0)),
        "peak_vram_bytes": int(steady.get("peakVramBytes", 0)),
        "console_errors": console_errors,
        "page_errors": page_errors,
        "hung_gpu_killed": False,
        "elapsed_ms": round((time.monotonic() - t_scene_start) * 1000.0, 2),
        "status": status,
    }
    return record, gl_probe


def read_cdp_js_heap_bytes(cdp: Any) -> int | None:
    try:
        res = cdp.send("Performance.getMetrics")
        for item in res.get("metrics", []):
            if item.get("name") == "JSHeapUsedSize":
                return int(item.get("value", 0))
    except Exception:
        pass
    return None


def resolve_switch_cycle_slugs(scenes_manifest: dict[str, dict[str, Any]], ordered_slugs: list[str]) -> list[str]:
    cycle_slugs = [s for s in SWITCH_CYCLE_PREFERRED if s in scenes_manifest]
    if len(cycle_slugs) < 6:
        for s in ordered_slugs:
            if s not in cycle_slugs and s in scenes_manifest:
                cycle_slugs.append(s)
            if len(cycle_slugs) >= 6:
                break
    return cycle_slugs


def run_switch_cycle_probe(
    ctx: Any,
    scenes_manifest: dict[str, dict[str, Any]],
    ordered_slugs: list[str],
    nav_timeout_ms: int,
    progress_path: Path | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    t_start = time.monotonic()
    cycle_slugs = resolve_switch_cycle_slugs(scenes_manifest, ordered_slugs)

    ctx.set_default_timeout(15000)
    ctx.set_default_navigation_timeout(nav_timeout_ms)

    probe_page = ctx.pages[0] if ctx.pages else ctx.new_page()
    gl_probe = probe_chrome_webgl2_on_page(probe_page)

    page = ctx.new_page()
    if probe_page is not page:
        try:
            probe_page.close()
        except Exception:
            pass

    page.add_init_script(PROBE_INIT_JS)
    cdp = ctx.new_cdp_session(page)
    cdp.send("Performance.enable")

    # Baseline on blank tab after GC
    page.goto("about:blank")
    try:
        cdp.send("HeapProfiler.collectGarbage")
    except Exception:
        pass
    page.wait_for_timeout(150)
    baseline_js_heap = read_cdp_js_heap_bytes(cdp) or 0
    baseline_vram = 0
    baseline_host_anon_mb = read_host_memory_telemetry()["anon_mb"]

    peak_vram = 0
    peak_js_heap = baseline_js_heap
    warm_resume_samples: list[float] = []
    preload_promote_samples: list[float] = []
    per_step: list[dict[str, Any]] = []
    post_cycle_vram = 0
    post_cycle_js_heap = baseline_js_heap
    post_cycle_host_anon_mb = baseline_host_anon_mb

    def build_current_summary(cur_status: str) -> dict[str, Any]:
        warm_dist = summarize_dist(warm_resume_samples)
        preload_dist = summarize_dist(preload_promote_samples)
        return {
            "status": cur_status,
            "hung_gpu_killed": False,
            "elapsed_ms": round((time.monotonic() - t_start) * 1000.0, 2),
            "scenes_cycled": cycle_slugs,
            "baseline_vram_bytes": baseline_vram,
            "peak_cycle_vram_bytes": peak_vram,
            "post_cycle_vram_bytes": post_cycle_vram,
            "vram_leak_delta_bytes": post_cycle_vram - baseline_vram,
            "baseline_js_heap_bytes": baseline_js_heap,
            "peak_cycle_js_heap_bytes": peak_js_heap,
            "post_cycle_js_heap_bytes": post_cycle_js_heap,
            "js_heap_delta_bytes": post_cycle_js_heap - baseline_js_heap,
            "baseline_host_anon_mb": baseline_host_anon_mb,
            "post_cycle_host_anon_mb": post_cycle_host_anon_mb,
            "host_mem_anon_delta_mb": round(post_cycle_host_anon_mb - baseline_host_anon_mb, 2),
            "warm_resume_to_frame1_ms": {
                "p50": warm_dist["p50"],
                "p95": warm_dist["p95"],
                "p99": warm_dist["p99"],
                "samples": list(warm_resume_samples),
            },
            "warm_preload_promote_to_frame1_ms": {
                "p50": preload_dist["p50"],
                "p95": preload_dist["p95"],
                "p99": preload_dist["p99"],
                "samples": list(preload_promote_samples),
            },
            "per_step": list(per_step),
        }

    def flush_partial() -> None:
        if progress_path is not None:
            try:
                atomic_write_json(
                    progress_path,
                    {"switch_cycle_summary": build_current_summary("running"), "gl_probe": gl_probe},
                )
            except Exception:
                pass

    flush_partial()

    for slug in cycle_slugs:
        meta = scenes_manifest[slug]
        t_nav = time.monotonic()
        boot: dict[str, Any] = {}
        live_vram = 0
        heap_now = 0
        pstat: dict[str, Any] = {"pausedRafCallbacks": 0, "pausedGlDraws": 0}
        resume_ms = None
        step_status = "ok"
        try:
            page.goto(meta["url"], wait_until="domcontentloaded", timeout=nav_timeout_ms)
            rem_ms = max(1000, int(nav_timeout_ms - (time.monotonic() - t_nav) * 1000.0))
            try:
                page.wait_for_function(
                    "() => { const b = window.__FABUSHI_BENCH__ && window.__FABUSHI_BENCH__.getBootState(); return !!(b && b.firstFrameReadyMs !== null); }",
                    polling=100,
                    timeout=rem_ms,
                )
            except Exception:
                step_status = "timeout"
            try:
                page.wait_for_function("() => true", polling=100, timeout=3000)
                boot = page.evaluate("() => window.__FABUSHI_BENCH__.getBootState()")
            except Exception:
                boot = {}
                step_status = "timeout"
            if boot:
                page.wait_for_timeout(350)
                vram_snap = page.evaluate("() => window.__FABUSHI_BENCH__.getVramSnapshot()")
                live_vram = int(vram_snap.get("estimatedVramBytes", 0))
                step_peak_vram = int(vram_snap.get("peakVramBytes", 0))
                peak_vram = max(peak_vram, step_peak_vram, live_vram)
                heap_now = read_cdp_js_heap_bytes(cdp) or 0
                peak_js_heap = max(peak_js_heap, heap_now)

                # Suspend -> verify paused -> warm resume -> measure latency -> suspend for switch
                page.evaluate("() => window.__FABUSHI_BENCH__.suspendHost()")
                page.wait_for_timeout(150)
                page.evaluate("() => window.__FABUSHI_BENCH__.beginPauseWindow()")
                page.wait_for_timeout(250)
                pstat = page.evaluate("() => window.__FABUSHI_BENCH__.endPauseWindow()")
                res = page.evaluate("() => window.__FABUSHI_BENCH__.measureWarmResumeOnce(6000)")
                resume_ms = round(float(res["ms"]), 3) if res and res.get("ms") is not None else None
                if resume_ms is not None:
                    warm_resume_samples.append(resume_ms)
                page.wait_for_timeout(120)
                page.evaluate("() => window.__FABUSHI_BENCH__.suspendHost()")
        except Exception as exc:
            step_status = "timeout" if "Timeout" in str(exc) else "error"

        nav_ready_wall_ms = round((time.monotonic() - t_nav) * 1000.0, 2)
        per_step.append(
            {
                "slug": slug,
                "status": step_status,
                "nav_to_first_frame_ready_ms": round(float(boot["firstFrameReadyMs"]), 2)
                if boot.get("firstFrameReadyMs") is not None
                else None,
                "nav_ready_wall_ms": nav_ready_wall_ms,
                "live_vram_bytes": live_vram,
                "js_heap_bytes": heap_now,
                "paused_raf_callbacks": int(pstat.get("pausedRafCallbacks", 0)),
                "paused_gl_draws": int(pstat.get("pausedGlDraws", 0)),
                "warm_resume_to_frame1_ms": resume_ms,
            }
        )
        post_cycle_js_heap = heap_now or post_cycle_js_heap
        post_cycle_host_anon_mb = read_host_memory_telemetry()["anon_mb"]
        flush_partial()

    # Teardown cycle: navigate back to about:blank and collect garbage to check leak delta
    try:
        page.goto("about:blank", timeout=15000)
        try:
            cdp.send("HeapProfiler.collectGarbage")
        except Exception:
            pass
        page.wait_for_timeout(200)
        post_vram_snap = page.evaluate("() => window.__FABUSHI_BENCH__.getVramSnapshot()")
        post_cycle_vram = int(post_vram_snap.get("estimatedVramBytes", 0))
        post_cycle_js_heap = read_cdp_js_heap_bytes(cdp) or 0
    except Exception:
        post_cycle_vram = 0
        post_cycle_js_heap = read_cdp_js_heap_bytes(cdp) or 0

    post_cycle_host_anon_mb = read_host_memory_telemetry()["anon_mb"]
    flush_partial()

    # Warm preload promotion probe: load preload_url in a background tab, verify it self-freezes,
    # then promote via resumeView() and measure exact warm_preload_promote_to_frame1_ms.
    for slug in cycle_slugs[:3]:
        meta = scenes_manifest[slug]
        p2 = ctx.new_page()
        try:
            p2.add_init_script(PROBE_INIT_JS)
            t_pre = time.monotonic()
            p2.goto(meta["preload_url"], wait_until="domcontentloaded", timeout=nav_timeout_ms)
            rem_ms = max(1000, int(nav_timeout_ms - (time.monotonic() - t_pre) * 1000.0))
            try:
                p2.wait_for_function(
                    "() => { const b = window.__FABUSHI_BENCH__ && window.__FABUSHI_BENCH__.getBootState(); return !!(b && b.firstFrameReadyMs !== null); }",
                    polling=100,
                    timeout=rem_ms,
                )
            except Exception:
                pass
            p2.wait_for_timeout(150)
            res = p2.evaluate("() => window.__FABUSHI_BENCH__.measureWarmResumeOnce(6000)")
            if res and res.get("ms") is not None:
                preload_promote_samples.append(round(float(res["ms"]), 3))
        except Exception:
            pass
        finally:
            try:
                p2.close()
            except Exception:
                pass
        flush_partial()

    summary = build_current_summary("ok")
    return summary, gl_probe


def _run_worker_scene(req_path: Path, out_path: Path) -> int:
    try:
        os.nice(10)
    except OSError:
        pass
    req = json.loads(req_path.read_text(encoding="utf-8"))
    from playwright.sync_api import sync_playwright

    with sync_playwright() as p:
        ctx = p.chromium.launch_persistent_context(
            user_data_dir=req["user_data_dir"],
            executable_path=req["chrome_path"],
            headless=True,
            args=CHROME_WEBGL2_ARGS,
            viewport={"width": 1280, "height": 720},
            device_scale_factor=float(req["dpr"]),
        )
        try:
            record, gl_probe = benchmark_single_scene(
                ctx=ctx,
                scene_meta=req["scene_meta"],
                sample_ms=int(req["sample_ms"]),
                nav_timeout_ms=int(req["nav_timeout_ms"]),
            )
        finally:
            try:
                ctx.close()
            except Exception:
                pass
    atomic_write_json(out_path, {"record": record, "gl_probe": gl_probe})
    return 0


def _run_worker_switch(req_path: Path, out_path: Path) -> int:
    try:
        os.nice(10)
    except OSError:
        pass
    req = json.loads(req_path.read_text(encoding="utf-8"))
    from playwright.sync_api import sync_playwright

    with sync_playwright() as p:
        ctx = p.chromium.launch_persistent_context(
            user_data_dir=req["user_data_dir"],
            executable_path=req["chrome_path"],
            headless=True,
            args=CHROME_WEBGL2_ARGS,
            viewport={"width": 1280, "height": 720},
            device_scale_factor=float(req["dpr"]),
        )
        try:
            summary, gl_probe = run_switch_cycle_probe(
                ctx=ctx,
                scenes_manifest=req["scenes_manifest"],
                ordered_slugs=req["ordered_slugs"],
                nav_timeout_ms=int(req["nav_timeout_ms"]),
                progress_path=out_path.with_name("out_partial.json"),
            )
        finally:
            try:
                ctx.close()
            except Exception:
                pass
    atomic_write_json(out_path, {"switch_cycle_summary": summary, "gl_probe": gl_probe})
    return 0


def _spawn_isolated_worker(
    worker_flag: str,
    req_payload: dict[str, Any],
    scratch_root: Path,
    label: str,
    timeout_sec: int,
) -> tuple[dict[str, Any] | None, bool, float, dict[str, Any], str]:
    """Run one fresh Chromium worker in its own process group with live memory sampling & killpg watchdog."""
    worker_dir = Path(tempfile.mkdtemp(prefix="w_", dir=str(scratch_root)))
    profile_dir = worker_dir / "p"
    xdg_cfg = worker_dir / "c"
    xdg_cache = worker_dir / "k"
    worker_tmp = worker_dir / "t"
    for d in (profile_dir, xdg_cfg, xdg_cache, worker_tmp):
        d.mkdir(parents=True, exist_ok=True)

    req_file = worker_dir / "req.json"
    out_file = worker_dir / "out.json"
    err_file = worker_dir / "worker.stderr.log"

    req_full = dict(req_payload)
    req_full["user_data_dir"] = str(profile_dir)
    atomic_write_json(req_file, req_full)

    child_env = dict(os.environ)
    child_env["XDG_CONFIG_HOME"] = str(xdg_cfg)
    child_env["XDG_CACHE_HOME"] = str(xdg_cache)
    child_env["TMPDIR"] = str(worker_tmp)

    cmd = [
        sys.executable,
        str(Path(__file__).resolve()),
        worker_flag,
        str(req_file),
        "--_worker-out",
        str(out_file),
    ]

    t0 = time.monotonic()
    timed_out = False
    peak_anon_mb = 0.0
    peak_cur_mb = 0.0
    peak_shm_mb = 0.0
    stderr_tail = ""
    out_data: dict[str, Any] | None = None

    try:
        with open(err_file, "w", encoding="utf-8") as err_fh:
            proc = subprocess.Popen(
                cmd,
                cwd=str(REPO_ROOT),
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=err_fh,
                env=child_env,
                start_new_session=True,
            )
            pgid = proc.pid
            deadline = t0 + float(timeout_sec)
            try:
                while True:
                    rc = proc.poll()
                    live_mem = read_host_memory_telemetry()
                    if live_mem["anon_mb"] > peak_anon_mb:
                        peak_anon_mb = live_mem["anon_mb"]
                    if live_mem["cgroup_cur_mb"] > peak_cur_mb:
                        peak_cur_mb = live_mem["cgroup_cur_mb"]
                    if live_mem["shm_used_mb"] > peak_shm_mb:
                        peak_shm_mb = live_mem["shm_used_mb"]
                    if rc is not None:
                        break
                    if time.monotonic() >= deadline:
                        timed_out = True
                        print(
                            f"[watchdog] `{label}` exceeded {timeout_sec}s wall-clock cap — sending killpg SIGTERM/SIGKILL (pgid={pgid})",
                            file=sys.stderr,
                            flush=True,
                        )
                        kill_process_group(pgid, grace_sec=2.0)
                        try:
                            proc.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            pass
                        break
                    time.sleep(0.5)
            finally:
                # Guarantee zero lingering Chromium/GPU/Playwright processes from this group.
                kill_process_group(pgid, grace_sec=1.0)

        if err_file.is_file():
            stderr_tail = err_file.read_text(encoding="utf-8", errors="replace")[-1200:]
        partial_file = worker_dir / "out_partial.json"
        if not timed_out and out_file.is_file():
            out_data = json.loads(out_file.read_text(encoding="utf-8"))
        elif timed_out and partial_file.is_file():
            try:
                out_data = json.loads(partial_file.read_text(encoding="utf-8"))
            except Exception:
                out_data = None
        elif not timed_out:
            raise RuntimeError(
                f"Isolated worker for `{label}` exited rc={proc.returncode} without writing output.\n{stderr_tail}"
            )
    finally:
        shutil.rmtree(worker_dir, ignore_errors=True)

    # Allow kernel page & FD reclamation between fresh Chromium instances.
    time.sleep(0.5)
    post_mem = read_host_memory_telemetry()
    if post_mem["lingering_chrome"] > 0:
        for pid in post_mem["lingering_chrome_pids"]:
            try:
                os.kill(pid, signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        time.sleep(0.3)
        post_mem = read_host_memory_telemetry()

    post_mem["scene_peak_anon_mb"] = round(max(peak_anon_mb, post_mem["anon_mb"]), 2)
    post_mem["scene_peak_cur_mb"] = round(max(peak_cur_mb, post_mem["cgroup_cur_mb"]), 2)
    post_mem["scene_peak_shm_mb"] = round(max(peak_shm_mb, post_mem["shm_used_mb"]), 2)
    elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
    return out_data, timed_out, elapsed_ms, post_mem, stderr_tail


def log_host_mem(label: str, mem: dict[str, Any]) -> None:
    print(
        f"[mem] after {label}: cgroup_cur={mem['cgroup_cur_mb']:.0f}MB "
        f"(anon={mem['anon_mb']:.0f}MB, file={mem['file_mb']:.0f}MB) "
        f"scene_peak_cur={mem.get('scene_peak_cur_mb', mem['cgroup_cur_mb']):.0f}MB "
        f"(scene_peak_anon={mem.get('scene_peak_anon_mb', mem['anon_mb']):.0f}MB) "
        f"peak={mem['cgroup_peak_mb']:.0f}MB "
        f"shm={mem.get('scene_peak_shm_mb', mem['shm_used_mb']):.0f}/{mem['shm_total_mb']:.0f}MB "
        f"lingering_chrome={mem['lingering_chrome']}",
        file=sys.stderr,
        flush=True,
    )


def run_isolated_scene_subprocess(
    scene_meta: dict[str, Any],
    chrome_path: str,
    sample_ms: int,
    nav_timeout_ms: int,
    dpr: float,
    scene_timeout_sec: int,
    scratch_root: Path,
) -> tuple[dict[str, Any], dict[str, Any] | None, dict[str, Any]]:
    slug = scene_meta["slug"]
    preflight_memory_guard(slug)
    out_data, timed_out, elapsed_ms, mem, _stderr_tail = _spawn_isolated_worker(
        worker_flag="--_worker-scene-json",
        req_payload={
            "chrome_path": chrome_path,
            "scene_meta": scene_meta,
            "sample_ms": sample_ms,
            "nav_timeout_ms": nav_timeout_ms,
            "dpr": dpr,
        },
        scratch_root=scratch_root,
        label=slug,
        timeout_sec=scene_timeout_sec,
    )
    if timed_out or not out_data:
        record = make_empty_failure_record(
            scene_meta,
            "timeout",
            console_errors=[],
            page_errors=[f"scene_watchdog_timeout_after_{scene_timeout_sec}s"],
            hung_gpu_killed=True,
            elapsed_ms=elapsed_ms,
        )
        gl_probe = None
    else:
        record = out_data["record"]
        record["elapsed_ms"] = elapsed_ms
        gl_probe = out_data.get("gl_probe")

    record["host_mem_anon_mb"] = mem["anon_mb"]
    record["host_mem_peak_anon_mb"] = mem["scene_peak_anon_mb"]
    record["host_mem_current_mb"] = mem["cgroup_cur_mb"]
    record["host_mem_peak_current_mb"] = mem["scene_peak_cur_mb"]
    record["host_mem_peak_mb"] = mem["cgroup_peak_mb"]
    record["shm_used_mb"] = mem["scene_peak_shm_mb"]
    record["lingering_chrome"] = int(mem["lingering_chrome"])
    log_host_mem(slug, mem)
    return record, gl_probe, mem


def run_isolated_switch_cycle_subprocess(
    scenes_manifest: dict[str, dict[str, Any]],
    ordered_slugs: list[str],
    chrome_path: str,
    nav_timeout_ms: int,
    dpr: float,
    scratch_root: Path,
    timeout_sec: int = 240,
) -> tuple[dict[str, Any], dict[str, Any] | None, dict[str, Any]]:
    preflight_memory_guard("switch_cycle")
    cycle_slugs = resolve_switch_cycle_slugs(scenes_manifest, ordered_slugs)
    out_data, timed_out, elapsed_ms, mem, _stderr_tail = _spawn_isolated_worker(
        worker_flag="--_worker-switch-json",
        req_payload={
            "chrome_path": chrome_path,
            "scenes_manifest": {s: scenes_manifest[s] for s in cycle_slugs},
            "ordered_slugs": cycle_slugs,
            "nav_timeout_ms": nav_timeout_ms,
            "dpr": dpr,
        },
        scratch_root=scratch_root,
        label="switch_cycle",
        timeout_sec=timeout_sec,
    )
    if timed_out:
        if out_data and isinstance(out_data.get("switch_cycle_summary"), dict):
            summary = dict(out_data["switch_cycle_summary"])
            summary["status"] = "timeout"
            summary["hung_gpu_killed"] = True
            summary["elapsed_ms"] = elapsed_ms
            done_slugs = {s.get("slug") for s in summary.get("per_step") or []}
            for slug in cycle_slugs:
                if slug not in done_slugs:
                    summary.setdefault("per_step", []).append(
                        {
                            "slug": slug,
                            "status": "timeout",
                            "hung_gpu_killed": True,
                            "nav_to_first_frame_ready_ms": None,
                            "nav_ready_wall_ms": None,
                            "live_vram_bytes": 0,
                            "js_heap_bytes": 0,
                            "paused_raf_callbacks": 0,
                            "paused_gl_draws": 0,
                            "warm_resume_to_frame1_ms": None,
                        }
                    )
                    break
            gl_probe = out_data.get("gl_probe")
        else:
            summary = {
                "status": "timeout",
                "hung_gpu_killed": True,
                "elapsed_ms": elapsed_ms,
                "scenes_cycled": cycle_slugs,
                "baseline_vram_bytes": 0,
                "peak_cycle_vram_bytes": 0,
                "post_cycle_vram_bytes": 0,
                "vram_leak_delta_bytes": 0,
                "baseline_js_heap_bytes": 0,
                "peak_cycle_js_heap_bytes": 0,
                "post_cycle_js_heap_bytes": 0,
                "js_heap_delta_bytes": 0,
                "warm_resume_to_frame1_ms": {"p50": None, "p95": None, "p99": None, "samples": []},
                "warm_preload_promote_to_frame1_ms": {"p50": None, "p95": None, "p99": None, "samples": []},
                "per_step": [],
            }
            gl_probe = None
    elif not out_data:
        summary = {
            "status": "error",
            "hung_gpu_killed": False,
            "elapsed_ms": elapsed_ms,
            "scenes_cycled": cycle_slugs,
            "baseline_vram_bytes": 0,
            "peak_cycle_vram_bytes": 0,
            "post_cycle_vram_bytes": 0,
            "vram_leak_delta_bytes": 0,
            "baseline_js_heap_bytes": 0,
            "peak_cycle_js_heap_bytes": 0,
            "post_cycle_js_heap_bytes": 0,
            "js_heap_delta_bytes": 0,
            "warm_resume_to_frame1_ms": {"p50": None, "p95": None, "p99": None, "samples": []},
            "warm_preload_promote_to_frame1_ms": {"p50": None, "p95": None, "p99": None, "samples": []},
            "per_step": [],
        }
        gl_probe = None
    else:
        summary = out_data["switch_cycle_summary"]
        summary["elapsed_ms"] = elapsed_ms
        gl_probe = out_data.get("gl_probe")

    summary["host_mem_anon_mb"] = mem["anon_mb"]
    summary["host_mem_peak_anon_mb"] = mem["scene_peak_anon_mb"]
    summary["host_mem_current_mb"] = mem["cgroup_cur_mb"]
    summary["host_mem_peak_current_mb"] = mem["scene_peak_cur_mb"]
    summary["host_mem_peak_mb"] = mem["cgroup_peak_mb"]
    summary["shm_used_mb"] = mem["scene_peak_shm_mb"]
    summary["lingering_chrome"] = int(mem["lingering_chrome"])
    log_host_mem("switch_cycle", mem)
    return summary, gl_probe, mem


def build_summary(scenes: list[dict[str, Any]]) -> dict[str, Any]:
    ok_scenes = [s for s in scenes if s.get("status") == "ok"]
    webgl_scenes = [s for s in scenes if (s.get("draw_calls_per_frame") or {}).get("mean") and s["draw_calls_per_frame"]["mean"] > 0]

    def collect(path_fn) -> list[float]:
        out: list[float] = []
        for s in webgl_scenes:
            v = path_fn(s)
            if v is not None:
                out.append(float(v))
        return out

    return {
        "total_scenes": len(scenes),
        "ok_count": len(ok_scenes),
        "timeout_count": sum(1 for s in scenes if s.get("status") == "timeout"),
        "error_count": sum(1 for s in scenes if s.get("status") == "error"),
        "webgl_scene_count": len(webgl_scenes),
        "median_nav_to_first_frame_ready_ms": percentile(
            [float(s["nav_to_first_frame_ready_ms"]) for s in scenes if s.get("nav_to_first_frame_ready_ms") is not None],
            50,
        ),
        "p95_nav_to_first_frame_ready_ms": percentile(
            [float(s["nav_to_first_frame_ready_ms"]) for s in scenes if s.get("nav_to_first_frame_ready_ms") is not None],
            95,
        ),
        "webgl_median_frame_ms_p50": percentile(collect(lambda s: (s.get("frame_ms") or {}).get("p50")), 50),
        "webgl_median_frame_ms_p95": percentile(collect(lambda s: (s.get("frame_ms") or {}).get("p95")), 50),
        "webgl_median_fps_p50": percentile(collect(lambda s: (s.get("fps") or {}).get("p50")), 50),
        "webgl_median_draw_calls": percentile(collect(lambda s: (s.get("draw_calls_per_frame") or {}).get("mean")), 50),
        "webgl_median_triangles": percentile(collect(lambda s: (s.get("triangles_per_frame") or {}).get("mean")), 50),
        "webgl_median_shaded_mpix": percentile(
            [v / 1e6 for v in collect(lambda s: (s.get("shaded_pixels_per_frame") or {}).get("mean"))],
            50,
        ),
        "webgl_total_sync_gpu_stalls": sum(int(s.get("sync_gpu_stalls", 0)) for s in scenes),
        "webgl_total_canvas_resize_reallocations": sum(int(s.get("canvas_resize_reallocations", 0)) for s in scenes),
        "total_post_ready_longtasks": sum(int(s.get("longtask_count", 0)) for s in scenes),
        "total_paused_raf_callbacks": sum(int(s.get("paused_raf_callbacks", 0)) for s in scenes),
        "total_paused_gl_draws": sum(int(s.get("paused_gl_draws", 0)) for s in scenes),
        "median_warm_resume_p95_ms": percentile(
            [float(s["warm_resume_to_frame1_ms"]["p95"]) for s in scenes if (s.get("warm_resume_to_frame1_ms") or {}).get("p95") is not None],
            50,
        ),
    }


def build_comparison(baseline: dict[str, Any], current: dict[str, Any]) -> dict[str, Any]:
    b_map = {s["slug"]: s for s in baseline.get("scenes", [])}
    rows: list[dict[str, Any]] = []
    for cur in current.get("scenes", []):
        slug = cur["slug"]
        base = b_map.get(slug)
        if not base:
            continue

        def ratio(b_val, c_val):
            if b_val is None or c_val is None or c_val == 0:
                return None
            return round(float(b_val) / float(c_val), 2)

        def pct_delta(b_val, c_val):
            if b_val is None or c_val is None or b_val == 0:
                return None
            return round(((float(c_val) - float(b_val)) / float(b_val)) * 100.0, 1)

        b_f50 = (base.get("frame_ms") or {}).get("p50")
        c_f50 = (cur.get("frame_ms") or {}).get("p50")
        b_dc = (base.get("draw_calls_per_frame") or {}).get("mean")
        c_dc = (cur.get("draw_calls_per_frame") or {}).get("mean")
        b_px = (base.get("shaded_pixels_per_frame") or {}).get("mean")
        c_px = (cur.get("shaded_pixels_per_frame") or {}).get("mean")
        b_ready = base.get("nav_to_first_frame_ready_ms")
        c_ready = cur.get("nav_to_first_frame_ready_ms")
        rows.append(
            {
                "slug": slug,
                "aot_score_before": base.get("aot_gpu_load_score"),
                "aot_score_after": cur.get("aot_gpu_load_score"),
                "frame_ms_p50_before": b_f50,
                "frame_ms_p50_after": c_f50,
                "frame_speedup_x": ratio(b_f50, c_f50),
                "draw_calls_before": b_dc,
                "draw_calls_after": c_dc,
                "draw_calls_delta_pct": pct_delta(b_dc, c_dc),
                "shaded_mpix_before": round(b_px / 1e6, 2) if b_px is not None else None,
                "shaded_mpix_after": round(c_px / 1e6, 2) if c_px is not None else None,
                "shaded_mpix_delta_pct": pct_delta(b_px, c_px),
                "ready_ms_before": b_ready,
                "ready_ms_after": c_ready,
                "ready_ms_delta_pct": pct_delta(b_ready, c_ready),
                "vram_mb_before": round(base.get("estimated_vram_bytes", 0) / (1024 * 1024), 2),
                "vram_mb_after": round(cur.get("estimated_vram_bytes", 0) / (1024 * 1024), 2),
            }
        )
    return {
        "baseline_version": baseline.get("version"),
        "baseline_git_head": baseline.get("git_head"),
        "current_version": current.get("version"),
        "current_git_head": current.get("git_head"),
        "per_scene": rows,
    }


def print_comparison_table(comp: dict[str, Any]) -> None:
    print(
        f"\n=== BEFORE ({comp.get('baseline_version')} @ {str(comp.get('baseline_git_head'))[:8]}) "
        f"vs AFTER ({comp.get('current_version')} @ {str(comp.get('current_git_head'))[:8]}) ===",
        file=sys.stderr,
    )
    header = (
        f"{'slug':34s} | {'AOT':7s} | {'frame_p50(ms)':17s} | {'speed':6s} | "
        f"{'draws':13s} | {'Mpix':13s} | {'ready(ms)':15s} | {'VRAM(MB)':13s}"
    )
    print(header, file=sys.stderr)
    print("-" * len(header), file=sys.stderr)
    for r in comp.get("per_scene", []):
        aot = f"{r['aot_score_before']}->{r['aot_score_after']}"
        f50 = f"{r['frame_ms_p50_before']}->{r['frame_ms_p50_after']}"
        sp = f"{r['frame_speedup_x']}x" if r["frame_speedup_x"] is not None else "-"
        dc = f"{r['draw_calls_before']}->{r['draw_calls_after']}"
        mp = f"{r['shaded_mpix_before']}->{r['shaded_mpix_after']}"
        rd = f"{r['ready_ms_before']}->{r['ready_ms_after']}"
        vr = f"{r['vram_mb_before']}->{r['vram_mb_after']}"
        print(
            f"{r['slug']:34s} | {aot:7s} | {f50:17s} | {sp:6s} | "
            f"{dc:13s} | {mp:13s} | {rd:15s} | {vr:13s}",
            file=sys.stderr,
        )


def _load_matching_scene_checkpoint(
    ckpt_path: Path,
    *,
    slug: str,
    git_head: str,
    mode: str,
    dpr: float,
    sample_ms: int,
) -> dict[str, Any] | None:
    if not ckpt_path.is_file():
        return None
    try:
        data = json.loads(ckpt_path.read_text(encoding="utf-8"))
        if data.get("checkpoint_schema") != "fabushi.swipe_perf_scene_ckpt/v1":
            return None
        if data.get("git_head") != git_head:
            return None
        if data.get("mode") != mode:
            return None
        raw_dpr = data.get("device_scale_factor", -1.0)
        if isinstance(raw_dpr, bool) or not isinstance(raw_dpr, (int, float)) or not math.isfinite(float(raw_dpr)) or abs(float(raw_dpr) - dpr) > 1e-6:
            return None
        if int(data.get("sample_ms", -1)) != sample_ms:
            return None
        scene = data.get("scene")
        if not isinstance(scene, dict) or scene.get("slug") != slug:
            return None
        return data
    except Exception:
        return None


def _load_matching_switch_checkpoint(
    ckpt_path: Path,
    *,
    expected_cycle_slugs: list[str],
    git_head: str,
    mode: str,
    dpr: float,
) -> dict[str, Any] | None:
    if not ckpt_path.is_file():
        return None
    try:
        data = json.loads(ckpt_path.read_text(encoding="utf-8"))
        if data.get("checkpoint_schema") != "fabushi.swipe_perf_switch_ckpt/v1":
            return None
        if data.get("git_head") != git_head:
            return None
        if data.get("mode") != mode:
            return None
        raw_dpr = data.get("device_scale_factor", -1.0)
        if isinstance(raw_dpr, bool) or not isinstance(raw_dpr, (int, float)) or not math.isfinite(float(raw_dpr)) or abs(float(raw_dpr) - dpr) > 1e-6:
            return None
        if data.get("scenes_cycled") != expected_cycle_slugs:
            return None
        summary = data.get("switch_cycle_summary")
        if not isinstance(summary, dict):
            return None
        return data
    except Exception:
        return None


def _print_scene_summary_line(res: dict[str, Any]) -> None:
    f50 = (res.get("frame_ms") or {}).get("p50")
    fps50 = (res.get("fps") or {}).get("p50")
    dc = (res.get("draw_calls_per_frame") or {}).get("mean")
    mpix = (res.get("shaded_pixels_per_frame") or {}).get("mean")
    mpix_s = f"{mpix / 1e6:.2f}M" if mpix is not None else "-"
    killed_s = " HUNG_GPU_KILLED" if res.get("hung_gpu_killed") else ""
    print(
        f"        status={res['status']}{killed_s} aot={res.get('aot_gpu_load_score')} "
        f"ready={res.get('nav_to_first_frame_ready_ms')}ms "
        f"frame_p50={f50}ms fps={fps50} draws={dc} pix={mpix_s} "
        f"canvas={res.get('canvas_backing_width')}x{res.get('canvas_backing_height')} "
        f"dpr={res.get('reported_dpr')} vram={res.get('estimated_vram_bytes', 0) / (1024 * 1024):.1f}MB "
        f"frames={res.get('frames_sampled')} elapsed={res.get('elapsed_ms', 0)}ms",
        file=sys.stderr,
        flush=True,
    )


def main() -> int:
    parser = argparse.ArgumentParser(description="Fabushi 刷一刷 Chrome WebGL2 E2E Performance Benchmark")
    parser.add_argument(
        "--scenes",
        type=str,
        default=",".join(DEFAULT_20_SCENES),
        help="Comma-separated list of scene slugs to benchmark",
    )
    parser.add_argument(
        "--mode",
        type=str,
        default="auto",
        choices=["auto", "turbo", "extreme", "crisp"],
        help="Scene DPR/governor mode (default: auto)",
    )
    parser.add_argument(
        "--dpr",
        type=float,
        default=2.0,
        help="Browser deviceScaleFactor (default: 2.0 for Retina parity)",
    )
    parser.add_argument("--output", type=str, default=None, help="Output JSON file path")
    parser.add_argument(
        "--copy-to",
        type=str,
        default=None,
        help="Optional second path to write a byte-identical copy of the JSON report",
    )
    parser.add_argument("--sample-ms", type=int, default=2500, help="Steady-state sample window in ms (default: 2500)")
    parser.add_argument(
        "--nav-timeout-ms",
        type=int,
        default=20000,
        help="Navigation + first-frame-ready timeout in ms (default: 20000)",
    )
    parser.add_argument(
        "--scene-timeout-sec",
        type=int,
        default=110,
        help="Hard per-scene wall-clock watchdog timeout in seconds (default: 110)",
    )
    parser.add_argument(
        "--checkpoint-dir",
        type=str,
        default=None,
        help="Directory for atomic per-scene checkpoints (default: tests/e2e_swipe_perf/.checkpoints/<mode>_<git_short>_dpr<dpr>)",
    )
    parser.add_argument(
        "--resume",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Resume from matching per-scene checkpoints (default: True; pass --no-resume to re-run)",
    )
    parser.add_argument(
        "--fresh",
        action="store_true",
        help="Clear existing checkpoints in --checkpoint-dir and re-run from scratch",
    )
    parser.add_argument(
        "--rebuild-harness",
        action="store_true",
        help="Force `cargo build -p fabushi_harness --lib` before compiling scene_bench_server",
    )
    parser.add_argument(
        "--compare",
        type=str,
        default=None,
        help="Path to a baseline JSON report for Before-vs-After comparison",
    )
    parser.add_argument(
        "--skip-switch-cycle",
        action="store_true",
        help="Skip the 6-scene switch-cycle leak & warm-switch probe",
    )
    # Hidden internal isolated worker flags (invoked only by parent subprocess spawning).
    parser.add_argument("--_worker-scene-json", type=str, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--_worker-switch-json", type=str, default=None, help=argparse.SUPPRESS)
    parser.add_argument("--_worker-out", type=str, default=None, help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args._worker_scene_json:
        assert args._worker_out, "--_worker-out is required with --_worker-scene-json"
        return _run_worker_scene(Path(args._worker_scene_json), Path(args._worker_out))
    if args._worker_switch_json:
        assert args._worker_out, "--_worker-out is required with --_worker-switch-json"
        return _run_worker_switch(Path(args._worker_switch_json), Path(args._worker_out))

    slugs = [s.strip() for s in args.scenes.split(",") if s.strip()]
    if not slugs:
        print("Error: no scenes specified", file=sys.stderr)
        return 2

    if isinstance(args.dpr, bool) or not math.isfinite(float(args.dpr)) or float(args.dpr) <= 0.0:
        print("Error: --dpr must be a positive finite number", file=sys.stderr)
        return 2
    dpr = round(float(args.dpr), 3)

    git_head, git_short = read_git_head()
    ws_version = read_workspace_version()

    ckpt_dir = (
        Path(args.checkpoint_dir)
        if args.checkpoint_dir
        else REPO_ROOT / "tests" / "e2e_swipe_perf" / ".checkpoints" / f"{args.mode}_{git_short}_dpr{dpr}"
    )
    ckpt_dir.mkdir(parents=True, exist_ok=True)
    meta_ckpt_path = ckpt_dir / "_meta.json"
    switch_ckpt_path = ckpt_dir / "_switch_cycle.json"

    use_resume = bool(args.resume) and not bool(args.fresh)
    if args.fresh:
        for f in ckpt_dir.iterdir():
            if f.is_file() and (f.suffix == ".json" or ".tmp." in f.name):
                try:
                    f.unlink()
                except OSError:
                    pass

    # Pre-check existing matching checkpoints BEFORE launching Cargo, scene_bench_server, or Chrome!
    resumed_scenes: dict[str, dict[str, Any]] = {}
    cached_meta: dict[str, Any] = {}
    if use_resume and meta_ckpt_path.is_file():
        try:
            m = json.loads(meta_ckpt_path.read_text(encoding="utf-8"))
            if (
                m.get("git_head") == git_head
                and m.get("mode") == args.mode
                and abs(float(m.get("device_scale_factor", -1.0)) - dpr) <= 1e-6
            ):
                cached_meta = m
        except Exception:
            cached_meta = {}

    gl_probe: dict[str, Any] = dict(cached_meta.get("webgl_probe") or {})
    governor_cache_epoch: Any = cached_meta.get("governor_cache_epoch")
    chrome_cli_ver: str = str(cached_meta.get("chrome_version") or "")

    if use_resume:
        for slug in slugs:
            ckpt = _load_matching_scene_checkpoint(
                ckpt_dir / f"{slug}.json",
                slug=slug,
                git_head=git_head,
                mode=args.mode,
                dpr=dpr,
                sample_ms=args.sample_ms,
            )
            if ckpt is not None:
                resumed_scenes[slug] = ckpt["scene"]
                if not gl_probe and isinstance(ckpt.get("webgl_probe"), dict):
                    gl_probe = ckpt["webgl_probe"]
                if governor_cache_epoch is None and ckpt.get("governor_cache_epoch") is not None:
                    governor_cache_epoch = ckpt["governor_cache_epoch"]
                if not chrome_cli_ver and ckpt.get("chrome_version"):
                    chrome_cli_ver = str(ckpt["chrome_version"])

    slug_set = set(slugs)
    expected_cycle_slugs = [s for s in SWITCH_CYCLE_PREFERRED if s in slug_set]
    if len(expected_cycle_slugs) < 6:
        for s in slugs:
            if s not in expected_cycle_slugs:
                expected_cycle_slugs.append(s)
            if len(expected_cycle_slugs) >= 6:
                break

    switch_cycle_summary: dict[str, Any] | None = None
    need_switch_cycle = not args.skip_switch_cycle
    if need_switch_cycle and use_resume:
        sw_ckpt = _load_matching_switch_checkpoint(
            switch_ckpt_path,
            expected_cycle_slugs=expected_cycle_slugs,
            git_head=git_head,
            mode=args.mode,
            dpr=dpr,
        )
        if sw_ckpt is not None:
            switch_cycle_summary = sw_ckpt["switch_cycle_summary"]
            need_switch_cycle = False
            if not gl_probe and isinstance(sw_ckpt.get("webgl_probe"), dict):
                gl_probe = sw_ckpt["webgl_probe"]

    missing_slugs = [s for s in slugs if s not in resumed_scenes]
    need_live_run = bool(missing_slugs) or need_switch_cycle

    scene_results: list[dict[str, Any]] = []
    if not need_live_run:
        # Instant <1s resume path: zero Cargo/rustc, zero server, zero Chrome launches!
        for idx, slug in enumerate(slugs, 1):
            print(f"[bench] ({idx:2d}/{len(slugs)}) {slug} [RESUMED from checkpoint]", file=sys.stderr, flush=True)
            res = resumed_scenes[slug]
            scene_results.append(res)
            _print_scene_summary_line(res)
        if switch_cycle_summary is not None:
            print("[bench] 6-scene switch-cycle [RESUMED from checkpoint]", file=sys.stderr, flush=True)
        if not chrome_cli_ver:
            chrome_cli_ver = get_chrome_cli_version(find_chrome_executable())
    else:
        chrome_path = find_chrome_executable()
        chrome_cli_ver = get_chrome_cli_version(chrome_path)

        bin_cache_dir = REPO_ROOT / "tests" / "e2e_swipe_perf" / ".checkpoints" / "_bin_cache"
        server_bin = ensure_cached_scene_bench_server(bin_cache_dir, args.rebuild_harness)

        scratch_root = Path(tempfile.mkdtemp(prefix="fb_"))
        atexit.register(shutil.rmtree, str(scratch_root), True)
        server_stderr_log = scratch_root / "server.stderr.log"

        server_slugs = sorted(set(missing_slugs) | (set(expected_cycle_slugs) if need_switch_cycle else set()))
        # Preserve original slug ordering for deterministic feed sequence.
        ordered_server_slugs = [s for s in slugs if s in server_slugs]

        server_cmd = [
            str(server_bin),
            "--catalog",
            str(DEFAULT_CATALOG),
            "--plugins-dir",
            str(DEFAULT_PLUGINS_DIR),
            "--mode",
            args.mode,
            "--slugs",
            ",".join(ordered_server_slugs),
        ]
        server_stderr_fh = open(server_stderr_log, "w", encoding="utf-8")
        server_proc = subprocess.Popen(
            server_cmd,
            cwd=str(REPO_ROOT),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=server_stderr_fh,
            text=True,
        )
        try:
            assert server_proc.stdout is not None
            manifest_line = server_proc.stdout.readline()
            if not manifest_line:
                server_stderr_fh.flush()
                stderr_out = server_stderr_log.read_text(encoding="utf-8", errors="replace") if server_stderr_log.is_file() else ""
                raise RuntimeError(f"scene_bench_server exited before emitting manifest:\n{stderr_out}")
            manifest = json.loads(manifest_line)
            scenes_manifest = manifest["scenes"]
            governor_cache_epoch = manifest.get("governor_cache_epoch")
            print(
                f"[bench] LocalSceneRuntimeServer live @ {manifest['base_url']} "
                f"(epoch={governor_cache_epoch}, mode={args.mode}, dpr={dpr}, mounted={len(scenes_manifest)}, "
                f"resumed={len(resumed_scenes)}/{len(slugs)})",
                file=sys.stderr,
                flush=True,
            )

            def save_meta() -> None:
                atomic_write_json(
                    meta_ckpt_path,
                    {
                        "git_head": git_head,
                        "git_short": git_short,
                        "version": ws_version,
                        "mode": args.mode,
                        "device_scale_factor": dpr,
                        "sample_ms": args.sample_ms,
                        "nav_timeout_ms": args.nav_timeout_ms,
                        "governor_cache_epoch": governor_cache_epoch,
                        "chrome_version": chrome_cli_ver,
                        "webgl_probe": gl_probe,
                    },
                )

            gl_logged = False
            for idx, slug in enumerate(slugs, 1):
                if slug in resumed_scenes:
                    print(f"[bench] ({idx:2d}/{len(slugs)}) {slug} [RESUMED from checkpoint]", file=sys.stderr, flush=True)
                    res = resumed_scenes[slug]
                    scene_results.append(res)
                    _print_scene_summary_line(res)
                    continue

                meta = scenes_manifest[slug]
                print(f"[bench] ({idx:2d}/{len(slugs)}) {slug} (isolated Chrome @ dpr={dpr}) ...", file=sys.stderr, flush=True)
                res, worker_gl, _mem = run_isolated_scene_subprocess(
                    scene_meta=meta,
                    chrome_path=chrome_path,
                    sample_ms=args.sample_ms,
                    nav_timeout_ms=args.nav_timeout_ms,
                    dpr=dpr,
                    scene_timeout_sec=args.scene_timeout_sec,
                    scratch_root=scratch_root,
                )
                if worker_gl and not gl_probe:
                    gl_probe = worker_gl
                if gl_probe and not gl_logged:
                    gl_logged = True
                    print(
                        f"[bench] Chrome={chrome_cli_ver} | WebGL={gl_probe.get('version')} | Renderer={gl_probe.get('renderer')}",
                        file=sys.stderr,
                        flush=True,
                    )

                atomic_write_json(
                    ckpt_dir / f"{slug}.json",
                    {
                        "checkpoint_schema": "fabushi.swipe_perf_scene_ckpt/v1",
                        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                        "git_head": git_head,
                        "git_short": git_short,
                        "version": ws_version,
                        "mode": args.mode,
                        "device_scale_factor": dpr,
                        "sample_ms": args.sample_ms,
                        "nav_timeout_ms": args.nav_timeout_ms,
                        "governor_cache_epoch": governor_cache_epoch,
                        "chrome_version": chrome_cli_ver,
                        "webgl_probe": gl_probe,
                        "scene": res,
                    },
                )
                save_meta()
                scene_results.append(res)
                _print_scene_summary_line(res)

            if need_switch_cycle:
                print(
                    f"[bench] running isolated 6-scene switch-cycle leak & warm-switch probe "
                    f"(dpr={dpr}, timeout=240s)...",
                    file=sys.stderr,
                    flush=True,
                )
                switch_cycle_summary, sw_gl, _sw_mem = run_isolated_switch_cycle_subprocess(
                    scenes_manifest=scenes_manifest,
                    ordered_slugs=ordered_server_slugs,
                    chrome_path=chrome_path,
                    nav_timeout_ms=args.nav_timeout_ms,
                    dpr=dpr,
                    scratch_root=scratch_root,
                    timeout_sec=240,
                )
                if sw_gl and not gl_probe:
                    gl_probe = sw_gl
                atomic_write_json(
                    switch_ckpt_path,
                    {
                        "checkpoint_schema": "fabushi.swipe_perf_switch_ckpt/v1",
                        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                        "git_head": git_head,
                        "mode": args.mode,
                        "device_scale_factor": dpr,
                        "scenes_cycled": expected_cycle_slugs,
                        "webgl_probe": gl_probe,
                        "switch_cycle_summary": switch_cycle_summary,
                    },
                )
                save_meta()
            elif switch_cycle_summary is not None:
                print("[bench] 6-scene switch-cycle [RESUMED from checkpoint]", file=sys.stderr, flush=True)

        except MemoryGuardAbort as abort_exc:
            print(f"[bench] ABORTED by OOM pre-flight guard: {abort_exc}", file=sys.stderr, flush=True)
            return 3
        finally:
            try:
                if server_proc.stdin:
                    server_proc.stdin.close()
            except Exception:
                pass
            try:
                server_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server_proc.terminate()
                try:
                    server_proc.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    server_proc.kill()
                    server_proc.wait(timeout=3)
            try:
                server_stderr_fh.close()
            except Exception:
                pass
            shutil.rmtree(scratch_root, ignore_errors=True)

    final_mem = read_host_memory_telemetry()
    lingering_samples = [int(final_mem["lingering_chrome"])]
    for sc in scene_results:
        if isinstance(sc.get("lingering_chrome"), int) and not isinstance(sc.get("lingering_chrome"), bool):
            lingering_samples.append(int(sc["lingering_chrome"]))
    if (
        isinstance(switch_cycle_summary, dict)
        and isinstance(switch_cycle_summary.get("lingering_chrome"), int)
        and not isinstance(switch_cycle_summary.get("lingering_chrome"), bool)
    ):
        lingering_samples.append(int(switch_cycle_summary["lingering_chrome"]))
    report_lingering_chrome = max(lingering_samples)

    report: dict[str, Any] = {
        "schema": "fabushi.swipe_perf_e2e_baseline/v1",
        "timestamp_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git_head": git_head,
        "git_short": git_short,
        "version": ws_version,
        "governor_cache_epoch": governor_cache_epoch,
        "mode": args.mode,
        "viewport": {"width": 1280, "height": 720},
        "device_scale_factor": int(dpr) if float(dpr).is_integer() else dpr,
        "chrome_version": chrome_cli_ver,
        "webgl_version": gl_probe.get("version"),
        "webgl_renderer": gl_probe.get("renderer"),
        "webgl_max_texture_size": gl_probe.get("maxTextureSize"),
        "sample_ms": args.sample_ms,
        "nav_timeout_ms": args.nav_timeout_ms,
        "lingering_chrome": report_lingering_chrome,
        "scenes": scene_results,
        "summary": build_summary(scene_results),
        "switch_cycle_summary": switch_cycle_summary,
    }

    if args.compare:
        baseline_data = json.loads(Path(args.compare).read_text(encoding="utf-8"))
        comparison = build_comparison(baseline_data, report)
        report["comparison"] = comparison
        print_comparison_table(comparison)

    payload_bytes = (json.dumps(report, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    if args.output:
        out_path = Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        tmp_out = out_path.parent / f".{out_path.name}.tmp.{os.getpid()}"
        with open(tmp_out, "wb") as fh:
            fh.write(payload_bytes)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_out, out_path)
        print(f"[bench] wrote {out_path} ({len(payload_bytes)} bytes)", file=sys.stderr, flush=True)
    if args.copy_to:
        copy_path = Path(args.copy_to)
        copy_path.parent.mkdir(parents=True, exist_ok=True)
        tmp_copy = copy_path.parent / f".{copy_path.name}.tmp.{os.getpid()}"
        with open(tmp_copy, "wb") as fh:
            fh.write(payload_bytes)
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp_copy, copy_path)
        print(f"[bench] wrote identical copy {copy_path} ({len(payload_bytes)} bytes)", file=sys.stderr, flush=True)
    if not args.output:
        sys.stdout.buffer.write(payload_bytes)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
