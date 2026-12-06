//! Canonical idempotent v2 Fabushi WebMCP JS bridge (`FABUSHI_WEBMCP_BRIDGE_JS`).
//!
//! Solves the WKWebView `AtDocumentStart` vs `/js/telegram-web-app.js` shim overwrite bug,
//! the cold-start `discover` race, and missing MCP resource registration/reading.

pub use super::sdk_relay_js::render_iframe_host_relay_js;

/// Monotonic version of the canonical Fabushi WebMCP browser bridge.
pub const FABUSHI_WEBMCP_BRIDGE_VERSION: u32 = 2;

/// Idempotent v2 WebMCP + `window.FabushiMiniApp` + `navigator.modelContext` +
/// `window.__GPUI_WEBMCP__` browser bridge shared across native WebView boot injection
/// and `/js/telegram-web-app.js`.
pub const FABUSHI_WEBMCP_BRIDGE_JS: &str = r#"(function () {
  if (window.__FABUSHI_WEBMCP_BRIDGE_V__ && window.__FABUSHI_WEBMCP_BRIDGE_V__ >= 2) return;
  window.__FABUSHI_WEBMCP_BRIDGE_V__ = 2;

  var isTopFrame = (window === window.top);
  function hasTgAppFrame() {
    try {
      return !!(document && document.getElementById && document.getElementById('tg-app-frame')) || !!window.__GPUI_WEBMCP_HOST_WRAPPER__;
    } catch (_) { return !!window.__GPUI_WEBMCP_HOST_WRAPPER__; }
  }
  function currentUrl() {
    try { return String((window.location && window.location.href) || ''); } catch (_) { return ''; }
  }
  function currentOrigin() {
    try {
      var o = String((window.location && window.location.origin) || '');
      return (o && o !== 'null') ? o : '';
    } catch (_) { return ''; }
  }
  function postBridgeEvent(eventType, eventData) {
    try {
      var serialized = typeof eventData === 'string' ? eventData : JSON.stringify(eventData == null ? {} : eventData);
      if (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') {
        window.TelegramWebviewProxy.postEvent(String(eventType || ''), serialized);
        return;
      }
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.telegramWebviewProxy) {
        window.webkit.messageHandlers.telegramWebviewProxy.postMessage({ eventType: String(eventType || ''), eventData: serialized });
        return;
      }
      if (!isTopFrame && window.parent && window.parent !== window) {
        window.parent.postMessage({ type: 'telegram_web_app_event', eventType: String(eventType || ''), eventData: serialized }, '*');
      }
    } catch (_) {}
  }

  var existing = window.__GPUI_WEBMCP__ || {};
  if (existing._isHostWrapper || existing._isEarlyShim) {
    return;
  }
  var toolsMap = Object.create(null);
  if (existing._tools && typeof existing._tools === 'object') {
    Object.keys(existing._tools).forEach(function (k) { toolsMap[k] = existing._tools[k]; });
  }
  var resourcesMap = Object.create(null);
  if (existing._resources && typeof existing._resources === 'object') {
    Object.keys(existing._resources).forEach(function (k) { resourcesMap[k] = existing._resources[k]; });
  }
  var stateProvider = typeof existing._stateProvider === 'function' ? existing._stateProvider : null;
  var pageErrors = Array.isArray(existing._pageErrors) ? existing._pageErrors : [];
  var pendingToolWaiters = [], pendingResourceWaiters = [], readyWaiters = [];
  var toolsChangedTimer = null, appReady = false;
  var domReadyAt = (document.readyState === 'interactive' || document.readyState === 'complete') ? Date.now() : 0;
  var BUILTIN_NAMES = {
    get_state: true, page_inspect: true, page_click: true, page_fill: true,
    page_press_main_button: true, page_press_secondary_button: true
  };

  function pushPageError(msg) {
    var clean = String(msg || '').replace(/\s+/g, ' ').trim().slice(0, 240);
    if (!clean || (pageErrors.length && pageErrors[pageErrors.length - 1] === clean)) return;
    pageErrors.push(clean);
    if (pageErrors.length > 5) pageErrors.shift();
  }
  if (!window.__gpuiWebMcpErrorListenersInstalled) {
    window.__gpuiWebMcpErrorListenersInstalled = true;
    window.addEventListener('error', function (ev) {
      try { pushPageError((ev && ev.message) || (ev && ev.error && ev.error.message) || 'Page script error'); } catch (_) {}
    });
    window.addEventListener('unhandledrejection', function (ev) {
      try { var r = ev && ev.reason; pushPageError((r && r.message) ? r.message : String(r || 'Unhandled promise rejection')); } catch (_) {}
    });
  }

  function readVisibleToast() {
    try {
      var sels = ['#toast', '[role="alert"]', '.toast', '.error-banner'];
      for (var i = 0; i < sels.length; i++) {
        var el = document.querySelector(sels[i]);
        if (!el) continue;
        var cs = window.getComputedStyle ? window.getComputedStyle(el) : null;
        if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.opacity === '0')) continue;
        var txt = (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 240);
        if (txt) return txt;
      }
    } catch (_) {}
    return '';
  }
  function enrichSummary(summary) {
    var out = (summary && typeof summary === 'object') ? Object.assign({}, summary) : {};
    var toast = readVisibleToast();
    if (toast && !out.visible_toast) out.visible_toast = toast;
    if (pageErrors.length && !out.page_errors) out.page_errors = pageErrors.slice();
    return out;
  }
  function readStateSummary() {
    try {
      if (typeof stateProvider === 'function') {
        var provided = stateProvider();
        if (provided && typeof provided === 'object') return enrichSummary(provided);
      }
      if (window.STATE && typeof window.STATE === 'object') return enrichSummary(window.STATE);
    } catch (_) {}
    return enrichSummary({ kind: 'external_webview', title: document.title || '', url: currentUrl() });
  }
  function inspectPage() {
    var controls = [];
    try {
      var nodes = document.querySelectorAll('button, a, input, select, textarea, [role="button"], .chip');
      for (var i = 0; i < nodes.length && controls.length < 48; i++) {
        var el = nodes[i];
        controls.push({
          index: i, tag: (el.tagName || '').toLowerCase(), id: el.id || null,
          type: el.type || null, placeholder: el.placeholder || null,
          text: (el.innerText || el.textContent || el.value || '').trim().slice(0, 64), disabled: !!el.disabled
        });
      }
    } catch (_) {}
    var res = { title: document.title || '', controls: controls, state_summary: readStateSummary() };
    var toast = readVisibleToast();
    if (toast) res.visible_toast = toast;
    if (pageErrors.length) res.page_errors = pageErrors.slice();
    return res;
  }
  function builtins() {
    return {
      get_state: {
        name: 'get_state', description: '读取当前页面运行状态或摘要',
        inputSchema: { type: 'object', properties: {} }, annotations: { readOnlyHint: true },
        execute: function () { return readStateSummary(); }
      },
      page_inspect: {
        name: 'page_inspect', description: '探测当前页面可交互控件与结构',
        inputSchema: { type: 'object', properties: {} }, annotations: { readOnlyHint: true },
        execute: function () { return inspectPage(); }
      },
      page_click: {
        name: 'page_click', description: '点击匹配 selector 或文案的控件',
        inputSchema: { type: 'object', properties: { selector: { type: 'string' }, text: { type: 'string' } } },
        execute: function (args) {
          var a = args || {}, t = a.selector ? document.querySelector(String(a.selector)) : null;
          if (!t && a.text) {
            var needle = String(a.text).trim();
            var els = document.querySelectorAll('button, a, [role="button"], .chip, .card, .btn');
            for (var i = 0; i < els.length; i++) {
              if ((els[i].innerText || els[i].textContent || '').indexOf(needle) !== -1) { t = els[i]; break; }
            }
          }
          if (!t) throw new Error('未找到可点击目标元素');
          t.click();
          return { clicked: (t.innerText || t.id || t.tagName || '').trim().slice(0, 80), state: readStateSummary() };
        }
      },
      page_fill: {
        name: 'page_fill', description: '填写输入框或更新组件值',
        inputSchema: { type: 'object', required: ['value'], properties: { selector: { type: 'string' }, widget_id: { type: 'string' }, value: {} } },
        execute: function (args) {
          var a = args || {};
          if (a.widget_id && typeof window.dispatchAction === 'function') {
            return Promise.resolve(window.dispatchAction('widget_event', a.widget_id, a.value)).then(function () {
              return { updated_widget: a.widget_id, state: readStateSummary() };
            });
          }
          var inp = a.selector ? document.querySelector(String(a.selector)) : document.querySelector('input, textarea, select');
          if (!inp) throw new Error('未找到输入框');
          inp.value = a.value == null ? '' : String(a.value);
          inp.dispatchEvent(new Event('input', { bubbles: true }));
          inp.dispatchEvent(new Event('change', { bubbles: true }));
          return { filled: inp.id || inp.tagName, value: inp.value, state: readStateSummary() };
        }
      },
      page_press_main_button: {
        name: 'page_press_main_button', description: '触发 MainButton 点击',
        inputSchema: { type: 'object', properties: {} },
        execute: function () {
          if (window.Telegram && window.Telegram.WebApp && window.Telegram.WebApp.MainButton && window.Telegram.WebApp.MainButton._fireClick) {
            window.Telegram.WebApp.MainButton._fireClick();
          }
          return { pressed: 'main_button', state: readStateSummary() };
        }
      },
      page_press_secondary_button: {
        name: 'page_press_secondary_button', description: '触发 SecondaryButton 点击',
        inputSchema: { type: 'object', properties: {} },
        execute: function () {
          if (window.Telegram && window.Telegram.WebApp && window.Telegram.WebApp.SecondaryButton && window.Telegram.WebApp.SecondaryButton._fireClick) {
            window.Telegram.WebApp.SecondaryButton._fireClick();
          }
          return { pressed: 'secondary_button', state: readStateSummary() };
        }
      }
    };
  }

  function hasNonBuiltinTools() {
    return Object.keys(toolsMap).some(function (k) { return !BUILTIN_NAMES[k]; });
  }
  function listDescriptors() {
    var merged = Object.create(null), b = builtins();
    Object.keys(b).forEach(function (k) { merged[k] = b[k]; });
    Object.keys(toolsMap).forEach(function (k) { merged[k] = toolsMap[k]; });
    return Object.keys(merged).map(function (name) {
      var t = merged[name];
      var ann = (t && t.annotations && typeof t.annotations === 'object') ? t.annotations : {};
      return {
        name: String(t.name || name),
        title: t.title ? String(t.title) : null,
        description: String(t.description || ''),
        input_schema: t.inputSchema || t.input_schema || { type: 'object', properties: {} },
        read_only: !!(ann.readOnlyHint || ann.read_only || t.read_only),
        destructive: !!(ann.destructiveHint || ann.destructive || t.destructive),
        idempotent: !!(ann.idempotentHint || ann.idempotent || t.idempotent),
        requires_approval: String(ann.requires_approval || t.requires_approval || 'never'),
        intents: Array.isArray(t.intents) ? t.intents.map(String) : [],
        examples: Array.isArray(t.examples) ? t.examples.map(String) : [],
        execution_surface: String(t.execution_surface || 'web_mcp'),
        ui_mode: String(t.ui_mode || 'pip')
      };
    });
  }
  function listResourceDescriptors() {
    return Object.keys(resourcesMap).map(function (uri) {
      var r = resourcesMap[uri];
      return {
        uri: String(r.uri || uri), name: String(r.name || uri),
        description: String(r.description || ''),
        mime_type: String(r.mimeType || r.mime_type || 'application/json'),
        read_only: r.readOnly !== false && r.read_only !== false,
        inline_preview: r.inline_preview != null ? String(r.inline_preview) : null
      };
    });
  }

  function wakeReadyWaiters() {
    readyWaiters.splice(0, readyWaiters.length).forEach(function (w) {
      if (w.timer) clearTimeout(w.timer);
      try { w.resolve(); } catch (_) {}
    });
  }
  function waitForDiscoveryReady(maxWaitMs) {
    if (appReady || hasNonBuiltinTools()) return Promise.resolve();
    var budget = Math.min(Math.max(Number(maxWaitMs || 1200), 50), 1200);
    return new Promise(function (resolve) {
      var entry = { resolve: resolve, timer: null };
      entry.timer = setTimeout(function () {
        readyWaiters = readyWaiters.filter(function (w) { return w !== entry; });
        resolve();
      }, budget);
      readyWaiters.push(entry);
    });
  }
  function wakeToolWaiters(toolName) {
    if (!pendingToolWaiters.length) return;
    pendingToolWaiters = pendingToolWaiters.filter(function (w) {
      var found = toolsMap[w.toolName] || builtins()[w.toolName];
      if ((w.toolName === toolName || found) && found && typeof found.execute === 'function') {
        if (w.timer) clearTimeout(w.timer);
        try { w.resolve(found); } catch (_) {}
        return false;
      }
      return true;
    });
  }
  function waitForTool(toolName, maxWaitMs) {
    var existingTool = toolsMap[toolName] || builtins()[toolName];
    if (existingTool && typeof existingTool.execute === 'function') return Promise.resolve(existingTool);
    var budget = Number(maxWaitMs || 2500);
    if (domReadyAt > 0 && document.readyState === 'complete' && (Date.now() - domReadyAt) > 1200) budget = Math.min(budget, 1200);
    return new Promise(function (resolve) {
      var entry = { toolName: String(toolName || ''), resolve: resolve, timer: null };
      entry.timer = setTimeout(function () {
        pendingToolWaiters = pendingToolWaiters.filter(function (item) { return item !== entry; });
        resolve(toolsMap[entry.toolName] || builtins()[entry.toolName] || null);
      }, budget);
      pendingToolWaiters.push(entry);
    });
  }
  function wakeResourceWaiters(uri) {
    if (!pendingResourceWaiters.length) return;
    pendingResourceWaiters = pendingResourceWaiters.filter(function (w) {
      var found = resourcesMap[w.uri];
      if ((w.uri === uri || found) && found && typeof found.read === 'function') {
        if (w.timer) clearTimeout(w.timer);
        try { w.resolve(found); } catch (_) {}
        return false;
      }
      return true;
    });
  }
  function waitForResource(uri, maxWaitMs) {
    var found = resourcesMap[uri];
    if (found && typeof found.read === 'function') return Promise.resolve(found);
    if (appReady) return Promise.resolve(null);
    return new Promise(function (resolve) {
      var entry = { uri: String(uri || ''), resolve: resolve, timer: null };
      entry.timer = setTimeout(function () {
        pendingResourceWaiters = pendingResourceWaiters.filter(function (item) { return item !== entry; });
        resolve(resourcesMap[entry.uri] || null);
      }, Math.min(Number(maxWaitMs || 1200), 1500));
      pendingResourceWaiters.push(entry);
    });
  }

  function scheduleToolsChanged() {
    if (toolsChangedTimer) clearTimeout(toolsChangedTimer);
    toolsChangedTimer = setTimeout(function () {
      toolsChangedTimer = null;
      var payload = { url: currentUrl(), observed_origin: currentOrigin(), app_ready: appReady, tools: listDescriptors(), resources: listResourceDescriptors() };
      if (!isTopFrame && window.parent && window.parent !== window) {
        try { window.parent.postMessage(Object.assign({ type: 'gpui_webmcp_tools_changed' }, payload), '*'); } catch (_) {}
      } else if (!hasTgAppFrame()) {
        postBridgeEvent('gpui_webmcp_tools_changed', Object.assign({ in_iframe: false }, payload));
      }
    }, 0);
  }
  function emitReadySignal() {
    var payload = {
      url: currentUrl(), observed_origin: currentOrigin(), app_ready: appReady,
      tools: listDescriptors(), resources: listResourceDescriptors(), state_summary: readStateSummary()
    };
    if (!isTopFrame && window.parent && window.parent !== window) {
      try { window.parent.postMessage(Object.assign({ type: 'gpui_webmcp_ready' }, payload), '*'); } catch (_) {}
      return true;
    }
    if (hasTgAppFrame()) return false;
    postBridgeEvent('__gpui_webmcp_page_ready', Object.assign({ in_iframe: false }, payload));
    return true;
  }

  function clearObjectInPlace(obj) { Object.keys(obj).forEach(function (k) { delete obj[k]; }); }
  function registerToolInner(def, notify) {
    if (!def || !def.name || typeof def.execute !== 'function') return;
    var name = String(def.name);
    toolsMap[name] = def;
    wakeToolWaiters(name);
    if (!BUILTIN_NAMES[name]) wakeReadyWaiters();
    if (notify) scheduleToolsChanged();
  }
  function registerTool(def) { registerToolInner(def, true); }
  function registerTools(list) {
    if (!Array.isArray(list)) return;
    for (var i = 0; i < list.length; i++) registerToolInner(list[i], false);
    scheduleToolsChanged();
  }
  function unregisterTool(name) { delete toolsMap[String(name || '')]; scheduleToolsChanged(); }
  function registerResource(def) {
    if (!def || !def.uri || typeof def.read !== 'function') return;
    var uri = String(def.uri);
    resourcesMap[uri] = def;
    wakeResourceWaiters(uri);
    scheduleToolsChanged();
  }
  function unregisterResource(uri) { delete resourcesMap[String(uri || '')]; scheduleToolsChanged(); }
  function setStateProvider(fn) {
    stateProvider = typeof fn === 'function' ? fn : null;
    if (window.__GPUI_WEBMCP__ && !window.__GPUI_WEBMCP__._isHostWrapper) window.__GPUI_WEBMCP__._stateProvider = stateProvider;
  }
  function reportStatus(statusOrSummary) {
    var payload = typeof statusOrSummary === 'string'
      ? { status_text: statusOrSummary }
      : ((statusOrSummary && typeof statusOrSummary === 'object') ? Object.assign({}, statusOrSummary) : {});
    if (!isTopFrame && window.parent && window.parent !== window) {
      try { window.parent.postMessage({ type: 'gpui_webmcp_state_update', observed_origin: currentOrigin(), payload: payload }, '*'); } catch (_) {}
    } else {
      postBridgeEvent('webmcp_state_update', payload);
    }
  }
  function notifyReady() { appReady = true; wakeReadyWaiters(); emitReadySignal(); }

  var mc = {
    version: 2, registerTool: registerTool, registerTools: registerTools, unregisterTool: unregisterTool,
    registerResource: registerResource, unregisterResource: unregisterResource,
    provideContext: function (c) {
      clearObjectInPlace(toolsMap);
      var arr = (c && Array.isArray(c.tools)) ? c.tools : [];
      for (var i = 0; i < arr.length; i++) registerToolInner(arr[i], false);
      if (c && Array.isArray(c.resources)) {
        clearObjectInPlace(resourcesMap);
        for (var j = 0; j < c.resources.length; j++) {
          var r = c.resources[j];
          if (r && r.uri && typeof r.read === 'function') resourcesMap[String(r.uri)] = r;
        }
      }
      if (c && typeof c.getState === 'function') setStateProvider(c.getState);
      scheduleToolsChanged();
    },
    clearContext: function () { clearObjectInPlace(toolsMap); clearObjectInPlace(resourcesMap); setStateProvider(null); scheduleToolsChanged(); },
    setStateProvider: setStateProvider, reportStatus: reportStatus, notifyReady: notifyReady
  };
  try {
    if (!navigator.modelContext) Object.defineProperty(navigator, 'modelContext', { value: mc, configurable: true });
    else Object.assign(navigator.modelContext, mc);
  } catch (_) {}

  window.FabushiMiniApp = Object.assign(window.FabushiMiniApp || {}, {
    version: 2, modelContext: mc, registerTool: registerTool, registerTools: registerTools,
    unregisterTool: unregisterTool, provideContext: mc.provideContext, clearContext: mc.clearContext,
    registerResource: registerResource, unregisterResource: unregisterResource,
    setStateProvider: setStateProvider, reportStatus: reportStatus, notifyReady: notifyReady,
    listTools: listDescriptors, listResources: listResourceDescriptors, getState: readStateSummary
  });

  if (!window.__GPUI_WEBMCP__ || !window.__GPUI_WEBMCP__._isHostWrapper) {
    window.__GPUI_WEBMCP__ = {
      _version: 2, _isEarlyShim: true, _tools: toolsMap, _resources: resourcesMap,
      _stateProvider: stateProvider, _pageErrors: pageErrors,
      discover: listDescriptors, listResources: listResourceDescriptors, readState: readStateSummary,
      checkReady: emitReadySignal, isAppReady: function () { return appReady; },
      invoke: function (requestId, operation, toolName, args, replyTarget, replyOrigin) {
        function reply(ok, result, err) {
          var respPayload = {
            request_id: String(requestId || ''), ok: !!ok, result: result == null ? {} : result,
            error: err ? String(err) : null,
            tools: (operation === 'discover' || !ok) ? listDescriptors() : [],
            resources: (operation === 'discover' || !ok) ? listResourceDescriptors() : [],
            state_summary: readStateSummary(), observed_origin: currentOrigin(),
            app_ready: appReady, control_mode: 'ai_controlling'
          };
          if (replyTarget && typeof replyTarget.postMessage === 'function') {
            var targetOrg = (replyOrigin && replyOrigin !== 'null') ? replyOrigin : '*';
            try {
              replyTarget.postMessage({ type: 'gpui_webmcp_response', request_id: respPayload.request_id, observed_origin: respPayload.observed_origin, payload: respPayload }, targetOrg);
              return;
            } catch (_) {}
          }
          postBridgeEvent('webmcp_response', respPayload);
        }
        try {
          if (operation === 'discover') {
            waitForDiscoveryReady(1200).then(function () {
              reply(true, { count: listDescriptors().length, resource_count: listResourceDescriptors().length, app_ready: appReady }, null);
            });
            return;
          }
          if (operation === 'get_state') { reply(true, readStateSummary(), null); return; }
          if (operation === 'request_takeover') {
            reply(true, { takeover_requested: true, reason: (args && args.reason) ? String(args.reason) : '' }, null);
            return;
          }
          if (operation === 'read_resource') {
            var uri = String((args && (args.resource_uri || args.uri)) || toolName || '');
            if (!uri) { reply(false, {}, '缺少资源 URI'); return; }
            waitForResource(uri, 1200).then(function (resObj) {
              if (!resObj || typeof resObj.read !== 'function') { reply(false, {}, '未注册的 WebMCP 资源: ' + uri); return; }
              try {
                Promise.resolve(resObj.read(args || {})).then(function (content) {
                  reply(true, { uri: uri, name: String(resObj.name || uri), mime_type: String(resObj.mimeType || resObj.mime_type || 'application/json'), content: content }, null);
                }).catch(function (e) { reply(false, {}, e && e.message ? e.message : String(e)); });
              } catch (e) { reply(false, {}, e && e.message ? e.message : String(e)); }
            });
            return;
          }
          var t = toolsMap[toolName] || builtins()[toolName];
          var execTool = function (tool) {
            if (!tool || typeof tool.execute !== 'function') { reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || '')); return; }
            try {
              Promise.resolve(tool.execute(args || {})).then(function (r) { reply(true, r, null); })
                .catch(function (e) { reply(false, {}, e && e.message ? e.message : String(e)); });
            } catch (e) { reply(false, {}, e && e.message ? e.message : String(e)); }
          };
          if (!t || typeof t.execute !== 'function') {
            if (toolName) { waitForTool(String(toolName), 2500).then(execTool); return; }
            reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || ''));
            return;
          }
          execTool(t);
        } catch (e) { reply(false, {}, e && e.message ? e.message : String(e)); }
      }
    };
  }

  if (!isTopFrame) {
    window.addEventListener('message', function (ev) {
      try {
        var d = typeof ev.data === 'string' ? JSON.parse(ev.data) : ev.data;
        if (!d || typeof d !== 'object') return;
        if (d.type === 'gpui_webmcp_invoke') {
          var target = ev.source || window.parent;
          var args = (d.arguments && typeof d.arguments === 'object') ? Object.assign({}, d.arguments) : {};
          if (d.resource_uri && !args.resource_uri) args.resource_uri = String(d.resource_uri);
          if (window.__GPUI_WEBMCP__ && typeof window.__GPUI_WEBMCP__.invoke === 'function') {
            window.__GPUI_WEBMCP__.invoke(d.request_id, d.operation, d.tool_name, args, target, ev.origin);
          }
        } else if (d.type === 'gpui_webmcp_ping_ready') {
          if (document.readyState === 'interactive' || document.readyState === 'complete') emitReadySignal();
        }
      } catch (_) {}
    });
    var sendUnready = function () {
      try {
        if (window.parent && window.parent !== window) {
          window.parent.postMessage({ type: 'gpui_webmcp_unready', url: currentUrl(), observed_origin: currentOrigin() }, '*');
        }
      } catch (_) {}
    };
    window.addEventListener('pagehide', sendUnready);
    window.addEventListener('beforeunload', sendUnready);
  }
  window.addEventListener('DOMContentLoaded', function () { domReadyAt = Date.now(); emitReadySignal(); });
  if (document.readyState === 'interactive' || document.readyState === 'complete') { domReadyAt = Date.now(); emitReadySignal(); }
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_js_contains_idempotency_guard_fabushi_sdk_and_resources() {
        assert_eq!(FABUSHI_WEBMCP_BRIDGE_VERSION, 2);
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("__FABUSHI_WEBMCP_BRIDGE_V__ >= 2"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("window.FabushiMiniApp"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("navigator.modelContext"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("registerResource"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("read_resource"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("notifyReady"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("waitForDiscoveryReady(1200)"));
        assert!(FABUSHI_WEBMCP_BRIDGE_JS.contains("observed_origin"));
        assert!(render_iframe_host_relay_js("https://example.com").contains("EXPECTED_ORIGIN"));
    }
}
