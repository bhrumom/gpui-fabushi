#!/usr/bin/env node
/**
 * Standalone Node.js performance regression test & dual-tab virtual-clock benchmark
 * for the flagship "全球法布施 / 禅房" (`com.fabushi.global-dharma`) Mini-App web shell.
 *
 * Executes the REAL extracted `<script>` from `crates/fabushi_miniapp_wasm/host_shell.html`
 * inside two isolated `vm` sandboxes (Tab 1: unfocused visible; Tab 2: hidden background_active)
 * with a deterministic virtual clock, instrumented Canvas2D / DOM / WASM / HostBridge mocks,
 * and asserts hard regressions budgets matching v1.6.6 / v2.61.1 targets.
 */

import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, '..');
const shellPath = path.join(repoRoot, 'crates/fabushi_miniapp_wasm/host_shell.html');
const hostedPath = path.join(repoRoot, 'crates/fabushi_miniapp/assets/hosted_bundle.html');

// ---------------------------------------------------------------------------
// 1. Mirror + Syntax + Static Anti-Regression Checks
// ---------------------------------------------------------------------------
const shellHtml = fs.readFileSync(shellPath, 'utf8');
const hostedHtml = fs.readFileSync(hostedPath, 'utf8');
assert.equal(shellHtml, hostedHtml, 'host_shell.html and hosted_bundle.html MUST be byte-identical');

const scriptMatch = shellHtml.match(/<script>([\s\S]*?)<\/script>/);
assert.ok(scriptMatch, 'host_shell.html must contain an inline <script> block');
const appJs = scriptMatch[1];

const tmpCheckPath = `/tmp/fabushi_miniapp_syntax_${process.pid}.js`;
try {
  fs.writeFileSync(tmpCheckPath, appJs, 'utf8');
  execFileSync(process.execPath, ['--check', tmpCheckPath], { stdio: 'inherit' });
} finally {
  if (fs.existsSync(tmpCheckPath)) fs.unlinkSync(tmpCheckPath);
}

for (const forbidden of [
  'backdrop-filter',
  'ctx.filter',
  'requestAnimationFrame',
  'setInterval',
  "liveEls.xtr.innerHTML = ''",
  'function drawCanvas(',
  'fabushi_wasm_tick_frame(',
]) {
  assert.ok(!shellHtml.includes(forbidden), `Forbidden pattern re-introduced: ${forbidden}`);
}

// ---------------------------------------------------------------------------
// 2. Deterministic Virtual Clock
// ---------------------------------------------------------------------------
class VirtualClock {
  constructor() {
    this.nowMs = 1_796_601_600_000;
    this.perfMs = 1_000;
    this.nextId = 1;
    this.timers = new Map(); // id -> { at, fn }
  }
  setTimeout(fn, delay = 0) {
    const id = this.nextId++;
    const safeDelay = Math.max(0, Number(delay) || 0);
    this.timers.set(id, { at: this.perfMs + safeDelay, fn });
    return id;
  }
  clearTimeout(id) {
    this.timers.delete(id);
  }
  async flushMicrotasks(rounds = 12) {
    for (let i = 0; i < rounds; i++) {
      await Promise.resolve();
    }
  }
  async advance(ms) {
    const target = this.perfMs + ms;
    while (true) {
      await this.flushMicrotasks(8);
      let soonestId = null;
      let soonest = null;
      for (const [id, item] of this.timers.entries()) {
        if (item.at <= target && (!soonest || item.at < soonest.at)) {
          soonest = item;
          soonestId = id;
        }
      }
      if (!soonest) break;
      this.timers.delete(soonestId);
      const delta = Math.max(0, soonest.at - this.perfMs);
      this.perfMs = soonest.at;
      this.nowMs += delta;
      try {
        soonest.fn();
      } catch (err) {
        throw err;
      }
    }
    const rem = Math.max(0, target - this.perfMs);
    this.perfMs = target;
    this.nowMs += rem;
    await this.flushMicrotasks(8);
  }
}

// ---------------------------------------------------------------------------
// 3. Instrumented Mock DOM, Canvas2D, WASM, and HostBridge
// ---------------------------------------------------------------------------
function make249Targets() {
  const out = [];
  for (let i = 0; i < 249; i++) {
    const c1 = String.fromCharCode(65 + Math.floor(i / 26));
    const c2 = String.fromCharCode(65 + (i % 26));
    const code = `${c1}${c2}`;
    const lat = ((i * 37) % 140) - 70;
    const lng = ((i * 53) % 360) - 180;
    out.push({
      code,
      name_zh: `国_${code}`,
      name_en: `Country_${code}`,
      capital: `Cap_${code}`,
      continent: 'Asia',
      lat,
      lng,
      udp_ip: `198.51.${100 + (i % 150)}.${(i % 250) + 1}`,
      udp_port: 9999,
      https_endpoints: [`https://example.invalid/${code}`],
    });
  }
  return out;
}

const TARGETS_249 = make249Targets();

function createMockCanvas2d(counters, isMain) {
  return {
    fillStyle: '#000',
    strokeStyle: '#000',
    lineWidth: 1,
    lineCap: 'butt',
    globalAlpha: 1,
    font: '12px sans-serif',
    textAlign: 'left',
    textBaseline: 'alphabetic',
    setTransform() {},
    save() {},
    restore() {},
    translate() {},
    rotate() {},
    beginPath() {},
    closePath() {},
    moveTo() {},
    lineTo() {},
    quadraticCurveTo() {},
    bezierCurveTo() {},
    arc() {},
    arcTo() {},
    ellipse() {},
    rect() {},
    clip() {},
    fill() {
      if (isMain) counters.mainFillCalls += 1;
    },
    stroke() {
      if (isMain) counters.mainStrokeCalls += 1;
    },
    fillRect() {},
    drawImage() {
      if (isMain) counters.mainDrawImageCalls += 1;
    },
    measureText(text) {
      if (isMain) counters.mainMeasureTextCalls += 1;
      else counters.offscreenMeasureTextCalls += 1;
      return { width: String(text || '').length * 8 };
    },
    fillText() {
      if (isMain) counters.mainFillTextCalls += 1;
      else counters.offscreenFillTextCalls += 1;
    },
    createLinearGradient() {
      return { addColorStop() {} };
    },
    createRadialGradient() {
      return { addColorStop() {} };
    },
    createImageData(w, h) {
      return { width: w, height: h, data: new Uint8ClampedArray(w * h * 4) };
    },
    getImageData(x, y, w, h) {
      counters.getImageDataCalls += 1;
      return { width: w, height: h, data: new Uint8ClampedArray(w * h * 4) };
    },
    putImageData() {
      counters.putImageDataCalls += 1;
    },
  };
}

function createMockElement(tag, counters, id = '') {
  const children = [];
  const attrs = new Map();
  let _id = id;
  let _text = '';
  let _className = '';
  let _innerHTML = '';
  let _canvasCtx = null;
  const styleProxy = new Proxy({}, {
    set(target, prop, value) {
      if (target[prop] !== value) {
        target[prop] = value;
        if (counters.trackDomMutations) counters.domMutationWrites += 1;
      }
      return true;
    },
  });
  const classSet = new Set();
  const el = {
    nodeType: 1,
    tagName: String(tag).toUpperCase(),
    get id() { return _id; },
    set id(v) { _id = String(v); if (_id) counters.byId.set(_id, el); },
    get className() { return _className; },
    set className(v) {
      const s = String(v);
      if (s !== _className) {
        _className = s;
        if (counters.trackDomMutations) counters.domMutationWrites += 1;
      }
    },
    get textContent() { return _text; },
    set textContent(v) {
      const s = String(v);
      if (s !== _text) {
        _text = s;
        if (counters.trackDomMutations) counters.domMutationWrites += 1;
      }
    },
    get innerHTML() { return _innerHTML; },
    set innerHTML(v) {
      _innerHTML = String(v);
      if (_innerHTML === '') children.length = 0;
      if (counters.trackDomMutations) counters.domMutationWrites += 1;
    },
    style: styleProxy,
    children,
    value: '',
    disabled: false,
    checked: false,
    clientWidth: 420,
    clientHeight: 780,
    width: 420,
    height: 780,
    classList: {
      toggle(cls, force) {
        const next = force !== undefined ? !!force : !classSet.has(cls);
        if (next) classSet.add(cls); else classSet.delete(cls);
        return next;
      },
      contains(cls) { return classSet.has(cls); },
      add(cls) { classSet.add(cls); },
      remove(cls) { classSet.delete(cls); },
    },
    setAttribute(k, v) {
      if (k === 'id') { el.id = v; return; }
      if (k === 'style') { return; }
      attrs.set(k, String(v));
    },
    getAttribute(k) { return attrs.get(k) || null; },
    _listeners: new Map(),
    addEventListener(type, fn) {
      if (!el._listeners.has(type)) el._listeners.set(type, []);
      el._listeners.get(type).push(fn);
    },
    removeEventListener(type, fn) {
      const arr = el._listeners.get(type);
      if (!arr) return;
      const idx = arr.indexOf(fn);
      if (idx >= 0) arr.splice(idx, 1);
    },
    trigger(type, ev = {}) {
      const arr = el._listeners.get(type) || [];
      for (const fn of arr) fn(Object.assign({ target: el, preventDefault() {}, stopPropagation() {} }, ev));
    },
    querySelectorAll() { return []; },
    append(...nodes) {
      for (const n of nodes) {
        if (n && typeof n === 'object') {
          children.push(n);
          if (n.id) counters.byId.set(n.id, n);
        }
      }
    },
    focus() {},
    blur() {},
    getContext(kind) {
      if (kind !== '2d') return null;
      if (!_canvasCtx) _canvasCtx = createMockCanvas2d(counters, _id === 'scene');
      return _canvasCtx;
    },
  };
  if (_id) counters.byId.set(_id, el);
  return el;
}

function createMockWasm(wasmStats) {
  const mem = new Uint8Array(4 * 1024 * 1024);
  let bump = 65536;
  let lastLen = 0;
  let uiRev = 1;
  let rotLon = 108.0;
  const enc = new TextEncoder();
  const dec = new TextDecoder();

  const vmState = {
    active_tab: 'home',
    locale: 'zh-CN',
    strings: {
      nav_home: '法布施', nav_zen: '禅室', nav_profile: '我的',
      tab_home: '法布施', tab_zen: '禅室', tab_profile: '我的',
      membership_title: '护持', edit_profile: '资料',
      send_placeholder: '输入经文...',
    },
    authenticated: false,
    home_render_mode: 'two_d',
    zen_render_mode: 'two_d',
    can_use_3d: true,
    online_global_sending_count: 1,
    online_zen_room_count: 0,
    is_dharma_composer_mode: true,
    is_plus_menu_open: false,
    composer_text: '',
    is_ai_generating: false,
    ai_messages: [],
    region_summary: '全球',
    country_list: ['ALL'],
    is_global_send_enabled: true,
    is_looping: true,
    is_field_energy_mode: false,
    is_local_loopback_enabled: true,
    selected_content: null,
    is_preparing_send: false,
    is_transferring: false,
    current_sending_scripture: '',
    current_sending_country: '',
    current_country_progress: 0,
    is_current_material_completed: false,
    global_sent_count: 0,
    global_data_sent_formatted: '0 B',
    verified_bytes_sent: 0,
    total_bytes_to_send: 0,
    transfer_throughput_bps: 0,
    transfer_chunks_acked: 0,
    transfer_total_chunks: 0,
    last_verified_sha256: null,
    loop_count: 0,
    loopback_count: 0,
    field_broadcast_count: 0,
    is_region_selector_open: false,
    region_search_query: '',
    region_countries: [],
    is_leaderboard_open: false,
    leaderboard: [],
    is_practice_leaderboard_open: false,
    practice_leaderboard: [],
    locked_practice: null,
    is_practice_selector_open: false,
    is_sutra_reader_open: false,
    is_in_session: false,
    is_paused: false,
    session_elapsed_secs: 0,
    session_duration_formatted: '00:00',
    chant_count: 0,
    can_undo_chant: false,
    is_circumambulating: false,
    incense_progress: 0,
    is_reflection_open: false,
    recent_unlocked_achievement: null,
    achievements: [],
    profile: { authenticated: false, total_transfer_bytes: 0, total_transfer_count: 0, display_name: '', bio: '' },
    is_practice_records_open: false,
    practice_records: [],
    practice_stats: { today_count: 0, consecutive_days: 0 },
    is_membership_open: false,
    membership_plans: [],
    is_edit_profile_open: false,
    toast_message: null,
    sutras: [{ id: 'heart_sutra', title: '心经', category: '般若部', content: '观自在菩萨' }],
    dharma_packages: [],
    globe_rot_lon_deg: 108.0,
  };

  function writeJson(obj) {
    const bytes = enc.encode(JSON.stringify(obj));
    if (bump + bytes.length + 64 >= mem.length) bump = 65536;
    const ptr = bump;
    mem.set(bytes, ptr);
    bump += bytes.length + 16;
    lastLen = bytes.length;
    return ptr;
  }
  function readStr(ptr, len) {
    return dec.decode(mem.subarray(ptr, ptr + len));
  }
  function makeHomeFrame(w, h) {
    rotLon = ((rotLon + 1.35 + 180) % 360) - 180;
    return {
      w, h, cx: w * 0.5, cy: h * 0.44, radius: Math.min(w, h) * 0.34,
      rot_lon_deg: rotLon, tilt_lat_deg: 0, is_3d: vmState.home_render_mode === 'three_d',
      time_s: (wasmStats.tickSeq++) * 0.05,
      lotus_nodes: [],
      beams: [{ sx: 210, sy: 340, cx: 220, cy: 260, ex: 260, ey: 310, tx: 220, ty: 290, hx: 255, hy: 308 }],
    };
  }
  function makeLive() {
    return {
      active_tab: vmState.active_tab,
      home_render_mode: vmState.home_render_mode,
      zen_render_mode: vmState.zen_render_mode,
      can_use_3d: vmState.can_use_3d,
      online_global_sending_count: 1,
      online_zen_room_count: 0,
      is_transferring: vmState.is_transferring,
      is_looping: vmState.is_looping,
      is_field_energy_mode: vmState.is_field_energy_mode,
      field_broadcast_count: vmState.field_broadcast_count,
      is_local_loopback_enabled: vmState.is_local_loopback_enabled,
      loopback_count: vmState.loopback_count,
      current_sending_scripture: vmState.current_sending_scripture,
      current_sending_country: vmState.current_sending_country,
      current_country_progress: vmState.current_country_progress,
      is_current_material_completed: false,
      global_sent_count: vmState.global_sent_count,
      global_data_sent_formatted: '0 B',
      loop_count: vmState.loop_count,
      is_in_session: false,
      is_paused: false,
      session_elapsed_secs: 0,
      session_duration_formatted: '00:00',
      chant_count: 0,
      is_circumambulating: false,
      incense_progress: 0,
      globe_rot_lon_deg: rotLon,
      verified_bytes_sent: vmState.verified_bytes_sent,
      total_bytes_to_send: vmState.total_bytes_to_send,
      transfer_throughput_bps: vmState.transfer_throughput_bps,
      transfer_chunks_acked: vmState.transfer_chunks_acked,
      transfer_total_chunks: vmState.transfer_total_chunks,
      total_transfer_bytes: vmState.profile.total_transfer_bytes,
      total_transfer_count: vmState.profile.total_transfer_count,
    };
  }

  return {
    memory: { buffer: mem.buffer },
    wasm_alloc(n) {
      if (bump + n + 64 >= mem.length) bump = 65536;
      const p = bump;
      bump += n + 16;
      return p;
    },
    wasm_dealloc() {},
    fabushi_wasm_result_len() { return lastLen; },
    fabushi_wasm_init(_now, _tz, w, h) {
      return writeJson({ ui_revision: ++uiRev, snapshot: structuredClone(vmState), live_metrics: makeLive(), home_frame: makeHomeFrame(w, h), effects: [] });
    },
    fabushi_wasm_global_targets() {
      return writeJson(TARGETS_249);
    },
    fabushi_wasm_set_composer_text() { return 1; },
    fabushi_wasm_tick_lite(_dt, _now, w, h, flags) {
      const wantScene = (flags & 1) !== 0;
      wasmStats.tickLiteCalls += 1;
      if (wantScene) wasmStats.tickLiteWithScene += 1;
      return writeJson(Object.assign(
        { ui_revision: uiRev, live_metrics: makeLive(), effects: [] },
        wantScene ? { home_frame: makeHomeFrame(w, h) } : {},
      ));
    },
    fabushi_wasm_dispatch(ptr, len) {
      wasmStats.fullDispatchCalls += 1;
      const cmd = JSON.parse(readStr(ptr, len));
      if (cmd.type === 'transfer_session_started') {
        vmState.is_transferring = true;
        vmState.current_sending_scripture = cmd.content_title || '';
        vmState.total_bytes_to_send = cmd.total_bytes || 0;
        vmState.transfer_total_chunks = cmd.total_chunks || 0;
        uiRev += 1;
      } else if (cmd.type === 'transfer_completed' || cmd.type === 'transfer_failed') {
        vmState.is_transferring = false;
        uiRev += 1;
      } else if (cmd.type === 'apply_region_selection') {
        vmState.country_list = cmd.country_codes || ['ALL'];
        vmState.is_global_send_enabled = vmState.country_list.length > 0;
        vmState.is_field_energy_mode = !!cmd.field_energy;
        vmState.is_local_loopback_enabled = !!cmd.local_loopback;
        uiRev += 1;
      }
      return writeJson({ ui_revision: uiRev, snapshot: structuredClone(vmState), live_metrics: makeLive(), home_frame: makeHomeFrame(420, 780), effects: [] });
    },
    fabushi_wasm_dispatch_lite(ptr, len) {
      const cmd = JSON.parse(readStr(ptr, len));
      wasmStats.dispatchLiteCalls += 1;
      const wantScene = cmd.want_scene !== false;
      if (wantScene) wasmStats.dispatchLiteWithScene += 1;
      else wasmStats.dispatchLiteWithoutScene += 1;
      if (cmd.type === 'transfer_chunk_acked') {
        vmState.verified_bytes_sent = cmd.received_bytes || vmState.verified_bytes_sent;
        vmState.transfer_chunks_acked += 1;
        vmState.global_sent_count += 1;
      } else if (cmd.type === 'transfer_local_progress') {
        vmState.loopback_count += Number(cmd.loopback_rounds) || 0;
        vmState.field_broadcast_count += Number(cmd.field_pulses) || 0;
        vmState.verified_bytes_sent += Number(cmd.bytes_delta) || 0;
      } else if (cmd.type === 'clear_toast') {
        vmState.toast_message = null;
      }
      return writeJson(Object.assign(
        { ui_revision: uiRev, live_metrics: makeLive(), effects: [] },
        wantScene ? { home_frame: makeHomeFrame(420, 780) } : {},
      ));
    },
    fabushi_wasm_hydrate_storage_state() {
      return writeJson({ ui_revision: ++uiRev, snapshot: structuredClone(vmState), live_metrics: makeLive(), home_frame: makeHomeFrame(420, 780), effects: [] });
    },
    fabushi_wasm_apply_http() {
      return writeJson({ ui_revision: uiRev, snapshot: structuredClone(vmState), live_metrics: makeLive(), home_frame: makeHomeFrame(420, 780), effects: [] });
    },
  };
}

function createHostBridgeSimulator(opts = {}) {
  const staged = new Map(); // ref -> Buffer
  const uploads = new Map(); // uploadId -> { chunks: Buffer[], receivedBytes: number, totalBytes: number|null, expectedSha: string|null }
  let stageSeq = 0;
  let uploadSeq = 0;
  const stats = {
    callsByMethod: new Map(),
    totalCalls: 0,
    totalWireBytes: 0,
    steadyCalls: 0,
    steadyWireBytes: 0,
    steadyActive: false,
    evictNextSendOnce: !!opts.evictNextSendOnce,
    unsupportedStage: !!opts.unsupportedStage,
    unsupportedChunkedStage: !!opts.unsupportedChunkedStage,
    failCountrySlice: opts.failCountrySlice || null, // { countryCode, minOffset }
    countryReceivedBuffers: new Map(), // countryCode -> Buffer[]
    loopbackReceivedBuffers: [], // Buffer[]
    fieldReceivedBuffers: [], // Buffer[]
  };
  const stagedVirtual = new Map();
  const resolveSlice = (p, maxLen) => {
    if (p.payloadRef) {
      const vEntry = stagedVirtual.get(p.payloadRef);
      if (vEntry) {
        const off = typeof p.offset === 'number' ? p.offset : 0;
        const len = typeof p.length === 'number' ? p.length : (vEntry.totalBytes - off);
        if (off < 0 || len <= 0 || off + len > vEntry.totalBytes || (maxLen && len > maxLen)) {
          return { error: { code: -32602, kind: 'INVALID_PARAMS', message: `invalid virtual slice [${off}..${off + len}] max=${maxLen}` } };
        }
        return { buf: vEntry.readSlice(off, len), totalBytes: vEntry.totalBytes };
      }
      const buf = staged.get(p.payloadRef);
      if (!buf) return { error: { code: -32602, kind: 'PAYLOAD_NOT_FOUND', message: 'PAYLOAD_NOT_FOUND' } };
      const off = typeof p.offset === 'number' ? p.offset : 0;
      const len = typeof p.length === 'number' ? p.length : (buf.byteLength - off);
      if (off < 0 || len <= 0 || off + len > buf.byteLength || (maxLen && len > maxLen)) {
        return { error: { code: -32602, kind: 'INVALID_PARAMS', message: `invalid slice [${off}..${off + len}] max=${maxLen}` } };
      }
      return { buf: buf.subarray(off, off + len), totalBytes: buf.byteLength };
    }
    const buf = Buffer.from(p.payloadBase64 || '', 'base64');
    if (buf.byteLength === 0 || (maxLen && buf.byteLength > maxLen)) {
      return { error: { code: -32602, kind: 'INVALID_PARAMS', message: `invalid inline size ${buf.byteLength} max=${maxLen}` } };
    }
    return { buf, totalBytes: buf.byteLength };
  };
  const handler = (req) => {
    const wireBytes = JSON.stringify(req).length;
    stats.totalCalls += 1;
    stats.totalWireBytes += wireBytes;
    if (stats.steadyActive) {
      stats.steadyCalls += 1;
      stats.steadyWireBytes += wireBytes;
    }
    stats.callsByMethod.set(req.method, (stats.callsByMethod.get(req.method) || 0) + 1);
    const p = req.params || {};
    switch (req.method) {
      case 'host.getCapabilities':
        return { ok: true, result: { grantedCapabilities: ['net.udp', 'storage.local', 'storage.sync', 'ai.tools', 'ui.chrome'] } };
      case 'host.getContext':
        return { ok: true, result: { platform: 'desktop', offlineMode: true } };
      case 'storage.local.get':
      case 'storage.sync.get':
        return { ok: true, result: { items: {} } };
      case 'storage.local.set':
      case 'storage.sync.set':
      case 'storage.sync.remove':
      case 'ui.setChrome':
      case 'ai.registerTools':
      case 'ai.emitState':
        return { ok: true, result: { ok: true } };
      case 'net.udp.stagePayload': {
        if (stats.unsupportedStage) {
          return { ok: false, error: { code: -32601, kind: 'METHOD_NOT_FOUND', message: 'unsupported method net.udp.stagePayload' } };
        }
        const buf = Buffer.from(p.payloadBase64 || '', 'base64');
        const sha = crypto.createHash('sha256').update(buf).digest('hex');
        const ref = `ref_${++stageSeq}_${sha.slice(0, 12)}`;
        staged.set(ref, buf);
        return { ok: true, result: { ok: true, payloadRef: ref, bytes: buf.byteLength, sha256: sha, storageKind: 'memory' } };
      }
      case 'net.udp.stageBegin': {
        if (stats.unsupportedChunkedStage) {
          return { ok: false, error: { code: -32601, kind: 'METHOD_NOT_FOUND', message: 'unsupported method net.udp.stageBegin' } };
        }
        const uploadId = `up_${++uploadSeq}`;
        uploads.set(uploadId, {
          chunks: [],
          receivedBytes: 0,
          totalBytes: typeof p.totalBytes === 'number' ? p.totalBytes : null,
          expectedSha: p.expectedSha256 || null,
        });
        return { ok: true, result: { ok: true, uploadId, maxFileBytes: Number.MAX_SAFE_INTEGER, maxChunkBytes: 1024 * 1024 } };
      }
      case 'net.udp.stageChunk': {
        const sess = uploads.get(p.uploadId);
        if (!sess) return { ok: false, error: { code: -32602, kind: 'STAGE_SESSION_NOT_FOUND', message: 'STAGE_SESSION_NOT_FOUND' } };
        if (p.offset !== sess.receivedBytes) {
          return { ok: false, error: { code: -32602, kind: 'INVALID_PARAMS', message: `non-contiguous offset ${p.offset} != ${sess.receivedBytes}` } };
        }
        const buf = Buffer.from(p.payloadBase64 || '', 'base64');
        sess.chunks.push(buf);
        sess.receivedBytes += buf.byteLength;
        return { ok: true, result: { ok: true, uploadId: p.uploadId, receivedBytes: sess.receivedBytes } };
      }
      case 'net.udp.stageCommit': {
        const sess = uploads.get(p.uploadId);
        if (!sess) return { ok: false, error: { code: -32602, kind: 'STAGE_SESSION_NOT_FOUND', message: 'STAGE_SESSION_NOT_FOUND' } };
        uploads.delete(p.uploadId);
        const full = Buffer.concat(sess.chunks);
        const sha = crypto.createHash('sha256').update(full).digest('hex');
        const expected = p.expectedSha256 || sess.expectedSha;
        if (expected && expected !== sha) {
          return { ok: false, error: { code: -32004, kind: 'INTEGRITY_FAILED', message: 'SHA-256 mismatch' } };
        }
        const ref = `ref_${++stageSeq}_${sha.slice(0, 12)}`;
        staged.set(ref, full);
        return { ok: true, result: { ok: true, payloadRef: ref, bytes: full.byteLength, sha256: sha, storageKind: full.byteLength > 2 * 1024 * 1024 ? 'disk' : 'memory' } };
      }
      case 'net.udp.stageAbort': {
        const existed = uploads.delete(p.uploadId);
        return { ok: true, result: { ok: true, aborted: existed } };
      }
      case 'net.udp.readStagedSlice': {
        const resolved = resolveSlice(p, 1024 * 1024);
        if (resolved.error) return { ok: false, error: resolved.error };
        const off = typeof p.offset === 'number' ? p.offset : 0;
        return {
          ok: true,
          result: {
            ok: true,
            payloadRef: p.payloadRef,
            offset: off,
            length: resolved.buf.byteLength,
            totalBytes: resolved.totalBytes,
            payloadBase64: resolved.buf.toString('base64'),
          },
        };
      }
      case 'net.udp.send': {
        if (p.payloadRef && stats.evictNextSendOnce) {
          stats.evictNextSendOnce = false;
          staged.delete(p.payloadRef);
          return { ok: false, error: { code: -32602, kind: 'PAYLOAD_NOT_FOUND', message: 'PAYLOAD_NOT_FOUND: evicted' } };
        }
        const resolved = resolveSlice(p, 1024 * 1024);
        if (resolved.error) return { ok: false, error: resolved.error };
        const buf = resolved.buf;
        const rep = Math.max(1, Math.min(8, Number(p.repeatCount) || 1));
        if (
          stats.failCountrySlice &&
          p.countryCode === stats.failCountrySlice.countryCode &&
          (Number(p.offset) || 0) >= stats.failCountrySlice.minOffset
        ) {
          // Simulate partial packet drop mid-file on target country -> host returns complete: false, ok: false!
          const partialBytes = Math.max(1400, Math.floor(buf.byteLength / 2));
          return {
            ok: true,
            result: {
              ok: false,
              complete: false,
              expectedBytes: buf.byteLength * rep,
              ip: p.ip,
              port: p.port,
              bytesSent: partialBytes,
              packetsSent: Math.ceil(partialBytes / 1400),
              failedPackets: 1,
            },
          };
        }
        if (opts.capturePayloadBytes && p.countryCode) {
          if (!stats.countryReceivedBuffers.has(p.countryCode)) {
            stats.countryReceivedBuffers.set(p.countryCode, []);
          }
          for (let r = 0; r < rep; r++) {
            stats.countryReceivedBuffers.get(p.countryCode).push(Buffer.from(buf));
          }
        }
        return {
          ok: true,
          result: {
            ok: true,
            complete: true,
            expectedBytes: buf.byteLength * rep,
            ip: p.ip,
            port: p.port,
            bytesSent: buf.byteLength * rep,
            packetsSent: Math.ceil(buf.byteLength / 1400) * rep,
            failedPackets: 0,
          },
        };
      }
      case 'net.udp.sendBatch': {
        const resolved = resolveSlice(p, 1024 * 1024);
        if (resolved.error) return { ok: false, error: resolved.error };
        const buf = resolved.buf;
        const targets = Array.isArray(p.targets) ? p.targets : [];
        const defaultRep = Math.max(1, Math.min(8, Number(p.repeatCount) || 1));
        let total = 0;
        const results = targets.map(t => {
          const rep = Math.max(1, Math.min(8, Number(t.repeatCount) || defaultRep));
          const sent = buf.byteLength * rep;
          total += sent;
          if (opts.capturePayloadBytes && t.countryCode) {
            if (!stats.countryReceivedBuffers.has(t.countryCode)) {
              stats.countryReceivedBuffers.set(t.countryCode, []);
            }
            for (let r = 0; r < rep; r++) {
              stats.countryReceivedBuffers.get(t.countryCode).push(Buffer.from(buf));
            }
          }
          return { ip: t.ip, port: t.port, countryCode: t.countryCode, delivered: true, complete: true, expectedBytes: sent, bytesSent: sent, packetsSent: Math.ceil(buf.byteLength / 1400) * rep };
        });
        return { ok: true, result: { ok: true, allDelivered: true, deliveredCount: targets.length, totalBytesSent: total, results } };
      }
      case 'net.udp.loopback': {
        const resolved = resolveSlice(p, 1024 * 1024);
        if (resolved.error) return { ok: false, error: resolved.error };
        const buf = resolved.buf;
        const rounds = Math.max(1, Math.min(32, Number(p.rounds) || 1));
        const expected = buf.byteLength * rounds;
        if (expected > 4 * 1024 * 1024) {
          return { ok: false, error: { code: -32602, kind: 'INVALID_PARAMS', message: `loopback total bytes (${expected}) exceeds max 4194304 bytes per RPC` } };
        }
        if (opts.capturePayloadBytes) {
          for (let r = 0; r < rounds; r++) {
            stats.loopbackReceivedBuffers.push(Buffer.from(buf));
          }
        }
        return { ok: true, result: { ok: true, complete: true, expectedBytes: expected, transport: 'udp_loopback', endpoint: '127.0.0.1', roundsCompleted: rounds, bytesReceived: expected, bytesSent: expected, failedPackets: 0 } };
      }
      case 'net.udp.fieldBroadcast': {
        const resolved = resolveSlice(p, 64 * 1024);
        if (resolved.error) return { ok: false, error: resolved.error };
        const buf = resolved.buf;
        if (opts.capturePayloadBytes) {
          stats.fieldReceivedBuffers.push(Buffer.from(buf));
        }
        return { ok: true, result: { ok: true, complete: true, expectedBytes: buf.byteLength, transport: 'udp_lan_broadcast', target: '255.255.255.255:9999', bytesSent: buf.byteLength, failedPackets: 0 } };
      }
      default:
        return { ok: true, result: { ok: true } };
    }
  };
  return { handler, stats, staged, stagedVirtual };
}

async function bootTabInstance(clock, initialHostState, bridgeSim) {
  const counters = {
    byId: new Map(),
    mainFillCalls: 0,
    mainStrokeCalls: 0,
    mainDrawImageCalls: 0,
    mainMeasureTextCalls: 0,
    mainFillTextCalls: 0,
    offscreenMeasureTextCalls: 0,
    offscreenFillTextCalls: 0,
    getImageDataCalls: 0,
    putImageDataCalls: 0,
    domMutationWrites: 0,
    trackDomMutations: false,
  };
  const wasmStats = {
    tickSeq: 0,
    tickLiteCalls: 0,
    tickLiteWithScene: 0,
    fullDispatchCalls: 0,
    dispatchLiteCalls: 0,
    dispatchLiteWithScene: 0,
    dispatchLiteWithoutScene: 0,
  };
  const mockWasm = createMockWasm(wasmStats);

  const bodyEl = createMockElement('body', counters);
  const appEl = createMockElement('div', counters, 'app');
  const sceneEl = createMockElement('canvas', counters, 'scene');
  const hudEl = createMockElement('div', counters, 'hud');
  const tabsEl = createMockElement('nav', counters, 'tabs');
  const sheetEl = createMockElement('div', counters, 'sheet');
  const toastEl = createMockElement('div', counters, 'toast');
  const loaderEl = createMockElement('div', counters, 'loader');
  const filePickerEl = createMockElement('input', counters, 'file-picker');

  const doc = {
    hidden: initialHostState.visible === false,
    body: bodyEl,
    documentElement: bodyEl,
    activeElement: bodyEl,
    hasFocus: () => !!initialHostState.focused,
    getElementById: (id) => counters.byId.get(id) || null,
    createElement: (tag) => createMockElement(tag, counters),
    createTextNode: (t) => ({ nodeType: 3, textContent: String(t) }),
    addEventListener() {},
    removeEventListener() {},
  };

  class MockImage {
    constructor() {
      this.complete = true;
      this.naturalWidth = 512;
      this.naturalHeight = 256;
      this._src = '';
      this.onload = null;
    }
    set src(v) {
      this._src = v;
      if (typeof this.onload === 'function') {
        clock.setTimeout(() => this.onload && this.onload(), 0);
      }
    }
    get src() { return this._src; }
  }

  const sandbox = {
    console,
    Math,
    JSON,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Map,
    Set,
    WeakMap,
    Promise,
    Error,
    TypeError,
    RegExp,
    Uint8Array,
    Uint16Array,
    Uint32Array,
    Uint8ClampedArray,
    Int32Array,
    Float32Array,
    Float64Array,
    ArrayBuffer,
    DataView,
    TextEncoder,
    TextDecoder,
    URL,
    URLSearchParams,
    AbortController,
    btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    atob: (s) => Buffer.from(s, 'base64').toString('binary'),
    Date: Object.assign(function MockDate(...a) { return a.length ? new Date(...a) : new Date(clock.nowMs); }, {
      now: () => clock.nowMs,
      parse: Date.parse,
      UTC: Date.UTC,
    }),
    performance: { now: () => clock.perfMs },
    setTimeout: (fn, ms) => clock.setTimeout(fn, ms),
    clearTimeout: (id) => clock.clearTimeout(id),
    document: doc,
    Image: MockImage,
    navigator: {},
    localStorage: { _m: new Map(), getItem(k) { return this._m.get(k) ?? null; }, setItem(k, v) { this._m.set(k, String(v)); }, removeItem(k) { this._m.delete(k); } },
    location: { protocol: 'fabushi-app:', origin: 'fabushi-app://com.fabushi.global-dharma', href: 'fabushi-app://com.fabushi.global-dharma/ui/web/index.html', pathname: '/ui/web/index.html', search: '' },
    devicePixelRatio: 2,
    innerWidth: 420,
    innerHeight: 780,
    addEventListener() {},
    removeEventListener() {},
    matchMedia: () => ({ matches: false, addEventListener() {} }),
    WebAssembly: {
      instantiate: async () => ({ instance: { exports: mockWasm } }),
      instantiateStreaming: async () => ({ instance: { exports: mockWasm } }),
    },
    fetch: async () => ({ ok: true, arrayBuffer: async () => new ArrayBuffer(16), json: async () => ({}) }),
    __FABUSHI_HOST_STATE__: Object.assign({}, initialHostState),
    __FABUSHI_HOST_BRIDGE__: bridgeSim.handler,
  };
  sandbox.window = sandbox;
  sandbox.self = sandbox;
  sandbox.globalThis = sandbox;

  const ctx = vm.createContext(sandbox);
  vm.runInContext(appJs, ctx, { filename: 'host_shell.html' });
  await clock.advance(50);

  assert.ok(sandbox.__FABUSHI_TEST_HOOK__, 'boot must expose __FABUSHI_TEST_HOOK__');
  return { sandbox, hook: sandbox.__FABUSHI_TEST_HOOK__, counters, wasmStats, doc, bodyEl };
}

// ---------------------------------------------------------------------------
// 4. Scenario A: Dual-Tab Concurrent Balanced Loop (Exact Screenshot State!)
// ---------------------------------------------------------------------------
async function runDualTabBenchmark() {
  const clock = new VirtualClock();
  const sharedBridge = createHostBridgeSimulator();

  // Tab 1: Active right-side tab, visible, user typing in left chat -> unfocused (focused: false, visible: true)
  const tab1 = await bootTabInstance(clock, {
    visible: true,
    focused: false,
    windowActive: true,
    occluded: false,
    powerMode: 'active',
  }, sharedBridge);

  // Tab 2: Second open 全球法布施 tab, hidden behind Tab 1 -> background_active (visible: false, focused: false)
  const tab2 = await bootTabInstance(clock, {
    visible: false,
    focused: false,
    windowActive: true,
    occluded: false,
    powerMode: 'background_active',
  }, sharedBridge);

  assert.equal(tab1.hook.getDirectTransport(), 'udp_direct', 'Tab 1 must negotiate udp_direct');
  assert.equal(tab2.hook.getDirectTransport(), 'udp_direct', 'Tab 2 must negotiate udp_direct');

  const scripture1 = Buffer.alloc(78_800, 0x41); // ~78.8 KB (僧伽吒经四卷)
  const scripture2 = Buffer.alloc(82_000, 0x42); // ~82.0 KB (地藏经全文)

  const p1 = tab1.hook.startRealBroadcast({
    title: '僧伽吒经-维基文库四卷.txt',
    contentKind: '佛典经文',
    bytes: new Uint8Array(scripture1),
    targetCountries: ['ALL'],
    localLoopback: true,
    fieldEnergy: false,
    looping: true,
    maxRounds: 0,
  });
  const p2 = tab2.hook.startRealBroadcast({
    title: '地藏经-全文.txt',
    contentKind: '佛典经文',
    bytes: new Uint8Array(scripture2),
    targetCountries: ['ALL'],
    localLoopback: true,
    fieldEnergy: false,
    looping: true,
    maxRounds: 0,
  });

  // Let initial staging + round startup settle (200ms)
  await clock.advance(200);

  // Snapshot baseline counters before 10-second steady-state measurement window
  const base1 = tab1.hook.getPerfStats();
  const base2 = tab2.hook.getPerfStats();
  const baseWasm2 = Object.assign({}, tab2.wasmStats);
  tab2.counters.domMutationWrites = 0;
  tab2.counters.trackDomMutations = true;
  tab1.counters.mainFillCalls = 0;
  tab1.counters.putImageDataCalls = 0;
  sharedBridge.stats.steadyCalls = 0;
  sharedBridge.stats.steadyWireBytes = 0;
  sharedBridge.stats.steadyActive = true;

  // Run 10 full virtual seconds of dual-tab concurrent broadcast + prayer wheel!
  await clock.advance(10_000);
  sharedBridge.stats.steadyActive = false;

  const end1 = tab1.hook.getPerfStats();
  const end2 = tab2.hook.getPerfStats();

  const tab1Draws10s = end1.drawCount - base1.drawCount;
  const tab1Fps = tab1Draws10s / 10;
  const tab2Draws10s = end2.drawCount - base2.drawCount;
  const tab2DomWrites10s = tab2.counters.domMutationWrites;
  const tab2WasmWithScene = tab2.wasmStats.dispatchLiteWithScene - baseWasm2.dispatchLiteWithScene;
  const steadyBytesPerSec = sharedBridge.stats.steadyWireBytes / 10;
  const steadyCallsPerSec = sharedBridge.stats.steadyCalls / 10;

  assert.ok(tab1Fps <= 3.5, `Unfocused visible Tab 1 FPS must be <= 3.5, got ${tab1Fps.toFixed(2)}`);
  assert.equal(tab2Draws10s, 0, `Hidden Tab 2 Canvas paints must be 0, got ${tab2Draws10s}`);
  assert.equal(tab2DomWrites10s, 0, `Hidden Tab 2 DOM writes must be 0, got ${tab2DomWrites10s}`);
  assert.equal(tab2WasmWithScene, 0, `Hidden Tab 2 dispatchLite must pass want_scene:false (got ${tab2WasmWithScene} with scene)`);
  assert.equal(tab1.counters.putImageDataCalls, 0, `2D globe must use 0 putImageData calls, got ${tab1.counters.putImageDataCalls}`);
  assert.ok(tab1.bodyEl.classList.contains('is-unfocused'), 'Unfocused visible Tab 1 must set body.is-unfocused to pause pulseDot');
  assert.ok(tab2.bodyEl.classList.contains('is-hidden'), 'Hidden Tab 2 must set body.is-hidden');
  assert.ok(steadyBytesPerSec < 20_000, `Dual-tab steady IPC bytes/sec must be < 20 KB/s, got ${steadyBytesPerSec.toFixed(1)} B/s`);
  assert.ok((sharedBridge.stats.callsByMethod.get('net.udp.stagePayload') || 0) >= 2, 'Must stage payloads via net.udp.stagePayload');
  assert.ok((sharedBridge.stats.callsByMethod.get('net.udp.sendBatch') || 0) >= 1, 'Hidden Tab 2 must batch countries via net.udp.sendBatch');

  // Wake Tab 2 to visible -> deferred HUD must flush once cleanly!
  tab2.doc.hidden = false;
  tab2.hook.setHostVisibility({ visible: true, focused: false, windowActive: true, occluded: false, powerMode: 'active' });
  await clock.advance(60);
  assert.ok(tab2.counters.domMutationWrites > 0, 'Tab 2 must flush deferred HUD writes upon becoming visible');

  // Cancel both cleanly so promises settle
  tab1.hook.cancelRealBroadcast();
  tab2.hook.cancelRealBroadcast();
  await clock.advance(50);
  await Promise.allSettled([p1, p2]);

  return {
    tab1Fps,
    tab1Draws10s,
    tab2Draws10s,
    tab2DomWrites10s,
    tab1PutImageData: tab1.counters.putImageDataCalls,
    steadyBytesPerSec,
    steadyCallsPerSec,
    stageCalls: sharedBridge.stats.callsByMethod.get('net.udp.stagePayload') || 0,
    sendBatchCalls: sharedBridge.stats.callsByMethod.get('net.udp.sendBatch') || 0,
  };
}

// ---------------------------------------------------------------------------
// 5. Scenario B: 249-Country Batched Canvas 2D Draw Calls + Cached Pill Tag
// ---------------------------------------------------------------------------
async function run249CountryCanvasBenchmark() {
  const clock = new VirtualClock();
  const bridge = createHostBridgeSimulator();
  const tab = await bootTabInstance(clock, {
    visible: true,
    focused: true,
    windowActive: true,
    occluded: false,
    powerMode: 'active',
  }, bridge);

  // Run a fast turbo broadcast to populate all 249 countries, then measure steady-state per-frame Canvas calls
  tab.hook.configureBroadcast({ speed_preset: 'turbo' });
  const bytes = new Uint8Array(Buffer.alloc(16_384, 0x43));
  const runP = tab.hook.startRealBroadcast({
    title: '金刚经',
    contentKind: '佛典经文',
    bytes,
    targetCountries: ['ALL'],
    localLoopback: true,
    fieldEnergy: false,
    looping: false,
  });
  await clock.advance(1000);
  await runP;

  // Now render 2 consecutive steady frames with all 249 deliveredTargets populated
  // First frame warms the pill tag cache; second frame is steady-state!
  tab.hook.stepTickNow(50);
  const fillsBefore = tab.counters.mainFillCalls;
  const measureBefore = tab.counters.mainMeasureTextCalls;
  const fillTextBefore = tab.counters.mainFillTextCalls;
  const putBefore = tab.counters.putImageDataCalls;
  const pillRebuildsBefore = tab.hook.getPerfStats().pillCacheRebuilds;

  tab.hook.stepTickNow(50);

  const fillsPerFrame = tab.counters.mainFillCalls - fillsBefore;
  const measurePerFrame = tab.counters.mainMeasureTextCalls - measureBefore;
  const fillTextPerFrame = tab.counters.mainFillTextCalls - fillTextBefore;
  const putPerFrame = tab.counters.putImageDataCalls - putBefore;
  const pillRebuildsSteady = tab.hook.getPerfStats().pillCacheRebuilds - pillRebuildsBefore;

  assert.ok(fillsPerFrame <= 25, `249-country frame ctx.fill() calls must be <= 25 (batched 3 buckets), got ${fillsPerFrame}`);
  assert.equal(measurePerFrame, 0, `Steady frame must do 0 main-canvas measureText(), got ${measurePerFrame}`);
  assert.equal(fillTextPerFrame, 0, `Steady frame must do 0 main-canvas fillText(), got ${fillTextPerFrame}`);
  assert.equal(putPerFrame, 0, `2D globe steady frame must do 0 putImageData(), got ${putPerFrame}`);
  assert.equal(pillRebuildsSteady, 0, `Steady frame pill cache rebuilds must be 0, got ${pillRebuildsSteady}`);
  assert.ok((bridge.stats.callsByMethod.get('net.udp.sendBatch') || 0) >= 1, 'Turbo mode must use net.udp.sendBatch');

  return { fillsPerFrame, measurePerFrame, fillTextPerFrame, putPerFrame, turboSendBatches: bridge.stats.callsByMethod.get('net.udp.sendBatch') || 0 };
}

// ---------------------------------------------------------------------------
// 6. Scenario C: PAYLOAD_NOT_FOUND Auto-Re-Stage + METHOD_NOT_FOUND Fallback
// ---------------------------------------------------------------------------
async function runResilienceChecks() {
  // C1: Host evicts staged ref -> JS must transparently re-stage once and deliver!
  const clock1 = new VirtualClock();
  const evictBridge = createHostBridgeSimulator({ evictNextSendOnce: true });
  const tabEvict = await bootTabInstance(clock1, { visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active' }, evictBridge);
  const res1P = tabEvict.hook.startRealBroadcast({
    title: '心经',
    contentKind: '佛典经文',
    bytes: new Uint8Array(Buffer.alloc(4096, 0x44)),
    targetCountries: ['AA'],
    localLoopback: false,
    fieldEnergy: false,
    looping: false,
  });
  await clock1.advance(1500);
  const res1 = await res1P;
  assert.equal(res1.ok, true, `PAYLOAD_NOT_FOUND recovery must succeed: ${JSON.stringify(res1)}`);
  assert.equal(evictBridge.stats.callsByMethod.get('net.udp.stagePayload'), 2, 'Evicted ref must trigger exactly 1 re-stage (2 stagePayload calls total)');

  // C2: Older host returns METHOD_NOT_FOUND for stagePayload -> JS falls back cleanly to inline payloadBase64!
  const clock2 = new VirtualClock();
  const legacyBridge = createHostBridgeSimulator({ unsupportedStage: true });
  const tabLegacy = await bootTabInstance(clock2, { visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active' }, legacyBridge);
  const res2P = tabLegacy.hook.startRealBroadcast({
    title: '心经',
    contentKind: '佛典经文',
    bytes: new Uint8Array(Buffer.alloc(4096, 0x45)),
    targetCountries: ['AA'],
    localLoopback: false,
    fieldEnergy: false,
    looping: false,
  });
  await clock2.advance(1500);
  const res2 = await res2P;
  assert.equal(res2.ok, true, `METHOD_NOT_FOUND inline fallback must succeed: ${JSON.stringify(res2)}`);
  assert.equal(legacyBridge.stats.callsByMethod.get('net.udp.stagePayload'), 1, 'After METHOD_NOT_FOUND, staging must be marked unsupported (1 probe only)');

  return { evictRestageCalls: evictBridge.stats.callsByMethod.get('net.udp.stagePayload'), legacyFallbackOk: res2.ok };
}

// ---------------------------------------------------------------------------
// 7. Scenario D: Real WebMCP Bridge Boot (`registerResource`) + `fabushi_send_dharma` + Boot Timeout
// ---------------------------------------------------------------------------
async function runWebMcpBootAndToolRegression() {
  const sdkRsPath = path.join(repoRoot, 'crates/fabushi_harness/src/miniapp/sdk_js.rs');
  const sdkRs = fs.readFileSync(sdkRsPath, 'utf8');
  const mSdk = sdkRs.match(/pub const FABUSHI_WEBMCP_BRIDGE_JS: &str = r#"([\s\S]*?)"#;/);
  assert.ok(mSdk, 'must extract FABUSHI_WEBMCP_BRIDGE_JS from crates/fabushi_harness/src/miniapp/sdk_js.rs');
  const webMcpBridgeJs = mSdk[1];

  const clock = new VirtualClock();
  const bridge = createHostBridgeSimulator();
  const counters = {
    mainFillCalls: 0, mainStrokeCalls: 0, mainArcCalls: 0, mainDrawImageCalls: 0,
    mainMeasureTextCalls: 0, mainFillTextCalls: 0, putImageDataCalls: 0,
    domMutationWrites: 0, trackDomMutations: false, byId: new Map(),
  };
  const wasmStats = {
    tickSeq: 0, tickLiteCalls: 0, tickLiteWithScene: 0, fullDispatchCalls: 0,
    dispatchLiteCalls: 0, dispatchLiteWithScene: 0, dispatchLiteWithoutScene: 0,
  };
  const mockWasm = createMockWasm(wasmStats);

  const bodyEl = createMockElement('body', counters);
  const headEl = createMockElement('head', counters);
  createMockElement('div', counters, 'app');
  createMockElement('canvas', counters, 'scene');
  const hudEl = createMockElement('div', counters, 'hud');
  const bootLoaderEl = createMockElement('div', counters, 'boot-loader');
  bootLoaderEl.textContent = '正在启动全球法布施...';
  hudEl.children.push(bootLoaderEl);
  // Mirror real DOM removal of #boot-loader when #hud.innerHTML is cleared
  const origInnerDesc = Object.getOwnPropertyDescriptor(hudEl, 'innerHTML');
  Object.defineProperty(hudEl, 'innerHTML', {
    get() { return origInnerDesc.get.call(this); },
    set(v) {
      origInnerDesc.set.call(this, v);
      if (v === '') counters.byId.delete('boot-loader');
    },
    configurable: true,
  });
  createMockElement('nav', counters, 'tabs');
  createMockElement('div', counters, 'sheet');
  createMockElement('div', counters, 'toast');
  createMockElement('input', counters, 'file-picker');

  const registeredTools = [];
  const registeredResources = [];
  let notifyReadyCount = 0;

  const doc = {
    hidden: false,
    readyState: 'complete',
    head: headEl,
    body: bodyEl,
    documentElement: bodyEl,
    activeElement: bodyEl,
    hasFocus: () => true,
    getElementById: (id) => counters.byId.get(id) || null,
    createElement: (tag) => createMockElement(tag, counters),
    createTextNode: (t) => ({ nodeType: 3, textContent: String(t) }),
    addEventListener() {},
    removeEventListener() {},
    querySelectorAll: () => [],
  };

  let healthProbeAborted = false;
  const sandbox = {
    console, Math, JSON, Number, String, Boolean, Array, Object, Map, Set, WeakMap,
    Promise, Error, TypeError, ReferenceError, RegExp,
    Uint8Array, Uint16Array, Uint32Array, Uint8ClampedArray, Int32Array, Float32Array, Float64Array,
    ArrayBuffer, DataView, TextEncoder, TextDecoder, URL, URLSearchParams, AbortController,
    CustomEvent: class CustomEvent { constructor(t, o) { this.type = t; this.detail = o?.detail; } },
    MessageEvent: class MessageEvent { constructor(t, o) { this.type = t; this.data = o?.data; } },
    btoa: (s) => Buffer.from(s, 'binary').toString('base64'),
    atob: (s) => Buffer.from(s, 'base64').toString('binary'),
    Date: Object.assign(function MockDate(...a) { return a.length ? new Date(...a) : new Date(clock.nowMs); }, {
      now: () => clock.nowMs, parse: Date.parse, UTC: Date.UTC,
    }),
    performance: { now: () => clock.perfMs },
    setTimeout: (fn, ms) => clock.setTimeout(fn, ms),
    clearTimeout: (id) => clock.clearTimeout(id),
    document: doc,
    Image: class MockImage { constructor() { this.complete = true; this.naturalWidth = 512; this.naturalHeight = 256; } },
    navigator: { onLine: true, userAgent: 'Safari/605.1.15' },
    localStorage: { _m: new Map(), getItem(k) { return this._m.get(k) ?? null; }, setItem(k, v) { this._m.set(k, String(v)); }, removeItem(k) { this._m.delete(k); } },
    location: { protocol: 'fabushi-app:', host: 'com.fabushi.global-dharma', origin: 'fabushi-app://com.fabushi.global-dharma', href: 'fabushi-app://com.fabushi.global-dharma/ui/web/index.html', pathname: '/ui/web/index.html', search: '', hash: '' },
    devicePixelRatio: 2, innerWidth: 420, innerHeight: 780,
    addEventListener() {}, removeEventListener() {}, dispatchEvent() {},
    matchMedia: () => ({ matches: false, addEventListener() {} }),
    WebAssembly: {
      instantiate: async () => ({ instance: { exports: mockWasm } }),
      instantiateStreaming: async () => ({ instance: { exports: mockWasm } }),
    },
    // Simulate a blackholed remote server on /health while WASM loads cleanly from fabushi-app://
    fetch: (url, opts) => {
      if (String(url).includes('/health')) {
        return new Promise((_resolve, reject) => {
          if (opts && opts.signal) {
            opts.signal.addEventListener('abort', () => {
              healthProbeAborted = true;
              reject(Object.assign(new Error('Aborted'), { name: 'AbortError' }));
            }, { once: true });
          }
        });
      }
      return Promise.resolve({ ok: true, arrayBuffer: async () => new ArrayBuffer(16), json: async () => ({}) });
    },
    __FABUSHI_HOST_STATE__: { visible: true, focused: false, windowActive: true, occluded: false, powerMode: 'active' },
    __FABUSHI_HOST_BRIDGE__: (req) => {
      if (req.method === 'host.getContext') {
        return { ok: true, result: { platform: 'desktop', offlineMode: true, serverBaseUrl: 'https://unreachable.example.invalid' } };
      }
      return bridge.handler(req);
    },
  };
  sandbox.window = sandbox;
  sandbox.self = sandbox;
  sandbox.top = sandbox;
  sandbox.parent = sandbox;
  sandbox.globalThis = sandbox;

  const ctx = vm.createContext(sandbox);
  // 1. Inject real Desktop WKWebView WebMCP bridge BEFORE app.js (defines navigator.modelContext.registerResource)
  vm.runInContext(webMcpBridgeJs, ctx, { filename: 'sdk_js.rs:FABUSHI_WEBMCP_BRIDGE_JS' });
  const mc = sandbox.navigator.modelContext;
  assert.ok(mc && typeof mc.registerTool === 'function' && typeof mc.registerResource === 'function',
    'real FABUSHI_WEBMCP_BRIDGE_JS must expose registerTool + registerResource');
  const origRegTool = mc.registerTool;
  const origRegRes = mc.registerResource;
  const origNotifyReady = mc.notifyReady;
  mc.registerTool = (t) => { registeredTools.push(t.name); return origRegTool(t); };
  mc.registerResource = (r) => { registeredResources.push(r.uri); return origRegRes(r); };
  mc.notifyReady = () => { notifyReadyCount += 1; return origNotifyReady(); };

  // 2. Execute host_shell.html app.js — previously threw `ReferenceError: sutrasDesc is not defined` before boot()!
  vm.runInContext(appJs, ctx, { filename: 'host_shell.html' });
  await clock.advance(60);
  await clock.flushMicrotasks(40);

  // Even while /health is blackholed, WASM init must already have replaced #boot-loader!
  assert.equal(counters.byId.get('boot-loader') || null, null, '#boot-loader must be cleared immediately after WASM init');
  assert.ok(registeredResources.includes('miniapp://fabushi/sutras'), 'must register miniapp://fabushi/sutras resource');
  assert.ok(registeredResources.includes('miniapp://fabushi/state'), 'must register miniapp://fabushi/state resource');
  assert.ok(registeredTools.includes('fabushi_send_dharma'), 'must register fabushi_send_dharma');
  assert.ok(registeredTools.includes('fabushi_start_zen_practice'), 'must register fabushi_start_zen_practice');

  // Advance past 5000ms boot health probe timeout -> boot must settle cleanly!
  await clock.advance(5_200);
  await clock.flushMicrotasks(40);
  assert.equal(healthProbeAborted, true, 'blackholed /health boot probe must abort on 5s timeout');
  assert.ok(notifyReadyCount >= 1, 'mc.notifyReady() must fire once boot settles');

  // 3. Exercise fabushi_send_dharma tool — previously threw `ReferenceError: targetCodes is not defined`!
  const sendP = sandbox.__FABUSHI_TEST_HOOK__.invokeTool('fabushi_send_dharma', {
    sutra: '心经',
    target_country: 'ALL',
    speed_preset: 'turbo',
    looping: false,
  });
  await clock.advance(1500);
  await clock.flushMicrotasks(40);
  const sendRes = await sendP;
  assert.equal(sendRes.ok, true, `fabushi_send_dharma must succeed cleanly: ${JSON.stringify(sendRes)}`);
  assert.equal(sendRes.dispatched, true, 'fabushi_send_dharma must report dispatched: true');
  assert.equal(sendRes.target_country, 'ALL', 'fabushi_send_dharma must preserve resolved targetCodes');

  return {
    registeredToolCount: registeredTools.length,
    registeredResources,
    healthProbeAborted,
    notifyReadyCount,
    sendDharmaOk: sendRes.ok,
  };
}

// ---------------------------------------------------------------------------
// 8. Scenario E: 2.5 MiB Full-File Integrity (10 Countries + Prayer Wheel + Field Energy + Partial Drop)
// ---------------------------------------------------------------------------
async function runFullFileDeliveryAndIntegrityChecks() {
  const clock = new VirtualClock();
  const totalBytes = 2_621_440; // 2.5 MiB (> 256 KiB and > 2 MiB disk-spill threshold)
  const fileBuf = Buffer.alloc(totalBytes);
  for (let i = 0; i < totalBytes; i++) {
    fileBuf[i] = (i * 31 + 17) % 251;
  }
  const expectedSha = crypto.createHash('sha256').update(fileBuf).digest('hex');

  const tenCodes = TARGETS_249.slice(0, 10).map(t => t.code); // 10 > 5 (old truncation threshold!)
  const failCode = tenCodes[4]; // Inject mid-file partial drop on 5th country

  const bridge = createHostBridgeSimulator({
    capturePayloadBytes: true,
    failCountrySlice: { countryCode: failCode, minOffset: 512 * 1024 },
  });
  const tab = await bootTabInstance(clock, {
    visible: true,
    focused: true,
    windowActive: true,
    occluded: false,
    powerMode: 'active',
  }, bridge);

  tab.hook.configureBroadcast({
    speed_preset: 'custom',
    speed_limit_kbps: 0,
    global_concurrency: 2,
    sustain_bursts: 0,
    wheel_rounds_per_burst: 2,
    wheel_interval_ms: 200,
    field_interval_ms: 300,
  });

  const runP = tab.hook.startRealBroadcast({
    title: '大般若经音频.mp3',
    contentKind: '本机文件',
    bytes: new Uint8Array(fileBuf),
    targetCountries: tenCodes,
    localLoopback: true,
    fieldEnergy: true,
    looping: false,
  });
  await clock.advance(6_000);
  await clock.flushMicrotasks(40);
  const res = await runP;

  assert.equal(res.ok, true, `2.5 MiB full-file broadcast must succeed: ${JSON.stringify(res)}`);
  assert.equal(res.sha256, expectedSha, 'broadcast SHA-256 must match source file exactly');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageBegin'), 1, 'must use single chunked stageBegin');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageChunk'), 5, '2.5 MiB / 512 KiB = 5 stageChunk calls');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageCommit'), 1, 'must finalize with stageCommit');

  // Partial-failure country MUST NOT be counted as delivered!
  assert.equal(res.delivered_countries_count, 9, `9 of 10 countries must complete (1 injected partial failure), got ${res.delivered_countries_count}`);
  assert.ok(!res.delivered_nodes.includes(failCode), `partially failed country ${failCode} MUST NOT appear in delivered_nodes`);
  assert.equal(res.global_bytes, 9 * totalBytes, `global_bytes must equal exact 9 * ${totalBytes}, got ${res.global_bytes}`);

  // Byte-for-byte SHA-256 verification for EVERY delivered country (zero truncation, zero missing tail!)
  for (const code of tenCodes) {
    if (code === failCode) continue;
    assert.ok(res.delivered_nodes.includes(code), `country ${code} must be in delivered_nodes`);
    const parts = bridge.stats.countryReceivedBuffers.get(code) || [];
    const combined = Buffer.concat(parts);
    assert.equal(combined.byteLength, totalBytes, `country ${code} received ${combined.byteLength} bytes, expected full ${totalBytes}`);
    const gotSha = crypto.createHash('sha256').update(combined).digest('hex');
    assert.equal(gotSha, expectedSha, `country ${code} payload SHA-256 mismatch (partial or out-of-order bytes!)`);
  }

  // Local Prayer Wheel (`本地转经轮`) MUST deliver 100% of 2.5 MiB per revolution (NEVER 64 KiB!)
  assert.ok(res.loopback_rounds >= 1, `expected >= 1 complete prayer wheel revolution, got ${res.loopback_rounds}`);
  assert.equal(res.loopback_bytes, res.loopback_rounds * totalBytes, 'loopback_bytes must be exact multiple of full file size');
  const lbAll = Buffer.concat(bridge.stats.loopbackReceivedBuffers);
  assert.equal(lbAll.byteLength, res.loopback_rounds * totalBytes, 'captured loopback stream must match exact byte count');
  for (let r = 0; r < res.loopback_rounds; r++) {
    const revSlice = lbAll.subarray(r * totalBytes, (r + 1) * totalBytes);
    const revSha = crypto.createHash('sha256').update(revSlice).digest('hex');
    assert.equal(revSha, expectedSha, `prayer wheel revolution #${r + 1} SHA-256 mismatch (truncated!)`);
  }

  // Local Field Energy (`本地场能`) MUST deliver 100% of 2.5 MiB per pulse in <= 64 KiB host slices!
  assert.ok(res.field_pulses >= 1, `expected >= 1 complete field energy pulse, got ${res.field_pulses}`);
  assert.equal(res.field_bytes, res.field_pulses * totalBytes, 'field_bytes must be exact multiple of full file size');
  const fldAll = Buffer.concat(bridge.stats.fieldReceivedBuffers);
  assert.equal(fldAll.byteLength, res.field_pulses * totalBytes, 'captured field stream must match exact byte count');
  for (let p = 0; p < res.field_pulses; p++) {
    const pulseSlice = fldAll.subarray(p * totalBytes, (p + 1) * totalBytes);
    const pulseSha = crypto.createHash('sha256').update(pulseSlice).digest('hex');
    assert.equal(pulseSha, expectedSha, `field energy pulse #${p + 1} SHA-256 mismatch (truncated!)`);
  }

  return {
    fileBytes: totalBytes,
    deliveredCountries: res.delivered_countries_count,
    rejectedPartialCountry: failCode,
    loopbackRounds: res.loopback_rounds,
    fieldPulses: res.field_pulses,
    verifiedBytes: res.verified_bytes,
  };
}

// ---------------------------------------------------------------------------
// 9. Scenario F: Legacy Host Fallback (no stageBegin) + 4 MiB Loopback RPC Cap Auto-Splitting
// ---------------------------------------------------------------------------
async function runLegacyFallbackAndLoopbackCapChecks() {
  // F1: Legacy host returns METHOD_NOT_FOUND for stageBegin -> inline streaming still delivers 100% of 1.2 MiB!
  const clock1 = new VirtualClock();
  const size1 = 1_200_000;
  const buf1 = Buffer.alloc(size1);
  for (let i = 0; i < size1; i++) buf1[i] = (i * 19 + 3) % 251;
  const sha1 = crypto.createHash('sha256').update(buf1).digest('hex');
  const sixCodes = TARGETS_249.slice(0, 6).map(t => t.code);

  const legacyBridge = createHostBridgeSimulator({
    unsupportedChunkedStage: true,
    capturePayloadBytes: true,
  });
  const tab1 = await bootTabInstance(clock1, {
    visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active',
  }, legacyBridge);
  tab1.hook.configureBroadcast({
    speed_preset: 'custom', speed_limit_kbps: 0, global_concurrency: 2, sustain_bursts: 0,
    wheel_rounds_per_burst: 1, wheel_interval_ms: 400,
  });
  const p1 = tab1.hook.startRealBroadcast({
    title: '旧宿主兼容测试.bin',
    contentKind: '本机文件',
    bytes: new Uint8Array(buf1),
    targetCountries: sixCodes,
    localLoopback: true,
    fieldEnergy: false,
    looping: false,
  });
  await clock1.advance(4_000);
  await clock1.flushMicrotasks(40);
  const r1 = await p1;
  assert.equal(r1.ok, true, `legacy inline full-file fallback must succeed: ${JSON.stringify(r1)}`);
  assert.equal(r1.delivered_countries_count, 6);
  for (const code of sixCodes) {
    const got = Buffer.concat(legacyBridge.stats.countryReceivedBuffers.get(code) || []);
    assert.equal(crypto.createHash('sha256').update(got).digest('hex'), sha1, `legacy fallback country ${code} SHA-256 mismatch`);
  }
  const lb1 = Buffer.concat(legacyBridge.stats.loopbackReceivedBuffers);
  assert.equal(lb1.byteLength, r1.loopback_rounds * size1);
  assert.equal(crypto.createHash('sha256').update(lb1.subarray(0, size1)).digest('hex'), sha1);

  // F2: 200 KiB file with 32 standalone wheel rounds (6.4 MiB > 4 MiB RPC cap) auto-splits cleanly!
  const clock2 = new VirtualClock();
  const size2 = 200 * 1024;
  const buf2 = Buffer.alloc(size2);
  for (let i = 0; i < size2; i++) buf2[i] = (i * 13 + 5) % 251;
  const sha2 = crypto.createHash('sha256').update(buf2).digest('hex');

  const capBridge = createHostBridgeSimulator({ capturePayloadBytes: true });
  const tab2 = await bootTabInstance(clock2, {
    visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active',
  }, capBridge);
  tab2.hook.configureBroadcast({
    speed_preset: 'custom',
    wheel_rounds_per_burst: 32,
    wheel_standalone_bursts: 1,
    wheel_interval_ms: 100,
  });
  const p2 = tab2.hook.startRealBroadcast({
    title: '中体积整本经文.txt',
    contentKind: '佛典经文',
    bytes: new Uint8Array(buf2),
    targetCountries: [],
    localLoopback: true,
    fieldEnergy: false,
    looping: false,
  });
  await clock2.advance(2_000);
  await clock2.flushMicrotasks(40);
  const r2 = await p2;
  assert.equal(r2.ok, true, `200 KiB x 32 rounds standalone prayer wheel must auto-split past 4 MiB cap: ${JSON.stringify(r2)}`);
  assert.equal(r2.loopback_rounds, 32, `expected exact 32 revolutions, got ${r2.loopback_rounds}`);
  assert.equal(r2.loopback_bytes, 32 * size2, `expected exact ${32 * size2} bytes, got ${r2.loopback_bytes}`);
  assert.equal(capBridge.stats.callsByMethod.get('net.udp.loopback'), 2, '32 x 200 KiB must split into 2 loopback RPCs (20 + 12 rounds)');
  const lb2 = Buffer.concat(capBridge.stats.loopbackReceivedBuffers);
  assert.equal(lb2.byteLength, 32 * size2);
  assert.equal(crypto.createHash('sha256').update(lb2.subarray(31 * size2, 32 * size2)).digest('hex'), sha2);

  return {
    legacySixCountriesOk: r1.ok,
    legacyStageBeginProbes: legacyBridge.stats.callsByMethod.get('net.udp.stageBegin'),
    splitLoopbackRounds: r2.loopback_rounds,
    splitLoopbackRpcs: capBridge.stats.callsByMethod.get('net.udp.loopback'),
  };
}

// ---------------------------------------------------------------------------
// 10. Scenario G: Bandwidth Speed Tiers, Token-Bucket Pacer, Zero Dwell & Free Speed UI
// ---------------------------------------------------------------------------
async function runBandwidthTierAndFreeSpeedChecks() {
  const clock = new VirtualClock();
  const bridge = createHostBridgeSimulator();
  const tab = await bootTabInstance(clock, {
    visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active',
  }, bridge);

  // G1: Verify all 4 speed-based preset tiers and their default parameters
  const expectedTiers = [
    ['gentle', 256, 1, 0, 2, 900, 1400, 5],
    ['balanced', 2048, 4, 0, 4, 450, 800, 2],
    ['swift', 10240, 8, 0, 8, 220, 420, 1],
    ['turbo', 0, 16, 0, 16, 100, 220, 0],
  ];
  for (const [id, kbps, conc, sust, wRounds, wInt, fInt, lInt] of expectedTiers) {
    await tab.hook.configureBroadcast({ speed_preset: id });
    const cfg = tab.hook.getBroadcastConfig();
    assert.equal(cfg.speed_preset, id);
    assert.equal(cfg.speed_limit_kbps, kbps, `tier ${id} speed_limit_kbps mismatch`);
    assert.equal(cfg.global_concurrency, conc, `tier ${id} global_concurrency mismatch`);
    assert.equal(cfg.sustain_bursts, sust, `tier ${id} sustain_bursts mismatch`);
    assert.equal(cfg.wheel_rounds_per_burst, wRounds, `tier ${id} wheel_rounds_per_burst mismatch`);
    assert.equal(cfg.wheel_interval_ms, wInt, `tier ${id} wheel_interval_ms mismatch`);
    assert.equal(cfg.field_interval_ms, fInt, `tier ${id} field_interval_ms mismatch`);
    assert.equal(cfg.loop_interval_secs, lInt, `tier ${id} loop_interval_secs mismatch`);
    assert.equal(cfg.country_dwell_ms, undefined, 'normalized config must not carry legacy country_dwell_ms');
  }

  // G2: Legacy persisted dwell-based config migrates cleanly to new speed tier
  const migratedGentle = tab.hook.normalizeBroadcastConfig({
    speed_preset: 'gentle',
    country_dwell_ms: 2200,
    global_concurrency: 1,
    sustain_bursts: 3,
    loop_interval_secs: 9,
  });
  assert.equal(migratedGentle.speed_preset, 'gentle');
  assert.equal(migratedGentle.speed_limit_kbps, 256);
  assert.equal(migratedGentle.sustain_bursts, 0);
  assert.equal(migratedGentle.loop_interval_secs, 9);

  // G3: Zero artificial per-country dwell on tiny payloads!
  // 10 countries x 4 KiB = 40 KiB at gentle (256 KB/s) -> must finish in < 300ms (NOT 10 x 2.2s = 22s!)
  await tab.hook.configureBroadcast({ speed_preset: 'gentle' });
  const tinyCodes = TARGETS_249.slice(0, 10).map(t => t.code);
  let tinyFinishedAt = 0;
  const tTinyStart = clock.perfMs;
  const tinyP = tab.hook.startRealBroadcast({
    title: '心经',
    contentKind: '佛典经文',
    bytes: new Uint8Array(Buffer.alloc(4096, 0x51)),
    targetCountries: tinyCodes,
    localLoopback: false,
    fieldEnergy: false,
    looping: false,
  }).then(r => {
    tinyFinishedAt = clock.perfMs;
    return r;
  });
  await clock.advance(500);
  const tinyRes = await tinyP;
  const tinyElapsedMs = tinyFinishedAt - tTinyStart;
  assert.equal(tinyRes.ok, true, 'tiny gentle broadcast must complete quickly with zero dwell');
  assert.equal(tinyRes.delivered_countries_count, 10);
  assert.ok(tinyElapsedMs <= 300, `10 countries x 4 KiB at 256 KB/s must finish without dwell sleep, took ${tinyElapsedMs}ms`);

  // G4: Strict byte-rate pacing on larger payload (4 countries x 512 KiB = 2 MiB at 512 KB/s -> ~4.0s)
  await tab.hook.configureBroadcast({ speed_limit_kbps: 512, global_concurrency: 4 });
  const fourCodes = TARGETS_249.slice(0, 4).map(t => t.code);
  const bigBuf = new Uint8Array(Buffer.alloc(512 * 1024, 0x52)); // 512 KiB (> 256 KiB small threshold)
  let pacedFinishedAt = 0;
  const tPacedStart = clock.perfMs;
  const pacedP = tab.hook.startRealBroadcast({
    title: 'pacing-2mb.bin',
    contentKind: '本机文件',
    bytes: bigBuf,
    targetCountries: fourCodes,
    localLoopback: false,
    fieldEnergy: false,
    looping: false,
  }).then(r => {
    pacedFinishedAt = clock.perfMs;
    return r;
  });
  // After 1.5s, 512 KB/s can have sent at most ~0.9 MiB -> MUST NOT be finished yet!
  await clock.advance(1_500);
  assert.equal(pacedFinishedAt, 0, '2 MiB at 512 KB/s must still be actively paced after 1.5s');
  // Advance to 4.5s -> should finish around 3.5s..4.25s!
  await clock.advance(3_500);
  const pacedRes = await pacedP;
  const pacedDurationMs = pacedFinishedAt - tPacedStart;
  assert.equal(pacedRes.ok, true, 'paced 2 MiB broadcast must complete cleanly');
  assert.equal(pacedRes.delivered_countries_count, 4);
  assert.ok(
    pacedDurationMs >= 3_200 && pacedDurationMs <= 4_400,
    `2 MiB at 512 KB/s expected ~3.75-4.0s, got ${pacedDurationMs}ms`,
  );

  // G5: Live hot speed-up mid-broadcast (start at 64 KB/s, switch to turbo不限速 at 500ms -> finishes immediately!)
  await tab.hook.configureBroadcast({ speed_limit_kbps: 64, global_concurrency: 2 });
  let hotFinishedAt = 0;
  const tHotStart = clock.perfMs;
  const hotP = tab.hook.startRealBroadcast({
    title: 'hot-switch.bin',
    contentKind: '本机文件',
    bytes: bigBuf,
    targetCountries: fourCodes,
    localLoopback: false,
    fieldEnergy: false,
    looping: false,
  }).then(r => {
    hotFinishedAt = clock.perfMs;
    return r;
  });
  await clock.advance(500);
  assert.equal(hotFinishedAt, 0, '2 MiB at 64 KB/s must not finish in 500ms');
  // Hot-switch to turbo (unlimited)!
  await tab.hook.configureBroadcast({ speed_preset: 'turbo' });
  await clock.advance(300);
  const hotRes = await hotP;
  const hotDurationMs = hotFinishedAt - tHotStart;
  assert.equal(hotRes.ok, true, 'hot-switched broadcast must succeed');
  assert.equal(hotRes.delivered_countries_count, 4);
  assert.ok(hotDurationMs <= 900, `hot-switching 64 KB/s -> turbo must wake pacer immediately, took ${hotDurationMs}ms`);

  // G6: Free speed UI sheet DOM verification (slider + numeric input + KB/s & MB/s + 不限速, NO dwell slider!)
  tab.hook.openBroadcastSettingsSheet(true);
  await clock.advance(20);
  const speedSlider = tab.counters.byId.get('cfg-inp-speed_limit_kbps');
  const speedNum = tab.counters.byId.get('cfg-num-speed');
  const kbBtn = tab.counters.byId.get('cfg-unit-kb');
  const mbBtn = tab.counters.byId.get('cfg-unit-mb');
  const unlimBtn = tab.counters.byId.get('cfg-speed-unlimited');
  const dwellSlider = tab.counters.byId.get('cfg-inp-country_dwell_ms');
  assert.ok(speedSlider, 'settings sheet must render speed_limit_kbps slider');
  assert.ok(speedNum, 'settings sheet must render free numeric speed input');
  assert.ok(kbBtn && mbBtn, 'settings sheet must render KB/s and MB/s unit buttons');
  assert.ok(unlimBtn, 'settings sheet must render 不限速 toggle button');
  assert.equal(dwellSlider, undefined, 'settings sheet must NOT render removed country_dwell_ms slider');

  // Simulate dragging speed slider to index 6 (256 KB/s)
  speedSlider.value = '6';
  speedSlider.trigger('change');
  assert.equal(tab.hook.getBroadcastConfig().speed_limit_kbps, 256, 'slider index 6 must set 256 KB/s');
  assert.equal(speedNum.value, '256');

  // Simulate user freely typing 3.5 MB/s into the numeric input!
  mbBtn.trigger('click');
  speedNum.value = '3.5';
  speedNum.trigger('change');
  const afterFree = tab.hook.getBroadcastConfig();
  assert.equal(afterFree.speed_preset, 'custom');
  assert.equal(afterFree.speed_limit_kbps, 3584, '3.5 MB/s must map to exact 3584 KB/s');
  assert.equal(tab.counters.byId.get('cfg-val-speed_limit_kbps').textContent, '3.5 MB/s');

  // Switch unit to KB/s -> numeric input converts to 3584 without changing speed_limit_kbps
  kbBtn.trigger('click');
  assert.equal(speedNum.value, '3584');

  // Toggle 不限速 button on, then off -> restores 3584 KB/s!
  unlimBtn.trigger('click');
  assert.equal(tab.hook.getBroadcastConfig().speed_limit_kbps, 0);
  assert.equal(tab.counters.byId.get('cfg-val-speed_limit_kbps').textContent, '不限速（全速）');
  unlimBtn.trigger('click');
  assert.equal(tab.hook.getBroadcastConfig().speed_limit_kbps, 3584);

  tab.hook.openBroadcastSettingsSheet(false);

  return {
    tiersVerified: expectedTiers.length,
    legacyMigratedSpeedKbps: migratedGentle.speed_limit_kbps,
    tinyGentleNoDwellMs: tinyElapsedMs,
    paced2MiBAt512KBpsMs: pacedDurationMs,
    hotSwitchFinishMs: hotDurationMs,
    freeCustomSpeedKbps: afterFree.speed_limit_kbps,
  };
}

// ---------------------------------------------------------------------------
// 11. Scenario H: Unlimited (> 100 MiB) Zero-Copy `host_staged` Placement + `attach_only`
// ---------------------------------------------------------------------------
async function runUnlimitedHostStagedAndAttachOnlyChecks() {
  const clock = new VirtualClock();
  const bridge = createHostBridgeSimulator();
  const totalBytes = 150 * 1024 * 1024; // 150 MiB (> old 100 MiB hard cap!)
  const payloadRef = 'host_file_ref_150mb';
  const expectedSha = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';
  const oneMbScratch = Buffer.alloc(1024 * 1024, 0x5A);
  bridge.stagedVirtual.set(payloadRef, {
    totalBytes,
    readSlice: (_off, len) => oneMbScratch.subarray(0, len),
  });

  const tab = await bootTabInstance(clock, {
    visible: true, focused: true, windowActive: true, occluded: false, powerMode: 'active',
  }, bridge);
  tab.hook.configureBroadcast({
    speed_preset: 'custom',
    speed_limit_kbps: 0,
    global_concurrency: 2,
    sustain_bursts: 0,
    wheel_rounds_per_burst: 1,
    wheel_interval_ms: 400,
  });

  // H1: `attach_only: true` places the 150 MiB host-staged MP3 into the Mini-App without launching yet.
  const attachP = tab.hook.invokeTool('fabushi_send_dharma', {
    _fabushi_files: [{
      file_name: '六字大明咒_150MB.mp3',
      mime_type: 'audio/mpeg',
      size_bytes: totalBytes,
      sha256: expectedSha,
      encoding: 'host_staged',
      host_staged_available: true,
      host_payload_ref: payloadRef,
      inline_content_available: false,
    }],
    attach_only: true,
  });
  await clock.advance(100);
  await clock.flushMicrotasks(20);
  const attachRes = await attachP;
  assert.equal(attachRes.ok, true, `attach_only must succeed: ${JSON.stringify(attachRes)}`);
  assert.equal(attachRes.attached, true, 'attach_only must report attached: true');
  assert.equal(attachRes.dispatched, false, 'attach_only must NOT start broadcast yet');
  assert.equal(attachRes.bytes_size, totalBytes, 'attach_only must preserve full 150 MiB size');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageBegin') || 0, 0, 'zero-copy attach_only must not call stageBegin');

  // H2: Direct broadcast immediately reuses the attached 150 MiB host_staged file zero-copy across ALL 249 countries!
  const sendP = tab.hook.invokeTool('fabushi_send_dharma', {
    target_country: 'ALL',
    local_loopback: false,
    field_energy: false,
    looping: false,
  });
  await clock.advance(6_000);
  await clock.flushMicrotasks(80);
  const sendRes = await sendP;
  assert.equal(sendRes.ok, true, `150 MiB host_staged broadcast must succeed: ${JSON.stringify(sendRes)}`);
  assert.equal(sendRes.dispatched, true);
  assert.equal(sendRes.delivered_countries_count, 249, `expected 249 countries delivered, got ${sendRes.delivered_countries_count}`);
  assert.equal(sendRes.global_bytes, 249 * totalBytes, `expected exact ${249 * totalBytes} bytes delivered, got ${sendRes.global_bytes}`);
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageBegin') || 0, 0, 'zero-copy preStagedPayloadRef must skip stageBegin');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stageChunk') || 0, 0, 'zero-copy preStagedPayloadRef must skip stageChunk');
  assert.equal(bridge.stats.callsByMethod.get('net.udp.stagePayload') || 0, 0, 'zero-copy preStagedPayloadRef must skip stagePayload');

  return {
    fileBytes: totalBytes,
    attachOnlyOk: attachRes.attached,
    deliveredCountries: sendRes.delivered_countries_count,
    globalBytes: sendRes.global_bytes,
    stageCalls: (bridge.stats.callsByMethod.get('net.udp.stageBegin') || 0) + (bridge.stats.callsByMethod.get('net.udp.stagePayload') || 0),
  };
}

// ---------------------------------------------------------------------------
// Run all benchmarks
// ---------------------------------------------------------------------------
const dual = await runDualTabBenchmark();
const canvas249 = await run249CountryCanvasBenchmark();
const resilience = await runResilienceChecks();
const webmcpBoot = await runWebMcpBootAndToolRegression();
const fullFileIntegrity = await runFullFileDeliveryAndIntegrityChecks();
const legacyAndCap = await runLegacyFallbackAndLoopbackCapChecks();
const bandwidthTiers = await runBandwidthTierAndFreeSpeedChecks();
const unlimitedHostStaged = await runUnlimitedHostStagedAndAttachOnlyChecks();

console.log('PASS scripts/test_fabushi_miniapp_perf.mjs');
console.log(JSON.stringify({ dualTab10s: dual, canvas249Steady: canvas249, stagingResilience: resilience, webmcpBoot, fullFileIntegrity, legacyAndCap, bandwidthTiers, unlimitedHostStaged }, null, 2));
