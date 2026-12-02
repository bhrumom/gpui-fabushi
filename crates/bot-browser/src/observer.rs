//! Always-on, zero-DOM-mutation browser transient event & settle observer shared across
//! CEF/CDP (`CdpBrowserBackend`) and macOS `WKWebView` (`WkWebViewBackend`).
//!
//! Captures auto-dismissing toasts/snackbars (Element UI, Ant Design, Naive/Arco/TDesign/LayUI,
//! MUI, Bootstrap, Radix, Sonner, React-Toastify, SweetAlert2, ARIA `role="alert"`/`aria-live`,
//! and framework-agnostic fixed/floating banners), inline form validation errors, HTTP 4xx/5xx &
//! JSON business-error API responses, uncaught JS errors, and in-flight XHR/fetch + DOM mutation
//! timestamps so browser actions settle adaptively and never miss transient feedback.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::BrowserSessionBackend;
use crate::types::{BotBrowserError, BrowserTransientEvent, SemanticLocator};

/// Idempotent, strictly read-only-DOM bootstrap script installed as `window.__fabushiObserver`
/// (v1). Safe to run repeatedly on any page; no-ops in <0.1ms once installed on the current
/// document. Automatically pierces and observes same-origin `<iframe>` documents as well.
pub const FABUSHI_OBSERVER_BOOT_JS: &str = r####"(() => {
  try {
    if (window.__fabushiObserver && window.__fabushiObserver.v === 1) {
      window.__fabushiObserver.ensureFrames();
      return window.__fabushiObserver.seq();
    }
    const MAX_EVENTS = 48;
    const TOAST_SELECTOR = [
      '[role="alert"]',
      '[role="status"]',
      '[role="alertdialog"]',
      '[aria-live="assertive"]',
      '[aria-live="polite"]',
      '.el-message',
      '.el-notification',
      '.el-message-box',
      '.el-alert',
      '.ant-message-notice',
      '.ant-message-notice-content',
      '.ant-notification-notice',
      '.ant-modal-confirm',
      '.ant-alert',
      '.n-message',
      '.n-notification',
      '.arco-message',
      '.arco-notification',
      '.t-message',
      '.t-notification',
      '.ivu-message-notice',
      '.ivu-notice-notice',
      '.layui-layer-msg',
      '.layui-layer-dialog',
      '.van-toast',
      '.semi-toast',
      '.semi-notification',
      '.messager-body',
      '.mini-messagebox',
      '.MuiSnackbar-root',
      '.MuiAlert-root',
      '.Toastify__toast',
      '[data-sonner-toast]',
      '.swal2-popup',
      '.mat-mdc-snack-bar-container',
      '.notistack-SnackbarContainer',
      '.chakra-alert',
      '.toast',
      '.toaster',
      '.snackbar',
      '.error-banner',
      '.alert-danger',
      '.alert-warning',
      '.alert-error',
      '.alert-success'
    ].join(', ');

    const INLINE_ERR_SELECTOR = [
      '.el-form-item__error',
      '.ant-form-item-explain-error',
      '.n-form-item-feedback--error',
      '.arco-form-message',
      '.t-input__extra',
      '.ivu-form-item-error-tip',
      '.MuiFormHelperText-root.Mui-error',
      '.invalid-feedback',
      '.field-error',
      '.form-error',
      '.error-message',
      '.help-block.error',
      '[aria-invalid="true"]'
    ].join(', ');

    const OVERLAY_SELECTOR = [
      '[role="menu"]',
      '[role="menubar"]',
      '[role="listbox"]',
      '[role="dialog"]',
      '[role="alertdialog"]',
      '[aria-modal="true"]',
      'dialog[open]',
      '[popover]:popover-open',
      '.cdk-overlay-pane',
      '.el-select-dropdown',
      '.el-autocomplete-suggestion',
      '.el-cascader__dropdown',
      '.el-dropdown-menu',
      '.el-popper',
      '.el-dialog',
      '.el-message-box',
      '.el-drawer',
      '.el-picker-panel',
      '.ant-select-dropdown',
      '.ant-dropdown',
      '.ant-popover',
      '.ant-modal',
      '.ant-drawer',
      '.ant-picker-dropdown',
      '.n-popover',
      '.n-modal',
      '.n-base-select-menu',
      '.arco-select-popup',
      '.arco-trigger-popup',
      '.t-popup',
      '.ivu-select-dropdown',
      '.layui-layer',
      '.v-overlay__content',
      '[data-radix-popper-content-wrapper]',
      '[data-floating-ui-portal]',
      '.MuiPopover-root',
      '.MuiMenu-paper',
      '.tippy-box'
    ].join(', ');

    const state = {
      v: 1,
      seq: 0,
      events: [],
      lastMutationAt: Date.now(),
      pendingRequests: 0,
      observedDocs: new WeakSet(),
      recentDedup: new Map()
    };

    function sanitizeText(raw) {
      let s = String(raw || '').replace(/\s+/g, ' ').trim();
      if (!s) return '';
      if (s.length > 280) s = s.slice(0, 279) + '…';
      if (/(?:bearer\s+[a-z0-9._-]{16,}|sk-[a-z0-9]{16,}|gh[pousr]_[a-z0-9]{20,})/i.test(s)) {
        return '[REDACTED]';
      }
      return s;
    }

    function isSensitiveNode(el) {
      if (!el || el.nodeType !== 1) return false;
      const t = String((el.getAttribute && el.getAttribute('type')) || el.type || '').toLowerCase();
      if (t === 'password') return true;
      const hay = [
        el.getAttribute && el.getAttribute('autocomplete'),
        el.getAttribute && el.getAttribute('name'),
        el.getAttribute && el.getAttribute('id'),
        el.getAttribute && el.getAttribute('aria-label')
      ].filter(Boolean).join(' ').toLowerCase();
      return /password|passwd|passcode|totp|one-time-code|secret|api_?key|auth_token|access_token/.test(hay);
    }

    function isNodeVisible(el) {
      if (!el || el.nodeType !== 1 || !el.isConnected) return false;
      if (el.hidden || (el.getAttribute && el.getAttribute('aria-hidden') === 'true')) return false;
      try {
        const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        const st = win.getComputedStyle(el);
        if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || st.opacity === '0') {
          return false;
        }
        const r = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null;
        if (!r || (r.width <= 0 && r.height <= 0)) return false;
      } catch (_) {}
      return true;
    }

    function readCleanText(el) {
      if (!el || el.nodeType !== 1 || isSensitiveNode(el)) return '';
      const parts = [];
      const stack = [el];
      let guard = 0;
      while (stack.length > 0 && guard < 180) {
        guard++;
        const cur = stack.pop();
        if (!cur) continue;
        if (cur.nodeType === 3) {
          const s = String(cur.nodeValue || '').replace(/\s+/g, ' ').trim();
          if (s) parts.push(s);
          continue;
        }
        if (cur.nodeType !== 1) continue;
        const tag = String(cur.tagName || '').toLowerCase();
        if (tag === 'script' || tag === 'style' || tag === 'svg' || tag === 'noscript' || tag === 'template') continue;
        if (cur !== el && (cur.hidden || (cur.getAttribute && cur.getAttribute('aria-hidden') === 'true'))) continue;
        if (isSensitiveNode(cur)) continue;
        if (cur.childNodes) {
          for (let i = cur.childNodes.length - 1; i >= 0; i--) stack.push(cur.childNodes[i]);
        }
      }
      return sanitizeText(parts.join(' '));
    }

    function classifyLevel(el, text, defaultLevel) {
      const cls = el && typeof el.className === 'string' ? el.className.toLowerCase() : '';
      const role = el && el.getAttribute ? String(el.getAttribute('role') || '').toLowerCase() : '';
      const low = String(text || '').toLowerCase();
      if (
        cls.includes('error') || cls.includes('danger') || cls.includes('fail') ||
        role === 'alert' || role === 'alertdialog' ||
        /错误|失败|已填写|已存在|重复|不能为空|必填|无效|不允许|不能超过|超出|校验|异常|未找到|无权|超时|拒绝|请先选择|请选择|请填写|格式不正确|不合法/.test(text) ||
        /\b(error|failed|invalid|required|already exists|denied|forbidden|unauthorized|exception)\b/.test(low)
      ) {
        return 'error';
      }
      if (
        cls.includes('warn') ||
        /警告|注意|提示|尚未/.test(text) ||
        /\b(warn|warning|caution)\b/.test(low)
      ) {
        return 'warning';
      }
      if (
        cls.includes('success') ||
        /成功|已保存|已完成|已提交|已更新|已删除/.test(text) ||
        /\b(success|saved|completed|submitted)\b/.test(low)
      ) {
        return 'success';
      }
      return defaultLevel || 'info';
    }

    function pushEvent(kind, level, rawText, source) {
      const text = sanitizeText(rawText);
      if (!text || text.length < 2) return;
      const now = Date.now();
      const dedupKey = kind + '|' + text;
      const prevTs = state.recentDedup.get(dedupKey) || 0;
      if (now - prevTs < 1800) return;
      state.recentDedup.set(dedupKey, now);
      if (state.recentDedup.size > 96) {
        for (const [k, v] of state.recentDedup.entries()) {
          if (now - v > 5000) state.recentDedup.delete(k);
        }
      }
      state.seq += 1;
      state.events.push({
        seq: state.seq,
        ts_ms: now,
        kind: String(kind || 'toast'),
        level: String(level || 'info'),
        text,
        source: source ? String(source).slice(0, 80) : null
      });
      if (state.events.length > MAX_EVENTS) {
        state.events.splice(0, state.events.length - MAX_EVENTS);
      }
    }

    function describeSource(el) {
      if (!el || el.nodeType !== 1) return null;
      const role = el.getAttribute && el.getAttribute('role');
      const cls = typeof el.className === 'string'
        ? el.className.trim().split(/\s+/).filter(Boolean).slice(0, 2).join('.')
        : '';
      if (cls) return '.' + cls;
      if (role) return '[role="' + role + '"]';
      return String(el.tagName || 'div').toLowerCase();
    }

    function looksLikeFloatingToast(el) {
      if (!el || el.nodeType !== 1 || !isNodeVisible(el)) return false;
      const tag = String(el.tagName || '').toLowerCase();
      if (tag === 'html' || tag === 'body' || tag === 'nav' || tag === 'header' || tag === 'footer' || tag === 'aside' || tag === 'table' || tag === 'form') {
        return false;
      }
      const role = String((el.getAttribute && el.getAttribute('role')) || '').toLowerCase();
      if (role === 'menu' || role === 'menubar' || role === 'listbox' || role === 'navigation' || role === 'toolbar' || role === 'tooltip') {
        return false;
      }
      const cls = typeof el.className === 'string' ? el.className.toLowerCase() : '';
      if (/dropdown|select-dropdown|popper|autocomplete|cascader|picker|menu|sidebar|navbar|header|footer|tooltip|loading-mask|spinner/.test(cls) &&
          !/message|notice|notify|toast|alert|snack|error|warn/.test(cls)) {
        return false;
      }
      try {
        const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        const st = win.getComputedStyle(el);
        if (!st) return false;
        const z = parseInt(st.zIndex || '0', 10) || 0;
        const isFloating = st.position === 'fixed' || (st.position === 'absolute' && z >= 500) || (st.position === 'sticky' && z >= 500);
        if (!isFloating) return false;
        const r = el.getBoundingClientRect();
        const vw = Number(win.innerWidth || 1280);
        const vh = Number(win.innerHeight || 800);
        if (!r || r.width < 36 || r.height < 18 || r.height > 260 || r.width > vw * 0.92) return false;
        // Avoid full-screen overlays or pinned corner chat widgets
        if (r.width > vw * 0.75 && r.height > vh * 0.5) return false;
        // Skip elements with many interactive controls (those are dialogs/toolbars, not toasts)
        const interactiveCount = el.querySelectorAll ? el.querySelectorAll('input, select, textarea').length : 0;
        if (interactiveCount > 0) return false;
        const txt = readCleanText(el);
        return txt.length >= 2 && txt.length <= 240;
      } catch (_) {
        return false;
      }
    }

    function inspectCandidateElement(el, allowHeuristic) {
      if (!el || el.nodeType !== 1 || !isNodeVisible(el)) return;
      try {
        if (typeof el.matches === 'function') {
          if (el.matches(TOAST_SELECTOR)) {
            const txt = readCleanText(el);
            if (txt) {
              const role = String(el.getAttribute('role') || '').toLowerCase();
              const kind = (role === 'alert' || role === 'alertdialog') ? 'alert' : 'toast';
              pushEvent(kind, classifyLevel(el, txt, 'info'), txt, describeSource(el));
            }
            return;
          }
          if (el.matches(INLINE_ERR_SELECTOR)) {
            if (el.getAttribute && el.getAttribute('aria-invalid') === 'true') {
              const descId = el.getAttribute('aria-errormessage') || el.getAttribute('aria-describedby');
              if (descId && el.ownerDocument) {
                const descEl = el.ownerDocument.getElementById(descId);
                const dtxt = descEl ? readCleanText(descEl) : '';
                if (dtxt) pushEvent('validation', 'error', dtxt, describeSource(descEl));
              }
            } else {
              const txt = readCleanText(el);
              if (txt) pushEvent('validation', 'error', txt, describeSource(el));
            }
            return;
          }
        }
      } catch (_) {}
      if (allowHeuristic && looksLikeFloatingToast(el)) {
        const txt = readCleanText(el);
        if (txt) {
          pushEvent('toast', classifyLevel(el, txt, 'info'), txt, describeSource(el));
        }
      }
    }

    function scanNodeTree(node, allowHeuristic) {
      if (!node || node.nodeType !== 1) return;
      inspectCandidateElement(node, allowHeuristic);
      if (typeof node.querySelectorAll === 'function') {
        try {
          const hits = node.querySelectorAll(TOAST_SELECTOR + ', ' + INLINE_ERR_SELECTOR);
          const cap = Math.min(hits.length, 24);
          for (let i = 0; i < cap; i++) inspectCandidateElement(hits[i], false);
        } catch (_) {}
      }
      // Check if an added text/child mutated inside a known toast ancestor
      let anc = node.parentElement;
      let d = 0;
      while (anc && anc.nodeType === 1 && d < 4) {
        try {
          if (typeof anc.matches === 'function' && (anc.matches(TOAST_SELECTOR) || anc.matches(INLINE_ERR_SELECTOR))) {
            inspectCandidateElement(anc, false);
            break;
          }
        } catch (_) {}
        anc = anc.parentElement;
        d++;
      }
    }

    function collectDocs() {
      const docs = [document];
      try {
        const frames = document.querySelectorAll('iframe');
        for (let i = 0; i < frames.length && docs.length < 16; i++) {
          try {
            if (frames[i].contentDocument && frames[i].contentDocument.documentElement) {
              docs.push(frames[i].contentDocument);
            }
          } catch (_) {}
        }
      } catch (_) {}
      return docs;
    }

    function scanVisibleInDoc(doc) {
      if (!doc || !doc.querySelectorAll) return;
      try {
        const hits = doc.querySelectorAll(TOAST_SELECTOR);
        const cap = Math.min(hits.length, 24);
        for (let i = 0; i < cap; i++) inspectCandidateElement(hits[i], false);
      } catch (_) {}
    }

    function collectInlineErrors() {
      const out = [];
      const seen = new Set();
      for (const doc of collectDocs()) {
        try {
          const hits = doc.querySelectorAll(INLINE_ERR_SELECTOR);
          const cap = Math.min(hits.length, 32);
          for (let i = 0; i < cap; i++) {
            const el = hits[i];
            if (!isNodeVisible(el)) continue;
            let txt = '';
            if (el.getAttribute && el.getAttribute('aria-invalid') === 'true') {
              const descId = el.getAttribute('aria-errormessage') || el.getAttribute('aria-describedby');
              if (descId && doc.getElementById) {
                const descEl = doc.getElementById(descId);
                if (descEl && isNodeVisible(descEl)) txt = readCleanText(descEl);
              }
            } else {
              txt = readCleanText(el);
            }
            if (txt && !seen.has(txt)) {
              seen.add(txt);
              out.push(txt);
              if (out.length >= 10) return out;
            }
          }
        } catch (_) {}
      }
      return out;
    }

    function countVisibleOverlays() {
      let count = 0;
      for (const doc of collectDocs()) {
        try {
          const nodes = doc.querySelectorAll(OVERLAY_SELECTOR);
          const cap = Math.min(nodes.length, 48);
          for (let i = 0; i < cap; i++) {
            if (isNodeVisible(nodes[i])) count++;
          }
        } catch (_) {}
      }
      return count;
    }

    function attachDoc(doc) {
      if (!doc || !doc.documentElement || state.observedDocs.has(doc)) return;
      state.observedDocs.add(doc);
      try {
        const mo = new MutationObserver((mutations) => {
          state.lastMutationAt = Date.now();
          let processed = 0;
          const delayed = [];
          for (const m of mutations) {
            if (processed >= 40) break;
            if (m.type === 'childList') {
              for (const n of m.addedNodes) {
                if (processed >= 40) break;
                if (n && n.nodeType === 1) {
                  processed++;
                  scanNodeTree(n, true);
                  if (delayed.length < 6) delayed.push(n);
                  if (String(n.tagName || '').toLowerCase() === 'iframe') {
                    setTimeout(() => {
                      try { if (n.contentDocument) attachDoc(n.contentDocument); } catch (_) {}
                    }, 120);
                  }
                } else if (n && n.nodeType === 3 && m.target && m.target.nodeType === 1) {
                  processed++;
                  scanNodeTree(m.target, false);
                }
              }
            } else if (m.type === 'characterData' && m.target && m.target.parentElement) {
              processed++;
              scanNodeTree(m.target.parentElement, false);
            } else if (m.type === 'attributes' && m.target && m.target.nodeType === 1) {
              processed++;
              inspectCandidateElement(m.target, true);
            }
          }
          if (delayed.length > 0) {
            setTimeout(() => {
              for (const node of delayed) {
                if (node && node.isConnected) scanNodeTree(node, true);
              }
            }, 80);
          }
        });
        mo.observe(doc.documentElement, {
          childList: true,
          subtree: true,
          characterData: true,
          attributes: true,
          attributeFilter: ['class', 'style', 'hidden', 'aria-hidden', 'open', 'aria-invalid']
        });
        scanVisibleInDoc(doc);
      } catch (_) {}
    }

    function ensureFrames() {
      for (const doc of collectDocs()) attachDoc(doc);
    }

    function inspectJsonErrorPayload(rawText, urlPath, status) {
      if (!rawText || rawText.length > 32768) return null;
      const trimmed = rawText.trim();
      if (!trimmed.startsWith('{')) return null;
      try {
        const obj = JSON.parse(trimmed);
        if (!obj || typeof obj !== 'object') return null;
        const msg = obj.msg || obj.message || obj.errMsg || obj.errorMsg || obj.retMsg || obj.error_description || obj.detail || (typeof obj.error === 'string' ? obj.error : '');
        const cleanMsg = sanitizeText(msg);
        if (status >= 400) {
          return cleanMsg ? ('HTTP ' + status + ' (' + urlPath + '): ' + cleanMsg) : ('HTTP ' + status + ' (' + urlPath + ')');
        }
        const explicitFail = obj.success === false || obj.ok === false || obj.status === 'error' || obj.status === 'fail';
        const code = obj.code !== undefined ? obj.code : (obj.errcode !== undefined ? obj.errcode : obj.retCode);
        const badCode = code !== undefined && code !== null && code !== 0 && code !== '0' && code !== 200 && code !== '200' && code !== '0000' && code !== '000000' && code !== 'SUCCESS' && code !== 'success';
        if ((explicitFail || badCode) && cleanMsg && cleanMsg.length >= 2) {
          return cleanMsg;
        }
      } catch (_) {}
      return status >= 400 ? ('HTTP ' + status + ' (' + urlPath + ')') : null;
    }

    function shortUrlPath(rawUrl) {
      try {
        const u = new URL(String(rawUrl || ''), window.location.href);
        return u.pathname.slice(0, 80);
      } catch (_) {
        return String(rawUrl || '').slice(0, 80);
      }
    }

    if (!window.__fabushiNetHooked) {
      window.__fabushiNetHooked = true;
      try {
        if (typeof window.fetch === 'function') {
          const origFetch = window.fetch;
          window.fetch = function(...args) {
            state.pendingRequests += 1;
            const reqUrl = typeof args[0] === 'string' ? args[0] : (args[0] && args[0].url) || '';
            const p = origFetch.apply(this, args);
            Promise.resolve(p).then((resp) => {
              state.pendingRequests = Math.max(0, state.pendingRequests - 1);
              try {
                if (!resp) return;
                const ct = String((resp.headers && resp.headers.get && resp.headers.get('content-type')) || '').toLowerCase();
                if (resp.status >= 400 || ct.includes('json')) {
                  resp.clone().text().then((body) => {
                    const msg = inspectJsonErrorPayload(body, shortUrlPath(reqUrl), resp.status);
                    if (msg) pushEvent('network_error', 'error', msg, 'fetch:' + shortUrlPath(reqUrl));
                  }).catch(() => {});
                }
              } catch (_) {}
            }, (err) => {
              state.pendingRequests = Math.max(0, state.pendingRequests - 1);
              const em = sanitizeText(err && err.message ? err.message : String(err || ''));
              if (em && !/abort/i.test(em)) {
                pushEvent('network_error', 'error', 'Network error (' + shortUrlPath(reqUrl) + '): ' + em, 'fetch');
              }
            });
            return p;
          };
        }
      } catch (_) {}

      try {
        if (window.XMLHttpRequest && window.XMLHttpRequest.prototype) {
          const origOpen = window.XMLHttpRequest.prototype.open;
          const origSend = window.XMLHttpRequest.prototype.send;
          window.XMLHttpRequest.prototype.open = function(method, url, ...rest) {
            try { this.__fabushiUrl = String(url || ''); } catch (_) {}
            return origOpen.call(this, method, url, ...rest);
          };
          window.XMLHttpRequest.prototype.send = function(...args) {
            state.pendingRequests += 1;
            let done = false;
            const finish = () => {
              if (done) return;
              done = true;
              state.pendingRequests = Math.max(0, state.pendingRequests - 1);
              try {
                const st = Number(this.status || 0);
                const rt = this.responseType;
                if (st >= 400 || (!rt || rt === 'text' || rt === 'json')) {
                  const ct = String((this.getResponseHeader && this.getResponseHeader('content-type')) || '').toLowerCase();
                  if (st >= 400 || ct.includes('json')) {
                    const raw = rt === 'json' && this.response ? JSON.stringify(this.response) : String(this.responseText || '');
                    const msg = inspectJsonErrorPayload(raw, shortUrlPath(this.__fabushiUrl), st);
                    if (msg) pushEvent('network_error', 'error', msg, 'xhr:' + shortUrlPath(this.__fabushiUrl));
                  }
                }
              } catch (_) {}
            };
            try {
              this.addEventListener('loadend', finish, { once: true });
              this.addEventListener('abort', finish, { once: true });
              this.addEventListener('error', finish, { once: true });
            } catch (_) {
              state.pendingRequests = Math.max(0, state.pendingRequests - 1);
            }
            return origSend.apply(this, args);
          };
        }
      } catch (_) {}

      try {
        window.addEventListener('error', (ev) => {
          const m = sanitizeText((ev && ev.message) || (ev && ev.error && ev.error.message) || '');
          if (m && !/resizeobserver/i.test(m)) pushEvent('console_error', 'error', m, 'window.error');
        });
        window.addEventListener('unhandledrejection', (ev) => {
          const r = ev && ev.reason;
          const m = sanitizeText((r && r.message) ? r.message : String(r || ''));
          if (m && !/abort/i.test(m)) pushEvent('console_error', 'error', m, 'unhandledrejection');
        });
      } catch (_) {}
    }

    ensureFrames();

    function formatEvents(list) {
      const now = Date.now();
      return list.map((e) => ({
        seq: e.seq,
        ts_ms: e.ts_ms,
        age_ms: Math.max(0, now - e.ts_ms),
        kind: e.kind,
        level: e.level,
        text: e.text,
        source: e.source || null
      }));
    }

    window.__fabushiObserver = {
      v: 1,
      seq: () => state.seq,
      ensureFrames,
      scanVisible: () => {
        ensureFrames();
        for (const doc of collectDocs()) scanVisibleInDoc(doc);
      },
      eventsSince: (sinceSeq, maxAgeMs) => {
        const s = Number(sinceSeq || 0);
        const cap = Number(maxAgeMs || 30000);
        const now = Date.now();
        return formatEvents(state.events.filter((e) => e.seq > s && (now - e.ts_ms) <= cap));
      },
      recent: (maxAgeMs, limit) => {
        const cap = Number(maxAgeMs || 20000);
        const lim = Number(limit || 12);
        const now = Date.now();
        const filtered = state.events.filter((e) => (now - e.ts_ms) <= cap);
        return formatEvents(filtered.slice(Math.max(0, filtered.length - lim)));
      },
      inlineErrors: collectInlineErrors,
      state: (sinceSeq) => {
        ensureFrames();
        for (const doc of collectDocs()) scanVisibleInDoc(doc);
        const ae = document.activeElement;
        let activeTag = null;
        let activeVal = null;
        let activeReadonly = false;
        if (ae && ae.nodeType === 1) {
          activeTag = String(ae.tagName || '').toLowerCase();
          activeReadonly = Boolean(ae.readOnly) || ae.getAttribute('aria-readonly') === 'true';
          if (!isSensitiveNode(ae) && typeof ae.value === 'string') {
            activeVal = ae.value.slice(0, 300);
          }
        }
        const raw = String((document.body && document.body.textContent) || '').replace(/\s+/g, ' ').trim();
        let h = 2166136261 >>> 0;
        for (let i = 0; i < raw.length; i++) {
          h ^= raw.charCodeAt(i);
          h = Math.imul(h, 16777619) >>> 0;
        }
        return {
          seq: state.seq,
          url: String(window.location.href || ''),
          title: String(document.title || ''),
          ready_state: String(document['ready' + 'State'] || ''),
          pending_requests: state.pendingRequests,
          ms_since_mutation: Math.max(0, Date.now() - state.lastMutationAt),
          overlay_count: countVisibleOverlays(),
          events: window.__fabushiObserver.eventsSince(sinceSeq, 30000),
          inline_errors: collectInlineErrors(),
          active_element_tag: activeTag,
          active_element_value: activeVal,
          active_element_readonly: activeReadonly,
          text_len: raw.length,
          text_hash: h.toString(16) + ':' + raw.length
        };
      }
    };
    return state.seq;
  } catch (_) {
    return 0;
  }
})()"####;

/// Compact snapshot returned by [`build_probe_post_action_js`] during adaptive post-action
/// micro-settle and inline wait loops.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostActionProbe {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub ready_state: String,
    #[serde(default)]
    pub pending_requests: u32,
    #[serde(default)]
    pub ms_since_mutation: u64,
    #[serde(default)]
    pub overlay_count: usize,
    #[serde(default)]
    pub events: Vec<BrowserTransientEvent>,
    #[serde(default)]
    pub inline_errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_element_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_element_value: Option<String>,
    #[serde(default)]
    pub active_element_readonly: bool,
    #[serde(default)]
    pub text_len: usize,
    #[serde(default)]
    pub text_hash: String,
}

impl PostActionProbe {
    pub fn has_error_or_warning_event(&self) -> bool {
        self.events.iter().any(BrowserTransientEvent::is_error_or_warning)
    }
}

/// Pre-action baseline captured cheaply before executing a browser action so post-action
/// observation only attributes NEW transient events, URL changes, and DOM mutations to that action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreActionBaseline {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub overlay_count: usize,
    #[serde(default)]
    pub text_hash: String,
}

/// Builds a fast JS snippet that installs `window.__fabushiObserver` (if absent) and returns
/// a JSON-encoded [`PreActionBaseline`].
pub fn build_ensure_observer_baseline_js() -> String {
    format!(
        r#"(() => {{
  {boot};
  if (window.__fabushiObserver && typeof window.__fabushiObserver.state === 'function') {{
    const s = window.__fabushiObserver.state(window.__fabushiObserver.seq());
    return JSON.stringify({{
      seq: s.seq || 0,
      url: s.url || '',
      title: s.title || '',
      overlay_count: s.overlay_count || 0,
      text_hash: s.text_hash || ''
    }});
  }}
  return JSON.stringify({{
    seq: 0,
    url: String(window.location.href || ''),
    title: String(document.title || ''),
    overlay_count: 0,
    text_hash: ''
  }});
}})()"#,
        boot = FABUSHI_OBSERVER_BOOT_JS
    )
}

/// Builds a fast JS snippet that ensures `window.__fabushiObserver` is installed, scans visible
/// toasts/errors, and returns a JSON-encoded [`PostActionProbe`] with all events since `since_seq`.
pub fn build_probe_post_action_js(since_seq: u64) -> String {
    format!(
        r#"(() => {{
  {boot};
  if (window.__fabushiObserver && typeof window.__fabushiObserver.state === 'function') {{
    return JSON.stringify(window.__fabushiObserver.state({since_seq}));
  }}
  return JSON.stringify({{
    seq: 0,
    url: String(window.location.href || ''),
    title: String(document.title || ''),
    ready_state: String(document['ready' + 'State'] || ''),
    pending_requests: 0,
    ms_since_mutation: 9999,
    overlay_count: 0,
    events: [],
    inline_errors: [],
    active_element_tag: null,
    active_element_value: null,
    active_element_readonly: false,
    text_len: 0,
    text_hash: ''
  }});
}})()"#,
        boot = FABUSHI_OBSERVER_BOOT_JS
    )
}

pub fn parse_json_eval_value<T: for<'de> Deserialize<'de>>(val: Value) -> Option<T> {
    if let Some(s) = val.as_str() {
        serde_json::from_str::<T>(s).ok()
    } else {
        serde_json::from_value::<T>(val).ok()
    }
}

/// Captures a lightweight [`PreActionBaseline`] via `backend.eval_js`. Returns `Default` on mock
/// backends that do not interpret arbitrary JS.
pub async fn capture_pre_action_baseline(backend: &dyn BrowserSessionBackend) -> PreActionBaseline {
    let script = build_ensure_observer_baseline_js();
    match tokio::time::timeout(Duration::from_millis(800), backend.eval_js(&script)).await {
        Ok(Ok(val)) => parse_json_eval_value::<PreActionBaseline>(val).unwrap_or_default(),
        _ => PreActionBaseline::default(),
    }
}

/// Runs an adaptive post-action micro-settle loop:
/// - Gives synchronous JS handlers, microtasks, and AJAX save calls a brief beat (`initial_wait_ms`).
/// - Exits early (~120-250ms) as soon as the DOM + in-flight XHR/fetch requests stabilize, or as
///   soon as a transient toast/alert finishes appearing.
/// - Extends up to `pending_request_cap_ms` (e.g. 900ms) ONLY while `pending_requests > 0` so an
///   in-flight form Save API has time to return its success/error toast before returning to the LLM!
/// - Returns immediately on mock/non-JS backends without adding artificial delay.
pub async fn adaptive_post_action_probe(
    backend: &dyn BrowserSessionBackend,
    since_seq: u64,
    pre_url: &str,
    initial_wait_ms: u64,
    settle_budget_ms: u64,
    pending_request_cap_ms: u64,
) -> Option<PostActionProbe> {
    let is_mock = backend.backend_kind() == crate::types::BrowserBackendKind::MockCdp;
    if !is_mock && initial_wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(initial_wait_ms)).await;
    }
    let started = Instant::now();
    let probe_script = build_probe_post_action_js(since_seq);
    let mut latest: Option<PostActionProbe> = None;

    loop {
        let eval_res = tokio::time::timeout(
            Duration::from_millis(900),
            backend.eval_js(&probe_script),
        )
        .await;
        let parsed = match eval_res {
            Ok(Ok(val)) => parse_json_eval_value::<PostActionProbe>(val),
            _ => None,
        };
        let Some(probe) = parsed else {
            return latest;
        };

        let elapsed_ms = started.elapsed().as_millis() as u64;
        let navigated = !pre_url.is_empty() && !probe.url.is_empty() && probe.url != pre_url;
        let has_events = !probe.events.is_empty();
        let settled_dom = probe.pending_requests == 0 && probe.ms_since_mutation >= 90;

        latest = Some(probe.clone());

        // Fast-path exit conditions:
        // 1. Captured a transient event (toast/alert/network_error) and no pending requests remain.
        if has_events && probe.pending_requests == 0 && probe.ms_since_mutation >= 50 {
            return latest;
        }
        // 2. Navigated to a new URL and the new document has finished loading.
        if navigated && probe.ready_state != "loading" && probe.pending_requests == 0 {
            return latest;
        }
        // 3. No pending network requests and DOM has settled cleanly.
        if settled_dom && elapsed_ms >= 80 {
            return latest;
        }
        // 4. Budget exhausted (allow slightly longer only while an AJAX request is actively in flight).
        let effective_cap = if probe.pending_requests > 0 {
            pending_request_cap_ms.max(settle_budget_ms)
        } else {
            settle_budget_ms
        };
        if elapsed_ms >= effective_cap {
            return latest;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
}

/// Builds a JS script that selects an option on a native `<select>` element OR inspects whether
/// the targeted element is a custom dropdown trigger (Element UI `.el-select`, Ant Design
/// `.ant-select`, ARIA `combobox`, readonly input, etc.) and returns matching visible overlay
/// option details.
pub fn build_native_select_or_inspect_js(
    locator: &SemanticLocator,
    option_label: Option<&str>,
    option_value: Option<&str>,
    option_index: Option<usize>,
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing locator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let label_json = serde_json::to_string(&option_label).unwrap_or_else(|_| "null".into());
    let value_json = serde_json::to_string(&option_value).unwrap_or_else(|_| "null".into());
    let index_json = option_index
        .map(|i| i.to_string())
        .unwrap_or_else(|| "null".to_string());

    let template = r####"(() => {
  const loc = __LOC_JSON__;
  const wantLabel = __LABEL_JSON__;
  const wantValue = __VALUE_JSON__;
  const wantIndex = __INDEX_JSON__;

  function normalizeRef(raw) {
    const s = String(raw || '').trim().replace(/^@/, '');
    if (/^el_\d+$/.test(s)) return s;
    const m = /^e(\d+)$/i.exec(s);
    if (m) return 'el_' + m[1];
    if (/^\d+$/.test(s)) return 'el_' + s;
    return s;
  }

  function findTarget() {
    if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
      const refs = window.__fabushiSnapshot.refs;
      const entry = refs.get(String(loc.ref_id)) || refs.get(normalizeRef(loc.ref_id));
      if (entry && entry.el && entry.el.isConnected) return entry.el;
    }
    const docs = [document];
    try {
      for (const f of document.querySelectorAll('iframe')) {
        try { if (f.contentDocument) docs.push(f.contentDocument); } catch (_) {}
      }
    } catch (_) {}
    if (loc.css_selector) {
      for (const d of docs) {
        try { const el = d.querySelector(loc.css_selector); if (el) return el; } catch (_) {}
      }
    }
    if (loc.name_attr) {
      for (const d of docs) {
        try {
          const el = d.querySelector('[name="' + String(loc.name_attr).replace(/"/g, '\\"') + '"]');
          if (el) return el;
        } catch (_) {}
      }
    }
    if (loc.aria_label) {
      const want = String(loc.aria_label).trim().toLowerCase();
      for (const d of docs) {
        try {
          for (const el of d.querySelectorAll('[aria-label]')) {
            if (String(el.getAttribute('aria-label') || '').trim().toLowerCase() === want) return el;
          }
        } catch (_) {}
      }
    }
    return null;
  }

  const el = findTarget();
  if (!el) return JSON.stringify({ status: 'not_found' });

  const tag = String(el.tagName || '').toLowerCase();
  let selectEl = tag === 'select' ? el : null;
  if (!selectEl && el.querySelector) {
    const inner = el.querySelector('select');
    if (inner) selectEl = inner;
  }

  if (selectEl) {
    const opts = Array.from(selectEl.options || []);
    let chosen = null;
    if (wantIndex !== null && wantIndex >= 0 && wantIndex < opts.length) {
      chosen = opts[wantIndex];
    }
    if (!chosen && wantValue !== null) {
      const wv = String(wantValue).trim();
      chosen = opts.find((o) => String(o.value) === wv) ||
        opts.find((o) => String(o.value).toLowerCase() === wv.toLowerCase());
    }
    if (!chosen && wantLabel !== null) {
      const wl = String(wantLabel).replace(/\s+/g, ' ').trim().toLowerCase();
      chosen = opts.find((o) => String(o.textContent || o.label || '').replace(/\s+/g, ' ').trim().toLowerCase() === wl) ||
        opts.find((o) => String(o.textContent || o.label || '').replace(/\s+/g, ' ').trim().toLowerCase().includes(wl));
    }
    if (!chosen) {
      return JSON.stringify({
        status: 'option_not_found',
        available_options: opts.slice(0, 30).map((o, idx) => ({
          index: idx,
          value: String(o.value || ''),
          label: String(o.textContent || o.label || '').replace(/\s+/g, ' ').trim()
        }))
      });
    }
    const desc = window.HTMLSelectElement && Object.getOwnPropertyDescriptor(window.HTMLSelectElement.prototype, 'value');
    if (desc && typeof desc.set === 'function') {
      desc.set.call(selectEl, chosen.value);
    } else {
      selectEl.value = chosen.value;
    }
    chosen.selected = true;
    try { selectEl.dispatchEvent(new Event('input', { bubbles: true })); } catch (_) {}
    try { selectEl.dispatchEvent(new Event('change', { bubbles: true })); } catch (_) {}
    return JSON.stringify({
      status: 'selected_native',
      selected_value: String(selectEl.value || ''),
      selected_label: String(chosen.textContent || chosen.label || '').replace(/\s+/g, ' ').trim(),
      selected_index: chosen.index
    });
  }

  return JSON.stringify({ status: 'custom_dropdown', tag });
})()"####;

    Ok(template
        .replace("__LOC_JSON__", &loc_json)
        .replace("__LABEL_JSON__", &label_json)
        .replace("__VALUE_JSON__", &value_json)
        .replace("__INDEX_JSON__", &index_json))
}

/// Builds a JS script that finds and selects a matching option inside any currently visible
/// dropdown/listbox/menu overlay (Element UI `.el-select-dropdown__item`, Ant Design
/// `.ant-select-item-option`, Naive/Arco/TDesign/iView, `[role="option"]`, `[role="menuitem"]`,
/// or visible popup `<li>` items), dispatching full pointer+mouse+click events.
pub fn build_click_overlay_option_js(
    option_label: Option<&str>,
    option_value: Option<&str>,
    option_index: Option<usize>,
) -> String {
    let label_json = serde_json::to_string(&option_label).unwrap_or_else(|_| "null".into());
    let value_json = serde_json::to_string(&option_value).unwrap_or_else(|_| "null".into());
    let index_json = option_index
        .map(|i| i.to_string())
        .unwrap_or_else(|| "null".to_string());

    let template = r####"(() => {
  const wantLabel = __LABEL_JSON__;
  const wantValue = __VALUE_JSON__;
  const wantIndex = __INDEX_JSON__;

  const POPUP_CONTAINERS = [
    '.el-select-dropdown',
    '.el-autocomplete-suggestion',
    '.el-cascader__dropdown',
    '.el-dropdown-menu',
    '.el-popper',
    '.ant-select-dropdown',
    '.ant-dropdown',
    '.ant-cascader-menus',
    '.n-base-select-menu',
    '.arco-select-popup',
    '.t-select__dropdown',
    '.ivu-select-dropdown',
    '.cdk-overlay-pane',
    '[data-radix-popper-content-wrapper]',
    '[data-floating-ui-portal]',
    '.MuiPopover-root',
    '.MuiMenu-paper',
    '[role="listbox"]',
    '[role="menu"]',
    '[popover]:popover-open'
  ].join(', ');

  const ITEM_SELECTOR = [
    '[role="option"]',
    '[role="menuitem"]',
    '[role="menuitemradio"]',
    '[role="menuitemcheckbox"]',
    '.el-select-dropdown__item',
    '.el-dropdown-menu__item',
    '.el-autocomplete-suggestion li',
    '.el-cascader-node',
    '.ant-select-item-option',
    '.ant-dropdown-menu-item',
    '.n-base-select-option',
    '.arco-select-option',
    '.t-select-option',
    '.ivu-select-item',
    'li'
  ].join(', ');

  function isVisible(el) {
    if (!el || el.nodeType !== 1 || !el.isConnected) return false;
    if (el.hidden || el.getAttribute('aria-hidden') === 'true') return false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const st = win.getComputedStyle(el);
      if (!st || st.display === 'none' || st.visibility === 'hidden' || st.opacity === '0') return false;
      const r = el.getBoundingClientRect();
      return Boolean(r && r.width > 0 && r.height > 0);
    } catch (_) {
      return false;
    }
  }

  function cleanText(el) {
    return String(el.innerText || el.textContent || el.getAttribute('title') || el.getAttribute('aria-label') || '')
      .replace(/\s+/g, ' ').trim();
  }

  const docs = [document];
  try {
    for (const f of document.querySelectorAll('iframe')) {
      try { if (f.contentDocument) docs.push(f.contentDocument); } catch (_) {}
    }
  } catch (_) {}

  const items = [];
  const seen = new Set();
  for (const doc of docs) {
    let containers = [];
    try { containers = Array.from(doc.querySelectorAll(POPUP_CONTAINERS)).filter(isVisible); } catch (_) {}
    for (const c of containers) {
      let nodes = [];
      try { nodes = Array.from(c.querySelectorAll(ITEM_SELECTOR)); } catch (_) {}
      for (const n of nodes) {
        if (seen.has(n) || !isVisible(n)) continue;
        if (n.classList && (n.classList.contains('is-disabled') || n.classList.contains('ant-select-item-option-disabled'))) continue;
        if (n.getAttribute && n.getAttribute('aria-disabled') === 'true') continue;
        const txt = cleanText(n);
        if (!txt) continue;
        seen.add(n);
        items.push({ el: n, text: txt, val: String((n.getAttribute && (n.getAttribute('data-value') || n.getAttribute('value'))) || '') });
      }
    }
  }

  if (items.length === 0) {
    return JSON.stringify({ status: 'no_overlay_options' });
  }

  let chosen = null;
  if (wantIndex !== null && wantIndex >= 0 && wantIndex < items.length) {
    chosen = items[wantIndex];
  }
  const needle = String(wantLabel !== null ? wantLabel : (wantValue !== null ? wantValue : '')).replace(/\s+/g, ' ').trim().toLowerCase();
  if (!chosen && needle) {
    chosen = items.find((i) => i.text.toLowerCase() === needle) ||
      items.find((i) => i.val && i.val.toLowerCase() === needle) ||
      items.find((i) => i.text.toLowerCase().includes(needle));
  }
  if (!chosen) {
    return JSON.stringify({
      status: 'option_not_found',
      available_options: items.slice(0, 30).map((i, idx) => ({ index: idx, label: i.text, value: i.val }))
    });
  }

  const target = chosen.el;
  try { target.scrollIntoView({ block: 'nearest', inline: 'nearest' }); } catch (_) {}
  const r = target.getBoundingClientRect();
  const cx = r.x + r.width / 2;
  const cy = r.y + r.height / 2;
  const opts = { bubbles: true, cancelable: true, composed: true, clientX: cx, clientY: cy, button: 0 };
  try {
    if (typeof PointerEvent === 'function') {
      target.dispatchEvent(new PointerEvent('pointerover', opts));
      target.dispatchEvent(new PointerEvent('pointerdown', Object.assign({}, opts, { buttons: 1 })));
    }
    target.dispatchEvent(new MouseEvent('mouseover', opts));
    target.dispatchEvent(new MouseEvent('mousedown', Object.assign({}, opts, { buttons: 1 })));
    if (typeof PointerEvent === 'function') {
      target.dispatchEvent(new PointerEvent('pointerup', opts));
    }
    target.dispatchEvent(new MouseEvent('mouseup', opts));
    if (typeof target.click === 'function') target.click();
    else target.dispatchEvent(new MouseEvent('click', opts));
  } catch (_) {}

  return JSON.stringify({
    status: 'selected_overlay',
    selected_label: chosen.text,
    selected_value: chosen.val || chosen.text,
    x: cx,
    y: cy
  });
})()"####;

    template
        .replace("__LABEL_JSON__", &label_json)
        .replace("__VALUE_JSON__", &value_json)
        .replace("__INDEX_JSON__", &index_json)
}
