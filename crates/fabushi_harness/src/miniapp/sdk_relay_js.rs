//! Origin-locked external-iframe host wrapper relay script (`render_iframe_host_relay_js`)
//! used by server `serve_miniapp_html` to mediate `gpui_webmcp_*` postMessage RPCs securely.

use super::policy::extract_canonical_origin;

/// Renders the origin-locked external-iframe host wrapper relay script for `serve_miniapp_html`.
///
/// When `expected_origin` parses to a valid HTTP(S) origin, every incoming `postMessage` from
/// `#tg-app-frame` is strictly verified against `ev.origin === expectedOrigin` and every
/// outbound `gpui_webmcp_invoke` / `gpui_webmcp_ping_ready` targets `expectedOrigin` instead
/// of wildcard `'*'`.
pub fn render_iframe_host_relay_js(expected_origin: &str) -> String {
    let locked_origin = extract_canonical_origin(expected_origin).unwrap_or_default();
    let expected_json = serde_json::to_string(&locked_origin)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace("</", "<\\/");
    let target_origin = if locked_origin.is_empty() {
        "*"
    } else {
        locked_origin.as_str()
    };
    let target_json = serde_json::to_string(target_origin)
        .unwrap_or_else(|_| "\"*\"".to_string())
        .replace("</", "<\\/");

    format!(
        r#"(function () {{
  var frame = document.getElementById('tg-app-frame');
  if (!frame) return;
  var EXPECTED_ORIGIN = {expected_json};
  var TARGET_ORIGIN = {target_json};
  var PUBLIC_TWO_LABEL_SUFFIXES = {{
    'co.uk': 1, 'org.uk': 1, 'gov.uk': 1, 'ac.uk': 1,
    'com.cn': 1, 'org.cn': 1, 'net.cn': 1, 'gov.cn': 1, 'edu.cn': 1,
    'co.jp': 1, 'ne.jp': 1, 'or.jp': 1, 'com.au': 1, 'com.tw': 1, 'com.hk': 1,
    'github.io': 1, 'pages.dev': 1, 'workers.dev': 1, 'vercel.app': 1, 'netlify.app': 1, 'appspot.com': 1
  }};
  function parseHttpOrigin(raw) {{
    var m = String(raw || '').trim().match(/^(https?):\/\/([^\/:?#]+)(?::(\d+))?$/i);
    if (!m) return null;
    var scheme = m[1].toLowerCase();
    var host = m[2].toLowerCase();
    var port = m[3] ? Number(m[3]) : (scheme === 'https' ? 443 : 80);
    return {{ scheme: scheme, host: host, port: port }};
  }}
  function isAllowedRedirectOrigin(expected, actual) {{
    var exp = parseHttpOrigin(expected);
    var act = parseHttpOrigin(actual);
    if (!exp || !act) return false;
    if (exp.scheme === act.scheme && exp.host === act.host && exp.port === act.port) return true;
    // Never allow HTTPS -> HTTP downgrade or non-default port hops across origins.
    if (act.scheme !== 'https') return false;
    var expDefaultPort = exp.scheme === 'https' ? 443 : 80;
    if (exp.port !== expDefaultPort || act.port !== 443) return false;
    if (exp.host === act.host) return true;
    if (/^\d+(?:\.\d+)+$/.test(exp.host) || exp.host.indexOf(':') !== -1 || exp.host.indexOf('.') === -1) return false;
    if (PUBLIC_TWO_LABEL_SUFFIXES[exp.host]) return false;
    if (act.host === 'www.' + exp.host || exp.host === 'www.' + act.host) return true;
    return act.host.length > exp.host.length + 1 && act.host.slice(-(exp.host.length + 1)) === '.' + exp.host;
  }}
  var baseFrameSrc = String(frame.getAttribute('src') || frame.src || '').split('#')[0];
  var isMixedContentBlocked = false;
  try {{
    isMixedContentBlocked = !!(
      window.location &&
      window.location.protocol === 'https:' &&
      /^http:\/\//i.test(baseFrameSrc)
    );
  }} catch (_) {{}}
  var mixedContentErrorMsg = isMixedContentBlocked
    ? ('mixed_content_blocked: 当前 HTTPS 页面无法内嵌加载明文 HTTP 小程序 (' + baseFrameSrc + ')，请改用 HTTPS 或切换离线版 (.fapp)')
    : '';
  function syncHashToFrame() {{
    if (isMixedContentBlocked) return;
    try {{
      var rawHash = String(window.location.hash || '');
      if (!rawHash || (rawHash.indexOf('tgWebAppData=') === -1 && rawHash.indexOf('init_data=') === -1)) return;
      var hashBody = rawHash.charAt(0) === '#' ? rawHash.slice(1) : rawHash;
      var curSrc = String(frame.getAttribute('src') || frame.src || '');
      var nextSrc = baseFrameSrc + '#' + hashBody;
      if (curSrc !== nextSrc) {{
        frame.src = nextSrc;
      }}
    }} catch (_) {{}}
  }}
  syncHashToFrame();
  window.addEventListener('hashchange', syncHashToFrame);

  window.Telegram = window.Telegram || {{}};
  var prevRecv = window.Telegram.WebView && typeof window.Telegram.WebView.receiveEvent === 'function'
    ? window.Telegram.WebView.receiveEvent
    : null;
  window.Telegram.WebView = window.Telegram.WebView || {{}};
  window.Telegram.WebView.receiveEvent = function(eventType, eventData) {{
    if (prevRecv) {{ try {{ prevRecv(eventType, eventData); }} catch (_) {{}} }}
    if (frame.contentWindow) {{
      try {{
        frame.contentWindow.postMessage({{ eventType: eventType, eventData: eventData, direction: 'host_to_app' }}, TARGET_ORIGIN);
      }} catch (_) {{}}
    }}
  }};

  var iframeReady = false;
  var iframeAppReady = false;
  var iframeUrl = String(frame.src || '');
  var iframeOrigin = EXPECTED_ORIGIN || '';
  var iframeOriginMismatch = '';
  var iframeTools = [];
  var iframeResources = [];
  var iframeStateSummary = null;
  var pendingInvokes = [];
  var pendingPromises = {{}};
  var fallbackTimer = null;
  var readyPingTimer = null;

  function hostOrigin() {{
    try {{ return String((window.location && window.location.origin) || ''); }} catch (_) {{ return ''; }}
  }}
  function postBridge(eventType, data) {{
    try {{
      var serialized = typeof data === 'string' ? data : JSON.stringify(data == null ? {{}} : data);
      if (window.TelegramWebviewProxy && typeof window.TelegramWebviewProxy.postEvent === 'function') {{
        window.TelegramWebviewProxy.postEvent(String(eventType || ''), serialized);
        return;
      }}
      if (
        window.webkit &&
        window.webkit.messageHandlers &&
        window.webkit.messageHandlers.telegramWebviewProxy &&
        typeof window.webkit.messageHandlers.telegramWebviewProxy.postMessage === 'function'
      ) {{
        window.webkit.messageHandlers.telegramWebviewProxy.postMessage({{
          eventType: String(eventType || ''),
          eventData: serialized
        }});
      }}
    }} catch (_) {{}}
  }}
  function renderMixedContentBanner() {{
    if (!isMixedContentBlocked) return;
    try {{
      frame.style.display = 'none';
      if (document.getElementById('fabushi-mixed-content-banner')) return;
      var wrap = document.createElement('div');
      wrap.id = 'fabushi-mixed-content-banner';
      wrap.style.cssText = 'position:fixed;inset:0;display:flex;align-items:center;justify-content:center;padding:24px;background:#0B0E14;color:#E8EAF6;font-family:-apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif;z-index:9999;';
      var card = document.createElement('div');
      card.style.cssText = 'max-width:440px;width:100%;padding:22px;border-radius:16px;background:#161B26;border:1px solid rgba(255,255,255,.14);box-shadow:0 12px 32px rgba(0,0,0,.45);';
      var title = document.createElement('div');
      title.style.cssText = 'font-size:15px;font-weight:700;margin-bottom:8px;color:#F8FAFC;';
      title.textContent = '无法内嵌加载明文 HTTP 小程序';
      var desc = document.createElement('div');
      desc.style.cssText = 'font-size:13px;line-height:1.55;color:#94A3B8;margin-bottom:12px;';
      desc.textContent = '浏览器安全策略拦截了 HTTPS 页面内嵌 HTTP 内容 (mixed_content_blocked)。请使用 HTTPS 地址、直接打开目标链接或切换离线版 (.fapp)。';
      var urlBox = document.createElement('div');
      urlBox.style.cssText = 'font-size:12px;word-break:break-all;padding:8px 10px;border-radius:8px;background:rgba(0,0,0,.35);color:#CBD5E1;margin-bottom:14px;';
      urlBox.textContent = baseFrameSrc;
      var link = document.createElement('a');
      link.href = baseFrameSrc;
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      link.style.cssText = 'display:inline-block;padding:8px 14px;border-radius:10px;background:#D4AF37;color:#0B0E14;font-size:13px;font-weight:700;text-decoration:none;';
      link.textContent = '直接打开链接';
      card.appendChild(title);
      card.appendChild(desc);
      card.appendChild(urlBox);
      card.appendChild(link);
      wrap.appendChild(card);
      document.body.appendChild(wrap);
    }} catch (_) {{}}
  }}
  function emitMixedContentHostError() {{
    if (!isMixedContentBlocked) return;
    postBridge('__gpui_webmcp_host_error', {{
      code: 'mixed_content_blocked',
      reason: 'mixed_content_blocked',
      error: mixedContentErrorMsg,
      url: baseFrameSrc,
      observed_origin: hostOrigin(),
      iframe_origin: EXPECTED_ORIGIN || null
    }});
  }}
  if (isMixedContentBlocked) {{
    iframeStateSummary = {{
      kind: 'iframe_host',
      iframe_ready: false,
      url: baseFrameSrc,
      error_code: 'mixed_content_blocked',
      reason: 'mixed_content_blocked',
      error: mixedContentErrorMsg
    }};
    renderMixedContentBanner();
    emitMixedContentHostError();
  }}
  function postToFrame(msg) {{
    if (!frame.contentWindow) return false;
    try {{ frame.contentWindow.postMessage(msg, TARGET_ORIGIN); return true; }} catch (_) {{ return false; }}
  }}
  function postToParent(msg) {{
    try {{
      if (window.parent && window.parent !== window && typeof window.parent.postMessage === 'function') {{
        window.parent.postMessage(msg, '*');
      }}
    }} catch (_) {{}}
  }}
  function settlePending(reqId, payload) {{
    var entry = pendingPromises[reqId];
    if (!entry) return;
    delete pendingPromises[reqId];
    if (entry.timer) clearTimeout(entry.timer);
    try {{ entry.resolve(payload); }} catch (_) {{}}
  }}
  function flushPendingInvokes() {{
    if (!frame.contentWindow || !pendingInvokes.length) return;
    var batch = pendingInvokes.splice(0, pendingInvokes.length);
    for (var i = 0; i < batch.length; i++) postToFrame(batch[i]);
  }}
  function dispatchInvokeToFrame(msg) {{
    if (!msg || typeof msg !== 'object') return;
    if (iframeReady && postToFrame(msg)) return;
    pendingInvokes.push(msg);
    if (frame.contentWindow && !readyPingTimer) {{
      readyPingTimer = setTimeout(function () {{
        readyPingTimer = null;
        if (!iframeReady && pendingInvokes.length && frame.contentWindow) {{
          postToFrame({{ type: 'gpui_webmcp_ping_ready' }});
          if (!fallbackTimer) {{
            fallbackTimer = setTimeout(function () {{
              fallbackTimer = null;
              if (!iframeReady && pendingInvokes.length) flushPendingInvokes();
            }}, 800);
          }}
        }}
      }}, 40);
    }}
  }}
  frame.addEventListener('load', function () {{
    if (isMixedContentBlocked) return;
    iframeUrl = String(frame.src || iframeUrl || '');
    if (fallbackTimer) clearTimeout(fallbackTimer);
    fallbackTimer = setTimeout(function () {{
      if (!iframeReady && pendingInvokes.length) flushPendingInvokes();
    }}, 1500);
  }});

  window.__GPUI_WEBMCP_HOST_WRAPPER__ = true;
  var prevWebMcp = window.__GPUI_WEBMCP__ || {{}};
  window.__GPUI_WEBMCP__ = {{
    _version: 2,
    _isHostWrapper: true,
    _tools: prevWebMcp._tools || {{}},
    discover: function () {{ return iframeTools.slice(); }},
    listResources: function () {{ return iframeResources.slice(); }},
    readState: function () {{
      return iframeStateSummary || {{ kind: 'iframe_host', iframe_ready: iframeReady, url: iframeUrl }};
    }},
    checkReady: function () {{
      if (isMixedContentBlocked) {{
        renderMixedContentBanner();
        emitMixedContentHostError();
        return false;
      }}
      if (iframeReady) {{
        postBridge('__gpui_webmcp_page_ready', {{
          url: iframeUrl, in_iframe: true, observed_origin: hostOrigin(),
          iframe_origin: iframeOrigin || null, app_ready: iframeAppReady,
          tools: iframeTools, resources: iframeResources, state_summary: iframeStateSummary
        }});
      }} else {{
        postToFrame({{ type: 'gpui_webmcp_ping_ready' }});
      }}
      return iframeReady;
    }},
    invoke: function (requestId, operation, toolName, args) {{
      var reqId = String(requestId || ('wmcp_' + Date.now() + '_' + Math.random().toString(36).slice(2, 8)));
      var op = String(operation || 'call_tool');
      var safeArgs = (args && typeof args === 'object') ? args : {{}};
      if (isMixedContentBlocked) {{
        renderMixedContentBanner();
        emitMixedContentHostError();
        var mixedPayload = {{
          request_id: reqId, ok: false, error_code: 'mixed_content_blocked',
          result: {{ reason: 'mixed_content_blocked' }},
          error: mixedContentErrorMsg,
          tools: [], resources: [],
          state_summary: iframeStateSummary || {{ kind: 'iframe_host', iframe_ready: false, url: baseFrameSrc, error_code: 'mixed_content_blocked', reason: 'mixed_content_blocked', error: mixedContentErrorMsg }},
          observed_origin: hostOrigin(), iframe_origin: EXPECTED_ORIGIN || null,
          app_ready: false, control_mode: 'ai_controlling'
        }};
        postBridge('webmcp_response', mixedPayload);
        return Promise.resolve(mixedPayload);
      }}
      if (!iframeReady && iframeOriginMismatch) {{
        var mismatchPayload = {{
          request_id: reqId, ok: false, result: {{}},
          error: '小程序内嵌页面来源不匹配 (' + iframeOriginMismatch + ' !== ' + EXPECTED_ORIGIN + ')',
          tools: iframeTools.slice(), resources: iframeResources.slice(),
          state_summary: iframeStateSummary || {{ kind: 'iframe_host', iframe_ready: false, url: iframeUrl }},
          observed_origin: hostOrigin(), iframe_origin: iframeOriginMismatch || null,
          app_ready: false, control_mode: 'ai_controlling'
        }};
        postBridge('webmcp_response', mismatchPayload);
        return Promise.resolve(mismatchPayload);
      }}
      var msg = {{
        type: 'gpui_webmcp_invoke',
        request_id: reqId,
        operation: op,
        tool_name: toolName == null ? null : String(toolName),
        resource_uri: safeArgs.resource_uri ? String(safeArgs.resource_uri) : (safeArgs.uri ? String(safeArgs.uri) : null),
        arguments: safeArgs
      }};
      return new Promise(function (resolve) {{
        var timer = setTimeout(function () {{
          var timeoutPayload = {{
            request_id: reqId, ok: false, result: {{}},
            error: iframeOriginMismatch
              ? ('小程序内嵌页面来源不匹配 (' + iframeOriginMismatch + ' !== ' + EXPECTED_ORIGIN + ')')
              : (iframeReady
                ? ('小程序内部工具调用超时: ' + String(toolName || op))
                : ('小程序内嵌页面尚未就绪，无法执行工具: ' + String(toolName || op))),
            tools: iframeTools.slice(), resources: iframeResources.slice(),
            state_summary: iframeStateSummary || {{ kind: 'iframe_host', iframe_ready: iframeReady, url: iframeUrl }},
            observed_origin: hostOrigin(), iframe_origin: iframeOrigin || null,
            app_ready: iframeAppReady, control_mode: 'ai_controlling'
          }};
          settlePending(reqId, timeoutPayload);
          postBridge('webmcp_response', timeoutPayload);
        }}, 14000);
        pendingPromises[reqId] = {{ resolve: resolve, timer: timer }};
        dispatchInvokeToFrame(msg);
      }});
    }}
  }};

  window.addEventListener('message', function (ev) {{
    var d = ev && ev.data;
    if (typeof d === 'string') {{ try {{ d = JSON.parse(d); }} catch (_) {{ return; }} }}
    if (!d || typeof d !== 'object') return;
    if (frame.contentWindow && ev.source === frame.contentWindow) {{
      if (EXPECTED_ORIGIN && ev.origin !== EXPECTED_ORIGIN && isAllowedRedirectOrigin(EXPECTED_ORIGIN, ev.origin)) {{
        EXPECTED_ORIGIN = ev.origin;
        TARGET_ORIGIN = ev.origin;
        iframeOriginMismatch = '';
      }}
      if (EXPECTED_ORIGIN && ev.origin !== EXPECTED_ORIGIN) {{
        if (d.type === 'gpui_webmcp_ready' || d.type === 'webmcp_ready' || d.type === 'gpui_webmcp_response') {{
          iframeOriginMismatch = String(ev.origin || 'null');
        }}
      }}
      if (EXPECTED_ORIGIN && ev.origin !== EXPECTED_ORIGIN) return;
      if (ev.origin && ev.origin !== 'null') {{
        iframeOrigin = ev.origin;
        iframeOriginMismatch = '';
      }}
      if (d.type === 'telegram_web_app_event') {{
        if (d.eventType === 'webmcp_response') {{
          var legacyPayload = d.eventData;
          if (typeof legacyPayload === 'string') {{ try {{ legacyPayload = JSON.parse(legacyPayload); }} catch (_) {{ legacyPayload = {{}}; }} }}
          if (legacyPayload && typeof legacyPayload === 'object') {{
            var lrid = String(legacyPayload.request_id || '');
            if (Array.isArray(legacyPayload.tools) && legacyPayload.tools.length) iframeTools = legacyPayload.tools;
            if (Array.isArray(legacyPayload.resources) && legacyPayload.resources.length) iframeResources = legacyPayload.resources;
            if (legacyPayload.state_summary && typeof legacyPayload.state_summary === 'object') iframeStateSummary = legacyPayload.state_summary;
            legacyPayload.observed_origin = hostOrigin();
            legacyPayload.iframe_origin = iframeOrigin || null;
            if (lrid) settlePending(lrid, legacyPayload);
            postBridge('webmcp_response', legacyPayload);
            postToParent(d);
            return;
          }}
        }}
        postBridge(d.eventType, d.eventData || {{}});
        postToParent(d);
      }} else if (d.type === 'gpui_webmcp_ready' || d.type === 'webmcp_ready') {{
        iframeReady = true;
        if (d.app_ready === true) iframeAppReady = true;
        if (fallbackTimer) {{ clearTimeout(fallbackTimer); fallbackTimer = null; }}
        if (readyPingTimer) {{ clearTimeout(readyPingTimer); readyPingTimer = null; }}
        if (d.url) iframeUrl = String(d.url);
        if (Array.isArray(d.tools)) iframeTools = d.tools;
        if (Array.isArray(d.resources)) iframeResources = d.resources;
        if (d.state_summary && typeof d.state_summary === 'object') iframeStateSummary = d.state_summary;
        flushPendingInvokes();
        postBridge('__gpui_webmcp_page_ready', {{
          url: iframeUrl, in_iframe: true, observed_origin: hostOrigin(),
          iframe_origin: iframeOrigin || null, app_ready: iframeAppReady,
          tools: iframeTools, resources: iframeResources, state_summary: iframeStateSummary
        }});
        postToParent(d);
      }} else if (d.type === 'gpui_webmcp_unready') {{
        iframeReady = false; iframeAppReady = false; iframeTools = []; iframeResources = []; iframeStateSummary = null;
        postBridge('__gpui_webmcp_page_unready', {{ url: String(d.url || iframeUrl || ''), in_iframe: true, iframe_origin: iframeOrigin || null }});
        postToParent(d);
      }} else if (d.type === 'gpui_webmcp_tools_changed') {{
        if (d.app_ready === true) iframeAppReady = true;
        if (Array.isArray(d.tools)) iframeTools = d.tools;
        if (Array.isArray(d.resources)) iframeResources = d.resources;
        postBridge('gpui_webmcp_tools_changed', {{
          url: String(d.url || iframeUrl || ''), in_iframe: true, observed_origin: hostOrigin(),
          iframe_origin: iframeOrigin || null, app_ready: iframeAppReady,
          tools: iframeTools, resources: iframeResources
        }});
        postToParent(d);
      }} else if (d.type === 'gpui_webmcp_state_update') {{
        var st = d.payload || d.state_summary || null;
        if (st && typeof st === 'object') iframeStateSummary = st;
        postBridge('webmcp_state_update', iframeStateSummary || {{}});
        postToParent(d);
      }} else if (d.type === 'gpui_webmcp_response') {{
        var payload = (d.payload && typeof d.payload === 'object') ? d.payload : d;
        var rid = String(payload.request_id || d.request_id || '');
        if (!payload.request_id && rid) payload.request_id = rid;
        if (payload.app_ready === true) iframeAppReady = true;
        if (payload.state_summary && typeof payload.state_summary === 'object') iframeStateSummary = payload.state_summary;
        if (Array.isArray(payload.tools) && payload.tools.length) iframeTools = payload.tools;
        if (Array.isArray(payload.resources) && payload.resources.length) iframeResources = payload.resources;
        payload.observed_origin = hostOrigin();
        payload.iframe_origin = iframeOrigin || null;
        settlePending(rid, payload);
        postBridge('webmcp_response', payload);
        postToParent(d);
      }}
      return;
    }}
    if (d.type === 'gpui_webmcp_invoke' && (ev.source === window.parent || ev.source === window)) {{
      dispatchInvokeToFrame(d);
      return;
    }}
    if (ev.source === window.parent) postToFrame(d);
  }});
}})();"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iframe_relay_locks_origin_and_avoids_wildcard_for_known_origin() {
        let js = render_iframe_host_relay_js("https://miniapp.example.com:443/app/index.html");
        assert!(js.contains("var EXPECTED_ORIGIN = \"https://miniapp.example.com\";"));
        assert!(js.contains("var TARGET_ORIGIN = \"https://miniapp.example.com\";"));
        assert!(js.contains("if (EXPECTED_ORIGIN && ev.origin !== EXPECTED_ORIGIN) return;"));
        assert!(js.contains("frame.contentWindow.postMessage(msg, TARGET_ORIGIN)"));
        assert!(js.contains("settlePending(rid, payload)"));
        assert!(js.contains("iframeResources"));
        assert!(!js.contains("frame.contentWindow.postMessage(msg, '*')"));

        let fallback = render_iframe_host_relay_js("</script><script>alert(1)</script>");
        assert!(fallback.contains("var EXPECTED_ORIGIN = \"\";"));
        assert!(fallback.contains("var TARGET_ORIGIN = \"*\";"));
        assert!(!fallback.contains("</script>"));
    }

    #[test]
    fn iframe_relay_includes_wkwebview_fallback_and_safe_redirect_promotion() {
        let js = render_iframe_host_relay_js("http://dharma.fabushi.app/");
        assert!(js.contains("var EXPECTED_ORIGIN = \"http://dharma.fabushi.app\";"));
        assert!(js.contains("window.webkit.messageHandlers.telegramWebviewProxy.postMessage"));
        assert!(js.contains("isAllowedRedirectOrigin(EXPECTED_ORIGIN, ev.origin)"));
        assert!(js.contains("iframeOriginMismatch"));
        assert!(!js.contains("frame.contentWindow.postMessage(msg, '*')"));
    }

    #[test]
    fn iframe_relay_detects_https_to_http_mixed_content_and_fast_fails_invoke() {
        let js = render_iframe_host_relay_js("http://34.46.77.133/");
        assert!(js.contains("window.location.protocol === 'https:'"));
        assert!(js.contains("/^http:\\/\\//i.test(baseFrameSrc)"));
        assert!(js.contains("fabushi-mixed-content-banner"));
        assert!(js.contains("postBridge('__gpui_webmcp_host_error'"));
        assert!(js.contains("code: 'mixed_content_blocked'"));
        assert!(js.contains("reason: 'mixed_content_blocked'"));
        assert!(js.contains("error_code: 'mixed_content_blocked'"));
        assert!(js.contains("result: { reason: 'mixed_content_blocked' }"));
        assert!(js.contains("postBridge('webmcp_response', mixedPayload)"));
        assert!(!js.contains("innerHTML"));
    }
}
