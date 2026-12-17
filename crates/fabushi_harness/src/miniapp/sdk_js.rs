//! Canonical idempotent v3 Fabushi WebMCP JS bridge (`FABUSHI_WEBMCP_BRIDGE_JS`).
//!
//! Provides idempotent `navigator.modelContext` + `window.FabushiMiniApp` + `window.__GPUI_WEBMCP__`,
//! `fabushi-app://` custom-scheme origin derivation, CSP-safe file attachment decoding & `DataTransfer`
//! `<input type="file">` injection (`page_upload_file`), and legacy `host.aiToolInvoke` fallback.

pub use super::sdk_relay_js::render_iframe_host_relay_js;

/// Monotonic version of the canonical Fabushi WebMCP browser bridge.
pub const FABUSHI_WEBMCP_BRIDGE_VERSION: u32 = 3;

/// Idempotent v3 WebMCP + `window.FabushiMiniApp` + `navigator.modelContext` +
/// `window.__GPUI_WEBMCP__` browser bridge shared across native WebView boot injection
/// and `/js/telegram-web-app.js`.
pub const FABUSHI_WEBMCP_BRIDGE_JS: &str = r#"(function () {
  if (window.__FABUSHI_WEBMCP_BRIDGE_V__ && window.__FABUSHI_WEBMCP_BRIDGE_V__ >= 3) return;
  window.__FABUSHI_WEBMCP_BRIDGE_V__ = 3;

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
      var loc = window.location;
      if (loc && String(loc.protocol || '').toLowerCase() === 'fabushi-app:') {
        var host = String(loc.host || loc.hostname || '').trim();
        if (!host && loc.href) {
          var m = String(loc.href).match(/^fabushi-app:\/\/([^\/?#]+)/i);
          if (m && m[1]) host = m[1];
        }
        if (host) return 'fabushi-app://' + host.toLowerCase();
      }
      var o = String((loc && loc.origin) || '');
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
  if (existing._isHostWrapper || (existing._isEarlyShim && existing._version >= 3)) {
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
  var pendingHostToolCalls = Object.create(null);
  var toolsChangedTimer = null, appReady = false;
  var domReadyAt = (document.readyState === 'interactive' || document.readyState === 'complete') ? Date.now() : 0;
  var BUILTIN_NAMES = {
    get_state: true, page_inspect: true, page_click: true, page_fill: true,
    page_upload_file: true, page_press_main_button: true, page_press_secondary_button: true
  };

  function toBytes(att) {
    if (!att || typeof att !== 'object') throw new Error('无效的文件附件对象');
    if (att.inline_content_available === false) {
      throw new Error('文件体积超出 WebMCP 内联字节上限，未携带完整内容: ' + String(att.file_name || att.name || 'file'));
    }
    if (att.content_base64 != null) {
      var b64 = String(att.content_base64);
      if (b64 !== '') {
        var bin = atob(b64);
        var bytes = new Uint8Array(bin.length);
        for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
        return bytes;
      }
      if (att.inline_content_available === true && String(att.encoding || '') === 'base64') {
        return new Uint8Array(0);
      }
    }
    var txt = att.text_preview != null ? String(att.text_preview) : (att.file_text != null ? String(att.file_text) : null);
    if (txt != null) {
      if (typeof TextEncoder !== 'undefined') return new TextEncoder().encode(txt);
      var out = new Uint8Array(txt.length);
      for (var j = 0; j < txt.length; j++) out[j] = txt.charCodeAt(j) & 0xff;
      return out;
    }
    throw new Error('文件附件缺少可解码内容: ' + String(att.file_name || att.name || 'file'));
  }
  function toFile(att) {
    var bytes = toBytes(att);
    var name = String((att && (att.file_name || att.name)) || 'attachment.bin');
    var mime = String((att && (att.mime_type || att.type)) || 'application/octet-stream');
    if (typeof File === 'function') return new File([bytes], name, { type: mime });
    var blob = new Blob([bytes], { type: mime });
    try { blob.name = name; } catch (_) {}
    return blob;
  }
  function wrapAttachment(raw) {
    var item = Object.assign({}, raw);
    item.toBytes = function () { return toBytes(item); };
    item.toFile = function () { return toFile(item); };
    return item;
  }
  function getFiles(args) {
    var a = (args && typeof args === 'object') ? args : {};
    var out = [];
    var pushRaw = function (item) {
      if (!item || typeof item !== 'object') return;
      var name = item.file_name || item.fileName || item.name;
      var b64 = item.content_base64 != null ? item.content_base64 : (item.file_base64 != null ? item.file_base64 : item.fileBase64);
      var txt = item.text_preview != null ? item.text_preview : (item.file_text != null ? item.file_text : item.fileText);
      if (!name && b64 == null && txt == null && !item.host_payload_ref && !item.native_chooser_armed) return;
      out.push(wrapAttachment({
        file_name: String(name || 'attachment.bin'),
        mime_type: String(item.mime_type || item.file_mime_type || item.fileMimeType || item.type || 'application/octet-stream'),
        size_bytes: Number(item.size_bytes != null ? item.size_bytes : (item.file_size_bytes != null ? item.file_size_bytes : 0)),
        sha256: item.sha256 ? String(item.sha256) : '',
        encoding: String(item.encoding || (b64 != null ? 'base64' : (txt != null ? 'utf8' : 'metadata_only'))),
        content_base64: b64 != null ? String(b64) : null,
        text_preview: txt != null ? String(txt) : null,
        inline_content_available: item.inline_content_available !== false && (b64 != null || txt != null),
        host_payload_ref: item.host_payload_ref ? String(item.host_payload_ref) : null,
        host_staged_available: item.host_staged_available === true,
        native_chooser_armed: item.native_chooser_armed === true
      }));
    };
    if (Array.isArray(a._fabushi_files)) {
      for (var i = 0; i < a._fabushi_files.length; i++) pushRaw(a._fabushi_files[i]);
    }
    if (!out.length && Array.isArray(a.files)) {
      for (var j = 0; j < a.files.length; j++) pushRaw(a.files[j]);
    }
    if (!out.length && a.file && typeof a.file === 'object') pushRaw(a.file);
    if (!out.length && (a.file_name || a.fileName || a.file_base64 || a.fileBase64 || a.file_text || a.fileText)) pushRaw(a);
    return out;
  }
  function resolveFileInputElement(selectorOrEl) {
    var inp = (typeof selectorOrEl === 'string' && selectorOrEl.trim())
      ? document.querySelector(selectorOrEl.trim())
      : (selectorOrEl && selectorOrEl.nodeType === 1 ? selectorOrEl : document.querySelector('input[type="file"]'));
    if (!inp || String(inp.tagName || '').toLowerCase() !== 'input' || String(inp.type || '').toLowerCase() !== 'file') {
      throw new Error('未找到可用的文件上传控件 (input[type="file"])');
    }
    return inp;
  }
  function attachFilesViaNativeChooser(selectorOrEl) {
    var inp = resolveFileInputElement(selectorOrEl);
    return new Promise(function (resolve, reject) {
      var done = false, captured = [];
      var snapFiles = function () {
        var out = [], list = inp.files;
        for (var k = 0; k < (list ? list.length : 0); k++) {
          var nf = list[k];
          out.push({ name: nf.name || '', size: nf.size || 0, type: nf.type || 'application/octet-stream' });
        }
        return out;
      };
      var finish = function (err) {
        if (done) return;
        done = true; clearTimeout(timer); inp.removeEventListener('change', onChange, true);
        if (err) { reject(err); return; }
        var uploaded = captured.length ? captured : snapFiles();
        if (!uploaded.length) { reject(new Error('原生文件选择器未返回任何文件')); return; }
        resolve({ uploaded: uploaded, target: inp.id || 'input[type=file]', mode: 'native_chooser' });
      };
      var onChange = function () { captured = snapFiles(); setTimeout(function () { finish(null); }, 25); };
      var timer = setTimeout(function () {
        if (captured.length || (inp.files && inp.files.length)) finish(null);
        else finish(new Error('等待原生文件选择器注入超时'));
      }, 3000);
      inp.addEventListener('change', onChange, true);
      try { inp.value = ''; } catch (_) {}
      inp.click();
    });
  }
  function attachFilesToInput(selectorOrEl, files) {
    var inp = resolveFileInputElement(selectorOrEl);
    var list = Array.isArray(files) ? files : [files];
    if (!list.length) throw new Error('未提供要附加的文件');
    if (typeof DataTransfer !== 'function') throw new Error('当前 WebView 不支持 DataTransfer 文件注入');
    var dt = new DataTransfer();
    var uploaded = [];
    for (var i = 0; i < list.length; i++) {
      var item = list[i];
      var f = (typeof File === 'function' && item instanceof File) ? item : toFile(item);
      dt.items.add(f);
      uploaded.push({ name: f.name || '', size: f.size || 0, type: f.type || 'application/octet-stream' });
    }
    inp.files = dt.files;
    inp.dispatchEvent(new Event('input', { bubbles: true }));
    inp.dispatchEvent(new Event('change', { bubbles: true }));
    return { uploaded: uploaded, target: inp.id || 'input[type=file]' };
  }

  function observeHostEmitState(msg) {
    try {
      var parsed = typeof msg === 'string' ? JSON.parse(msg) : msg;
      if (!parsed || parsed.method !== 'ai.emitState' || !parsed.params) return;
      var p = parsed.params;
      var res = (p.state && p.state.__aiToolResult) || p.lastToolResult || null;
      if (!res || typeof res !== 'object') return;
      var cid = String(res.callId || res.id || '');
      var entry = cid ? pendingHostToolCalls[cid] : null;
      if (!entry) return;
      delete pendingHostToolCalls[cid];
      if (entry.timer) clearTimeout(entry.timer);
      if (res.ok === false) entry.resolve({ ok: false, result: {}, error: String(res.error || 'Legacy host tool execution failed') });
      else entry.resolve({ ok: true, result: res.output !== undefined ? res.output : (res.result !== undefined ? res.result : {}), error: null });
    } catch (_) {}
  }
  var observedBridges = typeof WeakSet === 'function' ? new WeakSet() : null;
  function wrapHostPostMessage(target) {
    if (!target || typeof target.postMessage !== 'function') return;
    if ((observedBridges && observedBridges.has(target)) || target.__fabushiObserved) return;
    var orig = target.postMessage.bind(target);
    var wrapped = function (msg) { observeHostEmitState(msg); return orig(msg); };
    try {
      Object.defineProperty(target, 'postMessage', { value: wrapped, configurable: true, writable: true });
    } catch (_) {
      try { target.postMessage = wrapped; } catch (_e) {}
    }
    if (target.postMessage === wrapped) {
      if (observedBridges) observedBridges.add(target);
      try { Object.defineProperty(target, '__fabushiObserved', { value: true, configurable: true }); } catch (_) {}
    }
  }
  window.__FABUSHI_WEBMCP_OBSERVE_HOST_RPC__ = observeHostEmitState;
  function installLegacyHostResultObserver() {
    try { wrapHostPostMessage(window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fabushiHost); } catch (_) {}
    try { wrapHostPostMessage(window.FabushiNativeBridge); } catch (_) {}
  }
  function invokeLegacyHostTool(toolName, args) {
    if (typeof window.__fabushiHostReceive !== 'function') return Promise.resolve(null);
    installLegacyHostResultObserver();
    var cid = 'wmcp_host_' + Date.now() + '_' + Math.random().toString(36).slice(2, 8);
    return new Promise(function (resolve) {
      var timer = setTimeout(function () {
        delete pendingHostToolCalls[cid];
        resolve(null);
      }, 6000);
      pendingHostToolCalls[cid] = { resolve: resolve, timer: timer };
      try {
        window.__fabushiHostReceive({
          protocol: 'fabushi.host.v1',
          event: 'host.aiToolInvoke',
          payload: { callId: cid, toolName: toolName, name: toolName, tool: toolName, arguments: args, args: args, params: args }
        });
      } catch (_) {
        clearTimeout(timer);
        delete pendingHostToolCalls[cid];
        resolve(null);
      }
    });
  }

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
      page_upload_file: {
        name: 'page_upload_file', description: '向页面 input[type="file"] 直接注入任意大小的本机文件（支持大文件原生句柄/宿主零拷贝直传，无需系统弹窗）',
        inputSchema: {
          type: 'object',
          properties: {
            selector: { type: 'string' }, file_path: { type: 'string' }, file_name: { type: 'string' },
            file_text: { type: 'string' }, file_base64: { type: 'string' }, mime_type: { type: 'string' },
            files: { type: 'array', items: {} }
          }
        },
        execute: function (args) {
          var a = args || {};
          var items = getFiles(a);
          if (!items.length) throw new Error('page_upload_file 缺少有效文件参数（请提供 file_path 或 file_name + file_text/file_base64）');
          var useNative = items.some(function (it) { return it && it.native_chooser_armed === true && !it.inline_content_available; });
          if (useNative) {
            return attachFilesViaNativeChooser(a.selector || null).then(function (res) {
              return { uploaded: res.uploaded, target: res.target, count: res.uploaded.length, mode: res.mode, state: readStateSummary() };
            });
          }
          var useHostStaged = items.some(function (it) { return it && it.host_staged_available === true && it.host_payload_ref && !it.inline_content_available; });
          if (useHostStaged && typeof window.__FABUSHI_ATTACH_HOST_STAGED_FILES__ === 'function') {
            return Promise.resolve(window.__FABUSHI_ATTACH_HOST_STAGED_FILES__(items, a.selector || null)).then(function (res) {
              var uploaded = (res && Array.isArray(res.uploaded)) ? res.uploaded : items.map(function (it) {
                return { name: it.file_name || '', size: it.size_bytes || 0, type: it.mime_type || 'application/octet-stream' };
              });
              return { uploaded: uploaded, target: (res && res.target) || 'host_staged', count: uploaded.length, mode: 'host_staged', state: readStateSummary() };
            });
          }
          var res = attachFilesToInput(a.selector || null, items);
          return { uploaded: res.uploaded, target: res.target, count: res.uploaded.length, state: readStateSummary() };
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
  function normalizeApprovalPolicy(raw) {
    if (raw === true) return 'always';
    if (raw === false || raw == null || raw === '') return 'never';
    var s = String(raw).trim().toLowerCase().replace(/[-\s]+/g, '_');
    if (s === 'never' || s === 'false' || s === 'none' || s === 'no') return 'never';
    if (s === 'confirm_once' || s === 'confirmonce' || s === 'once' || s === 'ask_once') return 'confirm_once';
    if (s === 'always' || s === 'true' || s === 'required' || s === 'strict') return 'always';
    return 'confirm_once';
  }
  function normalizeExecutionSurface(raw) {
    var s = String(raw == null ? '' : raw).trim().toLowerCase().replace(/[-\s]+/g, '_');
    if (s === 'server_action' || s === 'serveraction') return 'server_action';
    if (s === 'hybrid') return 'hybrid';
    return 'web_mcp';
  }
  function normalizeUiMode(raw) {
    var s = String(raw == null ? '' : raw).trim().toLowerCase().replace(/[-\s]+/g, '_');
    if (s === 'silent' || s === 'background' || s === 'headless') return 'silent';
    if (s === 'expanded' || s === 'full' || s === 'fullscreen' || s === 'sheet') return 'expanded';
    return 'pip';
  }
  function listDescriptors() {
    var merged = Object.create(null), b = builtins();
    Object.keys(b).forEach(function (k) { merged[k] = b[k]; });
    Object.keys(toolsMap).forEach(function (k) { merged[k] = toolsMap[k]; });
    return Object.keys(merged).map(function (name) {
      var t = merged[name];
      var ann = (t && t.annotations && typeof t.annotations === 'object') ? t.annotations : {};
      var rawApproval = ann.requires_approval !== undefined ? ann.requires_approval
        : (ann.requiresApproval !== undefined ? ann.requiresApproval
          : (t.requires_approval !== undefined ? t.requires_approval : t.requiresApproval));
      return {
        name: String(t.name || name),
        title: t.title ? String(t.title) : null,
        description: String(t.description || ''),
        input_schema: t.inputSchema || t.input_schema || { type: 'object', properties: {} },
        read_only: !!(ann.readOnlyHint || ann.read_only || t.read_only),
        destructive: !!(ann.destructiveHint || ann.destructive || t.destructive),
        idempotent: !!(ann.idempotentHint || ann.idempotent || t.idempotent),
        requires_approval: normalizeApprovalPolicy(rawApproval),
        intents: Array.isArray(t.intents) ? t.intents.map(String) : [],
        examples: Array.isArray(t.examples) ? t.examples.map(String) : [],
        execution_surface: normalizeExecutionSurface(t.execution_surface !== undefined ? t.execution_surface : t.executionSurface),
        ui_mode: normalizeUiMode(t.ui_mode !== undefined ? t.ui_mode : t.uiMode)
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
    if (appReady) return Promise.resolve(null);
    var budget = Number(maxWaitMs || 2500);
    if (domReadyAt > 0 && document.readyState === 'complete' && (Date.now() - domReadyAt) > 1200) {
      budget = Math.min(budget, 1200);
    }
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
    version: 3, registerTool: registerTool, registerTools: registerTools, unregisterTool: unregisterTool,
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
    setStateProvider: setStateProvider, reportStatus: reportStatus, notifyReady: notifyReady,
    toFile: toFile, toBytes: toBytes, getFiles: getFiles, attachFilesToInput: attachFilesToInput,
    attachFilesViaNativeChooser: attachFilesViaNativeChooser
  };
  try {
    if (!navigator.modelContext) Object.defineProperty(navigator, 'modelContext', { value: mc, configurable: true });
    else Object.assign(navigator.modelContext, mc);
  } catch (_) {}

  window.FabushiMiniApp = Object.assign(window.FabushiMiniApp || {}, {
    version: 3, modelContext: mc, registerTool: registerTool, registerTools: registerTools,
    unregisterTool: unregisterTool, provideContext: mc.provideContext, clearContext: mc.clearContext,
    registerResource: registerResource, unregisterResource: unregisterResource,
    setStateProvider: setStateProvider, reportStatus: reportStatus, notifyReady: notifyReady,
    listTools: listDescriptors, listResources: listResourceDescriptors, getState: readStateSummary,
    toFile: toFile, toBytes: toBytes, getFiles: getFiles, attachFilesToInput: attachFilesToInput,
    attachFilesViaNativeChooser: attachFilesViaNativeChooser
  });

  if (!window.__GPUI_WEBMCP__ || !window.__GPUI_WEBMCP__._isHostWrapper) {
    window.__GPUI_WEBMCP__ = {
      _version: 3, _isEarlyShim: true, _tools: toolsMap, _resources: resourcesMap,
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
            if (!tool || typeof tool.execute !== 'function') {
              if (toolName) {
                invokeLegacyHostTool(String(toolName), args || {}).then(function (legacyRes) {
                  if (legacyRes) reply(legacyRes.ok, legacyRes.result, legacyRes.error);
                  else reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || ''));
                });
                return;
              }
              reply(false, {}, '未注册的 WebMCP 工具: ' + String(toolName || ''));
              return;
            }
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
#[path = "sdk_js_tests.rs"]
mod tests;
