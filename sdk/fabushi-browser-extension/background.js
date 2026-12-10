/**
 * Fabushi Chrome MV3 Service Worker (`fabushi-client-browser-v1` v1.1, Extension v2.41.0).
 *
 * Matches `crates/bot-browser/src/extension_protocol.rs` and `extension_loopback.rs`
 * byte-for-byte:
 * - Zero query-string tokens on WebSocket URIs
 * - Native Messaging discovery via `com.fabushi.extension_host` (+ manual loopback/relay pairing)
 * - First-frame `auth_challenge` -> WebCrypto HMAC-SHA256 / Bearer `auth_hello` -> `auth_ok`
 * - Bounded v1.1 safe atomic commands (zero `eval_js`, zero `cookies`)
 * - Refcounted per-tab `chrome.debugger` Trusted Input & Background Capture Engine
 *   (used automatically when optional `"debugger"` permission is granted; graceful fallback otherwise)
 * - Cross-iframe (`allFrames: true`) snapshot & ref routing + `Accessibility.getFullAXTree`
 * - Native JS dialog interception (`facts.dialog_blocked`) & `handle_dialog`
 * - 5+1 value-bound approvals (sensitive kinds strictly forbid `always`)
 * - Bidirectional `approval_sync_v1`, `policy_sync_v1`, and `emergency_stop_v1`
 */

import {
  ALLOWED_OPS,
  CLIENT_KIND,
  DEFAULT_HEARTBEAT_MS,
  DEFAULT_POLICY,
  DEFAULT_PRESENCE_TTL_MS,
  EXTENSION_CAPABILITIES,
  EXTENSION_VERSION,
  LOOPBACK_WS_PATH,
  MAX_PRESENCE_TABS,
  MAX_WIRE_FRAME_BYTES,
  NATIVE_HOST_NAME,
  PROTOCOL_NAME,
  PROTOCOL_VERSION,
  SENSITIVE_APPROVAL_KINDS,
  buildAuthHelloFrame,
  canonicalOrigin,
  computeApprovalArgsHash,
  encodeWireFrameBounded,
  isAllowedOp,
  normalizeCommandOp,
  originMatchesRules,
  parseWireFrameBounded,
  randomId,
  sanitizePresenceUrl,
  sanitizeShortText,
  validateApprovalDecision,
  validateLoopbackWsUrl,
  validateNavigationUrl,
  validateRemoteWsUrl,
} from "./protocol.js";
import { createDebuggerEngine } from "./debugger_engine.js";

const KEEPALIVE_ALARM = "fabushi-bridge-keepalive";
const STORAGE_KEY_STATE = "fabushi_bridge_config_v1";

function classifyFillOutcome(prevVal, nextVal, desired) {
  if (nextVal === desired) return "exact";
  if (nextVal.trim() === desired.trim()) return "equivalent";
  if (nextVal === prevVal) return "unchanged";
  if (prevVal && nextVal.startsWith(prevVal) && nextVal.endsWith(desired)) return "appended";
  return "transformed";
}

export function createBridgeController({
  chromeApi = globalThis.chrome,
  WebSocketCtor = globalThis.WebSocket,
  debuggerEngine = null,
} = {}) {
  const dbg = debuggerEngine || createDebuggerEngine(chromeApi);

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
    lastPongAtMs: null,
    shareEnabled: false,
    debuggerGranted: false,
    policy: {
      default_policy: DEFAULT_POLICY,
      allowed_origins: [],
      blocked_origins: [],
      share_enabled: false,
      revision: 0,
    },
    controlledTabs: new Set(),
    tabRefFrames: new Map(), // tabId -> Map<ref, frameId>
    inFlightCommands: new Map(), // requestId -> { abort: (reason) => void, tabId }
    pendingApprovals: new Map(), // approvalId -> { record, resolve }
    lastSharedTabs: [],
  };

  // -------------------------------------------------------------------------
  // Persistent Configuration Storage
  // -------------------------------------------------------------------------

  async function loadPersistedState() {
    const stored = (await chromeApi.storage.local.get(STORAGE_KEY_STATE)) || {};
    const cfg = stored[STORAGE_KEY_STATE] || {};
    if (!cfg.deviceId) {
      cfg.deviceId = randomId("chrome-dev");
      await chromeApi.storage.local.set({ [STORAGE_KEY_STATE]: cfg });
    }
    runtime.deviceId = cfg.deviceId;
    runtime.shareEnabled = Boolean(cfg.shareEnabled);
    runtime.debuggerGranted = await dbg.hasPermission();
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
    const stored = (await chromeApi.storage.local.get(STORAGE_KEY_STATE)) || {};
    const next = { ...(stored[STORAGE_KEY_STATE] || {}), ...patch };
    await chromeApi.storage.local.set({ [STORAGE_KEY_STATE]: next });
    return next;
  }

  // -------------------------------------------------------------------------
  // Native Messaging Discovery (`com.fabushi.extension_host`)
  // -------------------------------------------------------------------------

  async function discoverViaNativeHost() {
    if (!chromeApi?.runtime?.sendNativeMessage) {
      return { ok: false, error: "native_messaging_unavailable" };
    }
    try {
      const resp = await chromeApi.runtime.sendNativeMessage(NATIVE_HOST_NAME, {
        type: "get_bridge_config",
      });
      if (!resp || resp.ok !== true) {
        return {
          ok: false,
          error: resp?.error || "bridge_unavailable",
          message: resp?.message || "Fabushi Desktop local bridge is not running",
        };
      }
      const candidateUrl =
        resp.ws_url || (resp.port ? `ws://127.0.0.1:${resp.port}${LOOPBACK_WS_PATH}` : "");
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

  // -------------------------------------------------------------------------
  // Wire Transport (`fabushi-client-browser-v1`, zero query tokens)
  // -------------------------------------------------------------------------

  function sendWireFrame(frame) {
    if (!runtime.ws || runtime.ws.readyState !== 1) {
      return false;
    }
    try {
      const encoded = encodeWireFrameBounded(frame);
      runtime.ws.send(encoded);
      return true;
    } catch {
      return false;
    }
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
        // ignore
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
    if (runtime.ws && (runtime.ws.readyState === 1 || runtime.ws.readyState === 0)) {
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
      runtime.lastError =
        "No valid Fabushi WebSocket endpoint configured (expected ws://127.0.0.1:<port>/v1/fabushi/ext)";
      broadcastPopupState();
      return { ok: false, error: runtime.lastError };
    }

    if (runtime.transportMode === "local" && !runtime.sessionSecret) {
      runtime.status = "disconnected";
      runtime.lastError =
        "Missing local loopback session_secret; reconnect Native Host or enter pairing secret";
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

    const ws = new WebSocketCtor(targetUrl);
    runtime.ws = ws;

    ws.onopen = () => {
      runtime.status = "authenticating";
      runtime.lastPongAtMs = Date.now();
      broadcastPopupState();
    };

    ws.onmessage = (event) => {
      if (typeof event.data !== "string") return;
      let frame;
      try {
        frame = parseWireFrameBounded(event.data);
      } catch (err) {
        if (String(err?.message || "").includes("exceeds")) {
          runtime.lastError = "Received oversized frame > 2 MiB";
          disconnectSocket("disconnected");
        }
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
        const extensionId = chromeApi.runtime.id;
        const extensionVersion =
          chromeApi.runtime.getManifest?.()?.version || EXTENSION_VERSION;
        const deviceId = runtime.deviceId || randomId("chrome-dev");
        runtime.debuggerGranted = await dbg.hasPermission();
        const extraCapabilities = runtime.debuggerGranted ? ["debugger_trusted_input_v1"] : [];
        const hello = await buildAuthHelloFrame({
          extensionId,
          extensionVersion,
          deviceId,
          transportMode: runtime.transportMode,
          sessionSecret: runtime.sessionSecret,
          bearerToken: runtime.bearerToken,
          nonce: frame.nonce,
          extraCapabilities,
        });
        runtime.hostId = frame.host_id || runtime.hostId;
        sendWireFrame(hello);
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
        runtime.lastPongAtMs = Date.now();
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
        runtime.lastPongAtMs = Date.now();
        sendWireFrame({ type: "pong", timestamp_ms: Number(frame.timestamp_ms) || Date.now() });
        return;
      }
      case "pong": {
        runtime.lastPongAtMs = Date.now();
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
        // Detect zombie WebSocket when peer stops responding to pings for > 2.5x heartbeat
        if (runtime.lastPongAtMs && Date.now() - runtime.lastPongAtMs > intervalMs * 2.5) {
          runtime.lastError = "Bridge heartbeat timed out; reconnecting";
          disconnectSocket("disconnected");
          scheduleReconnect();
          return;
        }
        sendWireFrame({ type: "ping", timestamp_ms: Date.now() });
        pushSanitizedPresence().catch(() => {});
      }
    }, intervalMs);

    if (chromeApi?.alarms?.create) {
      chromeApi.alarms.create(KEEPALIVE_ALARM, { periodInMinutes: 0.4 });
    }
  }

  // -------------------------------------------------------------------------
  // Sanitized Tab Presence Reporting
  // -------------------------------------------------------------------------

  async function collectSanitizedTabs() {
    if (!runtime.shareEnabled) {
      return { tabs: [], activeTabId: null };
    }
    const rawTabs = await chromeApi.tabs.query({});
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

  // -------------------------------------------------------------------------
  // 5+1 Value-Bound Approval Engine (`approval_sync_v1`)
  // -------------------------------------------------------------------------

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

    const check = validateApprovalDecision(entry.record.kind, decision);
    if (!check.ok) {
      return check;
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

  // -------------------------------------------------------------------------
  // Emergency Stop (`emergency_stop_v1`)
  // -------------------------------------------------------------------------

  async function triggerEmergencyStop(reason, initiatedBy, notifyHost) {
    const stopReason = sanitizeShortText(reason || "Emergency stop triggered by user", 256);

    runtime.shareEnabled = false;
    runtime.policy.share_enabled = false;
    await persistStatePatch({ shareEnabled: false, policy: runtime.policy });

    for (const [id, entry] of runtime.pendingApprovals.entries()) {
      runtime.pendingApprovals.delete(id);
      entry.resolve({ decision: "deny", reason: stopReason });
    }

    for (const [reqId, inflight] of runtime.inFlightCommands.entries()) {
      runtime.inFlightCommands.delete(reqId);
      try {
        inflight.abort(stopReason);
      } catch {
        // ignore
      }
    }

    await dbg.detachAll();
    runtime.tabRefFrames.clear();

    const tabsToClear = Array.from(runtime.controlledTabs);
    runtime.controlledTabs.clear();
    for (const tabId of tabsToClear) {
      chromeApi.tabs.sendMessage(tabId, { type: "fabushi:hide_indicator" }).catch(() => {});
    }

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

  // -------------------------------------------------------------------------
  // Content Script Bridge, Multi-Frame Discovery & Tab Helpers
  // -------------------------------------------------------------------------

  async function ensureContentScript(tabId, { allFrames = false, frameId } = {}) {
    if (!allFrames) {
      try {
        const pong = await chromeApi.tabs.sendMessage(
          tabId,
          { type: "fabushi:ping" },
          typeof frameId === "number" ? { frameId } : undefined
        );
        if (pong && pong.ok) return pong;
      } catch {
        // Inject on-demand via chrome.scripting (zero global <all_urls> content_scripts)
      }
    }
    const target = allFrames
      ? { tabId, allFrames: true }
      : typeof frameId === "number"
        ? { tabId, frameIds: [frameId] }
        : { tabId };
    await chromeApi.scripting.executeScript({
      target,
      files: ["content.js"],
    });
    return chromeApi.tabs
      .sendMessage(tabId, { type: "fabushi:ping" }, typeof frameId === "number" ? { frameId } : undefined)
      .catch(() => ({ ok: true, dpr: 1 }));
  }

  async function discoverTabFrameIds(tabId) {
    if (!chromeApi?.scripting?.executeScript) return [0];
    try {
      const results = await chromeApi.scripting.executeScript({
        target: { tabId, allFrames: true },
        func: () => window.location.href,
      });
      const validIds = results
        .filter((r) => typeof r.frameId === "number" && sanitizePresenceUrl(r.result || "") !== null)
        .map((r) => r.frameId);
      const unique = Array.from(new Set([0, ...validIds]));
      return unique.sort((a, b) => (a === 0 ? -1 : b === 0 ? 1 : a - b));
    } catch {
      return [0];
    }
  }

  async function sendToFrame(tabId, payload, frameId = 0) {
    return chromeApi.tabs.sendMessage(
      tabId,
      payload,
      typeof frameId === "number" ? { frameId } : undefined
    );
  }

  function resolveFrameIdForTarget(tabId, target) {
    if (target && target.kind === "ref" && typeof target.ref === "string") {
      const refMap = runtime.tabRefFrames.get(tabId);
      if (refMap && refMap.has(target.ref)) {
        return refMap.get(target.ref);
      }
    }
    return 0;
  }

  async function tabFactsFromTab(tab, tabId) {
    const sanitizedUrl = sanitizePresenceUrl(tab?.url || "") || "";
    const origin = canonicalOrigin(sanitizedUrl);
    const id = typeof tabId === "number" ? tabId : tab?.id;
    const dialogBlocked = typeof id === "number" ? dbg.getActiveDialog(id) : null;
    return {
      true_origin: origin || undefined,
      sanitized_url: sanitizedUrl,
      title: sanitizeShortText(tab?.title || "", 512),
      ...(dialogBlocked ? { dialog_blocked: dialogBlocked } : {}),
    };
  }

  async function getValidatedSharedTab(tabId) {
    let tab;
    try {
      tab = await chromeApi.tabs.get(tabId);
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
    if (
      originMatchesRules(
        parsed.origin.toLowerCase(),
        parsed.hostname.toLowerCase(),
        runtime.policy.blocked_origins
      )
    ) {
      return {
        ok: false,
        code: "origin_blocked",
        message: `Origin '${parsed.origin}' is blocked by user policy`,
        tab,
      };
    }
    return {
      ok: true,
      tab,
      cleanUrl,
      origin: parsed.origin.toLowerCase(),
      host: parsed.hostname.toLowerCase(),
    };
  }

  function waitForTabComplete(tabId, timeoutMs = 15000) {
    return new Promise((resolve) => {
      if (!chromeApi?.tabs?.onUpdated?.addListener) {
        resolve();
        return;
      }
      let settled = false;
      const finish = () => {
        if (settled) return;
        settled = true;
        chromeApi.tabs.onUpdated.removeListener(onUpdated);
        clearTimeout(timer);
        resolve();
      };
      const onUpdated = (updatedId, changeInfo) => {
        if (updatedId === tabId && changeInfo.status === "complete") {
          finish();
        }
      };
      const timer = setTimeout(finish, timeoutMs);
      chromeApi.tabs.onUpdated.addListener(onUpdated);
    });
  }

  // -------------------------------------------------------------------------
  // Trusted CDP Input Execution with Graceful Content-Script Fallback
  // -------------------------------------------------------------------------

  async function executeWithTrustedDebuggerOrFallback(tabId, canonicalOp, command, targetFrameId) {
    const canUseDebugger = await dbg.hasPermission();

    // Only use CDP coordinate dispatch when targeting top frame (frameId === 0);
    // child iframe actions stay frame-isolated via content.js!
    if (canUseDebugger && targetFrameId === 0) {
      try {
        if (
          canonicalOp === "click" ||
          canonicalOp === "dblclick" ||
          canonicalOp === "right_click" ||
          canonicalOp === "hover"
        ) {
          const resolved = await sendToFrame(
            tabId,
            {
              type: "fabushi:resolve_target",
              target: command.target,
              hitTest: canonicalOp !== "hover",
              indicatorLabel:
                canonicalOp === "hover"
                  ? "Hovering element"
                  : canonicalOp === "right_click"
                    ? "Right-clicking element"
                    : canonicalOp === "dblclick"
                      ? "Double-clicking element"
                      : "Clicking element",
            },
            0
          );
          if (!resolved?.ok) return resolved;
          const { x, y, matched_selector } = resolved.data;
          const data =
            canonicalOp === "hover"
              ? await dbg.dispatchHover(tabId, x, y)
              : await dbg.dispatchClick(tabId, x, y, {
                  button: canonicalOp === "right_click" ? "right" : "left",
                  clickCount: canonicalOp === "dblclick" ? 2 : 1,
                });
          return { ok: true, data: { ...data, matched_selector } };
        }

        if (canonicalOp === "drag") {
          const src = await sendToFrame(
            tabId,
            { type: "fabushi:resolve_target", target: command.source, indicatorLabel: "Dragging element" },
            0
          );
          if (!src?.ok) return src;
          const dst = await sendToFrame(
            tabId,
            { type: "fabushi:resolve_target", target: command.target },
            0
          );
          if (!dst?.ok) return dst;
          const data = await dbg.dispatchDrag(tabId, src.data.x, src.data.y, dst.data.x, dst.data.y);
          return { ok: true, data };
        }

        if (canonicalOp === "type") {
          const clearFirst = command.clear_first !== false;
          const resolved = await sendToFrame(
            tabId,
            {
              type: "fabushi:resolve_target",
              target: command.target,
              checkSensitive: true,
              actionDesc: "Password/OTP autofill",
              focus: true,
              clearValue: clearFirst,
              indicatorLabel: "Typing text",
            },
            0
          );
          if (!resolved?.ok) return resolved;
          const { x, y, matched_selector, prev_value } = resolved.data;
          const rawText = String(command.text ?? "");
          await dbg.dispatchClick(tabId, x, y, { button: "left", clickCount: 1 });
          if (clearFirst) {
            await sendToFrame(
              tabId,
              { type: "fabushi:resolve_target", target: command.target, focus: true, clearValue: true },
              0
            ).catch(() => {});
          }
          if (rawText.length > 0) {
            await dbg.dispatchInsertText(tabId, rawText);
          }
          const afterRes = await sendToFrame(
            tabId,
            { type: "fabushi:read_value", target: command.target },
            0
          ).catch(() => null);
          const nextVal = typeof afterRes?.data?.value === "string" ? afterRes.data.value : rawText;
          const desired = clearFirst ? rawText : `${prev_value || ""}${rawText}`;
          const fill_outcome = classifyFillOutcome(prev_value || "", nextVal, desired);

          if (command.submit) {
            await dbg.dispatchKeyChord(tabId, "Enter");
          }
          return {
            ok: true,
            data: { x, y, matched_selector, fill_outcome, trusted: true },
          };
        }

        if (canonicalOp === "press") {
          const data = await dbg.dispatchKeyChord(tabId, command.key);
          return { ok: true, data };
        }

        if (canonicalOp === "scroll") {
          const data = await dbg.dispatchWheel(
            tabId,
            200,
            200,
            Number(command.delta_x || 0),
            Number(command.delta_y || 0)
          );
          return { ok: true, data };
        }
      } catch (err) {
        // Clipboard shortcut refusal must NOT fall back to content script!
        if (/clipboard shortcut/i.test(String(err?.message || ""))) {
          return {
            ok: false,
            error_code: "permission_denied",
            error_message: err.message,
          };
        }
        // Any debugger attach/detach conflict gracefully falls back to content script
      }
    }

    // Content-script fallback (also handles select_option, paste_rich, wait_for, wait_for_selector, and child iframes)
    const normalizedCmd = { ...command, op: canonicalOp };
    const primaryRes = await sendToFrame(
      tabId,
      { type: "fabushi:exec", command: normalizedCmd },
      targetFrameId
    );
    if (
      primaryRes?.ok === false &&
      primaryRes.error_code === "locator_not_found" &&
      targetFrameId === 0 &&
      command.target &&
      command.target.kind !== "ref" &&
      command.target.kind !== "point"
    ) {
      // Cross-iframe fallback when target wasn't in top frame
      const frameIds = await discoverTabFrameIds(tabId);
      for (const fid of frameIds) {
        if (fid === 0) continue;
        try {
          await ensureContentScript(tabId, { frameId: fid });
          const subRes = await sendToFrame(
            tabId,
            { type: "fabushi:exec", command: normalizedCmd },
            fid
          );
          if (subRes?.ok) return subRes;
        } catch {
          // ignore inaccessible frame
        }
      }
    }
    return primaryRes;
  }

  // -------------------------------------------------------------------------
  // Bounded v1.1 Atomic ExtBrowserCommands Execution
  // -------------------------------------------------------------------------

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
          ...(Array.isArray(facts.downloads) && facts.downloads.length
            ? { downloads: facts.downloads }
            : {}),
          ...(facts.injection_detected ? { injection_detected: facts.injection_detected } : {}),
        },
      };
      if (data !== null) out.data = data;
      if (error_code) out.error_code = error_code;
      if (error_message) out.error_message = error_message;
      sendWireFrame(out);
    };

    try {
      if (!isAllowedOp(command.op)) {
        sendResult(false, {
          error_code: "unsupported",
          error_message: `Command '${command.op}' is outside the safe fabushi-client-browser-v1 (v1.1) boundary`,
        });
        return;
      }

      const canonicalOp = normalizeCommandOp(command.op);

      if (canonicalOp === "health") {
        const [activeTab] = await chromeApi.tabs.query({ active: true, currentWindow: true });
        const facts = activeTab ? await tabFactsFromTab(activeTab) : {};
        runtime.debuggerGranted = await dbg.hasPermission();
        sendResult(true, {
          data: {
            ok: true,
            protocol: PROTOCOL_NAME,
            protocol_version: PROTOCOL_VERSION,
            extension_version: EXTENSION_VERSION,
            share_enabled: runtime.shareEnabled,
            debugger_trusted_input: runtime.debuggerGranted,
            controlled_tab_count: runtime.controlledTabs.size,
            supported_ops: Array.from(ALLOWED_OPS),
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

      if (canonicalOp === "list_tabs") {
        const { tabs, activeTabId } = await collectSanitizedTabs();
        sendResult(true, { data: { tabs, active_tab_id: activeTabId } });
        return;
      }

      if (canonicalOp === "open") {
        const check = validateNavigationUrl(command.url, runtime.policy.blocked_origins);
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
          sendResult(false, {
            error_code: "emergency_stop",
            error_message: abortReason || "Emergency stop",
          });
          return;
        }
        if (approval.decision === "deny") {
          sendResult(false, {
            error_code: "user_denied",
            error_message: approval.reason || "User denied opening site",
            facts: {
              true_origin: check.origin,
              sanitized_url: sanitizePresenceUrl(check.url) || "",
              user_denied: {
                kind: "site",
                origin: check.origin,
                host: check.host,
                reason: approval.reason,
              },
            },
          });
          return;
        }
        const created = await chromeApi.tabs.create({ url: check.url, active: false });
        await waitForTabComplete(created.id, 10000);
        const refreshed = await chromeApi.tabs.get(created.id).catch(() => created);
        runtime.controlledTabs.add(created.id);
        schedulePresenceRefresh();
        sendResult(true, {
          data: { tab_id: created.id },
          facts: await tabFactsFromTab(refreshed, created.id),
        });
        return;
      }

      const tabId = Number(command.tab_id);
      if (!Number.isInteger(tabId) || tabId < 0) {
        sendResult(false, { error_code: "invalid_tab", error_message: "Missing or invalid tab_id" });
        return;
      }

      if (canonicalOp === "close_tab") {
        const tabCheck = await getValidatedSharedTab(tabId);
        const facts = tabCheck.tab ? await tabFactsFromTab(tabCheck.tab, tabId) : {};
        await dbg.release(tabId, { force: true });
        await chromeApi.tabs.remove(tabId);
        runtime.controlledTabs.delete(tabId);
        runtime.tabRefFrames.delete(tabId);
        schedulePresenceRefresh();
        sendResult(true, { data: { closed_tab_id: tabId }, facts });
        return;
      }

      if (canonicalOp === "navigate") {
        if (command.url) {
          const check = validateNavigationUrl(command.url, runtime.policy.blocked_origins);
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
            sendResult(false, {
              error_code: "emergency_stop",
              error_message: abortReason || "Emergency stop",
            });
            return;
          }
          if (approval.decision === "deny") {
            sendResult(false, {
              error_code: "user_denied",
              error_message: approval.reason || "User denied navigation",
              facts: {
                true_origin: check.origin,
                sanitized_url: sanitizePresenceUrl(check.url) || "",
                user_denied: {
                  kind: "site",
                  origin: check.origin,
                  host: check.host,
                  reason: approval.reason,
                },
              },
            });
            return;
          }
          await chromeApi.tabs.update(tabId, { url: check.url });
        } else if (command.direction === "back") {
          await chromeApi.tabs.goBack(tabId);
        } else if (command.direction === "forward") {
          await chromeApi.tabs.goForward(tabId);
        } else if (command.direction === "reload") {
          await chromeApi.tabs.reload(tabId);
        } else {
          sendResult(false, {
            error_code: "invalid_params",
            error_message: "navigate requires url or direction",
          });
          return;
        }
        runtime.tabRefFrames.delete(tabId);
        await waitForTabComplete(tabId, 12000);
        const updated = await chromeApi.tabs.get(tabId);
        runtime.controlledTabs.add(tabId);
        schedulePresenceRefresh();
        sendResult(true, {
          data: { tab_id: tabId },
          facts: await tabFactsFromTab(updated, tabId),
        });
        return;
      }

      // All remaining ops operate on an existing shared tab
      const tabCheck = await getValidatedSharedTab(tabId);
      if (!tabCheck.ok) {
        sendResult(false, {
          error_code: tabCheck.code,
          error_message: tabCheck.message,
          facts: tabCheck.tab ? await tabFactsFromTab(tabCheck.tab, tabId) : {},
        });
        return;
      }

      const siteApproval = await requestApproval({
        kind: "site",
        origin: tabCheck.origin,
        host: tabCheck.host,
        tabId,
        summary: `Allow Fabushi to run '${canonicalOp}' on ${tabCheck.origin}`,
        command,
        requestId,
      });
      if (aborted) {
        sendResult(false, {
          error_code: "emergency_stop",
          error_message: abortReason || "Emergency stop",
        });
        return;
      }
      if (siteApproval.decision === "deny") {
        sendResult(false, {
          error_code: "user_denied",
          error_message: siteApproval.reason || "User denied tab interaction",
          facts: {
            ...(await tabFactsFromTab(tabCheck.tab, tabId)),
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

      // Native JS Dialog Handling (`handle_dialog`)
      if (canonicalOp === "handle_dialog") {
        const hasDbg = await dbg.hasPermission();
        if (!hasDbg) {
          sendResult(false, {
            error_code: "permission_required",
            error_message:
              "Optional 'debugger' permission is required to handle native JavaScript dialogs in Chrome.",
            facts: await tabFactsFromTab(tabCheck.tab, tabId),
          });
          return;
        }
        const dlgRes = await dbg.handleDialog(tabId, {
          accept: Boolean(command.accept),
          promptText: command.prompt_text,
        });
        const refreshed = await chromeApi.tabs.get(tabId).catch(() => tabCheck.tab);
        sendResult(true, {
          data: dlgRes,
          facts: await tabFactsFromTab(refreshed, tabId),
        });
        return;
      }

      // Fail-fast if a native JS dialog is currently blocking this tab!
      const blockedDialog = dbg.getActiveDialog(tabId);
      if (blockedDialog) {
        sendResult(false, {
          error_code: "dialog_blocked",
          error_message: `Tab #${tabId} is blocked by a ${blockedDialog.dialog_type} dialog: "${blockedDialog.message}". Call handle_dialog to proceed.`,
          facts: await tabFactsFromTab(tabCheck.tab, tabId),
        });
        return;
      }

      // Non-disruptive Background Screenshot (NEVER steals focus when debugger is available!)
      if (canonicalOp === "screenshot") {
        const targetTab = tabCheck.tab;
        const hasDbg = await dbg.hasPermission();
        if (hasDbg) {
          let dpr = 1;
          try {
            const ping = await sendToFrame(tabId, { type: "fabushi:ping" }, 0);
            if (typeof ping?.dpr === "number" && ping.dpr > 0) dpr = ping.dpr;
          } catch {
            // use metrics fallback
          }
          const shot = await dbg.captureBackgroundScreenshot(tabId, {
            fullPage: Boolean(command.full_page),
            devicePixelRatio: dpr,
          });
          sendResult(true, {
            data: shot,
            facts: await tabFactsFromTab(targetTab, tabId),
          });
          return;
        }

        // Fallback when optional debugger permission is not granted
        if (!targetTab.active) {
          await chromeApi.tabs.update(tabId, { active: true });
        }
        const dataUrl = await chromeApi.tabs.captureVisibleTab(targetTab.windowId, { format: "png" });
        const pngBase64 = dataUrl.replace(/^data:image\/png;base64,/, "");
        sendResult(true, {
          data: {
            png_base64: pngBase64,
            full_page: Boolean(command.full_page),
            background_capture: false,
          },
          facts: await tabFactsFromTab(targetTab, tabId),
        });
        return;
      }

      // Cross-iframe + AXTree Redacted Snapshot (`snapshot`)
      if (canonicalOp === "snapshot") {
        const allFrames = Boolean(command.all_frames);
        await ensureContentScript(tabId, { allFrames });
        runtime.controlledTabs.add(tabId);

        const frameIds = allFrames ? await discoverTabFrameIds(tabId) : [0];
        const refFrameMap = new Map();
        let topResp = null;
        const mergedElements = [];
        let totalRedacted = 0;
        let combinedInjection = null;

        for (const fid of frameIds) {
          try {
            const resp = await sendToFrame(
              tabId,
              {
                type: "fabushi:exec",
                command: {
                  ...command,
                  op: "snapshot",
                  ref_prefix: fid === 0 ? "" : `f${fid}_`,
                },
              },
              fid
            );
            if (!resp || resp.ok !== true) {
              if (fid === 0) {
                sendResult(false, {
                  error_code: resp?.error_code || "extension_error",
                  error_message: resp?.error_message || "Snapshot failed on main frame",
                  facts: await tabFactsFromTab(tabCheck.tab, tabId),
                });
                return;
              }
              continue;
            }
            if (fid === 0) topResp = resp;
            const els = Array.isArray(resp.data?.interactive_elements)
              ? resp.data.interactive_elements
              : [];
            for (const el of els) {
              el.frame_id = fid;
              mergedElements.push(el);
              if (el.ref_id) refFrameMap.set(el.ref_id, fid);
            }
            totalRedacted += Number(resp.data?.redacted_field_count || 0);
            if (resp.injection_detected && !combinedInjection) {
              combinedInjection = resp.injection_detected;
            }
          } catch (err) {
            if (fid === 0) throw err;
          }
        }

        runtime.tabRefFrames.set(tabId, refFrameMap);

        const snapData = {
          ...(topResp?.data || {}),
          interactive_elements: mergedElements,
          redacted_field_count: totalRedacted,
          all_frames: allFrames,
          frame_count: frameIds.length,
        };

        // Enrich with true CDP Accessibility.getFullAXTree when debugger permission is granted
        if (await dbg.hasPermission()) {
          const ax = await dbg.captureFullAXTree(tabId, { allFrames }).catch(() => null);
          if (ax) {
            snapData.ax_nodes = ax.ax_nodes;
            snapData.ax_frame_count = ax.frame_count;
          }
        }

        const refreshedTab = await chromeApi.tabs.get(tabId).catch(() => tabCheck.tab);
        const facts = await tabFactsFromTab(refreshedTab, tabId);
        if (combinedInjection) {
          facts.injection_detected = combinedInjection;
        }
        sendResult(true, { data: snapData, facts });
        return;
      }

      // All interactive & wait ops (click, dblclick, right_click, hover, type, select_option, drag, paste_rich, press, scroll, wait_for, wait_for_selector)
      const targetFrameId = resolveFrameIdForTarget(tabId, command.target || command.source);
      await ensureContentScript(tabId, { frameId: targetFrameId });
      runtime.controlledTabs.add(tabId);

      const actionResp = await executeWithTrustedDebuggerOrFallback(
        tabId,
        canonicalOp,
        command,
        targetFrameId
      );
      if (aborted) {
        sendResult(false, {
          error_code: "emergency_stop",
          error_message: abortReason || "Emergency stop",
        });
        return;
      }

      const refreshedTab = await chromeApi.tabs.get(tabId).catch(() => tabCheck.tab);
      const facts = await tabFactsFromTab(refreshedTab, tabId);
      if (actionResp?.injection_detected) {
        facts.injection_detected = actionResp.injection_detected;
      }
      if (actionResp?.user_denied) {
        facts.user_denied = {
          ...actionResp.user_denied,
          origin: tabCheck.origin,
          host: tabCheck.host,
        };
      }

      if (!actionResp || actionResp.ok !== true) {
        sendResult(false, {
          error_code: actionResp?.error_code || "extension_error",
          error_message: actionResp?.error_message || `Command '${canonicalOp}' failed`,
          facts,
        });
        return;
      }

      sendResult(true, {
        data: actionResp.data ?? {},
        facts,
      });
    } catch (err) {
      const tabId = Number(command.tab_id);
      const activeDlg = Number.isInteger(tabId) ? dbg.getActiveDialog(tabId) : null;
      sendResult(false, {
        error_code: aborted
          ? "emergency_stop"
          : activeDlg
            ? "dialog_blocked"
            : err?.code || "extension_error",
        error_message: err?.message || String(err),
        facts: activeDlg ? { dialog_blocked: activeDlg } : {},
      });
    }
  }

  // -------------------------------------------------------------------------
  // Popup & Content Script Message Surface (Strict Sender Validation!)
  // -------------------------------------------------------------------------

  function buildPopupStateSnapshot() {
    return {
      status: runtime.status,
      transportMode: runtime.transportMode,
      wsUrl: runtime.wsUrl,
      hostId: runtime.hostId,
      sessionId: runtime.sessionId,
      shareEnabled: runtime.shareEnabled,
      debuggerGranted: runtime.debuggerGranted,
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
    if (!chromeApi?.runtime?.sendMessage) return;
    try {
      const p = chromeApi.runtime.sendMessage({
        type: "fabushi:state_updated",
        state: buildPopupStateSnapshot(),
      });
      if (p && typeof p.catch === "function") p.catch(() => {});
    } catch {
      // ignore when popup is closed
    }
  }

  function isTrustedPopupSender(sender) {
    return Boolean(sender && sender.id === chromeApi.runtime.id && !sender.tab);
  }

  function isTrustedContentSender(sender) {
    return Boolean(sender && sender.id === chromeApi.runtime.id && sender.tab);
  }

  async function handleRuntimeMessage(message, sender) {
    if (!message || typeof message.type !== "string") {
      return { ok: false, error: "Invalid message" };
    }

    if (message.type === "content:emergency_stop") {
      if (!isTrustedContentSender(sender)) {
        return { ok: false, error: "Untrusted sender for content:emergency_stop" };
      }
      const res = await triggerEmergencyStop(
        message.reason || "Emergency stop activated by user",
        "tab_indicator_bar",
        true
      );
      return { ...res, state: buildPopupStateSnapshot() };
    }

    if (message.type.startsWith("popup:")) {
      if (!isTrustedPopupSender(sender)) {
        return { ok: false, error: "Untrusted sender for privileged popup action" };
      }
    }

    switch (message.type) {
      case "popup:get_state": {
        await loadPersistedState();
        if (runtime.shareEnabled && runtime.lastSharedTabs.length === 0) {
          const { tabs } = await collectSanitizedTabs();
          runtime.lastSharedTabs = tabs;
        }
        return { ok: true, state: buildPopupStateSnapshot() };
      }
      case "popup:toggle_share": {
        runtime.shareEnabled = Boolean(message.enabled);
        runtime.policy.share_enabled = runtime.shareEnabled;
        await persistStatePatch({ shareEnabled: runtime.shareEnabled, policy: runtime.policy });
        if (runtime.shareEnabled && runtime.status !== "connected") {
          await connectBridge({ tryNativeFirst: true });
        }
        await pushSanitizedPresence();
        return { ok: true, state: buildPopupStateSnapshot() };
      }
      case "popup:request_debugger": {
        const granted = await dbg.requestPermission();
        runtime.debuggerGranted = granted;
        broadcastPopupState();
        return { ok: granted, debuggerGranted: granted, state: buildPopupStateSnapshot() };
      }
      case "popup:reconnect_native": {
        disconnectSocket("disconnected");
        runtime.status = "disconnected";
        const res = await connectBridge({ tryNativeFirst: true });
        return { ...res, state: buildPopupStateSnapshot() };
      }
      case "popup:save_manual_pairing": {
        const mode = message.mode === "remote" ? "remote" : "local";
        const validated =
          mode === "remote"
            ? validateRemoteWsUrl(message.wsUrl)
            : validateLoopbackWsUrl(message.wsUrl);
        if (!validated) {
          return {
            ok: false,
            error:
              mode === "local"
                ? "Invalid loopback URL (expected ws://127.0.0.1:<port>/v1/fabushi/ext with no query string)"
                : "Invalid remote relay URL (expected wss://<host>/api/v1/fabushi/browser/bridge with no query string)",
          };
        }
        const secret = String(message.secret || "").trim();
        if (!secret) {
          return { ok: false, error: "Session secret or Bearer token is required" };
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
        return { ...res, state: buildPopupStateSnapshot() };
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
        return { ...res, state: buildPopupStateSnapshot() };
      }
      case "popup:emergency_stop": {
        const res = await triggerEmergencyStop(
          message.reason || "Emergency stop activated by user",
          "chrome_extension_popup",
          true
        );
        return { ...res, state: buildPopupStateSnapshot() };
      }
      default:
        return { ok: false, error: `Unknown message type '${message.type}'` };
    }
  }

  function installChromeListeners() {
    if (!chromeApi?.runtime?.onMessage?.addListener) return;

    chromeApi.runtime.onMessage.addListener((message, sender, sendResponse) => {
      if (!message || typeof message.type !== "string") return false;
      handleRuntimeMessage(message, sender)
        .then((res) => sendResponse(res))
        .catch((err) => sendResponse({ ok: false, error: err?.message || String(err) }));
      return true;
    });

    if (chromeApi.tabs) {
      chromeApi.tabs.onUpdated?.addListener((_tabId, changeInfo) => {
        if (
          runtime.shareEnabled &&
          (changeInfo.url || changeInfo.title || changeInfo.status === "complete")
        ) {
          schedulePresenceRefresh();
        }
      });
      chromeApi.tabs.onRemoved?.addListener((tabId) => {
        runtime.controlledTabs.delete(tabId);
        runtime.tabRefFrames.delete(tabId);
        dbg.handleTabRemoved(tabId);
        if (runtime.shareEnabled) schedulePresenceRefresh();
      });
      chromeApi.tabs.onActivated?.addListener(() => {
        if (runtime.shareEnabled) schedulePresenceRefresh();
      });
    }

    if (chromeApi.alarms?.onAlarm) {
      chromeApi.alarms.onAlarm.addListener((alarm) => {
        if (alarm.name !== KEEPALIVE_ALARM) return;
        if (runtime.status === "connected") {
          sendWireFrame({ type: "ping", timestamp_ms: Date.now() });
          pushSanitizedPresence().catch(() => {});
        } else if (runtime.status !== "stopped" && runtime.shareEnabled) {
          connectBridge({ tryNativeFirst: true }).catch(() => {});
        }
      });
    }

    if (chromeApi.commands?.onCommand) {
      chromeApi.commands.onCommand.addListener((commandName) => {
        if (commandName === "emergency-stop") {
          triggerEmergencyStop(
            "Emergency stop triggered via keyboard shortcut",
            "keyboard_shortcut",
            true
          ).catch(() => {});
        }
      });
    }

    chromeApi.runtime.onInstalled?.addListener(() => {
      loadPersistedState()
        .then(() => connectBridge({ tryNativeFirst: true }))
        .catch(() => {});
    });

    chromeApi.runtime.onStartup?.addListener(() => {
      loadPersistedState()
        .then(() => connectBridge({ tryNativeFirst: true }))
        .catch(() => {});
    });
  }

  return {
    runtime,
    debuggerEngine: dbg,
    loadPersistedState,
    connectBridge,
    disconnectSocket,
    handleIncomingFrame,
    handleCommandFrame,
    handleRuntimeMessage,
    requestApproval,
    resolveLocalApproval,
    triggerEmergencyStop,
    pushSanitizedPresence,
    buildPopupStateSnapshot,
    installChromeListeners,
  };
}

// Auto-bootstrap only inside a real Chrome Extension Service Worker runtime
if (
  typeof globalThis.chrome !== "undefined" &&
  globalThis.chrome?.runtime?.id &&
  typeof globalThis.chrome?.runtime?.onMessage?.addListener === "function"
) {
  const controller = createBridgeController({ chromeApi: globalThis.chrome });
  controller.installChromeListeners();
}
