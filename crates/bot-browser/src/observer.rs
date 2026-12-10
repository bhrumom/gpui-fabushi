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

/// Dedicated V8 Isolated World name used by CDP `Page.addScriptToEvaluateOnNewDocument` and
/// `Page.createIsolatedWorld` so webpage main-world scripts can never inspect, tamper with, or
/// spoof the transient observer state or monkey-patch JS globals used by observation.
pub const FABUSHI_OBSERVER_ISOLATED_WORLD_NAME: &str = "fabushi_isolated_observer";

/// Idempotent, strictly read-only-DOM bootstrap script installed inside the dedicated isolated
/// world (`fabushi_isolated_observer`). Safe to run repeatedly on any page; no-ops in <0.1ms once
/// installed on the current document. Never monkey-patches webpage `window.fetch` or
/// `XMLHttpRequest.prototype`, and freezes its handle so page scripts cannot overwrite or forge
/// observer events. Automatically pierces and observes same-origin `<iframe>` documents as well.
pub const FABUSHI_OBSERVER_BOOT_JS: &str = r####"(() => {
  try {
    const OBS_SYM = Symbol.for('__fabushi_isolated_observer__');
    const existing = globalThis[OBS_SYM] || globalThis.__fabushiObserver;
    if (existing && existing.v === 1) {
      existing.ensureFrames();
      return existing.seq();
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

    const SCROLL_QUIET_MS = 240;
    const SCROLL_RESUME_DELAY_MS = 260;
    const IDLE_DEBOUNCE_MS = 200;
    const ACTIVE_PROBE_WINDOW_MS = 4000;
    const ACTIVE_DEBOUNCE_MS = 40;
    const MAX_PENDING_TARGETS = 48;

    const state = {
      v: 1,
      seq: 0,
      events: [],
      lastMutationAt: Date.now(),
      lastScrollAt: 0,
      lastProbeAt: 0,
      pendingRequests: 0,
      observedDocs: new WeakSet(),
      scrollTargets: new WeakSet(),
      recentDedup: new Map(),
      pendingTargets: new Map(),
      pendingFullScan: false,
      flushTimer: null,
      flushTimerUrgent: false,
      idleHandle: null
    };

    function isScrollingNow(now) {
      return state.lastScrollAt > 0 && (now - state.lastScrollAt) < SCROLL_QUIET_MS;
    }

    function isDocumentHidden() {
      try {
        return Boolean(document && document.hidden === true);
      } catch (_) {
        return false;
      }
    }

    function onScrollActivity() {
      state.lastScrollAt = Date.now();
    }

    function attachScrollListeners(target) {
      if (!target || typeof target.addEventListener !== 'function') return;
      if (state.scrollTargets.has(target)) return;
      state.scrollTargets.add(target);
      try {
        const opts = { passive: true, capture: true };
        target.addEventListener('scroll', onScrollActivity, opts);
        target.addEventListener('wheel', onScrollActivity, opts);
        target.addEventListener('touchmove', onScrollActivity, opts);
      } catch (_) {}
    }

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
      const ac = String((el.getAttribute && el.getAttribute('autocomplete')) || '').toLowerCase();
      if (ac.includes('password') || ac === 'one-time-code') return true;
      const hay = [
        ac,
        el.getAttribute && el.getAttribute('name'),
        el.getAttribute && el.getAttribute('id'),
        el.getAttribute && el.getAttribute('aria-label'),
        el.getAttribute && el.getAttribute('placeholder'),
        el.getAttribute && el.getAttribute('data-testid')
      ].filter(Boolean).join(' ').toLowerCase();
      return (
        /password|passwd|passcode|pwd|totp|one-time-code|secret|secret_key|private_key|api_?key|auth_token|access_token|credential|mnemonic|ct0/.test(hay) ||
        /(?:^|[^a-z0-9])(otp|token|pin)(?:[^a-z0-9]|$)/.test(hay)
      );
    }

    function readElementStyle(el, batchCache) {
      if (!el || el.nodeType !== 1 || !el.isConnected) return null;
      if (el.hidden || (el.getAttribute && el.getAttribute('aria-hidden') === 'true')) return null;
      let entry = batchCache ? batchCache.get(el) : null;
      if (!entry) {
        let st = null;
        let styleOk = true;
        try {
          const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
          st = win.getComputedStyle(el);
          if (!st || st.display === 'none' || st.visibility === 'hidden' || st.visibility === 'collapse' || st.opacity === '0') {
            styleOk = false;
          }
        } catch (_) {
          styleOk = true;
        }
        entry = { styleOk, st, rectChecked: false, rectOk: false, r: null };
        if (batchCache) batchCache.set(el, entry);
      }
      return entry;
    }

    function readElementLayout(el, batchCache) {
      const entry = readElementStyle(el, batchCache);
      if (!entry || !entry.styleOk) return null;
      if (!entry.rectChecked) {
        entry.rectChecked = true;
        try {
          const r = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null;
          entry.r = r;
          entry.rectOk = Boolean(r && (r.width > 0 || r.height > 0));
        } catch (_) {
          entry.r = null;
          entry.rectOk = true;
        }
      }
      return entry.rectOk ? entry : null;
    }

    function isNodeVisible(el, batchCache) {
      return Boolean(readElementLayout(el, batchCache));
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

    function looksLikeFloatingToast(el, batchCache) {
      if (!el || el.nodeType !== 1 || !el.isConnected) return false;
      if (el.hidden || (el.getAttribute && el.getAttribute('aria-hidden') === 'true')) return false;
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
        const styleEntry = readElementStyle(el, batchCache);
        if (!styleEntry || !styleEntry.styleOk || !styleEntry.st) return false;
        const st = styleEntry.st;
        const z = parseInt(st.zIndex || '0', 10) || 0;
        const isFloating = st.position === 'fixed' || (st.position === 'absolute' && z >= 500) || (st.position === 'sticky' && z >= 500);
        if (!isFloating) return false;
        const layout = readElementLayout(el, batchCache);
        if (!layout || !layout.r) return false;
        const r = layout.r;
        const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        const vw = Number(win.innerWidth || 1280);
        const vh = Number(win.innerHeight || 800);
        if (r.width < 36 || r.height < 18 || r.height > 260 || r.width > vw * 0.92) return false;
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

    function inspectCandidateElement(el, allowHeuristic, batchVisited, batchCache) {
      if (!el || el.nodeType !== 1 || !el.isConnected) return;
      if (el.hidden || (el.getAttribute && el.getAttribute('aria-hidden') === 'true')) return;
      if (batchVisited) {
        if (batchVisited.has(el)) return;
        batchVisited.add(el);
      }
      try {
        if (typeof el.matches === 'function') {
          if (el.matches(TOAST_SELECTOR)) {
            if (!isNodeVisible(el, batchCache)) return;
            const txt = readCleanText(el);
            if (txt) {
              const role = String(el.getAttribute('role') || '').toLowerCase();
              const kind = (role === 'alert' || role === 'alertdialog') ? 'alert' : 'toast';
              pushEvent(kind, classifyLevel(el, txt, 'info'), txt, describeSource(el));
            }
            return;
          }
          if (el.matches(INLINE_ERR_SELECTOR)) {
            if (!isNodeVisible(el, batchCache)) return;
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
      if (allowHeuristic && looksLikeFloatingToast(el, batchCache)) {
        const txt = readCleanText(el);
        if (txt) {
          pushEvent('toast', classifyLevel(el, txt, 'info'), txt, describeSource(el));
        }
      }
    }

    function scanNodeTree(node, allowHeuristic, batchVisited, batchCache) {
      if (!node || node.nodeType !== 1 || !node.isConnected) return;
      inspectCandidateElement(node, allowHeuristic, batchVisited, batchCache);
      if (typeof node.querySelectorAll === 'function') {
        try {
          const hits = node.querySelectorAll(TOAST_SELECTOR + ', ' + INLINE_ERR_SELECTOR);
          const cap = Math.min(hits.length, 24);
          for (let i = 0; i < cap; i++) inspectCandidateElement(hits[i], false, batchVisited, batchCache);
        } catch (_) {}
      }
      // Check if an added text/child mutated inside a known toast ancestor
      let anc = node.parentElement;
      let d = 0;
      while (anc && anc.nodeType === 1 && d < 4) {
        try {
          if (typeof anc.matches === 'function' && (anc.matches(TOAST_SELECTOR) || anc.matches(INLINE_ERR_SELECTOR))) {
            inspectCandidateElement(anc, false, batchVisited, batchCache);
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

    function scanVisibleInDoc(doc, batchVisited, batchCache) {
      if (!doc || !doc.querySelectorAll) return;
      try {
        const hits = doc.querySelectorAll(TOAST_SELECTOR);
        const cap = Math.min(hits.length, 24);
        for (let i = 0; i < cap; i++) inspectCandidateElement(hits[i], false, batchVisited, batchCache);
      } catch (_) {}
    }

    function collectInlineErrors(batchCache) {
      const cache = batchCache || new WeakMap();
      const out = [];
      const seen = new Set();
      for (const doc of collectDocs()) {
        try {
          const hits = doc.querySelectorAll(INLINE_ERR_SELECTOR);
          const cap = Math.min(hits.length, 32);
          for (let i = 0; i < cap; i++) {
            const el = hits[i];
            if (!isNodeVisible(el, cache)) continue;
            let txt = '';
            if (el.getAttribute && el.getAttribute('aria-invalid') === 'true') {
              const descId = el.getAttribute('aria-errormessage') || el.getAttribute('aria-describedby');
              if (descId && doc.getElementById) {
                const descEl = doc.getElementById(descId);
                if (descEl && isNodeVisible(descEl, cache)) txt = readCleanText(descEl);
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

    function countVisibleOverlays(batchCache) {
      const cache = batchCache || new WeakMap();
      let count = 0;
      for (const doc of collectDocs()) {
        try {
          const nodes = doc.querySelectorAll(OVERLAY_SELECTOR);
          const cap = Math.min(nodes.length, 48);
          for (let i = 0; i < cap; i++) {
            if (isNodeVisible(nodes[i], cache)) count++;
          }
        } catch (_) {}
      }
      return count;
    }

    function cancelScheduledFlush() {
      if (state.flushTimer !== null) {
        try { clearTimeout(state.flushTimer); } catch (_) {}
        state.flushTimer = null;
        state.flushTimerUrgent = false;
      }
      if (state.idleHandle !== null) {
        try {
          if (typeof window.cancelIdleCallback === 'function') {
            window.cancelIdleCallback(state.idleHandle);
          }
        } catch (_) {}
        state.idleHandle = null;
      }
    }

    function enqueuePendingTarget(node, flags) {
      if (!node || node.nodeType !== 1) return;
      const prev = state.pendingTargets.get(node) || 0;
      if (!prev && state.pendingTargets.size >= MAX_PENDING_TARGETS) {
        const oldest = state.pendingTargets.keys().next().value;
        if (oldest !== undefined) state.pendingTargets.delete(oldest);
      }
      state.pendingTargets.set(node, prev | flags);
    }

    function flushPending(force, sharedVisited, sharedCache) {
      cancelScheduledFlush();
      if (!force) {
        if (isDocumentHidden()) return;
        const now = Date.now();
        if (isScrollingNow(now)) {
          scheduleFlush(false);
          return;
        }
      }
      const needFullScan = state.pendingFullScan;
      state.pendingFullScan = false;
      if (state.pendingTargets.size === 0 && !needFullScan) return;
      const entries = state.pendingTargets.size > 0 ? Array.from(state.pendingTargets.entries()) : [];
      state.pendingTargets.clear();
      const batchVisited = sharedVisited || new WeakSet();
      const batchCache = sharedCache || new WeakMap();
      if (needFullScan) {
        for (const doc of collectDocs()) scanVisibleInDoc(doc, batchVisited, batchCache);
      }
      for (let i = 0; i < entries.length; i++) {
        const node = entries[i][0];
        const flags = entries[i][1];
        if (!node || !node.isConnected) continue;
        if ((flags & 2) !== 0) {
          scanNodeTree(node, (flags & 1) !== 0, batchVisited, batchCache);
        } else {
          inspectCandidateElement(node, (flags & 1) !== 0, batchVisited, batchCache);
        }
      }
    }

    function scheduleFlush(urgent) {
      if (isDocumentHidden()) return;
      const now = Date.now();
      const scrolling = isScrollingNow(now);
      const aiActive = state.lastProbeAt > 0 && (now - state.lastProbeAt) < ACTIVE_PROBE_WINDOW_MS;
      const wantUrgent = !scrolling && (urgent || aiActive);

      if (state.flushTimer !== null) {
        if (wantUrgent && !state.flushTimerUrgent) {
          cancelScheduledFlush();
        } else {
          return;
        }
      } else if (state.idleHandle !== null) {
        if (wantUrgent) {
          cancelScheduledFlush();
        } else {
          return;
        }
      }

      const delayMs = scrolling
        ? Math.max(SCROLL_RESUME_DELAY_MS, SCROLL_QUIET_MS + 20 - (now - state.lastScrollAt))
        : (wantUrgent ? ACTIVE_DEBOUNCE_MS : IDLE_DEBOUNCE_MS);
      const useIdle = !wantUrgent;
      state.flushTimerUrgent = wantUrgent;
      state.flushTimer = setTimeout(() => {
        state.flushTimer = null;
        state.flushTimerUrgent = false;
        if (isDocumentHidden()) return;
        const fireNow = Date.now();
        if (isScrollingNow(fireNow)) {
          scheduleFlush(false);
          return;
        }
        if (useIdle && typeof window.requestIdleCallback === 'function') {
          if (state.idleHandle !== null) return;
          state.idleHandle = window.requestIdleCallback(() => {
            state.idleHandle = null;
            flushPending(false);
          }, { timeout: SCROLL_RESUME_DELAY_MS });
        } else {
          flushPending(false);
        }
      }, delayMs);
    }

    function attachDoc(doc) {
      if (!doc || !doc.documentElement || state.observedDocs.has(doc)) return;
      state.observedDocs.add(doc);
      attachScrollListeners(doc);
      try {
        if (doc.defaultView) attachScrollListeners(doc.defaultView);
      } catch (_) {}
      try {
        const mo = new MutationObserver((mutations) => {
          state.lastMutationAt = Date.now();
          let queued = 0;
          let hasUrgent = false;
          for (const m of mutations) {
            if (queued >= 40) break;
            if (m.type === 'childList') {
              for (const n of m.addedNodes) {
                if (queued >= 40) break;
                if (n && n.nodeType === 1) {
                  queued++;
                  enqueuePendingTarget(n, 3);
                  if (String(n.tagName || '').toLowerCase() === 'iframe') {
                    setTimeout(() => {
                      try { if (n.contentDocument) attachDoc(n.contentDocument); } catch (_) {}
                    }, 120);
                  }
                } else if (n && n.nodeType === 3 && m.target && m.target.nodeType === 1) {
                  queued++;
                  enqueuePendingTarget(m.target, 2);
                }
              }
            } else if (m.type === 'characterData' && m.target && m.target.parentElement) {
              queued++;
              enqueuePendingTarget(m.target.parentElement, 2);
            } else if (m.type === 'attributes' && m.target && m.target.nodeType === 1) {
              queued++;
              const attr = m.attributeName;
              if (attr === 'aria-invalid' || attr === 'open' || attr === 'hidden' || attr === 'aria-hidden') {
                hasUrgent = true;
                enqueuePendingTarget(m.target, 3);
              } else {
                enqueuePendingTarget(m.target, 1);
              }
            }
          }
          if (queued > 0) {
            scheduleFlush(hasUrgent);
          }
        });
        mo.observe(doc.documentElement, {
          childList: true,
          subtree: true,
          characterData: true,
          attributes: true,
          attributeFilter: ['class', 'hidden', 'aria-hidden', 'open', 'aria-invalid']
        });
        if (!isDocumentHidden() && !isScrollingNow(Date.now())) {
          scanVisibleInDoc(doc, new WeakSet(), new WeakMap());
        } else {
          state.pendingFullScan = true;
          scheduleFlush(false);
        }
      } catch (_) {}
    }

    function ensureFrames() {
      for (const doc of collectDocs()) attachDoc(doc);
    }

    function shortUrlPath(rawUrl) {
      try {
        const u = new URL(String(rawUrl || ''), window.location.href);
        return u.pathname.slice(0, 80);
      } catch (_) {
        return String(rawUrl || '').slice(0, 80);
      }
    }

    // Isolated-world passive resource error observer (read-only PerformanceObserver; NEVER
    // monkey-patches webpage `window.fetch` or `XMLHttpRequest.prototype`). Primary network/log
    // failure signals come from host-side CDP `Network.*` / `Log.*` / `Runtime.exceptionThrown`.
    const seenResourceErrors = new Set();
    function inspectResourceEntry(entry) {
      try {
        if (!entry) return;
        const st = Number(entry.responseStatus || 0);
        if (st >= 400) {
          const key = String(entry.name || '') + '|' + st + '|' + Math.round(Number(entry.startTime || 0));
          if (seenResourceErrors.has(key)) return;
          seenResourceErrors.add(key);
          if (seenResourceErrors.size > 128) seenResourceErrors.clear();
          const path = shortUrlPath(entry.name);
          pushEvent('network_error', 'error', 'HTTP ' + st + ' (' + path + ')', 'resource:' + path);
        }
      } catch (_) {}
    }

    try {
      if (typeof PerformanceObserver === 'function') {
        const po = new PerformanceObserver((list) => {
          try {
            for (const entry of list.getEntries()) inspectResourceEntry(entry);
          } catch (_) {}
        });
        po.observe({ type: 'resource', buffered: true });
      } else if (window.performance && typeof window.performance.getEntriesByType === 'function') {
        const entries = window.performance.getEntriesByType('resource') || [];
        for (const entry of entries.slice(-32)) inspectResourceEntry(entry);
      }
    } catch (_) {}

    try {
      attachScrollListeners(window);
      if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
        document.addEventListener('visibilitychange', () => {
          if (!isDocumentHidden() && (state.pendingTargets.size > 0 || state.pendingFullScan)) {
            scheduleFlush(false);
          }
        }, { passive: true });
      }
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

    function eventsSinceFn(sinceSeq, maxAgeMs) {
      const s = Number(sinceSeq || 0);
      const cap = Number(maxAgeMs || 30000);
      const now = Date.now();
      return formatEvents(state.events.filter((e) => e.seq > s && (now - e.ts_ms) <= cap));
    }

    const observerApi = Object.freeze({
      v: 1,
      seq: () => state.seq,
      ensureFrames,
      flush: () => {
        state.lastProbeAt = Date.now();
        flushPending(true);
      },
      scanVisible: () => {
        state.lastProbeAt = Date.now();
        ensureFrames();
        const batchVisited = new WeakSet();
        const batchCache = new WeakMap();
        flushPending(true, batchVisited, batchCache);
        for (const doc of collectDocs()) scanVisibleInDoc(doc, batchVisited, batchCache);
      },
      eventsSince: (sinceSeq, maxAgeMs) => {
        state.lastProbeAt = Date.now();
        flushPending(true);
        return eventsSinceFn(sinceSeq, maxAgeMs);
      },
      recent: (maxAgeMs, limit) => {
        state.lastProbeAt = Date.now();
        flushPending(true);
        const cap = Number(maxAgeMs || 20000);
        const lim = Number(limit || 12);
        const now = Date.now();
        const filtered = state.events.filter((e) => (now - e.ts_ms) <= cap);
        return formatEvents(filtered.slice(Math.max(0, filtered.length - lim)));
      },
      inlineErrors: () => {
        state.lastProbeAt = Date.now();
        flushPending(true);
        return collectInlineErrors();
      },
      state: (sinceSeq) => {
        state.lastProbeAt = Date.now();
        ensureFrames();
        const batchVisited = new WeakSet();
        const batchCache = new WeakMap();
        flushPending(true, batchVisited, batchCache);
        for (const doc of collectDocs()) scanVisibleInDoc(doc, batchVisited, batchCache);
        let ae = document.activeElement;
        let aeGuard = 0;
        while (ae && aeGuard < 16) {
          aeGuard++;
          if (ae.shadowRoot && ae.shadowRoot.activeElement) {
            ae = ae.shadowRoot.activeElement;
            continue;
          }
          if (String(ae.tagName || '').toLowerCase() === 'iframe') {
            try {
              const inner = ae.contentDocument && ae.contentDocument.activeElement;
              if (inner && inner !== ae) {
                ae = inner;
                continue;
              }
            } catch (_) {}
          }
          break;
        }
        let activeTag = null;
        let activeVal = null;
        let activeReadonly = false;
        let activeRole = null;
        let activeId = null;
        let activeEditable = false;
        if (ae && ae.nodeType === 1) {
          activeTag = String(ae.tagName || '').toLowerCase();
          activeReadonly = Boolean(ae.readOnly) || (ae.getAttribute && ae.getAttribute('aria-readonly') === 'true');
          const activeDisabled = Boolean(ae.disabled) || (ae.getAttribute && ae.getAttribute('aria-disabled') === 'true');
          const rawRole = ae.getAttribute ? String(ae.getAttribute('role') || '').trim().toLowerCase() : '';
          if (rawRole) activeRole = rawRole.slice(0, 64);
          if (ae.id) activeId = String(ae.id).trim().slice(0, 120) || null;
          const inputType = activeTag === 'input'
            ? String((ae.getAttribute && ae.getAttribute('type')) || ae.type || 'text').toLowerCase()
            : '';
          const nonTextInput = ['checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'hidden', 'image', 'range', 'color'].includes(inputType);
          activeEditable = !activeDisabled && !activeReadonly && (
            activeTag === 'textarea' ||
            (activeTag === 'input' && !nonTextInput) ||
            Boolean(ae.isContentEditable) ||
            activeRole === 'textbox' ||
            activeRole === 'searchbox' ||
            activeRole === 'combobox'
          );
          if (!isSensitiveNode(ae)) {
            if (typeof ae.value === 'string') {
              activeVal = ae.value.slice(0, 300);
            } else if (ae.isContentEditable) {
              activeVal = String(ae.innerText != null ? ae.innerText : (ae.textContent || '')).slice(0, 300);
            }
          }
        }
        let hasFocus = true;
        try {
          if (typeof document.hasFocus === 'function') hasFocus = Boolean(document.hasFocus());
        } catch (_) {}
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
          overlay_count: countVisibleOverlays(batchCache),
          events: eventsSinceFn(sinceSeq, 30000),
          inline_errors: collectInlineErrors(batchCache),
          active_element_tag: activeTag,
          active_element_value: activeVal,
          active_element_readonly: activeReadonly,
          document_has_focus: hasFocus,
          active_element_role: activeRole,
          active_element_id: activeId,
          active_element_editable: activeEditable,
          text_len: raw.length,
          text_hash: h.toString(16) + ':' + raw.length
        };
      }
    });

    try {
      Object.defineProperty(globalThis, OBS_SYM, {
        value: observerApi,
        writable: false,
        configurable: false,
        enumerable: false
      });
    } catch (_) {}
    try {
      if (!Object.prototype.hasOwnProperty.call(globalThis, '__fabushiObserver')) {
        Object.defineProperty(globalThis, '__fabushiObserver', {
          value: observerApi,
          writable: false,
          configurable: false,
          enumerable: false
        });
      }
    } catch (_) {}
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
    pub document_has_focus: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_element_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_element_id: Option<String>,
    #[serde(default)]
    pub active_element_editable: Option<bool>,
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
    /// Isolated-world JS observer sequence number (`obs.seq()`).
    #[serde(default)]
    pub seq: u64,
    /// Host-side CDP observer buffer sequence number (independent of JS `obs.seq()`).
    #[serde(default)]
    pub host_seq: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub overlay_count: usize,
    #[serde(default)]
    pub text_hash: String,
}

/// Builds a fast JS snippet executed in the isolated observer world that ensures the observer is
/// installed and returns a JSON-encoded [`PreActionBaseline`].
pub fn build_ensure_observer_baseline_js() -> String {
    format!(
        r#"(() => {{
  {boot};
  const obs = globalThis[Symbol.for('__fabushi_isolated_observer__')] || globalThis.__fabushiObserver;
  if (obs && typeof obs.state === 'function') {{
    const s = obs.state(obs.seq());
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

/// Builds a fast JS snippet executed in the isolated observer world that ensures the observer is
/// installed, scans visible toasts/errors, and returns a JSON-encoded [`PostActionProbe`] with all
/// events since `since_seq`.
pub fn build_probe_post_action_js(since_seq: u64) -> String {
    format!(
        r#"(() => {{
  {boot};
  const obs = globalThis[Symbol.for('__fabushi_isolated_observer__')] || globalThis.__fabushiObserver;
  if (obs && typeof obs.state === 'function') {{
    return JSON.stringify(obs.state({since_seq}));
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
    document_has_focus: typeof document.hasFocus === 'function' ? Boolean(document.hasFocus()) : null,
    active_element_role: null,
    active_element_id: null,
    active_element_editable: null,
    text_len: 0,
    text_hash: ''
  }});
}})()"#,
        boot = FABUSHI_OBSERVER_BOOT_JS
    )
}

/// Builds an isolated-world JS snippet returning recent transient events, inline errors, and
/// observer sequence number for merging into `capture_redacted_snapshot` without touching the
/// webpage main world.
pub fn build_read_observer_snapshot_js(max_age_ms: u64, limit: usize) -> String {
    format!(
        r#"(() => {{
  {boot};
  const obs = globalThis[Symbol.for('__fabushi_isolated_observer__')] || globalThis.__fabushiObserver;
  if (obs && typeof obs.scanVisible === 'function') {{
    obs.scanVisible();
    return {{
      observer_seq: Number(obs.seq() || 0),
      transient_events: obs.recent({max_age_ms}, {limit}) || [],
      inline_errors: obs.inlineErrors() || []
    }};
  }}
  return {{
    observer_seq: 0,
    transient_events: [],
    inline_errors: []
  }};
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

/// Captures a lightweight [`PreActionBaseline`] inside the isolated observer world via
/// `backend.eval_observer_js`. Tracks JS isolated-world `seq` and host CDP `host_seq`
/// independently so neither stream ever drops events when the other advances faster.
pub async fn capture_pre_action_baseline(backend: &dyn BrowserSessionBackend) -> PreActionBaseline {
    let script = build_ensure_observer_baseline_js();
    let mut baseline = match tokio::time::timeout(
        Duration::from_millis(800),
        backend.eval_observer_js(&script),
    )
    .await
    {
        Ok(Ok(val)) => parse_json_eval_value::<PreActionBaseline>(val).unwrap_or_default(),
        _ => PreActionBaseline::default(),
    };
    let host_seq = backend
        .host_observer_events_since(0, 64)
        .into_iter()
        .map(|ev| ev.seq)
        .max()
        .unwrap_or(0);
    baseline.host_seq = host_seq;
    baseline
}

fn merge_host_observer_events(probe: &mut PostActionProbe, host_events: Vec<BrowserTransientEvent>) {
    if host_events.is_empty() {
        return;
    }
    let mut seen: std::collections::HashSet<(String, String)> = probe
        .events
        .iter()
        .map(|e| (e.kind.clone(), e.text.clone()))
        .collect();
    for ev in host_events {
        probe.seq = probe.seq.max(ev.seq);
        if seen.insert((ev.kind.clone(), ev.text.clone())) {
            probe.events.push(ev);
        }
    }
}

/// Runs an adaptive post-action micro-settle loop using separate JS and host sequence cursors
/// from [`PreActionBaseline`] so neither observer stream drops events.
pub async fn adaptive_post_action_probe_with_baseline(
    backend: &dyn BrowserSessionBackend,
    baseline: &PreActionBaseline,
    initial_wait_ms: u64,
    settle_budget_ms: u64,
    pending_request_cap_ms: u64,
) -> Option<PostActionProbe> {
    adaptive_post_action_probe_inner(
        backend,
        baseline.seq,
        baseline.host_seq,
        &baseline.url,
        initial_wait_ms,
        settle_budget_ms,
        pending_request_cap_ms,
    )
    .await
}

/// Runs an adaptive post-action micro-settle loop:
/// - Evaluates the observer probe in the isolated observer world (`backend.eval_observer_js`) and
///   merges host-side CDP `Network.*` / `Log.*` / `Runtime.exceptionThrown` events so webpage
///   main-world scripts cannot spoof or suppress observation.
/// - Exits early (~120-250ms) as soon as the DOM + in-flight requests stabilize, or as soon as a
///   transient toast/alert finishes appearing.
/// - Returns immediately on mock/non-JS backends without adding artificial delay.
pub async fn adaptive_post_action_probe(
    backend: &dyn BrowserSessionBackend,
    since_seq: u64,
    pre_url: &str,
    initial_wait_ms: u64,
    settle_budget_ms: u64,
    pending_request_cap_ms: u64,
) -> Option<PostActionProbe> {
    adaptive_post_action_probe_inner(
        backend,
        since_seq,
        since_seq,
        pre_url,
        initial_wait_ms,
        settle_budget_ms,
        pending_request_cap_ms,
    )
    .await
}

async fn adaptive_post_action_probe_inner(
    backend: &dyn BrowserSessionBackend,
    js_since_seq: u64,
    host_since_seq: u64,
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
    let probe_script = build_probe_post_action_js(js_since_seq);
    let mut latest: Option<PostActionProbe> = None;

    loop {
        let eval_res = tokio::time::timeout(
            Duration::from_millis(900),
            backend.eval_observer_js(&probe_script),
        )
        .await;
        let parsed = match eval_res {
            Ok(Ok(val)) => parse_json_eval_value::<PostActionProbe>(val),
            _ => None,
        };
        let host_events = backend.host_observer_events_since(host_since_seq, 24);
        let host_inflight = backend.inflight_network_count() as u32;
        let mut probe = match parsed {
            Some(p) => p,
            None => {
                if !host_events.is_empty() || host_inflight > 0 {
                    let mut fallback = latest.unwrap_or_default();
                    fallback.pending_requests = fallback.pending_requests.max(host_inflight);
                    merge_host_observer_events(&mut fallback, host_events);
                    return Some(fallback);
                }
                return latest;
            }
        };
        probe.pending_requests = probe.pending_requests.max(host_inflight);
        merge_host_observer_events(&mut probe, host_events);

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

/// Returns `true` when the page has no in-flight network requests, no recent network activity
/// within `idle_threshold_ms`, a `complete` document `readyState`, and no DOM mutations for at
/// least `idle_threshold_ms` — enabling `wait_for_locator` to fast-fail on obviously missing
/// targets instead of burning the full wait timeout.
pub async fn is_page_idle_without_target(
    backend: &dyn BrowserSessionBackend,
    idle_threshold_ms: u64,
) -> bool {
    if backend.inflight_network_count() > 0 {
        return false;
    }
    let last_net_ms = backend.last_network_activity_ms();
    if last_net_ms > 0 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        if now_ms.saturating_sub(last_net_ms) < (idle_threshold_ms as i64) {
            return false;
        }
    }
    let probe_script = build_probe_post_action_js(0);
    let eval_res = tokio::time::timeout(
        Duration::from_millis(400),
        backend.eval_observer_js(&probe_script),
    )
    .await;
    let Some(probe) = (match eval_res {
        Ok(Ok(val)) => parse_json_eval_value::<PostActionProbe>(val),
        _ => None,
    }) else {
        return false;
    };
    probe.ready_state == "complete"
        && probe.pending_requests == 0
        && probe.ms_since_mutation >= idle_threshold_ms
}

fn encode_js_opt_str(value: Option<&str>) -> String {
    serde_json::to_string(&value)
        .unwrap_or_else(|_| "null".into())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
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
    let label_json = encode_js_opt_str(option_label);
    let value_json = encode_js_opt_str(option_value);
    let index_json = option_index
        .map(|i| i.to_string())
        .unwrap_or_else(|| "null".to_string());

    const BODY: &str = r####"
  function normalizeRef(raw) {
    const s = String(raw || '').split('@rev=')[0].trim().replace(/^@/, '');
    if (/^el_\d+$/.test(s)) return s;
    const m = /^e(\d+)$/i.exec(s);
    if (m) return 'el_' + m[1];
    if (/^\d+$/.test(s)) return 'el_' + s;
    return s;
  }

  function getDeepRoots() {
    const roots = [document];
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 48) {
      guard++;
      const cur = queue.shift();
      let all = [];
      try { all = Array.from(cur.querySelectorAll('*')); } catch (_) {}
      for (const node of all) {
        if (node.shadowRoot) {
          roots.push(node.shadowRoot);
          queue.push(node.shadowRoot);
        }
        if (String(node.tagName || '').toLowerCase() === 'iframe') {
          try {
            if (node.contentDocument) {
              roots.push(node.contentDocument);
              queue.push(node.contentDocument);
            }
          } catch (_) {}
        }
      }
    }
    return roots;
  }

  function escapeAttr(v) {
    return String(v).replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  }

  function findTarget() {
    if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
      const refs = window.__fabushiSnapshot.refs;
      const entry = refs.get(String(loc.ref_id)) || refs.get(normalizeRef(loc.ref_id));
      if (entry && entry.el && entry.el.isConnected) return entry.el;
    }
    const roots = getDeepRoots();
    if (loc.test_id) {
      const sel = '[data-testid="' + escapeAttr(loc.test_id) + '"]';
      for (const r of roots) {
        try { const el = r.querySelector(sel); if (el) return el; } catch (_) {}
      }
    }
    if (loc.css_selector) {
      for (const r of roots) {
        try { const el = r.querySelector(loc.css_selector); if (el) return el; } catch (_) {}
      }
    }
    if (loc.name_attr) {
      const sel = '[name="' + escapeAttr(loc.name_attr) + '"]';
      for (const r of roots) {
        try { const el = r.querySelector(sel); if (el) return el; } catch (_) {}
      }
    }
    if (loc.aria_label) {
      const want = String(loc.aria_label).trim().toLowerCase();
      for (const r of roots) {
        try {
          for (const el of r.querySelectorAll('[aria-label]')) {
            if (String(el.getAttribute('aria-label') || '').trim().toLowerCase() === want) return el;
          }
        } catch (_) {}
      }
    }
    if (loc.text_anchor) {
      const want = String(loc.text_anchor).replace(/\s+/g, ' ').trim().toLowerCase();
      const wantRole = loc.role ? String(loc.role).trim().toLowerCase() : null;
      for (const r of roots) {
        try {
          for (const el of r.querySelectorAll('select, button, [role="combobox"], [role="listbox"], [aria-haspopup], input')) {
            const role = String(el.getAttribute('role') || (String(el.tagName || '').toLowerCase() === 'select' ? 'combobox' : '')).toLowerCase();
            if (wantRole && role !== wantRole) continue;
            const txt = String(el.textContent || el.getAttribute('aria-label') || el.getAttribute('placeholder') || '').replace(/\s+/g, ' ').trim().toLowerCase();
            if (txt === want || txt.includes(want)) return el;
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
    const win = (selectEl.ownerDocument && selectEl.ownerDocument.defaultView) || window;
    const desc = win.HTMLSelectElement && Object.getOwnPropertyDescriptor(win.HTMLSelectElement.prototype, 'value');
    if (desc && typeof desc.set === 'function') {
      desc.set.call(selectEl, chosen.value);
    } else {
      selectEl.value = chosen.value;
    }
    chosen.selected = true;
    try { selectEl.dispatchEvent(new Event('input', { bubbles: true, composed: true })); } catch (_) {}
    try { selectEl.dispatchEvent(new Event('change', { bubbles: true, composed: true })); } catch (_) {}
    return JSON.stringify({
      status: 'selected_native',
      selected_value: String(selectEl.value || ''),
      selected_label: String(chosen.textContent || chosen.label || '').replace(/\s+/g, ' ').trim(),
      selected_index: chosen.index
    });
  }

  return JSON.stringify({ status: 'custom_dropdown', tag });
})()"####;

    Ok(format!(
        "(() => {{\n  const loc = {loc_json};\n  const wantLabel = {label_json};\n  const wantValue = {value_json};\n  const wantIndex = {index_json};\n{BODY}"
    ))
}

/// Builds a JS script that locates a matching visible option inside any currently open
/// dropdown/listbox/menu overlay (piercing open Shadow DOM & same-origin iframes) and returns
/// its top-level viewport CSS coordinates `(x, y)` so CDP backends can click it via a real
/// trusted `Input.dispatchMouseEvent` pointer click (without dispatching synthetic JS events).
pub fn build_find_overlay_option_js(
    option_label: Option<&str>,
    option_value: Option<&str>,
    option_index: Option<usize>,
) -> String {
    build_overlay_option_js_inner(option_label, option_value, option_index, false)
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
    build_overlay_option_js_inner(option_label, option_value, option_index, true)
}

fn build_overlay_option_js_inner(
    option_label: Option<&str>,
    option_value: Option<&str>,
    option_index: Option<usize>,
    dispatch_click: bool,
) -> String {
    let label_json = encode_js_opt_str(option_label);
    let value_json = encode_js_opt_str(option_value);
    let index_json = option_index
        .map(|i| i.to_string())
        .unwrap_or_else(|| "null".to_string());
    let dispatch_flag = if dispatch_click { "true" } else { "false" };

    const BODY: &str = r####"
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

  function getFrameOffset(el) {
    let ox = 0;
    let oy = 0;
    let curDoc = el && el.ownerDocument;
    let guard = 0;
    while (curDoc && curDoc !== document && guard < 6) {
      guard++;
      const win = curDoc.defaultView;
      const frameEl = win && win.frameElement;
      if (!frameEl || typeof frameEl.getBoundingClientRect !== 'function') break;
      const fr = frameEl.getBoundingClientRect();
      let padX = Number(frameEl.clientLeft || 0);
      let padY = Number(frameEl.clientTop || 0);
      try {
        const fwin = (frameEl.ownerDocument && frameEl.ownerDocument.defaultView) || window;
        const fst = fwin && fwin.getComputedStyle ? fwin.getComputedStyle(frameEl) : null;
        if (fst) {
          padX += parseFloat(fst.paddingLeft || '0') || 0;
          padY += parseFloat(fst.paddingTop || '0') || 0;
        }
      } catch (_) {}
      ox += Number(fr.x || 0) + padX;
      oy += Number(fr.y || 0) + padY;
      curDoc = frameEl.ownerDocument;
    }
    return { ox, oy };
  }

  const roots = [document];
  const queue = [document];
  let rGuard = 0;
  while (queue.length > 0 && rGuard < 48) {
    rGuard++;
    const cur = queue.shift();
    let all = [];
    try { all = Array.from(cur.querySelectorAll('*')); } catch (_) {}
    for (const node of all) {
      if (node.shadowRoot) {
        roots.push(node.shadowRoot);
        queue.push(node.shadowRoot);
      }
      if (String(node.tagName || '').toLowerCase() === 'iframe') {
        try {
          if (node.contentDocument) {
            roots.push(node.contentDocument);
            queue.push(node.contentDocument);
          }
        } catch (_) {}
      }
    }
  }

  const items = [];
  const seen = new Set();
  for (const root of roots) {
    let containers = [];
    try { containers = Array.from(root.querySelectorAll(POPUP_CONTAINERS)).filter(isVisible); } catch (_) {}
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
  const off = getFrameOffset(target);
  const cx = r.x + r.width / 2 + off.ox;
  const cy = r.y + r.height / 2 + off.oy;
  if (shouldDispatchClick) {
    const opts = { bubbles: true, cancelable: true, composed: true, clientX: r.x + r.width / 2, clientY: r.y + r.height / 2, button: 0 };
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
  }

  return JSON.stringify({
    status: shouldDispatchClick ? 'selected_overlay' : 'located_overlay',
    selected_label: chosen.text,
    selected_value: chosen.val || chosen.text,
    x: cx,
    y: cy
  });
})()"####;

    format!(
        "(() => {{\n  const wantLabel = {label_json};\n  const wantValue = {value_json};\n  const wantIndex = {index_json};\n  const shouldDispatchClick = {dispatch_flag};\n{BODY}"
    )
}
