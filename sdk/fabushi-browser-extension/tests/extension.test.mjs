import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import test from "node:test";

import {
  ALLOWED_OPS,
  EXTENSION_CAPABILITIES,
  MAX_WIRE_FRAME_BYTES,
  buildAuthHelloFrame,
  computeApprovalArgsHash,
  encodeWireFrameBounded,
  hmacSha256Hex,
  isAllowedOp,
  isBlockedPrivateOrSpecialHost,
  normalizeCommandOp,
  parseWireFrameBounded,
  sanitizePresenceUrl,
  validateApprovalDecision,
  validateLoopbackWsUrl,
  validateNavigationUrl,
  validateRemoteWsUrl,
} from "../protocol.js";
import { createDebuggerEngine, parseKeyChord } from "../debugger_engine.js";
import { createBridgeController } from "../background.js";

function createMockChrome({ debuggerGranted = true, tabs = [] } = {}) {
  const storage = {};
  const debuggerCalls = [];
  const attachedTabs = new Set();
  const debuggerEventListeners = [];
  const debuggerDetachListeners = [];
  const sentTabMessages = [];
  const tabUpdates = [];
  const executedScripts = [];
  const tabMap = new Map(tabs.map((t) => [t.id, { ...t }]));

  const chromeApi = {
    runtime: {
      id: "fabushitestext1234567890abcdef",
      getManifest: () => ({ version: "2.41.0" }),
      sendMessage: async () => ({}),
      onMessage: { addListener() {} },
      onInstalled: { addListener() {} },
      onStartup: { addListener() {} },
    },
    storage: {
      local: {
        get: async (key) => (typeof key === "string" ? { [key]: storage[key] } : { ...storage }),
        set: async (patch) => Object.assign(storage, patch),
      },
    },
    permissions: {
      contains: async ({ permissions }) =>
        permissions.includes("debugger") ? debuggerGranted : true,
      request: async ({ permissions }) => {
        if (permissions.includes("debugger")) debuggerGranted = true;
        return debuggerGranted;
      },
    },
    tabs: {
      query: async (q = {}) => {
        const all = Array.from(tabMap.values());
        if (q.active) return all.filter((t) => t.active);
        return all;
      },
      get: async (id) => {
        const t = tabMap.get(id);
        if (!t) throw new Error(`No tab ${id}`);
        return { ...t };
      },
      update: async (id, patch) => {
        tabUpdates.push({ id, patch });
        const t = tabMap.get(id);
        if (!t) throw new Error(`No tab ${id}`);
        Object.assign(t, patch);
        return { ...t };
      },
      create: async (opts) => {
        const nextId = Math.max(0, ...tabMap.keys()) + 1;
        const t = { id: nextId, windowId: 1, url: opts.url, title: "New Tab", active: Boolean(opts.active) };
        tabMap.set(nextId, t);
        return { ...t };
      },
      remove: async (id) => {
        tabMap.delete(id);
      },
      goBack: async () => {},
      goForward: async () => {},
      reload: async () => {},
      captureVisibleTab: async () => "data:image/png;base64,RkFMTEJBQ0s=",
      sendMessage: async (tabId, payload, options) => {
        sentTabMessages.push({ tabId, payload, options });
        if (payload.type === "fabushi:ping") {
          return { ok: true, version: "2.41.0", dpr: 2 };
        }
        if (payload.type === "fabushi:resolve_target") {
          if (payload.target?.css === "input[type=password]" && payload.checkSensitive) {
            return {
              ok: false,
              error_code: "permission_denied",
              error_message: "Sensitive field blocked",
              user_denied: { kind: "password", reason: "refused" },
            };
          }
          return {
            ok: true,
            data: {
              x: 120,
              y: 240,
              matched_selector: payload.target?.css || "ref:el_1",
              tag: "input",
              dpr: 2,
              prev_value: "old",
            },
          };
        }
        if (payload.type === "fabushi:read_value") {
          return { ok: true, data: { value: "hello world", is_password: false } };
        }
        if (payload.type === "fabushi:exec") {
          const op = payload.command.op;
          if (op === "snapshot") {
            const prefix = payload.command.ref_prefix || "";
            return {
              ok: true,
              data: {
                snapshot_rev: 1,
                scope: payload.command.scope || "viewport",
                interactive_elements: [
                  { ref_id: `${prefix}el_1`, tag: "button", text: "Save", is_password: false },
                ],
                redacted_field_count: 0,
              },
            };
          }
          if (op === "select_option") {
            return { ok: true, data: { value: payload.command.value || "opt1", label: "Option 1" } };
          }
          if (op === "paste_rich") {
            return { ok: true, data: { pasted_length: (payload.command.text || "").length, has_html: Boolean(payload.command.html) } };
          }
          if (op === "wait_for_selector") {
            return { ok: true, data: { matched: true, x: 50, y: 60, matched_selector: "#ready" } };
          }
          return { ok: true, data: { op, fallback: true } };
        }
        return { ok: true };
      },
      onUpdated: { addListener() {}, removeListener() {} },
      onRemoved: { addListener() {} },
      onActivated: { addListener() {} },
    },
    scripting: {
      executeScript: async (spec) => {
        executedScripts.push(spec);
        if (spec.func) {
          return [
            { frameId: 0, result: "https://example.com/app" },
            { frameId: 7, result: "https://iframe.example.com/widget" },
          ];
        }
        return [];
      },
    },
    debugger: {
      attach: async (target, version) => {
        debuggerCalls.push({ kind: "attach", tabId: target.tabId, version });
        if (attachedTabs.has(target.tabId)) {
          throw new Error("Another debugger is already attached");
        }
        attachedTabs.add(target.tabId);
      },
      detach: async (target) => {
        debuggerCalls.push({ kind: "detach", tabId: target.tabId });
        attachedTabs.delete(target.tabId);
      },
      sendCommand: async (target, method, params = {}) => {
        debuggerCalls.push({ kind: "send", tabId: target.tabId, method, params });
        if (method === "Page.getLayoutMetrics") {
          return {
            cssVisualViewport: { pageX: 0, pageY: 0, clientWidth: 1200, clientHeight: 800 },
            cssContentSize: { width: 1200, height: 2400 },
            contentSize: { width: 2400, height: 4800 },
          };
        }
        if (method === "Page.captureScreenshot") {
          return { data: "Q0RQX1NDUkVFTlNIT1Q=" };
        }
        if (method === "Page.getFrameTree") {
          return {
            frameTree: {
              frame: { id: "F_MAIN", url: "https://example.com/app" },
              childFrames: [{ frame: { id: "F_CHILD", url: "https://iframe.example.com/widget" } }],
            },
          };
        }
        if (method === "Accessibility.getFullAXTree") {
          return {
            nodes: [
              { nodeId: "1", role: { value: "button" }, name: { value: "Submit" }, backendDOMNodeId: 10 },
              {
                nodeId: "2",
                role: { value: "textbox" },
                name: { value: "Password" },
                value: { value: "super-secret-123" },
                backendDOMNodeId: 11,
              },
            ],
          };
        }
        return {};
      },
      onEvent: { addListener: (fn) => debuggerEventListeners.push(fn) },
      onDetach: { addListener: (fn) => debuggerDetachListeners.push(fn) },
    },
    alarms: { create() {}, onAlarm: { addListener() {} } },
    commands: { onCommand: { addListener() {} } },
  };

  return {
    chromeApi,
    debuggerCalls,
    attachedTabs,
    sentTabMessages,
    tabUpdates,
    executedScripts,
    emitDebuggerEvent: (tabId, method, params) => {
      for (const fn of debuggerEventListeners) fn({ tabId }, method, params);
    },
    emitDebuggerDetach: (tabId) => {
      attachedTabs.delete(tabId);
      for (const fn of debuggerDetachListeners) fn({ tabId }, "target_closed");
    },
    setDebuggerGranted: (v) => {
      debuggerGranted = v;
    },
  };
}

class MockWebSocket {
  constructor(url) {
    this.url = url;
    this.readyState = 1;
    this.sent = [];
    MockWebSocket.last = this;
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.readyState = 3;
  }
}

test("protocol v1.1 ops allowlist, alias normalization, and strict forbidden ops", () => {
  for (const op of [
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
    "hover",
    "select_option",
    "select",
    "drag",
    "dblclick",
    "dbl_click",
    "right_click",
    "handle_dialog",
    "paste_rich",
    "wait_for_selector",
  ]) {
    assert.equal(isAllowedOp(op), true, `expected ${op} allowed`);
    assert.equal(ALLOWED_OPS.has(op), true);
  }

  assert.equal(normalizeCommandOp("select"), "select_option");
  assert.equal(normalizeCommandOp("dbl_click"), "dblclick");

  for (const forbidden of ["eval_js", "evaluate", "cookies", "get_cookies", "set_cookies", "cdp_send"]) {
    assert.equal(isAllowedOp(forbidden), false, `expected ${forbidden} blocked`);
  }
  assert.ok(EXTENSION_CAPABILITIES.includes("atomic_commands_v1"));
  assert.ok(EXTENSION_CAPABILITIES.includes("atomic_commands_v1_1"));
});

test("WebCrypto HMAC-SHA256 matches Node crypto and wire frame bounds are enforced", async () => {
  const secret = "fabushi-loopback-secret-0123456789";
  const nonce = "nonce-abc";
  const extId = "ext-id-123";
  const devId = "dev-id-456";
  const expected = createHmac("sha256", secret)
    .update(`${nonce}:${extId}:${devId}`)
    .digest("hex");

  const actual = await hmacSha256Hex(secret, `${nonce}:${extId}:${devId}`);
  assert.equal(actual, expected);

  const hello = await buildAuthHelloFrame({
    extensionId: extId,
    deviceId: devId,
    transportMode: "local",
    sessionSecret: secret,
    nonce,
  });
  assert.equal(hello.type, "auth_hello");
  assert.deepEqual(hello.auth, { kind: "hmac_sha256", mac: expected });

  const encoded = encodeWireFrameBounded(hello);
  const parsed = parseWireFrameBounded(encoded);
  assert.equal(parsed.type, "auth_hello");

  const oversized = JSON.stringify({ type: "ping", pad: "x".repeat(MAX_WIRE_FRAME_BYTES + 16) });
  assert.throws(() => parseWireFrameBounded(oversized), /exceeds/);
});

test("SSRF blocking, presence URL sanitization, and zero query-string WS URL validation", () => {
  const blockedUrls = [
    "http://127.0.0.1/admin",
    "http://localhost:8080/secret",
    "http://169.254.169.254/latest/meta-data/",
    "http://10.0.0.1/internal",
    "http://172.16.5.10/",
    "http://192.168.1.1/",
    "http://100.64.0.1/",
    "http://2130706433/",
    "http://0x7f000001/",
    "http://0177.0.0.1/",
    "http://[::1]/",
    "http://[::ffff:127.0.0.1]/",
    "http://metadata.google.internal/",
    "file:///etc/passwd",
    "javascript:alert(1)",
    "https://user:pass@example.com/path",
  ];
  for (const url of blockedUrls) {
    const res = validateNavigationUrl(url);
    assert.equal(res.ok, false, `expected blocked: ${url}`);
  }

  assert.equal(isBlockedPrivateOrSpecialHost("example.com"), false);
  assert.equal(validateNavigationUrl("https://example.com/docs").ok, true);
  assert.equal(
    validateNavigationUrl("https://evil.example.com/x", ["*.example.com"]).code,
    "origin_blocked"
  );

  // Presence URL strips query, fragment, and userinfo
  assert.equal(
    sanitizePresenceUrl("https://alice:pw@example.com/page?token=secret#frag"),
    "https://example.com/page"
  );
  assert.equal(sanitizePresenceUrl("chrome://settings"), null);

  // WS URLs strictly forbid query strings (?token=...)
  assert.equal(validateLoopbackWsUrl("ws://127.0.0.1:41234/v1/fabushi/ext"), "ws://127.0.0.1:41234/v1/fabushi/ext");
  assert.equal(validateLoopbackWsUrl("ws://127.0.0.1:41234/v1/fabushi/ext?token=abc"), null);
  assert.equal(validateLoopbackWsUrl("ws://127.0.0.1:19222/ext/ws"), null);
  assert.equal(
    validateRemoteWsUrl("wss://hub.fabushi.ai/api/v1/fabushi/browser/bridge"),
    "wss://hub.fabushi.ai/api/v1/fabushi/browser/bridge"
  );
  assert.equal(validateRemoteWsUrl("wss://hub.fabushi.ai/api/v1/fabushi/browser/bridge?token=jwt"), null);
});

test("5+1 value-bound approvals forbid always on sensitive kinds and produce stable args_hash", async () => {
  assert.equal(validateApprovalDecision("site", "always").ok, true);
  for (const sensitive of ["password", "payment", "sign_in", "download", "prompt_injection"]) {
    assert.equal(validateApprovalDecision(sensitive, "always").ok, false);
    assert.equal(validateApprovalDecision(sensitive, "once").ok, true);
    assert.equal(validateApprovalDecision(sensitive, "deny").ok, true);
  }
  const h1 = await computeApprovalArgsHash("site", "https://EXAMPLE.com/foo", { op: "click", tab_id: 1 });
  const h2 = await computeApprovalArgsHash("site", "https://example.com/bar", { op: "click", tab_id: 1 });
  assert.equal(h1, h2);
  assert.equal(h1.length, 64);
});

test("refcounted debugger engine deduplicates attach, supports silent background screenshots, dialogs & AXTree redaction", async () => {
  const mock = createMockChrome({ debuggerGranted: true });
  const dbg = createDebuggerEngine(mock.chromeApi);

  // Concurrent acquires deduplicate chrome.debugger.attach to 1 call
  await Promise.all([dbg.acquire(42), dbg.acquire(42)]);
  assert.equal(dbg.getRefCount(42), 2);
  assert.equal(dbg.isAttached(42), true);
  assert.equal(mock.debuggerCalls.filter((c) => c.kind === "attach").length, 1);

  // First release keeps debugger attached (refcount 1)
  await dbg.release(42);
  assert.equal(dbg.getRefCount(42), 1);
  assert.equal(mock.debuggerCalls.filter((c) => c.kind === "detach").length, 0);

  // Final release detaches cleanly
  await dbg.release(42);
  assert.equal(dbg.getRefCount(42), 0);
  assert.equal(dbg.isAttached(42), false);
  assert.equal(mock.debuggerCalls.filter((c) => c.kind === "detach").length, 1);

  // Background screenshot scales by 1/dpr and uses captureBeyondViewport for full_page without activating tab
  const shot = await dbg.captureBackgroundScreenshot(42, { fullPage: true, devicePixelRatio: 2 });
  assert.equal(shot.png_base64, "Q0RQX1NDUkVFTlNIT1Q=");
  assert.equal(shot.css_pixel_scale, 0.5);
  assert.equal(shot.background_capture, true);
  assert.equal(mock.tabUpdates.length, 0);
  const captureCall = mock.debuggerCalls.find((c) => c.method === "Page.captureScreenshot");
  assert.equal(captureCall.params.captureBeyondViewport, true);
  assert.equal(captureCall.params.clip.scale, 0.5);

  // JS dialog tracking & Page.handleJavaScriptDialog
  mock.emitDebuggerEvent(42, "Page.javascriptDialogOpening", {
    type: "confirm",
    message: "Delete item?",
    url: "https://example.com/items?secret=1",
  });
  assert.deepEqual(dbg.getActiveDialog(42), {
    dialog_type: "confirm",
    message: "Delete item?",
    url: "https://example.com/items",
  });
  const dlgRes = await dbg.handleDialog(42, { accept: true });
  assert.equal(dlgRes.handled, true);
  assert.equal(dbg.getActiveDialog(42), null);

  // Accessibility.getFullAXTree across frames redacts password values
  const ax = await dbg.captureFullAXTree(42, { allFrames: true });
  assert.equal(ax.frame_count, 2);
  const pwNode = ax.ax_nodes.find((n) => n.name === "Password");
  assert.ok(pwNode);
  assert.equal(pwNode.is_password, true);
  assert.equal(pwNode.value, undefined);

  // Clipboard shortcuts blocked in parseKeyChord
  assert.throws(() => parseKeyChord("Control+v"), /clipboard/i);
  assert.throws(() => parseKeyChord("Meta+c"), /clipboard/i);
  assert.equal(parseKeyChord("Control+Enter").keyDef.key, "Enter");
});

test("bridge controller routes v1.1 commands, trusted CDP input, silent screenshots, dialog_blocked & emergency stop", async () => {
  const mock = createMockChrome({
    debuggerGranted: true,
    tabs: [
      { id: 10, windowId: 1, url: "https://example.com/dashboard?tok=123", title: "Dash", active: false },
    ],
  });

  const ctrl = createBridgeController({
    chromeApi: mock.chromeApi,
    WebSocketCtor: MockWebSocket,
  });

  // Configure pre-approved site + sharing enabled + manual loopback pairing
  ctrl.runtime.shareEnabled = true;
  ctrl.runtime.policy.default_policy = "ask_on_new_site";
  ctrl.runtime.policy.allowed_origins = ["https://example.com"];
  ctrl.runtime.transportMode = "local";
  ctrl.runtime.wsUrl = "ws://127.0.0.1:41234/v1/fabushi/ext";
  ctrl.runtime.sessionSecret = "test-secret-xyz";
  ctrl.runtime.deviceId = "dev-test-1";

  const ws = new MockWebSocket(ctrl.runtime.wsUrl);
  ctrl.runtime.ws = ws;
  ctrl.runtime.status = "authenticating";

  // 1. Handshake auth_challenge -> auth_hello -> auth_ok
  await ctrl.handleIncomingFrame({
    type: "auth_challenge",
    nonce: "n123",
    protocol_version: 1,
    host_id: "desktop-1",
  });
  const helloSent = ws.sent.find((f) => f.type === "auth_hello");
  assert.ok(helloSent);
  assert.ok(helloSent.capabilities.includes("atomic_commands_v1_1"));

  await ctrl.handleIncomingFrame({
    type: "auth_ok",
    session_id: "sess-1",
    heartbeat_ms: 25000,
    presence_ttl_ms: 75000,
  });
  assert.equal(ctrl.runtime.status, "connected");
  // Clean up heartbeat timer at end
  try {
    // 2. Background screenshot on inactive tab NEVER calls chrome.tabs.update({ active: true })
    await ctrl.handleIncomingFrame({
      type: "command",
      request_id: "req-shot",
      command: { op: "screenshot", tab_id: 10, full_page: true },
    });
    const shotRes = ws.sent.find((f) => f.type === "result" && f.request_id === "req-shot");
    assert.equal(shotRes.ok, true);
    assert.equal(shotRes.data.background_capture, true);
    assert.equal(shotRes.facts.sanitized_url, "https://example.com/dashboard");
    assert.equal(mock.tabUpdates.length, 0);

    // 3. Trusted dblclick, right_click, hover, drag, select alias, paste_rich, wait_for_selector, all_frames snapshot
    for (const [reqId, command] of [
      ["req-dbl", { op: "dblclick", tab_id: 10, target: { kind: "css", css: "#btn" } }],
      ["req-rclick", { op: "right_click", tab_id: 10, target: { kind: "css", css: "#btn" } }],
      ["req-hover", { op: "hover", tab_id: 10, target: { kind: "css", css: "#menu" } }],
      ["req-drag", { op: "drag", tab_id: 10, source: { kind: "css", css: "#a" }, target: { kind: "css", css: "#b" } }],
      ["req-sel", { op: "select", tab_id: 10, target: { kind: "css", css: "#country" }, value: "US" }],
      ["req-paste", { op: "paste_rich", tab_id: 10, target: { kind: "css", css: "#editor" }, text: "Hi", html: "<b>Hi</b>" }],
      ["req-wait", { op: "wait_for_selector", tab_id: 10, target: { kind: "css", css: "#ready" }, state: "visible" }],
      ["req-snap", { op: "snapshot", tab_id: 10, scope: "viewport", all_frames: true }],
      ["req-type", { op: "type", tab_id: 10, target: { kind: "css", css: "#name" }, text: "hello world", clear_first: true }],
    ]) {
      await ctrl.handleIncomingFrame({ type: "command", request_id: reqId, command });
      const res = ws.sent.find((f) => f.type === "result" && f.request_id === reqId);
      assert.equal(res.ok, true, `command ${reqId} (${command.op}) failed: ${res.error_message}`);
    }

    const snapRes = ws.sent.find((f) => f.request_id === "req-snap");
    assert.equal(snapRes.data.frame_count, 2);
    assert.ok(Array.isArray(snapRes.data.ax_nodes));

    const typeRes = ws.sent.find((f) => f.request_id === "req-type");
    assert.equal(typeRes.data.fill_outcome, "exact");
    assert.equal(typeRes.data.trusted, true);

    // 4. Forbidden ops (eval_js, cookies) strictly rejected
    await ctrl.handleIncomingFrame({
      type: "command",
      request_id: "req-eval",
      command: { op: "eval_js", tab_id: 10, code: "1+1" },
    });
    const evalRes = ws.sent.find((f) => f.request_id === "req-eval");
    assert.equal(evalRes.ok, false);
    assert.equal(evalRes.error_code, "unsupported");

    // 5. Native JS dialog reports dialog_blocked instead of hanging, and handle_dialog resolves it
    mock.emitDebuggerEvent(10, "Page.javascriptDialogOpening", {
      type: "alert",
      message: "Session warning",
      url: "https://example.com/dashboard",
    });
    await ctrl.handleIncomingFrame({
      type: "command",
      request_id: "req-blocked",
      command: { op: "click", tab_id: 10, target: { kind: "css", css: "#btn" } },
    });
    const blockedRes = ws.sent.find((f) => f.request_id === "req-blocked");
    assert.equal(blockedRes.ok, false);
    assert.equal(blockedRes.error_code, "dialog_blocked");
    assert.equal(blockedRes.facts.dialog_blocked.dialog_type, "alert");

    await ctrl.handleIncomingFrame({
      type: "command",
      request_id: "req-dlg",
      command: { op: "handle_dialog", tab_id: 10, accept: true },
    });
    const dlgRes = ws.sent.find((f) => f.request_id === "req-dlg");
    assert.equal(dlgRes.ok, true);
    assert.equal(dlgRes.data.handled, true);

    // 6. Untrusted content script cannot invoke privileged popup messages
    const spoofed = await ctrl.handleRuntimeMessage(
      { type: "popup:toggle_share", enabled: true },
      { id: mock.chromeApi.runtime.id, tab: { id: 10 } }
    );
    assert.equal(spoofed.ok, false);

    // 7. Emergency stop disables sharing and detaches debuggers
    await ctrl.triggerEmergencyStop("test kill", "test", true);
    assert.equal(ctrl.runtime.shareEnabled, false);
    assert.equal(ctrl.debuggerEngine.isAttached(10), false);
  } finally {
    ctrl.disconnectSocket("disconnected");
  }
});
