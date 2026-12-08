"use strict";

/**
 * Fabushi Chrome MV3 Service Worker (`fabushi-client-browser-v1`).
 *
 * Matches `crates/bot-browser/src/extension_protocol.rs` and `extension_loopback.rs`
 * byte-for-byte:
 * - Zero query-string tokens on WebSocket URIs
 * - Native Messaging discovery via `com.fabushi.extension_host` (+ manual loopback pairing)
 * - First-frame `auth_challenge` -> WebCrypto HMAC-SHA256 `auth_hello` -> `auth_ok`
 * - Strictly 12 safe atomic commands (`ExtBrowserCommand`; zero `eval_js`, zero `cookies`)
 * - 5+1 value-bound approvals (sensitive kinds strictly forbid `always`)
 * - Bidirectional `approval_sync_v1`, `policy_sync_v1`, and `emergency_stop_v1`
 */

const PROTOCOL_NAME = "fabushi-client-browser-v1";
const PROTOCOL_VERSION = 1;
const LOOPBACK_WS_PATH = "/v1/fabushi/ext";
const SERVER_WS_PATH = "/api/v1/fabushi/browser/bridge";
const NATIVE_HOST_NAME = "com.fabushi.extension_host";
const CLIENT_KIND = "extension";
const DEFAULT_HEARTBEAT_MS = 25000;
const DEFAULT_PRESENCE_TTL_MS = 75000;
const MAX_WIRE_FRAME_BYTES = 2 * 1024 * 1024;
const MAX_PRESENCE_URL_BYTES = 8192;
const MAX_PRESENCE_TABS = 256;
const DEFAULT_POLICY = "ask_on_new_site";
const KEEPALIVE_ALARM = "fabushi-bridge-keepalive";
const EXTENSION_CAPABILITIES = [
  "atomic_commands_v1",
  "approval_sync_v1",
  "policy_sync_v1",
  "emergency_stop_v1",
];
const SENSITIVE_APPROVAL_KINDS = new Set([
  "password",
  "payment",
  "sign_in",
  "download",
  "prompt_injection",
]);
const ALLOWED_OPS = new Set([
  "list_tabs",
  "health",
  "open",
  "navigate",
  "snapshot",
  "screenshot",
  "click",
  "type",
  "press",
  "scroll",
  "wait_for",
  "close_tab",
]);

const STORAGE_KEY_STATE = "fabushi_bridge_config_v1";
const textEncoder = new TextEncoder();

const runtime = {
  ws: null,
  status: "disconnected", // disconnected | connecting | authenticating | connected | stopped
  transportMode: "local", // local | remote
  wsUrl: null,
  hostId: null,
  sessionId: null,
  sessionSecret: null,
  bearerToken: null,
  deviceId: null,
  heartbeatMs: DEFAULT_HEARTBEAT_MS,
  presenceTtlMs: DEFAULT_PRESENCE_TTL_MS,
  heartbeatTimer: null,
  reconnectTimer: null,
  presenceDebounceTimer: null,
  reconnectAttempts: 0,
  lastError: null,
  lastConnectedAtMs: null,
  shareEnabled: false,
  policy: {
    default_policy: DEFAULT_POLICY,
    allowed_origins: [],
    blocked_origins: [],
    share_enabled: false,
    revision: 0,
  },
  controlledTabs: new Set(),
  inFlightCommands: new Map(), // requestId -> { abort: () => void, tabId }
  pendingApprovals: new Map(), // approvalId -> { record, resolve }
  lastSharedTabs: [],
};

// ---------------------------------------------------------------------------
// Crypto & Canonicalization Helpers (100% WebCrypto, zero external deps)
// ---------------------------------------------------------------------------

function bytesToLowerHex(bytes) {
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

async function hmacSha256Hex(secret, message) {
  const key = await crypto.subtle.importKey(
    "raw",
    textEncoder.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  const sig = await crypto.subtle.sign("HMAC", key, textEncoder.encode(message));
  return bytesToLowerHex(new Uint8Array(sig));
}

async function sha256Hex(message) {
  const digest = await crypto.subtle.digest("SHA-256", textEncoder.encode(message));
  return bytesToLowerHex(new Uint8Array(digest));
}

function randomId(prefix) {
  const buf = new Uint8Array(12);
  crypto.getRandomValues(buf);
  return `${prefix}-${bytesToLowerHex(buf)}`;
}

function canonicalOrigin(rawUrl) {
  try {
    const parsed = new URL(String(rawUrl || "").trim());
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return null;
    }
    return parsed.origin.toLowerCase();
  } catch {
    return null;
  }
}

function sanitizeShortText(raw, maxBytes) {
  const cleaned = String(raw || "")
    .replace(/[\u0000-\u001f\u007f]/g, " ")
    .trim();
  if (textEncoder.encode(cleaned).length <= maxBytes) {
    return cleaned;
  }
  let out = cleaned;
  while (out.length > 0 && textEncoder.encode(out).length > maxBytes) {
    out = out.slice(0, -1);
  }
  return out;
}

/**
 * Matches `extension_protocol::sanitize_presence_url`:
 * `http:`/`https:` only, strips username/password/query/fragment, rejects control chars, <= 8192 bytes.
 */
function sanitizePresenceUrl(raw) {
  const trimmed = String(raw || "").trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) {
    return null;
  }
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return null;
  }
  if ((parsed.protocol !== "http:" && parsed.protocol !== "https:") || !parsed.hostname) {
    return null;
  }
  parsed.username = "";
  parsed.password = "";
  parsed.search = "";
  parsed.hash = "";
  const full = parsed.toString();
  if (textEncoder.encode(full).length <= MAX_PRESENCE_URL_BYTES) {
    return full;
  }
  return sanitizeShortText(full, MAX_PRESENCE_URL_BYTES);
}

function isBlockedPrivateOrSpecialHost(hostname) {
  const host = String(hostname || "").trim().toLowerCase().replace(/^\[|\]$/g, "");
  if (!host) return true;
  if (
    host === "localhost" ||
    host.endsWith(".localhost") ||
    host.endsWith(".local") ||
    host === "0.0.0.0" ||
    host === "::" ||
    host === "::1" ||
    host.startsWith("fe80:") ||
    host.startsWith("fc") ||
    host.startsWith("fd") ||
    host.startsWith("::ffff:")
  ) {
    return true;
  }
  // Reject integer / octal / hex short-form IPv4 literals (e.g. 2130706433, 0x7f000001)
  if (/^(0x[0-9a-f]+|0[0-7]+|\d+)$/i.test(host)) {
    return true;
  }
  const ipv4Match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host);
  if (ipv4Match) {
    const octets = ipv4Match.slice(1).map((n) => Number(n));
    if (octets.some((n) => n < 0 || n > 255)) return true;
    const [a, b] = octets;
    if (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 100 && b >= 64 && b <= 127) || // CGNAT 100.64.0.0/10
      (a === 169 && b === 254) || // Link-local / cloud IMDS 169.254.169.254
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) ||
      a >= 224
    ) {
      return true;
    }
  }
  return false;
}

function validateNavigationUrl(rawUrl) {
  const trimmed = String(rawUrl || "").trim();
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, code: "restricted_url", message: `Invalid navigation URL: '${trimmed}'` };
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return {
      ok: false,
      code: "restricted_url",
      message: `Disallowed URL scheme '${parsed.protocol}' (only public http/https allowed)`,
    };
  }
  if (parsed.username || parsed.password) {
    return {
      ok: false,
      code: "restricted_url",
      message: "Credentials embedded in navigation URL are forbidden",
    };
  }
  if (isBlockedPrivateOrSpecialHost(parsed.hostname)) {
    return {
      ok: false,
      code: "ssrf_blocked",
      message: `Navigation to private/loopback/link-local host '${parsed.hostname}' is blocked`,
    };
  }
  const origin = parsed.origin.toLowerCase();
  if (originMatchesRules(origin, parsed.hostname.toLowerCase(), runtime.policy.blocked_origins)) {
    return {
      ok: false,
      code: "origin_blocked",
      message: `Origin '${origin}' is explicitly blocked by user policy`,
    };
  }
  return { ok: true, url: parsed.toString(), origin, host: parsed.hostname.toLowerCase() };
}

function originMatchesRules(origin, host, rules) {
  if (!Array.isArray(rules)) return false;
  for (const rawRule of rules) {
    const rule = String(rawRule || "").trim().toLowerCase();
    if (!rule) continue;
    if (rule === origin || rule === host) return true;
    if (rule.startsWith("*.")) {
      const base = rule.slice(2);
      if (host.length > base.length + 1 && host.endsWith(`.${base}`)) {
        return true;
      }
    }
  }
  return false;
}

function validateLoopbackWsUrl(rawUrl) {
  let parsed;
  try {
    parsed = new URL(String(rawUrl || "").trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "ws:") return null;
  if (parsed.hostname !== "127.0.0.1") return null;
  if (parsed.pathname !== LOOPBACK_WS_PATH) return null;
  if (parsed.search || parsed.hash || parsed.username || parsed.password) return null;
  const port = Number(parsed.port);
  if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
  return `ws://127.0.0.1:${port}${LOOPBACK_WS_PATH}`;
}

function validateRemoteWsUrl(rawUrl) {
  let parsed;
  try {
    parsed = new URL(String(rawUrl || "").trim());
  } catch {
    return null;
  }
  if (parsed.protocol !== "wss:" && parsed.protocol !== "ws:") return null;
  if (parsed.protocol === "ws:" && parsed.hostname !== "127.0.0.1" && parsed.hostname !== "localhost") {
    return null;
  }
  if (parsed.search || parsed.hash || parsed.username || parsed.password) return null;
  if (!parsed.pathname || parsed.pathname === "/") {
    parsed.pathname = SERVER_WS_PATH;
  }
  if (parsed.pathname !== SERVER_WS_PATH) return null;
  return parsed.toString();
}

async function computeApprovalArgsHash(kind, origin, command) {
  const canonical = canonicalOrigin(origin) || String(origin || "").trim().toLowerCase();
  const cmdJson = command ? JSON.stringify(command) : "";
  return sha256Hex(`${kind}\x1f${canonical}\x1f${cmdJson}`);
}

// ---------------------------------------------------------------------------
// Persistent Configuration Storage
// ---------------------------------------------------------------------------

async function loadPersistedState() {
  const stored = await chrome.storage.local.get(STORAGE_KEY_STATE);
  const cfg = stored[STORAGE_KEY_STATE] || {};
  if (!cfg.deviceId) {
    cfg.deviceId = randomId("chrome-dev");
    await chrome.storage.local.set({ [STORAGE_KEY_STATE]: cfg });
  }
  runtime.deviceId = cfg.deviceId;
  runtime.shareEnabled = Boolean(cfg.shareEnabled);
  runtime.policy = {
    default_policy: cfg.policy?.default_policy || DEFAULT_POLICY,
    allowed_origins: Array.isArray(cfg.policy?.allowed_origins) ? cfg.policy.allowed_origins : [],
    blocked_origins: Array.isArray(cfg.policy?.blocked_origins) ? cfg.policy.blocked_origins : [],
    share_enabled: runtime.shareEnabled,
    revision: Number(cfg.policy?.revision || 0),
  };
  if (cfg.manualPairing) {
    runtime.transportMode = cfg.manualPairing.mode || "local";
    runtime.wsUrl = cfg.manualPairing.wsUrl || null;
    runtime.sessionSecret = cfg.manualPairing.sessionSecret || null;
    runtime.bearerToken = cfg.manualPairing.bearerToken || null;
    runtime.hostId = cfg.manualPairing.hostId || null;
  }
  return cfg;
}

async function persistStatePatch(patch) {
  const stored = await chrome.storage.local.get(STORAGE_KEY_STATE);
  const next = { ...(stored[STORAGE_KEY_STATE] || {}), ...patch };
  await chrome.storage.local.set({ [STORAGE_KEY_STATE]: next });
  return next;
}

// ---------------------------------------------------------------------------
// Native Messaging Discovery (`com.fabushi.extension_host`)
// ---------------------------------------------------------------------------

async function discoverViaNativeHost() {
  if (!chrome.runtime.sendNativeMessage) {
    return { ok: false, error: "native_messaging_unavailable" };
  }
  try {
    const resp = await chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, {
      type: "get_bridge_config",
    });
    if (!resp || resp.ok !== true) {
      return {
        ok: false,
        error: resp?.error || "bridge_unavailable",
        message: resp?.message || "Fabushi Desktop local bridge is not running",
      };
    }
    const candidateUrl = resp.ws_url || (resp.port ? `ws://127.0.0.1:${resp.port}${LOOPBACK_WS_PATH}` : "");
    const safeUrl = validateLoopbackWsUrl(candidateUrl);
    if (!safeUrl || !resp.session_secret) {
      return {
        ok: false,
        error: "invalid_discovery",
        message: "Native host returned invalid loopback ws_url or missing session_secret",
      };
    }
    runtime.transportMode = "local";
    runtime.wsUrl = safeUrl;
    runtime.hostId = resp.host_id || "fabushi-desktop";
    runtime.sessionSecret = String(resp.session_secret);
    runtime.bearerToken = null;
    return { ok: true, wsUrl: safeUrl, hostId: runtime.hostId };
  } catch (err) {
    return {
      ok: false,
      error: "native_host_error",
      message: err?.message || String(err),
    };
  }
}

// ---------------------------------------------------------------------------
// Wire Transport (`fabushi-client-browser-v1`, zero query tokens)
// ---------------------------------------------------------------------------

function sendWireFrame(frame) {
  if (!runtime.ws || runtime.ws.readyState !== WebSocket.OPEN) {
    return false;
  }
  const encoded = JSON.stringify(frame);
  if (textEncoder.encode(encoded).length > MAX_WIRE_FRAME_BYTES) {
    console.warn("[fabushi-ext] Refusing to send oversized wire frame > 2 MiB");
    return false;
  }
  runtime.ws.send(encoded);
  return true;
}

function clearTimers() {
  if (runtime.heartbeatTimer) {
    clearInterval(runtime.heartbeatTimer);
    runtime.heartbeatTimer = null;
  }
  if (runtime.reconnectTimer) {
    clearTimeout(runtime.reconnectTimer);
    runtime.reconnectTimer = null;
  }
}

function disconnectSocket(nextStatus = "disconnected") {
  clearTimers();
  if (runtime.ws) {
    try {
      runtime.ws.onopen = null;
      runtime.ws.onmessage = null;
      runtime.ws.onerror = null;
      runtime.ws.onclose = null;
      runtime.ws.close(1000, "client_disconnect");
    } catch {
      // ignore close errors
    }
    runtime.ws = null;
  }
  runtime.sessionId = null;
  runtime.status = nextStatus;
  broadcastPopupState();
}

function scheduleReconnect() {
  if (runtime.status === "stopped") return;
  if (runtime.reconnectTimer) return;
  const delayMs = Math.min(30000, 1500 * Math.pow(2, Math.min(runtime.reconnectAttempts, 5)));
  runtime.reconnectAttempts += 1;
  runtime.reconnectTimer = setTimeout(() => {
    runtime.reconnectTimer = null;
    connectBridge({ tryNativeFirst: true }).catch(() => {});
  }, delayMs);
}

async function connectBridge({ tryNativeFirst = true } = {}) {
  await loadPersistedState();
  if (runtime.ws && (runtime.ws.readyState === WebSocket.OPEN || runtime.ws.readyState === WebSocket.CONNECTING)) {
    return { ok: true, status: runtime.status };
  }

  runtime.lastError = null;
  if (tryNativeFirst) {
    const discovered = await discoverViaNativeHost();
    if (!discovered.ok && !runtime.wsUrl) {
      runtime.status = "disconnected";
      runtime.lastError = discovered.message || discovered.error;
      broadcastPopupState();
      return { ok: false, error: runtime.lastError };
    }
  }

  const targetUrl =
    runtime.transportMode === "remote"
      ? validateRemoteWsUrl(runtime.wsUrl)
      : validateLoopbackWsUrl(runtime.wsUrl);
  if (!targetUrl) {
    runtime.status = "disconnected";
    runtime.lastError = "No valid Fabushi WebSocket endpoint configured (expected ws://127.0.0.1:<port>/v1/fabushi/ext)";
    broadcastPopupState();
    return { ok: false, error: runtime.lastError };
  }

  if (runtime.transportMode === "local" && !runtime.sessionSecret) {
    runtime.status = "disconnected";
    runtime.lastError = "Missing local loopback session_secret; reconnect Native Host or enter pairing secret";
    broadcastPopupState();
    return { ok: false, error: runtime.lastError };
  }
  if (runtime.transportMode === "remote" && !runtime.bearerToken) {
    runtime.status = "disconnected";
    runtime.lastError = "Missing Bearer token for remote Fabushi server relay";
    broadcastPopupState();
    return { ok: false, error: runtime.lastError };
  }

  runtime.status = "connecting";
  broadcastPopupState();

  const ws = new WebSocket(targetUrl);
  runtime.ws = ws;

  ws.onopen = () => {
    runtime.status = "authenticating";
    broadcastPopupState();
  };

  ws.onmessage = (event) => {
    if (typeof event.data !== "string") return;
    if (textEncoder.encode(event.data).length > MAX_WIRE_FRAME_BYTES) {
      runtime.lastError = "Received oversized frame > 2 MiB";
      disconnectSocket("disconnected");
      return;
    }
    let frame;
    try {
      frame = JSON.parse(event.data);
    } catch {
      return;
    }
    handleIncomingFrame(frame).catch((err) => {
      console.error("[fabushi-ext] Frame handler error:", err);
    });
  };

  ws.onerror = () => {
    runtime.lastError = "WebSocket transport error connecting to Fabushi host";
    broadcastPopupState();
  };

  ws.onclose = () => {
    const wasStopped = runtime.status === "stopped";
    clearTimers();
    runtime.ws = null;
    runtime.sessionId = null;
    runtime.status = wasStopped ? "stopped" : "disconnected";
    broadcastPopupState();
    if (!wasStopped) {
      scheduleReconnect();
    }
  };

  return { ok: true, status: runtime.status };
}

async function handleIncomingFrame(frame) {
  if (!frame || typeof frame.type !== "string") return;

  switch (frame.type) {
    case "auth_challenge": {
      if (frame.protocol_version !== PROTOCOL_VERSION) {
        runtime.lastError = `Unsupported host protocol_version: ${frame.protocol_version}`;
        disconnectSocket("disconnected");
        return;
      }
      const extensionId = chrome.runtime.id;
      const extensionVersion = chrome.runtime.getManifest().version || "2.20.0";
      const deviceId = runtime.deviceId || randomId("chrome-dev");
      let auth;
      if (runtime.transportMode === "remote") {
        auth = { kind: "bearer", token: runtime.bearerToken };
      } else {
        const mac = await hmacSha256Hex(
          runtime.sessionSecret,
          `${frame.nonce}:${extensionId}:${deviceId}`
        );
        auth = { kind: "hmac_sha256", mac };
      }
      runtime.hostId = frame.host_id || runtime.hostId;
      sendWireFrame({
        type: "auth_hello",
        extension_id: extensionId,
        extension_version: extensionVersion,
        device_id: deviceId,
        protocol_version: PROTOCOL_VERSION,
        capabilities: EXTENSION_CAPABILITIES,
        client_kind: CLIENT_KIND,
        auth,
      });
      return;
    }
    case "auth_ok": {
      runtime.status = "connected";
      runtime.sessionId = frame.session_id;
      runtime.heartbeatMs = Number(frame.heartbeat_ms) || DEFAULT_HEARTBEAT_MS;
      runtime.presenceTtlMs = Number(frame.presence_ttl_ms) || DEFAULT_PRESENCE_TTL_MS;
      runtime.reconnectAttempts = 0;
      runtime.lastError = null;
      runtime.lastConnectedAtMs = Date.now();
      startHeartbeatAndAlarms();
      await pushSanitizedPresence();
      broadcastPopupState();
      return;
    }
    case "auth_error": {
      runtime.lastError = `${frame.code || "auth_error"}: ${frame.message || "Authentication rejected"}`;
      disconnectSocket("disconnected");
      return;
    }
    case "ping": {
      sendWireFrame({ type: "pong", timestamp_ms: Number(frame.timestamp_ms) || Date.now() });
      return;
    }
    case "pong": {
      return;
    }
    case "policy_sync": {
      const nextPolicy = {
        default_policy: frame.default_policy || DEFAULT_POLICY,
        allowed_origins: Array.isArray(frame.allowed_origins) ? frame.allowed_origins : [],
        blocked_origins: Array.isArray(frame.blocked_origins) ? frame.blocked_origins : [],
        share_enabled:
          typeof frame.share_enabled === "boolean" ? frame.share_enabled : runtime.shareEnabled,
        revision: Number(frame.revision || runtime.policy.revision),
      };
      runtime.policy = nextPolicy;
      if (typeof frame.share_enabled === "boolean") {
        runtime.shareEnabled = frame.share_enabled;
      }
      await persistStatePatch({ policy: runtime.policy, shareEnabled: runtime.shareEnabled });
      await pushSanitizedPresence();
      broadcastPopupState();
      return;
    }
    case "approval_resolved": {
      resolveLocalApproval(
        frame.approval_id,
        frame.decision,
        frame.args_hash || null,
        frame.resolved_by || "desktop_host",
        frame.note || null,
        false
      );
      return;
    }
    case "emergency_stop": {
      await triggerEmergencyStop(
        frame.reason || "Emergency stop initiated by Fabushi host",
        frame.initiated_by || "host",
        false
      );
      return;
    }
    case "command": {
      await handleCommandFrame(frame);
      return;
    }
    default:
      return;
  }
}

function startHeartbeatAndAlarms() {
  if (runtime.heartbeatTimer) {
    clearInterval(runtime.heartbeatTimer);
  }
  const intervalMs = Math.max(5000, Math.min(runtime.heartbeatMs, 45000));
  runtime.heartbeatTimer = setInterval(() => {
    if (runtime.status === "connected") {
      sendWireFrame({ type: "ping", timestamp_ms: Date.now() });
      pushSanitizedPresence().catch(() => {});
    }
  }, intervalMs);

  if (chrome.alarms) {
    chrome.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.4 });
  }
}

// ---------------------------------------------------------------------------
// Sanitized Tab Presence Reporting
// ---------------------------------------------------------------------------

async function collectSanitizedTabs() {
  if (!runtime.shareEnabled) {
    return { tabs: [], activeTabId: null };
  }
  const rawTabs = await chrome.tabs.query({});
  const sanitized = [];
  let activeTabId = null;
  for (const tab of rawTabs) {
    if (sanitized.length >= MAX_PRESENCE_TABS) break;
    if (typeof tab.id !== "number") continue;
    const cleanUrl = sanitizePresenceUrl(tab.url || tab.pendingUrl || "");
    if (!cleanUrl) continue;
    if (tab.active && activeTabId === null) {
      activeTabId = tab.id;
    }
    sanitized.push({
      tab_id: tab.id,
      window_id: typeof tab.windowId === "number" ? tab.windowId : undefined,
      url: cleanUrl,
      title: sanitizeShortText(tab.title || "", 512),
      active: Boolean(tab.active),
      pinned: Boolean(tab.pinned),
      incognito: Boolean(tab.incognito),
      group_id: typeof tab.groupId === "number" ? tab.groupId : undefined,
    });
  }
  return { tabs: sanitized, activeTabId };
}

async function pushSanitizedPresence() {
  const { tabs, activeTabId } = await collectSanitizedTabs();
  runtime.lastSharedTabs = tabs;
  if (runtime.status === "connected") {
    sendWireFrame({
      type: "presence",
      share_enabled: runtime.shareEnabled,
      tabs,
      active_tab_id: activeTabId,
      timestamp_ms: Date.now(),
    });
  }
  broadcastPopupState();
}

function schedulePresenceRefresh() {
  if (runtime.presenceDebounceTimer) {
    clearTimeout(runtime.presenceDebounceTimer);
  }
  runtime.presenceDebounceTimer = setTimeout(() => {
    runtime.presenceDebounceTimer = null;
    pushSanitizedPresence().catch(() => {});
  }, 250);
}

// ---------------------------------------------------------------------------
// 5+1 Value-Bound Approval Engine (`approval_sync_v1`)
// ---------------------------------------------------------------------------

async function requestApproval({ kind, origin, host, tabId, summary, command, requestId }) {
  if (kind === "site") {
    if (originMatchesRules(origin, host, runtime.policy.blocked_origins)) {
      return { decision: "deny", reason: "Origin is explicitly blocked by policy" };
    }
    if (
      runtime.policy.default_policy !== "ask_on_new_site" ||
      originMatchesRules(origin, host, runtime.policy.allowed_origins)
    ) {
      return { decision: "once", reason: "pre_approved" };
    }
  }

  const approvalId = randomId("appr");
  const argsHash = await computeApprovalArgsHash(kind, origin, command);
  const nowMs = Date.now();
  const expiresAtMs = nowMs + 90000;

  const record = {
    approval_id: approvalId,
    kind,
    origin,
    host,
    tab_id: typeof tabId === "number" ? tabId : null,
    summary: sanitizeShortText(summary, 240),
    args_hash: argsHash,
    request_id: requestId || null,
    created_at_ms: nowMs,
    expires_at_ms: expiresAtMs,
    allows_always: !SENSITIVE_APPROVAL_KINDS.has(kind),
  };

  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      if (runtime.pendingApprovals.has(approvalId)) {
        runtime.pendingApprovals.delete(approvalId);
        broadcastPopupState();
        resolve({ decision: "deny", reason: "Approval request timed out" });
      }
    }, 90000);

    runtime.pendingApprovals.set(approvalId, {
      record,
      resolve: (outcome) => {
        clearTimeout(timer);
        resolve(outcome);
      },
    });

    sendWireFrame({
      type: "approval_requested",
      approval_id: approvalId,
      kind,
      origin,
      host,
      tab_id: record.tab_id ?? undefined,
      summary: record.summary,
      args_hash: argsHash,
      request_id: requestId || undefined,
      created_at_ms: nowMs,
      expires_at_ms: expiresAtMs,
    });

    broadcastPopupState();
  });
}

function resolveLocalApproval(approvalId, decision, argsHash, resolvedBy, note, notifyHost) {
  const entry = runtime.pendingApprovals.get(approvalId);
  if (!entry) return { ok: false, error: "approval_not_found" };

  if (decision === "always" && SENSITIVE_APPROVAL_KINDS.has(entry.record.kind)) {
    return {
      ok: false,
      error: `Decision 'always' is strictly forbidden for sensitive kind '${entry.record.kind}'`,
    };
  }
  if (argsHash && entry.record.args_hash && argsHash !== entry.record.args_hash) {
    return { ok: false, error: "Approval args_hash mismatch" };
  }

  runtime.pendingApprovals.delete(approvalId);

  if (decision === "always" && entry.record.kind === "site") {
    if (!runtime.policy.allowed_origins.includes(entry.record.origin)) {
      runtime.policy.allowed_origins.push(entry.record.origin);
      runtime.policy.revision += 1;
      persistStatePatch({ policy: runtime.policy }).catch(() => {});
    }
  }

  if (notifyHost) {
    sendWireFrame({
      type: "approval_resolved",
      approval_id: approvalId,
      decision,
      args_hash: entry.record.args_hash,
      resolved_by: resolvedBy || "chrome_extension_popup",
      note: note || undefined,
      resolved_at_ms: Date.now(),
    });
  }

  entry.resolve({ decision, reason: note || (decision === "deny" ? "Denied by user" : "Approved") });
  broadcastPopupState();
  return { ok: true };
}

// ---------------------------------------------------------------------------
// Emergency Stop (`emergency_stop_v1`)
// ---------------------------------------------------------------------------

async function triggerEmergencyStop(reason, initiatedBy, notifyHost) {
  const stopReason = sanitizeShortText(reason || "Emergency stop triggered by user", 256);

  // 1. Disable tab sharing immediately
  runtime.shareEnabled = false;
  runtime.policy.share_enabled = false;
  await persistStatePatch({ shareEnabled: false, policy: runtime.policy });

  // 2. Deny all pending approvals
  for (const [id, entry] of runtime.pendingApprovals.entries()) {
    runtime.pendingApprovals.delete(id);
    entry.resolve({ decision: "deny", reason: stopReason });
  }

  // 3. Abort all in-flight commands
  for (const [reqId, inflight] of runtime.inFlightCommands.entries()) {
    runtime.inFlightCommands.delete(reqId);
    try {
      inflight.abort(stopReason);
    } catch {
      // ignore
    }
  }

  // 4. Clear visual agent indicator bars across all controlled tabs
  const tabsToClear = Array.from(runtime.controlledTabs);
  runtime.controlledTabs.clear();
  for (const tabId of tabsToClear) {
    chrome.tabs.sendMessage(tabId, { type: "fabushi:hide_indicator" }).catch(() => {});
  }

  // 5. Notify host + clear presence
  if (notifyHost && runtime.status === "connected") {
    sendWireFrame({
      type: "emergency_stop",
      reason: stopReason,
      initiated_by: initiatedBy || "chrome_extension_popup",
      timestamp_ms: Date.now(),
    });
    sendWireFrame({
      type: "presence",
      share_enabled: false,
      tabs: [],
      active_tab_id: null,
      timestamp_ms: Date.now(),
    });
  }

  runtime.lastSharedTabs = [];
  runtime.lastError = stopReason;
  broadcastPopupState();
  return { ok: true, reason: stopReason };
}

// ---------------------------------------------------------------------------
// Content Script Bridge & Tab Helpers
// ---------------------------------------------------------------------------

async function ensureContentScript(tabId) {
  try {
    const pong = await chrome.tabs.sendMessage(tabId, { type: "fabushi:ping" });
    if (pong && pong.ok) return;
  } catch {
    // Inject on-demand via chrome.scripting (zero global <all_urls> content_scripts)
  }
  await chrome.scripting.executeScript({
    target: { tabId },
    files: ["content.js"],
  });
}

async function tabFactsFromTab(tab) {
  const sanitizedUrl = sanitizePresenceUrl(tab?.url || "") || "";
  const origin = canonicalOrigin(sanitizedUrl);
  return {
    true_origin: origin || undefined,
    sanitized_url: sanitizedUrl,
    title: sanitizeShortText(tab?.title || "", 512),
  };
}

async function getValidatedSharedTab(tabId) {
  let tab;
  try {
    tab = await chrome.tabs.get(tabId);
  } catch {
    return { ok: false, code: "tab_not_found", message: `Tab ${tabId} does not exist` };
  }
  const cleanUrl = sanitizePresenceUrl(tab.url || tab.pendingUrl || "");
  if (!cleanUrl) {
    return {
      ok: false,
      code: "restricted_url",
      message: `Tab ${tabId} is on a restricted or non-HTTP(S) URL`,
      tab,
    };
  }
  const parsed = new URL(cleanUrl);
  if (originMatchesRules(parsed.origin.toLowerCase(), parsed.hostname.toLowerCase(), runtime.policy.blocked_origins)) {
    return {
      ok: false,
      code: "origin_blocked",
      message: `Origin '${parsed.origin}' is blocked by user policy`,
      tab,
    };
  }
  return { ok: true, tab, cleanUrl, origin: parsed.origin.toLowerCase(), host: parsed.hostname.toLowerCase() };
}

function waitForTabComplete(tabId, timeoutMs = 15000) {
  return new Promise((resolve) => {
    let settled = false;
    const finish = () => {
      if (settled) return;
      settled = true;
      chrome.tabs.onUpdated.removeListener(onUpdated);
      clearTimeout(timer);
      resolve();
    };
    const onUpdated = (updatedId, changeInfo) => {
      if (updatedId === tabId && changeInfo.status === "complete") {
        finish();
      }
    };
    const timer = setTimeout(finish, timeoutMs);
    chrome.tabs.onUpdated.addListener(onUpdated);
  });
}

// ---------------------------------------------------------------------------
// Strictly 12 Atomic ExtBrowserCommands Execution
// ---------------------------------------------------------------------------

async function handleCommandFrame(frame) {
  const requestId = String(frame.request_id || "");
  const command = frame.command;
  if (!requestId || !command || typeof command.op !== "string") {
    return;
  }

  let aborted = false;
  let abortReason = null;
  runtime.inFlightCommands.set(requestId, {
    tabId: command.tab_id ?? null,
    abort: (reason) => {
      aborted = true;
      abortReason = reason;
    },
  });

  const sendResult = (ok, { data = null, error_code = null, error_message = null, facts = {} } = {}) => {
    runtime.inFlightCommands.delete(requestId);
    const out = {
      type: "result",
      request_id: requestId,
      ok,
      facts: {
        sanitized_url: facts.sanitized_url || "",
        title: facts.title || "",
        ...(facts.true_origin ? { true_origin: facts.true_origin } : {}),
        ...(facts.dialog_blocked ? { dialog_blocked: facts.dialog_blocked } : {}),
        ...(facts.user_denied ? { user_denied: facts.user_denied } : {}),
        ...(Array.isArray(facts.downloads) && facts.downloads.length ? { downloads: facts.downloads } : {}),
        ...(facts.injection_detected ? { injection_detected: facts.injection_detected } : {}),
      },
    };
    if (data !== null) out.data = data;
    if (error_code) out.error_code = error_code;
    if (error_message) out.error_message = error_message;
    sendWireFrame(out);
  };

  try {
    if (!ALLOWED_OPS.has(command.op)) {
      sendResult(false, {
        error_code: "unsupported",
        error_message: `Command '${command.op}' is outside the 12-op fabushi-client-browser-v1 boundary`,
      });
      return;
    }

    if (command.op === "health") {
      const [activeTab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const facts = activeTab ? await tabFactsFromTab(activeTab) : {};
      sendResult(true, {
        data: {
          ok: true,
          protocol: PROTOCOL_NAME,
          protocol_version: PROTOCOL_VERSION,
          share_enabled: runtime.shareEnabled,
          controlled_tab_count: runtime.controlledTabs.size,
        },
        facts,
      });
      return;
    }

    if (!runtime.shareEnabled) {
      sendResult(false, {
        error_code: "sharing_disabled",
        error_message: "Tab sharing is disabled in the Fabushi Chrome extension popup",
      });
      return;
    }

    if (command.op === "list_tabs") {
      const { tabs, activeTabId } = await collectSanitizedTabs();
      sendResult(true, { data: { tabs, active_tab_id: activeTabId } });
      return;
    }

    if (command.op === "open") {
      const check = validateNavigationUrl(command.url);
      if (!check.ok) {
        sendResult(false, { error_code: check.code, error_message: check.message });
        return;
      }
      const approval = await requestApproval({
        kind: "site",
        origin: check.origin,
        host: check.host,
        tabId: null,
        summary: `Open new Chrome tab at ${check.origin}`,
        command,
        requestId,
      });
      if (aborted) {
        sendResult(false, { error_code: "emergency_stop", error_message: abortReason || "Emergency stop" });
        return;
      }
      if (approval.decision === "deny") {
        sendResult(false, {
          error_code: "user_denied",
          error_message: approval.reason || "User denied opening site",
          facts: {
            true_origin: check.origin,
            sanitized_url: sanitizePresenceUrl(check.url) || "",
            user_denied: { kind: "site", origin: check.origin, host: check.host, reason: approval.reason },
          },
        });
        return;
      }
      const created = await chrome.tabs.create({ url: check.url, active: false });
      await waitForTabComplete(created.id, 10000);
      const refreshed = await chrome.tabs.get(created.id).catch(() => created);
      runtime.controlledTabs.add(created.id);
      schedulePresenceRefresh();
      sendResult(true, {
        data: { tab_id: created.id },
        facts: await tabFactsFromTab(refreshed),
      });
      return;
    }

    const tabId = Number(command.tab_id);
    if (!Number.isInteger(tabId) || tabId < 0) {
      sendResult(false, { error_code: "invalid_tab", error_message: "Missing or invalid tab_id" });
      return;
    }

    if (command.op === "close_tab") {
      const tabCheck = await getValidatedSharedTab(tabId);
      const facts = tabCheck.tab ? await tabFactsFromTab(tabCheck.tab) : {};
      await chrome.tabs.remove(tabId);
      runtime.controlledTabs.delete(tabId);
      schedulePresenceRefresh();
      sendResult(true, { data: { closed_tab_id: tabId }, facts });
      return;
    }

    if (command.op === "navigate") {
      if (command.url) {
        const check = validateNavigationUrl(command.url);
        if (!check.ok) {
          sendResult(false, { error_code: check.code, error_message: check.message });
          return;
        }
        const approval = await requestApproval({
          kind: "site",
          origin: check.origin,
          host: check.host,
          tabId,
          summary: `Navigate tab #${tabId} to ${check.origin}`,
          command,
          requestId,
        });
        if (aborted) {
          sendResult(false, { error_code: "emergency_stop", error_message: abortReason || "Emergency stop" });
          return;
        }
        if (approval.decision === "deny") {
          sendResult(false, {
            error_code: "user_denied",
            error_message: approval.reason || "User denied navigation",
            facts: {
              true_origin: check.origin,
              sanitized_url: sanitizePresenceUrl(check.url) || "",
              user_denied: { kind: "site", origin: check.origin, host: check.host, reason: approval.reason },
            },
          });
          return;
        }
        await chrome.tabs.update(tabId, { url: check.url });
      } else if (command.direction === "back") {
        await chrome.tabs.goBack(tabId);
      } else if (command.direction === "forward") {
        await chrome.tabs.goForward(tabId);
      } else if (command.direction === "reload") {
        await chrome.tabs.reload(tabId);
      } else {
        sendResult(false, { error_code: "invalid_params", error_message: "navigate requires url or direction" });
        return;
      }
      await waitForTabComplete(tabId, 12000);
      const updated = await chrome.tabs.get(tabId);
      runtime.controlledTabs.add(tabId);
      schedulePresenceRefresh();
      sendResult(true, {
        data: { tab_id: tabId },
        facts: await tabFactsFromTab(updated),
      });
      return;
    }

    // All remaining ops operate on an existing shared tab
    const tabCheck = await getValidatedSharedTab(tabId);
    if (!tabCheck.ok) {
      sendResult(false, {
        error_code: tabCheck.code,
        error_message: tabCheck.message,
        facts: tabCheck.tab ? await tabFactsFromTab(tabCheck.tab) : {},
      });
      return;
    }

    const siteApproval = await requestApproval({
      kind: "site",
      origin: tabCheck.origin,
      host: tabCheck.host,
      tabId,
      summary: `Allow Fabushi to run '${command.op}' on ${tabCheck.origin}`,
      command,
      requestId,
    });
    if (aborted) {
      sendResult(false, { error_code: "emergency_stop", error_message: abortReason || "Emergency stop" });
      return;
    }
    if (siteApproval.decision === "deny") {
      sendResult(false, {
        error_code: "user_denied",
        error_message: siteApproval.reason || "User denied tab interaction",
        facts: {
          ...(await tabFactsFromTab(tabCheck.tab)),
          user_denied: {
            kind: "site",
            origin: tabCheck.origin,
            host: tabCheck.host,
            reason: siteApproval.reason,
          },
        },
      });
      return;
    }

    if (command.op === "screenshot") {
      const targetTab = tabCheck.tab;
      if (!targetTab.active) {
        await chrome.tabs.update(tabId, { active: true });
      }
      const dataUrl = await chrome.tabs.captureVisibleTab(targetTab.windowId, { format: "png" });
      const pngBase64 = dataUrl.replace(/^data:image\/png;base64,/, "");
      sendResult(true, {
        data: { png_base64: pngBase64, full_page: Boolean(command.full_page) },
        facts: await tabFactsFromTab(targetTab),
      });
      return;
    }

    // Content-script atomic commands: snapshot, click, type, press, scroll, wait_for
    await ensureContentScript(tabId);
    runtime.controlledTabs.add(tabId);

    const contentResp = await chrome.tabs.sendMessage(tabId, {
      type: "fabushi:exec",
      command,
    });
    if (aborted) {
      sendResult(false, { error_code: "emergency_stop", error_message: abortReason || "Emergency stop" });
      return;
    }

    const refreshedTab = await chrome.tabs.get(tabId).catch(() => tabCheck.tab);
    const facts = await tabFactsFromTab(refreshedTab);
    if (contentResp?.injection_detected) {
      facts.injection_detected = contentResp.injection_detected;
    }
    if (contentResp?.user_denied) {
      facts.user_denied = {
        ...contentResp.user_denied,
        origin: tabCheck.origin,
        host: tabCheck.host,
      };
    }

    if (!contentResp || contentResp.ok !== true) {
      sendResult(false, {
        error_code: contentResp?.error_code || "extension_error",
        error_message: contentResp?.error_message || `Content command '${command.op}' failed`,
        facts,
      });
      return;
    }

    sendResult(true, {
      data: contentResp.data ?? {},
      facts,
    });
  } catch (err) {
    sendResult(false, {
      error_code: aborted ? "emergency_stop" : "extension_error",
      error_message: err?.message || String(err),
    });
  }
}

// ---------------------------------------------------------------------------
// Popup & Content Script Message Surface
// ---------------------------------------------------------------------------

function buildPopupStateSnapshot() {
  return {
    status: runtime.status,
    transportMode: runtime.transportMode,
    wsUrl: runtime.wsUrl,
    hostId: runtime.hostId,
    sessionId: runtime.sessionId,
    shareEnabled: runtime.shareEnabled,
    hasSecret: Boolean(runtime.sessionSecret || runtime.bearerToken),
    lastError: runtime.lastError,
    lastConnectedAtMs: runtime.lastConnectedAtMs,
    policy: runtime.policy,
    sharedTabs: runtime.lastSharedTabs.slice(0, 20),
    sharedTabCount: runtime.lastSharedTabs.length,
    controlledTabCount: runtime.controlledTabs.size,
    pendingApprovals: Array.from(runtime.pendingApprovals.values()).map((e) => e.record),
  };
}

function broadcastPopupState() {
  chrome.runtime
    .sendMessage({ type: "fabushi:state_updated", state: buildPopupStateSnapshot() })
    .catch(() => {});
}

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (!message || typeof message.type !== "string") return false;

  (async () => {
    switch (message.type) {
      case "popup:get_state": {
        await loadPersistedState();
        if (runtime.shareEnabled && runtime.lastSharedTabs.length === 0) {
          const { tabs } = await collectSanitizedTabs();
          runtime.lastSharedTabs = tabs;
        }
        sendResponse({ ok: true, state: buildPopupStateSnapshot() });
        return;
      }
      case "popup:toggle_share": {
        runtime.shareEnabled = Boolean(message.enabled);
        runtime.policy.share_enabled = runtime.shareEnabled;
        await persistStatePatch({ shareEnabled: runtime.shareEnabled, policy: runtime.policy });
        if (runtime.shareEnabled && runtime.status !== "connected") {
          await connectBridge({ tryNativeFirst: true });
        }
        await pushSanitizedPresence();
        sendResponse({ ok: true, state: buildPopupStateSnapshot() });
        return;
      }
      case "popup:reconnect_native": {
        disconnectSocket("disconnected");
        runtime.status = "disconnected";
        const res = await connectBridge({ tryNativeFirst: true });
        sendResponse({ ...res, state: buildPopupStateSnapshot() });
        return;
      }
      case "popup:save_manual_pairing": {
        const mode = message.mode === "remote" ? "remote" : "local";
        const validated =
          mode === "remote"
            ? validateRemoteWsUrl(message.wsUrl)
            : validateLoopbackWsUrl(message.wsUrl);
        if (!validated) {
          sendResponse({
            ok: false,
            error:
              mode === "local"
                ? "Invalid loopback URL (expected ws://127.0.0.1:<port>/v1/fabushi/ext with no query string)"
                : "Invalid remote relay URL (expected wss://<host>/api/v1/fabushi/browser/bridge with no query string)",
          });
          return;
        }
        const secret = String(message.secret || "").trim();
        if (!secret) {
          sendResponse({ ok: false, error: "Session secret or Bearer token is required" });
          return;
        }
        runtime.transportMode = mode;
        runtime.wsUrl = validated;
        runtime.sessionSecret = mode === "local" ? secret : null;
        runtime.bearerToken = mode === "remote" ? secret : null;
        await persistStatePatch({
          manualPairing: {
            mode,
            wsUrl: validated,
            sessionSecret: runtime.sessionSecret,
            bearerToken: runtime.bearerToken,
            hostId: "manual-pairing",
          },
        });
        disconnectSocket("disconnected");
        const res = await connectBridge({ tryNativeFirst: false });
        sendResponse({ ...res, state: buildPopupStateSnapshot() });
        return;
      }
      case "popup:resolve_approval": {
        const res = resolveLocalApproval(
          message.approval_id,
          message.decision,
          message.args_hash || null,
          "chrome_extension_popup",
          message.note || null,
          true
        );
        sendResponse({ ...res, state: buildPopupStateSnapshot() });
        return;
      }
      case "popup:emergency_stop":
      case "content:emergency_stop": {
        const res = await triggerEmergencyStop(
          message.reason || "Emergency stop activated by user",
          message.type === "content:emergency_stop" ? "tab_indicator_bar" : "chrome_extension_popup",
          true
        );
        sendResponse({ ...res, state: buildPopupStateSnapshot() });
        return;
      }
      default:
        sendResponse({ ok: false, error: `Unknown message type '${message.type}'` });
    }
  })().catch((err) => {
    sendResponse({ ok: false, error: err?.message || String(err) });
  });

  return true; // keep async message channel open
});

// ---------------------------------------------------------------------------
// Chrome Lifecycle Listeners
// ---------------------------------------------------------------------------

if (chrome.tabs) {
  chrome.tabs.onUpdated.addListener((_tabId, changeInfo) => {
    if (runtime.shareEnabled && (changeInfo.url || changeInfo.title || changeInfo.status === "complete")) {
      schedulePresenceRefresh();
    }
  });
  chrome.tabs.onRemoved.addListener((tabId) => {
    runtime.controlledTabs.delete(tabId);
    if (runtime.shareEnabled) schedulePresenceRefresh();
  });
  chrome.tabs.onActivated.addListener(() => {
    if (runtime.shareEnabled) schedulePresenceRefresh();
  });
}

if (chrome.alarms) {
  chrome.alarms.onAlarm.addListener((alarm) => {
    if (alarm.name !== KEEPALIVE_ALARM) return;
    if (runtime.status === "connected") {
      sendWireFrame({ type: "ping", timestamp_ms: Date.now() });
      pushSanitizedPresence().catch(() => {});
    } else if (runtime.status !== "stopped" && runtime.shareEnabled) {
      connectBridge({ tryNativeFirst: true }).catch(() => {});
    }
  });
}

if (chrome.commands) {
  chrome.commands.onCommand.addListener((commandName) => {
    if (commandName === "emergency-stop") {
      triggerEmergencyStop("Emergency stop triggered via keyboard shortcut", "keyboard_shortcut", true).catch(() => {});
    }
  });
}

chrome.runtime.onInstalled.addListener(() => {
  loadPersistedState()
    .then(() => connectBridge({ tryNativeFirst: true }))
    .catch(() => {});
});

chrome.runtime.onStartup.addListener(() => {
  loadPersistedState()
    .then(() => connectBridge({ tryNativeFirst: true }))
    .catch(() => {});
});
