//! Native macOS `WKWebView` child view host, `TelegramWebviewProxy` JS bridge,
//! generalized `EmbeddedWkWebView`, and `WkWebViewBackend` (`BrowserSessionBackend`).

#![cfg(target_os = "macos")]
#![allow(unexpected_cfgs)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_void, CStr, CString};
use std::future::Future;
use std::os::raw::c_char;
use std::path::PathBuf;
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use bot_browser::{
    ActionOutcome, BrowserBackendKind, BrowserCookie, BrowserDownloadedFile, BrowserHealthReport,
    BrowserHealthState, BrowserMediaElementInfo, BrowserPerformanceMetrics, BrowserSessionBackend,
    BrowserSnapshot, BrowserTransientEvent, ClickOptions, DomNodeSnapshot, ElementRect,
    FABUSHI_OBSERVER_BOOT_JS, FileChooserEvent, FillOptions, JsDialogState, KeyInputEvent,
    LocalStorageMap, NavigationRecoveryReport, NavigationResult, NormalizedOrigin,
    PageFetchResponse, PointerButton, PointerEventKind, PointerInputEvent, PopupEvent,
    ReadOnlyEvalResult, SameSitePolicy, SandboxDownloadRecord, SelectChoice, SemanticLocator,
    SessionSandbox, SnapshotCaptureOptions, SnapshotScope, StepTimingMetric, ViewportMetrics,
    WaitElementState, build_capture_snapshot_js_with_options, resolve_key_chord,
    url_matches_pattern,
};
use bot_browser::types::BotBrowserError;
use super::wkwebview_automation::{
    NS_EVENT_TYPE_KEY_DOWN, NS_EVENT_TYPE_KEY_UP, WK_EXTRACT_MEDIA_ELEMENTS_JS,
    WK_PASSKEY_HANDLER_NAME, WkDownloadTracker, WkFallbackKeyResult, WkFileChooserQueue,
    WkJsDialogKind, WkJsDialogQueue, WkKeyProbeResult, WkNativeKeyParams, WkPasskeyRefusedEvent,
    WkPendingDialogInfo, WkPopupQueue, apply_wk_snapshot_v2_fields, build_native_key_params,
    build_wk_click_with_options_js, build_wk_dispatch_single_key_event_js, build_wk_drag_coords_js,
    build_wk_drop_files_js, build_wk_fallback_press_key_js, build_wk_install_key_probe_js,
    build_wk_locator_action_js_core, build_wk_locator_fill_js, build_wk_page_fetch_async_body,
    build_wk_paste_rich_text_js, build_wk_read_key_probe_js, build_wk_refocus_for_key_js,
    build_wk_scroll_target_into_view_js, build_wk_scroll_viewport_js,
    build_wk_select_options_multi_js, build_wk_trigger_download_js, build_wk_webauthn_gate_js,
    evaluate_wk_backend_origin_policy, evaluate_wk_page_fetch_origin_policy,
    parse_wk_media_elements, parse_wk_passkey_refused_event,
    should_blur_wkwebview_dom_on_focus_yield, should_queue_js_dialog_non_blocking,
    should_skip_wk_key_fallback_after_native,
};
use chrono::Utc;
use gpui::{Bounds, Pixels, Window};
use objc::declare::ClassDecl;
use objc::rc::autoreleasepool;
use objc::runtime::{Class, Object, Protocol, Sel, BOOL, NO, YES};
use objc::{class, msg_send, sel, sel_impl, Encode, Encoding};
use parking_lot::RwLock;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{oneshot, Notify};

#[link(name = "WebKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBooleanGetTypeID() -> usize;
    fn CFGetTypeID(cf: *const c_void) -> usize;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(ctx: *mut c_void, rect: CgRect, image: *mut c_void);
    fn CGContextRelease(ctx: *mut c_void);
}

unsafe extern "C" {
    static _NSConcreteStackBlock: usize;
    fn _Block_copy(aBlock: *const c_void) -> *mut c_void;
    fn _Block_release(aBlock: *const c_void);

    static _dispatch_main_q: usize;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );

    fn fabushi_scene_deck_create(parent_ns_view: *mut c_void) -> *mut c_void;
    fn fabushi_scene_deck_destroy(deck_ptr: *mut c_void);
    fn fabushi_scene_deck_sync_frame(
        deck_ptr: *mut c_void,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        visible: i32,
    );
    fn fabushi_scene_apply_trilinear_filter(webview_ptr: *mut c_void);
    fn fabushi_scene_deck_attach_webview(deck_ptr: *mut c_void, webview_ptr: *mut c_void);
    fn fabushi_scene_deck_set_slot_presentation(
        deck_ptr: *mut c_void,
        webview_ptr: *mut c_void,
        role: i32,
    );
    fn fabushi_scene_deck_predecode_poster(
        deck_ptr: *mut c_void,
        poster_bytes: *const u8,
        poster_len: usize,
    );
    fn fabushi_scene_deck_set_interactive_drag(
        deck_ptr: *mut c_void,
        active_webview_ptr: *mut c_void,
        offset_y: f64,
    );
    fn fabushi_scene_deck_set_cover_state(
        deck_ptr: *mut c_void,
        poster_bytes: *const u8,
        poster_len: usize,
        title_utf8: *const c_char,
        subtitle_utf8: *const c_char,
        visible: i32,
    );
    fn fabushi_scene_deck_reveal_active_crossfade(deck_ptr: *mut c_void, duration_ms: u32);
    fn fabushi_scene_deck_animate_swipe_with_velocity(
        deck_ptr: *mut c_void,
        outgoing_webview_ptr: *mut c_void,
        incoming_webview_ptr: *mut c_void,
        direction: i32,
        incoming_poster_bytes: *const u8,
        incoming_poster_len: usize,
        fallback_title_utf8: *const c_char,
        fallback_subtitle_utf8: *const c_char,
        duration_ms: u32,
        initial_velocity_pt_per_s: f64,
        start_drag_offset_y: f64,
    ) -> u32;
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CgPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CgSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CgRect {
    pub origin: CgPoint,
    pub size: CgSize,
}

unsafe impl Encode for CgPoint {
    fn encode() -> Encoding {
        unsafe { Encoding::from_str("{CGPoint=dd}") }
    }
}

unsafe impl Encode for CgSize {
    fn encode() -> Encoding {
        unsafe { Encoding::from_str("{CGSize=dd}") }
    }
}

unsafe impl Encode for CgRect {
    fn encode() -> Encoding {
        unsafe { Encoding::from_str("{CGRect={CGPoint=dd}{CGSize=dd}}") }
    }
}

const SCRIPT_HANDLER_NAME: &str = "telegramWebviewProxy";
const RECORDER_HANDLER_NAME: &str = "gpuiBrowserRecorder";
const FABUSHI_HOST_HANDLER_NAME: &str = "fabushiHost";
const SCENE_BRIDGE_HANDLER_NAME: &str = "fabushiScene";
const FABUSHI_APP_SCHEME: &str = "fabushi-app";
const BRIDGE_IVAR_NAME: &str = "bridgeState";
const SHARED_IVAR_NAME: &str = "sharedState";
const SCENE_INTERACTIVE_IVAR_NAME: &str = "sceneInteractive";
const DOWNLOAD_IVAR_NAME: &str = "downloadState";
const POPUP_IVAR_NAME: &str = "popupWindowId";
const DESKTOP_SAFARI_UA_APP_NAME: &str = "Version/18.3 Safari/605.1.15";
const MAX_RECENT_STEP_METRICS: usize = 256;
const DEFAULT_NAV_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_OP_TIMEOUT: Duration = Duration::from_secs(15);
const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

static NEXT_WEBVIEW_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_POPUP_WINDOW_ID: AtomicU64 = AtomicU64::new(1);
static KVO_CONTEXT_TAG: u8 = 0;

pub const TELEGRAM_WEBVIEW_PROXY_BOOT_JS: &str = r#"
(function() {
  if (window.__gpuiTelegramProxyInstalled) return;
  window.__gpuiTelegramProxyInstalled = true;
  var isTopFrame = (window === window.top);
  function hasTgAppFrame() {
    try {
      return !!(document && document.getElementById && document.getElementById('tg-app-frame')) || !!window.__GPUI_WEBMCP_HOST_WRAPPER__;
    } catch (_) {
      return !!window.__GPUI_WEBMCP_HOST_WRAPPER__;
    }
  }
  var postBridgeEvent = function(eventType, eventData) {
    try {
      var payload = {
        eventType: String(eventType || ''),
        eventData: typeof eventData === 'string' ? eventData : JSON.stringify(eventData == null ? {} : eventData)
      };
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.telegramWebviewProxy) {
        window.webkit.messageHandlers.telegramWebviewProxy.postMessage(payload);
      }
    } catch (e) {}
  };
  if (isTopFrame) {
    window.TelegramWebviewProxy = {
      postEvent: postBridgeEvent
    };
  }
  window.TelegramGameProxy = window.TelegramGameProxy || {
    receiveEvent: function(eventType, eventData) {
      if (window.Telegram && window.Telegram.WebView && typeof window.Telegram.WebView.receiveEvent === 'function') {
        window.Telegram.WebView.receiveEvent(eventType, eventData);
      }
    }
  };
  if (isTopFrame) {
    window.addEventListener('message', function(ev) {
      try {
        var d = typeof ev.data === 'string' ? JSON.parse(ev.data) : ev.data;
        if (!d || typeof d !== 'object') return;
        if (d.type && String(d.type).indexOf('gpui_webmcp_') === 0) return;
        if (d.direction === 'host_to_app') return;
        if (d.type === 'telegram_web_app_event' && hasTgAppFrame()) return;
        if (d.eventType) {
          postBridgeEvent(d.eventType, d.eventData);
        }
      } catch (e) {}
    });
    window.__FABUSHI_HOST_STATE__ = window.__FABUSHI_HOST_STATE__ || {
      visible: true,
      focused: false,
      windowActive: true,
      occluded: false,
      powerMode: 'active'
    };
    var visualDirtyTimer = null;
    var notifyVisualDirty = function() {
      if (visualDirtyTimer !== null) return;
      visualDirtyTimer = setTimeout(function() {
        visualDirtyTimer = null;
        postBridgeEvent('__gpui_visual_dirty', {});
      }, 10000);
    };
    window.addEventListener('hashchange', notifyVisualDirty, { passive: true });
    window.addEventListener('popstate', notifyVisualDirty, { passive: true });
  }
})();
"#;

static TELEGRAM_WEBVIEW_PROXY_BOOT_FULL_JS: LazyLock<String> = LazyLock::new(|| {
    format!(
        "{}\n{}",
        TELEGRAM_WEBVIEW_PROXY_BOOT_JS,
        fabushi_harness::miniapp::FABUSHI_WEBMCP_BRIDGE_JS
    )
});

/// Returns the canonical WKWebView boot script combining the native `TelegramWebviewProxy`
/// postEvent bridge with the idempotent v2 `FABUSHI_WEBMCP_BRIDGE_JS` shared with
/// `/js/telegram-web-app.js` (preventing shim clobbering across frames).
pub fn telegram_webview_proxy_boot_js() -> &'static str {
    TELEGRAM_WEBVIEW_PROXY_BOOT_FULL_JS.as_str()
}

pub const WK_DOM_RECORDER_JS: &str = r#"
(function() {
  if (window.__gpuiDomRecorderInstalled) return;
  window.__gpuiDomRecorderInstalled = true;
  if (typeof window.__gpuiDomRecorderEnabled !== 'boolean') {
    window.__gpuiDomRecorderEnabled = false;
  }

  function hasSensitiveMarker(raw) {
    if (!raw) return false;
    var spaced = String(raw)
      .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, ' ')
      .trim();
    if (!spaced) return false;
    var compact = spaced.replace(/\s+/g, '');
    var spacedMarkers = [
      'password', 'passwd', 'passcode', 'one time code', 'totp',
      'secret', 'api key', 'private key', 'secret key',
      'access token', 'auth token', 'session id',
      'authorization', 'credential', 'mnemonic', 'ct0'
    ];
    for (var i = 0; i < spacedMarkers.length; i++) {
      if (spaced.indexOf(spacedMarkers[i]) !== -1) return true;
    }
    var compactMarkers = [
      'apikey', 'privatekey', 'secretkey', 'accesstoken',
      'authtoken', 'sessionid', 'onetimecode'
    ];
    for (var j = 0; j < compactMarkers.length; j++) {
      if (compact.indexOf(compactMarkers[j]) !== -1) return true;
    }
    var tokens = spaced.split(' ');
    for (var k = 0; k < tokens.length; k++) {
      var tok = tokens[k];
      if (tok === 'pwd' || tok === 'otp' || tok === 'token' || tok === 'pin' || tok === 'cookie' || tok === 'seed' || tok === 'ct0') {
        return true;
      }
    }
    return false;
  }

  function isSensitive(el) {
    if (!el || el.nodeType !== 1) return false;
    var getAttr = function(node, attr) {
      return (node && typeof node.getAttribute === 'function') ? node.getAttribute(attr) : null;
    };
    var t = String(getAttr(el, 'type') || el.type || '').toLowerCase();
    if (t === 'password') return true;
    var ac = String(getAttr(el, 'autocomplete') || '').toLowerCase();
    if (ac.indexOf('password') !== -1 || ac === 'one-time-code') return true;
    var ownAttrs = [
      ac,
      getAttr(el, 'name'),
      getAttr(el, 'id'),
      getAttr(el, 'aria-label'),
      getAttr(el, 'placeholder'),
      getAttr(el, 'data-testid'),
      getAttr(el, 'role')
    ];
    for (var i = 0; i < ownAttrs.length; i++) {
      if (hasSensitiveMarker(ownAttrs[i])) return true;
    }
    var eid = getAttr(el, 'id');
    if (eid && typeof document !== 'undefined' && document.querySelectorAll) {
      var labels = document.querySelectorAll('label[for]');
      for (var li = 0; li < labels.length; li++) {
        if (labels[li].getAttribute('for') === eid) {
          var ltxt = labels[li].innerText || labels[li].textContent || getAttr(labels[li], 'aria-label');
          if (hasSensitiveMarker(ltxt)) return true;
        }
      }
    }
    var labelledBy = getAttr(el, 'aria-labelledby');
    if (labelledBy && typeof document !== 'undefined' && document.getElementById) {
      var refIds = String(labelledBy).trim().split(/\s+/);
      for (var ri = 0; ri < refIds.length; ri++) {
        if (!refIds[ri]) continue;
        var refEl = document.getElementById(refIds[ri]);
        if (refEl) {
          var rtxt = refEl.innerText || refEl.textContent || getAttr(refEl, 'aria-label');
          if (hasSensitiveMarker(rtxt)) return true;
        }
      }
    }
    var anc = el.parentElement;
    var depth = 0;
    while (anc && anc.nodeType === 1 && depth < 6) {
      var ancTag = String(anc.tagName || '').toLowerCase();
      if (ancTag === 'body' || ancTag === 'html') break;
      var ancAttrs = [
        getAttr(anc, 'data-testid'),
        getAttr(anc, 'aria-label'),
        getAttr(anc, 'id'),
        getAttr(anc, 'name'),
        getAttr(anc, 'role')
      ];
      for (var ai = 0; ai < ancAttrs.length; ai++) {
        if (hasSensitiveMarker(ancAttrs[ai])) return true;
      }
      if (ancTag === 'label') {
        var wrapTxt = anc.innerText || anc.textContent;
        if (hasSensitiveMarker(wrapTxt)) return true;
      }
      anc = anc.parentElement;
      depth++;
    }
    return false;
  }

  function implicitRole(el) {
    var explicit = el.getAttribute && el.getAttribute('role');
    if (explicit) return String(explicit).toLowerCase();
    var tag = String(el.tagName || '').toLowerCase();
    if (tag === 'a' && el.hasAttribute && el.hasAttribute('href')) return 'link';
    if (tag === 'button') return 'button';
    if (tag === 'textarea') return 'textbox';
    if (tag === 'select') return 'combobox';
    if (tag === 'input') {
      var tp = String((el.getAttribute && el.getAttribute('type')) || 'text').toLowerCase();
      if (tp === 'submit' || tp === 'button' || tp === 'reset') return 'button';
      if (tp === 'checkbox') return 'checkbox';
      if (tp === 'radio') return 'radio';
      if (tp !== 'hidden') return 'textbox';
    }
    if (/^h[1-6]$/.test(tag)) return 'heading';
    return '';
  }

  function cssEscapeIdent(val) {
    try {
      if (window.CSS && typeof CSS.escape === 'function') return CSS.escape(val);
    } catch (_) {}
    return String(val).replace(/[^a-zA-Z0-9_-]/g, '\\$&');
  }

  function isUniqueSelector(sel, el) {
    if (!sel || typeof document === 'undefined' || !document.querySelectorAll) return false;
    try {
      var list = document.querySelectorAll(sel);
      return list.length === 1 && list[0] === el;
    } catch (_) {
      return false;
    }
  }

  function cssPath(el) {
    if (!el || el.nodeType !== 1) return '';
    if (el.id) {
      var idSel = '#' + cssEscapeIdent(el.id);
      if (isUniqueSelector(idSel, el)) return idSel;
    }
    var tid = el.getAttribute && el.getAttribute('data-testid');
    if (tid) {
      var tidSel = '[data-testid="' + String(tid).replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(tidSel, el)) return tidSel;
    }
    var nm = el.getAttribute && el.getAttribute('name');
    var tag = String(el.tagName || 'div').toLowerCase();
    if (nm) {
      var nmSel = tag + '[name="' + String(nm).replace(/\\/g, '\\\\').replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(nmSel, el)) return nmSel;
    }
    var parts = [];
    var cur = el;
    while (cur && cur.nodeType === 1 && parts.length < 16) {
      var t = String(cur.tagName || 'div').toLowerCase();
      if (cur !== el && cur.id) {
        var ancIdSel = '#' + cssEscapeIdent(cur.id);
        if (isUniqueSelector(ancIdSel, cur)) {
          parts.unshift(ancIdSel);
          var joinedWithId = parts.join(' > ');
          if (isUniqueSelector(joinedWithId, el)) return joinedWithId;
          break;
        }
      }
      var idx = 1;
      var sib = cur.previousElementSibling;
      while (sib) {
        if (sib.tagName === cur.tagName) idx++;
        sib = sib.previousElementSibling;
      }
      parts.unshift(t + ':nth-of-type(' + idx + ')');
      var candidate = parts.join(' > ');
      if (isUniqueSelector(candidate, el)) return candidate;
      if (t === 'html') break;
      cur = cur.parentElement;
    }
    return parts.join(' > ');
  }

  function buildLocator(el) {
    var tid = el.getAttribute ? el.getAttribute('data-testid') : null;
    var aria = el.getAttribute ? el.getAttribute('aria-label') : null;
    var role = implicitRole(el) || null;
    var nameAttr = el.getAttribute ? el.getAttribute('name') : null;
    var rawText = String(el.innerText || el.textContent || (el.getAttribute && el.getAttribute('placeholder')) || '').replace(/\s+/g, ' ').trim();
    var textAnchor = rawText ? rawText.slice(0, 80) : null;
    var css = cssPath(el) || null;
    return {
      test_id: tid || null,
      aria_label: aria || null,
      role: role,
      text_anchor: textAnchor,
      css_selector: css,
      name_attr: nameAttr || null
    };
  }

  function emit(kind, el) {
    if (!window.__gpuiDomRecorderEnabled) return;
    if (!el || el.nodeType !== 1) return;
    var sensitive = isSensitive(el);
    var value = null;
    if (kind === 'input' || kind === 'change') {
      if (sensitive) {
        value = '[REDACTED]';
      } else if (typeof el.value === 'string') {
        value = el.value.slice(0, 500);
      } else if (el.isContentEditable) {
        value = String(el.innerText || el.textContent || '').slice(0, 500);
      }
    }
    var loc = buildLocator(el);
    if (sensitive && loc.text_anchor) {
      loc.text_anchor = '[REDACTED]';
    }
    var payload = {
      event_kind: kind,
      locator: loc,
      value: value,
      is_sensitive: !!sensitive,
      page_url: String((window.location && window.location.href) || ''),
      timestamp_ms: Date.now()
    };
    try {
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.gpuiBrowserRecorder) {
        window.webkit.messageHandlers.gpuiBrowserRecorder.postMessage(payload);
      }
    } catch (_) {}
  }

  function findInteractiveTarget(node) {
    var cur = node;
    while (cur && cur.nodeType !== 1) cur = cur.parentElement;
    while (cur && cur.nodeType === 1) {
      var tag = String(cur.tagName || '').toLowerCase();
      if (
        tag === 'button' || tag === 'a' || tag === 'input' || tag === 'select' || tag === 'textarea' ||
        (cur.getAttribute && (cur.getAttribute('data-testid') || cur.getAttribute('role') || cur.getAttribute('aria-label'))) ||
        cur.isContentEditable
      ) {
        return cur;
      }
      cur = cur.parentElement;
    }
    return node && node.nodeType === 1 ? node : null;
  }

  document.addEventListener('click', function(ev) {
    if (!window.__gpuiDomRecorderEnabled) return;
    var t = findInteractiveTarget(ev.target);
    if (t) emit('click', t);
  }, true);
  document.addEventListener('input', function(ev) {
    if (!window.__gpuiDomRecorderEnabled) return;
    var t = ev.target && ev.target.nodeType === 1 ? ev.target : null;
    if (t) emit('input', t);
  }, true);
  document.addEventListener('change', function(ev) {
    if (!window.__gpuiDomRecorderEnabled) return;
    var t = ev.target && ev.target.nodeType === 1 ? ev.target : null;
    if (t) emit('change', t);
  }, true);
  document.addEventListener('submit', function(ev) {
    if (!window.__gpuiDomRecorderEnabled) return;
    var t = ev.target && ev.target.nodeType === 1 ? ev.target : null;
    if (t) emit('submit', t);
  }, true);
})();
"#;

/// Returns `true` when running inside headless/offline tests where native AppKit child views must not be attached.
pub fn is_headless_or_offline_test_env() -> bool {
    std::env::var("GPUI_OFFLINE_TEST").is_ok()
        || std::env::var("GPUI_MINIAPP_HEADLESS_CHILD").is_ok()
}

/// Visual/lifecycle presentation mode for a pooled Swipe Feed scene `WKWebView` slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneSlotPresentation {
    /// Visible, opaque (`alphaValue = 1.0`), `zPosition = 0.0` (above `Prewarming`/`Parked` slots
    /// without eclipsing sibling floating MiniApp/Browser overlays), and interactive (`hitTest:` & focus enabled).
    Active,
    /// In-window and unhidden (`isHidden = NO`) so macOS `DisplayRefreshMonitor` drives `rAF` and
    /// WebGL shader compilation invisibly (`alphaValue = 0.001`, `zPosition = -10.0`) with hit-testing
    /// and `firstResponder` strictly disabled and media left suspended.
    Prewarming,
    /// Hidden (`isHidden = YES`), zero alpha, far-back z-order (`zPosition = -20.0`),
    /// non-interactive, and media-suspended (`set_media_suspended(true)`).
    Parked,
    /// Resident warm neighbor (`N + dir`) occluded behind opaque `Active` (`isHidden = NO`,
    /// `alphaValue = 1.0`, `zPosition = -10.0`, `WKInactiveSchedulingPolicyThrottle`) so its
    /// composited Metal `IOSurface` stays resident in GPU VRAM while JS `rAF` is frozen at 0% GPU.
    WarmStandby,
}

/// Configuration for attaching an [`EmbeddedWkWebView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WkWebViewConfig {
    pub profile_id: Option<String>,
    pub ephemeral: bool,
    pub inject_telegram_proxy: bool,
    pub enable_fabushi_host_bridge: bool,
    pub inject_observer_scripts: bool,
    pub require_isolated_data_store: bool,
    pub allowed_nav_origins: Vec<String>,
    pub enable_dom_recorder: bool,
    pub load_popups_in_same_tab: bool,
    pub allow_file_urls: bool,
    pub is_dark_mode: bool,
    pub downloads_dir: Option<PathBuf>,
    pub disable_navigation_gestures: bool,
    pub non_persistent_data_store: bool,
    pub disable_inactive_throttling: bool,
    pub is_scene_slot: bool,
    pub adopt_popups_in_workspace: bool,
}

impl WkWebViewConfig {
    pub fn miniapp_default() -> Self {
        Self {
            profile_id: None,
            ephemeral: false,
            inject_telegram_proxy: true,
            enable_fabushi_host_bridge: true,
            inject_observer_scripts: true,
            require_isolated_data_store: false,
            allowed_nav_origins: Vec::new(),
            enable_dom_recorder: false,
            load_popups_in_same_tab: false,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: false,
            non_persistent_data_store: false,
            disable_inactive_throttling: false,
            is_scene_slot: false,
            adopt_popups_in_workspace: false,
        }
    }

    /// Mini App configuration isolated into an account-scoped `WKWebsiteDataStore` profile.
    pub fn miniapp_for_profile(profile_id: impl Into<String>) -> Self {
        let trimmed = profile_id.into().trim().to_string();
        Self {
            profile_id: if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            },
            ephemeral: false,
            inject_telegram_proxy: true,
            enable_fabushi_host_bridge: true,
            inject_observer_scripts: true,
            require_isolated_data_store: false,
            allowed_nav_origins: Vec::new(),
            enable_dom_recorder: false,
            load_popups_in_same_tab: false,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: false,
            non_persistent_data_store: false,
            disable_inactive_throttling: false,
            is_scene_slot: false,
            adopt_popups_in_workspace: false,
        }
    }

    /// Standalone third-party website (`hostedUrl`) MiniApp configuration:
    /// - Strictly partitioned per-`app_id` `WKWebsiteDataStore` (falls back to `nonPersistentDataStore`,
    ///   NEVER shares `defaultDataStore` cookies/localStorage with Fabushi or other MiniApps)
    /// - NEVER injects `TELEGRAM_WEBVIEW_PROXY_BOOT_JS` or `fabushiHost` privileged message handlers
    ///   when `inject_compat_bridge == false` (`HostedWebBridgeMode::None`)
    /// - Enforces `allowed_nav_origins` in `WKNavigationDelegate`
    pub fn hosted_web_isolated(
        app_id: impl Into<String>,
        account_scope: Option<&str>,
        allowed_nav_origins: Vec<String>,
        inject_compat_bridge: bool,
    ) -> Self {
        let clean_app = app_id.into().trim().to_string();
        let scope = account_scope
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        let profile_id = if clean_app.is_empty() {
            None
        } else {
            Some(format!("acct:{scope}:hosted-app:{clean_app}"))
        };
        Self {
            profile_id,
            ephemeral: false,
            inject_telegram_proxy: inject_compat_bridge,
            enable_fabushi_host_bridge: false,
            inject_observer_scripts: inject_compat_bridge,
            require_isolated_data_store: true,
            allowed_nav_origins,
            enable_dom_recorder: false,
            load_popups_in_same_tab: false,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: false,
            non_persistent_data_store: false,
            disable_inactive_throttling: false,
            is_scene_slot: false,
            adopt_popups_in_workspace: false,
        }
    }

    pub fn browser_profile(profile_id: impl Into<String>) -> Self {
        let trimmed = profile_id.into().trim().to_string();
        Self {
            profile_id: if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            },
            ephemeral: false,
            inject_telegram_proxy: false,
            enable_fabushi_host_bridge: true,
            inject_observer_scripts: true,
            require_isolated_data_store: false,
            allowed_nav_origins: Vec::new(),
            enable_dom_recorder: true,
            load_popups_in_same_tab: false,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: false,
            non_persistent_data_store: false,
            disable_inactive_throttling: false,
            is_scene_slot: false,
            adopt_popups_in_workspace: true,
        }
    }

    /// Persistent-cache loopback scene/game preset for the 4-slot Swipe Feed recycler pool:
    /// - Uses a scoped persistent `WKWebsiteDataStore` (`fabushi:scenes-loopback`) so Three.js
    ///   r180 and immutable loopback assets stay cached in WebKit across slides.
    /// - Sets `require_isolated_data_store = false` and `inject_telegram_proxy = false` so
    ///   `require_user_click_for_focus` is `false` and `claim_first_responder()` works zero-click.
    /// - Disables back/forward & magnification gestures so 3D drag/zoom is never hijacked.
    pub fn scene_loopback_pooled() -> Self {
        Self {
            profile_id: Some("fabushi:scenes-loopback".to_string()),
            ephemeral: false,
            inject_telegram_proxy: false,
            enable_fabushi_host_bridge: false,
            inject_observer_scripts: false,
            require_isolated_data_store: false,
            allowed_nav_origins: Vec::new(),
            enable_dom_recorder: false,
            load_popups_in_same_tab: true,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: true,
            non_persistent_data_store: false,
            disable_inactive_throttling: true,
            is_scene_slot: true,
            adopt_popups_in_workspace: false,
        }
    }

    /// Per-slot isolated scene/game preset for the fixed 4-slot Swipe Feed recycler pool:
    /// - Uses a deterministic persistent per-slot `WKWebsiteDataStore` (`fabushi:scenes-slot-v2-{idx}`)
    ///   via macOS 14+ `dataStoreForIdentifier:` (falling back cleanly to `defaultDataStore` on
    ///   macOS 12–13) so each slot keeps its own isolated `WebContent` process while persisting
    ///   WebKit HTTP caches, JSC bytecode caches, and compiled ANGLE/Metal GPU shader caches across
    ///   slides and app launches.
    /// - Sets `disable_inactive_throttling = true` (`WKInactiveSchedulingPolicyNone` on macOS 14+)
    ///   so prewarming slots are never throttled or suspended before visual readiness.
    /// - Sets `is_scene_slot = true` while keeping `require_isolated_data_store = false` and
    ///   `inject_telegram_proxy = false` so zero-click `claim_first_responder()` stays enabled and
    ///   `set_hidden(false)` never silently unmutes audio.
    pub fn scene_slot_isolated(slot_idx: usize) -> Self {
        Self {
            profile_id: Some(format!("fabushi:scenes-slot-v2-{slot_idx}")),
            ephemeral: false,
            inject_telegram_proxy: false,
            enable_fabushi_host_bridge: false,
            inject_observer_scripts: false,
            require_isolated_data_store: false,
            allowed_nav_origins: Vec::new(),
            enable_dom_recorder: false,
            load_popups_in_same_tab: true,
            allow_file_urls: false,
            is_dark_mode: true,
            downloads_dir: None,
            disable_navigation_gestures: true,
            non_persistent_data_store: false,
            disable_inactive_throttling: true,
            is_scene_slot: true,
            adopt_popups_in_workspace: false,
        }
    }

    pub fn with_dark_mode(mut self, is_dark: bool) -> Self {
        self.is_dark_mode = is_dark;
        self
    }

    pub fn with_downloads_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.downloads_dir = dir;
        self
    }

    pub fn with_disable_navigation_gestures(mut self, disable: bool) -> Self {
        self.disable_navigation_gestures = disable;
        self
    }

    pub fn with_require_isolated_data_store(mut self, require: bool) -> Self {
        self.require_isolated_data_store = require;
        self
    }
}

impl Default for WkWebViewConfig {
    fn default() -> Self {
        Self::miniapp_default()
    }
}

/// Semantic DOM event recorded by `WK_DOM_RECORDER_JS` inside `WKWebView`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordedDomEvent {
    pub event_kind: String,
    pub locator: SemanticLocator,
    pub value: Option<String>,
    pub is_sensitive: bool,
    pub page_url: String,
    pub timestamp_ms: i64,
}

/// Events emitted from an [`EmbeddedWkWebView`] to GPUI subscribers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WkWebViewEvent {
    BridgeMessage {
        event_type: String,
        event_data: String,
    },
    FabushiHostRpc {
        request_json: String,
    },
    SceneBridgeJson {
        payload_json: String,
    },
    FabushiAppCrashed {
        app_id: String,
        reason: String,
    },
    NavigationChanged {
        url: String,
        can_go_back: bool,
        can_go_forward: bool,
    },
    TitleChanged {
        title: String,
    },
    LoadingChanged {
        is_loading: bool,
    },
    NavigationFailed {
        url: String,
        error: String,
    },
    PopupRequested {
        url: String,
    },
    AdoptedPopup {
        popup_id: u64,
        url: String,
    },
    OpenInNewTab {
        url: String,
    },
    DownloadUpdated {
        id: String,
        name: String,
        path: String,
        source_url: Option<String>,
        mime: String,
        bytes: u64,
        completed: bool,
        failed_error: Option<String>,
    },
    RecordedDomAction(RecordedDomEvent),
    PasskeyRefused(WkPasskeyRefusedEvent),
    BecameFirstResponder,
}

/// Zero-allocation native scroll/swipe gesture events emitted from `GPUIWKWebView::scrollWheel:`
/// when browse-mode host scroll ownership is active (`SP-F07`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeSceneScrollEvent {
    /// Live 1:1 finger-drag offset (hundredths of a logical point).
    Drag { offset_y_x100: i32 },
    /// Committed vertical swipe with gesture velocity (`pt/s * 100`) and starting drag offset (`pt * 100`).
    SwipeCommit {
        direction: i8,
        velocity_x100: i32,
        drag_offset_y_x100: i32,
    },
}

fn normalize_sensitivity_text(raw: &str) -> (String, String) {
    let mut spaced = String::with_capacity(raw.len() + 8);
    let mut prev_is_lower_or_digit = false;
    let mut prev_was_space = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_is_lower_or_digit && !prev_was_space {
                spaced.push(' ');
            }
            spaced.push(ch.to_ascii_lowercase());
            prev_is_lower_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
            prev_was_space = false;
        } else {
            if !prev_was_space {
                spaced.push(' ');
                prev_was_space = true;
            }
            prev_is_lower_or_digit = false;
        }
    }
    let trimmed = spaced.trim().to_string();
    let compact: String = trimmed.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    (trimmed, compact)
}

pub fn has_sensitive_marker_text(raw: &str) -> bool {
    let (spaced, compact) = normalize_sensitivity_text(raw);
    if spaced.is_empty() {
        return false;
    }
    const SPACED_MARKERS: &[&str] = &[
        "password",
        "passwd",
        "passcode",
        "one time code",
        "totp",
        "secret",
        "api key",
        "private key",
        "secret key",
        "access token",
        "auth token",
        "session id",
        "authorization",
        "credential",
        "mnemonic",
        "ct0",
    ];
    if SPACED_MARKERS.iter().any(|m| spaced.contains(m)) {
        return true;
    }
    const COMPACT_MARKERS: &[&str] = &[
        "apikey",
        "privatekey",
        "secretkey",
        "accesstoken",
        "authtoken",
        "sessionid",
        "onetimecode",
    ];
    if COMPACT_MARKERS.iter().any(|m| compact.contains(m)) {
        return true;
    }
    spaced.split(' ').any(|tok| {
        matches!(
            tok,
            "pwd" | "otp" | "token" | "pin" | "cookie" | "seed" | "ct0"
        )
    })
}

pub fn is_sensitive_locator_hint(locator: &SemanticLocator) -> bool {
    if locator.is_sensitive_hint() {
        return true;
    }
    [
        locator.test_id.as_deref(),
        locator.aria_label.as_deref(),
        locator.role.as_deref(),
        locator.text_anchor.as_deref(),
        locator.css_selector.as_deref(),
        locator.name_attr.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(has_sensitive_marker_text)
}

pub fn parse_recorded_dom_event(val: &Value) -> Option<RecordedDomEvent> {
    let mut parsed: RecordedDomEvent = serde_json::from_value(val.clone()).ok()?;
    if parsed.event_kind.trim().is_empty() {
        return None;
    }
    if parsed.is_sensitive || is_sensitive_locator_hint(&parsed.locator) {
        parsed.is_sensitive = true;
        if parsed.value.is_some()
            || parsed.event_kind == "input"
            || parsed.event_kind == "change"
        {
            parsed.value = Some("[REDACTED]".to_string());
        }
        if parsed.locator.text_anchor.is_some() {
            parsed.locator.text_anchor = Some("[REDACTED]".to_string());
        }
    }
    Some(parsed)
}

/// Computes the `NSHTTPCookieDomain` string for a normalized [`BrowserCookie`].
///
/// When `host_only` is `false`, `WKHTTPCookieStore` / `NSHTTPCookie` requires a leading `.`
/// so exported cookies preserve `host_only == false` and subdomain matching. When `host_only`
/// is `true` (or the cookie is strictly host-only such as `__Host-` / `mp.weixin.qq.com` auth
/// cookies), any leading `.` is stripped.
pub fn wk_ns_cookie_domain(cookie: &BrowserCookie) -> String {
    let trimmed = cookie.domain.trim().to_ascii_lowercase();
    let bare = trimmed.trim_start_matches('.');
    if cookie.host_only
        || bot_browser::browser_sync::is_strictly_host_only_known_cookie(&trimmed, &cookie.name)
    {
        bare.to_string()
    } else if bare.is_empty() {
        String::new()
    } else {
        format!(".{bare}")
    }
}

/// Computes `NSHTTPCookieOriginURL` for host-only cookies so Apple's `NSHTTPCookie` /
/// `WKHTTPCookieStore` creates a true host-only cookie (omitting `NSHTTPCookieDomain`).
/// Returns `None` for domain cookies that should be created with `NSHTTPCookieDomain = ".domain"`.
pub fn wk_ns_cookie_origin_url(cookie: &BrowserCookie) -> Option<String> {
    let trimmed = cookie.domain.trim().to_ascii_lowercase();
    let is_host_only = cookie.host_only
        || bot_browser::browser_sync::is_strictly_host_only_known_cookie(&trimmed, &cookie.name);
    if !is_host_only {
        return None;
    }
    let bare = trimmed.trim_start_matches('.');
    if bare.is_empty() {
        return None;
    }
    let host_for_url = if bare.contains(':') && !bare.starts_with('[') {
        format!("[{bare}]")
    } else {
        bare.to_string()
    };
    let scheme = if cookie.secure { "https" } else { "http" };
    let path = if cookie.path.trim().is_empty() {
        "/"
    } else if cookie.path.starts_with('/') {
        cookie.path.as_str()
    } else {
        "/"
    };
    Some(format!("{scheme}://{host_for_url}{path}"))
}

/// Maps `SameSitePolicy` to Apple's `NSHTTPCookieSameSitePolicy` string constants (`"Lax"` /
/// `"Strict"`). Returns `None` for `SameSitePolicy::None` because Foundation omits the key for
/// unrestricted cookies.
pub fn wk_ns_cookie_same_site_value(same_site: SameSitePolicy) -> Option<&'static str> {
    match same_site {
        SameSitePolicy::Strict => Some("Strict"),
        SameSitePolicy::Lax => Some("Lax"),
        SameSitePolicy::None => None,
    }
}

pub fn validate_and_normalize_wk_cookie(
    cookie: &mut BrowserCookie,
) -> Result<(), BotBrowserError> {
    if cookie
        .name
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';' | '='))
    {
        return Err(BotBrowserError::CookieImport(
            "cookie name contains disallowed control characters".to_string(),
        ));
    }
    let trimmed_name = cookie.name.trim();
    if trimmed_name.is_empty() {
        return Err(BotBrowserError::CookieImport(
            "cookie name cannot be empty".to_string(),
        ));
    }
    cookie.name = trimmed_name.to_string();

    if cookie
        .value
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' value contains disallowed control characters",
            cookie.name
        )));
    }

    let trimmed_domain = cookie.domain.trim().to_ascii_lowercase();
    if trimmed_domain.is_empty()
        || trimmed_domain
            .chars()
            .any(|c| c.is_whitespace() || c.is_ascii_control() || matches!(c, '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' has invalid domain",
            cookie.name
        )));
    }
    if cookie.name.starts_with("__Host-")
        || bot_browser::browser_sync::is_strictly_host_only_known_cookie(
            &trimmed_domain,
            &cookie.name,
        )
    {
        cookie.host_only = true;
    }
    cookie.domain = if cookie.host_only {
        trimmed_domain.trim_start_matches('.').to_string()
    } else {
        trimmed_domain
    };
    if cookie.domain.is_empty() {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' has invalid domain",
            cookie.name
        )));
    }

    if cookie
        .path
        .chars()
        .any(|c| c.is_ascii_control() || matches!(c, '\r' | '\n' | '\0' | ';'))
    {
        return Err(BotBrowserError::CookieImport(format!(
            "cookie '{}' path contains disallowed control characters or ';'",
            cookie.name
        )));
    }
    let trimmed_path = cookie.path.trim();
    if trimmed_path.is_empty() {
        cookie.path = "/".to_string();
    } else if !trimmed_path.starts_with('/') {
        cookie.path = format!("/{trimmed_path}");
    } else {
        cookie.path = trimmed_path.to_string();
    }

    if cookie.expires.is_some_and(|e| e <= 0) {
        cookie.expires = None;
    }
    cookie.session = cookie.expires.is_none();

    Ok(())
}

fn is_blocked_metadata_host(raw_host: &str) -> bool {
    let trimmed = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split('%')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if trimmed == "metadata.google.internal"
        || trimmed.ends_with(".metadata.google.internal")
        || trimmed == "metadata.goog"
        || trimmed.ends_with(".metadata.goog")
        || trimmed == "metadata"
        || trimmed == "169.254.169.254"
    {
        return true;
    }

    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        let v4_opt = match ip {
            std::net::IpAddr::V4(v4) => Some(v4),
            std::net::IpAddr::V6(v6) => {
                let segs = v6.segments();
                if segs[0] == 0xfd00 && segs[1] == 0x0ec2 {
                    return true;
                }
                v6.to_ipv4_mapped()
            }
        };
        if let Some(v4) = v4_opt {
            if v4.is_link_local() {
                return true;
            }
        }
    }

    false
}

pub fn validate_wk_navigation_url(
    url: &str,
    allow_file_urls: bool,
) -> Result<Option<NormalizedOrigin>, BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::InvalidOrigin(
            "navigation URL cannot be empty".to_string(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("about:") || lower.starts_with("blob:") || lower.starts_with("data:") {
        return Ok(None);
    }
    if super::fapp_host::is_fabushi_app_uri(trimmed) {
        if super::fapp_host::parse_desktop_fapp_uri(trimmed).is_ok() {
            return Ok(None);
        }
        return Err(BotBrowserError::InvalidOrigin(
            "invalid fabushi-app:// URI".to_string(),
        ));
    }
    if lower.starts_with("file://") {
        if allow_file_urls {
            return Ok(None);
        }
        return Err(BotBrowserError::InvalidOrigin(
            "file:// navigation is disabled for this WebView".to_string(),
        ));
    }
    let origin = NormalizedOrigin::parse(trimmed)?;
    if is_blocked_metadata_host(origin.host()) {
        return Err(BotBrowserError::InvalidOrigin(
            "blocked cloud metadata endpoint URL".to_string(),
        ));
    }
    Ok(Some(origin))
}

fn deterministic_profile_uuid_string(profile_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"gpui_telegram_wkwebview_profile:");
    hasher.update(profile_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    // Set UUID v5-compatible version (5) and RFC4122 variant bits.
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Raw straight-alpha BGRA8 snapshot captured directly from `WKWebView`'s GPU IOSurface
/// (`takeSnapshotWithConfiguration:`) with zero PNG encoding/decoding overhead.
#[derive(Debug, Clone)]
pub struct WkWebViewBgraSnapshot {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Owned heap-copied ObjC completion block for a queued `WKUIDelegate` JS dialog.
///
/// Always completed and released on the AppKit main thread via [`Self::complete_on_main_thread`]
/// (or defensively in [`Drop`]) so WebKit never raises an uncalled-completion-handler exception.
pub struct MacOsDialogCompletion {
    kind: WkJsDialogKind,
    block_ptr: usize,
    default_text: Option<String>,
}

impl MacOsDialogCompletion {
    /// Invokes the copied ObjC completion handler once on the AppKit main thread and releases it.
    unsafe fn complete_on_main_thread(&mut self, accept: bool, prompt_text: Option<&str>) {
        let raw_ptr = std::mem::replace(&mut self.block_ptr, 0);
        if raw_ptr == 0 {
            return;
        }
        let blk = raw_ptr as *mut ObjcBlockLayout;
        unsafe {
            match self.kind {
                WkJsDialogKind::Alert => {
                    let f: unsafe extern "C" fn(*mut ObjcBlockLayout) =
                        std::mem::transmute((*blk).invoke);
                    f(blk);
                }
                WkJsDialogKind::Confirm => {
                    let f: unsafe extern "C" fn(*mut ObjcBlockLayout, BOOL) =
                        std::mem::transmute((*blk).invoke);
                    f(blk, if accept { YES } else { NO });
                }
                WkJsDialogKind::Prompt => {
                    let mut result_ns: *mut Object = ptr::null_mut();
                    let mut should_release = false;
                    if accept {
                        let chosen = prompt_text
                            .or(self.default_text.as_deref())
                            .unwrap_or("");
                        result_ns = alloc_nsstring(chosen);
                        should_release = !result_ns.is_null();
                    }
                    let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                        std::mem::transmute((*blk).invoke);
                    f(blk, result_ns);
                    if should_release {
                        let _: () = msg_send![result_ns, release];
                    }
                }
            }
            _Block_release(blk as *const c_void);
        }
    }

    /// Releases our extra `_Block_copy` retain without invoking the block (used ONLY when the
    /// caller will immediately invoke the original `completion_handler` on the same thread).
    unsafe fn release_without_invoking_on_main_thread(&mut self) {
        let raw_ptr = std::mem::replace(&mut self.block_ptr, 0);
        if raw_ptr != 0 {
            unsafe {
                _Block_release(raw_ptr as *const c_void);
            }
        }
    }
}

impl Drop for MacOsDialogCompletion {
    fn drop(&mut self) {
        let raw_ptr = std::mem::replace(&mut self.block_ptr, 0);
        if raw_ptr != 0 {
            let mut cleanup = Self {
                kind: self.kind,
                block_ptr: raw_ptr,
                default_text: self.default_text.take(),
            };
            run_on_main_thread(move || unsafe {
                cleanup.complete_on_main_thread(false, None);
            });
        }
    }
}

/// Owned heap-copied ObjC completion block for an intercepted `WKUIDelegate::runOpenPanel` chooser.
pub struct MacOsFileChooserCompletion {
    block_ptr: usize,
}

impl MacOsFileChooserCompletion {
    unsafe fn complete_on_main_thread(&mut self, paths: Option<&[PathBuf]>) {
        let raw_ptr = std::mem::replace(&mut self.block_ptr, 0);
        if raw_ptr == 0 {
            return;
        }
        let blk = raw_ptr as *mut ObjcBlockLayout;
        unsafe {
            let mut urls_arr: *mut Object = ptr::null_mut();
            let mut should_release = false;
            if let Some(files) = paths {
                if !files.is_empty() {
                    let arr: *mut Object =
                        msg_send![class!(NSMutableArray), arrayWithCapacity: files.len()];
                    if !arr.is_null() {
                        for p in files {
                            let s = p.to_string_lossy();
                            let ns_s = alloc_nsstring(&s);
                            let ns_u: *mut Object =
                                msg_send![class!(NSURL), fileURLWithPath: ns_s];
                            let _: () = msg_send![ns_s, release];
                            if !ns_u.is_null() {
                                let _: () = msg_send![arr, addObject: ns_u];
                            }
                        }
                        let _: *mut Object = msg_send![arr, retain];
                        urls_arr = arr;
                        should_release = true;
                    }
                }
            }
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                std::mem::transmute((*blk).invoke);
            f(blk, urls_arr);
            if should_release {
                let _: () = msg_send![urls_arr, release];
            }
            _Block_release(blk as *const c_void);
        }
    }
}

impl Drop for MacOsFileChooserCompletion {
    fn drop(&mut self) {
        let raw_ptr = std::mem::replace(&mut self.block_ptr, 0);
        if raw_ptr != 0 {
            let mut cleanup = Self { block_ptr: raw_ptr };
            run_on_main_thread(move || unsafe {
                cleanup.complete_on_main_thread(None);
            });
        }
    }
}

#[derive(Clone)]
pub struct FappFastPathBinding {
    pub host: Arc<super::fapp_host::DesktopFappHost>,
    pub app_id: String,
    pub origin_prefix: String,
    pub session_gen: u64,
}

static LAST_NATIVE_SCENE_SWIPE_COMMIT_AT: LazyLock<Mutex<Option<Instant>>> =
    LazyLock::new(|| Mutex::new(None));

fn record_native_scene_swipe_commit(now: Instant) {
    if let Ok(mut guard) = LAST_NATIVE_SCENE_SWIPE_COMMIT_AT.lock() {
        *guard = Some(now);
    }
}

fn is_within_native_scene_swipe_cooldown(now: Instant, cooldown_ms: u128) -> bool {
    LAST_NATIVE_SCENE_SWIPE_COMMIT_AT
        .lock()
        .ok()
        .and_then(|guard| *guard)
        .is_some_and(|last_commit| {
            now.saturating_duration_since(last_commit).as_millis() < cooldown_ms
        })
}

#[derive(Debug, Default)]
pub struct NativeScrollGestureState {
    pub accum_dy: f64,
    pub last_event_at: Option<Instant>,
    pub last_velocity_pt_per_s: f64,
    pub ignore_momentum_tail: bool,
    pub active_drag: bool,
    pub last_drag_emitted_x100: i32,
}

pub struct SharedWebViewState {
    pub id: u64,
    pub alive: AtomicBool,
    pub is_miniapp_surface: bool,
    pub is_scene_slot: bool,
    pub scene_interactive: AtomicBool,
    pub host_scroll_swipe_enabled: AtomicBool,
    pub native_scroll_state: Mutex<NativeScrollGestureState>,
    pub native_scroll_events: Mutex<VecDeque<NativeSceneScrollEvent>>,
    pub desired_media_suspended: AtomicBool,
    pub media_suspended_applied: AtomicBool,
    pub ai_controlling: AtomicBool,
    pub current_url: RwLock<String>,
    pub page_title: RwLock<String>,
    pub is_loading: AtomicBool,
    pub can_go_back: AtomicBool,
    pub can_go_forward: AtomicBool,
    pub nav_seq: AtomicU64,
    pub last_nav_error: RwLock<Option<String>>,
    pub nav_notify: Notify,
    pub dom_recording_enabled: AtomicBool,
    pub allow_file_urls: AtomicBool,
    pub load_popups_in_same_tab: AtomicBool,
    pub adopt_popups_in_workspace: AtomicBool,
    pub allow_first_responder: AtomicBool,
    pub auto_claim_on_click: AtomicBool,
    pub keyboard_focus_granted: AtomicBool,
    pub require_user_click_for_focus: AtomicBool,
    pub in_user_mouse_down: AtomicBool,
    pub last_yielded_mouse_event_number: AtomicI64,
    pub ignore_hit_test: AtomicBool,
    pub drag_passthrough: AtomicBool,
    pub popover_passthrough: AtomicBool,
    pub became_first_responder: AtomicBool,
    pub snapshot_in_flight: AtomicBool,
    pub pending_bgra_snapshot: Mutex<Option<WkWebViewBgraSnapshot>>,
    pub pending_dialogs: Mutex<WkJsDialogQueue<MacOsDialogCompletion>>,
    pub downloads_dir: RwLock<Option<PathBuf>>,
    pub session_sandbox: RwLock<Option<Arc<SessionSandbox>>>,
    pub download_tracker: Mutex<WkDownloadTracker>,
    pub downloads_notify: Notify,
    pub popup_queue: Mutex<WkPopupQueue>,
    pub popup_notify: Notify,
    pub file_chooser_queue: Mutex<WkFileChooserQueue<MacOsFileChooserCompletion>>,
    pub file_chooser_notify: Notify,
    pub last_action_started_ms: AtomicI64,
    pub pinned_fapp_id: RwLock<Option<String>>,
    pub pinned_fapp_origin_prefix: RwLock<Option<String>>,
    pub fapp_fast_path: RwLock<Option<FappFastPathBinding>>,
    pub fapp_rpc_session_gen: AtomicU64,
    pub fapp_response_batch: Arc<super::fapp_host::FappResponseBatchQueue>,
    pub fapp_deferred_outcomes:
        Mutex<VecDeque<(String, u64, super::fapp_host::FappRpcDispatchOutcome)>>,
    pub allowed_nav_origins: RwLock<Vec<String>>,
    pub event_queue: Arc<Mutex<VecDeque<WkWebViewEvent>>>,
    pub wakeup_pending: AtomicBool,
    pub wakeup_tx: UnboundedSender<()>,
}

impl SharedWebViewState {
    fn new(id: u64, config: &WkWebViewConfig, wakeup_tx: UnboundedSender<()>) -> Self {
        let is_miniapp_surface = !config.is_scene_slot
            && (config.inject_telegram_proxy
                || (config.require_isolated_data_store && !config.enable_dom_recorder));
        Self {
            id,
            alive: AtomicBool::new(true),
            is_miniapp_surface,
            is_scene_slot: config.is_scene_slot,
            scene_interactive: AtomicBool::new(!config.is_scene_slot),
            host_scroll_swipe_enabled: AtomicBool::new(false),
            native_scroll_state: Mutex::new(NativeScrollGestureState::default()),
            native_scroll_events: Mutex::new(VecDeque::new()),
            desired_media_suspended: AtomicBool::new(false),
            media_suspended_applied: AtomicBool::new(false),
            ai_controlling: AtomicBool::new(false),
            current_url: RwLock::new(String::new()),
            page_title: RwLock::new(String::new()),
            is_loading: AtomicBool::new(false),
            can_go_back: AtomicBool::new(false),
            can_go_forward: AtomicBool::new(false),
            nav_seq: AtomicU64::new(0),
            last_nav_error: RwLock::new(None),
            nav_notify: Notify::new(),
            dom_recording_enabled: AtomicBool::new(config.enable_dom_recorder),
            allow_file_urls: AtomicBool::new(config.allow_file_urls),
            load_popups_in_same_tab: AtomicBool::new(config.load_popups_in_same_tab),
            adopt_popups_in_workspace: AtomicBool::new(config.adopt_popups_in_workspace),
            allow_first_responder: AtomicBool::new(false),
            auto_claim_on_click: AtomicBool::new(
                config.disable_navigation_gestures && !config.inject_telegram_proxy,
            ),
            keyboard_focus_granted: AtomicBool::new(false),
            require_user_click_for_focus: AtomicBool::new(is_miniapp_surface),
            in_user_mouse_down: AtomicBool::new(false),
            last_yielded_mouse_event_number: AtomicI64::new(i64::MIN),
            ignore_hit_test: AtomicBool::new(true),
            drag_passthrough: AtomicBool::new(false),
            popover_passthrough: AtomicBool::new(false),
            became_first_responder: AtomicBool::new(false),
            snapshot_in_flight: AtomicBool::new(false),
            pending_bgra_snapshot: Mutex::new(None),
            pending_dialogs: Mutex::new(WkJsDialogQueue::new()),
            downloads_dir: RwLock::new(config.downloads_dir.clone()),
            session_sandbox: RwLock::new(None),
            download_tracker: Mutex::new(WkDownloadTracker::new()),
            downloads_notify: Notify::new(),
            popup_queue: Mutex::new(WkPopupQueue::new()),
            popup_notify: Notify::new(),
            file_chooser_queue: Mutex::new(WkFileChooserQueue::new()),
            file_chooser_notify: Notify::new(),
            last_action_started_ms: AtomicI64::new(0),
            pinned_fapp_id: RwLock::new(None),
            pinned_fapp_origin_prefix: RwLock::new(None),
            fapp_fast_path: RwLock::new(None),
            fapp_rpc_session_gen: AtomicU64::new(0),
            fapp_response_batch: Arc::new(super::fapp_host::FappResponseBatchQueue::new()),
            fapp_deferred_outcomes: Mutex::new(VecDeque::new()),
            allowed_nav_origins: RwLock::new(config.allowed_nav_origins.clone()),
            event_queue: Arc::new(Mutex::new(VecDeque::new())),
            wakeup_pending: AtomicBool::new(false),
            wakeup_tx,
        }
    }

    pub fn new_detached_closed_for_test() -> Arc<Self> {
        let (tx, _rx) = mpsc::unbounded_channel();
        let state = Self::new(
            NEXT_WEBVIEW_ID.fetch_add(1, Ordering::Relaxed),
            &WkWebViewConfig::browser_profile("test-closed"),
            tx,
        );
        state.alive.store(false, Ordering::Release);
        Arc::new(state)
    }

    fn push_event(&self, ev: WkWebViewEvent) {
        let should_wake = if let Ok(mut q) = self.event_queue.lock() {
            q.push_back(ev);
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        } else {
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        };
        if should_wake {
            let _ = self.wakeup_tx.send(());
        }
    }

    fn push_deferred_fapp_outcome(
        &self,
        app_id: String,
        session_gen: u64,
        outcome: super::fapp_host::FappRpcDispatchOutcome,
    ) {
        let should_wake = if let Ok(mut q) = self.fapp_deferred_outcomes.lock() {
            q.push_back((app_id, session_gen, outcome));
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        } else {
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        };
        if should_wake {
            let _ = self.wakeup_tx.send(());
        }
    }

    pub fn drain_deferred_fapp_outcomes(
        &self,
    ) -> Vec<(String, u64, super::fapp_host::FappRpcDispatchOutcome)> {
        match self.fapp_deferred_outcomes.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Drains all queued `WkWebViewEvent` items atomically with respect to `push_event`,
    /// resetting `wakeup_pending` under the queue mutex so concurrent bursts coalesce into
    /// a single wakeup without any lost-wakeup race.
    pub fn drain_queued_events(&self) -> Vec<WkWebViewEvent> {
        match self.event_queue.lock() {
            Ok(mut q) => {
                self.wakeup_pending.store(false, Ordering::Release);
                q.drain(..).collect()
            }
            Err(_) => {
                self.wakeup_pending.store(false, Ordering::Release);
                Vec::new()
            }
        }
    }

    fn push_native_scroll_event(&self, ev: NativeSceneScrollEvent) {
        let should_wake = if let Ok(mut q) = self.native_scroll_events.lock() {
            if matches!(ev, NativeSceneScrollEvent::Drag { .. })
                && matches!(q.back(), Some(NativeSceneScrollEvent::Drag { .. }))
            {
                let _ = q.pop_back();
            }
            q.push_back(ev);
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        } else {
            !self.wakeup_pending.swap(true, Ordering::AcqRel)
        };
        if should_wake {
            let _ = self.wakeup_tx.send(());
        }
    }

    pub fn drain_native_scroll_events(&self) -> Vec<NativeSceneScrollEvent> {
        match self.native_scroll_events.lock() {
            Ok(mut q) => q.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn emit_navigation_failed(&self, url: &str, error: String) {
        *self.last_nav_error.write() = Some(error.clone());
        self.is_loading.store(false, Ordering::Release);
        self.nav_seq.fetch_add(1, Ordering::AcqRel);
        self.nav_notify.notify_waiters();
        self.push_event(WkWebViewEvent::NavigationFailed {
            url: url.to_string(),
            error,
        });
        self.push_event(WkWebViewEvent::LoadingChanged { is_loading: false });
    }
}

/// Schedules a single coalesced main-queue flush that drains `shared.fapp_response_batch` and
/// delivers all completed pure-data `.fapp` RPC responses in one `evaluateJavaScript:` call.
///
/// Lifetime safety: checks `shared.alive` and `shared.fapp_rpc_session_gen == expected_gen` BEFORE
/// draining (so a stale flush can never steal a newer session's batch), and resolves the live
/// `WKWebView` handle strictly via the main-thread `WEBVIEW_REGISTRY` (removed before `release` in
/// `EmbeddedWkWebView::destroy()`), guaranteeing zero use-after-free.
fn flush_fapp_response_batch_on_main_thread(
    shared: Arc<SharedWebViewState>,
    expected_gen: u64,
) {
    run_on_main_thread(move || {
        if !shared.alive.load(Ordering::Acquire)
            || shared.fapp_rpc_session_gen.load(Ordering::Acquire) != expected_gen
        {
            return;
        }
        let batch = shared.fapp_response_batch.drain_all();
        if batch.is_empty() {
            return;
        }
        let js = super::fapp_host::build_fabushi_host_receive_batch_js(&batch);
        if js.is_empty() {
            return;
        }
        let id = shared.id;
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                return;
            };
            if handles.webview.is_null() {
                return;
            }
            unsafe {
                let script = alloc_nsstring(&js);
                let _: () = msg_send![
                    handles.webview,
                    evaluateJavaScript: script
                    completionHandler: ptr::null_mut::<c_void>()
                ];
                let _: () = msg_send![script, release];
            }
        });
    });
}

struct MainThreadWebViewHandles {
    webview: *mut Object,
    cookie_store: *mut Object,
    user_content_controller: *mut Object,
    script_handler: *mut Object,
    recorder_handler: *mut Object,
    fabushi_host_handler: *mut Object,
    scene_bridge_handler: *mut Object,
    passkey_handler: *mut Object,
    scheme_handler: *mut Object,
    nav_delegate: *mut Object,
    ui_delegate: *mut Object,
    kvo_observer: *mut Object,
}

struct ActiveWkDownload {
    download: *mut Object,
    delegate: *mut Object,
}

struct ActivePopupWindow {
    window: *mut Object,
    webview: *mut Object,
    delegate: *mut Object,
    nav_delegate: *mut Object,
}

struct PendingAdoptedPopup {
    webview: *mut Object,
}

thread_local! {
    static WEBVIEW_REGISTRY: RefCell<HashMap<u64, MainThreadWebViewHandles>> =
        RefCell::new(HashMap::new());
    static ACTIVE_WK_DOWNLOADS: RefCell<HashMap<u64, ActiveWkDownload>> =
        RefCell::new(HashMap::new());
    static ACTIVE_POPUP_WINDOWS: RefCell<HashMap<u64, ActivePopupWindow>> =
        RefCell::new(HashMap::new());
    static PENDING_ADOPTED_POPUPS: RefCell<HashMap<u64, PendingAdoptedPopup>> =
        RefCell::new(HashMap::new());
}

extern "C" fn main_queue_trampoline(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    autoreleasepool(|| {
        let boxed: Box<Box<dyn FnOnce() + Send>> =
            unsafe { Box::from_raw(ctx as *mut Box<dyn FnOnce() + Send>) };
        (*boxed)();
    });
}

fn run_on_main_thread<F>(f: F)
where
    F: FnOnce() + Send + 'static,
{
    let is_main: BOOL = unsafe { msg_send![class!(NSThread), isMainThread] };
    if is_main == YES {
        autoreleasepool(|| f());
        return;
    }
    let outer: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(f));
    let raw = Box::into_raw(outer) as *mut c_void;
    unsafe {
        dispatch_async_f(
            (&raw const _dispatch_main_q) as *const c_void,
            raw,
            main_queue_trampoline,
        );
    }
}

#[repr(C)]
struct ObjcBlockLayout {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
}

#[repr(C)]
struct BlockDescriptorRaw {
    reserved: usize,
    size: usize,
    copy_helper: unsafe extern "C" fn(*mut c_void, *const c_void),
    dispose_helper: unsafe extern "C" fn(*mut c_void),
}

#[repr(C)]
struct RustCompletionBlock<S: CompletionBlockState> {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: *const c_void,
    descriptor: *const BlockDescriptorRaw,
    state: *const S,
}

trait CompletionBlockState: Sized + Send + Sync + 'static {
    const DESCRIPTOR: BlockDescriptorRaw = BlockDescriptorRaw {
        reserved: 0,
        size: std::mem::size_of::<RustCompletionBlock<Self>>(),
        copy_helper: block_copy_helper::<Self>,
        dispose_helper: block_dispose_helper::<Self>,
    };
}

unsafe extern "C" fn block_copy_helper<S: CompletionBlockState>(
    _dst: *mut c_void,
    src: *const c_void,
) {
    let src_blk = unsafe { &*(src as *const RustCompletionBlock<S>) };
    if !src_blk.state.is_null() {
        unsafe { Arc::increment_strong_count(src_blk.state) };
    }
}

unsafe extern "C" fn block_dispose_helper<S: CompletionBlockState>(blk_ptr: *mut c_void) {
    let blk = unsafe { &mut *(blk_ptr as *mut RustCompletionBlock<S>) };
    if !blk.state.is_null() {
        let ptr = blk.state;
        blk.state = ptr::null();
        unsafe { drop(Arc::from_raw(ptr)) };
    }
}

struct OneshotBlockState<T: Send + 'static> {
    tx: Mutex<Option<oneshot::Sender<T>>>,
}

impl<T: Send + Sync + 'static> OneshotBlockState<T> {
    fn new(tx: oneshot::Sender<T>) -> Self {
        Self {
            tx: Mutex::new(Some(tx)),
        }
    }

    fn send(&self, val: T) {
        if let Ok(mut guard) = self.tx.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(val);
            }
        }
    }
}

impl<T: Send + Sync + 'static> CompletionBlockState for OneshotBlockState<T> {}

unsafe fn with_heap_completion_block<S: CompletionBlockState, F: FnOnce(*const c_void)>(
    state: S,
    invoke_fn: *const c_void,
    call: F,
) {
    let state_arc = Arc::new(state);
    let mut stack_blk = RustCompletionBlock {
        isa: (&raw const _NSConcreteStackBlock) as *const c_void,
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: invoke_fn,
        descriptor: (&S::DESCRIPTOR) as *const BlockDescriptorRaw,
        state: Arc::as_ptr(&state_arc),
    };
    let heap_blk = unsafe { _Block_copy(&mut stack_blk as *mut _ as *const c_void) };
    call(heap_blk as *const c_void);
    if !heap_blk.is_null() {
        unsafe { _Block_release(heap_blk as *const c_void) };
    }
    drop(state_arc);
}

unsafe fn alloc_nsstring(s: &str) -> *mut Object {
    let bytes = s.as_bytes();
    unsafe {
        let obj: *mut Object = msg_send![class!(NSString), alloc];
        let obj: *mut Object = msg_send![
            obj,
            initWithBytes: bytes.as_ptr() as *const c_void
            length: bytes.len()
            encoding: 4usize // NSUTF8StringEncoding
        ];
        obj
    }
}

unsafe fn nsstring_to_rust(ns_str: *mut Object) -> String {
    if ns_str.is_null() {
        return String::new();
    }
    unsafe {
        let ptr: *const c_char = msg_send![ns_str, UTF8String];
        if ptr.is_null() {
            return String::new();
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    }
}

unsafe fn nsdata_to_rust(ns_data: *mut Object) -> String {
    if ns_data.is_null() {
        return String::new();
    }
    unsafe {
        let s: *mut Object = msg_send![class!(NSString), alloc];
        let s: *mut Object = msg_send![s, initWithData: ns_data encoding: 4usize];
        if s.is_null() {
            return String::new();
        }
        let out = nsstring_to_rust(s);
        let _: () = msg_send![s, release];
        out
    }
}

unsafe fn nsdata_to_bytes(ns_data: *mut Object) -> Vec<u8> {
    if ns_data.is_null() {
        return Vec::new();
    }
    unsafe {
        let len: usize = msg_send![ns_data, length];
        if len == 0 {
            return Vec::new();
        }
        let ptr: *const u8 = msg_send![ns_data, bytes];
        if ptr.is_null() {
            return Vec::new();
        }
        std::slice::from_raw_parts(ptr, len).to_vec()
    }
}

unsafe fn nsurl_to_rust(ns_url: *mut Object) -> String {
    if ns_url.is_null() {
        return String::new();
    }
    unsafe {
        let abs: *mut Object = msg_send![ns_url, absoluteString];
        nsstring_to_rust(abs)
    }
}

unsafe fn nserror_to_string(err: *mut Object) -> String {
    if err.is_null() {
        return "unknown WebKit error".to_string();
    }
    unsafe {
        let desc: *mut Object = msg_send![err, localizedDescription];
        let mut msg = nsstring_to_rust(desc);
        let user_info: *mut Object = msg_send![err, userInfo];
        if !user_info.is_null() {
            let key = alloc_nsstring("WKJavaScriptExceptionMessage");
            let js_msg: *mut Object = msg_send![user_info, objectForKey: key];
            let _: () = msg_send![key, release];
            if !js_msg.is_null() {
                let extra = nsstring_to_rust(js_msg);
                if !extra.trim().is_empty() {
                    if msg.is_empty() {
                        msg = extra;
                    } else {
                        msg = format!("{msg}: {extra}");
                    }
                }
            }
        }
        if msg.is_empty() {
            "WebKit error".to_string()
        } else {
            msg
        }
    }
}

unsafe fn objc_value_to_json(obj: *mut Object) -> Value {
    if obj.is_null() {
        return Value::Null;
    }
    unsafe {
        let is_null: BOOL = msg_send![obj, isKindOfClass: class!(NSNull)];
        if is_null == YES {
            return Value::Null;
        }
        let is_str: BOOL = msg_send![obj, isKindOfClass: class!(NSString)];
        if is_str == YES {
            return Value::String(nsstring_to_rust(obj));
        }
        let is_num: BOOL = msg_send![obj, isKindOfClass: class!(NSNumber)];
        if is_num == YES {
            if CFGetTypeID(obj as *const c_void) == CFBooleanGetTypeID() {
                let b: BOOL = msg_send![obj, boolValue];
                return Value::Bool(b != NO);
            }
            let objc_type_ptr: *const c_char = msg_send![obj, objCType];
            let objc_type = if objc_type_ptr.is_null() {
                ""
            } else {
                CStr::from_ptr(objc_type_ptr).to_str().unwrap_or("")
            };
            if objc_type == "d" || objc_type == "f" {
                let d: f64 = msg_send![obj, doubleValue];
                return serde_json::Number::from_f64(d)
                    .map(Value::Number)
                    .unwrap_or(Value::Null);
            }
            let i: i64 = msg_send![obj, longLongValue];
            return Value::Number(serde_json::Number::from(i));
        }
        let json_cls = class!(NSJSONSerialization);
        let valid: BOOL = msg_send![json_cls, isValidJSONObject: obj];
        if valid == YES {
            let data: *mut Object = msg_send![
                json_cls,
                dataWithJSONObject: obj
                options: 0usize
                error: ptr::null_mut::<*mut Object>()
            ];
            if !data.is_null() {
                let text = nsdata_to_rust(data);
                if let Ok(val) = serde_json::from_str::<Value>(&text) {
                    return val;
                }
            }
        }
        let desc: *mut Object = msg_send![obj, description];
        Value::String(nsstring_to_rust(desc))
    }
}

unsafe fn extract_bridge_event(body: *mut Object) -> Option<(String, String)> {
    if body.is_null() {
        return None;
    }
    unsafe {
        let is_dict: BOOL = msg_send![body, isKindOfClass: class!(NSDictionary)];
        if is_dict == YES {
            let k_type = alloc_nsstring("eventType");
            let k_data = alloc_nsstring("eventData");
            let raw_type: *mut Object = msg_send![body, objectForKey: k_type];
            let raw_data: *mut Object = msg_send![body, objectForKey: k_data];
            let _: () = msg_send![k_type, release];
            let _: () = msg_send![k_data, release];

            let event_type = if raw_type.is_null() {
                String::new()
            } else {
                let is_str: BOOL = msg_send![raw_type, isKindOfClass: class!(NSString)];
                if is_str == YES {
                    nsstring_to_rust(raw_type)
                } else {
                    let desc: *mut Object = msg_send![raw_type, description];
                    nsstring_to_rust(desc)
                }
            };
            if event_type.trim().is_empty() {
                return None;
            }
            let event_data = if raw_data.is_null() {
                "{}".to_string()
            } else {
                let is_str: BOOL = msg_send![raw_data, isKindOfClass: class!(NSString)];
                if is_str == YES {
                    nsstring_to_rust(raw_data)
                } else {
                    let json_cls = class!(NSJSONSerialization);
                    let valid: BOOL = msg_send![json_cls, isValidJSONObject: raw_data];
                    if valid == YES {
                        let data: *mut Object = msg_send![
                            json_cls,
                            dataWithJSONObject: raw_data
                            options: 0usize
                            error: ptr::null_mut::<*mut Object>()
                        ];
                        nsdata_to_rust(data)
                    } else {
                        let desc: *mut Object = msg_send![raw_data, description];
                        nsstring_to_rust(desc)
                    }
                }
            };
            return Some((event_type, event_data));
        }

        let is_str: BOOL = msg_send![body, isKindOfClass: class!(NSString)];
        if is_str == YES {
            let raw = nsstring_to_rust(body);
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let event_type = val
                    .get("eventType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if event_type.trim().is_empty() {
                    return None;
                }
                let event_data = match val.get("eventData") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                    None => "{}".to_string(),
                };
                return Some((event_type, event_data));
            }
        }
        None
    }
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum ScriptHandlerMode {
    TelegramBridge,
    DomRecorder,
    FabushiHost,
    SceneBridge,
    PasskeyGate,
}

fn is_loopback_scene_bridge_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let Some((scheme, rest)) = lower.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    match scheme {
        "fabushi-app" => true,
        "http" => {
            authority == "127.0.0.1"
                || authority.starts_with("127.0.0.1:")
                || authority == "localhost"
                || authority.starts_with("localhost:")
                || authority == "[::1]"
                || authority.starts_with("[::1]:")
        }
        _ => false,
    }
}

struct BridgeState {
    shared: Arc<SharedWebViewState>,
    mode: ScriptHandlerMode,
}

extern "C" fn did_receive_script_message(
    this: &Object,
    _cmd: Sel,
    _user_content_controller: *mut Object,
    message: *mut Object,
) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(BRIDGE_IVAR_NAME);
        if ptr.is_null() {
            return;
        }
        let state = &*(ptr as *const BridgeState);
        if !state.shared.alive.load(Ordering::Acquire) {
            return;
        }
        // Host JSON-RPC, scene bridge, & passkey-gate messages never steal NSWindow firstResponder;
        // skipping the ObjC superview walk avoids hot-path AppKit overhead.
        if !matches!(
            state.mode,
            ScriptHandlerMode::FabushiHost
                | ScriptHandlerMode::SceneBridge
                | ScriptHandlerMode::PasskeyGate
        ) && (!state.shared.allow_first_responder.load(Ordering::Acquire)
            || (state.shared.require_user_click_for_focus.load(Ordering::Acquire)
                && !state.shared.keyboard_focus_granted.load(Ordering::Acquire)))
        {
            let msg_webview: *mut Object = msg_send![message, webView];
            restore_superview_first_responder_for_webview(msg_webview);
        }
        let body: *mut Object = msg_send![message, body];
        match state.mode {
            ScriptHandlerMode::TelegramBridge => {
                if let Some((event_type, event_data)) = extract_bridge_event(body) {
                    // Reject reserved internal host prefixes so untrusted iframes or remote pages
                    // cannot spoof `FabushiHostRpc` / `FabushiAppCrashed` via the legacy bridge.
                    let trimmed = event_type.trim();
                    if trimmed
                        .as_bytes()
                        .get(..10)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"__fabushi_"))
                    {
                        return;
                    }
                    state.shared.push_event(WkWebViewEvent::BridgeMessage {
                        event_type,
                        event_data,
                    });
                }
            }
            ScriptHandlerMode::DomRecorder => {
                if !state.shared.dom_recording_enabled.load(Ordering::Acquire) {
                    return;
                }
                let json_val = objc_value_to_json(body);
                if let Some(ev) = parse_recorded_dom_event(&json_val) {
                    state
                        .shared
                        .push_event(WkWebViewEvent::RecordedDomAction(ev));
                }
            }
            ScriptHandlerMode::FabushiHost => {
                if message.is_null() || body.is_null() {
                    return;
                }
                // Security: require main frame (`isMainFrame == YES`) AND pinned
                // `fabushi-app://<app_id>/...` origin. Blocks untrusted iframes and remote pages.
                let frame_info: *mut Object = msg_send![message, frameInfo];
                if frame_info.is_null() {
                    return;
                }
                let is_main_frame: BOOL = msg_send![frame_info, isMainFrame];
                if is_main_frame != YES {
                    return;
                }
                let frame_req: *mut Object = msg_send![frame_info, request];
                if frame_req.is_null() {
                    return;
                }
                let frame_ns_url: *mut Object = msg_send![frame_req, URL];
                if frame_ns_url.is_null() {
                    return;
                }
                let frame_url = nsurl_to_rust(frame_ns_url);
                let origin_ok = {
                    let prefix_guard = state.shared.pinned_fapp_origin_prefix.read();
                    prefix_guard.as_deref().is_some_and(|prefix| {
                        super::fapp_host::validate_fapp_bridge_frame_origin_fast(
                            true,
                            &frame_url,
                            None,
                            Some(prefix),
                        )
                        .is_ok()
                    })
                } || {
                    let pinned = state.shared.pinned_fapp_id.read().clone();
                    super::fapp_host::validate_fapp_bridge_frame_origin(
                        true,
                        &frame_url,
                        pinned.as_deref(),
                    )
                    .is_ok()
                };
                if !origin_ok {
                    return;
                }

                let is_str: BOOL = msg_send![body, isKindOfClass: class!(NSString)];
                let request_json = if is_str == YES {
                    nsstring_to_rust(body)
                } else {
                    objc_value_to_json(body).to_string()
                };
                const MAX_FABUSHI_HOST_IPC_BYTES: usize = 2 * 1024 * 1024;
                if request_json.trim().is_empty()
                    || request_json.len() > MAX_FABUSHI_HOST_IPC_BYTES
                {
                    return;
                }

                // Off-GPUI fast path: pure-data RPCs (`net.udp.*`, `storage.*`, `net.fetch`,
                // `host.getContext`, `host.getCapabilities`, `host.ping`) bypass GPUI `event_queue`,
                // entity locks, `cx.spawn`, and `chrome_notify_fingerprint()`, flushing batched
                // responses back to `WKWebView` via one coalesced `evaluateJavaScript:` call.
                if super::fapp_host::try_parse_pure_data_fapp_rpc_method(&request_json) {
                    let cur_gen = state.shared.fapp_rpc_session_gen.load(Ordering::Acquire);
                    let binding_opt = {
                        let guard = state.shared.fapp_fast_path.read();
                        guard.as_ref().and_then(|b| {
                            (b.session_gen == cur_gen
                                && super::fapp_host::validate_fapp_bridge_frame_origin_fast(
                                    true,
                                    &frame_url,
                                    Some(&b.app_id),
                                    Some(&b.origin_prefix),
                                )
                                .is_ok())
                            .then(|| b.clone())
                        })
                    };
                    if let Some(binding) = binding_opt {
                        let shared = Arc::clone(&state.shared);
                        let expected_gen = binding.session_gen;
                        let bound_app_id = binding.app_id.clone();
                        binding.host.spawn_bridge_rpc_bound_callback(
                            binding.app_id,
                            request_json,
                            move |outcome| {
                                if !shared.alive.load(Ordering::Acquire)
                                    || shared.fapp_rpc_session_gen.load(Ordering::Acquire)
                                        != expected_gen
                                {
                                    return;
                                }
                                if !outcome.shell_actions.is_empty() {
                                    shared.push_deferred_fapp_outcome(
                                        bound_app_id,
                                        expected_gen,
                                        outcome,
                                    );
                                    return;
                                }
                                if !outcome.response_json.is_empty()
                                    && shared
                                        .fapp_response_batch
                                        .push_and_should_schedule(outcome.response_json)
                                {
                                    flush_fapp_response_batch_on_main_thread(
                                        shared,
                                        expected_gen,
                                    );
                                }
                            },
                        );
                        return;
                    }
                }

                state
                    .shared
                    .push_event(WkWebViewEvent::FabushiHostRpc { request_json });
            }
            ScriptHandlerMode::SceneBridge => {
                if message.is_null() || body.is_null() {
                    return;
                }
                let frame_info: *mut Object = msg_send![message, frameInfo];
                if frame_info.is_null() {
                    return;
                }
                let is_main_frame: BOOL = msg_send![frame_info, isMainFrame];
                if is_main_frame == NO {
                    return;
                }
                let frame_req: *mut Object = msg_send![frame_info, request];
                if frame_req.is_null() {
                    return;
                }
                let frame_ns_url: *mut Object = msg_send![frame_req, URL];
                if frame_ns_url.is_null() {
                    return;
                }
                let frame_url = nsurl_to_rust(frame_ns_url);
                if !is_loopback_scene_bridge_url(&frame_url) {
                    return;
                }
                let is_str: BOOL = msg_send![body, isKindOfClass: class!(NSString)];
                let payload_json = if is_str != NO {
                    nsstring_to_rust(body)
                } else {
                    objc_value_to_json(body).to_string()
                };
                const MAX_SCENE_BRIDGE_IPC_BYTES: usize = 64 * 1024;
                if payload_json.trim().is_empty()
                    || payload_json.len() > MAX_SCENE_BRIDGE_IPC_BYTES
                {
                    return;
                }
                state
                    .shared
                    .push_event(WkWebViewEvent::SceneBridgeJson { payload_json });
            }
            ScriptHandlerMode::PasskeyGate => {
                if message.is_null() || body.is_null() {
                    return;
                }
                let frame_info: *mut Object = msg_send![message, frameInfo];
                let (is_main, frame_url) = if !frame_info.is_null() {
                    let is_main_frame: BOOL = msg_send![frame_info, isMainFrame];
                    let frame_req: *mut Object = msg_send![frame_info, request];
                    let url = if !frame_req.is_null() {
                        let frame_ns_url: *mut Object = msg_send![frame_req, URL];
                        if !frame_ns_url.is_null() {
                            nsurl_to_rust(frame_ns_url)
                        } else {
                            String::new()
                        }
                    } else {
                        String::new()
                    };
                    (is_main_frame == YES, url)
                } else {
                    (false, String::new())
                };
                let main_url = state.shared.current_url.read().clone();
                let json_val = objc_value_to_json(body);
                if let Some(ev) =
                    parse_wk_passkey_refused_event(&json_val, &frame_url, is_main, &main_url)
                {
                    state.shared.push_event(WkWebViewEvent::PasskeyRefused(ev));
                }
            }
        }
    }
}

extern "C" fn handler_dealloc(this: &mut Object, _cmd: Sel) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(BRIDGE_IVAR_NAME);
        if !ptr.is_null() {
            let _ = Box::from_raw(ptr as *mut BridgeState);
            this.set_ivar(BRIDGE_IVAR_NAME, ptr::null_mut::<c_void>());
        }
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

fn get_or_register_script_handler_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIWKScriptMessageHandler").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIWKScriptMessageHandler", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(BRIDGE_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKScriptMessageHandler") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(userContentController:didReceiveScriptMessage:),
                did_receive_script_message as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                handler_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIWKScriptMessageHandler")
}

unsafe fn fail_fabushi_scheme_task(task: *mut Object, code: isize, message: &str) {
    unsafe {
        let domain = alloc_nsstring("com.fabushi.app.scheme");
        let desc_key = alloc_nsstring("NSLocalizedDescription");
        let desc_val = alloc_nsstring(message);
        let user_info: *mut Object = msg_send![
            class!(NSDictionary),
            dictionaryWithObject: desc_val
            forKey: desc_key
        ];
        let ns_err: *mut Object = msg_send![
            class!(NSError),
            errorWithDomain: domain
            code: code
            userInfo: user_info
        ];
        let _: () = msg_send![domain, release];
        let _: () = msg_send![desc_key, release];
        let _: () = msg_send![desc_val, release];
        let _: () = msg_send![task, didFailWithError: ns_err];
    }
}

extern "C" fn fabushi_scheme_start_task(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    task: *mut Object,
) {
    if task.is_null() {
        return;
    }
    unsafe {
        let Some(shared) = get_shared_from_ivar(this) else {
            fail_fabushi_scheme_task(task, 403, "missing fabushi-app host pinning state");
            return;
        };
        if !shared.alive.load(Ordering::Acquire) {
            fail_fabushi_scheme_task(task, 403, "WebView is closed");
            return;
        }
        let req: *mut Object = msg_send![task, request];
        if req.is_null() {
            fail_fabushi_scheme_task(task, 400, "missing fabushi-app URL request");
            return;
        }
        let ns_url: *mut Object = msg_send![req, URL];
        let url_str = nsurl_to_rust(ns_url);
        let pinned = shared.pinned_fapp_id.read().clone();
        if let Err(reason) =
            super::fapp_host::validate_fapp_scheme_pinning(&url_str, pinned.as_deref())
        {
            fail_fabushi_scheme_task(task, 403, &reason);
            return;
        }
        match super::fapp_host::resolve_active_host_uri(&url_str) {
            Ok(asset) => {
                let headers_dict: *mut Object =
                    msg_send![class!(NSMutableDictionary), dictionary];
                let set_header = |k: &str, v: &str| {
                    let nk = alloc_nsstring(k);
                    let nv = alloc_nsstring(v);
                    let _: () = msg_send![headers_dict, setObject: nv forKey: nk];
                    let _: () = msg_send![nk, release];
                    let _: () = msg_send![nv, release];
                };
                set_header("Content-Type", &asset.mime_type);
                set_header("Content-Security-Policy", &asset.csp_header);
                set_header("X-Content-Type-Options", "nosniff");
                set_header("Cross-Origin-Resource-Policy", "same-origin");
                set_header("Access-Control-Allow-Origin", "*");
                set_header("Cache-Control", "no-store");
                set_header("Content-Length", &asset.bytes.len().to_string());

                let http_ver = alloc_nsstring("HTTP/1.1");
                let resp_alloc: *mut Object = msg_send![class!(NSHTTPURLResponse), alloc];
                let resp: *mut Object = msg_send![
                    resp_alloc,
                    initWithURL: ns_url
                    statusCode: 200isize
                    HTTPVersion: http_ver
                    headerFields: headers_dict
                ];
                let _: () = msg_send![http_ver, release];
                if resp.is_null() {
                    fail_fabushi_scheme_task(task, 500, "failed creating NSHTTPURLResponse");
                    return;
                }
                let data: *mut Object = msg_send![
                    class!(NSData),
                    dataWithBytes: asset.bytes.as_ptr() as *const c_void
                    length: asset.bytes.len()
                ];
                let _: () = msg_send![task, didReceiveResponse: resp];
                if !data.is_null() {
                    let _: () = msg_send![task, didReceiveData: data];
                }
                let _: () = msg_send![task, didFinish];
                let _: () = msg_send![resp, release];
            }
            Err(err) => {
                fail_fabushi_scheme_task(task, 403, &err.to_string());
            }
        }
    }
}

extern "C" fn fabushi_scheme_stop_task(
    _this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    _task: *mut Object,
) {
}

fn get_or_register_fabushi_scheme_handler_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIWKFabushiSchemeHandler").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIWKFabushiSchemeHandler", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKURLSchemeHandler") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(webView:startURLSchemeTask:),
                fabushi_scheme_start_task as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:stopURLSchemeTask:),
                fabushi_scheme_stop_task as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                shared_ivar_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIWKFabushiSchemeHandler")
}

unsafe fn get_shared_from_ivar<'a>(this: &Object) -> Option<&'a SharedWebViewState> {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if ptr.is_null() {
            None
        } else {
            Some(&*(ptr as *const SharedWebViewState))
        }
    }
}

extern "C" fn shared_ivar_dealloc(this: &mut Object, _cmd: Sel) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if !ptr.is_null() {
            drop(Arc::from_raw(ptr as *const SharedWebViewState));
            this.set_ivar(SHARED_IVAR_NAME, ptr::null_mut::<c_void>());
        }
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

/// Ensures the host GPUI `NSView` owns `NSWindow.firstResponder` so keyboard and macOS IME
/// events (`keyDown:`, `NSTextInputClient`) route back to GPUI after native `WKWebView` activity.
pub fn restore_gpui_first_responder(window: &Window) {
    if is_headless_or_offline_test_env() {
        return;
    }
    let Ok(win_handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let parent_ns_view = match win_handle.as_raw() {
        RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr() as *mut Object,
        _ => return,
    };
    if parent_ns_view.is_null() {
        return;
    }
    unsafe {
        let ns_window: *mut Object = msg_send![parent_ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let current_fr: *mut Object = msg_send![ns_window, firstResponder];
        if current_fr != parent_ns_view {
            let _: BOOL = msg_send![ns_window, makeFirstResponder: parent_ns_view];
        }
    }
}

unsafe fn restore_parent_first_responder_if_owned_by_webview(
    parent_ns_view: *mut Object,
    webview: *mut Object,
) {
    if parent_ns_view.is_null() {
        return;
    }
    unsafe {
        let ns_window: *mut Object = msg_send![parent_ns_view, window];
        if ns_window.is_null() {
            return;
        }
        let current_fr: *mut Object = msg_send![ns_window, firstResponder];
        if current_fr == parent_ns_view {
            return;
        }
        let should_restore = if current_fr.is_null() || current_fr == ns_window {
            true
        } else if !webview.is_null() {
            if current_fr == webview {
                true
            } else {
                let is_ns_view: BOOL = msg_send![current_fr, isKindOfClass: class!(NSView)];
                if is_ns_view != NO {
                    let is_desc: BOOL = msg_send![current_fr, isDescendantOf: webview];
                    is_desc != NO
                } else {
                    false
                }
            }
        } else {
            false
        };
        if should_restore {
            let _: BOOL = msg_send![ns_window, makeFirstResponder: parent_ns_view];
        }
    }
}

unsafe fn restore_superview_first_responder_for_webview(webview: *mut Object) {
    if webview.is_null() {
        return;
    }
    unsafe {
        let mut target_parent: *mut Object = msg_send![webview, superview];
        if target_parent.is_null() {
            return;
        }
        if let Some(deck_cls) = Class::get("FabushiSceneDeckView") {
            let is_deck: BOOL = msg_send![target_parent, isKindOfClass: deck_cls];
            if is_deck != NO {
                let grand_parent: *mut Object = msg_send![target_parent, superview];
                if !grand_parent.is_null() {
                    target_parent = grand_parent;
                }
            }
        }
        restore_parent_first_responder_if_owned_by_webview(target_parent, webview);
    }
}

unsafe fn is_webview_or_descendant_first_responder(
    parent_ns_view: *mut Object,
    webview: *mut Object,
) -> bool {
    if parent_ns_view.is_null() || webview.is_null() {
        return false;
    }
    unsafe {
        let ns_window: *mut Object = msg_send![parent_ns_view, window];
        if ns_window.is_null() {
            return false;
        }
        let current_fr: *mut Object = msg_send![ns_window, firstResponder];
        if current_fr == webview {
            return true;
        }
        if current_fr.is_null() {
            return false;
        }
        let is_ns_view: BOOL = msg_send![current_fr, isKindOfClass: class!(NSView)];
        if is_ns_view != NO {
            let is_desc: BOOL = msg_send![current_fr, isDescendantOf: webview];
            is_desc != NO
        } else {
            false
        }
    }
}

unsafe fn current_app_mouse_down_event_number() -> Option<i64> {
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return None;
        }
        let cur_ev: *mut Object = msg_send![app, currentEvent];
        if cur_ev.is_null() {
            return None;
        }
        let ev_type: usize = msg_send![cur_ev, type];
        // NSEventTypeLeftMouseDown (1), NSEventTypeRightMouseDown (3), NSEventTypeOtherMouseDown (25)
        if ev_type != 1 && ev_type != 3 && ev_type != 25 {
            return None;
        }
        let ev_num: isize = msg_send![cur_ev, eventNumber];
        Some(ev_num as i64)
    }
}

unsafe fn is_fresh_user_mouse_down_inside_view(
    this: &Object,
    shared: &SharedWebViewState,
) -> bool {
    if shared.in_user_mouse_down.load(Ordering::Acquire) {
        return true;
    }
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return false;
        }
        let cur_ev: *mut Object = msg_send![app, currentEvent];
        if cur_ev.is_null() {
            return false;
        }
        let ev_type: usize = msg_send![cur_ev, type];
        if ev_type != 1 && ev_type != 3 && ev_type != 25 {
            return false;
        }
        let my_win: *mut Object = msg_send![this, window];
        let ev_win: *mut Object = msg_send![cur_ev, window];
        if my_win.is_null() || ev_win != my_win {
            return false;
        }
        let ev_num: isize = msg_send![cur_ev, eventNumber];
        if ev_num as i64 == shared.last_yielded_mouse_event_number.load(Ordering::Acquire) {
            return false;
        }
        let win_pt: CgPoint = msg_send![cur_ev, locationInWindow];
        let local_pt: CgPoint =
            msg_send![this, convertPoint: win_pt fromView: ptr::null_mut::<Object>()];
        let bounds: CgRect = msg_send![this, bounds];
        local_pt.x >= bounds.origin.x
            && local_pt.x <= bounds.origin.x + bounds.size.width
            && local_pt.y >= bounds.origin.y
            && local_pt.y <= bounds.origin.y + bounds.size.height
    }
}

unsafe fn is_scene_interactive_ivar(this: &Object) -> bool {
    unsafe {
        let flag: BOOL = *this.get_ivar(SCENE_INTERACTIVE_IVAR_NAME);
        flag != NO
    }
}

unsafe fn can_wkwebview_claim_first_responder(
    this: &Object,
    shared: &SharedWebViewState,
) -> bool {
    let passthrough_blocked = !shared.scene_interactive.load(Ordering::Acquire)
        || shared.ignore_hit_test.load(Ordering::Acquire)
        || shared.drag_passthrough.load(Ordering::Acquire)
        || shared.popover_passthrough.load(Ordering::Acquire);
    let require_click = shared.require_user_click_for_focus.load(Ordering::Acquire);
    let granted = shared.keyboard_focus_granted.load(Ordering::Acquire);
    let in_md = shared.in_user_mouse_down.load(Ordering::Acquire);
    let fresh_inside = if require_click && !granted && !in_md {
        unsafe { is_fresh_user_mouse_down_inside_view(this, shared) }
    } else {
        false
    };
    super::bot_attach_web_view::should_accept_wkwebview_first_responder(
        shared.alive.load(Ordering::Acquire),
        shared.allow_first_responder.load(Ordering::Acquire),
        passthrough_blocked,
        require_click,
        granted,
        in_md,
        fresh_inside,
    )
}

extern "C" fn gpui_wkwebview_accepts_first_responder(this: &Object, _cmd: Sel) -> BOOL {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return NO;
        }
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.scene_interactive.load(Ordering::Acquire)
                || !can_wkwebview_claim_first_responder(this, shared)
            {
                return NO;
            }
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            msg_send![super(this, wk_cls), acceptsFirstResponder]
        } else {
            NO
        }
    }
}

extern "C" fn gpui_wkwebview_become_first_responder(this: &Object, _cmd: Sel) -> BOOL {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return NO;
        }
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.scene_interactive.load(Ordering::Acquire)
                || !can_wkwebview_claim_first_responder(this, shared)
            {
                return NO;
            }
        }
        let accepted: BOOL = if let Some(wk_cls) = Class::get("WKWebView") {
            msg_send![super(this, wk_cls), becomeFirstResponder]
        } else {
            NO
        };
        if accepted != NO {
            if let Some(shared) = get_shared_from_ivar(this) {
                if shared.alive.load(Ordering::Acquire) {
                    shared.keyboard_focus_granted.store(true, Ordering::Release);
                    shared.became_first_responder.store(true, Ordering::Release);
                    shared.push_event(WkWebViewEvent::BecameFirstResponder);
                }
            }
        }
        accepted
    }
}

extern "C" fn gpui_wkwebview_resign_first_responder(this: &Object, _cmd: Sel) -> BOOL {
    unsafe {
        let resigned: BOOL = if let Some(wk_cls) = Class::get("WKWebView") {
            msg_send![super(this, wk_cls), resignFirstResponder]
        } else {
            YES
        };
        if resigned != NO {
            if let Some(shared) = get_shared_from_ivar(this) {
                if shared.require_user_click_for_focus.load(Ordering::Acquire) {
                    shared.keyboard_focus_granted.store(false, Ordering::Release);
                }
            }
        }
        resigned
    }
}

extern "C" fn gpui_wkwebview_hit_test(this: &Object, _cmd: Sel, point: CgPoint) -> *mut Object {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return ptr::null_mut();
        }
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.scene_interactive.load(Ordering::Acquire)
                || shared.ignore_hit_test.load(Ordering::Acquire)
                || shared.drag_passthrough.load(Ordering::Acquire)
                || shared.popover_passthrough.load(Ordering::Acquire)
            {
                return ptr::null_mut();
            }
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            msg_send![super(this, wk_cls), hitTest: point]
        } else {
            ptr::null_mut()
        }
    }
}

extern "C" fn gpui_wkwebview_mouse_down(this: &Object, _cmd: Sel, event: *mut Object) {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return;
        }
        let shared = get_shared_from_ivar(this);
        if shared.is_some_and(|s| !s.scene_interactive.load(Ordering::Acquire)) {
            return;
        }
        let allow_fr = shared
            .map(|s| {
                let can_claim = s.allow_first_responder.load(Ordering::Acquire)
                    || s.auto_claim_on_click.load(Ordering::Acquire);
                s.alive.load(Ordering::Acquire)
                    && can_claim
                    && s.scene_interactive.load(Ordering::Acquire)
                    && !s.ignore_hit_test.load(Ordering::Acquire)
                    && !s.drag_passthrough.load(Ordering::Acquire)
                    && !s.popover_passthrough.load(Ordering::Acquire)
            })
            .unwrap_or(true);
        if allow_fr {
            if let Some(s) = shared {
                s.allow_first_responder.store(true, Ordering::Release);
                s.in_user_mouse_down.store(true, Ordering::Release);
                s.keyboard_focus_granted.store(true, Ordering::Release);
            }
            let this_ptr = this as *const Object as *mut Object;
            let win: *mut Object = msg_send![this, window];
            if !win.is_null() {
                let fr: *mut Object = msg_send![win, firstResponder];
                let already_owns = if fr == this_ptr {
                    true
                } else if !fr.is_null() {
                    let is_view: BOOL = msg_send![fr, isKindOfClass: class!(NSView)];
                    if is_view != NO {
                        let is_desc: BOOL = msg_send![fr, isDescendantOf: this_ptr];
                        is_desc != NO
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !already_owns {
                    let _: BOOL = msg_send![win, makeFirstResponder: this_ptr];
                }
            }
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            let _: () = msg_send![super(this, wk_cls), mouseDown: event];
        }
        if let Some(s) = shared {
            s.in_user_mouse_down.store(false, Ordering::Release);
        }
        if !allow_fr {
            restore_superview_first_responder_for_webview(this as *const Object as *mut Object);
        } else if let Some(shared) = shared {
            if shared.alive.load(Ordering::Acquire)
                && !shared.became_first_responder.swap(true, Ordering::AcqRel)
            {
                shared.push_event(WkWebViewEvent::BecameFirstResponder);
            }
        }
    }
}

extern "C" fn gpui_wkwebview_right_mouse_down(this: &Object, _cmd: Sel, event: *mut Object) {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return;
        }
        let shared = get_shared_from_ivar(this);
        if shared.is_some_and(|s| !s.scene_interactive.load(Ordering::Acquire)) {
            return;
        }
        let allow_fr = shared
            .map(|s| {
                let can_claim = s.allow_first_responder.load(Ordering::Acquire)
                    || s.auto_claim_on_click.load(Ordering::Acquire);
                s.alive.load(Ordering::Acquire)
                    && can_claim
                    && s.scene_interactive.load(Ordering::Acquire)
                    && !s.ignore_hit_test.load(Ordering::Acquire)
                    && !s.drag_passthrough.load(Ordering::Acquire)
                    && !s.popover_passthrough.load(Ordering::Acquire)
            })
            .unwrap_or(true);
        if allow_fr {
            if let Some(s) = shared {
                s.allow_first_responder.store(true, Ordering::Release);
                s.in_user_mouse_down.store(true, Ordering::Release);
                s.keyboard_focus_granted.store(true, Ordering::Release);
            }
            let this_ptr = this as *const Object as *mut Object;
            let win: *mut Object = msg_send![this, window];
            if !win.is_null() {
                let fr: *mut Object = msg_send![win, firstResponder];
                let already_owns = if fr == this_ptr {
                    true
                } else if !fr.is_null() {
                    let is_view: BOOL = msg_send![fr, isKindOfClass: class!(NSView)];
                    if is_view != NO {
                        let is_desc: BOOL = msg_send![fr, isDescendantOf: this_ptr];
                        is_desc != NO
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !already_owns {
                    let _: BOOL = msg_send![win, makeFirstResponder: this_ptr];
                }
            }
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            let _: () = msg_send![super(this, wk_cls), rightMouseDown: event];
        }
        if let Some(s) = shared {
            s.in_user_mouse_down.store(false, Ordering::Release);
        }
        if !allow_fr {
            restore_superview_first_responder_for_webview(this as *const Object as *mut Object);
        } else if let Some(shared) = shared {
            if shared.alive.load(Ordering::Acquire)
                && !shared.became_first_responder.swap(true, Ordering::AcqRel)
            {
                shared.push_event(WkWebViewEvent::BecameFirstResponder);
            }
        }
    }
}

extern "C" fn gpui_wkwebview_perform_key_equivalent(
    this: &Object,
    _cmd: Sel,
    event: *mut Object,
) -> BOOL {
    unsafe {
        if !is_scene_interactive_ivar(this) {
            return NO;
        }
        let shared = get_shared_from_ivar(this);
        if shared.is_some_and(|s| !s.scene_interactive.load(Ordering::Acquire)) {
            return NO;
        }
        let allow_fr = shared
            .map(|s| s.allow_first_responder.load(Ordering::Acquire))
            .unwrap_or(false);
        if allow_fr && !event.is_null() {
            let win: *mut Object = msg_send![this, window];
            let owns_fr = if !win.is_null() {
                let fr: *mut Object = msg_send![win, firstResponder];
                let this_ptr = this as *const Object as *mut Object;
                if fr == this_ptr {
                    true
                } else if !fr.is_null() {
                    let is_view: BOOL = msg_send![fr, isKindOfClass: class!(NSView)];
                    if is_view != NO {
                        let is_desc: BOOL = msg_send![fr, isDescendantOf: this_ptr];
                        is_desc != NO
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if owns_fr {
                let flags: usize = msg_send![event, modifierFlags];
                let has_cmd = (flags & (1usize << 20)) != 0;
                let has_ctrl = (flags & (1usize << 18)) != 0;
                let has_opt = (flags & (1usize << 19)) != 0;
                let has_shift = (flags & (1usize << 17)) != 0;
                if has_cmd && !has_ctrl {
                    let chars_ns: *mut Object = msg_send![event, charactersIgnoringModifiers];
                    let key = nsstring_to_rust(chars_ns).to_ascii_lowercase();
                    let action_opt = if !has_opt {
                        match (key.as_str(), has_shift) {
                            ("c", false) => Some(sel!(copy:)),
                            ("v", false) => Some(sel!(paste:)),
                            ("v", true) => Some(sel!(pasteAsPlainText:)),
                            ("x", false) => Some(sel!(cut:)),
                            ("a", false) => Some(sel!(selectAll:)),
                            ("z", false) => Some(sel!(undo:)),
                            ("z", true) => Some(sel!(redo:)),
                            _ => None,
                        }
                    } else if has_shift && key == "v" {
                        Some(sel!(pasteAsPlainText:))
                    } else {
                        None
                    };
                    if let Some(action) = action_opt {
                        let app: *mut Object =
                            msg_send![class!(NSApplication), sharedApplication];
                        if !app.is_null() {
                            let sent: BOOL = msg_send![
                                app,
                                sendAction: action
                                to: ptr::null_mut::<Object>()
                                from: this as *const Object as *mut Object
                            ];
                            if sent != NO {
                                return YES;
                            }
                        }
                    }
                }
            }
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            msg_send![super(this, wk_cls), performKeyEquivalent: event]
        } else {
            NO
        }
    }
}

extern "C" fn gpui_wkwebview_scroll_wheel(this: &Object, _cmd: Sel, event: *mut Object) {
    unsafe {
        if event.is_null() {
            return;
        }
        let shared = get_shared_from_ivar(this);
        let flags: usize = msg_send![event, modifierFlags];
        let has_zoom_modifier = (flags & ((1usize << 20) | (1usize << 18))) != 0;
        // Gate native swipe interception strictly on Browse mode (host_scroll_swipe_enabled).
        // Explore mode, playable games, third-party hosted URLs, and Cmd/Ctrl zoom forward straight
        // to super WKWebView::scrollWheel: so native wheel zoom & page scrolling stay 100% intact.
        let intercept_browse_scroll = is_scene_interactive_ivar(this)
            && !has_zoom_modifier
            && shared.is_some_and(|s| {
                s.alive.load(Ordering::Acquire)
                    && s.is_scene_slot
                    && s.scene_interactive.load(Ordering::Acquire)
                    && s.host_scroll_swipe_enabled.load(Ordering::Acquire)
                    && !s.popover_passthrough.load(Ordering::Acquire)
            });
        if !intercept_browse_scroll {
            if let Some(wk_cls) = Class::get("WKWebView") {
                let _: () = msg_send![super(this, wk_cls), scrollWheel: event];
            }
            return;
        }
        let Some(shared) = shared else {
            return;
        };

        let phase: usize = msg_send![event, phase];
        let momentum_phase: usize = msg_send![event, momentumPhase];
        let has_precise: BOOL = msg_send![event, hasPreciseScrollingDeltas];
        let raw_dy: f64 = msg_send![event, scrollingDeltaY];
        let raw_dx: f64 = msg_send![event, scrollingDeltaX];
        let now = Instant::now();

        let Ok(mut st) = shared.native_scroll_state.lock() else {
            return;
        };

        // Hardware NSEvent.momentumPhase filter: absorb all decaying macOS inertia tail events
        // after a swipe commit so one flick NEVER double-jumps 2-4 slides.
        if momentum_phase != 0 {
            if momentum_phase == 8 || momentum_phase == 16 {
                st.ignore_momentum_tail = false;
                st.active_drag = false;
                st.accum_dy = 0.0;
            }
            return;
        }

        // Trackpad touch phases: Began(1) | Stationary(2) | Changed(4) | Ended(8) | Cancelled(16) | MayBegin(32)
        if phase == 1 || phase == 32 {
            st.ignore_momentum_tail = false;
            st.accum_dy = 0.0;
            st.last_velocity_pt_per_s = 0.0;
            st.active_drag = true;
            st.last_drag_emitted_x100 = 0;
            st.last_event_at = Some(now);
            return;
        }

        if phase == 4 {
            if !st.active_drag || st.ignore_momentum_tail {
                return;
            }
            if !raw_dy.is_finite() || !raw_dx.is_finite() {
                return;
            }
            if raw_dx.abs() > raw_dy.abs() * 1.25 && st.accum_dy.abs() < 12.0 {
                return;
            }
            let dy = -raw_dy;
            if let Some(prev) = st.last_event_at {
                let dt = now.saturating_duration_since(prev).as_secs_f64().clamp(0.004, 0.1);
                let inst_vel = dy / dt;
                st.last_velocity_pt_per_s = st.last_velocity_pt_per_s * 0.45 + inst_vel * 0.55;
            }
            st.last_event_at = Some(now);
            st.accum_dy += dy;

            if st.accum_dy.abs() >= 48.0 {
                let dir: i8 = if st.accum_dy > 0.0 { 1 } else { -1 };
                let vel_x100 = (st.last_velocity_pt_per_s.clamp(-6000.0, 6000.0) * 100.0).round() as i32;
                let drag_x100 = (st.accum_dy.clamp(-400.0, 400.0) * 100.0).round() as i32;
                st.ignore_momentum_tail = true;
                st.active_drag = false;
                st.accum_dy = 0.0;
                st.last_drag_emitted_x100 = 0;
                drop(st);
                record_native_scene_swipe_commit(now);
                shared.push_native_scroll_event(NativeSceneScrollEvent::SwipeCommit {
                    direction: dir,
                    velocity_x100: vel_x100,
                    drag_offset_y_x100: drag_x100,
                });
                return;
            }

            let drag_x100 = (st.accum_dy.clamp(-160.0, 160.0) * 100.0).round() as i32;
            if (drag_x100 - st.last_drag_emitted_x100).abs() >= 150 {
                st.last_drag_emitted_x100 = drag_x100;
                drop(st);
                shared.push_native_scroll_event(NativeSceneScrollEvent::Drag {
                    offset_y_x100: drag_x100,
                });
            }
            return;
        }

        if phase == 8 || phase == 16 {
            let was_active = st.active_drag;
            let accum = st.accum_dy;
            let vel = st.last_velocity_pt_per_s;
            let ignored = st.ignore_momentum_tail;
            st.active_drag = false;
            st.accum_dy = 0.0;
            st.last_drag_emitted_x100 = 0;
            if was_active
                && phase == 8
                && !ignored
                && (accum.abs() >= 32.0 || (accum.abs() >= 14.0 && vel.abs() >= 420.0))
            {
                let dir: i8 = if accum > 0.0 || (accum == 0.0 && vel > 0.0) {
                    1
                } else {
                    -1
                };
                let vel_x100 = (vel.clamp(-6000.0, 6000.0) * 100.0).round() as i32;
                let drag_x100 = (accum.clamp(-400.0, 400.0) * 100.0).round() as i32;
                st.ignore_momentum_tail = true;
                drop(st);
                record_native_scene_swipe_commit(now);
                shared.push_native_scroll_event(NativeSceneScrollEvent::SwipeCommit {
                    direction: dir,
                    velocity_x100: vel_x100,
                    drag_offset_y_x100: drag_x100,
                });
            } else if was_active {
                drop(st);
                shared.push_native_scroll_event(NativeSceneScrollEvent::Drag { offset_y_x100: 0 });
            }
            return;
        }

        // Discrete mouse wheel (`phase == 0 && momentum_phase == 0`):
        if phase == 0 {
            if !raw_dy.is_finite() || raw_dy.abs() < 0.05 {
                return;
            }
            if raw_dx.is_finite() && raw_dx.abs() > raw_dy.abs() * 1.25 {
                return;
            }
            let dy = if has_precise != NO {
                -raw_dy
            } else {
                -raw_dy * 42.0
            };
            if let Some(prev) = st.last_event_at
                && now.saturating_duration_since(prev).as_millis() >= 150
            {
                st.accum_dy = 0.0;
            }
            st.last_event_at = Some(now);
            if is_within_native_scene_swipe_cooldown(now, 220) {
                return;
            }
            if st.accum_dy != 0.0 && st.accum_dy.signum() != dy.signum() {
                st.accum_dy = 0.0;
            }
            st.accum_dy += dy;
            if st.accum_dy.abs() >= 40.0 {
                let dir: i8 = if st.accum_dy > 0.0 { 1 } else { -1 };
                let vel_x100 = i32::from(dir) * 90_000;
                st.accum_dy = 0.0;
                drop(st);
                record_native_scene_swipe_commit(now);
                shared.push_native_scroll_event(NativeSceneScrollEvent::SwipeCommit {
                    direction: dir,
                    velocity_x100: vel_x100,
                    drag_offset_y_x100: 0,
                });
            }
        }
    }
}

extern "C" fn gpui_wkwebview_dealloc(this: &mut Object, _cmd: Sel) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if !ptr.is_null() {
            drop(Arc::from_raw(ptr as *const SharedWebViewState));
            this.set_ivar(SHARED_IVAR_NAME, ptr::null_mut::<c_void>());
        }
        if let Some(wk_cls) = Class::get("WKWebView") {
            let _: () = msg_send![super(this, wk_cls), dealloc];
        }
    }
}

fn get_or_register_wkwebview_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIWKWebView").is_some() {
            return;
        }
        let Some(superclass) = Class::get("WKWebView") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIWKWebView", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        decl.add_ivar::<BOOL>(SCENE_INTERACTIVE_IVAR_NAME);
        unsafe {
            decl.add_method(
                sel!(acceptsFirstResponder),
                gpui_wkwebview_accepts_first_responder as extern "C" fn(&Object, Sel) -> BOOL,
            );
            decl.add_method(
                sel!(becomeFirstResponder),
                gpui_wkwebview_become_first_responder as extern "C" fn(&Object, Sel) -> BOOL,
            );
            decl.add_method(
                sel!(resignFirstResponder),
                gpui_wkwebview_resign_first_responder as extern "C" fn(&Object, Sel) -> BOOL,
            );
            decl.add_method(
                sel!(hitTest:),
                gpui_wkwebview_hit_test as extern "C" fn(&Object, Sel, CgPoint) -> *mut Object,
            );
            decl.add_method(
                sel!(mouseDown:),
                gpui_wkwebview_mouse_down as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(rightMouseDown:),
                gpui_wkwebview_right_mouse_down as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(performKeyEquivalent:),
                gpui_wkwebview_perform_key_equivalent
                    as extern "C" fn(&Object, Sel, *mut Object) -> BOOL,
            );
            decl.add_method(
                sel!(scrollWheel:),
                gpui_wkwebview_scroll_wheel as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                gpui_wkwebview_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIWKWebView")
}

fn sanitize_wk_download_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("download")
        .trim();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.chars().take(180).collect()
    }
}

fn resolve_unique_wk_download_path(base_dir: &PathBuf, suggested: &str) -> (String, PathBuf) {
    let safe_name = sanitize_wk_download_filename(suggested);
    let _ = std::fs::create_dir_all(base_dir);
    let initial = base_dir.join(&safe_name);
    if !initial.exists() {
        return (safe_name, initial);
    }
    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_string(), Some(e.to_string())),
        _ => (safe_name.clone(), None),
    };
    for idx in 1..1000u32 {
        let candidate_name = match &ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate_path = base_dir.join(&candidate_name);
        if !candidate_path.exists() {
            return (candidate_name, candidate_path);
        }
    }
    let ts = Utc::now().timestamp_millis();
    let fallback_name = match &ext {
        Some(e) => format!("{stem}-{ts}.{e}"),
        None => format!("{stem}-{ts}"),
    };
    let fallback_path = base_dir.join(&fallback_name);
    (fallback_name, fallback_path)
}

struct DownloadDelegateState {
    download_id_num: u64,
    download_id: String,
    shared: Arc<SharedWebViewState>,
    name: RwLock<String>,
    path: RwLock<String>,
    source_url: RwLock<Option<String>>,
    mime: RwLock<String>,
}

unsafe fn get_download_state_from_ivar<'a>(this: &Object) -> Option<&'a DownloadDelegateState> {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(DOWNLOAD_IVAR_NAME);
        if ptr.is_null() {
            None
        } else {
            Some(&*(ptr as *const DownloadDelegateState))
        }
    }
}

fn release_active_wk_download(download_id_num: u64) {
    let removed = ACTIVE_WK_DOWNLOADS.with(|map| map.borrow_mut().remove(&download_id_num));
    if let Some(entry) = removed {
        unsafe {
            if !entry.download.is_null() {
                let _: () = msg_send![entry.download, setDelegate: ptr::null_mut::<Object>()];
                let _: () = msg_send![entry.download, release];
            }
            if !entry.delegate.is_null() {
                let _: () = msg_send![entry.delegate, release];
            }
        }
    }
}

fn compute_wk_file_sha256_streaming(path: &std::path::Path) -> (u64, String) {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return (0, String::new());
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total = total.saturating_add(n as u64);
                hasher.update(&buf[..n]);
            }
            Err(_) => return (total, String::new()),
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    (total, hex)
}

extern "C" fn dl_decide_destination(
    this: &Object,
    _cmd: Sel,
    _download: *mut Object,
    response: *mut Object,
    suggested_filename: *mut Object,
    completion_handler: *mut c_void,
) {
    unsafe {
        let mut dest_url: *mut Object = ptr::null_mut();
        if let Some(st) = get_download_state_from_ivar(this) {
            let suggested = nsstring_to_rust(suggested_filename);
            let source_url = if !response.is_null() {
                let ns_url: *mut Object = msg_send![response, URL];
                let u = nsurl_to_rust(ns_url);
                (!u.trim().is_empty()).then_some(u)
            } else {
                None
            };
            let mime = if !response.is_null() {
                let ns_mime: *mut Object = msg_send![response, MIMEType];
                let m = nsstring_to_rust(ns_mime);
                if m.trim().is_empty() {
                    "application/octet-stream".to_string()
                } else {
                    m
                }
            } else {
                "application/octet-stream".to_string()
            };
            let clean_suggested = browser_policy::sanitize_download_name(&suggested);
            let is_ai_or_sandbox = st.shared.ai_controlling.load(Ordering::Acquire)
                || st.shared.session_sandbox.read().is_some();
            if is_ai_or_sandbox && browser_policy::is_dangerous_download(&clean_suggested, &mime) {
                let err_msg = format!(
                    "Refused dangerous browser download '{clean_suggested}' ({mime})"
                );
                let now_ms = Utc::now().timestamp_millis();
                if let Ok(mut tracker) = st.shared.download_tracker.lock() {
                    tracker.record_failed(st.download_id.clone(), now_ms, err_msg.clone());
                }
                st.shared.downloads_notify.notify_waiters();
                if st.shared.alive.load(Ordering::Acquire) {
                    st.shared.push_event(WkWebViewEvent::DownloadUpdated {
                        id: st.download_id.clone(),
                        name: clean_suggested,
                        path: String::new(),
                        source_url,
                        mime,
                        bytes: 0,
                        completed: false,
                        failed_error: Some(err_msg),
                    });
                }
                if !completion_handler.is_null() {
                    let blk = completion_handler as *mut ObjcBlockLayout;
                    let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                        std::mem::transmute((*blk).invoke);
                    f(blk, ptr::null_mut());
                }
                return;
            }
            let sandbox_dir = st
                .shared
                .session_sandbox
                .read()
                .as_ref()
                .map(|sb| sb.downloads_dir());
            let dl_dir = if is_ai_or_sandbox {
                sandbox_dir.or_else(|| st.shared.downloads_dir.read().clone())
            } else {
                st.shared.downloads_dir.read().clone()
            }
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Downloads")))
            .unwrap_or_else(std::env::temp_dir);
            let (final_name, final_path) =
                resolve_unique_wk_download_path(&dl_dir, &clean_suggested);
            let path_str = final_path.to_string_lossy().to_string();
            *st.name.write() = final_name.clone();
            *st.path.write() = path_str.clone();
            *st.source_url.write() = source_url.clone();
            *st.mime.write() = mime.clone();

            let now_ms = Utc::now().timestamp_millis();
            if let Ok(mut tracker) = st.shared.download_tracker.lock() {
                tracker.record_started(st.download_id.clone(), now_ms);
            }
            st.shared.downloads_notify.notify_waiters();

            let ns_path = alloc_nsstring(&path_str);
            dest_url = msg_send![class!(NSURL), fileURLWithPath: ns_path];
            let _: () = msg_send![ns_path, release];

            if st.shared.alive.load(Ordering::Acquire) {
                st.shared.push_event(WkWebViewEvent::DownloadUpdated {
                    id: st.download_id.clone(),
                    name: final_name,
                    path: path_str,
                    source_url,
                    mime,
                    bytes: 0,
                    completed: false,
                    failed_error: None,
                });
            }
        }
        if !completion_handler.is_null() {
            let blk = completion_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                std::mem::transmute((*blk).invoke);
            f(blk, dest_url);
        }
    }
}

extern "C" fn dl_did_finish(this: &Object, _cmd: Sel, _download: *mut Object) {
    let mut id_to_release = None;
    unsafe {
        if let Some(st) = get_download_state_from_ivar(this) {
            id_to_release = Some(st.download_id_num);
            let mut path_str = st.path.read().clone();
            let mut name = st.name.read().clone();
            let source_url = st.source_url.read().clone();
            let mime = st.mime.read().clone();
            let source_origin = source_url
                .as_deref()
                .and_then(|u| NormalizedOrigin::parse(u).ok())
                .map(|o| o.as_str().to_string());
            let now_ms = Utc::now().timestamp_millis();
            let sandbox_opt = st.shared.session_sandbox.read().clone();
            let record_res: Result<SandboxDownloadRecord, String> =
                if let Some(sb) = sandbox_opt {
                    sb.record_download(
                        &name,
                        std::path::Path::new(&path_str),
                        Some(&mime),
                        source_origin.as_deref(),
                    )
                    .map_err(|e| e.to_string())
                } else {
                    let p = PathBuf::from(&path_str);
                    let (size_bytes, sha256) = compute_wk_file_sha256_streaming(&p);
                    Ok(SandboxDownloadRecord {
                        file_name: name.clone(),
                        sandbox_path: p,
                        size_bytes,
                        sha256,
                        source_origin,
                        downloaded_at_ms: now_ms,
                    })
                };
            let (bytes, failed_error) = match record_res {
                Ok(rec) => {
                    name = rec.file_name.clone();
                    path_str = rec.sandbox_path.to_string_lossy().to_string();
                    let sz = rec.size_bytes;
                    if let Ok(mut tracker) = st.shared.download_tracker.lock() {
                        tracker.record_completed(st.download_id.clone(), rec);
                    }
                    (sz, None)
                }
                Err(err_msg) => {
                    if let Ok(mut tracker) = st.shared.download_tracker.lock() {
                        tracker.record_failed(st.download_id.clone(), now_ms, err_msg.clone());
                    }
                    (0, Some(err_msg))
                }
            };
            st.shared.downloads_notify.notify_waiters();
            if st.shared.alive.load(Ordering::Acquire) {
                st.shared.push_event(WkWebViewEvent::DownloadUpdated {
                    id: st.download_id.clone(),
                    name,
                    path: path_str,
                    source_url,
                    mime,
                    bytes,
                    completed: failed_error.is_none(),
                    failed_error,
                });
            }
        }
    }
    if let Some(id_num) = id_to_release {
        release_active_wk_download(id_num);
    }
}

extern "C" fn dl_did_fail(
    this: &Object,
    _cmd: Sel,
    _download: *mut Object,
    error: *mut Object,
    _resume_data: *mut Object,
) {
    let mut id_to_release = None;
    unsafe {
        if let Some(st) = get_download_state_from_ivar(this) {
            id_to_release = Some(st.download_id_num);
            let err_msg = nserror_to_string(error);
            let now_ms = Utc::now().timestamp_millis();
            if let Ok(mut tracker) = st.shared.download_tracker.lock() {
                tracker.record_failed(st.download_id.clone(), now_ms, err_msg.clone());
            }
            st.shared.downloads_notify.notify_waiters();
            if st.shared.alive.load(Ordering::Acquire) {
                st.shared.push_event(WkWebViewEvent::DownloadUpdated {
                    id: st.download_id.clone(),
                    name: st.name.read().clone(),
                    path: st.path.read().clone(),
                    source_url: st.source_url.read().clone(),
                    mime: st.mime.read().clone(),
                    bytes: 0,
                    completed: false,
                    failed_error: Some(err_msg),
                });
            }
        }
    }
    if let Some(id_num) = id_to_release {
        release_active_wk_download(id_num);
    }
}

extern "C" fn dl_delegate_dealloc(this: &mut Object, _cmd: Sel) {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(DOWNLOAD_IVAR_NAME);
        if !ptr.is_null() {
            let _ = Box::from_raw(ptr as *mut DownloadDelegateState);
            this.set_ivar(DOWNLOAD_IVAR_NAME, ptr::null_mut::<c_void>());
        }
        let _: () = msg_send![super(this, class!(NSObject)), dealloc];
    }
}

fn get_or_register_download_delegate_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIDownloadDelegate").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIDownloadDelegate", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(DOWNLOAD_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKDownloadDelegate") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:),
                dl_decide_destination
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(downloadDidFinish:),
                dl_did_finish as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(download:didFailWithError:resumeData:),
                dl_did_fail as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                dl_delegate_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIDownloadDelegate")
}

unsafe fn clone_shared_from_ivar(this: &Object) -> Option<Arc<SharedWebViewState>> {
    unsafe {
        let ptr: *mut c_void = *this.get_ivar(SHARED_IVAR_NAME);
        if ptr.is_null() {
            None
        } else {
            let raw = ptr as *const SharedWebViewState;
            Arc::increment_strong_count(raw);
            Some(Arc::from_raw(raw))
        }
    }
}

unsafe fn attach_wk_download_delegate(shared_arc: Arc<SharedWebViewState>, download: *mut Object) {
    if download.is_null() {
        return;
    }
    let Some(dl_cls) = get_or_register_download_delegate_class() else {
        return;
    };
    unsafe {
        let delegate: *mut Object = msg_send![dl_cls, new];
        if delegate.is_null() {
            return;
        }
        let id_num = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
        let state_box = Box::into_raw(Box::new(DownloadDelegateState {
            download_id_num: id_num,
            download_id: format!("wkdl-{id_num}"),
            shared: shared_arc,
            name: RwLock::new("download".to_string()),
            path: RwLock::new(String::new()),
            source_url: RwLock::new(None),
            mime: RwLock::new("application/octet-stream".to_string()),
        }));
        (*delegate).set_ivar(DOWNLOAD_IVAR_NAME, state_box as *mut c_void);
        let _: *mut Object = msg_send![download, retain];
        let _: () = msg_send![download, setDelegate: delegate];
        ACTIVE_WK_DOWNLOADS.with(|map| {
            map.borrow_mut()
                .insert(id_num, ActiveWkDownload { download, delegate });
        });
    }
}

unsafe fn sync_shared_nav_snapshot(shared: &SharedWebViewState, webview: *mut Object) {
    if webview.is_null() {
        return;
    }
    unsafe {
        let ns_url: *mut Object = msg_send![webview, URL];
        let url_str = nsurl_to_rust(ns_url);
        let ns_title: *mut Object = msg_send![webview, title];
        let title_str = nsstring_to_rust(ns_title);
        let back: BOOL = msg_send![webview, canGoBack];
        let fwd: BOOL = msg_send![webview, canGoForward];
        let loading: BOOL = msg_send![webview, isLoading];

        let back_bool = back != NO;
        let fwd_bool = fwd != NO;
        let loading_bool = loading != NO;

        let prev_back = shared.can_go_back.swap(back_bool, Ordering::AcqRel);
        let prev_fwd = shared.can_go_forward.swap(fwd_bool, Ordering::AcqRel);
        let prev_loading = shared.is_loading.swap(loading_bool, Ordering::AcqRel);

        let url_changed = {
            let mut guard = shared.current_url.write();
            if !url_str.is_empty() && *guard != url_str {
                *guard = url_str.clone();
                true
            } else {
                false
            }
        };
        if url_changed || prev_back != back_bool || prev_fwd != fwd_bool {
            let current = if url_str.is_empty() {
                shared.current_url.read().clone()
            } else {
                url_str
            };
            shared.push_event(WkWebViewEvent::NavigationChanged {
                url: current,
                can_go_back: back_bool,
                can_go_forward: fwd_bool,
            });
        }

        let title_changed = {
            let mut guard = shared.page_title.write();
            if *guard != title_str {
                *guard = title_str.clone();
                true
            } else {
                false
            }
        };
        if title_changed {
            shared.push_event(WkWebViewEvent::TitleChanged { title: title_str });
        }

        if prev_loading != loading_bool {
            shared.push_event(WkWebViewEvent::LoadingChanged {
                is_loading: loading_bool,
            });
        }
    }
}

extern "C" fn nav_decide_policy(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    navigation_action: *mut Object,
    decision_handler: *mut c_void,
) {
    let mut policy: isize = 1; // WKNavigationActionPolicyAllow
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !navigation_action.is_null() {
                let req: *mut Object = msg_send![navigation_action, request];
                if !req.is_null() {
                    let ns_url: *mut Object = msg_send![req, URL];
                    let url_str = nsurl_to_rust(ns_url);
                    if !url_str.trim().is_empty() {
                        let allow_file = shared.allow_file_urls.load(Ordering::Acquire);
                        if validate_wk_navigation_url(&url_str, allow_file).is_err() {
                            policy = 0; // WKNavigationActionPolicyCancel
                        } else if super::fapp_host::is_fabushi_app_uri(&url_str) {
                            let pinned = shared.pinned_fapp_id.read().clone();
                            if super::fapp_host::validate_fapp_scheme_pinning(
                                &url_str,
                                pinned.as_deref(),
                            )
                            .is_err()
                            {
                                policy = 0; // WKNavigationActionPolicyCancel
                            }
                        } else {
                            let allowed_origins = shared.allowed_nav_origins.read().clone();
                            if !allowed_origins.is_empty() {
                                let target_frame: *mut Object =
                                    msg_send![navigation_action, targetFrame];
                                let is_main_frame = if target_frame.is_null() {
                                    true
                                } else {
                                    let mf: BOOL = msg_send![target_frame, isMainFrame];
                                    mf != NO
                                };
                                match super::bot_attach_web_view::evaluate_hosted_navigation_policy(
                                    &url_str,
                                    is_main_frame,
                                    &allowed_origins,
                                ) {
                                    super::bot_attach_web_view::HostedNavDecision::AllowInWebView => {}
                                    super::bot_attach_web_view::HostedNavDecision::OpenExternally(
                                        ext_url,
                                    ) => {
                                        policy = 0; // WKNavigationActionPolicyCancel
                                        shared.push_event(WkWebViewEvent::OpenInNewTab {
                                            url: ext_url,
                                        });
                                    }
                                    super::bot_attach_web_view::HostedNavDecision::BlockUnsafe => {
                                        policy = 0; // WKNavigationActionPolicyCancel
                                    }
                                }
                            }
                        }
                    }
                }
                if policy == 1 {
                    let responds: BOOL =
                        msg_send![navigation_action, respondsToSelector: sel!(shouldPerformDownload)];
                    if responds != NO {
                        let should_dl: BOOL = msg_send![navigation_action, shouldPerformDownload];
                        if should_dl != NO {
                            policy = 2; // WKNavigationActionPolicyDownload
                        }
                    }
                }
            }
        }
        if !decision_handler.is_null() {
            let blk = decision_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, isize) =
                std::mem::transmute((*blk).invoke);
            f(blk, policy);
        }
    }
}

const MINIAPP_URL_REQUEST_TIMEOUT_SECS: f64 = 15.0_f64;
const BROWSER_URL_REQUEST_TIMEOUT_SECS: f64 = 60.0_f64;

fn miniapp_http_response_error(
    is_miniapp_surface: bool,
    is_main_frame: bool,
    status_code: isize,
    expected_content_length: i64,
) -> Option<String> {
    if !is_miniapp_surface || !is_main_frame || status_code < 400 {
        return None;
    }
    if status_code >= 500 || status_code == 404 || expected_content_length == 0 {
        let reason = match status_code {
            404 => "Not Found",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "HTTP Error",
        };
        Some(format!(
            "Mini App server returned HTTP {status_code} ({reason})"
        ))
    } else {
        None
    }
}

extern "C" fn nav_decide_policy_response(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    navigation_response: *mut Object,
    decision_handler: *mut c_void,
) {
    let mut policy: isize = 1; // WKNavigationResponsePolicyAllow
    unsafe {
        if !navigation_response.is_null() {
            let is_main: BOOL = msg_send![navigation_response, isForMainFrame];
            let can_show: BOOL = msg_send![navigation_response, canShowMIMEType];
            let mut is_attachment = false;
            let mut fatal_http_err: Option<(String, String)> = None;
            let resp: *mut Object = msg_send![navigation_response, response];
            if !resp.is_null() {
                let is_http: BOOL = msg_send![resp, isKindOfClass: class!(NSHTTPURLResponse)];
                if is_http != NO {
                    let status_code: isize = msg_send![resp, statusCode];
                    let expected_len: i64 = msg_send![resp, expectedContentLength];
                    let is_miniapp_surface = get_shared_from_ivar(this)
                        .is_some_and(|s| s.alive.load(Ordering::Acquire) && s.is_miniapp_surface);
                    if let Some(err_msg) = miniapp_http_response_error(
                        is_miniapp_surface,
                        is_main != NO,
                        status_code,
                        expected_len,
                    ) {
                        let resp_ns_url: *mut Object = msg_send![resp, URL];
                        let resp_url = nsurl_to_rust(resp_ns_url);
                        fatal_http_err = Some((resp_url, err_msg));
                    }
                    let headers: *mut Object = msg_send![resp, allHeaderFields];
                    if !headers.is_null() {
                        for key_name in ["Content-Disposition", "content-disposition"] {
                            let ns_key = alloc_nsstring(key_name);
                            let val: *mut Object = msg_send![headers, objectForKey: ns_key];
                            let _: () = msg_send![ns_key, release];
                            if !val.is_null() {
                                let text = nsstring_to_rust(val).to_ascii_lowercase();
                                if text.trim_start().starts_with("attachment") {
                                    is_attachment = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if let Some((failed_url, err_msg)) = fatal_http_err {
                if let Some(shared) = get_shared_from_ivar(this) {
                    if shared.alive.load(Ordering::Acquire) {
                        let effective_url = if failed_url.trim().is_empty() {
                            shared.current_url.read().clone()
                        } else {
                            failed_url
                        };
                        shared.emit_navigation_failed(&effective_url, err_msg);
                    }
                }
                policy = 0; // WKNavigationResponsePolicyCancel
            } else if can_show == NO || is_attachment {
                policy = 2; // WKNavigationResponsePolicyDownload
            }
        }
        if !decision_handler.is_null() {
            let blk = decision_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, isize) =
                std::mem::transmute((*blk).invoke);
            f(blk, policy);
        }
    }
}

extern "C" fn nav_action_did_become_download(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    _navigation_action: *mut Object,
    download: *mut Object,
) {
    unsafe {
        if let Some(shared_arc) = clone_shared_from_ivar(this) {
            if shared_arc.alive.load(Ordering::Acquire) {
                attach_wk_download_delegate(shared_arc, download);
            }
        }
    }
}

extern "C" fn nav_response_did_become_download(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    _navigation_response: *mut Object,
    download: *mut Object,
) {
    unsafe {
        if let Some(shared_arc) = clone_shared_from_ivar(this) {
            if shared_arc.alive.load(Ordering::Acquire) {
                attach_wk_download_delegate(shared_arc, download);
            }
        }
    }
}

extern "C" fn nav_did_start(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    _navigation: *mut Object,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.alive.load(Ordering::Acquire) {
                return;
            }
            shared.is_loading.store(true, Ordering::Release);
            shared.push_event(WkWebViewEvent::LoadingChanged { is_loading: true });
            sync_shared_nav_snapshot(shared, webview);
        }
    }
}

extern "C" fn nav_did_redirect(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    _navigation: *mut Object,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if shared.alive.load(Ordering::Acquire) {
                sync_shared_nav_snapshot(shared, webview);
            }
        }
    }
}

struct NoopVoidBlockState;
impl CompletionBlockState for NoopVoidBlockState {}

unsafe extern "C" fn noop_void_block_invoke(_blk: *mut c_void) {}

unsafe fn send_wkwebview_media_playback_suspended(webview: *mut Object, suspended: bool) {
    if webview.is_null() {
        return;
    }
    unsafe {
        let responds: BOOL = msg_send![
            webview,
            respondsToSelector: sel!(setAllMediaPlaybackSuspended:completionHandler:)
        ];
        if responds != NO {
            let flag: BOOL = if suspended { YES } else { NO };
            // Pass a valid heap-copied no-op completion block instead of NULL to avoid a known
            // WebKit `CallableWrapper::call()` SIGSEGV on macOS 14.7 / 15.3 builds.
            with_heap_completion_block(
                NoopVoidBlockState,
                noop_void_block_invoke as *const c_void,
                |blk| {
                    let _: () = msg_send![
                        webview,
                        setAllMediaPlaybackSuspended: flag
                        completionHandler: blk
                    ];
                },
            );
        }
    }
}

unsafe fn reapply_media_suspension_on_nav_boundary(
    shared: &SharedWebViewState,
    webview: *mut Object,
) {
    if webview.is_null() {
        return;
    }
    if shared.desired_media_suspended.load(Ordering::Acquire) {
        unsafe {
            send_wkwebview_media_playback_suspended(webview, true);
        }
        shared.media_suspended_applied.store(true, Ordering::Release);
    } else if shared.is_scene_slot {
        // Invalidate applied cache across document commits for scene slots so any subsequent
        // `set_media_suspended(...)` call is guaranteed to reach the newly committed page.
        shared
            .media_suspended_applied
            .store(false, Ordering::Release);
    }
}

extern "C" fn nav_did_commit(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    _navigation: *mut Object,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.alive.load(Ordering::Acquire) {
                return;
            }
            *shared.last_nav_error.write() = None;
            sync_shared_nav_snapshot(shared, webview);
            reapply_media_suspension_on_nav_boundary(shared, webview);
            let committed_url = shared.current_url.read().clone();
            if !committed_url.trim().is_empty()
                && !committed_url.eq_ignore_ascii_case("about:blank")
                && !super::fapp_host::is_fabushi_app_uri(&committed_url)
            {
                *shared.pinned_fapp_id.write() = None;
            }
        }
    }
}

extern "C" fn nav_did_finish(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    _navigation: *mut Object,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.alive.load(Ordering::Acquire) {
                return;
            }
            if !shared.scene_interactive.load(Ordering::Acquire)
                || !shared.allow_first_responder.load(Ordering::Acquire)
                || (shared.require_user_click_for_focus.load(Ordering::Acquire)
                    && !shared.keyboard_focus_granted.load(Ordering::Acquire))
            {
                restore_superview_first_responder_for_webview(webview);
            }
            reapply_media_suspension_on_nav_boundary(shared, webview);
            *shared.last_nav_error.write() = None;
            shared.is_loading.store(false, Ordering::Release);
            sync_shared_nav_snapshot(shared, webview);
            shared.nav_seq.fetch_add(1, Ordering::AcqRel);
            shared.nav_notify.notify_waiters();
            shared.push_event(WkWebViewEvent::LoadingChanged { is_loading: false });
        }
    }
}

extern "C" fn nav_did_fail(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    _navigation: *mut Object,
    error: *mut Object,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.alive.load(Ordering::Acquire) {
                return;
            }
            let err_code: isize = if error.is_null() {
                0
            } else {
                msg_send![error, code]
            };
            // NSURLErrorCancelled (-999) happens on normal fast redirects/back clicks;
            // WebKitErrorFrameLoadInterruptedByPolicyChange (102) happens when a navigation becomes a download.
            // Still clear `is_loading`, advance `nav_seq`, and wake `nav_notify` so a waiting
            // `WkWebViewBackend::navigate` call does not hang for the full 15s timeout.
            if err_code == -999 || err_code == 102 {
                shared.is_loading.store(false, Ordering::Release);
                sync_shared_nav_snapshot(shared, webview);
                shared.nav_seq.fetch_add(1, Ordering::AcqRel);
                shared.nav_notify.notify_waiters();
                shared.push_event(WkWebViewEvent::LoadingChanged { is_loading: false });
                return;
            }
            let err_msg = nserror_to_string(error);
            *shared.last_nav_error.write() = Some(err_msg.clone());
            shared.is_loading.store(false, Ordering::Release);
            sync_shared_nav_snapshot(shared, webview);
            let url = shared.current_url.read().clone();
            shared.nav_seq.fetch_add(1, Ordering::AcqRel);
            shared.nav_notify.notify_waiters();
            shared.push_event(WkWebViewEvent::NavigationFailed {
                url,
                error: err_msg,
            });
            shared.push_event(WkWebViewEvent::LoadingChanged { is_loading: false });
        }
    }
}

extern "C" fn nav_process_terminated(this: &Object, _cmd: Sel, webview: *mut Object) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if !shared.alive.load(Ordering::Acquire) {
                return;
            }
            let err_msg = "WKWebView WebContent process terminated".to_string();
            *shared.last_nav_error.write() = Some(err_msg.clone());
            shared.is_loading.store(false, Ordering::Release);
            sync_shared_nav_snapshot(shared, webview);
            let url = shared.current_url.read().clone();
            shared.nav_seq.fetch_add(1, Ordering::AcqRel);
            shared.nav_notify.notify_waiters();
            if let Some(app_id) = shared.pinned_fapp_id.read().clone() {
                shared.push_event(WkWebViewEvent::FabushiAppCrashed {
                    app_id,
                    reason: err_msg.clone(),
                });
            }
            shared.push_event(WkWebViewEvent::NavigationFailed {
                url,
                error: err_msg,
            });
            shared.push_event(WkWebViewEvent::LoadingChanged { is_loading: false });
        }
    }
}

fn get_or_register_navigation_delegate_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUINavigationDelegate").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUINavigationDelegate", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKNavigationDelegate") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(webView:decidePolicyForNavigationAction:decisionHandler:),
                nav_decide_policy
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:decidePolicyForNavigationResponse:decisionHandler:),
                nav_decide_policy_response
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:navigationAction:didBecomeDownload:),
                nav_action_did_become_download
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:navigationResponse:didBecomeDownload:),
                nav_response_did_become_download
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didStartProvisionalNavigation:),
                nav_did_start as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didReceiveServerRedirectForProvisionalNavigation:),
                nav_did_redirect as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didCommitNavigation:),
                nav_did_commit as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didFinishNavigation:),
                nav_did_finish as extern "C" fn(&Object, Sel, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didFailNavigation:withError:),
                nav_did_fail as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:didFailProvisionalNavigation:withError:),
                nav_did_fail as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webViewWebContentProcessDidTerminate:),
                nav_process_terminated as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                shared_ivar_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUINavigationDelegate")
}

fn is_oauth_or_popup_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "about:blank" {
        return true;
    }
    lower.contains("accounts.google.")
        || lower.contains("appleid.apple.com")
        || lower.contains("github.com/login")
        || lower.contains("login.microsoftonline.com")
        || lower.contains("open.weixin.qq.com")
        || lower.contains("/oauth")
        || lower.contains("/authorize")
        || lower.contains("/signin")
        || lower.contains("/sign-in")
        || lower.contains("/sso/")
        || lower.contains("/auth/")
}

fn cleanup_popup_window(popup_id: u64, close_window: bool) {
    let removed = ACTIVE_POPUP_WINDOWS.with(|map| map.borrow_mut().remove(&popup_id));
    if let Some(entry) = removed {
        unsafe {
            if !entry.webview.is_null() {
                let _: () = msg_send![entry.webview, setNavigationDelegate: ptr::null_mut::<Object>()];
                let _: () = msg_send![entry.webview, setUIDelegate: ptr::null_mut::<Object>()];
                let _: () = msg_send![entry.webview, stopLoading];
            }
            if !entry.window.is_null() {
                let _: () = msg_send![entry.window, setDelegate: ptr::null_mut::<Object>()];
                if close_window {
                    let _: () = msg_send![entry.window, orderOut: ptr::null_mut::<Object>()];
                    let _: () = msg_send![entry.window, close];
                }
                let _: () = msg_send![entry.window, release];
            }
            if !entry.webview.is_null() {
                let _: () = msg_send![entry.webview, release];
            }
            if !entry.delegate.is_null() {
                let _: () = msg_send![entry.delegate, release];
            }
            if !entry.nav_delegate.is_null() {
                let _: () = msg_send![entry.nav_delegate, release];
            }
        }
    }
}

extern "C" fn popup_nav_decide_policy(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    navigation_action: *mut Object,
    decision_handler: *mut c_void,
) {
    let mut policy: isize = 1; // WKNavigationActionPolicyAllow
    unsafe {
        if !navigation_action.is_null() {
            let req: *mut Object = msg_send![navigation_action, request];
            let url_str = if !req.is_null() {
                let ns_url: *mut Object = msg_send![req, URL];
                nsurl_to_rust(ns_url)
            } else {
                String::new()
            };
            let allow_file = get_shared_from_ivar(this)
                .is_some_and(|s| s.allow_file_urls.load(Ordering::Acquire));
            if !url_str.trim().is_empty()
                && !url_str.eq_ignore_ascii_case("about:blank")
                && validate_wk_navigation_url(&url_str, allow_file).is_err()
            {
                policy = 0;
            } else {
                let responds_dl: BOOL = msg_send![
                    navigation_action,
                    respondsToSelector: sel!(shouldPerformDownload)
                ];
                if responds_dl != NO {
                    let should_dl: BOOL = msg_send![navigation_action, shouldPerformDownload];
                    if should_dl != NO {
                        policy = 2; // WKNavigationActionPolicyDownload
                    }
                }
            }
        }
        if !decision_handler.is_null() {
            let blk = decision_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, isize) =
                std::mem::transmute((*blk).invoke);
            f(blk, policy);
        }
    }
}

extern "C" fn popup_nav_decide_policy_response(
    _this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    navigation_response: *mut Object,
    decision_handler: *mut c_void,
) {
    let mut policy: isize = 1; // WKNavigationResponsePolicyAllow
    unsafe {
        if !navigation_response.is_null() {
            let can_show: BOOL = msg_send![navigation_response, canShowMIMEType];
            let mut is_attachment = false;
            let resp: *mut Object = msg_send![navigation_response, response];
            if !resp.is_null() {
                let is_http: BOOL = msg_send![resp, isKindOfClass: class!(NSHTTPURLResponse)];
                if is_http != NO {
                    let headers: *mut Object = msg_send![resp, allHeaderFields];
                    if !headers.is_null() {
                        for key_name in ["Content-Disposition", "content-disposition"] {
                            let ns_key = alloc_nsstring(key_name);
                            let val: *mut Object = msg_send![headers, objectForKey: ns_key];
                            let _: () = msg_send![ns_key, release];
                            if !val.is_null() {
                                let text = nsstring_to_rust(val).to_ascii_lowercase();
                                if text.trim_start().starts_with("attachment") {
                                    is_attachment = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if can_show == NO || is_attachment {
                policy = 2; // WKNavigationResponsePolicyDownload
            }
        }
        if !decision_handler.is_null() {
            let blk = decision_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, isize) =
                std::mem::transmute((*blk).invoke);
            f(blk, policy);
        }
    }
}

fn get_or_register_popup_nav_delegate_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIPopupNavDelegate").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIPopupNavDelegate", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKNavigationDelegate") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(webView:decidePolicyForNavigationAction:decisionHandler:),
                popup_nav_decide_policy
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:decidePolicyForNavigationResponse:decisionHandler:),
                popup_nav_decide_policy_response
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:navigationAction:didBecomeDownload:),
                nav_action_did_become_download
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(webView:navigationResponse:didBecomeDownload:),
                nav_response_did_become_download
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object),
            );
            decl.add_method(
                sel!(dealloc),
                shared_ivar_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIPopupNavDelegate")
}

extern "C" fn popup_webview_did_close(this: &Object, _cmd: Sel, _webview: *mut Object) {
    let popup_id: u64 = unsafe { *this.get_ivar(POPUP_IVAR_NAME) };
    if popup_id != 0 {
        cleanup_popup_window(popup_id, true);
    }
}

extern "C" fn popup_window_will_close(this: &Object, _cmd: Sel, _notification: *mut Object) {
    let popup_id: u64 = unsafe { *this.get_ivar(POPUP_IVAR_NAME) };
    if popup_id != 0 {
        cleanup_popup_window(popup_id, false);
    }
}

fn get_or_register_popup_delegate_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIPopupWindowDelegate").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIPopupWindowDelegate", superclass) else {
            return;
        };
        decl.add_ivar::<u64>(POPUP_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKUIDelegate") {
            decl.add_protocol(proto);
        }
        if let Some(proto) = Protocol::get("NSWindowDelegate") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(webViewDidClose:),
                popup_webview_did_close as extern "C" fn(&Object, Sel, *mut Object),
            );
            decl.add_method(
                sel!(windowWillClose:),
                popup_window_will_close as extern "C" fn(&Object, Sel, *mut Object),
            );
        }
        decl.register();
    });
    Class::get("GPUIPopupWindowDelegate")
}

unsafe fn open_native_oauth_popup_webview(
    parent_webview: *mut Object,
    configuration: *mut Object,
    title_hint: &str,
    parent_shared: Option<Arc<SharedWebViewState>>,
) -> *mut Object {
    if configuration.is_null() || is_headless_or_offline_test_env() {
        return ptr::null_mut();
    }
    let Some(wk_cls) = Class::get("WKWebView") else {
        return ptr::null_mut();
    };
    let Some(del_cls) = get_or_register_popup_delegate_class() else {
        return ptr::null_mut();
    };
    unsafe {
        let mut frame = CgRect {
            origin: CgPoint { x: 240.0, y: 160.0 },
            size: CgSize {
                width: 540.0,
                height: 700.0,
            },
        };
        if !parent_webview.is_null() {
            let parent_win: *mut Object = msg_send![parent_webview, window];
            if !parent_win.is_null() {
                let pframe: CgRect = msg_send![parent_win, frame];
                frame.origin.x = pframe.origin.x + ((pframe.size.width - frame.size.width) * 0.5);
                frame.origin.y =
                    pframe.origin.y + ((pframe.size.height - frame.size.height) * 0.5);
            }
        }
        let child_wv: *mut Object = msg_send![wk_cls, alloc];
        let child_wv: *mut Object = msg_send![
            child_wv,
            initWithFrame: CgRect {
                origin: CgPoint { x: 0.0, y: 0.0 },
                size: frame.size,
            }
            configuration: configuration
        ];
        if child_wv.is_null() {
            return ptr::null_mut();
        }
        let style_mask: usize = 1 | 2 | 4 | 8; // Titled | Closable | Miniaturizable | Resizable
        let backing: usize = 2; // NSBackingStoreBuffered
        let popup_win: *mut Object = msg_send![class!(NSWindow), alloc];
        let popup_win: *mut Object = msg_send![
            popup_win,
            initWithContentRect: frame
            styleMask: style_mask
            backing: backing
            defer: NO
        ];
        if popup_win.is_null() {
            let _: () = msg_send![child_wv, release];
            return ptr::null_mut();
        }
        let _: () = msg_send![popup_win, setReleasedWhenClosed: NO];
        let win_title = if title_hint.trim().is_empty() {
            "Fabushi Browser"
        } else {
            title_hint.trim()
        };
        let ns_title = alloc_nsstring(win_title);
        let _: () = msg_send![popup_win, setTitle: ns_title];
        let _: () = msg_send![ns_title, release];

        let delegate: *mut Object = msg_send![del_cls, new];
        let popup_id = NEXT_POPUP_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
        if !delegate.is_null() {
            (*delegate).set_ivar(POPUP_IVAR_NAME, popup_id);
            let _: () = msg_send![child_wv, setUIDelegate: delegate];
            let _: () = msg_send![popup_win, setDelegate: delegate];
        }
        let mut nav_delegate: *mut Object = ptr::null_mut();
        if let (Some(shared_arc), Some(nav_cls)) =
            (parent_shared, get_or_register_popup_nav_delegate_class())
        {
            let nd: *mut Object = msg_send![nav_cls, new];
            if !nd.is_null() {
                (*nd).set_ivar(SHARED_IVAR_NAME, Arc::into_raw(shared_arc) as *mut c_void);
                let _: () = msg_send![child_wv, setNavigationDelegate: nd];
                nav_delegate = nd;
            }
        }
        let _: () = msg_send![popup_win, setContentView: child_wv];
        let _: () = msg_send![popup_win, makeKeyAndOrderFront: ptr::null_mut::<Object>()];

        ACTIVE_POPUP_WINDOWS.with(|map| {
            map.borrow_mut().insert(
                popup_id,
                ActivePopupWindow {
                    window: popup_win,
                    webview: child_wv,
                    delegate,
                    nav_delegate,
                },
            );
        });
        child_wv
    }
}

extern "C" fn ui_create_webview_for_popup(
    this: &Object,
    _cmd: Sel,
    webview: *mut Object,
    configuration: *mut Object,
    navigation_action: *mut Object,
    _window_features: *mut Object,
) -> *mut Object {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if shared.alive.load(Ordering::Acquire) && !navigation_action.is_null() {
                let req: *mut Object = msg_send![navigation_action, request];
                let url_str = if !req.is_null() {
                    let ns_url: *mut Object = msg_send![req, URL];
                    nsurl_to_rust(ns_url)
                } else {
                    String::new()
                };
                let allow_file = shared.allow_file_urls.load(Ordering::Acquire);
                let is_fapp_uri = super::fapp_host::is_fabushi_app_uri(&url_str);
                let pinned = shared.pinned_fapp_id.read().clone();
                let url_valid = url_str.trim().is_empty()
                    || url_str.eq_ignore_ascii_case("about:blank")
                    || (validate_wk_navigation_url(&url_str, allow_file).is_ok()
                        && (!is_fapp_uri
                            || super::fapp_host::validate_fapp_scheme_pinning(
                                &url_str,
                                pinned.as_deref(),
                            )
                            .is_ok()));
                if !url_valid {
                    return ptr::null_mut();
                }

                let record_popup_event = |explicit_target_id: Option<String>, target_url: &str| {
                    let effective_url = if target_url.trim().is_empty() {
                        "about:blank".to_string()
                    } else {
                        target_url.to_string()
                    };
                    let ev = PopupEvent {
                        target_id: explicit_target_id.unwrap_or_else(|| {
                            format!(
                                "wk_popup_{}",
                                NEXT_POPUP_WINDOW_ID.load(Ordering::Relaxed)
                            )
                        }),
                        url: effective_url,
                        title: String::new(),
                        opener_target_id: Some(format!("wk_tab_{}", shared.id)),
                        opener_frame_id: None,
                        opened_at_ms: Utc::now().timestamp_millis(),
                    };
                    if let Ok(mut pq) = shared.popup_queue.lock() {
                        pq.push(ev);
                    }
                    shared.popup_notify.notify_waiters();
                };

                if shared.load_popups_in_same_tab.load(Ordering::Acquire) {
                    if !url_str.trim().is_empty() {
                        record_popup_event(None, &url_str);
                        shared.push_event(WkWebViewEvent::PopupRequested {
                            url: url_str,
                        });
                        if !webview.is_null() && !req.is_null() {
                            let _: *mut Object = msg_send![webview, loadRequest: req];
                        }
                    }
                    return ptr::null_mut();
                }
                if is_fapp_uri {
                    return ptr::null_mut();
                }

                // Enforce strict origin allowlist on `target="_blank"` / `window.open` for `hostedUrl`
                // third-party websites: out-of-origin public URLs open in the external system browser.
                let allowed_origins = shared.allowed_nav_origins.read().clone();
                if !allowed_origins.is_empty() {
                    match super::bot_attach_web_view::evaluate_hosted_navigation_policy(
                        &url_str,
                        true,
                        &allowed_origins,
                    ) {
                        super::bot_attach_web_view::HostedNavDecision::AllowInWebView => {
                            if !webview.is_null() && !req.is_null() {
                                let _: *mut Object = msg_send![webview, loadRequest: req];
                            }
                        }
                        super::bot_attach_web_view::HostedNavDecision::OpenExternally(ext_url) => {
                            record_popup_event(None, &ext_url);
                            shared.push_event(WkWebViewEvent::OpenInNewTab { url: ext_url });
                        }
                        super::bot_attach_web_view::HostedNavDecision::BlockUnsafe => {}
                    }
                    return ptr::null_mut();
                }

                let nav_type: isize = msg_send![navigation_action, navigationType];
                // Regular target="_blank" link click -> open cleanly as a new browser tab.
                if nav_type == 0
                    && !url_str.trim().is_empty()
                    && !is_oauth_or_popup_url(&url_str)
                {
                    record_popup_event(None, &url_str);
                    shared.push_event(WkWebViewEvent::OpenInNewTab { url: url_str });
                    return ptr::null_mut();
                }

                // Managed BrowserWorkspace tab adoption for `window.open(...)` / JS-triggered new tabs
                // (e.g. WeChat MP video/article editors, `window.open('', '_blank')`, or any popup
                // opened while AI automation is active): create a real GPUIWKWebView using WebKit's
                // passed-in `configuration` (preserving `window.opener`) and hand it to BrowserWorkspace
                // via `WkWebViewEvent::AdoptedPopup` so BOTH user and Bot see & control it as a real tab!
                let should_adopt_as_tab = shared.adopt_popups_in_workspace.load(Ordering::Acquire)
                    && !configuration.is_null()
                    && (shared.ai_controlling.load(Ordering::Acquire)
                        || !is_oauth_or_popup_url(&url_str));
                if should_adopt_as_tab {
                    let wk_cls = get_or_register_wkwebview_class()
                        .or_else(|| Class::get("WKWebView"));
                    if let Some(cls) = wk_cls {
                        let init_rect = CgRect {
                            origin: CgPoint { x: 0.0, y: 0.0 },
                            size: CgSize {
                                width: 1280.0,
                                height: 800.0,
                            },
                        };
                        let child_wv: *mut Object = msg_send![cls, alloc];
                        let child_wv: *mut Object = msg_send![
                            child_wv,
                            initWithFrame: init_rect
                            configuration: configuration
                        ];
                        if !child_wv.is_null() {
                            let popup_id = NEXT_POPUP_WINDOW_ID.fetch_add(1, Ordering::Relaxed);
                            let effective_url = if url_str.trim().is_empty() {
                                "about:blank".to_string()
                            } else {
                                url_str.clone()
                            };
                            let target_id = if shared.ai_controlling.load(Ordering::Acquire) {
                                format!("atab_wkpop_{popup_id}")
                            } else {
                                format!("wkpop_{popup_id}")
                            };
                            PENDING_ADOPTED_POPUPS.with(|map| {
                                map.borrow_mut()
                                    .insert(popup_id, PendingAdoptedPopup { webview: child_wv });
                            });
                            record_popup_event(Some(target_id), &effective_url);
                            shared.push_event(WkWebViewEvent::AdoptedPopup {
                                popup_id,
                                url: effective_url,
                            });
                            return child_wv;
                        }
                    }
                }

                // OAuth / standalone popup fallback -> spawn real child WKWebView window preserving
                // `window.opener` and handling downloads via GPUIPopupNavDelegate!
                let host_title = NormalizedOrigin::parse(&url_str)
                    .map(|o| o.host().to_string())
                    .unwrap_or_else(|_| "Sign In".to_string());
                let parent_shared_arc = clone_shared_from_ivar(this);
                let child = open_native_oauth_popup_webview(
                    webview,
                    configuration,
                    &host_title,
                    parent_shared_arc,
                );
                if !child.is_null() {
                    let effective_url = if url_str.trim().is_empty() {
                        "about:blank".to_string()
                    } else {
                        url_str.clone()
                    };
                    record_popup_event(None, &effective_url);
                    shared.push_event(WkWebViewEvent::PopupRequested { url: effective_url });
                    return child;
                }
                if !url_str.trim().is_empty() {
                    record_popup_event(None, &url_str);
                    shared.push_event(WkWebViewEvent::OpenInNewTab { url: url_str });
                }
            }
        }
    }
    ptr::null_mut()
}

extern "C" fn ui_run_open_panel(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    parameters: *mut Object,
    _frame: *mut Object,
    completion_handler: *mut c_void,
) {
    unsafe {
        let mut allow_multi: BOOL = NO;
        let mut allow_dirs: BOOL = NO;
        if !parameters.is_null() {
            allow_multi = msg_send![parameters, allowsMultipleSelection];
            let responds_dirs: BOOL =
                msg_send![parameters, respondsToSelector: sel!(allowsDirectories)];
            if responds_dirs != NO {
                allow_dirs = msg_send![parameters, allowsDirectories];
            }
        }

        if let Some(shared) = get_shared_from_ivar(this) {
            let armed = shared
                .file_chooser_queue
                .lock()
                .ok()
                .and_then(|mut q| q.take_armed_paths());
            if let Some(paths) = armed {
                if !completion_handler.is_null() {
                    let copied = _Block_copy(completion_handler);
                    if !copied.is_null() {
                        let mut h = MacOsFileChooserCompletion {
                            block_ptr: copied as usize,
                        };
                        h.complete_on_main_thread(Some(&paths));
                    } else {
                        let blk = completion_handler as *mut ObjcBlockLayout;
                        let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                            std::mem::transmute((*blk).invoke);
                        f(blk, ptr::null_mut());
                    }
                }
                return;
            }

            let should_intercept = shared.ai_controlling.load(Ordering::Acquire)
                || shared
                    .file_chooser_queue
                    .lock()
                    .ok()
                    .is_some_and(|q| q.is_intercept_enabled());
            if should_intercept {
                if !completion_handler.is_null() {
                    let copied = _Block_copy(completion_handler);
                    if !copied.is_null() {
                        let displaced = shared.file_chooser_queue.lock().ok().and_then(|mut q| {
                            let (_ev, disp) = q.push_pending(
                                allow_multi != NO,
                                Utc::now().timestamp_millis(),
                                MacOsFileChooserCompletion {
                                    block_ptr: copied as usize,
                                },
                            );
                            disp
                        });
                        if let Some((_, mut old_handle)) = displaced {
                            old_handle.complete_on_main_thread(None);
                        }
                        shared.file_chooser_notify.notify_waiters();
                        return;
                    }
                }
                if !completion_handler.is_null() {
                    let blk = completion_handler as *mut ObjcBlockLayout;
                    let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                        std::mem::transmute((*blk).invoke);
                    f(blk, ptr::null_mut());
                }
                return;
            }
        }

        if !is_headless_or_offline_test_env() && !completion_handler.is_null() {
            let copied = _Block_copy(completion_handler);
            if !copied.is_null() {
                let completion = MacOsFileChooserCompletion {
                    block_ptr: copied as usize,
                };
                let req =
                    crate::platform::mac::file_dialog_mac::build_wkwebview_open_panel_request(
                        allow_multi != NO,
                        allow_dirs != NO,
                    );
                crate::platform::mac::file_dialog_mac::present_macos_file_dialog_async(
                    req,
                    move |paths| {
                        let mut completion = completion;
                        let path_bufs: Option<Vec<PathBuf>> =
                            paths.map(|ps| ps.into_iter().map(PathBuf::from).collect());
                        run_on_main_thread(move || unsafe {
                            completion.complete_on_main_thread(path_bufs.as_deref());
                        });
                    },
                );
                return;
            }
        }
        if !completion_handler.is_null() {
            let blk = completion_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                std::mem::transmute((*blk).invoke);
            f(blk, ptr::null_mut());
        }
    }
}

extern "C" fn ui_request_media_capture_permission(
    _this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    _origin: *mut Object,
    _frame: *mut Object,
    _capture_type: isize,
    decision_handler: *mut c_void,
) {
    if !decision_handler.is_null() {
        unsafe {
            let blk = decision_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, isize) =
                std::mem::transmute((*blk).invoke);
            // 0 = WKPermissionDecisionPrompt (delegates to native WebKit/macOS permission prompt).
            f(blk, 0);
        }
    }
}

unsafe fn queue_js_dialog_non_blocking_if_automated(
    this: &Object,
    kind: WkJsDialogKind,
    message: String,
    default_text: Option<String>,
    completion_handler: *mut c_void,
) -> bool {
    if completion_handler.is_null() {
        return false;
    }
    let Some(shared) = (unsafe { get_shared_from_ivar(this) }) else {
        return false;
    };
    let headless = is_headless_or_offline_test_env();
    let ai_automated = shared.ai_controlling.load(Ordering::Acquire);
    if headless || !should_queue_js_dialog_non_blocking(ai_automated, false) {
        return false;
    }
    if !shared.alive.load(Ordering::Acquire) {
        return false;
    }
    let copied = unsafe { _Block_copy(completion_handler as *const c_void) };
    if copied.is_null() {
        return false;
    }
    let info = WkPendingDialogInfo {
        kind,
        message,
        default_text: default_text.clone(),
    };
    let handle = MacOsDialogCompletion {
        kind,
        block_ptr: copied as usize,
        default_text,
    };

    enum QueueOutcome {
        Queued(Option<MacOsDialogCompletion>),
        ClosedDismiss(MacOsDialogCompletion),
        NotAutomatedFallback(MacOsDialogCompletion),
    }

    // Re-check `alive` and `ai_controlling` strictly under the `pending_dialogs` mutex so
    // `close()`/`destroy()`/`set_ai_controlling(false)` cannot race past our enqueue, and
    // always drop the mutex guard BEFORE invoking any ObjC completion handler (prevents
    // main-thread re-entrancy deadlock if WebKit fires a nested dialog inside the callback).
    let outcome = {
        let mut q = shared
            .pending_dialogs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !shared.alive.load(Ordering::Acquire) {
            QueueOutcome::ClosedDismiss(handle)
        } else if !should_queue_js_dialog_non_blocking(
            shared.ai_controlling.load(Ordering::Acquire),
            false,
        ) {
            QueueOutcome::NotAutomatedFallback(handle)
        } else {
            let displaced = q.push(info, handle).map(|(_, old_h)| old_h);
            QueueOutcome::Queued(displaced)
        }
    };

    match outcome {
        QueueOutcome::Queued(displaced) => {
            if let Some(mut old_handle) = displaced {
                unsafe { old_handle.complete_on_main_thread(false, None) };
            }
            let _ = shared.wakeup_tx.send(());
            true
        }
        QueueOutcome::ClosedDismiss(mut h) => {
            unsafe { h.complete_on_main_thread(false, None) };
            true
        }
        QueueOutcome::NotAutomatedFallback(mut h) => {
            // Release our extra `_Block_copy` without calling the block so the delegate falls
            // back cleanly to human `NSAlert` + original `completion_handler`.
            unsafe { h.release_without_invoking_on_main_thread() };
            false
        }
    }
}

extern "C" fn ui_run_js_alert(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    message: *mut Object,
    _frame: *mut Object,
    completion_handler: *mut c_void,
) {
    unsafe {
        let text = nsstring_to_rust(message);
        if queue_js_dialog_non_blocking_if_automated(
            this,
            WkJsDialogKind::Alert,
            text.clone(),
            None,
            completion_handler,
        ) {
            return;
        }
        if !is_headless_or_offline_test_env() {
            let alert: *mut Object = msg_send![class!(NSAlert), new];
            if !alert.is_null() {
                let title = alloc_nsstring("Fabushi Browser");
                let body = alloc_nsstring(&text);
                let ok_btn = alloc_nsstring("OK");
                let _: () = msg_send![alert, setMessageText: title];
                let _: () = msg_send![alert, setInformativeText: body];
                let _: *mut Object = msg_send![alert, addButtonWithTitle: ok_btn];
                let _: isize = msg_send![alert, runModal];
                let _: () = msg_send![title, release];
                let _: () = msg_send![body, release];
                let _: () = msg_send![ok_btn, release];
                let _: () = msg_send![alert, release];
            }
        }
        if !completion_handler.is_null() {
            let blk = completion_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout) =
                std::mem::transmute((*blk).invoke);
            f(blk);
        }
    }
}

extern "C" fn ui_run_js_confirm(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    message: *mut Object,
    _frame: *mut Object,
    completion_handler: *mut c_void,
) {
    unsafe {
        let text = nsstring_to_rust(message);
        if queue_js_dialog_non_blocking_if_automated(
            this,
            WkJsDialogKind::Confirm,
            text.clone(),
            None,
            completion_handler,
        ) {
            return;
        }
        let mut confirmed = NO;
        if !is_headless_or_offline_test_env() {
            let alert: *mut Object = msg_send![class!(NSAlert), new];
            if !alert.is_null() {
                let title = alloc_nsstring("Fabushi Browser");
                let body = alloc_nsstring(&text);
                let ok_btn = alloc_nsstring("OK");
                let cancel_btn = alloc_nsstring("Cancel");
                let _: () = msg_send![alert, setMessageText: title];
                let _: () = msg_send![alert, setInformativeText: body];
                let _: *mut Object = msg_send![alert, addButtonWithTitle: ok_btn];
                let _: *mut Object = msg_send![alert, addButtonWithTitle: cancel_btn];
                let resp: isize = msg_send![alert, runModal];
                if resp == 1000 {
                    confirmed = YES;
                }
                let _: () = msg_send![title, release];
                let _: () = msg_send![body, release];
                let _: () = msg_send![ok_btn, release];
                let _: () = msg_send![cancel_btn, release];
                let _: () = msg_send![alert, release];
            }
        }
        if !completion_handler.is_null() {
            let blk = completion_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, BOOL) =
                std::mem::transmute((*blk).invoke);
            f(blk, confirmed);
        }
    }
}

extern "C" fn ui_run_js_prompt(
    this: &Object,
    _cmd: Sel,
    _webview: *mut Object,
    prompt: *mut Object,
    default_text: *mut Object,
    _frame: *mut Object,
    completion_handler: *mut c_void,
) {
    unsafe {
        let text = nsstring_to_rust(prompt);
        let def = nsstring_to_rust(default_text);
        if queue_js_dialog_non_blocking_if_automated(
            this,
            WkJsDialogKind::Prompt,
            text.clone(),
            Some(def.clone()),
            completion_handler,
        ) {
            return;
        }
        let mut result_ns: *mut Object = ptr::null_mut();
        let mut release_result = false;
        if !is_headless_or_offline_test_env() {
            let alert: *mut Object = msg_send![class!(NSAlert), new];
            if !alert.is_null() {
                let title = alloc_nsstring("Fabushi Browser");
                let body = alloc_nsstring(&text);
                let ok_btn = alloc_nsstring("OK");
                let cancel_btn = alloc_nsstring("Cancel");
                let _: () = msg_send![alert, setMessageText: title];
                let _: () = msg_send![alert, setInformativeText: body];
                let _: *mut Object = msg_send![alert, addButtonWithTitle: ok_btn];
                let _: *mut Object = msg_send![alert, addButtonWithTitle: cancel_btn];

                let field: *mut Object = msg_send![class!(NSTextField), alloc];
                let field_rect = CgRect {
                    origin: CgPoint { x: 0.0, y: 0.0 },
                    size: CgSize {
                        width: 280.0,
                        height: 24.0,
                    },
                };
                let field: *mut Object = msg_send![field, initWithFrame: field_rect];
                if !field.is_null() {
                    let ns_def = alloc_nsstring(&def);
                    let _: () = msg_send![field, setStringValue: ns_def];
                    let _: () = msg_send![ns_def, release];
                    let _: () = msg_send![alert, setAccessoryView: field];
                }
                let resp: isize = msg_send![alert, runModal];
                if resp == 1000 && !field.is_null() {
                    let val: *mut Object = msg_send![field, stringValue];
                    let val_str = nsstring_to_rust(val);
                    result_ns = alloc_nsstring(&val_str);
                    release_result = true;
                }
                if !field.is_null() {
                    let _: () = msg_send![field, release];
                }
                let _: () = msg_send![title, release];
                let _: () = msg_send![body, release];
                let _: () = msg_send![ok_btn, release];
                let _: () = msg_send![cancel_btn, release];
                let _: () = msg_send![alert, release];
            }
        }
        if !completion_handler.is_null() {
            let blk = completion_handler as *mut ObjcBlockLayout;
            let f: unsafe extern "C" fn(*mut ObjcBlockLayout, *mut Object) =
                std::mem::transmute((*blk).invoke);
            f(blk, result_ns);
        }
        if release_result && !result_ns.is_null() {
            let _: () = msg_send![result_ns, release];
        }
    }
}

fn get_or_register_ui_delegate_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIUIDelegate").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIUIDelegate", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        if let Some(proto) = Protocol::get("WKUIDelegate") {
            decl.add_protocol(proto);
        }
        unsafe {
            decl.add_method(
                sel!(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:),
                ui_create_webview_for_popup
                    as extern "C" fn(
                        &Object,
                        Sel,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                    ) -> *mut Object,
            );
            decl.add_method(
                sel!(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:),
                ui_run_open_panel
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
                ui_request_media_capture_permission
                    as extern "C" fn(
                        &Object,
                        Sel,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                        isize,
                        *mut c_void,
                    ),
            );
            decl.add_method(
                sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
                ui_run_js_alert
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
                ui_run_js_confirm
                    as extern "C" fn(&Object, Sel, *mut Object, *mut Object, *mut Object, *mut c_void),
            );
            decl.add_method(
                sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:),
                ui_run_js_prompt
                    as extern "C" fn(
                        &Object,
                        Sel,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                        *mut c_void,
                    ),
            );
            decl.add_method(
                sel!(dealloc),
                shared_ivar_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIUIDelegate")
}

extern "C" fn kvo_observe_value(
    this: &Object,
    _cmd: Sel,
    _key_path: *mut Object,
    object: *mut Object,
    _change: *mut Object,
    _context: *mut c_void,
) {
    unsafe {
        if let Some(shared) = get_shared_from_ivar(this) {
            if shared.alive.load(Ordering::Acquire) && !object.is_null() {
                sync_shared_nav_snapshot(shared, object);
            }
        }
    }
}

fn get_or_register_kvo_observer_class() -> Option<&'static Class> {
    static REGISTER_ONCE: Once = Once::new();
    REGISTER_ONCE.call_once(|| {
        if Class::get("GPUIWebViewKvoObserver").is_some() {
            return;
        }
        let Some(superclass) = Class::get("NSObject") else {
            return;
        };
        let Some(mut decl) = ClassDecl::new("GPUIWebViewKvoObserver", superclass) else {
            return;
        };
        decl.add_ivar::<*mut c_void>(SHARED_IVAR_NAME);
        unsafe {
            decl.add_method(
                sel!(observeValueForKeyPath:ofObject:change:context:),
                kvo_observe_value
                    as extern "C" fn(
                        &Object,
                        Sel,
                        *mut Object,
                        *mut Object,
                        *mut Object,
                        *mut c_void,
                    ),
            );
            decl.add_method(
                sel!(dealloc),
                shared_ivar_dealloc as extern "C" fn(&mut Object, Sel),
            );
        }
        decl.register();
    });
    Class::get("GPUIWebViewKvoObserver")
}

const KVO_KEYS: &[&str] = &["URL", "title", "loading", "canGoBack", "canGoForward"];

unsafe extern "C" fn eval_js_completion_invoke(
    blk_ptr: *mut c_void,
    result: *mut Object,
    error: *mut Object,
) {
    let blk = unsafe { &*(blk_ptr as *const RustCompletionBlock<OneshotBlockState<Result<Value, BotBrowserError>>>) };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    if !error.is_null() {
        let msg = unsafe { nserror_to_string(error) };
        state.send(Err(BotBrowserError::Cdp(format!(
            "WKWebView evaluateJavaScript failed: {msg}"
        ))));
    } else {
        let val = unsafe { objc_value_to_json(result) };
        state.send(Ok(val));
    }
}

unsafe extern "C" fn snapshot_completion_invoke(
    blk_ptr: *mut c_void,
    ns_image: *mut Object,
    error: *mut Object,
) {
    let blk = unsafe { &*(blk_ptr as *const RustCompletionBlock<OneshotBlockState<Result<Vec<u8>, BotBrowserError>>>) };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    if !error.is_null() {
        let msg = unsafe { nserror_to_string(error) };
        state.send(Err(BotBrowserError::Cdp(format!(
            "WKWebView snapshot failed: {msg}"
        ))));
        return;
    }
    if ns_image.is_null() {
        state.send(Err(BotBrowserError::Cdp(
            "WKWebView snapshot returned nil NSImage".to_string(),
        )));
        return;
    }
    unsafe {
        let cg_img: *mut c_void = msg_send![
            ns_image,
            CGImageForProposedRect: ptr::null_mut::<CgRect>()
            context: ptr::null_mut::<Object>()
            hints: ptr::null_mut::<Object>()
        ];
        if cg_img.is_null() {
            state.send(Err(BotBrowserError::Cdp(
                "WKWebView snapshot failed converting NSImage to CGImage".to_string(),
            )));
            return;
        }
        let rep_alloc: *mut Object = msg_send![class!(NSBitmapImageRep), alloc];
        let rep: *mut Object = msg_send![rep_alloc, initWithCGImage: cg_img];
        if rep.is_null() {
            state.send(Err(BotBrowserError::Cdp(
                "WKWebView snapshot failed allocating NSBitmapImageRep".to_string(),
            )));
            return;
        }
        let props: *mut Object = msg_send![class!(NSDictionary), dictionary];
        // NSBitmapImageFileTypePNG = 4
        let png_data: *mut Object = msg_send![
            rep,
            representationUsingType: 4usize
            properties: props
        ];
        let bytes = nsdata_to_bytes(png_data);
        let _: () = msg_send![rep, release];
        if bytes.is_empty() {
            state.send(Err(BotBrowserError::Cdp(
                "WKWebView snapshot produced empty PNG bytes".to_string(),
            )));
        } else {
            state.send(Ok(bytes));
        }
    }
}

struct BgraSnapshotBlockState {
    shared: Arc<SharedWebViewState>,
    completed: AtomicBool,
}

impl CompletionBlockState for BgraSnapshotBlockState {}

impl Drop for BgraSnapshotBlockState {
    fn drop(&mut self) {
        if !self.completed.swap(true, Ordering::AcqRel) {
            self.shared.snapshot_in_flight.store(false, Ordering::Release);
        }
    }
}

struct SnapshotInFlightGuard<'a>(&'a BgraSnapshotBlockState);

impl Drop for SnapshotInFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.0.completed.swap(true, Ordering::AcqRel) {
            self.0
                .shared
                .snapshot_in_flight
                .store(false, Ordering::Release);
        }
    }
}

struct OwnedSnapshotInFlightGuard(Arc<SharedWebViewState>);

impl Drop for OwnedSnapshotInFlightGuard {
    fn drop(&mut self) {
        self.0.snapshot_in_flight.store(false, Ordering::Release);
    }
}

struct BgraSnapshotPostProcessJob {
    shared: Arc<SharedWebViewState>,
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    in_flight_guard: OwnedSnapshotInFlightGuard,
}

static BGRA_SNAPSHOT_WORKER_TX: LazyLock<std::sync::mpsc::SyncSender<BgraSnapshotPostProcessJob>> =
    LazyLock::new(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<BgraSnapshotPostProcessJob>(4);
        let _ = std::thread::Builder::new()
            .name("fabushi-wk-bgra-snap".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let _guard = job.in_flight_guard;
                    if !job.shared.alive.load(Ordering::Acquire) {
                        continue;
                    }
                    let mut bgra = job.bgra;
                    if !crate::views::app_shell::webview_occlusion::bgra8_has_visible_pixels(&bgra)
                    {
                        continue;
                    }
                    crate::views::app_shell::webview_occlusion::unpremultiply_bgra8_in_place(
                        &mut bgra,
                    );
                    if !job.shared.alive.load(Ordering::Acquire) {
                        continue;
                    }
                    if let Ok(mut slot) = job.shared.pending_bgra_snapshot.lock() {
                        *slot = Some(WkWebViewBgraSnapshot {
                            width: job.width,
                            height: job.height,
                            bgra,
                        });
                    }
                    let _ = job.shared.wakeup_tx.send(());
                }
            });
        tx
    });

unsafe extern "C" fn bgra_snapshot_completion_invoke(
    blk_ptr: *mut c_void,
    ns_image: *mut Object,
    error: *mut Object,
) {
    let blk = unsafe { &*(blk_ptr as *const RustCompletionBlock<BgraSnapshotBlockState>) };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    let _guard = SnapshotInFlightGuard(state);
    if !error.is_null() || ns_image.is_null() || !state.shared.alive.load(Ordering::Acquire) {
        return;
    }
    autoreleasepool(|| unsafe {
        let cg_img: *mut c_void = msg_send![
            ns_image,
            CGImageForProposedRect: ptr::null_mut::<CgRect>()
            context: ptr::null_mut::<Object>()
            hints: ptr::null_mut::<Object>()
        ];
        if cg_img.is_null() {
            return;
        }
        let width = CGImageGetWidth(cg_img);
        let height = CGImageGetHeight(cg_img);
        if width < 2 || height < 2 || width > 4096 || height > 4096 {
            return;
        }
        let Some(bytes_per_row) = width.checked_mul(4) else {
            return;
        };
        let Some(total_bytes) = bytes_per_row.checked_mul(height) else {
            return;
        };
        let mut bgra = vec![0u8; total_bytes];
        let cs = CGColorSpaceCreateDeviceRGB();
        if cs.is_null() {
            return;
        }
        // kCGImageAlphaPremultipliedFirst (2) | kCGBitmapByteOrder32Little (2 << 12)
        const BITMAP_INFO_BGRA8_PREMUL: u32 = 2 | (2 << 12);
        let ctx = CGBitmapContextCreate(
            bgra.as_mut_ptr() as *mut c_void,
            width,
            height,
            8,
            bytes_per_row,
            cs,
            BITMAP_INFO_BGRA8_PREMUL,
        );
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return;
        }
        let rect = CgRect {
            origin: CgPoint { x: 0.0, y: 0.0 },
            size: CgSize {
                width: width as f64,
                height: height as f64,
            },
        };
        CGContextDrawImage(ctx, rect, cg_img);
        CGContextRelease(ctx);
        // Transfer `snapshot_in_flight` ownership to the background worker so CPU pixel scanning
        // and unpremultiplication never stall the AppKit main thread.
        if !state.completed.swap(true, Ordering::AcqRel) {
            let job = BgraSnapshotPostProcessJob {
                shared: Arc::clone(&state.shared),
                width: width as u32,
                height: height as u32,
                bgra,
                in_flight_guard: OwnedSnapshotInFlightGuard(Arc::clone(&state.shared)),
            };
            let _ = BGRA_SNAPSHOT_WORKER_TX.try_send(job);
        }
    });
}

unsafe fn ns_cookie_array_to_browser_cookies(ns_cookies: *mut Object) -> Vec<BrowserCookie> {
    let mut out = Vec::new();
    if ns_cookies.is_null() {
        return out;
    }
    unsafe {
        let count: usize = msg_send![ns_cookies, count];
        out.reserve(count);
        for idx in 0..count {
            let c: *mut Object = msg_send![ns_cookies, objectAtIndex: idx];
            if c.is_null() {
                continue;
            }
            let name = nsstring_to_rust(msg_send![c, name]);
            let value = nsstring_to_rust(msg_send![c, value]);
            let domain = nsstring_to_rust(msg_send![c, domain]);
            let path = nsstring_to_rust(msg_send![c, path]);
            let is_secure: BOOL = msg_send![c, isSecure];
            let is_http_only: BOOL = msg_send![c, isHTTPOnly];
            let is_session: BOOL = msg_send![c, isSessionOnly];
            let exp_date: *mut Object = msg_send![c, expiresDate];
            let expires = if is_session == YES || exp_date.is_null() {
                None
            } else {
                let ts: f64 = msg_send![exp_date, timeIntervalSince1970];
                if ts.is_finite() && ts > 0.0 {
                    Some(ts.round() as i64)
                } else {
                    None
                }
            };
            let ss_obj: *mut Object = msg_send![c, sameSitePolicy];
            let same_site = if ss_obj.is_null() {
                None
            } else {
                match nsstring_to_rust(ss_obj).trim().to_ascii_lowercase().as_str() {
                    "strict" => Some(SameSitePolicy::Strict),
                    "lax" => Some(SameSitePolicy::Lax),
                    "none" => Some(SameSitePolicy::None),
                    _ => None,
                }
            };
            let host_only = !domain.starts_with('.');
            out.push(BrowserCookie {
                name,
                value,
                domain,
                path: if path.is_empty() {
                    "/".to_string()
                } else {
                    path
                },
                secure: is_secure != NO,
                http_only: is_http_only != NO,
                same_site,
                expires,
                host_only,
                session: is_session != NO || expires.is_none(),
            });
        }
    }
    out
}

unsafe extern "C" fn get_cookies_completion_invoke(
    blk_ptr: *mut c_void,
    ns_cookies: *mut Object,
) {
    let blk = unsafe {
        &*(blk_ptr as *const RustCompletionBlock<OneshotBlockState<Vec<BrowserCookie>>>)
    };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    let out = unsafe { ns_cookie_array_to_browser_cookies(ns_cookies) };
    state.send(out);
}

struct HealCookiesBlockState {
    webview_id: u64,
    tx: Mutex<Option<oneshot::Sender<(Vec<oneshot::Receiver<()>>, Vec<BrowserCookie>)>>>,
}

impl CompletionBlockState for HealCookiesBlockState {}

unsafe extern "C" fn heal_cookies_completion_invoke(
    blk_ptr: *mut c_void,
    ns_cookies: *mut Object,
) {
    let blk = unsafe { &*(blk_ptr as *const RustCompletionBlock<HealCookiesBlockState>) };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    let parsed = unsafe { ns_cookie_array_to_browser_cookies(ns_cookies) };
    let plan = bot_browser::browser_sync::plan_browser_cookie_healing(&parsed);
    let mut delete_rxs = Vec::with_capacity(plan.delete_indices.len());
    if !plan.delete_indices.is_empty() && !ns_cookies.is_null() {
        let count: usize = unsafe { msg_send![ns_cookies, count] };
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&state.webview_id) else {
                return;
            };
            if handles.cookie_store.is_null() {
                return;
            }
            for idx in &plan.delete_indices {
                if *idx >= count {
                    continue;
                }
                unsafe {
                    let ns_cookie: *mut Object = msg_send![ns_cookies, objectAtIndex: *idx];
                    if !ns_cookie.is_null() {
                        let (tx, rx) = oneshot::channel::<()>();
                        with_heap_completion_block(
                            OneshotBlockState::new(tx),
                            set_cookie_completion_invoke as *const c_void,
                            |blk| {
                                let _: () = msg_send![
                                    handles.cookie_store,
                                    deleteCookie: ns_cookie
                                    completionHandler: blk
                                ];
                            },
                        );
                        delete_rxs.push(rx);
                    }
                }
            }
        });
    }
    if let Ok(mut guard) = state.tx.lock() {
        if let Some(tx) = guard.take() {
            let _ = tx.send((delete_rxs, plan.migrate_cookies));
        }
    }
}

unsafe extern "C" fn set_cookie_completion_invoke(blk_ptr: *mut c_void) {
    let blk = unsafe { &*(blk_ptr as *const RustCompletionBlock<OneshotBlockState<()>>) };
    if blk.state.is_null() {
        return;
    }
    let state = unsafe { &*blk.state };
    state.send(());
}

async fn eval_js_with_shared(
    shared: &Arc<SharedWebViewState>,
    script: &str,
) -> Result<Value, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let script_owned = script.to_string();
    let (tx, rx) = oneshot::channel::<Result<Value, BotBrowserError>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = tx.send(Err(BotBrowserError::Cdp(
                    "WKWebView handle not registered on main thread".to_string(),
                )));
                return;
            };
            if handles.webview.is_null() {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is null".to_string())));
                return;
            }
            unsafe {
                let ns_script = alloc_nsstring(&script_owned);
                with_heap_completion_block(
                    OneshotBlockState::new(tx),
                    eval_js_completion_invoke as *const c_void,
                    |blk| {
                        let _: () = msg_send![
                            handles.webview,
                            evaluateJavaScript: ns_script
                            completionHandler: blk
                        ];
                    },
                );
                let _: () = msg_send![ns_script, release];
            }
        });
    });

    match tokio::time::timeout(DEFAULT_OP_TIMEOUT, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(BotBrowserError::Cdp(
            "WKWebView evaluateJavaScript channel closed".to_string(),
        )),
        Err(_) => Err(BotBrowserError::Cdp(
            "WKWebView evaluateJavaScript timed out".to_string(),
        )),
    }
}

async fn call_async_js_with_shared(
    shared: &Arc<SharedWebViewState>,
    function_body: &str,
    isolated_world: bool,
) -> Result<Value, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let body_owned = function_body.to_string();
    let (tx, rx) = oneshot::channel::<Result<Value, BotBrowserError>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = tx.send(Err(BotBrowserError::Cdp(
                    "WKWebView handle not registered on main thread".to_string(),
                )));
                return;
            };
            if handles.webview.is_null() {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is null".to_string())));
                return;
            }
            unsafe {
                let responds_async: BOOL = msg_send![
                    handles.webview,
                    respondsToSelector: sel!(callAsyncJavaScript:arguments:inFrame:inContentWorld:completionHandler:)
                ];
                let cw_cls = Class::get("WKContentWorld");
                let ns_script = alloc_nsstring(&body_owned);
                if responds_async != NO {
                    if let Some(cls) = cw_cls {
                        let world: *mut Object = if isolated_world {
                            msg_send![cls, defaultClientWorld]
                        } else {
                            msg_send![cls, pageWorld]
                        };
                        with_heap_completion_block(
                            OneshotBlockState::new(tx),
                            eval_js_completion_invoke as *const c_void,
                            |blk| {
                                let _: () = msg_send![
                                    handles.webview,
                                    callAsyncJavaScript: ns_script
                                    arguments: ptr::null_mut::<Object>()
                                    inFrame: ptr::null_mut::<Object>()
                                    inContentWorld: world
                                    completionHandler: blk
                                ];
                            },
                        );
                        let _: () = msg_send![ns_script, release];
                        return;
                    }
                }
                let _: () = msg_send![ns_script, release];
                let fallback_script = format!("(() => {{ {body_owned} }})()");
                let ns_fb = alloc_nsstring(&fallback_script);
                with_heap_completion_block(
                    OneshotBlockState::new(tx),
                    eval_js_completion_invoke as *const c_void,
                    |blk| {
                        let _: () = msg_send![
                            handles.webview,
                            evaluateJavaScript: ns_fb
                            completionHandler: blk
                        ];
                    },
                );
                let _: () = msg_send![ns_fb, release];
            }
        });
    });

    match tokio::time::timeout(DEFAULT_OP_TIMEOUT, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(BotBrowserError::Cdp(
            "WKWebView callAsyncJavaScript channel closed".to_string(),
        )),
        Err(_) => Err(BotBrowserError::Cdp(
            "WKWebView callAsyncJavaScript timed out".to_string(),
        )),
    }
}

/// RAII handle returned by [`send_native_key_event_with_shared`] so `NSWindow.firstResponder`
/// and passthrough flags are restored AFTER the 35ms WebProcess IPC hop (preventing synchronous
/// `resignFirstResponder` from racing ahead of async `keyDown:` delivery) and guaranteed to
/// release any retained `prev_fr` even if the caller's future is cancelled.
struct NativeKeyFocusRestore {
    webview_id: u64,
    shared: Arc<SharedWebViewState>,
    prev_allow: bool,
    prev_granted: bool,
    prev_became: bool,
    prev_ignore_hit: bool,
    prev_drag_pass: bool,
    prev_popover_pass: bool,
    prev_fr_ptr: usize,
    changed_fr: bool,
    restored: bool,
}

impl NativeKeyFocusRestore {
    fn restore_on_main_thread_parts(
        webview_id: u64,
        shared: &Arc<SharedWebViewState>,
        prev_allow: bool,
        prev_granted: bool,
        prev_became: bool,
        prev_ignore_hit: bool,
        prev_drag_pass: bool,
        prev_popover_pass: bool,
        prev_fr_ptr: usize,
        changed_fr: bool,
    ) {
        let prev_fr = prev_fr_ptr as *mut Object;
        let webview = WEBVIEW_REGISTRY.with(|reg| {
            reg.borrow()
                .get(&webview_id)
                .map(|h| h.webview)
                .unwrap_or(ptr::null_mut())
        });
        autoreleasepool(|| unsafe {
            if !webview.is_null() {
                let _: *mut Object = msg_send![webview, retain];
            }
            if changed_fr && !webview.is_null() {
                let win: *mut Object = msg_send![webview, window];
                if !win.is_null() {
                    if !prev_fr.is_null() {
                        let _: BOOL = msg_send![win, makeFirstResponder: prev_fr];
                    } else {
                        restore_superview_first_responder_for_webview(webview);
                    }
                }
            }
            if !webview.is_null() {
                let _: () = msg_send![webview, release];
            }
            if !prev_fr.is_null() {
                let _: () = msg_send![prev_fr, release];
            }
        });
        shared
            .ignore_hit_test
            .store(prev_ignore_hit, Ordering::Release);
        shared
            .drag_passthrough
            .store(prev_drag_pass, Ordering::Release);
        shared
            .popover_passthrough
            .store(prev_popover_pass, Ordering::Release);
        shared
            .allow_first_responder
            .store(prev_allow, Ordering::Release);
        shared
            .keyboard_focus_granted
            .store(prev_granted, Ordering::Release);
        if !prev_became {
            shared
                .became_first_responder
                .store(false, Ordering::Release);
            if let Ok(mut q) = shared.event_queue.lock() {
                q.retain(|ev| !matches!(ev, WkWebViewEvent::BecameFirstResponder));
            }
        }
    }

    async fn restore_now(mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let webview_id = self.webview_id;
        let shared = Arc::clone(&self.shared);
        let prev_allow = self.prev_allow;
        let prev_granted = self.prev_granted;
        let prev_became = self.prev_became;
        let prev_ignore_hit = self.prev_ignore_hit;
        let prev_drag_pass = self.prev_drag_pass;
        let prev_popover_pass = self.prev_popover_pass;
        let prev_fr_ptr = std::mem::replace(&mut self.prev_fr_ptr, 0);
        let changed_fr = self.changed_fr;
        let (tx, rx) = oneshot::channel::<()>();
        run_on_main_thread(move || {
            Self::restore_on_main_thread_parts(
                webview_id,
                &shared,
                prev_allow,
                prev_granted,
                prev_became,
                prev_ignore_hit,
                prev_drag_pass,
                prev_popover_pass,
                prev_fr_ptr,
                changed_fr,
            );
            let _ = tx.send(());
        });
        let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
    }
}

impl Drop for NativeKeyFocusRestore {
    fn drop(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let webview_id = self.webview_id;
        let shared = Arc::clone(&self.shared);
        let prev_allow = self.prev_allow;
        let prev_granted = self.prev_granted;
        let prev_became = self.prev_became;
        let prev_ignore_hit = self.prev_ignore_hit;
        let prev_drag_pass = self.prev_drag_pass;
        let prev_popover_pass = self.prev_popover_pass;
        let prev_fr_ptr = std::mem::replace(&mut self.prev_fr_ptr, 0);
        let changed_fr = self.changed_fr;
        run_on_main_thread(move || {
            Self::restore_on_main_thread_parts(
                webview_id,
                &shared,
                prev_allow,
                prev_granted,
                prev_became,
                prev_ignore_hit,
                prev_drag_pass,
                prev_popover_pass,
                prev_fr_ptr,
                changed_fr,
            );
        });
    }
}

/// Synthesizes and delivers a genuine macOS AppKit `NSEvent` (`NSEventTypeKeyDown` +
/// `NSEventTypeKeyUp`) directly to the attached `WKWebView` on the main thread so WebKit produces
/// `isTrusted: true` keyboard events and native form/combobox submission (e.g. Google Wiz/Closure).
///
/// Temporarily clears passthrough flags so `can_wkwebview_claim_first_responder` accepts AI focus
/// even when popovers are open, validates non-null `NSString` allocations, and returns a
/// [`NativeKeyFocusRestore`] guard so `NSWindow.firstResponder` is restored AFTER the WebProcess
/// IPC hop (WITHOUT calling `blur_active_dom_element()`).
async fn send_native_key_event_with_shared(
    shared: &Arc<SharedWebViewState>,
    params: WkNativeKeyParams,
) -> Option<NativeKeyFocusRestore> {
    if is_headless_or_offline_test_env() || !shared.alive.load(Ordering::Acquire) {
        return None;
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let (tx, rx) = oneshot::channel::<Option<NativeKeyFocusRestore>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send(None);
            return;
        }
        let webview = WEBVIEW_REGISTRY.with(|reg| {
            reg.borrow()
                .get(&id)
                .map(|h| h.webview)
                .unwrap_or(ptr::null_mut())
        });
        if webview.is_null() {
            let _ = tx.send(None);
            return;
        }
        let restore_opt = autoreleasepool(|| unsafe {
            let _: *mut Object = msg_send![webview, retain];
            let res = (|| {
                let is_hidden: BOOL = msg_send![webview, isHidden];
                if is_hidden != NO {
                    return None;
                }
                let win: *mut Object = msg_send![webview, window];
                if win.is_null() {
                    return None;
                }
                let prev_ignore_hit = shared_clone
                    .ignore_hit_test
                    .swap(false, Ordering::AcqRel);
                let prev_drag_pass = shared_clone
                    .drag_passthrough
                    .swap(false, Ordering::AcqRel);
                let prev_popover_pass = shared_clone
                    .popover_passthrough
                    .swap(false, Ordering::AcqRel);
                let prev_allow = shared_clone
                    .allow_first_responder
                    .swap(true, Ordering::AcqRel);
                let prev_granted = shared_clone
                    .keyboard_focus_granted
                    .swap(true, Ordering::AcqRel);
                let prev_became = shared_clone
                    .became_first_responder
                    .load(Ordering::Acquire);
                let prev_fr: *mut Object = msg_send![win, firstResponder];
                let already_owns = if prev_fr == webview {
                    true
                } else if !prev_fr.is_null() {
                    let is_view: BOOL = msg_send![prev_fr, isKindOfClass: class!(NSView)];
                    if is_view != NO {
                        let is_desc: BOOL = msg_send![prev_fr, isDescendantOf: webview];
                        is_desc != NO
                    } else {
                        false
                    }
                } else {
                    false
                };
                let retained_prev_fr_ptr = if !already_owns && !prev_fr.is_null() {
                    let _: *mut Object = msg_send![prev_fr, retain];
                    prev_fr as usize
                } else {
                    0
                };
                let mut changed_fr = false;
                if !already_owns {
                    let made: BOOL = msg_send![win, makeFirstResponder: webview];
                    changed_fr = made != NO;
                }

                let proc_info: *mut Object = msg_send![class!(NSProcessInfo), processInfo];
                let uptime: f64 = if !proc_info.is_null() {
                    msg_send![proc_info, systemUptime]
                } else {
                    0.0
                };
                let win_num: isize = msg_send![win, windowNumber];
                let loc = CgPoint { x: 0.0, y: 0.0 };
                let ns_chars = alloc_nsstring(&params.characters);
                let ns_chars_unmod = alloc_nsstring(&params.characters_ignoring_modifiers);

                let mut dispatched = false;
                if !ns_chars.is_null() && !ns_chars_unmod.is_null() {
                    let down_ev: *mut Object = msg_send![
                        class!(NSEvent),
                        keyEventWithType: NS_EVENT_TYPE_KEY_DOWN
                        location: loc
                        modifierFlags: params.modifier_flags
                        timestamp: uptime
                        windowNumber: win_num
                        context: ptr::null_mut::<Object>()
                        characters: ns_chars
                        charactersIgnoringModifiers: ns_chars_unmod
                        isARepeat: NO
                        keyCode: params.mac_key_code
                    ];
                    let up_ev: *mut Object = msg_send![
                        class!(NSEvent),
                        keyEventWithType: NS_EVENT_TYPE_KEY_UP
                        location: loc
                        modifierFlags: params.modifier_flags
                        timestamp: uptime + 0.001
                        windowNumber: win_num
                        context: ptr::null_mut::<Object>()
                        characters: ns_chars
                        charactersIgnoringModifiers: ns_chars_unmod
                        isARepeat: NO
                        keyCode: params.mac_key_code
                    ];

                    if !down_ev.is_null() {
                        let _: () = msg_send![webview, keyDown: down_ev];
                        dispatched = true;
                    }
                    if !up_ev.is_null() {
                        let _: () = msg_send![webview, keyUp: up_ev];
                    }
                }

                if !ns_chars.is_null() {
                    let _: () = msg_send![ns_chars, release];
                }
                if !ns_chars_unmod.is_null() {
                    let _: () = msg_send![ns_chars_unmod, release];
                }

                if dispatched {
                    Some(NativeKeyFocusRestore {
                        webview_id: id,
                        shared: Arc::clone(&shared_clone),
                        prev_allow,
                        prev_granted,
                        prev_became,
                        prev_ignore_hit,
                        prev_drag_pass,
                        prev_popover_pass,
                        prev_fr_ptr: retained_prev_fr_ptr,
                        changed_fr,
                        restored: false,
                    })
                } else {
                    if changed_fr {
                        if retained_prev_fr_ptr != 0 {
                            let _: BOOL = msg_send![win, makeFirstResponder: retained_prev_fr_ptr as *mut Object];
                        } else {
                            restore_superview_first_responder_for_webview(webview);
                        }
                    }
                    if retained_prev_fr_ptr != 0 {
                        let _: () = msg_send![retained_prev_fr_ptr as *mut Object, release];
                    }
                    shared_clone
                        .ignore_hit_test
                        .store(prev_ignore_hit, Ordering::Release);
                    shared_clone
                        .drag_passthrough
                        .store(prev_drag_pass, Ordering::Release);
                    shared_clone
                        .popover_passthrough
                        .store(prev_popover_pass, Ordering::Release);
                    shared_clone
                        .allow_first_responder
                        .store(prev_allow, Ordering::Release);
                    shared_clone
                        .keyboard_focus_granted
                        .store(prev_granted, Ordering::Release);
                    if !prev_became {
                        shared_clone
                            .became_first_responder
                            .store(false, Ordering::Release);
                        if let Ok(mut q) = shared_clone.event_queue.lock() {
                            q.retain(|ev| !matches!(ev, WkWebViewEvent::BecameFirstResponder));
                        }
                    }
                    None
                }
            })();
            let _: () = msg_send![webview, release];
            res
        });
        let _ = tx.send(restore_opt);
    });

    match tokio::time::timeout(Duration::from_secs(3), rx).await {
        Ok(Ok(opt)) => opt,
        _ => None,
    }
}

async fn capture_snapshot_with_shared(
    shared: &Arc<SharedWebViewState>,
) -> Result<Vec<u8>, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let (tx, rx) = oneshot::channel::<Result<Vec<u8>, BotBrowserError>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = tx.send(Err(BotBrowserError::Cdp(
                    "WKWebView handle not registered on main thread".to_string(),
                )));
                return;
            };
            if handles.webview.is_null() {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is null".to_string())));
                return;
            }
            unsafe {
                let cfg_cls = class!(WKSnapshotConfiguration);
                let snap_cfg: *mut Object = msg_send![cfg_cls, new];
                if !snap_cfg.is_null() {
                    let _: () = msg_send![snap_cfg, setAfterScreenUpdates: YES];
                }
                with_heap_completion_block(
                    OneshotBlockState::new(tx),
                    snapshot_completion_invoke as *const c_void,
                    |blk| {
                        let _: () = msg_send![
                            handles.webview,
                            takeSnapshotWithConfiguration: snap_cfg
                            completionHandler: blk
                        ];
                    },
                );
                if !snap_cfg.is_null() {
                    let _: () = msg_send![snap_cfg, release];
                }
            }
        });
    });

    match tokio::time::timeout(DEFAULT_OP_TIMEOUT, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(BotBrowserError::Cdp(
            "WKWebView snapshot channel closed".to_string(),
        )),
        Err(_) => Err(BotBrowserError::Cdp(
            "WKWebView snapshot timed out".to_string(),
        )),
    }
}

async fn export_cookies_with_shared(
    shared: &Arc<SharedWebViewState>,
    domain_filter: Option<&str>,
) -> Result<Vec<BrowserCookie>, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let (tx, rx) = oneshot::channel::<Vec<BrowserCookie>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send(Vec::new());
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = tx.send(Vec::new());
                return;
            };
            if handles.cookie_store.is_null() {
                let _ = tx.send(Vec::new());
                return;
            }
            unsafe {
                with_heap_completion_block(
                    OneshotBlockState::new(tx),
                    get_cookies_completion_invoke as *const c_void,
                    |blk| {
                        let _: () = msg_send![handles.cookie_store, getAllCookies: blk];
                    },
                );
            }
        });
    });

    let all = match tokio::time::timeout(DEFAULT_OP_TIMEOUT, rx).await {
        Ok(Ok(list)) => list,
        Ok(Err(_)) => {
            return Err(BotBrowserError::Cdp(
                "WKHTTPCookieStore export channel closed".to_string(),
            ))
        }
        Err(_) => {
            return Err(BotBrowserError::Cdp(
                "WKHTTPCookieStore export timed out".to_string(),
            ))
        }
    };

    if let Some(filter) = domain_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Ok(all
            .into_iter()
            .filter(|c| c.matches_host(filter))
            .collect())
    } else {
        Ok(all)
    }
}

async fn import_cookies_with_shared(
    shared: &Arc<SharedWebViewState>,
    cookies: &[BrowserCookie],
) -> Result<usize, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let mut normalized_list = Vec::with_capacity(cookies.len());
    for cookie in cookies {
        if cookie.name.trim().is_empty() {
            continue;
        }
        let mut copy = cookie.clone();
        validate_and_normalize_wk_cookie(&mut copy)?;
        normalized_list.push(copy);
    }
    if normalized_list.is_empty() {
        return Ok(0);
    }

    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let (done_tx, done_rx) = oneshot::channel::<Result<Vec<oneshot::Receiver<()>>, BotBrowserError>>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = done_tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = done_tx.send(Err(BotBrowserError::Cdp(
                    "WKWebView handle not registered".to_string(),
                )));
                return;
            };
            if handles.cookie_store.is_null() {
                let _ = done_tx.send(Err(BotBrowserError::Cdp(
                    "WKHTTPCookieStore unavailable".to_string(),
                )));
                return;
            }
            let mut receivers = Vec::with_capacity(normalized_list.len());
            unsafe {
                let k_name = alloc_nsstring("Name");
                let k_value = alloc_nsstring("Value");
                let k_domain = alloc_nsstring("Domain");
                let k_origin_url = alloc_nsstring("OriginURL");
                let k_path = alloc_nsstring("Path");
                let k_secure = alloc_nsstring("Secure");
                let k_http_only = alloc_nsstring("HttpOnly");
                let k_expires = alloc_nsstring("Expires");
                let k_same_site = alloc_nsstring("SameSite");

                for c in &normalized_list {
                    let dict: *mut Object = msg_send![class!(NSMutableDictionary), new];
                    if dict.is_null() {
                        continue;
                    }
                    let v_name = alloc_nsstring(&c.name);
                    let v_val = alloc_nsstring(&c.value);
                    let v_path = alloc_nsstring(&c.path);
                    let _: () = msg_send![dict, setObject: v_name forKey: k_name];
                    let _: () = msg_send![dict, setObject: v_val forKey: k_value];
                    let _: () = msg_send![dict, setObject: v_path forKey: k_path];
                    let _: () = msg_send![v_name, release];
                    let _: () = msg_send![v_val, release];
                    let _: () = msg_send![v_path, release];

                    // For host-only cookies, supply `NSHTTPCookieOriginURL` and omit
                    // `NSHTTPCookieDomain` so CFNetwork/WebKit creates a true host-only cookie
                    // rather than a `.domain` cookie that shadows fresh server-issued cookies.
                    if let Some(origin_url) = wk_ns_cookie_origin_url(c) {
                        let v_origin = alloc_nsstring(&origin_url);
                        let ns_origin_url: *mut Object =
                            msg_send![class!(NSURL), URLWithString: v_origin];
                        if !ns_origin_url.is_null() {
                            let _: () = msg_send![dict, setObject: ns_origin_url forKey: k_origin_url];
                        } else {
                            let _: () = msg_send![dict, setObject: v_origin forKey: k_origin_url];
                        }
                        let _: () = msg_send![v_origin, release];
                    } else {
                        let domain_val = wk_ns_cookie_domain(c);
                        let v_dom = alloc_nsstring(&domain_val);
                        let _: () = msg_send![dict, setObject: v_dom forKey: k_domain];
                        let _: () = msg_send![v_dom, release];
                    }

                    if c.secure {
                        let v_true = alloc_nsstring("TRUE");
                        let _: () = msg_send![dict, setObject: v_true forKey: k_secure];
                        let _: () = msg_send![v_true, release];
                    }
                    if c.http_only {
                        let v_true = alloc_nsstring("TRUE");
                        let _: () = msg_send![dict, setObject: v_true forKey: k_http_only];
                        let _: () = msg_send![v_true, release];
                    }
                    if !c.session {
                        if let Some(exp) = c.expires.filter(|&e| e > 0) {
                            let ns_date: *mut Object =
                                msg_send![class!(NSDate), dateWithTimeIntervalSince1970: exp as f64];
                            if !ns_date.is_null() {
                                let _: () = msg_send![dict, setObject: ns_date forKey: k_expires];
                            }
                        }
                    }
                    if let Some(ss_str) = c.same_site.and_then(wk_ns_cookie_same_site_value) {
                        let v_ss = alloc_nsstring(ss_str);
                        let _: () = msg_send![dict, setObject: v_ss forKey: k_same_site];
                        let _: () = msg_send![v_ss, release];
                    }

                    let ns_cookie: *mut Object =
                        msg_send![class!(NSHTTPCookie), cookieWithProperties: dict];
                    let _: () = msg_send![dict, release];
                    if !ns_cookie.is_null() {
                        let (tx, rx) = oneshot::channel::<()>();
                        with_heap_completion_block(
                            OneshotBlockState::new(tx),
                            set_cookie_completion_invoke as *const c_void,
                            |blk| {
                                let _: () = msg_send![
                                    handles.cookie_store,
                                    setCookie: ns_cookie
                                    completionHandler: blk
                                ];
                            },
                        );
                        receivers.push(rx);
                    }
                }

                let _: () = msg_send![k_name, release];
                let _: () = msg_send![k_value, release];
                let _: () = msg_send![k_domain, release];
                let _: () = msg_send![k_origin_url, release];
                let _: () = msg_send![k_path, release];
                let _: () = msg_send![k_secure, release];
                let _: () = msg_send![k_http_only, release];
                let _: () = msg_send![k_expires, release];
                let _: () = msg_send![k_same_site, release];
            }
            let _ = done_tx.send(Ok(receivers));
        });
    });

    let receivers = match tokio::time::timeout(DEFAULT_OP_TIMEOUT, done_rx).await {
        Ok(Ok(Ok(r))) => r,
        Ok(Ok(Err(e))) => return Err(e),
        Ok(Err(_)) => {
            return Err(BotBrowserError::Cdp(
                "WKHTTPCookieStore import channel closed".to_string(),
            ))
        }
        Err(_) => {
            return Err(BotBrowserError::Cdp(
                "WKHTTPCookieStore import timed out".to_string(),
            ))
        }
    };

    let count = receivers.len();
    let _ = tokio::time::timeout(DEFAULT_OP_TIMEOUT, futures::future::join_all(receivers)).await;
    Ok(count)
}

async fn heal_poisoned_cookies_with_shared(
    shared: &Arc<SharedWebViewState>,
) -> Result<usize, BotBrowserError> {
    if !shared.alive.load(Ordering::Acquire) {
        return Err(BotBrowserError::Cdp("WKWebView is closed".to_string()));
    }
    let id = shared.id;
    let shared_clone = Arc::clone(shared);
    let (tx, rx) = oneshot::channel::<(Vec<oneshot::Receiver<()>>, Vec<BrowserCookie>)>();

    run_on_main_thread(move || {
        if !shared_clone.alive.load(Ordering::Acquire) {
            let _ = tx.send((Vec::new(), Vec::new()));
            return;
        }
        WEBVIEW_REGISTRY.with(|reg| {
            let map = reg.borrow();
            let Some(handles) = map.get(&id) else {
                let _ = tx.send((Vec::new(), Vec::new()));
                return;
            };
            if handles.cookie_store.is_null() {
                let _ = tx.send((Vec::new(), Vec::new()));
                return;
            }
            unsafe {
                with_heap_completion_block(
                    HealCookiesBlockState {
                        webview_id: id,
                        tx: Mutex::new(Some(tx)),
                    },
                    heal_cookies_completion_invoke as *const c_void,
                    |blk| {
                        let _: () = msg_send![handles.cookie_store, getAllCookies: blk];
                    },
                );
            }
        });
    });

    let (delete_rxs, migrate_cookies) = match tokio::time::timeout(DEFAULT_OP_TIMEOUT, rx).await {
        Ok(Ok(pair)) => pair,
        Ok(Err(_)) => return Ok(0),
        Err(_) => return Ok(0),
    };
    let deleted_count = delete_rxs.len();
    if !delete_rxs.is_empty() {
        let _ =
            tokio::time::timeout(DEFAULT_OP_TIMEOUT, futures::future::join_all(delete_rxs)).await;
    }
    if !migrate_cookies.is_empty() {
        let _ = import_cookies_with_shared(shared, &migrate_cookies).await;
    }
    Ok(deleted_count)
}

/// Executes `f` inside a Core Animation transaction with implicit actions disabled
/// (`[CATransaction begin]; [CATransaction setDisableActions:YES]; ... [CATransaction commit];`).
fn with_disabled_ca_actions<R>(f: impl FnOnce() -> R) -> R {
    struct CaTransactionGuard {
        cls: Option<&'static Class>,
    }
    impl Drop for CaTransactionGuard {
        fn drop(&mut self) {
            if let Some(cls) = self.cls {
                unsafe {
                    let _: () = msg_send![cls, commit];
                }
            }
        }
    }
    let ca_cls = Class::get("CATransaction");
    if let Some(cls) = ca_cls {
        unsafe {
            let _: () = msg_send![cls, begin];
            let _: () = msg_send![cls, setDisableActions: YES];
        }
    }
    let _guard = CaTransactionGuard { cls: ca_cls };
    f()
}

/// Generalized native macOS `WKWebView` child view host supporting both Mini Apps and full browser workspaces.
pub struct EmbeddedWkWebView {
    shared: Arc<SharedWebViewState>,
    backend: Arc<WkWebViewBackend>,
    parent_ns_view: *mut Object,
    webview: *mut Object,
    loaded_url: String,
    is_miniapp: bool,
    has_fabushi_host_bridge: bool,
    is_hosted_url_isolated: bool,
    is_scene_slot: bool,
    in_scene_deck: Cell<bool>,
    disable_inactive_throttling: bool,
    profile_id: Option<String>,
    bring_to_front_on_show: bool,
    is_hidden: Cell<bool>,
    appkit_hidden: Cell<bool>,
    last_frame: Cell<Option<(f64, f64, f64, f64)>>,
    last_alpha: Cell<Option<f64>>,
    last_z_position: Cell<Option<f64>>,
    last_layer_opaque: Cell<Option<bool>>,
    last_draws_async: Cell<Option<bool>>,
    last_scene_interactive: Cell<Option<bool>>,
    last_inactive_policy: Cell<Option<isize>>,
    last_scene_presentation: Cell<Option<SceneSlotPresentation>>,
    last_zoom: Option<f64>,
    media_suspended: AtomicBool,
    last_host_focused_notified: Option<bool>,
}

impl EmbeddedWkWebView {
    pub fn is_headless_or_offline_test_env() -> bool {
        is_headless_or_offline_test_env()
    }

    pub fn attach(window: &Window) -> Option<(Self, UnboundedReceiver<()>)> {
        Self::attach_with_config(window, WkWebViewConfig::miniapp_default())
    }

    pub fn window_parent_ns_view_addr(window: &Window) -> Option<usize> {
        if is_headless_or_offline_test_env() {
            return None;
        }
        let win_handle = HasWindowHandle::window_handle(window).ok()?;
        match win_handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => {
                let addr = appkit.ns_view.as_ptr() as usize;
                (addr != 0).then_some(addr)
            }
            _ => None,
        }
    }

    pub fn attach_with_config(
        window: &Window,
        config: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        let addr = Self::window_parent_ns_view_addr(window)?;
        Self::attach_to_parent_ns_view_addr(addr, config)
    }

    /// Attaches a native scene `WKWebView` directly inside a hardware-clipped [`MacSceneDeck`]
    /// container so it is clipped by `masksToBounds = YES` from frame 0, while keeping
    /// `parent_ns_view` anchored to the host `GPUIView` for first-responder restoration.
    pub fn attach_to_scene_deck(
        deck: &MacSceneDeck,
        config: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        if deck.deck_ptr.is_null() || deck.parent_ns_view.is_null() {
            return None;
        }
        Self::attach_to_parent_inner(deck.parent_ns_view as usize, Some(deck), config)
    }

    /// Attaches a native `WKWebView` directly to a cached AppKit `NSView` pointer address on the
    /// macOS main thread. Safe only when `parent_ns_view_addr` belongs to a live window `NSView`.
    pub fn attach_to_parent_ns_view_addr(
        parent_ns_view_addr: usize,
        config: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        Self::attach_to_parent_inner(parent_ns_view_addr, None, config)
    }

    fn attach_to_parent_inner(
        parent_ns_view_addr: usize,
        scene_deck: Option<&MacSceneDeck>,
        config: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        if is_headless_or_offline_test_env() || parent_ns_view_addr == 0 {
            return None;
        }
        let parent_ns_view = parent_ns_view_addr as *mut Object;
        let wk_cls = get_or_register_wkwebview_class().or_else(|| Class::get("WKWebView"))?;
        let cfg_cls = Class::get("WKWebViewConfiguration")?;
        let script_cls = Class::get("WKUserScript")?;
        let handler_cls = get_or_register_script_handler_class()?;
        let nav_cls = get_or_register_navigation_delegate_class()?;
        let ui_cls = get_or_register_ui_delegate_class()?;
        let kvo_cls = get_or_register_kvo_observer_class()?;

        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let id = NEXT_WEBVIEW_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(SharedWebViewState::new(id, &config, notify_tx));

        unsafe {
            let wk_config: *mut Object = msg_send![cfg_cls, new];
            if wk_config.is_null() {
                return None;
            }

            // Desktop Safari UA token so sites like X.com, Google Sign-In, YouTube, Bilibili,
            // and WeChat MP recognize full Safari/WebKit video & login capabilities.
            if !config.inject_telegram_proxy {
                let responds_ua: BOOL =
                    msg_send![wk_config, respondsToSelector: sel!(setApplicationNameForUserAgent:)];
                if responds_ua != NO {
                    let ns_ua = alloc_nsstring(DESKTOP_SAFARI_UA_APP_NAME);
                    let _: () = msg_send![wk_config, setApplicationNameForUserAgent: ns_ua];
                    let _: () = msg_send![ns_ua, release];
                }
            }

            // Unconditionally allow inline audiovisual playback without requiring a click gesture
            // (`WKAudiovisualMediaTypeNone = 0`) BEFORE `initWithFrame:configuration:`.
            let responds_media: BOOL = msg_send![
                wk_config,
                respondsToSelector: sel!(setMediaTypesRequiringUserActionForPlayback:)
            ];
            if responds_media != NO {
                let none_mask: usize = 0; // WKAudiovisualMediaTypeNone (NSUInteger)
                let _: () = msg_send![wk_config, setMediaTypesRequiringUserActionForPlayback: none_mask];
            }
            let responds_airplay: BOOL =
                msg_send![wk_config, respondsToSelector: sel!(setAllowsAirPlayForMediaPlayback:)];
            if responds_airplay != NO {
                let _: () = msg_send![wk_config, setAllowsAirPlayForMediaPlayback: YES];
            }

            // Enable HTML5 fullscreen video, JS window.open popups, safe hardware-accelerated WebKit
            // scene preferences (strictly `respondsToSelector:`-guarded for older macOS), and
            // macOS 14+ `WKInactiveSchedulingPolicy` management so parked scene slots suspend cleanly.
            let mut initial_inactive_policy: Option<isize> = None;
            let prefs: *mut Object = msg_send![wk_config, preferences];
            if !prefs.is_null() {
                let responds_fs: BOOL =
                    msg_send![prefs, respondsToSelector: sel!(setElementFullscreenEnabled:)];
                if responds_fs != NO {
                    let _: () = msg_send![prefs, setElementFullscreenEnabled: YES];
                }
                let responds_pop: BOOL = msg_send![
                    prefs,
                    respondsToSelector: sel!(setJavaScriptCanOpenWindowsAutomatically:)
                ];
                if responds_pop != NO {
                    let _: () = msg_send![prefs, setJavaScriptCanOpenWindowsAutomatically: YES];
                }
                if config.is_scene_slot {
                    let responds_webgpu: BOOL =
                        msg_send![prefs, respondsToSelector: sel!(_setWebGPUEnabled:)];
                    if responds_webgpu != NO {
                        let _: () = msg_send![prefs, _setWebGPUEnabled: YES];
                    }
                    let responds_accel: BOOL = msg_send![
                        prefs,
                        respondsToSelector: sel!(_setAcceleratedDrawingEnabled:)
                    ];
                    if responds_accel != NO {
                        let _: () = msg_send![prefs, _setAcceleratedDrawingEnabled: YES];
                    }
                    let responds_canvas_accel: BOOL = msg_send![
                        prefs,
                        respondsToSelector: sel!(_setCanvasUsesAcceleratedDrawing:)
                    ];
                    if responds_canvas_accel != NO {
                        let _: () = msg_send![prefs, _setCanvasUsesAcceleratedDrawing: YES];
                    }
                    let responds_gpu_webgl: BOOL = msg_send![
                        prefs,
                        respondsToSelector: sel!(_setUseGPUProcessForWebGLEnabled:)
                    ];
                    if responds_gpu_webgl != NO {
                        let _: () = msg_send![prefs, _setUseGPUProcessForWebGLEnabled: YES];
                    }
                    let responds_gpu_canvas: BOOL = msg_send![
                        prefs,
                        respondsToSelector: sel!(_setUseGPUProcessForCanvasRenderingEnabled:)
                    ];
                    if responds_gpu_canvas != NO {
                        let _: () =
                            msg_send![prefs, _setUseGPUProcessForCanvasRenderingEnabled: YES];
                    }
                }
                if config.disable_inactive_throttling {
                    let responds_inactive: BOOL = msg_send![
                        prefs,
                        respondsToSelector: sel!(setInactiveSchedulingPolicy:)
                    ];
                    if responds_inactive != NO {
                        // macOS 14+: WKInactiveSchedulingPolicyNone = 2 (Suspend = 0, Throttle = 1, None = 2).
                        // Scene slots start Suspended (0) while initially Parked hidden, switching
                        // dynamically to None (2) on Active/Prewarming and back to Suspend (0) on Parked.
                        let policy: isize = if config.is_scene_slot { 0 } else { 2 };
                        let _: () = msg_send![prefs, setInactiveSchedulingPolicy: policy];
                        initial_inactive_policy = Some(policy);
                    }
                }
            }

            // Configure profile-scoped or ephemeral/non-persistent WKWebsiteDataStore.
            // - When `non_persistent_data_store` or `ephemeral` is set, allocate a fresh
            //   `[WKWebsiteDataStore nonPersistentDataStore]` so each pooled scene slot gets its
            //   own isolated `WebContent` process with zero JS/GC/cache-lock contention.
            // - When `require_isolated_data_store` is set (standalone `hostedUrl` websites), never fall
            //   back to `defaultDataStore` — use `nonPersistentDataStore` if `dataStoreForIdentifier:`
            //   is unavailable so cookies/localStorage never leak into Fabushi or other MiniApps.
            if let Some(ds_cls) = Class::get("WKWebsiteDataStore") {
                let fallback_store = || -> *mut Object {
                    if config.require_isolated_data_store {
                        msg_send![ds_cls, nonPersistentDataStore]
                    } else {
                        msg_send![ds_cls, defaultDataStore]
                    }
                };
                let data_store: *mut Object = if config.non_persistent_data_store || config.ephemeral
                {
                    msg_send![ds_cls, nonPersistentDataStore]
                } else if let Some(ref pid) = config.profile_id {
                    let responds: BOOL =
                        msg_send![ds_cls, respondsToSelector: sel!(dataStoreForIdentifier:)];
                    if responds != NO {
                        let uuid_str = deterministic_profile_uuid_string(pid);
                        let ns_uuid_str = alloc_nsstring(&uuid_str);
                        let ns_uuid_alloc: *mut Object = msg_send![class!(NSUUID), alloc];
                        let ns_uuid: *mut Object =
                            msg_send![ns_uuid_alloc, initWithUUIDString: ns_uuid_str];
                        let _: () = msg_send![ns_uuid_str, release];
                        let store: *mut Object = if !ns_uuid.is_null() {
                            let s: *mut Object =
                                msg_send![ds_cls, dataStoreForIdentifier: ns_uuid];
                            let _: () = msg_send![ns_uuid, release];
                            s
                        } else {
                            ptr::null_mut()
                        };
                        if store.is_null() {
                            fallback_store()
                        } else {
                            store
                        }
                    } else {
                        fallback_store()
                    }
                } else {
                    fallback_store()
                };
                if !data_store.is_null() {
                    let _: () = msg_send![wk_config, setWebsiteDataStore: data_store];
                }
            }

            let ucc: *mut Object = msg_send![wk_config, userContentController];
            if ucc.is_null() {
                let _: () = msg_send![wk_config, release];
                return None;
            }
            let _: *mut Object = msg_send![ucc, retain];

            if config.inject_telegram_proxy {
                let boot_js = alloc_nsstring(telegram_webview_proxy_boot_js());
                let user_script: *mut Object = msg_send![script_cls, alloc];
                let user_script: *mut Object = msg_send![
                    user_script,
                    initWithSource: boot_js
                    injectionTime: 0isize
                    forMainFrameOnly: NO
                ];
                let _: () = msg_send![boot_js, release];
                if !user_script.is_null() {
                    let _: () = msg_send![ucc, addUserScript: user_script];
                    let _: () = msg_send![user_script, release];
                }
            }

            if config.inject_observer_scripts && config.enable_dom_recorder {
                let recorder_boot_source =
                    format!("window.__gpuiDomRecorderEnabled = true;\n{WK_DOM_RECORDER_JS}");
                let rec_js = alloc_nsstring(&recorder_boot_source);
                let rec_script: *mut Object = msg_send![script_cls, alloc];
                let rec_script: *mut Object = msg_send![
                    rec_script,
                    initWithSource: rec_js
                    injectionTime: 0isize
                    forMainFrameOnly: YES
                ];
                let _: () = msg_send![rec_js, release];
                if !rec_script.is_null() {
                    let _: () = msg_send![ucc, addUserScript: rec_script];
                    let _: () = msg_send![rec_script, release];
                }
            }

            if config.inject_observer_scripts && !config.inject_telegram_proxy {
                let obs_js = alloc_nsstring(FABUSHI_OBSERVER_BOOT_JS);
                let obs_script: *mut Object = msg_send![script_cls, alloc];
                let obs_script: *mut Object = msg_send![
                    obs_script,
                    initWithSource: obs_js
                    injectionTime: 0isize
                    forMainFrameOnly: YES
                ];
                let _: () = msg_send![obs_js, release];
                if !obs_script.is_null() {
                    let _: () = msg_send![ucc, addUserScript: obs_script];
                    let _: () = msg_send![obs_script, release];
                }
            }

            let register_telegram_handler = config.inject_telegram_proxy;
            let register_recorder_handler = config.inject_observer_scripts;
            let register_fabushi_host_handler = config.enable_fabushi_host_bridge;
            let register_scene_bridge_handler = config.is_scene_slot;
            let register_passkey_handler = !config.disable_navigation_gestures
                && !crate::platform::mac::webauthn_mac::has_macos_web_browser_passkey_entitlement();

            if register_passkey_handler {
                let pk_source = build_wk_webauthn_gate_js(WK_PASSKEY_HANDLER_NAME);
                let pk_js = alloc_nsstring(&pk_source);
                let pk_script: *mut Object = msg_send![script_cls, alloc];
                let pk_script: *mut Object = msg_send![
                    pk_script,
                    initWithSource: pk_js
                    injectionTime: 0isize
                    forMainFrameOnly: NO
                ];
                let _: () = msg_send![pk_js, release];
                if !pk_script.is_null() {
                    let _: () = msg_send![ucc, addUserScript: pk_script];
                    let _: () = msg_send![pk_script, release];
                }
            }

            let script_handler: *mut Object = if register_telegram_handler {
                msg_send![handler_cls, new]
            } else {
                ptr::null_mut()
            };
            let recorder_handler: *mut Object = if register_recorder_handler {
                msg_send![handler_cls, new]
            } else {
                ptr::null_mut()
            };
            let fabushi_host_handler: *mut Object = if register_fabushi_host_handler {
                msg_send![handler_cls, new]
            } else {
                ptr::null_mut()
            };
            let scene_bridge_handler: *mut Object = if register_scene_bridge_handler {
                msg_send![handler_cls, new]
            } else {
                ptr::null_mut()
            };
            let passkey_handler: *mut Object = if register_passkey_handler {
                msg_send![handler_cls, new]
            } else {
                ptr::null_mut()
            };
            if (register_telegram_handler && script_handler.is_null())
                || (register_recorder_handler && recorder_handler.is_null())
                || (register_fabushi_host_handler && fabushi_host_handler.is_null())
                || (register_scene_bridge_handler && scene_bridge_handler.is_null())
                || (register_passkey_handler && passkey_handler.is_null())
            {
                if !script_handler.is_null() {
                    let _: () = msg_send![script_handler, release];
                }
                if !recorder_handler.is_null() {
                    let _: () = msg_send![recorder_handler, release];
                }
                if !fabushi_host_handler.is_null() {
                    let _: () = msg_send![fabushi_host_handler, release];
                }
                if !scene_bridge_handler.is_null() {
                    let _: () = msg_send![scene_bridge_handler, release];
                }
                if !passkey_handler.is_null() {
                    let _: () = msg_send![passkey_handler, release];
                }
                let _: () = msg_send![ucc, release];
                let _: () = msg_send![wk_config, release];
                return None;
            }

            if !script_handler.is_null() {
                let bridge_box = Box::into_raw(Box::new(BridgeState {
                    shared: Arc::clone(&shared),
                    mode: ScriptHandlerMode::TelegramBridge,
                }));
                (*script_handler).set_ivar(BRIDGE_IVAR_NAME, bridge_box as *mut c_void);
                let handler_name = alloc_nsstring(SCRIPT_HANDLER_NAME);
                let _: () =
                    msg_send![ucc, addScriptMessageHandler: script_handler name: handler_name];
                let _: () = msg_send![handler_name, release];
            }

            if !recorder_handler.is_null() {
                let recorder_box = Box::into_raw(Box::new(BridgeState {
                    shared: Arc::clone(&shared),
                    mode: ScriptHandlerMode::DomRecorder,
                }));
                (*recorder_handler).set_ivar(BRIDGE_IVAR_NAME, recorder_box as *mut c_void);
                let rec_name = alloc_nsstring(RECORDER_HANDLER_NAME);
                let _: () =
                    msg_send![ucc, addScriptMessageHandler: recorder_handler name: rec_name];
                let _: () = msg_send![rec_name, release];
            }

            if !fabushi_host_handler.is_null() {
                let fabushi_box = Box::into_raw(Box::new(BridgeState {
                    shared: Arc::clone(&shared),
                    mode: ScriptHandlerMode::FabushiHost,
                }));
                (*fabushi_host_handler).set_ivar(BRIDGE_IVAR_NAME, fabushi_box as *mut c_void);
                let fabushi_name = alloc_nsstring(FABUSHI_HOST_HANDLER_NAME);
                let _: () = msg_send![
                    ucc,
                    addScriptMessageHandler: fabushi_host_handler
                    name: fabushi_name
                ];
                let _: () = msg_send![fabushi_name, release];
            }

            if !scene_bridge_handler.is_null() {
                let scene_box = Box::into_raw(Box::new(BridgeState {
                    shared: Arc::clone(&shared),
                    mode: ScriptHandlerMode::SceneBridge,
                }));
                (*scene_bridge_handler).set_ivar(BRIDGE_IVAR_NAME, scene_box as *mut c_void);
                let scene_name = alloc_nsstring(SCENE_BRIDGE_HANDLER_NAME);
                let _: () = msg_send![
                    ucc,
                    addScriptMessageHandler: scene_bridge_handler
                    name: scene_name
                ];
                let _: () = msg_send![scene_name, release];
            }

            if !passkey_handler.is_null() {
                let passkey_box = Box::into_raw(Box::new(BridgeState {
                    shared: Arc::clone(&shared),
                    mode: ScriptHandlerMode::PasskeyGate,
                }));
                (*passkey_handler).set_ivar(BRIDGE_IVAR_NAME, passkey_box as *mut c_void);
                let pk_name = alloc_nsstring(WK_PASSKEY_HANDLER_NAME);
                let _: () = msg_send![
                    ucc,
                    addScriptMessageHandler: passkey_handler
                    name: pk_name
                ];
                let _: () = msg_send![pk_name, release];
            }

            let mut scheme_handler: *mut Object = ptr::null_mut();
            if config.enable_fabushi_host_bridge {
                let responds_scheme: BOOL = msg_send![
                    wk_config,
                    respondsToSelector: sel!(setURLSchemeHandler:forURLScheme:)
                ];
                if responds_scheme != NO {
                    if let Some(scheme_cls) = get_or_register_fabushi_scheme_handler_class() {
                        let sh: *mut Object = msg_send![scheme_cls, new];
                        if !sh.is_null() {
                            (*sh).set_ivar(
                                SHARED_IVAR_NAME,
                                Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                            );
                            let ns_scheme = alloc_nsstring(FABUSHI_APP_SCHEME);
                            let _: () = msg_send![
                                wk_config,
                                setURLSchemeHandler: sh
                                forURLScheme: ns_scheme
                            ];
                            let _: () = msg_send![ns_scheme, release];
                            scheme_handler = sh;
                        }
                    }
                }
            }

            let (init_w, init_h) = if config.inject_telegram_proxy || config.require_isolated_data_store {
                (480.0, 540.0)
            } else {
                (1280.0, 800.0)
            };
            let init_rect = CgRect {
                origin: CgPoint { x: 0.0, y: 0.0 },
                size: CgSize {
                    width: init_w,
                    height: init_h,
                },
            };
            let webview: *mut Object = msg_send![wk_cls, alloc];
            let webview: *mut Object =
                msg_send![webview, initWithFrame: init_rect configuration: wk_config];
            let _: () = msg_send![wk_config, release];
            if webview.is_null() {
                if !script_handler.is_null() {
                    let n1 = alloc_nsstring(SCRIPT_HANDLER_NAME);
                    let _: () = msg_send![ucc, removeScriptMessageHandlerForName: n1];
                    let _: () = msg_send![n1, release];
                    let _: () = msg_send![script_handler, release];
                }
                if !recorder_handler.is_null() {
                    let n2 = alloc_nsstring(RECORDER_HANDLER_NAME);
                    let _: () = msg_send![ucc, removeScriptMessageHandlerForName: n2];
                    let _: () = msg_send![n2, release];
                    let _: () = msg_send![recorder_handler, release];
                }
                if !fabushi_host_handler.is_null() {
                    let n3 = alloc_nsstring(FABUSHI_HOST_HANDLER_NAME);
                    let _: () = msg_send![ucc, removeScriptMessageHandlerForName: n3];
                    let _: () = msg_send![n3, release];
                    let _: () = msg_send![fabushi_host_handler, release];
                }
                if !scene_bridge_handler.is_null() {
                    let n_scene = alloc_nsstring(SCENE_BRIDGE_HANDLER_NAME);
                    let _: () = msg_send![ucc, removeScriptMessageHandlerForName: n_scene];
                    let _: () = msg_send![n_scene, release];
                    let _: () = msg_send![scene_bridge_handler, release];
                }
                if !passkey_handler.is_null() {
                    let n4 = alloc_nsstring(WK_PASSKEY_HANDLER_NAME);
                    let _: () = msg_send![ucc, removeScriptMessageHandlerForName: n4];
                    let _: () = msg_send![n4, release];
                    let _: () = msg_send![passkey_handler, release];
                }
                if !scheme_handler.is_null() {
                    let _: () = msg_send![scheme_handler, release];
                }
                let _: () = msg_send![ucc, release];
                return None;
            }
            if let Some(sub_cls) = Class::get("GPUIWKWebView") {
                let is_sub: BOOL = msg_send![webview, isKindOfClass: sub_cls];
                if is_sub != NO {
                    (*webview).set_ivar(
                        SHARED_IVAR_NAME,
                        Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                    );
                    let initial_interactive: BOOL = if config.is_scene_slot { NO } else { YES };
                    (*webview).set_ivar(SCENE_INTERACTIVE_IVAR_NAME, initial_interactive);
                }
            }

            let nav_delegate: *mut Object = msg_send![nav_cls, new];
            if !nav_delegate.is_null() {
                (*nav_delegate).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                let _: () = msg_send![webview, setNavigationDelegate: nav_delegate];
            }
            let ui_delegate: *mut Object = msg_send![ui_cls, new];
            if !ui_delegate.is_null() {
                (*ui_delegate).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                let _: () = msg_send![webview, setUIDelegate: ui_delegate];
            }
            let kvo_observer: *mut Object = msg_send![kvo_cls, new];
            if !kvo_observer.is_null() {
                (*kvo_observer).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                for key in KVO_KEYS {
                    let ns_key = alloc_nsstring(key);
                    let _: () = msg_send![
                        webview,
                        addObserver: kvo_observer
                        forKeyPath: ns_key
                        options: 0x01usize // NSKeyValueObservingOptionNew
                        context: (&raw const KVO_CONTEXT_TAG) as *mut c_void
                    ];
                    let _: () = msg_send![ns_key, release];
                }
            }

            let cfg_out: *mut Object = msg_send![webview, configuration];
            let ds_out: *mut Object = if !cfg_out.is_null() {
                msg_send![cfg_out, websiteDataStore]
            } else {
                ptr::null_mut()
            };
            let cookie_store: *mut Object = if !ds_out.is_null() {
                let cs: *mut Object = msg_send![ds_out, httpCookieStore];
                if !cs.is_null() {
                    let _: *mut Object = msg_send![cs, retain];
                }
                cs
            } else {
                ptr::null_mut()
            };

            if config.inject_telegram_proxy {
                let draws_bg_key = alloc_nsstring("drawsBackground");
                let no_num: *mut Object = msg_send![class!(NSNumber), numberWithBool: NO];
                let _: () = msg_send![webview, setValue: no_num forKey: draws_bg_key];
                let _: () = msg_send![draws_bg_key, release];
            } else {
                // Native browser gestures: two-finger swipe back/forward & pinch magnification
                // (disabled for interactive Code Scenes so 3D drag/zoom gestures are never hijacked).
                let gestures_flag: BOOL = if config.disable_navigation_gestures {
                    NO
                } else {
                    YES
                };
                let responds_gestures: BOOL = msg_send![
                    webview,
                    respondsToSelector: sel!(setAllowsBackForwardNavigationGestures:)
                ];
                if responds_gestures != NO {
                    let _: () =
                        msg_send![webview, setAllowsBackForwardNavigationGestures: gestures_flag];
                }
                let responds_mag: BOOL =
                    msg_send![webview, respondsToSelector: sel!(setAllowsMagnification:)];
                if responds_mag != NO {
                    let _: () = msg_send![webview, setAllowsMagnification: gestures_flag];
                }
            }

            // Sync dark/light macOS NSAppearance and underPageBackgroundColor so WKWebView never
            // paints stark default #FFFFFF behind or during dark Mini App loads.
            Self::apply_webview_background_appearance(webview, config.is_dark_mode);

            let attached_to_deck = if let Some(deck) = scene_deck {
                fabushi_scene_deck_attach_webview(deck.deck_ptr, webview as *mut c_void);
                true
            } else {
                false
            };
            if attached_to_deck {
                // Attached cleanly inside hardware-clipped `FabushiSceneDeckView` as Parked.
            } else if config.is_scene_slot {
                with_disabled_ca_actions(|| {
                    let _: () = msg_send![webview, setWantsLayer: YES];
                    fabushi_scene_apply_trilinear_filter(webview as *mut c_void);
                    let layer: *mut Object = msg_send![webview, layer];
                    if !layer.is_null() {
                        let z: f64 = -20.0;
                        let _: () = msg_send![layer, setZPosition: z];
                    }
                    let _: () = msg_send![webview, setAlphaValue: 0.0_f64];
                    let _: () = msg_send![webview, setHidden: YES];
                    let below: isize = -1; // NSWindowBelow
                    let _: () = msg_send![
                        parent_ns_view,
                        addSubview: webview
                        positioned: below
                        relativeTo: ptr::null_mut::<Object>()
                    ];
                });
            } else {
                let _: () = msg_send![webview, setHidden: YES];
                let _: () = msg_send![parent_ns_view, addSubview: webview];
                super::macos_bot_dock_overlay::raise_bot_dock_overlay_above_subviews(parent_ns_view);
            }
            restore_parent_first_responder_if_owned_by_webview(parent_ns_view, webview);

            WEBVIEW_REGISTRY.with(|reg| {
                reg.borrow_mut().insert(
                    id,
                    MainThreadWebViewHandles {
                        webview,
                        cookie_store,
                        user_content_controller: ucc,
                        script_handler,
                        recorder_handler,
                        fabushi_host_handler,
                        scene_bridge_handler,
                        passkey_handler,
                        scheme_handler,
                        nav_delegate,
                        ui_delegate,
                        kvo_observer,
                    },
                );
            });

            let initial_deck_frame = scene_deck
                .and_then(|d| d.deck_size.get())
                .map(|(w, h)| (0.0, 0.0, w, h));
            let backend = Arc::new(WkWebViewBackend::from_shared(Arc::clone(&shared)));
            Some((
                Self {
                    shared,
                    backend,
                    parent_ns_view,
                    webview,
                    loaded_url: String::new(),
                    is_miniapp: config.inject_telegram_proxy,
                    has_fabushi_host_bridge: config.enable_fabushi_host_bridge,
                    is_hosted_url_isolated: config.require_isolated_data_store,
                    is_scene_slot: config.is_scene_slot,
                    in_scene_deck: Cell::new(attached_to_deck),
                    disable_inactive_throttling: config.disable_inactive_throttling,
                    profile_id: config
                        .profile_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    bring_to_front_on_show: true,
                    is_hidden: Cell::new(true),
                    appkit_hidden: Cell::new(true),
                    last_frame: Cell::new(initial_deck_frame),
                    last_alpha: Cell::new(Some(if config.is_scene_slot { 0.0 } else { 1.0 })),
                    last_z_position: Cell::new(if config.is_scene_slot {
                        Some(-20.0)
                    } else {
                        None
                    }),
                    last_layer_opaque: Cell::new(None),
                    last_draws_async: Cell::new(Some(false)),
                    last_scene_interactive: Cell::new(Some(!config.is_scene_slot)),
                    last_inactive_policy: Cell::new(initial_inactive_policy),
                    last_scene_presentation: Cell::new(if attached_to_deck {
                        Some(SceneSlotPresentation::Parked)
                    } else {
                        None
                    }),
                    last_zoom: None,
                    media_suspended: AtomicBool::new(false),
                    last_host_focused_notified: None,
                },
                notify_rx,
            ))
        }
    }

    /// Adopts a pending WebKit-created popup `WKWebView` (previously allocated with WebKit's
    /// `WKWebViewConfiguration` inside `ui_create_webview_for_popup` so `window.opener` stays
    /// intact) into a full managed [`EmbeddedWkWebView`] attached to `parent_ns_view_addr`.
    pub fn adopt_pending_popup(
        popup_id: u64,
        parent_ns_view_addr: usize,
        config: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        let pending = PENDING_ADOPTED_POPUPS.with(|map| map.borrow_mut().remove(&popup_id))?;
        let webview = pending.webview;
        if webview.is_null() {
            return None;
        }
        if is_headless_or_offline_test_env() || parent_ns_view_addr == 0 {
            unsafe {
                let _: () = msg_send![webview, release];
            }
            return None;
        }
        let parent_ns_view = parent_ns_view_addr as *mut Object;
        let nav_cls = match get_or_register_navigation_delegate_class() {
            Some(c) => c,
            None => {
                unsafe {
                    let _: () = msg_send![webview, release];
                }
                return None;
            }
        };
        let ui_cls = match get_or_register_ui_delegate_class() {
            Some(c) => c,
            None => {
                unsafe {
                    let _: () = msg_send![webview, release];
                }
                return None;
            }
        };
        let kvo_cls = match get_or_register_kvo_observer_class() {
            Some(c) => c,
            None => {
                unsafe {
                    let _: () = msg_send![webview, release];
                }
                return None;
            }
        };

        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let id = NEXT_WEBVIEW_ID.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(SharedWebViewState::new(id, &config, notify_tx));

        unsafe {
            if let Some(sub_cls) = Class::get("GPUIWKWebView") {
                let is_sub: BOOL = msg_send![webview, isKindOfClass: sub_cls];
                if is_sub != NO {
                    (*webview).set_ivar(
                        SHARED_IVAR_NAME,
                        Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                    );
                    (*webview).set_ivar(SCENE_INTERACTIVE_IVAR_NAME, YES);
                }
            }

            let nav_delegate: *mut Object = msg_send![nav_cls, new];
            if !nav_delegate.is_null() {
                (*nav_delegate).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                let _: () = msg_send![webview, setNavigationDelegate: nav_delegate];
            }
            let ui_delegate: *mut Object = msg_send![ui_cls, new];
            if !ui_delegate.is_null() {
                (*ui_delegate).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                let _: () = msg_send![webview, setUIDelegate: ui_delegate];
            }
            let kvo_observer: *mut Object = msg_send![kvo_cls, new];
            if !kvo_observer.is_null() {
                (*kvo_observer).set_ivar(
                    SHARED_IVAR_NAME,
                    Arc::into_raw(Arc::clone(&shared)) as *mut c_void,
                );
                for key in KVO_KEYS {
                    let ns_key = alloc_nsstring(key);
                    let _: () = msg_send![
                        webview,
                        addObserver: kvo_observer
                        forKeyPath: ns_key
                        options: 0x01usize
                        context: (&raw const KVO_CONTEXT_TAG) as *mut c_void
                    ];
                    let _: () = msg_send![ns_key, release];
                }
            }

            // Capture any URL/title that already began loading before adoption.
            let live_ns_url: *mut Object = msg_send![webview, URL];
            let initial_url = nsurl_to_rust(live_ns_url);
            if !initial_url.trim().is_empty() {
                *shared.current_url.write() = initial_url.clone();
            }
            let live_ns_title: *mut Object = msg_send![webview, title];
            let initial_title = nsstring_to_rust(live_ns_title);
            if !initial_title.trim().is_empty() {
                *shared.page_title.write() = initial_title;
            }
            let loading: BOOL = msg_send![webview, isLoading];
            shared.is_loading.store(loading != NO, Ordering::Release);

            let cfg_out: *mut Object = msg_send![webview, configuration];
            let ds_out: *mut Object = if !cfg_out.is_null() {
                msg_send![cfg_out, websiteDataStore]
            } else {
                ptr::null_mut()
            };
            let cookie_store: *mut Object = if !ds_out.is_null() {
                let cs: *mut Object = msg_send![ds_out, httpCookieStore];
                if !cs.is_null() {
                    let _: *mut Object = msg_send![cs, retain];
                }
                cs
            } else {
                ptr::null_mut()
            };

            let gestures_flag: BOOL = if config.disable_navigation_gestures {
                NO
            } else {
                YES
            };
            let responds_gestures: BOOL = msg_send![
                webview,
                respondsToSelector: sel!(setAllowsBackForwardNavigationGestures:)
            ];
            if responds_gestures != NO {
                let _: () =
                    msg_send![webview, setAllowsBackForwardNavigationGestures: gestures_flag];
            }
            let responds_mag: BOOL =
                msg_send![webview, respondsToSelector: sel!(setAllowsMagnification:)];
            if responds_mag != NO {
                let _: () = msg_send![webview, setAllowsMagnification: gestures_flag];
            }

            Self::apply_webview_background_appearance(webview, config.is_dark_mode);
            let _: () = msg_send![webview, setHidden: YES];
            let _: () = msg_send![parent_ns_view, addSubview: webview];
            super::macos_bot_dock_overlay::raise_bot_dock_overlay_above_subviews(parent_ns_view);
            restore_parent_first_responder_if_owned_by_webview(parent_ns_view, webview);

            // NOTE: `user_content_controller` is shared with the opener `WKWebView` by WebKit
            // to preserve `window.opener`; keep all script handler pointers null here so closing
            // this adopted popup tab never removes or double-frees the opener's handlers.
            WEBVIEW_REGISTRY.with(|reg| {
                reg.borrow_mut().insert(
                    id,
                    MainThreadWebViewHandles {
                        webview,
                        cookie_store,
                        user_content_controller: ptr::null_mut(),
                        script_handler: ptr::null_mut(),
                        recorder_handler: ptr::null_mut(),
                        fabushi_host_handler: ptr::null_mut(),
                        scene_bridge_handler: ptr::null_mut(),
                        passkey_handler: ptr::null_mut(),
                        scheme_handler: ptr::null_mut(),
                        nav_delegate,
                        ui_delegate,
                        kvo_observer,
                    },
                );
            });

            let backend = Arc::new(WkWebViewBackend::from_shared(Arc::clone(&shared)));
            Some((
                Self {
                    shared,
                    backend,
                    parent_ns_view,
                    webview,
                    loaded_url: initial_url,
                    is_miniapp: false,
                    has_fabushi_host_bridge: false,
                    is_hosted_url_isolated: config.require_isolated_data_store,
                    is_scene_slot: false,
                    in_scene_deck: Cell::new(false),
                    disable_inactive_throttling: config.disable_inactive_throttling,
                    profile_id: config
                        .profile_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                    bring_to_front_on_show: true,
                    is_hidden: Cell::new(true),
                    appkit_hidden: Cell::new(true),
                    last_frame: Cell::new(None),
                    last_alpha: Cell::new(Some(1.0)),
                    last_z_position: Cell::new(None),
                    last_layer_opaque: Cell::new(None),
                    last_draws_async: Cell::new(None),
                    last_scene_interactive: Cell::new(Some(true)),
                    last_inactive_policy: Cell::new(None),
                    last_scene_presentation: Cell::new(None),
                    last_zoom: None,
                    media_suspended: AtomicBool::new(false),
                    last_host_focused_notified: None,
                },
                notify_rx,
            ))
        }
    }

    unsafe fn apply_webview_background_appearance(webview: *mut Object, is_dark: bool) {
        if webview.is_null() {
            return;
        }
        unsafe {
            let appearance_name = alloc_nsstring(if is_dark {
                "NSAppearanceNameDarkAqua"
            } else {
                "NSAppearanceNameAqua"
            });
            let appearance: *mut Object =
                msg_send![class!(NSAppearance), appearanceNamed: appearance_name];
            let _: () = msg_send![appearance_name, release];
            if !appearance.is_null() {
                let _: () = msg_send![webview, setAppearance: appearance];
            }
            let responds_under_page: BOOL =
                msg_send![webview, respondsToSelector: sel!(setUnderPageBackgroundColor:)];
            if responds_under_page != NO {
                let (r, g, b): (f64, f64, f64) = if is_dark {
                    // Cosmic deep background (#0B0E14) matching dark Mini App & shell surfaces.
                    (0.0431, 0.0549, 0.0784)
                } else {
                    (0.9686, 0.9725, 0.9804)
                };
                let bg_color: *mut Object = msg_send![
                    class!(NSColor),
                    colorWithSRGBRed: r
                    green: g
                    blue: b
                    alpha: 1.0f64
                ];
                if !bg_color.is_null() {
                    let _: () = msg_send![webview, setUnderPageBackgroundColor: bg_color];
                }
            }
        }
    }

    pub fn has_telegram_bridge(&self) -> bool {
        self.is_miniapp
    }

    pub fn has_fabushi_host_bridge(&self) -> bool {
        self.has_fabushi_host_bridge
    }

    pub fn is_hosted_url_isolated(&self) -> bool {
        self.is_hosted_url_isolated
    }

    pub fn is_scene_slot(&self) -> bool {
        self.is_scene_slot
    }

    pub fn scene_presentation(&self) -> Option<SceneSlotPresentation> {
        self.last_scene_presentation.get()
    }

    pub fn is_media_suspended(&self) -> bool {
        self.shared.desired_media_suspended.load(Ordering::Acquire)
    }

    pub fn profile_id(&self) -> Option<&str> {
        self.profile_id.as_deref()
    }

    pub fn backend(&self) -> Arc<WkWebViewBackend> {
        Arc::clone(&self.backend)
    }

    pub fn set_color_scheme(&self, is_dark: bool) {
        if self.webview.is_null() {
            return;
        }
        unsafe {
            Self::apply_webview_background_appearance(self.webview, is_dark);
        }
    }

    pub fn set_downloads_dir(&self, dir: Option<PathBuf>) {
        *self.shared.downloads_dir.write() = dir;
    }

    pub fn matches_window(&self, window: &Window) -> bool {
        let Ok(win_handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        match win_handle.as_raw() {
            RawWindowHandle::AppKit(appkit) => {
                (appkit.ns_view.as_ptr() as *mut Object) == self.parent_ns_view
            }
            _ => false,
        }
    }

    fn load_url_internal(&mut self, url: &str, force_reload: bool) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() || self.webview.is_null() {
            return false;
        }
        let allow_file = self.shared.allow_file_urls.load(Ordering::Acquire);
        if let Err(err) = validate_wk_navigation_url(trimmed, allow_file) {
            self.shared.emit_navigation_failed(
                trimmed,
                format!("Blocked Mini App navigation URL: {err}"),
            );
            return false;
        }
        let next_pinned = if super::fapp_host::is_fabushi_app_uri(trimmed) {
            match super::fapp_host::parse_desktop_fapp_uri(trimmed) {
                Ok((app_id, _)) => Some(app_id),
                Err(err) => {
                    self.shared.emit_navigation_failed(
                        trimmed,
                        format!("Invalid offline app URI: {err}"),
                    );
                    return false;
                }
            }
        } else {
            None
        };
        let next_prefix = next_pinned
            .as_deref()
            .and_then(super::fapp_host::fapp_origin_prefix);
        *self.shared.pinned_fapp_id.write() = next_pinned;
        *self.shared.pinned_fapp_origin_prefix.write() = next_prefix;
        unsafe {
            let cur_ns_url: *mut Object = msg_send![self.webview, URL];
            let cur_live_url = nsurl_to_rust(cur_ns_url);
            let same_doc_fragment = self.is_miniapp
                && !cur_live_url.is_empty()
                && super::bot_attach_web_view::is_same_document_fragment_change(
                    &cur_live_url,
                    trimmed,
                );
            if same_doc_fragment {
                if let Ok(url_lit) = serde_json::to_string(trimmed) {
                    let js = format!(
                        "(function(){{try{{window.location.replace({url_lit});window.location.reload();}}catch(_){{}}}})();"
                    );
                    self.shared.is_loading.store(true, Ordering::Release);
                    self.shared
                        .push_event(WkWebViewEvent::LoadingChanged { is_loading: true });
                    self.evaluate_js(&js);
                    self.loaded_url = trimmed.to_string();
                    *self.shared.current_url.write() = trimmed.to_string();
                    return true;
                }
            }
            let ns_url_str = alloc_nsstring(trimmed);
            let ns_url: *mut Object = msg_send![class!(NSURL), URLWithString: ns_url_str];
            let _: () = msg_send![ns_url_str, release];
            if ns_url.is_null() {
                self.shared.emit_navigation_failed(
                    trimmed,
                    format!("Invalid URL syntax for WKWebView: {trimmed}"),
                );
                return false;
            }
            let cache_policy: usize = if force_reload {
                1usize // NSURLRequestReloadIgnoringLocalCacheData
            } else {
                0usize // NSURLRequestUseProtocolCachePolicy
            };
            let timeout: f64 = if self.is_miniapp || self.is_hosted_url_isolated {
                MINIAPP_URL_REQUEST_TIMEOUT_SECS
            } else {
                BROWSER_URL_REQUEST_TIMEOUT_SECS
            };
            let req: *mut Object = msg_send![
                class!(NSURLRequest),
                requestWithURL: ns_url
                cachePolicy: cache_policy
                timeoutInterval: timeout
            ];
            if req.is_null() {
                self.shared.emit_navigation_failed(
                    trimmed,
                    format!("Failed to construct NSURLRequest for {trimmed}"),
                );
                return false;
            }
            self.shared.is_loading.store(true, Ordering::Release);
            self.shared
                .push_event(WkWebViewEvent::LoadingChanged { is_loading: true });
            let _: *mut Object = msg_send![self.webview, loadRequest: req];
            self.loaded_url = trimmed.to_string();
            *self.shared.current_url.write() = trimmed.to_string();
            true
        }
    }

    pub fn load_url(&mut self, url: &str) -> bool {
        self.load_url_internal(url, false)
    }

    /// Loads `url` using `NSURLRequestUseProtocolCachePolicy` (respecting WebKit's HTTP cache
    /// and strong `Cache-Control` / `ETag` headers) while clearing `loaded_url` so reloading a
    /// recycled scene slot always initiates the request cleanly.
    ///
    /// Reserve [`Self::force_load_url`] for explicit user Reload actions that must bypass local
    /// cache (`NSURLRequestReloadIgnoringLocalCacheData`).
    pub fn load_url_cached(&mut self, url: &str) -> bool {
        self.loaded_url.clear();
        self.load_url_internal(url, false)
    }

    pub fn load_url_force(&mut self, url: &str) -> bool {
        self.load_url_internal(url, true)
    }

    /// Clears cached `loaded_url` and forces a fresh load of `url` (never returning `false` on
    /// same-URL reload/re-sync).
    pub fn force_load_url(&mut self, url: &str) -> bool {
        self.loaded_url.clear();
        self.load_url_internal(url, true)
    }

    pub fn load_url_if_changed(&mut self, url: &str) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() || self.loaded_url == trimmed {
            return false;
        }
        self.load_url(trimmed)
    }

    pub fn loaded_url(&self) -> &str {
        &self.loaded_url
    }

    pub fn go_back(&mut self) -> bool {
        if self.webview.is_null() || !self.can_go_back() {
            return false;
        }
        unsafe {
            let _: *mut Object = msg_send![self.webview, goBack];
        }
        true
    }

    pub fn go_forward(&mut self) -> bool {
        if self.webview.is_null() || !self.can_go_forward() {
            return false;
        }
        unsafe {
            let _: *mut Object = msg_send![self.webview, goForward];
        }
        true
    }

    pub fn reload(&mut self) {
        self.reload_or_load_url(None);
    }

    pub fn reload_from_origin(&mut self) {
        self.reload_from_origin_or_load_url(None);
    }

    /// Reloads the live `WKWebView`, or explicitly loads `fallback_url` (or `self.loaded_url`)
    /// whenever `WKWebView.URL` is `nil` or `about:blank` (where `[WKWebView reload]` is a
    /// silent no-op after a provisional navigation failure or WebContent termination).
    pub fn reload_or_load_url(&mut self, fallback_url: Option<&str>) {
        self.reload_inner(false, fallback_url);
    }

    pub fn reload_from_origin_or_load_url(&mut self, fallback_url: Option<&str>) {
        self.reload_inner(true, fallback_url);
    }

    fn reload_inner(&mut self, from_origin: bool, fallback_url: Option<&str>) {
        if self.webview.is_null() {
            return;
        }
        let live_url = unsafe {
            let url_obj: *mut Object = msg_send![self.webview, URL];
            if url_obj.is_null() {
                String::new()
            } else {
                let abs: *mut Object = msg_send![url_obj, absoluteString];
                nsstring_to_rust(abs)
            }
        };
        let is_blank =
            live_url.trim().is_empty() || live_url.trim().eq_ignore_ascii_case("about:blank");
        if is_blank {
            let target = fallback_url
                .map(str::trim)
                .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
                .map(str::to_string)
                .or_else(|| {
                    let prev = self.loaded_url.trim();
                    (!prev.is_empty() && !prev.eq_ignore_ascii_case("about:blank"))
                        .then(|| prev.to_string())
                })
                .or_else(|| {
                    let cur = self.shared.current_url.read().clone();
                    let t = cur.trim();
                    (!t.is_empty() && !t.eq_ignore_ascii_case("about:blank"))
                        .then(|| t.to_string())
                });
            if let Some(url) = target {
                self.load_url(&url);
                return;
            }
        }
        unsafe {
            if from_origin {
                let _: *mut Object = msg_send![self.webview, reloadFromOrigin];
            } else {
                let _: *mut Object = msg_send![self.webview, reload];
            }
        }
    }

    pub fn stop_loading(&mut self) {
        if self.webview.is_null() {
            return;
        }
        unsafe {
            let _: () = msg_send![self.webview, stopLoading];
        }
        self.shared.is_loading.store(false, Ordering::Release);
    }

    pub fn can_go_back(&self) -> bool {
        if self.webview.is_null() {
            return false;
        }
        unsafe {
            let flag: BOOL = msg_send![self.webview, canGoBack];
            let b = flag != NO;
            self.shared.can_go_back.store(b, Ordering::Release);
            b
        }
    }

    pub fn can_go_forward(&self) -> bool {
        if self.webview.is_null() {
            return false;
        }
        unsafe {
            let flag: BOOL = msg_send![self.webview, canGoForward];
            let b = flag != NO;
            self.shared.can_go_forward.store(b, Ordering::Release);
            b
        }
    }

    pub fn current_url(&self) -> String {
        if !self.webview.is_null() {
            unsafe {
                let ns_url: *mut Object = msg_send![self.webview, URL];
                let s = nsurl_to_rust(ns_url);
                if !s.is_empty() {
                    *self.shared.current_url.write() = s.clone();
                    return s;
                }
            }
        }
        self.shared.current_url.read().clone()
    }

    pub fn page_title(&self) -> String {
        if !self.webview.is_null() {
            unsafe {
                let ns_title: *mut Object = msg_send![self.webview, title];
                let s = nsstring_to_rust(ns_title);
                if !s.is_empty() {
                    *self.shared.page_title.write() = s.clone();
                    return s;
                }
            }
        }
        self.shared.page_title.read().clone()
    }

    pub fn is_loading(&self) -> bool {
        if !self.webview.is_null() {
            unsafe {
                let flag: BOOL = msg_send![self.webview, isLoading];
                let b = flag != NO;
                self.shared.is_loading.store(b, Ordering::Release);
                return b;
            }
        }
        self.shared.is_loading.load(Ordering::Acquire)
    }

    pub fn set_dom_recording(&self, enabled: bool) {
        let prev = self
            .shared
            .dom_recording_enabled
            .swap(enabled, Ordering::AcqRel);
        if enabled {
            self.evaluate_js(&format!(
                "window.__gpuiDomRecorderEnabled = true;\n{WK_DOM_RECORDER_JS}"
            ));
        } else if prev {
            self.evaluate_js("window.__gpuiDomRecorderEnabled = false;");
        }
    }

    pub fn is_dom_recording(&self) -> bool {
        self.shared.dom_recording_enabled.load(Ordering::Acquire)
    }

    pub fn is_hidden(&self) -> bool {
        self.is_hidden.get()
    }

    pub fn restore_parent_first_responder(&self) {
        unsafe {
            restore_parent_first_responder_if_owned_by_webview(self.parent_ns_view, self.webview);
        }
    }

    pub fn set_ai_controlling(&self, active: bool) {
        let prev = self.shared.ai_controlling.swap(active, Ordering::AcqRel);
        if prev && !active {
            let pending = {
                let mut q = self
                    .shared
                    .pending_dialogs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.drain_all()
            };
            if !pending.is_empty() {
                run_on_main_thread(move || {
                    for (_, mut handle) in pending {
                        unsafe {
                            handle.complete_on_main_thread(false, None);
                        }
                    }
                });
            }
        }
    }

    pub fn has_keyboard_focus(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
            && !self.is_hidden.get()
            && self.shared.scene_interactive.load(Ordering::Acquire)
            && self.shared.keyboard_focus_granted.load(Ordering::Acquire)
    }

    pub fn blur_active_dom_element(&self) {
        if self.is_miniapp {
            let js = super::fapp_host::build_fabushi_host_focus_js(false, "host_blur");
            self.evaluate_js(&js);
        } else {
            self.evaluate_js(super::fapp_host::build_dom_only_blur_js());
        }
    }

    pub fn set_allow_first_responder(&mut self, allow: bool) {
        let prev = self
            .shared
            .allow_first_responder
            .swap(allow, Ordering::AcqRel);
        if !allow {
            let was_granted = self
                .shared
                .keyboard_focus_granted
                .swap(false, Ordering::AcqRel);
            self.clear_became_first_responder();
            if prev || was_granted {
                let ai_ctrl = self.shared.ai_controlling.load(Ordering::Acquire);
                if self.is_miniapp || should_blur_wkwebview_dom_on_focus_yield(ai_ctrl) {
                    self.blur_active_dom_element();
                }
                self.last_host_focused_notified = Some(false);
            }
            self.restore_parent_first_responder();
        }
    }

    /// Configures whether a direct mouse-down on this `WKWebView` automatically claims
    /// `NSWindow.firstResponder` even before async JS mode-change events arrive.
    pub fn set_auto_claim_on_click(&self, enabled: bool) {
        self.shared
            .auto_claim_on_click
            .store(enabled, Ordering::Release);
    }

    /// Enables keyboard focus and immediately promotes this `WKWebView` to
    /// `NSWindow.firstResponder` on the macOS main thread (zero-click focus for Swipe Feed games
    /// and interactive scenes), plus nudges inner `window`/`canvas` focus. Safe no-op if hidden,
    /// non-interactive (`Prewarming`/`Parked`), or detached.
    pub fn claim_first_responder(&self) {
        if self.webview.is_null()
            || !self.shared.alive.load(Ordering::Acquire)
            || self.is_hidden.get()
            || !self.shared.scene_interactive.load(Ordering::Acquire)
        {
            return;
        }
        self.shared
            .allow_first_responder
            .store(true, Ordering::Release);
        self.shared
            .keyboard_focus_granted
            .store(true, Ordering::Release);
        self.shared.ignore_hit_test.store(false, Ordering::Release);
        unsafe {
            let win: *mut Object = msg_send![self.webview, window];
            if !win.is_null() {
                let fr: *mut Object = msg_send![win, firstResponder];
                let already_owns = if fr == self.webview {
                    true
                } else if !fr.is_null() {
                    let is_view: BOOL = msg_send![fr, isKindOfClass: class!(NSView)];
                    if is_view != NO {
                        let is_desc: BOOL = msg_send![fr, isDescendantOf: self.webview];
                        is_desc != NO
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !already_owns {
                    let _: BOOL = msg_send![win, makeFirstResponder: self.webview];
                }
            }
        }
        self.evaluate_js(
            "(function(){try{window.focus();if(window.__FABUSHI_SCENE_HOST__&&typeof window.__FABUSHI_SCENE_HOST__.focus==='function'){window.__FABUSHI_SCENE_HOST__.focus();}else{var c=document.querySelector('canvas');if(c){if(!c.hasAttribute('tabindex'))c.setAttribute('tabindex','0');c.focus({preventScroll:true});}}}catch(_){}})();",
        );
    }

    pub fn has_pending_became_first_responder(&self) -> bool {
        self.shared.became_first_responder.load(Ordering::Acquire)
    }

    pub fn take_became_first_responder(&self) -> bool {
        self.shared
            .became_first_responder
            .swap(false, Ordering::AcqRel)
    }

    pub fn clear_became_first_responder(&self) {
        self.shared
            .became_first_responder
            .store(false, Ordering::Release);
        if let Ok(mut q) = self.shared.event_queue.lock() {
            q.retain(|ev| !matches!(ev, WkWebViewEvent::BecameFirstResponder));
        }
    }

    /// Yields keyboard focus from this `WKWebView` back to host GPUI:
    /// revokes `keyboard_focus_granted`, purges queued `BecameFirstResponder` events,
    /// deep-blurs active DOM/shadow/iframe inputs (without injecting bridge globals into
    /// isolated third-party `hostedUrl` pages, and preserving bot DOM `activeElement` while
    /// `ai_controlling` is active), notifies `host.focusChanged(false)` on Mini Apps,
    /// and restores `NSWindow.firstResponder` to `parent_ns_view`.
    pub fn yield_keyboard_focus_to_host(&mut self, reason: &str) -> bool {
        if let Some(ev_num) = unsafe { current_app_mouse_down_event_number() } {
            self.shared
                .last_yielded_mouse_event_number
                .store(ev_num, Ordering::Release);
        }
        let was_granted = self
            .shared
            .keyboard_focus_granted
            .swap(false, Ordering::AcqRel);
        let was_pending = self
            .shared
            .became_first_responder
            .swap(false, Ordering::AcqRel);
        if let Ok(mut q) = self.shared.event_queue.lock() {
            q.retain(|ev| !matches!(ev, WkWebViewEvent::BecameFirstResponder));
        }
        let owns_fr =
            unsafe { is_webview_or_descendant_first_responder(self.parent_ns_view, self.webview) };
        if !self.webview.is_null()
            && !self.is_hidden.get()
            && (was_granted
                || was_pending
                || owns_fr
                || self.last_host_focused_notified != Some(false))
        {
            if self.is_miniapp {
                let js = super::fapp_host::build_fabushi_host_focus_js(false, reason);
                self.evaluate_js(&js);
            } else if should_blur_wkwebview_dom_on_focus_yield(
                self.shared.ai_controlling.load(Ordering::Acquire),
            ) {
                self.evaluate_js(super::fapp_host::build_dom_only_blur_js());
            }
            self.last_host_focused_notified = Some(false);
        }
        self.restore_parent_first_responder();
        was_granted || was_pending || owns_fr
    }

    /// Notifies the loaded Mini App when keyboard focus transitions on this WebView (dirty-checked).
    pub fn notify_host_focus_changed(&mut self, focused: bool, reason: &str) {
        if !self.is_miniapp
            || self.webview.is_null()
            || self.last_host_focused_notified == Some(focused)
        {
            return;
        }
        self.last_host_focused_notified = Some(focused);
        let js = super::fapp_host::build_fabushi_host_focus_js(focused, reason);
        self.evaluate_js(&js);
    }

    /// Dispatches the canonical `host.visibilityChanged` + `fabushi:hostVisibility` +
    /// legacy `fabushi:host-visibility` lifecycle event to bridge-enabled Mini Apps.
    pub fn dispatch_host_visibility_state(
        &self,
        visible: bool,
        focused: bool,
        window_active: bool,
        occluded: bool,
        power_mode: &str,
    ) {
        if !self.is_miniapp || self.webview.is_null() {
            return;
        }
        let js = super::fapp_host::build_fabushi_host_visibility_js(
            visible,
            focused,
            window_active,
            occluded,
            power_mode,
        );
        self.evaluate_js(&js);
    }

    /// Unconditionally sends `setAllMediaPlaybackSuspended:completionHandler:` (macOS 12+) to
    /// WebKit, bypassing the cached state check, and updates both desired and applied flags.
    pub fn force_set_media_suspended(&self, suspended: bool) {
        self.shared
            .desired_media_suspended
            .store(suspended, Ordering::Release);
        self.media_suspended.store(suspended, Ordering::Release);
        if self.webview.is_null() {
            self.shared
                .media_suspended_applied
                .store(false, Ordering::Release);
            return;
        }
        unsafe {
            send_wkwebview_media_playback_suspended(self.webview, suspended);
        }
        self.shared
            .media_suspended_applied
            .store(true, Ordering::Release);
    }

    /// Suspends or resumes WebKit media playback (`setAllMediaPlaybackSuspended:completionHandler:`,
    /// macOS 12+) so hidden/idle pool WebViews release CoreAudio / VideoToolbox hardware immediately.
    pub fn set_media_suspended(&self, suspended: bool) {
        self.shared
            .desired_media_suspended
            .store(suspended, Ordering::Release);
        if self.webview.is_null() {
            return;
        }
        if self.shared.media_suspended_applied.load(Ordering::Acquire)
            && self.media_suspended.load(Ordering::Acquire) == suspended
        {
            return;
        }
        unsafe {
            send_wkwebview_media_playback_suspended(self.webview, suspended);
        }
        self.media_suspended.store(suspended, Ordering::Release);
        self.shared
            .media_suspended_applied
            .store(true, Ordering::Release);
    }

    /// Backward-compatible alias for [`Self::set_media_suspended`].
    pub fn set_media_playback_suspended(&mut self, suspended: bool) {
        self.set_media_suspended(suspended);
    }

    fn apply_host_visibility_state(&self, visible: bool) {
        if self.webview.is_null() {
            return;
        }
        // MiniApp surfaces delegate media-playback suspension and canonical visibility/power-mode
        // events exclusively to `BotAttachWebView::sync_host_lifecycle_state()`, which accounts for
        // `keep_awake_when_locked` and active background work (`loop_active`, `is_transferring`,
        // `is_in_session`).
        // Scene-pooled views (`is_scene_slot`) delegate media suspension exclusively to explicit
        // `force_set_media_suspended(is_muted)` / `set_scene_presentation(Parked)` so unhiding a
        // muted or prewarming slide NEVER triggers a transient unmuted audio pop.
        if self.shared.is_miniapp_surface || self.shared.is_scene_slot {
            return;
        }
        self.set_media_suspended(!visible);
    }

    fn set_scene_interactive_flag(&self, interactive: bool) {
        if self.last_scene_interactive.get() == Some(interactive) {
            return;
        }
        self.last_scene_interactive.set(Some(interactive));
        self.shared
            .scene_interactive
            .store(interactive, Ordering::Release);
        if self.webview.is_null() {
            return;
        }
        unsafe {
            if let Some(sub_cls) = Class::get("GPUIWKWebView") {
                let is_sub: BOOL = msg_send![self.webview, isKindOfClass: sub_cls];
                if is_sub != NO {
                    let flag: BOOL = if interactive { YES } else { NO };
                    (*self.webview).set_ivar(SCENE_INTERACTIVE_IVAR_NAME, flag);
                }
            }
        }
    }

    /// Dynamically updates macOS 14+ `WKPreferences.inactiveSchedulingPolicy` for scene slots:
    /// `2` (`None`) while Active/Prewarming, `0` (`Suspend`) when Parked so parked slots suspend
    /// WebKit timers and consume zero GPU cycles. Repeated calls with the same policy are a no-op.
    fn apply_inactive_scheduling_policy(&self, policy: isize) {
        if !self.is_scene_slot || !self.disable_inactive_throttling || self.webview.is_null() {
            return;
        }
        if self.last_inactive_policy.get() == Some(policy) {
            return;
        }
        unsafe {
            let cfg: *mut Object = msg_send![self.webview, configuration];
            if cfg.is_null() {
                return;
            }
            let prefs: *mut Object = msg_send![cfg, preferences];
            if prefs.is_null() {
                return;
            }
            let responds_inactive: BOOL =
                msg_send![prefs, respondsToSelector: sel!(setInactiveSchedulingPolicy:)];
            if responds_inactive != NO {
                let _: () = msg_send![prefs, setInactiveSchedulingPolicy: policy];
                self.last_inactive_policy.set(Some(policy));
            }
        }
    }

    /// Updates `CALayer` zPosition, opaqueness (allowing WindowServer occlusion culling behind an
    /// opaque Active scene), and asynchronous compositing only when values actually changed.
    /// Explicitly toggles `drawsAsynchronously` back to `NO` on `Active` so it never stays sticky.
    fn apply_scene_layer_properties(&self, z: f64, opaque: bool, draws_async: bool) {
        if self.webview.is_null() {
            return;
        }
        let need_z = self.last_z_position.get() != Some(z);
        let need_opaque = self.is_scene_slot && self.last_layer_opaque.get() != Some(opaque);
        let need_draws_async =
            self.is_scene_slot && self.last_draws_async.get() != Some(draws_async);
        if !need_z && !need_opaque && !need_draws_async {
            return;
        }
        unsafe {
            let layer: *mut Object = msg_send![self.webview, layer];
            if layer.is_null() {
                return;
            }
            if need_z {
                let _: () = msg_send![layer, setZPosition: z];
                self.last_z_position.set(Some(z));
            }
            if need_opaque {
                let responds_opaque: BOOL =
                    msg_send![layer, respondsToSelector: sel!(setOpaque:)];
                if responds_opaque != NO {
                    let flag: BOOL = if opaque { YES } else { NO };
                    let _: () = msg_send![layer, setOpaque: flag];
                }
                self.last_layer_opaque.set(Some(opaque));
            }
            if need_draws_async {
                let responds_async: BOOL =
                    msg_send![layer, respondsToSelector: sel!(setDrawsAsynchronously:)];
                if responds_async != NO {
                    let flag: BOOL = if draws_async { YES } else { NO };
                    let _: () = msg_send![layer, setDrawsAsynchronously: flag];
                }
                self.last_draws_async.set(Some(draws_async));
            }
        }
    }

    /// Toggles native `GPUIWKWebView::scrollWheel:` browse-mode swipe interception.
    /// Enabled ONLY for active non-hosted, non-game scenes in `Browse` / `passive_cinema` mode.
    pub fn set_host_scroll_swipe_enabled(&self, enabled: bool) {
        let prev = self
            .shared
            .host_scroll_swipe_enabled
            .swap(enabled, Ordering::AcqRel);
        if prev != enabled && !enabled {
            if let Ok(mut st) = self.shared.native_scroll_state.lock() {
                st.accum_dy = 0.0;
                st.active_drag = false;
                st.ignore_momentum_tail = false;
                st.last_drag_emitted_x100 = 0;
            }
        }
    }

    /// Synchronizes Rust-side interactivity, responder, media, and cached layer state when a
    /// [`MacSceneDeck`] transitions this slot's presentation on the Objective-C layer tree.
    fn sync_rust_state_for_deck_role(
        &self,
        presentation: SceneSlotPresentation,
        deck_size: Option<(f64, f64)>,
    ) {
        if let Some((w, h)) = deck_size {
            self.last_frame.set(Some((0.0, 0.0, w, h)));
        }
        let was_active_or_fr = self.last_scene_presentation.get() == Some(SceneSlotPresentation::Active)
            || self.shared.allow_first_responder.load(Ordering::Acquire);
        match presentation {
            SceneSlotPresentation::Active => {
                self.set_scene_interactive_flag(true);
                self.shared.ignore_hit_test.store(false, Ordering::Release);
                self.is_hidden.set(false);
                self.appkit_hidden.set(false);
                self.last_alpha.set(Some(1.0));
                self.last_z_position.set(Some(0.0));
                self.last_layer_opaque.set(Some(true));
                self.last_draws_async.set(Some(false));
                self.last_inactive_policy.set(Some(2));
            }
            SceneSlotPresentation::Prewarming => {
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                self.appkit_hidden.set(false);
                self.last_alpha.set(Some(1.0));
                self.last_z_position.set(Some(-10.0));
                self.last_layer_opaque.set(Some(true));
                self.last_draws_async.set(Some(false));
                self.last_inactive_policy.set(Some(2));
            }
            SceneSlotPresentation::WarmStandby => {
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                self.appkit_hidden.set(false);
                self.last_alpha.set(Some(1.0));
                self.last_z_position.set(Some(-10.0));
                self.last_layer_opaque.set(Some(true));
                self.last_draws_async.set(Some(false));
                self.last_inactive_policy.set(Some(1));
                self.set_media_suspended(true);
            }
            SceneSlotPresentation::Parked => {
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                self.appkit_hidden.set(true);
                self.last_alpha.set(Some(0.0));
                self.last_z_position.set(Some(-20.0));
                self.last_layer_opaque.set(Some(false));
                self.last_draws_async.set(Some(false));
                self.last_inactive_policy.set(Some(0));
                self.set_media_suspended(true);
            }
        }
        self.last_scene_presentation.set(Some(presentation));
    }

    /// Applies `presentation` transitions to `self.webview` using pure Core Animation layer /
    /// visibility / interactivity updates (zero `addSubview:` / `removeFromSuperview` churn).
    /// Caller MUST invoke inside [`with_disabled_ca_actions`] with non-null `self.webview`.
    fn apply_scene_presentation_inner(&self, presentation: SceneSlotPresentation) {
        let was_active_or_fr = self.last_scene_presentation.get() == Some(SceneSlotPresentation::Active)
            || self.shared.allow_first_responder.load(Ordering::Acquire);
        match presentation {
            SceneSlotPresentation::Active => {
                self.apply_inactive_scheduling_policy(2);
                self.set_scene_interactive_flag(true);
                self.shared.ignore_hit_test.store(false, Ordering::Release);
                self.is_hidden.set(false);
                unsafe {
                    if self.appkit_hidden.get() {
                        let flag: BOOL = NO;
                        let _: () = msg_send![self.webview, setHidden: flag];
                        self.appkit_hidden.set(false);
                    }
                    let alpha: f64 = 1.0;
                    if self.last_alpha.get() != Some(alpha) {
                        let _: () = msg_send![self.webview, setAlphaValue: alpha];
                        self.last_alpha.set(Some(alpha));
                    }
                }
                // zPosition 0.0 + opaque = YES + drawsAsynchronously = NO orders Active strictly
                // above Prewarming/WarmStandby (-10.0) and Parked (-20.0) with occlusion culling.
                self.apply_scene_layer_properties(0.0, true, false);
            }
            SceneSlotPresentation::Prewarming => {
                self.apply_inactive_scheduling_policy(2);
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                unsafe {
                    // Keep AppKit `isHidden == NO` so macOS `DisplayRefreshMonitor` continues
                    // ticking `requestAnimationFrame` through WebGL shader compilation and loader
                    // dismissal while completely non-interactive behind opaque Active (`zPosition = -10.0`).
                    if self.appkit_hidden.get() {
                        let flag: BOOL = NO;
                        let _: () = msg_send![self.webview, setHidden: flag];
                        self.appkit_hidden.set(false);
                    }
                    let alpha: f64 = if self.in_scene_deck.get() { 1.0 } else { 0.001 };
                    if self.last_alpha.get() != Some(alpha) {
                        let _: () = msg_send![self.webview, setAlphaValue: alpha];
                        self.last_alpha.set(Some(alpha));
                    }
                }
                self.apply_scene_layer_properties(-10.0, self.in_scene_deck.get(), false);
                // Intentionally do NOT unsuspend media during Prewarming.
            }
            SceneSlotPresentation::WarmStandby => {
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                unsafe {
                    if self.appkit_hidden.get() {
                        let flag: BOOL = NO;
                        let _: () = msg_send![self.webview, setHidden: flag];
                        self.appkit_hidden.set(false);
                    }
                    let alpha: f64 = if self.in_scene_deck.get() { 1.0 } else { 0.001 };
                    if self.last_alpha.get() != Some(alpha) {
                        let _: () = msg_send![self.webview, setAlphaValue: alpha];
                        self.last_alpha.set(Some(alpha));
                    }
                }
                self.apply_scene_layer_properties(-10.0, self.in_scene_deck.get(), false);
                self.apply_inactive_scheduling_policy(1);
                self.set_media_suspended(true);
            }
            SceneSlotPresentation::Parked => {
                self.set_scene_interactive_flag(false);
                self.shared.ignore_hit_test.store(true, Ordering::Release);
                self.shared
                    .allow_first_responder
                    .store(false, Ordering::Release);
                self.shared
                    .keyboard_focus_granted
                    .store(false, Ordering::Release);
                self.clear_became_first_responder();
                if was_active_or_fr {
                    self.restore_parent_first_responder();
                }
                self.is_hidden.set(true);
                unsafe {
                    if !self.appkit_hidden.get() {
                        let flag: BOOL = YES;
                        let _: () = msg_send![self.webview, setHidden: flag];
                        self.appkit_hidden.set(true);
                    }
                    let alpha: f64 = 0.0;
                    if self.last_alpha.get() != Some(alpha) {
                        let _: () = msg_send![self.webview, setAlphaValue: alpha];
                        self.last_alpha.set(Some(alpha));
                    }
                }
                self.apply_scene_layer_properties(-20.0, false, false);
                self.apply_inactive_scheduling_policy(0);
                self.set_media_suspended(true);
            }
        }
        self.last_scene_presentation.set(Some(presentation));
    }

    /// Transitions this pooled scene `WKWebView` between `Active`, `Prewarming`, and `Parked`
    /// inside a disabled-actions `CATransaction`. Repeated calls with the same presentation are
    /// an O(1) no-op.
    pub fn set_scene_presentation(&self, presentation: SceneSlotPresentation) {
        if self.webview.is_null() || self.parent_ns_view.is_null() {
            return;
        }
        if self.last_scene_presentation.get() == Some(presentation) {
            return;
        }
        with_disabled_ca_actions(|| {
            self.apply_scene_presentation_inner(presentation);
        });
    }

    /// Synchronizes a pooled scene `WKWebView`'s AppKit frame and presentation state inside a
    /// single disabled-actions `CATransaction`.
    ///
    /// Unlike [`Self::sync_bounds`], this ALWAYS updates `[webview setFrame:]` when `last_frame`
    /// is `None` or differs by `>= 0.5pt` — even while `Prewarming` or `Parked` — so newly
    /// attached or resized scene slots never flash at `(0, 0, 1280, 800)`. Does NOT call
    /// `setNeedsLayout:YES` or `setNeedsDisplay:YES` redundantly when the frame is unchanged.
    pub fn sync_scene_bounds(&self, bounds: Bounds<Pixels>, presentation: SceneSlotPresentation) {
        if self.webview.is_null() || self.parent_ns_view.is_null() {
            return;
        }
        let w = f64::from(f32::from(bounds.size.width));
        let h = f64::from(f32::from(bounds.size.height));
        if w < 2.0 || h < 2.0 {
            self.set_scene_presentation(SceneSlotPresentation::Parked);
            return;
        }
        let (x, y) = if self.in_scene_deck.get() {
            // Inside `MacSceneDeck`, the container owns the window-space rect; slots fill `(0, 0, w, h)`.
            (0.0, 0.0)
        } else {
            let parent_bounds: CgRect = unsafe { msg_send![self.parent_ns_view, bounds] };
            let gx = parent_bounds.origin.x + f64::from(f32::from(bounds.origin.x));
            let gy = (parent_bounds.origin.y + parent_bounds.size.height
                - f64::from(f32::from(bounds.origin.y))
                - h)
                .max(0.0);
            (gx, gy)
        };
        let frame_changed = match self.last_frame.get() {
            Some((px, py, pw, ph)) => {
                (px - x).abs() >= 0.5
                    || (py - y).abs() >= 0.5
                    || (pw - w).abs() >= 0.5
                    || (ph - h).abs() >= 0.5
            }
            None => true,
        };
        let presentation_changed = self.last_scene_presentation.get() != Some(presentation);
        if !frame_changed && !presentation_changed {
            return;
        }
        with_disabled_ca_actions(|| {
            if frame_changed {
                let rect = CgRect {
                    origin: CgPoint { x, y },
                    size: CgSize {
                        width: w,
                        height: h,
                    },
                };
                unsafe {
                    let _: () = msg_send![self.webview, setFrame: rect];
                }
                self.last_frame.set(Some((x, y, w, h)));
            }
            if presentation_changed {
                self.apply_scene_presentation_inner(presentation);
            }
        });
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        if self.webview.is_null() {
            return;
        }
        self.last_scene_presentation.set(None);
        if hidden {
            let was_allowed = self
                .shared
                .allow_first_responder
                .swap(false, Ordering::AcqRel);
            let was_granted = self
                .shared
                .keyboard_focus_granted
                .swap(false, Ordering::AcqRel);
            let had_pending_fr = self.take_became_first_responder();
            self.shared.ignore_hit_test.store(true, Ordering::Release);
            if self.is_scene_slot {
                self.set_scene_interactive_flag(false);
                self.apply_inactive_scheduling_policy(0);
            }
            if had_pending_fr {
                self.clear_became_first_responder();
            }
            if was_allowed || was_granted {
                let ai_ctrl = self.shared.ai_controlling.load(Ordering::Acquire);
                if self.is_miniapp || should_blur_wkwebview_dom_on_focus_yield(ai_ctrl) {
                    self.blur_active_dom_element();
                }
                self.last_host_focused_notified = Some(false);
            }
            let was_logically_hidden = self.is_hidden.replace(true);
            if self.appkit_hidden.get() {
                if !was_logically_hidden || was_allowed || was_granted || had_pending_fr {
                    self.restore_parent_first_responder();
                }
                if !was_logically_hidden {
                    self.apply_host_visibility_state(false);
                }
                return;
            }
            self.restore_parent_first_responder();
            self.appkit_hidden.set(true);
            unsafe {
                let flag: BOOL = YES;
                let _: () = msg_send![self.webview, setHidden: flag];
            }
            self.apply_host_visibility_state(false);
            self.restore_parent_first_responder();
            return;
        }
        self.shared.ignore_hit_test.store(false, Ordering::Release);
        let was_logically_hidden = self.is_hidden.replace(false);
        if self.is_scene_slot {
            self.apply_inactive_scheduling_policy(2);
            self.set_scene_interactive_flag(true);
            with_disabled_ca_actions(|| {
                unsafe {
                    if self.appkit_hidden.get() {
                        self.appkit_hidden.set(false);
                        let flag: BOOL = NO;
                        let _: () = msg_send![self.webview, setHidden: flag];
                    }
                    let alpha: f64 = 1.0;
                    if self.last_alpha.get() != Some(alpha) {
                        let _: () = msg_send![self.webview, setAlphaValue: alpha];
                        self.last_alpha.set(Some(alpha));
                    }
                }
                self.apply_scene_layer_properties(0.0, true, false);
            });
        } else if self.appkit_hidden.get() {
            self.appkit_hidden.set(false);
            unsafe {
                let flag: BOOL = NO;
                let _: () = msg_send![self.webview, setHidden: flag];
            }
        }
        if was_logically_hidden {
            self.apply_host_visibility_state(true);
        }
        if !self.shared.allow_first_responder.load(Ordering::Acquire)
            && (was_logically_hidden || self.has_pending_became_first_responder())
        {
            self.restore_parent_first_responder();
        }
    }

    /// Parks the WebView cleanly hidden and media-suspended during Floating PiP mode so
    /// macOS WebKit throttles idle timers/rAF to 0% CPU/GPU while keeping `evaluateJavaScript:`
    /// available for on-demand WebMCP calls.
    pub fn park_for_pip(&mut self) {
        self.set_hidden(true);
    }

    /// Synchronizes child `WKWebView` frame and visibility against GPUI canvas `bounds` (top-left origin).
    pub fn sync_bounds(&mut self, bounds: Bounds<Pixels>, visible: bool) {
        if self.webview.is_null() || self.parent_ns_view.is_null() {
            return;
        }
        self.last_scene_presentation.set(None);
        let w = f64::from(f32::from(bounds.size.width));
        let h = f64::from(f32::from(bounds.size.height));
        if !visible || w < 2.0 || h < 2.0 {
            self.set_hidden(true);
            return;
        }
        let was_hidden_or_parked = self.is_hidden.get()
            || self.last_frame.get() == Some((0.0, 0.0, 1.0, 1.0))
            || self.shared.ignore_hit_test.load(Ordering::Acquire);
        self.shared.ignore_hit_test.store(false, Ordering::Release);
        unsafe {
            if self.bring_to_front_on_show && was_hidden_or_parked {
                let subviews: *mut Object = msg_send![self.parent_ns_view, subviews];
                let is_topmost = if !subviews.is_null() {
                    let last: *mut Object = msg_send![subviews, lastObject];
                    last == self.webview
                } else {
                    true
                };
                if !is_topmost {
                    let above: isize = 1; // NSWindowAbove
                    let _: () = msg_send![
                        self.parent_ns_view,
                        addSubview: self.webview
                        positioned: above
                        relativeTo: ptr::null_mut::<Object>()
                    ];
                    super::macos_bot_dock_overlay::raise_bot_dock_overlay_above_subviews(
                        self.parent_ns_view,
                    );
                }
            }
            let parent_bounds: CgRect = msg_send![self.parent_ns_view, bounds];
            let x = parent_bounds.origin.x + f64::from(f32::from(bounds.origin.x));
            let y = (parent_bounds.origin.y + parent_bounds.size.height
                - f64::from(f32::from(bounds.origin.y))
                - h)
                .max(0.0);
            let next_tuple = (x, y, w, h);
            let frame_changed = self.last_frame.get() != Some(next_tuple);
            if frame_changed {
                let rect = CgRect {
                    origin: CgPoint { x, y },
                    size: CgSize {
                        width: w,
                        height: h,
                    },
                };
                let _: () = msg_send![self.webview, setFrame: rect];
                self.last_frame.set(Some(next_tuple));
            }
            let alpha: f64 = 1.0;
            if self.last_alpha.get() != Some(alpha) {
                let _: () = msg_send![self.webview, setAlphaValue: alpha];
                self.last_alpha.set(Some(alpha));
            }
            if frame_changed || was_hidden_or_parked {
                let _: () = msg_send![self.webview, setNeedsLayout: YES];
                let _: () = msg_send![self.webview, setNeedsDisplay: YES];
            }
        }
        self.set_hidden(false);
    }

    pub fn set_drag_passthrough(&self, passthrough: bool) {
        self.shared
            .drag_passthrough
            .store(passthrough, Ordering::Release);
    }

    pub fn set_popover_passthrough(&self, passthrough: bool) {
        self.shared
            .popover_passthrough
            .store(passthrough, Ordering::Release);
    }

    /// Triggers a fast asynchronous GPU IOSurface BGRA8 freeze-frame capture (`afterScreenUpdates: NO`)
    /// while this `WKWebView` is live and visible. The completed buffer is delivered via
    /// [`Self::take_pending_bgra_snapshot`] and signals `wakeup_tx`.
    pub fn request_bgra_snapshot(&self) -> bool {
        if self.webview.is_null()
            || self.is_hidden.get()
            || !self.shared.alive.load(Ordering::Acquire)
        {
            return false;
        }
        let (w, h) = match self.last_frame.get() {
            Some((_, _, w, h)) => (w, h),
            None => {
                let b: CgRect = unsafe { msg_send![self.webview, bounds] };
                (b.size.width, b.size.height)
            }
        };
        if w < 16.0 || h < 16.0 {
            return false;
        }
        if self.shared.snapshot_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        unsafe {
            let cfg_cls = class!(WKSnapshotConfiguration);
            let snap_cfg: *mut Object = msg_send![cfg_cls, new];
            if !snap_cfg.is_null() {
                let responds_after: BOOL = msg_send![
                    snap_cfg,
                    respondsToSelector: sel!(setAfterScreenUpdates:)
                ];
                if responds_after != NO {
                    let _: () = msg_send![snap_cfg, setAfterScreenUpdates: NO];
                }
                if w > 1200.0 {
                    let responds_width: BOOL = msg_send![
                        snap_cfg,
                        respondsToSelector: sel!(setSnapshotWidth:)
                    ];
                    if responds_width != NO {
                        let cap_num: *mut Object =
                            msg_send![class!(NSNumber), numberWithDouble: 1200.0_f64];
                        if !cap_num.is_null() {
                            let _: () = msg_send![snap_cfg, setSnapshotWidth: cap_num];
                        }
                    }
                }
            }
            with_heap_completion_block(
                BgraSnapshotBlockState {
                    shared: Arc::clone(&self.shared),
                    completed: AtomicBool::new(false),
                },
                bgra_snapshot_completion_invoke as *const c_void,
                |blk| {
                    let _: () = msg_send![
                        self.webview,
                        takeSnapshotWithConfiguration: snap_cfg
                        completionHandler: blk
                    ];
                },
            );
            if !snap_cfg.is_null() {
                let _: () = msg_send![snap_cfg, release];
            }
        }
        true
    }

    /// Takes the most recently captured BGRA8 freeze-frame snapshot (zero-copy move).
    pub fn take_pending_bgra_snapshot(&self) -> Option<WkWebViewBgraSnapshot> {
        self.shared
            .pending_bgra_snapshot
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    pub fn bring_to_front(&self) {
        if self.webview.is_null() || self.parent_ns_view.is_null() {
            return;
        }
        unsafe {
            let _: () = msg_send![self.parent_ns_view, addSubview: self.webview];
            super::macos_bot_dock_overlay::raise_bot_dock_overlay_above_subviews(
                self.parent_ns_view,
            );
        }
    }

    pub fn set_page_zoom(&mut self, zoom: f64) {
        if self.webview.is_null() || self.last_zoom == Some(zoom) {
            return;
        }
        unsafe {
            let responds: BOOL = msg_send![self.webview, respondsToSelector: sel!(setPageZoom:)];
            if responds != NO {
                let _: () = msg_send![self.webview, setPageZoom: zoom];
                self.last_zoom = Some(zoom);
            }
        }
    }

    /// Dispatches a Telegram Mini App event back into the loaded `WKWebView`.
    pub fn dispatch_telegram_event(&self, event_type: &str, event_data_json: &str) {
        if self.webview.is_null() {
            return;
        }
        let Ok(ev_lit) = serde_json::to_string(event_type) else {
            return;
        };
        let js = format!(
            "(function(){{try{{if(window.Telegram&&window.Telegram.WebView&&typeof window.Telegram.WebView.receiveEvent==='function'){{window.Telegram.WebView.receiveEvent({ev_lit},{event_data_json});}}else if(window.TelegramGameProxy&&typeof window.TelegramGameProxy.receiveEvent==='function'){{window.TelegramGameProxy.receiveEvent({ev_lit},{event_data_json});}}}}catch(_){{}}}})();"
        );
        self.evaluate_js(&js);
    }

    /// Safely delivers a `fabushi.host.v1` JSON-RPC response string to the loaded WebView
    /// using strict JS string literal escaping (zero raw interpolation XSS).
    pub fn dispatch_fabushi_host_response(&self, response_json: &str) {
        if self.webview.is_null() {
            return;
        }
        let js = super::fapp_host::build_fabushi_host_receive_js(response_json);
        self.evaluate_js(&js);
    }

    /// Safely emits a `fabushi.host.v1` host event into the loaded WebView.
    pub fn dispatch_fabushi_host_event(&self, event: &str, payload: &Value) {
        if self.webview.is_null() {
            return;
        }
        let js = super::fapp_host::build_fabushi_host_event_js(event, payload);
        self.evaluate_js(&js);
    }

    pub fn evaluate_js(&self, js: &str) {
        if self.webview.is_null() {
            return;
        }
        unsafe {
            let script = alloc_nsstring(js);
            let _: () = msg_send![
                self.webview,
                evaluateJavaScript: script
                completionHandler: ptr::null_mut::<c_void>()
            ];
            let _: () = msg_send![script, release];
        }
    }

    /// Pre-arms the next `WKUIDelegate::runOpenPanel` callback with host-verified local file paths
    /// so WebMCP `page_upload_file` and unlimited-size file flows inject genuine disk-backed `File`
    /// objects without opening a modal OS file chooser sheet.
    pub fn arm_next_file_chooser_paths(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if let Ok(mut q) = self.shared.file_chooser_queue.lock() {
            q.arm_next_paths(paths);
        }
    }

    pub async fn eval_js_async(&self, js: &str) -> Result<Value, BotBrowserError> {
        eval_js_with_shared(&self.shared, js).await
    }

    pub async fn capture_png_snapshot(&self) -> Result<Vec<u8>, BotBrowserError> {
        capture_snapshot_with_shared(&self.shared).await
    }

    pub async fn export_cookies(
        &self,
        domain_filter: Option<&str>,
    ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
        export_cookies_with_shared(&self.shared, domain_filter).await
    }

    pub async fn import_cookies(
        &self,
        cookies: &[BrowserCookie],
    ) -> Result<usize, BotBrowserError> {
        import_cookies_with_shared(&self.shared, cookies).await
    }

    pub fn configure_fapp_fast_path(
        &self,
        binding: Option<(Arc<super::fapp_host::DesktopFappHost>, String, u64)>,
    ) {
        match binding {
            Some((host, app_id, session_gen)) => {
                let Some(origin_prefix) = super::fapp_host::fapp_origin_prefix(&app_id) else {
                    self.shared
                        .fapp_rpc_session_gen
                        .store(session_gen, Ordering::Release);
                    *self.shared.fapp_fast_path.write() = None;
                    self.shared.fapp_response_batch.clear();
                    return;
                };
                let prev_gen = self
                    .shared
                    .fapp_rpc_session_gen
                    .swap(session_gen, Ordering::AcqRel);
                let needs_write = {
                    let cur = self.shared.fapp_fast_path.read();
                    match cur.as_ref() {
                        Some(existing) => {
                            !Arc::ptr_eq(&existing.host, &host)
                                || existing.app_id != app_id
                                || existing.session_gen != session_gen
                        }
                        None => true,
                    }
                };
                if needs_write {
                    *self.shared.fapp_fast_path.write() = Some(FappFastPathBinding {
                        host,
                        app_id,
                        origin_prefix,
                        session_gen,
                    });
                }
                if prev_gen != session_gen {
                    self.shared.fapp_response_batch.clear();
                }
            }
            None => {
                self.shared
                    .fapp_rpc_session_gen
                    .fetch_add(1, Ordering::AcqRel);
                if self.shared.fapp_fast_path.read().is_some() {
                    *self.shared.fapp_fast_path.write() = None;
                }
                self.shared.fapp_response_batch.clear();
            }
        }
    }

    pub fn drain_deferred_fapp_outcomes(
        &self,
    ) -> Vec<(String, u64, super::fapp_host::FappRpcDispatchOutcome)> {
        self.shared.drain_deferred_fapp_outcomes()
    }

    pub fn drain_webview_events(&self) -> Vec<WkWebViewEvent> {
        self.shared.drain_queued_events()
    }

    pub fn drain_native_scroll_events(&self) -> Vec<NativeSceneScrollEvent> {
        self.shared.drain_native_scroll_events()
    }

    pub fn set_session_sandbox(&self, sandbox: Option<Arc<SessionSandbox>>) {
        *self.shared.session_sandbox.write() = sandbox;
    }

    pub fn destroy(&mut self) {
        self.shared.alive.store(false, Ordering::Release);
        self.shared.ai_controlling.store(false, Ordering::Release);
        self.shared
            .allow_first_responder
            .store(false, Ordering::Release);
        self.shared
            .keyboard_focus_granted
            .store(false, Ordering::Release);
        self.shared
            .in_user_mouse_down
            .store(false, Ordering::Release);
        self.shared.ignore_hit_test.store(true, Ordering::Release);
        self.shared
            .fapp_rpc_session_gen
            .fetch_add(1, Ordering::AcqRel);
        *self.shared.fapp_fast_path.write() = None;
        *self.shared.pinned_fapp_origin_prefix.write() = None;
        self.shared.fapp_response_batch.clear();
        let _ = self.shared.drain_deferred_fapp_outcomes();
        self.set_scene_interactive_flag(false);
        self.clear_became_first_responder();
        self.shared.nav_notify.notify_waiters();
        self.shared.downloads_notify.notify_waiters();
        self.shared.popup_notify.notify_waiters();
        self.shared.file_chooser_notify.notify_waiters();
        let pending_dialogs = {
            let mut q = self
                .shared
                .pending_dialogs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            q.drain_all()
        };
        for (_, mut handle) in pending_dialogs {
            unsafe {
                handle.complete_on_main_thread(false, None);
            }
        }
        let pending_choosers = {
            let mut q = self
                .shared
                .file_chooser_queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            q.drain_all()
        };
        for (_, mut handle) in pending_choosers {
            unsafe {
                handle.complete_on_main_thread(None);
            }
        }
        if self.webview.is_null() {
            return;
        }
        let parent_view = self.parent_ns_view;
        let webview_ptr = self.webview;
        unsafe {
            restore_parent_first_responder_if_owned_by_webview(parent_view, webview_ptr);
        }
        let id = self.shared.id;
        let handles_opt = WEBVIEW_REGISTRY.with(|reg| reg.borrow_mut().remove(&id));
        if let Some(handles) = handles_opt {
            unsafe {
                let _: () = msg_send![handles.webview, setNavigationDelegate: ptr::null_mut::<Object>()];
                let _: () = msg_send![handles.webview, setUIDelegate: ptr::null_mut::<Object>()];
                if !handles.kvo_observer.is_null() {
                    for key in KVO_KEYS {
                        let ns_key = alloc_nsstring(key);
                        let _: () = msg_send![
                            handles.webview,
                            removeObserver: handles.kvo_observer
                            forKeyPath: ns_key
                            context: (&raw const KVO_CONTEXT_TAG) as *mut c_void
                        ];
                        let _: () = msg_send![ns_key, release];
                    }
                    let _: () = msg_send![handles.kvo_observer, release];
                }
                if !handles.user_content_controller.is_null() {
                    if !handles.script_handler.is_null() {
                        let n1 = alloc_nsstring(SCRIPT_HANDLER_NAME);
                        let _: () = msg_send![
                            handles.user_content_controller,
                            removeScriptMessageHandlerForName: n1
                        ];
                        let _: () = msg_send![n1, release];
                    }
                    if !handles.recorder_handler.is_null() {
                        let n2 = alloc_nsstring(RECORDER_HANDLER_NAME);
                        let _: () = msg_send![
                            handles.user_content_controller,
                            removeScriptMessageHandlerForName: n2
                        ];
                        let _: () = msg_send![n2, release];
                    }
                    if !handles.fabushi_host_handler.is_null() {
                        let n3 = alloc_nsstring(FABUSHI_HOST_HANDLER_NAME);
                        let _: () = msg_send![
                            handles.user_content_controller,
                            removeScriptMessageHandlerForName: n3
                        ];
                        let _: () = msg_send![n3, release];
                    }
                    if !handles.scene_bridge_handler.is_null() {
                        let n_scene = alloc_nsstring(SCENE_BRIDGE_HANDLER_NAME);
                        let _: () = msg_send![
                            handles.user_content_controller,
                            removeScriptMessageHandlerForName: n_scene
                        ];
                        let _: () = msg_send![n_scene, release];
                    }
                    if !handles.passkey_handler.is_null() {
                        let n4 = alloc_nsstring(WK_PASSKEY_HANDLER_NAME);
                        let _: () = msg_send![
                            handles.user_content_controller,
                            removeScriptMessageHandlerForName: n4
                        ];
                        let _: () = msg_send![n4, release];
                    }
                    let _: () = msg_send![handles.user_content_controller, release];
                }
                let _: () = msg_send![handles.webview, stopLoading];
                let _: () = msg_send![handles.webview, removeFromSuperview];
                let _: () = msg_send![handles.webview, release];
                if !handles.cookie_store.is_null() {
                    let _: () = msg_send![handles.cookie_store, release];
                }
                if !handles.script_handler.is_null() {
                    let _: () = msg_send![handles.script_handler, release];
                }
                if !handles.recorder_handler.is_null() {
                    let _: () = msg_send![handles.recorder_handler, release];
                }
                if !handles.fabushi_host_handler.is_null() {
                    let _: () = msg_send![handles.fabushi_host_handler, release];
                }
                if !handles.scene_bridge_handler.is_null() {
                    let _: () = msg_send![handles.scene_bridge_handler, release];
                }
                if !handles.passkey_handler.is_null() {
                    let _: () = msg_send![handles.passkey_handler, release];
                }
                if !handles.scheme_handler.is_null() {
                    let _: () = msg_send![handles.scheme_handler, release];
                }
                if !handles.nav_delegate.is_null() {
                    let _: () = msg_send![handles.nav_delegate, release];
                }
                if !handles.ui_delegate.is_null() {
                    let _: () = msg_send![handles.ui_delegate, release];
                }
            }
        } else {
            unsafe {
                let _: () = msg_send![self.webview, stopLoading];
                let _: () = msg_send![self.webview, removeFromSuperview];
                let _: () = msg_send![self.webview, release];
            }
        }
        unsafe {
            restore_parent_first_responder_if_owned_by_webview(parent_view, ptr::null_mut());
        }
        self.shared.snapshot_in_flight.store(false, Ordering::Release);
        if let Ok(mut slot) = self.shared.pending_bgra_snapshot.lock() {
            *slot = None;
        }
        self.webview = ptr::null_mut();
        self.parent_ns_view = ptr::null_mut();
        self.in_scene_deck.set(false);
        self.loaded_url.clear();
        self.is_hidden.set(true);
        self.appkit_hidden.set(true);
        self.last_frame.set(None);
        self.last_alpha.set(Some(1.0));
        self.last_z_position.set(None);
        self.last_layer_opaque.set(None);
        self.last_draws_async.set(None);
        self.last_scene_interactive.set(None);
        self.last_inactive_policy.set(None);
        self.last_scene_presentation.set(None);
        self.last_zoom = None;
        self.media_suspended.store(false, Ordering::Release);
        self.shared
            .desired_media_suspended
            .store(false, Ordering::Release);
        self.shared
            .media_suspended_applied
            .store(false, Ordering::Release);
        self.last_host_focused_notified = None;
    }
}

impl Drop for EmbeddedWkWebView {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn sanitize_opt_c_string(text: Option<&str>) -> Option<CString> {
    let raw = text?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.as_bytes().contains(&0) {
        let cleaned: String = raw.chars().filter(|&ch| ch != '\0').collect();
        CString::new(cleaned).ok()
    } else {
        CString::new(raw).ok()
    }
}

#[inline]
const fn scene_slot_presentation_role_code(pres: SceneSlotPresentation) -> i32 {
    match pres {
        SceneSlotPresentation::Active => 0,
        SceneSlotPresentation::Prewarming => 1,
        SceneSlotPresentation::Parked => 2,
        SceneSlotPresentation::WarmStandby => 3,
    }
}

/// Safe Rust wrapper around the ARC-managed macOS hardware-clipped CoreAnimation Scene Deck
/// (`FabushiSceneDeckView` in `native/macos_scene_deck.m`).
///
/// Hosts pooled Swipe Feed `WKWebView` slots inside a single opaque `masksToBounds = YES`
/// container so prewarming/warm-standby slots stay occluded without `alpha = 0.001` translucency
/// over GPUI's `CAMetalLayer`, cold-boot covers crossfade in hardware using off-thread pre-decoded
/// `CGImageRef`s, and slide switches glide at locked 120Hz via WindowServer `CASpringAnimation`
/// with zero GPUI `cx.notify()` churn.
pub struct MacSceneDeck {
    deck_ptr: *mut c_void,
    parent_ns_view: *mut Object,
    deck_size: Cell<Option<(f64, f64)>>,
}

impl MacSceneDeck {
    /// Tuned 120Hz ProMotion TikTok vertical swipe spring minimum duration (`195 ms`).
    pub const DEFAULT_SWIPE_DURATION_MS: u32 = 195;

    /// Attaches a new hardware-clipped `FabushiSceneDeckView` below any `bot_dock_overlay`
    /// inside the host `GPUIView` (`parent_addr`). Returns `None` in headless/offline tests.
    pub fn attach_to_parent_ns_view_addr(parent_addr: usize) -> Option<Self> {
        if is_headless_or_offline_test_env() || parent_addr == 0 {
            return None;
        }
        let parent_ns_view = parent_addr as *mut Object;
        let deck_ptr = unsafe { fabushi_scene_deck_create(parent_ns_view as *mut c_void) };
        if deck_ptr.is_null() {
            return None;
        }
        super::macos_bot_dock_overlay::raise_bot_dock_overlay_above_subviews(parent_ns_view);
        Some(Self {
            deck_ptr,
            parent_ns_view,
            deck_size: Cell::new(None),
        })
    }

    /// Synchronizes the deck's stage bounds (in GPUI top-left coordinates) and visibility inside
    /// an atomic disabled-actions `CATransaction`. No-op when unchanged.
    pub fn sync_frame(&self, bounds: Bounds<Pixels>, visible: bool) {
        if self.deck_ptr.is_null() {
            return;
        }
        let x = f64::from(f32::from(bounds.origin.x));
        let y = f64::from(f32::from(bounds.origin.y));
        let w = f64::from(f32::from(bounds.size.width));
        let h = f64::from(f32::from(bounds.size.height));
        if w >= 2.0 && h >= 2.0 {
            self.deck_size.set(Some((w, h)));
        }
        unsafe {
            fabushi_scene_deck_sync_frame(
                self.deck_ptr,
                x,
                y,
                w,
                h,
                if visible { 1 } else { 0 },
            );
        }
    }

    /// Attaches an existing [`EmbeddedWkWebView`] into this clipped scene deck container.
    pub fn attach_webview(&self, wv: &EmbeddedWkWebView) {
        if self.deck_ptr.is_null() || wv.webview.is_null() {
            return;
        }
        unsafe {
            fabushi_scene_deck_attach_webview(self.deck_ptr, wv.webview as *mut c_void);
        }
        wv.in_scene_deck.set(true);
        wv.sync_rust_state_for_deck_role(SceneSlotPresentation::Parked, self.deck_size.get());
    }

    /// Transitions a pooled scene `WKWebView` between `Active`, `Prewarming`, `WarmStandby`, and
    /// `Parked` inside an atomic `CATransaction` while keeping Rust interactivity/snapshot state
    /// in sync. Repeated calls with the identical presentation are an O(1) no-op (zero FFI/CATransaction).
    pub fn set_slot_presentation(&self, wv: &EmbeddedWkWebView, pres: SceneSlotPresentation) {
        if self.deck_ptr.is_null() || wv.webview.is_null() {
            return;
        }
        if wv.in_scene_deck.get() && wv.last_scene_presentation.get() == Some(pres) {
            return;
        }
        unsafe {
            fabushi_scene_deck_set_slot_presentation(
                self.deck_ptr,
                wv.webview as *mut c_void,
                scene_slot_presentation_role_code(pres),
            );
        }
        wv.in_scene_deck.set(true);
        wv.sync_rust_state_for_deck_role(pres, self.deck_size.get());
    }

    /// Warms `FabushiSceneDeckView`'s off-thread `NSCache` of decoded `CGImageRef`s ahead of swipe.
    pub fn predecode_poster(&self, poster_bytes: &[u8]) {
        if self.deck_ptr.is_null() || poster_bytes.is_empty() {
            return;
        }
        unsafe {
            fabushi_scene_deck_predecode_poster(
                self.deck_ptr,
                poster_bytes.as_ptr(),
                poster_bytes.len(),
            );
        }
    }

    /// Applies 1:1 rubber-banded interactive finger drag translation to the active deck layer.
    pub fn set_interactive_drag(&self, active: Option<&EmbeddedWkWebView>, offset_y: f64) {
        if self.deck_ptr.is_null() {
            return;
        }
        let active_ptr = active
            .filter(|w| !w.webview.is_null())
            .map_or(ptr::null_mut(), |w| w.webview as *mut c_void);
        unsafe {
            fabushi_scene_deck_set_interactive_drag(self.deck_ptr, active_ptr, offset_y);
        }
    }

    /// Configures the native opaque `coverLayer` (z = 10) for cold-boot poster or loading card
    /// display, or hides it immediately when `visible == false`.
    pub fn set_cover_state(
        &self,
        poster_jpeg: Option<&[u8]>,
        title: Option<&str>,
        subtitle: Option<&str>,
        visible: bool,
    ) {
        if self.deck_ptr.is_null() {
            return;
        }
        let (poster_ptr, poster_len) = match poster_jpeg.filter(|b| !b.is_empty()) {
            Some(bytes) => (bytes.as_ptr(), bytes.len()),
            None => (ptr::null(), 0),
        };
        let title_c = sanitize_opt_c_string(title);
        let subtitle_c = sanitize_opt_c_string(subtitle);
        let title_ptr = title_c.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let subtitle_ptr = subtitle_c.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        unsafe {
            fabushi_scene_deck_set_cover_state(
                self.deck_ptr,
                poster_ptr,
                poster_len,
                title_ptr,
                subtitle_ptr,
                if visible { 1 } else { 0 },
            );
        }
    }

    /// Smoothly crossfades the native opaque `coverLayer` (`opacity 1 -> 0`) on WindowServer GPU
    /// to reveal the live `Active` WebGL `WKWebView` underneath with zero GPUI redraws.
    pub fn reveal_active_crossfade(&self, duration_ms: u32) {
        if self.deck_ptr.is_null() {
            return;
        }
        unsafe {
            fabushi_scene_deck_reveal_active_crossfade(self.deck_ptr, duration_ms);
        }
    }

    /// Executes a velocity-seeded hardware 120Hz WindowServer `CASpringAnimation` vertical slide
    /// swap at true `settlingDuration`, returning the exact CoreAnimation settle time in ms.
    #[allow(clippy::too_many_arguments)]
    pub fn animate_swipe_with_velocity(
        &self,
        outgoing: Option<&EmbeddedWkWebView>,
        incoming: Option<&EmbeddedWkWebView>,
        direction: i8,
        incoming_poster_jpeg: Option<&[u8]>,
        fallback_title: Option<&str>,
        fallback_subtitle: Option<&str>,
        duration_ms: u32,
        initial_velocity_pt_per_s: f64,
        start_drag_offset_y: f64,
    ) -> u32 {
        if self.deck_ptr.is_null() {
            return 0;
        }
        let out_ptr = outgoing
            .filter(|w| !w.webview.is_null())
            .map_or(ptr::null_mut(), |w| w.webview as *mut c_void);
        let in_ptr = incoming
            .filter(|w| !w.webview.is_null())
            .map_or(ptr::null_mut(), |w| w.webview as *mut c_void);

        let deck_size = self.deck_size.get();
        if let Some(out_wv) = outgoing.filter(|w| !w.webview.is_null()) {
            // Immediately mute and disable hit-testing/focus on the outgoing view while
            // WindowServer glides its backing layer off-screen and parks it on completion.
            out_wv.sync_rust_state_for_deck_role(SceneSlotPresentation::Parked, deck_size);
            // ObjC animates `out_wv` off-screen asynchronously; clear cached presentation so any
            // mid-flight occlusion/recycle/reclaim NEVER skips `fabushi_scene_deck_set_slot_presentation`.
            out_wv.last_scene_presentation.set(None);
        }
        if let Some(in_wv) = incoming.filter(|w| !w.webview.is_null()) {
            in_wv.sync_rust_state_for_deck_role(SceneSlotPresentation::Active, deck_size);
            in_wv.last_scene_presentation.set(None);
        }

        let (poster_ptr, poster_len) = match incoming_poster_jpeg.filter(|b| !b.is_empty()) {
            Some(bytes) => (bytes.as_ptr(), bytes.len()),
            None => (ptr::null(), 0),
        };
        let title_c = sanitize_opt_c_string(fallback_title);
        let subtitle_c = sanitize_opt_c_string(fallback_subtitle);
        let title_ptr = title_c.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let subtitle_ptr = subtitle_c.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let effective_duration_ms = if duration_ms == 0 {
            Self::DEFAULT_SWIPE_DURATION_MS
        } else {
            duration_ms
        };

        unsafe {
            fabushi_scene_deck_animate_swipe_with_velocity(
                self.deck_ptr,
                out_ptr,
                in_ptr,
                i32::from(direction),
                poster_ptr,
                poster_len,
                title_ptr,
                subtitle_ptr,
                effective_duration_ms,
                initial_velocity_pt_per_s,
                start_drag_offset_y,
            )
        }
    }

    /// Executes a hardware 120Hz WindowServer `CASpringAnimation` vertical slide swap between
    /// `outgoing` and `incoming` (live warm `WKWebView` or cold poster/loading `coverLayer`).
    #[allow(clippy::too_many_arguments)]
    pub fn animate_swipe(
        &self,
        outgoing: Option<&EmbeddedWkWebView>,
        incoming: Option<&EmbeddedWkWebView>,
        direction: i8,
        incoming_poster_jpeg: Option<&[u8]>,
        fallback_title: Option<&str>,
        fallback_subtitle: Option<&str>,
        duration_ms: u32,
    ) {
        let _ = self.animate_swipe_with_velocity(
            outgoing,
            incoming,
            direction,
            incoming_poster_jpeg,
            fallback_title,
            fallback_subtitle,
            duration_ms,
            0.0,
            0.0,
        );
    }

    /// Detaches and releases the native `FabushiSceneDeckView` safely (idempotent).
    pub fn destroy(&mut self) {
        if !self.deck_ptr.is_null() {
            let ptr = self.deck_ptr;
            self.deck_ptr = ptr::null_mut();
            self.parent_ns_view = ptr::null_mut();
            self.deck_size.set(None);
            unsafe {
                fabushi_scene_deck_destroy(ptr);
            }
        }
    }
}

impl Drop for MacSceneDeck {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// Backward-compatible Mini App wrapper preserving the exact `MacOsWkWebView` public API.
pub struct MacOsWkWebView {
    inner: EmbeddedWkWebView,
    legacy_loaded_url: String,
}

impl MacOsWkWebView {
    /// Returns `true` when running inside headless/offline tests where native AppKit child views must not be attached.
    pub fn is_headless_or_offline_test_env() -> bool {
        is_headless_or_offline_test_env()
    }

    /// Attaches a child `WKWebView` to `window`'s native `NSView` when running in a live macOS desktop window.
    /// Returns `(handle, wakeup_receiver)` or `None` under headless/offline test environments.
    pub fn attach(window: &Window) -> Option<(Self, UnboundedReceiver<()>)> {
        Self::attach_for_profile(window, None)
    }

    /// Attaches a child `WKWebView` isolated to an explicit account/bot `profile_id` data store.
    pub fn attach_for_profile(
        window: &Window,
        profile_id: Option<&str>,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        let cfg = match profile_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(pid) => WkWebViewConfig::miniapp_for_profile(pid),
            None => WkWebViewConfig::miniapp_default(),
        };
        Self::attach_with_config(window, cfg)
    }

    /// Attaches a child `WKWebView` using an explicit [`WkWebViewConfig`] (used for isolated
    /// standalone `hostedUrl` websites with zero JS bridge injection and origin allowlists).
    pub fn attach_with_config(
        window: &Window,
        cfg: WkWebViewConfig,
    ) -> Option<(Self, UnboundedReceiver<()>)> {
        let (inner, rx) = EmbeddedWkWebView::attach_with_config(window, cfg)?;
        Some((
            Self {
                inner,
                legacy_loaded_url: String::new(),
            },
            rx,
        ))
    }

    pub fn matches_window(&self, window: &Window) -> bool {
        self.inner.matches_window(window)
    }

    pub fn has_telegram_bridge(&self) -> bool {
        self.inner.has_telegram_bridge()
    }

    pub fn has_fabushi_host_bridge(&self) -> bool {
        self.inner.has_fabushi_host_bridge()
    }

    pub fn is_hosted_url_isolated(&self) -> bool {
        self.inner.is_hosted_url_isolated()
    }

    pub fn profile_id(&self) -> Option<&str> {
        self.inner.profile_id()
    }

    pub fn load_url(&mut self, url: &str) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.legacy_loaded_url == trimmed {
            return true;
        }
        if self.inner.load_url(trimmed) {
            self.legacy_loaded_url = trimmed.to_string();
            true
        } else {
            false
        }
    }

    pub fn force_load_url(&mut self, url: &str) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.legacy_loaded_url.clear();
        if self.inner.force_load_url(trimmed) {
            self.legacy_loaded_url = trimmed.to_string();
            true
        } else {
            false
        }
    }

    pub fn loaded_url(&self) -> &str {
        &self.legacy_loaded_url
    }

    pub fn reload(&mut self) {
        self.inner.reload();
    }

    /// Forces a cache-bypassing reload of `url` (handling both initial provisional load failures
    /// where `WKWebView.URL` is `nil` and same-document `#tgWebAppData` fragment refreshes).
    pub fn reload_or_load_url(&mut self, url: &str) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            self.inner.reload();
            return true;
        }
        if self.inner.load_url_force(trimmed) {
            self.legacy_loaded_url = trimmed.to_string();
            true
        } else {
            false
        }
    }

    pub fn is_hidden(&self) -> bool {
        self.inner.is_hidden()
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        self.inner.set_hidden(hidden);
    }

    pub fn set_allow_first_responder(&mut self, allow: bool) {
        self.inner.set_allow_first_responder(allow);
    }

    pub fn set_auto_claim_on_click(&self, enabled: bool) {
        self.inner.set_auto_claim_on_click(enabled);
    }

    pub fn claim_first_responder(&self) {
        self.inner.claim_first_responder();
    }

    pub fn has_pending_became_first_responder(&self) -> bool {
        self.inner.has_pending_became_first_responder()
    }

    pub fn take_became_first_responder(&self) -> bool {
        self.inner.take_became_first_responder()
    }

    pub fn clear_became_first_responder(&self) {
        self.inner.clear_became_first_responder();
    }

    pub fn yield_keyboard_focus_to_host(&mut self, reason: &str) -> bool {
        self.inner.yield_keyboard_focus_to_host(reason)
    }

    pub fn notify_host_focus_changed(&mut self, focused: bool, reason: &str) {
        self.inner.notify_host_focus_changed(focused, reason);
    }

    pub fn dispatch_host_visibility_state(
        &self,
        visible: bool,
        focused: bool,
        window_active: bool,
        occluded: bool,
        power_mode: &str,
    ) {
        self.inner.dispatch_host_visibility_state(
            visible,
            focused,
            window_active,
            occluded,
            power_mode,
        );
    }

    pub fn set_media_suspended(&self, suspended: bool) {
        self.inner.set_media_suspended(suspended);
    }

    pub fn set_media_playback_suspended(&mut self, suspended: bool) {
        self.inner.set_media_playback_suspended(suspended);
    }

    pub fn restore_parent_first_responder(&self) {
        self.inner.restore_parent_first_responder();
    }

    /// Parks the WebView cleanly hidden and media-suspended during Floating PiP mode so
    /// macOS WebKit throttles idle timers/rAF to 0% CPU/GPU while keeping `evaluateJavaScript:`
    /// available for on-demand WebMCP calls.
    pub fn park_for_pip(&mut self) {
        self.inner.park_for_pip();
    }

    /// Synchronizes child `WKWebView` frame and visibility against GPUI canvas `bounds` (top-left origin).
    pub fn sync_bounds(&mut self, bounds: Bounds<Pixels>, visible: bool) {
        self.inner.sync_bounds(bounds, visible);
    }

    pub fn set_drag_passthrough(&self, passthrough: bool) {
        self.inner.set_drag_passthrough(passthrough);
    }

    pub fn set_popover_passthrough(&self, passthrough: bool) {
        self.inner.set_popover_passthrough(passthrough);
    }

    pub fn request_bgra_snapshot(&self) -> bool {
        self.inner.request_bgra_snapshot()
    }

    pub fn take_pending_bgra_snapshot(&self) -> Option<WkWebViewBgraSnapshot> {
        self.inner.take_pending_bgra_snapshot()
    }

    pub fn bring_to_front(&self) {
        self.inner.bring_to_front();
    }

    pub fn backend(&self) -> Arc<dyn BrowserSessionBackend> {
        self.inner.backend()
    }

    pub fn set_page_zoom(&mut self, zoom: f64) {
        self.inner.set_page_zoom(zoom);
    }

    /// Dispatches a Telegram Mini App event back into the loaded `WKWebView`.
    pub fn dispatch_telegram_event(&self, event_type: &str, event_data_json: &str) {
        self.inner
            .dispatch_telegram_event(event_type, event_data_json);
    }

    /// Safely delivers a `fabushi.host.v1` JSON-RPC response string back into the `WKWebView`.
    pub fn dispatch_fabushi_host_response(&self, response_json: &str) {
        self.inner.dispatch_fabushi_host_response(response_json);
    }

    /// Safely emits a `fabushi.host.v1` host event into the `WKWebView`.
    pub fn dispatch_fabushi_host_event(&self, event: &str, payload: &Value) {
        self.inner.dispatch_fabushi_host_event(event, payload);
    }

    pub fn evaluate_js(&self, js: &str) {
        self.inner.evaluate_js(js);
    }

    /// Pre-arms the next `WKUIDelegate::runOpenPanel` callback with host-verified local file paths
    /// so WebMCP `page_upload_file` and unlimited-size file flows inject genuine disk-backed `File`
    /// objects without opening a modal OS file chooser sheet.
    pub fn arm_next_file_chooser_paths(&self, paths: Vec<PathBuf>) {
        self.inner.arm_next_file_chooser_paths(paths);
    }

    /// Configures or clears the direct off-GPUI pure-data `.fapp` RPC fast-path binding.
    pub fn configure_fapp_fast_path(
        &self,
        binding: Option<(Arc<super::fapp_host::DesktopFappHost>, String, u64)>,
    ) {
        self.inner.configure_fapp_fast_path(binding);
    }

    /// Drains any pure-data fast-path `.fapp` outcomes that unexpectedly produced host-shell actions.
    pub fn drain_deferred_fapp_outcomes(
        &self,
    ) -> Vec<(String, u64, super::fapp_host::FappRpcDispatchOutcome)> {
        self.inner.drain_deferred_fapp_outcomes()
    }

    /// Drains all `WkWebViewEvent` entries (including `BridgeMessage` and `NavigationFailed`).
    pub fn drain_miniapp_events(&self) -> Vec<WkWebViewEvent> {
        self.inner.drain_webview_events()
    }

    pub fn drain_events(&self) -> Vec<(String, String)> {
        self.inner
            .drain_webview_events()
            .into_iter()
            .filter_map(|ev| match ev {
                WkWebViewEvent::BridgeMessage {
                    event_type,
                    event_data,
                } => Some((event_type, event_data)),
                WkWebViewEvent::FabushiHostRpc { request_json } => {
                    Some(("__fabushi_host_rpc".to_string(), request_json))
                }
                WkWebViewEvent::FabushiAppCrashed { reason, .. } => {
                    Some(("__fabushi_app_crashed".to_string(), reason))
                }
                _ => None,
            })
            .collect()
    }

    pub fn destroy(&mut self) {
        self.inner.destroy();
        self.legacy_loaded_url.clear();
    }
}

struct TelemetryRecorder {
    backend: BrowserBackendKind,
    total_operations: u64,
    failed_operations: u64,
    total_duration_ms: u64,
    max_duration_ms: u64,
    recent_steps: VecDeque<StepTimingMetric>,
}

impl TelemetryRecorder {
    fn new(backend: BrowserBackendKind) -> Self {
        Self {
            backend,
            total_operations: 0,
            failed_operations: 0,
            total_duration_ms: 0,
            max_duration_ms: 0,
            recent_steps: VecDeque::with_capacity(MAX_RECENT_STEP_METRICS),
        }
    }

    fn record(&mut self, mut metric: StepTimingMetric) {
        if metric.backend.is_none() {
            metric.backend = Some(self.backend);
        }
        if metric.timestamp_ms == 0 {
            metric.timestamp_ms = Utc::now().timestamp_millis();
        }
        self.total_operations = self.total_operations.saturating_add(1);
        if !metric.success {
            self.failed_operations = self.failed_operations.saturating_add(1);
        }
        self.total_duration_ms = self.total_duration_ms.saturating_add(metric.duration_ms);
        self.max_duration_ms = self.max_duration_ms.max(metric.duration_ms);
        if self.recent_steps.len() >= MAX_RECENT_STEP_METRICS {
            self.recent_steps.pop_front();
        }
        self.recent_steps.push_back(metric);
    }

    fn snapshot(&self) -> BrowserPerformanceMetrics {
        let avg_duration_ms = if self.total_operations > 0 {
            self.total_duration_ms / self.total_operations
        } else {
            0
        };
        let p95_duration_ms = if self.recent_steps.is_empty() {
            0
        } else {
            let mut sorted: Vec<u64> = self.recent_steps.iter().map(|s| s.duration_ms).collect();
            sorted.sort_unstable();
            let idx = ((sorted.len() as f64) * 0.95).ceil() as usize;
            let clamped = idx.saturating_sub(1).min(sorted.len() - 1);
            sorted[clamped]
        };
        BrowserPerformanceMetrics {
            backend: Some(self.backend),
            total_operations: self.total_operations,
            failed_operations: self.failed_operations,
            total_duration_ms: self.total_duration_ms,
            avg_duration_ms,
            max_duration_ms: self.max_duration_ms,
            p95_duration_ms,
            recent_steps: self.recent_steps.iter().cloned().collect(),
        }
    }
}

/// Thread-safe `BrowserSessionBackend` bridge driving an attached [`EmbeddedWkWebView`] on macOS.
pub struct WkWebViewBackend {
    shared: Arc<SharedWebViewState>,
    telemetry: Arc<Mutex<TelemetryRecorder>>,
    origin_policy: RwLock<Option<browser_policy::OriginPolicyConfig>>,
    session_allowed_origins: RwLock<Vec<String>>,
}

impl WkWebViewBackend {
    pub fn from_shared(shared: Arc<SharedWebViewState>) -> Self {
        Self {
            shared,
            telemetry: Arc::new(Mutex::new(TelemetryRecorder::new(
                BrowserBackendKind::WkWebView,
            ))),
            origin_policy: RwLock::new(None),
            session_allowed_origins: RwLock::new(Vec::new()),
        }
    }

    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::Acquire)
    }

    pub async fn heal_poisoned_cookies(&self) -> Result<usize, BotBrowserError> {
        heal_poisoned_cookies_with_shared(&self.shared).await
    }

    fn enforce_origin_policy(&self, url: &str) -> Result<(), BotBrowserError> {
        let allow_file = self.shared.allow_file_urls.load(Ordering::Acquire);
        let policy = self.origin_policy.read().clone();
        let allows = self.session_allowed_origins.read().clone();
        evaluate_wk_backend_origin_policy(url, allow_file, policy.as_ref(), &allows)
    }

    async fn reset_to_blank_best_effort(&self) {
        if !self.shared.alive.load(Ordering::Acquire) {
            return;
        }
        let id = self.shared.id;
        let shared_clone = Arc::clone(&self.shared);
        let (tx, rx) = oneshot::channel::<()>();
        run_on_main_thread(move || {
            if shared_clone.alive.load(Ordering::Acquire) {
                WEBVIEW_REGISTRY.with(|reg| {
                    let map = reg.borrow();
                    if let Some(handles) = map.get(&id) {
                        if !handles.webview.is_null() {
                            unsafe {
                                let _: () = msg_send![handles.webview, stopLoading];
                                let ns_str = alloc_nsstring("about:blank");
                                let ns_url: *mut Object =
                                    msg_send![class!(NSURL), URLWithString: ns_str];
                                let _: () = msg_send![ns_str, release];
                                if !ns_url.is_null() {
                                    let req: *mut Object =
                                        msg_send![class!(NSURLRequest), requestWithURL: ns_url];
                                    if !req.is_null() {
                                        let _: *mut Object =
                                            msg_send![handles.webview, loadRequest: req];
                                    }
                                }
                            }
                        }
                    }
                });
            }
            let _ = tx.send(());
        });
        let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
    }

    fn record_op(
        &self,
        operation: &str,
        label: impl Into<String>,
        started: Instant,
        success: bool,
        detail: Option<String>,
    ) -> u64 {
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Ok(mut guard) = self.telemetry.lock() {
            guard.record(StepTimingMetric {
                step_index: None,
                operation: operation.to_string(),
                label: label.into(),
                backend: Some(BrowserBackendKind::WkWebView),
                duration_ms,
                success,
                timestamp_ms: Utc::now().timestamp_millis(),
                detail,
            });
        }
        duration_ms
    }

    fn ensure_alive(&self) -> Result<(), BotBrowserError> {
        if self.shared.alive.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(BotBrowserError::Cdp("WKWebView session is closed".to_string()))
        }
    }

    async fn resolve_locator_internal(
        &self,
        locator: &SemanticLocator,
        scroll_into_view: bool,
        focus: bool,
    ) -> Result<ResolvedWkLocator, BotBrowserError> {
        if locator.is_empty() {
            return Err(BotBrowserError::LocatorNotFound(
                "empty semantic locator".to_string(),
            ));
        }
        let script = build_wk_resolve_locator_js(locator, scroll_into_view, focus)?;
        let val = self.eval_js(&script).await?;
        let resolved: ResolvedWkLocator = parse_wk_json_value(val, "resolve_locator")?;
        if !resolved.found {
            return Err(BotBrowserError::LocatorNotFound(locator.display_label()));
        }
        Ok(resolved)
    }
}

#[derive(Deserialize)]
struct ResolvedWkLocator {
    #[serde(default)]
    found: bool,
    #[serde(default)]
    strategy: Option<String>,
    #[serde(default)]
    is_sensitive: bool,
    #[serde(default)]
    selector: Option<String>,
    #[serde(default)]
    center_x: Option<f64>,
    #[serde(default)]
    center_y: Option<f64>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    acted: bool,
    #[serde(default)]
    refused_sensitive: bool,
    #[serde(default)]
    refused_disabled: bool,
    #[serde(default)]
    refused_readonly: bool,
    #[serde(default)]
    visible: bool,
}

#[derive(Deserialize)]
struct RawWkDomNode {
    ref_id: String,
    tag: String,
    #[serde(default)]
    input_type: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    aria_label: Option<String>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    test_id: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    autocomplete: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    is_password: bool,
    selector: String,
    #[serde(default)]
    frame_origin: Option<String>,
    #[serde(default)]
    rect: Option<ElementRect>,
    #[serde(default)]
    in_overlay: bool,
    #[serde(default)]
    in_viewport: bool,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    readonly: bool,
    #[serde(default)]
    expanded: Option<bool>,
    #[serde(default)]
    selected: Option<bool>,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    stable_locator: Option<String>,
}

#[derive(Deserialize)]
struct RawWkSnapshot {
    #[serde(default)]
    url: String,
    #[serde(default)]
    origin: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    text_excerpt: String,
    #[serde(default)]
    interactive_elements: Vec<RawWkDomNode>,
    #[serde(default)]
    redacted_field_count: usize,
    #[serde(default)]
    viewport: Option<ViewportMetrics>,
    #[serde(default)]
    transient_events: Vec<BrowserTransientEvent>,
    #[serde(default)]
    inline_errors: Vec<String>,
    #[serde(default)]
    active_dialog: Option<String>,
    #[serde(default)]
    observer_seq: u64,
    #[serde(default)]
    snapshot_rev: u64,
    #[serde(default)]
    scroll_y: Option<f64>,
    #[serde(default)]
    page_height: Option<f64>,
    #[serde(default)]
    media_elements: Vec<BrowserMediaElementInfo>,
}

fn parse_wk_json_value<T: for<'de> Deserialize<'de>>(
    val: Value,
    op_name: &str,
) -> Result<T, BotBrowserError> {
    if let Some(s) = val.as_str() {
        serde_json::from_str::<T>(s)
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: invalid JSON payload: {e}")))
    } else {
        serde_json::from_value::<T>(val)
            .map_err(|e| BotBrowserError::Cdp(format!("{op_name}: unexpected result shape: {e}")))
    }
}

fn is_sensitive_wk_node(node: &RawWkDomNode) -> bool {
    if node.is_password {
        return true;
    }
    if node
        .input_type
        .as_deref()
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
    {
        return true;
    }
    [
        node.autocomplete.as_deref(),
        node.name.as_deref(),
        node.id.as_deref(),
        node.aria_label.as_deref(),
        node.placeholder.as_deref(),
        node.test_id.as_deref(),
        node.role.as_deref(),
        Some(node.selector.as_str()),
    ]
    .into_iter()
    .flatten()
    .any(has_sensitive_marker_text)
}

fn sanitize_wk_snapshot(
    raw: RawWkSnapshot,
    recent_downloads: Vec<BrowserDownloadedFile>,
) -> BrowserSnapshot {
    let mut redacted_count = 0usize;
    let mut elements = Vec::with_capacity(raw.interactive_elements.len());
    let mut text_excerpt = raw.text_excerpt;
    let mut transient_events = raw.transient_events;
    let mut inline_errors = raw.inline_errors;

    for node in raw.interactive_elements {
        let sensitive = is_sensitive_wk_node(&node);
        if sensitive {
            let trimmed_text = node.text.trim();
            if trimmed_text.len() >= 4 && trimmed_text != "[REDACTED]" {
                text_excerpt = text_excerpt.replace(trimmed_text, "[REDACTED]");
                for ev in &mut transient_events {
                    if ev.text.contains(trimmed_text) {
                        ev.text = ev.text.replace(trimmed_text, "[REDACTED]");
                    }
                }
                for err in &mut inline_errors {
                    if err.contains(trimmed_text) {
                        *err = err.replace(trimmed_text, "[REDACTED]");
                    }
                }
            }
            if let Some(raw_val) = node.value.as_deref().map(str::trim) {
                if raw_val.len() >= 4 && raw_val != "[REDACTED]" {
                    text_excerpt = text_excerpt.replace(raw_val, "[REDACTED]");
                    for ev in &mut transient_events {
                        if ev.text.contains(raw_val) {
                            ev.text = ev.text.replace(raw_val, "[REDACTED]");
                        }
                    }
                    for err in &mut inline_errors {
                        if err.contains(raw_val) {
                            *err = err.replace(raw_val, "[REDACTED]");
                        }
                    }
                }
            }
        }
        let value = if sensitive {
            redacted_count += 1;
            Some("[REDACTED]".to_string())
        } else {
            node.value
        };
        let text = if sensitive {
            "[REDACTED]".to_string()
        } else {
            node.text
        };
        elements.push(DomNodeSnapshot {
            ref_id: node.ref_id,
            tag: node.tag,
            input_type: node.input_type,
            name: node.name,
            id: node.id,
            aria_label: node.aria_label,
            placeholder: node.placeholder,
            test_id: node.test_id,
            role: node.role,
            text,
            value,
            is_password: sensitive,
            selector: node.selector,
            frame_origin: node.frame_origin,
            rect: node.rect,
            in_overlay: node.in_overlay,
            in_viewport: node.in_viewport,
            disabled: node.disabled,
            readonly: node.readonly,
            expanded: node.expanded,
            selected: node.selected,
            options: if sensitive { Vec::new() } else { node.options },
            stable_locator: if sensitive { None } else { node.stable_locator },
            ..Default::default()
        });
    }

    let origin = NormalizedOrigin::parse(&raw.origin)
        .or_else(|_| NormalizedOrigin::parse(&raw.url))
        .map(|o| o.as_str().to_string())
        .unwrap_or(raw.origin);

    BrowserSnapshot {
        url: raw.url,
        origin,
        title: raw.title,
        text_excerpt,
        interactive_elements: elements,
        redacted_field_count: redacted_count.max(raw.redacted_field_count),
        viewport: raw.viewport,
        recent_downloads,
        transient_events,
        inline_errors,
        active_dialog: raw.active_dialog,
        observer_seq: raw.observer_seq,
        snapshot_rev: raw.snapshot_rev,
        media_elements: raw.media_elements,
        unsupported_video: None,
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum WkLocatorAction<'a> {
    Resolve,
    Click,
    Hover,
    Fill {
        value: &'a str,
        allow_sensitive: bool,
    },
}

pub fn build_wk_locator_action_js(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
    action: WkLocatorAction<'_>,
) -> Result<String, BotBrowserError> {
    let (action_kind, fill_val, allow_sensitive) = match action {
        WkLocatorAction::Resolve => ("resolve", None, false),
        WkLocatorAction::Click => ("click", None, false),
        WkLocatorAction::Hover => ("hover", None, false),
        WkLocatorAction::Fill {
            value,
            allow_sensitive,
        } => ("fill", Some(value), allow_sensitive),
    };
    build_wk_locator_action_js_core(
        locator,
        scroll_into_view,
        focus,
        action_kind,
        fill_val,
        allow_sensitive,
    )
}

pub fn build_wk_resolve_locator_js(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
) -> Result<String, BotBrowserError> {
    build_wk_locator_action_js(locator, scroll_into_view, focus, WkLocatorAction::Resolve)
}

pub const WK_CAPTURE_SNAPSHOT_JS: &str = r####"(() => {
  const root = document.body || document.documentElement;
  const pageUrl = String(window.location.href || "");
  const pageOrigin = String(window.location.origin || "");
  const title = String(document.title || "");

  function cssEscapeIdent(val) {
    try {
      if (window.CSS && typeof CSS.escape === "function") return CSS.escape(val);
    } catch (_) {}
    return String(val).replace(/[^a-zA-Z0-9_-]/g, "\\$&");
  }

  function isUniqueSelector(sel, el) {
    if (!sel || typeof document === "undefined" || !document.querySelectorAll) return false;
    try {
      const list = document.querySelectorAll(sel);
      return list.length === 1 && list[0] === el;
    } catch (_) {
      return false;
    }
  }

  function cssPath(el) {
    if (!el || el.nodeType !== 1) return "";
    if (el.id) {
      const idSel = "#" + cssEscapeIdent(el.id);
      if (isUniqueSelector(idSel, el)) return idSel;
    }
    const tid = el.getAttribute("data-testid");
    if (tid) {
      const tidSel = '[data-testid="' + String(tid).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(tidSel, el)) return tidSel;
    }
    const tag = (el.tagName || "div").toLowerCase();
    const nm = el.getAttribute("name");
    if (nm) {
      const nmSel = tag + '[name="' + String(nm).replace(/\\/g, "\\\\").replace(/"/g, '\\"') + '"]';
      if (isUniqueSelector(nmSel, el)) return nmSel;
    }
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && parts.length < 16) {
      const t = (cur.tagName || "div").toLowerCase();
      if (cur !== el && cur.id) {
        const ancIdSel = "#" + cssEscapeIdent(cur.id);
        if (isUniqueSelector(ancIdSel, cur)) {
          parts.unshift(ancIdSel);
          const joinedWithId = parts.join(" > ");
          if (isUniqueSelector(joinedWithId, el)) return joinedWithId;
          break;
        }
      }
      let idx = 1;
      let sib = cur.previousElementSibling;
      while (sib) {
        if (sib.tagName === cur.tagName) idx++;
        sib = sib.previousElementSibling;
      }
      parts.unshift(t + ":nth-of-type(" + idx + ")");
      const candidate = parts.join(" > ");
      if (isUniqueSelector(candidate, el)) return candidate;
      if (t === "html") break;
      cur = cur.parentElement;
    }
    return parts.join(" > ");
  }

  function hasSensitiveMarker(raw) {
    if (!raw) return false;
    const spaced = String(raw)
      .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, " ")
      .trim();
    if (!spaced) return false;
    const compact = spaced.replace(/\s+/g, "");
    const spacedMarkers = [
      "password", "passwd", "passcode", "one time code", "totp",
      "secret", "api key", "private key", "secret key",
      "access token", "auth token", "session id",
      "authorization", "credential", "mnemonic", "ct0"
    ];
    for (const m of spacedMarkers) {
      if (spaced.includes(m)) return true;
    }
    const compactMarkers = [
      "apikey", "privatekey", "secretkey", "accesstoken",
      "authtoken", "sessionid", "onetimecode"
    ];
    for (const m of compactMarkers) {
      if (compact.includes(m)) return true;
    }
    const tokens = spaced.split(" ");
    for (const tok of tokens) {
      if (tok === "pwd" || tok === "otp" || tok === "token" || tok === "pin" || tok === "cookie" || tok === "seed" || tok === "ct0") {
        return true;
      }
    }
    return false;
  }

  function isSensitiveField(el) {
    if (!el || el.nodeType !== 1) return false;
    const getAttr = (node, attr) =>
      node && typeof node.getAttribute === "function" ? node.getAttribute(attr) : null;
    const inputType = String(getAttr(el, "type") || el.type || "").toLowerCase();
    if (inputType === "password") return true;
    const ac = String(getAttr(el, "autocomplete") || "").toLowerCase();
    if (ac.includes("password") || ac === "one-time-code") return true;
    const ownAttrs = [
      ac,
      getAttr(el, "name"),
      getAttr(el, "id"),
      getAttr(el, "aria-label"),
      getAttr(el, "placeholder"),
      getAttr(el, "data-testid"),
      getAttr(el, "role")
    ];
    for (const a of ownAttrs) {
      if (hasSensitiveMarker(a)) return true;
    }
    const eid = getAttr(el, "id");
    if (eid && typeof document !== "undefined" && document.querySelectorAll) {
      const labels = document.querySelectorAll("label[for]");
      for (const lbl of labels) {
        if (lbl.getAttribute("for") === eid) {
          const ltxt = lbl.innerText || lbl.textContent || getAttr(lbl, "aria-label");
          if (hasSensitiveMarker(ltxt)) return true;
        }
      }
    }
    const labelledBy = getAttr(el, "aria-labelledby");
    if (labelledBy && typeof document !== "undefined" && document.getElementById) {
      for (const refId of String(labelledBy).trim().split(/\s+/)) {
        if (!refId) continue;
        const refEl = document.getElementById(refId);
        if (refEl) {
          const rtxt = refEl.innerText || refEl.textContent || getAttr(refEl, "aria-label");
          if (hasSensitiveMarker(rtxt)) return true;
        }
      }
    }
    let anc = el.parentElement;
    let depth = 0;
    while (anc && anc.nodeType === 1 && depth < 6) {
      const ancTag = String(anc.tagName || "").toLowerCase();
      if (ancTag === "body" || ancTag === "html") break;
      const ancAttrs = [
        getAttr(anc, "data-testid"),
        getAttr(anc, "aria-label"),
        getAttr(anc, "id"),
        getAttr(anc, "name"),
        getAttr(anc, "role")
      ];
      for (const a of ancAttrs) {
        if (hasSensitiveMarker(a)) return true;
      }
      if (ancTag === "label") {
        const wrapTxt = anc.innerText || anc.textContent;
        if (hasSensitiveMarker(wrapTxt)) return true;
      }
      anc = anc.parentElement;
      depth++;
    }
    return false;
  }

  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);
  const dpr = Number(window.devicePixelRatio || 1);
  const CONTAINER_ROLES = new Set([
    "menu", "menubar", "listbox", "dialog", "alertdialog", "region", "group", "list",
    "navigation", "main", "tabpanel", "toolbar", "tree", "grid", "table", "application",
    "presentation", "none", "form", "document", "banner", "contentinfo", "complementary",
    "feed", "directory", "status", "log", "marquee", "timer", "note", "article", "section",
    "rowgroup", "row"
  ]);
  const ACTIONABLE_ROLES = new Set([
    "button", "link", "menuitem", "menuitemradio", "menuitemcheckbox", "option", "tab",
    "textbox", "searchbox", "combobox", "checkbox", "radio", "switch", "treeitem",
    "slider", "spinbutton"
  ]);

  function isDecorativeIconNode(node) {
    if (!node || node.nodeType !== 1) return false;
    const tag = String(node.tagName || "").toLowerCase();
    if (tag === "mat-icon" || tag === "svg" || tag === "script" || tag === "style" || tag === "noscript" || tag === "template") {
      return true;
    }
    if (node.hidden || (typeof node.getAttribute === "function" && node.getAttribute("aria-hidden") === "true")) {
      return true;
    }
    const cls = typeof node.className === "string" ? node.className : "";
    if (cls && /(?:^|\s)(?:material-icons|material-symbols(?:-outlined|-rounded|-sharp)?|mat-icon|google-symbols|fa-[a-z0-9-]+)(?:\s|$)/.test(cls)) {
      return true;
    }
    return false;
  }

  function cleanElementText(el) {
    if (!el || el.nodeType !== 1) return "";
    const parts = [];
    const stack = [el];
    let guard = 0;
    while (stack.length > 0 && guard < 256) {
      guard++;
      const cur = stack.pop();
      if (!cur) continue;
      if (cur.nodeType === 3) {
        const s = String(cur.nodeValue || "").replace(/\s+/g, " ").trim();
        if (s) parts.push(s);
        continue;
      }
      if (cur.nodeType !== 1) continue;
      if (cur !== el && isDecorativeIconNode(cur)) continue;
      if (cur.shadowRoot && cur.shadowRoot.childNodes) {
        for (let i = cur.shadowRoot.childNodes.length - 1; i >= 0; i--) {
          stack.push(cur.shadowRoot.childNodes[i]);
        }
      }
      if (cur.childNodes) {
        for (let i = cur.childNodes.length - 1; i >= 0; i--) {
          stack.push(cur.childNodes[i]);
        }
      }
    }
    const joined = parts.join(" ").replace(/\s+/g, " ").trim();
    if (joined) return joined;
    return String(
      el.getAttribute("aria-label") ||
      el.getAttribute("title") ||
      el.getAttribute("placeholder") ||
      el.getAttribute("alt") ||
      ""
    ).replace(/\s+/g, " ").trim();
  }

  function isElementVisible(el, rect) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const style = win.getComputedStyle(el);
      if (style && (style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse")) {
        return false;
      }
      if (style && style.opacity === "0") {
        const tag = String(el.tagName || "").toLowerCase();
        const role = String(el.getAttribute("role") || "").toLowerCase();
        const isHoverControl = (tag === "button" || tag === "a" || role === "button" || role === "menuitem")
          && Boolean(
            el.getAttribute("aria-label") ||
            el.getAttribute("title") ||
            el.hasAttribute("download") ||
            el.getAttribute("data-testid")
          );
        if (!isHoverControl) return false;
      }
    } catch (_) {}
    if (!rect || (rect.width <= 0 && rect.height <= 0)) return false;
    return true;
  }

  function isOpacityZero(el) {
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const st = win.getComputedStyle(el);
      return Boolean(st && st.opacity === "0");
    } catch (_) {
      return false;
    }
  }

  const OVERLAY_CONTAINER_MATCH =
    ".cdk-overlay-pane, .cdk-overlay-container, [data-radix-popper-content-wrapper], [data-floating-ui-portal], .MuiPopover-root, .MuiMenu-paper, .ant-dropdown, .ant-select-dropdown, .ant-popover, .ant-modal, .ant-drawer, .ant-picker-dropdown, .ant-cascader-menus, .el-select-dropdown, .el-autocomplete-suggestion, .el-cascader__dropdown, .el-dropdown-menu, .el-popper, .el-dialog, .el-message-box, .el-drawer, .el-picker-panel, .el-popover, .n-popover, .n-modal, .n-base-select-menu, .arco-select-popup, .arco-trigger-popup, .t-popup, .ivu-select-dropdown, .layui-layer, .v-overlay__content, .tippy-box, [popover]:popover-open";

  function isInActiveOverlay(el) {
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 14) {
      const role = String(cur.getAttribute("role") || "").toLowerCase();
      if (role === "menu" || role === "menubar" || role === "listbox" || role === "dialog" || role === "alertdialog") {
        return true;
      }
      if (cur.getAttribute("aria-modal") === "true") return true;
      const tag = String(cur.tagName || "").toLowerCase();
      if (tag === "dialog" && cur.hasAttribute("open")) return true;
      try {
        if (typeof cur.matches === "function" && cur.matches(OVERLAY_CONTAINER_MATCH)) {
          return true;
        }
      } catch (_) {}
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
      depth++;
    }
    return false;
  }

  const ENTERPRISE_ITEM_MATCH =
    ".el-select-dropdown__item, .el-dropdown-menu__item, .el-autocomplete-suggestion li, .el-cascader-node, .el-menu-item, .el-submenu__title, .el-sub-menu__title, .el-tabs__item, .el-radio, .el-checkbox, .el-switch, .el-tree-node__content, .el-date-table td.available, .ant-select-item-option, .ant-dropdown-menu-item, .ant-menu-item, .ant-tabs-tab, .ant-cascader-menu-item, .ant-tree-node-content-wrapper, .n-base-select-option, .arco-select-option, .t-select-option, .ivu-select-item";

  function isActionableCandidate(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const role = String(el.getAttribute("role") || "").toLowerCase();
    if (tag === "button" || tag === "input" || tag === "select" || tag === "textarea" || tag === "summary") {
      return !(tag === "input" && String(el.getAttribute("type") || "").toLowerCase() === "hidden");
    }
    if (tag === "a" && (el.hasAttribute("href") || el.getAttribute("role") || el.getAttribute("tabindex") !== null || el.hasAttribute("onclick"))) {
      return true;
    }
    const ce = el.getAttribute("contenteditable");
    if (ce !== null && ce !== "false") return true;
    if (ACTIONABLE_ROLES.has(role)) return true;
    try {
      if (typeof el.matches === "function" && el.matches(ENTERPRISE_ITEM_MATCH)) return true;
    } catch (_) {}
    if (role && CONTAINER_ROLES.has(role)) return false;
    if (el.hasAttribute("aria-haspopup") || el.hasAttribute("aria-expanded")) return true;
    if (el.hasAttribute("onclick") || el.hasAttribute("ng-click")) {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    const ti = el.getAttribute("tabindex");
    if (ti !== null && ti !== "-1") {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    if (el.hasAttribute("data-testid")) {
      const txt = cleanElementText(el);
      return txt.length > 0 && txt.length <= 200;
    }
    return false;
  }

  const INTERACTIVE_SELECTOR =
    'a, button, input, select, textarea, summary, [data-testid], [onclick], [ng-click], [role="button"], [role="link"], [role="textbox"], [role="searchbox"], [role="tab"], [role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="option"], [role="checkbox"], [role="radio"], [role="switch"], [role="combobox"], [role="treeitem"], [role="slider"], [role="spinbutton"], [aria-haspopup], [aria-expanded], [tabindex]:not([tabindex="-1"]), [contenteditable]:not([contenteditable="false"]), ' + ENTERPRISE_ITEM_MATCH;

  const seen = new Set();
  const collected = [];
  const seenMedia = new Set();
  const media_elements = [];
  let orderCounter = 0;

  function pushCollected(el, ox, oy, forcedInOv) {
    if (seen.has(el) || collected.length >= 900) return;
    seen.add(el);
    const rRaw = typeof el.getBoundingClientRect === "function" ? el.getBoundingClientRect() : null;
    if (!isElementVisible(el, rRaw)) return;
    const rx = Number(rRaw.x || 0) + ox;
    const ry = Number(rRaw.y || 0) + oy;
    const rw = Number(rRaw.width || 0);
    const rh = Number(rRaw.height || 0);
    const inVp = (vw <= 0 || vh <= 0) || (rx + rw > 0 && rx < vw && ry + rh > 0 && ry < vh);
    const inOv = forcedInOv || isInActiveOverlay(el);
    const tier = inOv ? (inVp ? 0 : 1) : (inVp ? 2 : 3);
    collected.push({
      el, ox, oy, tier, order: orderCounter++, inOv, inVp, hoverReveal: isOpacityZero(el),
      rect: { x: rx, y: ry, width: rw, height: rh, device_pixel_ratio: dpr }
    });
  }

  function collectMediaFromRoot(container, inShadow) {
    if (!container || media_elements.length >= 16) return;
    let nodes = [];
    try { nodes = Array.from(container.querySelectorAll("video, audio")); } catch (_) {}
    for (const el of nodes) {
      if (seenMedia.has(el) || media_elements.length >= 16) continue;
      seenMedia.add(el);
      let src = String(el.getAttribute("src") || el.src || "").trim();
      const curSrc = String(el.currentSrc || "").trim();
      if (!src && el.querySelectorAll) {
        try {
          const sources = el.querySelectorAll("source");
          for (const s of sources) {
            const u = String(s.getAttribute("src") || s.src || "").trim();
            if (u) { src = u; break; }
          }
        } catch (_) {}
      }
      const errObj = el.error || null;
      const errCode = errObj && typeof errObj.code === "number" ? errObj.code : null;
      const errMsg = errObj && errObj.message ? String(errObj.message).slice(0, 200) : null;
      const rawDur = Number(el.duration);
      const dur = Number.isFinite(rawDur) && rawDur >= 0 ? rawDur : null;
      media_elements.push({
        ref_id: "media_" + (media_elements.length + 1),
        tag: String(el.tagName || "video").toLowerCase(),
        src: src.slice(0, 1024),
        current_src: curSrc.slice(0, 1024),
        ready_state: Number(el.readyState || 0),
        network_state: Number(el.networkState || 0),
        error_code: errCode,
        error_message: errMsg,
        paused: Boolean(el.paused),
        duration_secs: dur,
        video_width: Number(el.videoWidth || 0),
        video_height: Number(el.videoHeight || 0),
        in_shadow_dom: Boolean(inShadow)
      });
    }
  }

  function collectFromRoot(container, ox, oy, depth, inShadow) {
    if (!container || depth > 10 || collected.length >= 900) return;
    collectMediaFromRoot(container, inShadow);
    let matchedNodes = [];
    try { matchedNodes = Array.from(container.querySelectorAll(INTERACTIVE_SELECTOR)); } catch (_) {}
    for (const el of matchedNodes) {
      if (seen.has(el)) continue;
      if (!isActionableCandidate(el)) { seen.add(el); continue; }
      pushCollected(el, ox, oy, false);
      if (collected.length >= 900) break;
    }
    try {
      const ovRoots = container.querySelectorAll(OVERLAY_CONTAINER_MATCH + ', [role="listbox"], [role="menu"]');
      for (const ov of ovRoots) {
        if (collected.length >= 900) break;
        const ovRect = typeof ov.getBoundingClientRect === "function" ? ov.getBoundingClientRect() : null;
        if (!isElementVisible(ov, ovRect)) continue;
        const cands = ov.querySelectorAll("li, tr, [data-value]");
        const cap = Math.min(cands.length, 80);
        for (let i = 0; i < cap && collected.length < 900; i++) {
          const item = cands[i];
          if (seen.has(item)) continue;
          const txt = cleanElementText(item);
          if (!txt || txt.length > 140) continue;
          pushCollected(item, ox, oy, true);
        }
      }
    } catch (_) {}
    let allDesc = [];
    try { allDesc = Array.from(container.querySelectorAll("*")); } catch (_) {}
    for (const node of allDesc) {
      if (collected.length >= 900) break;
      if (node.shadowRoot) collectFromRoot(node.shadowRoot, ox, oy, depth + 1, true);
      if (String(node.tagName || "").toLowerCase() === "iframe") {
        try {
          const fdoc = node.contentDocument;
          if (fdoc && fdoc.body) {
            const fr = typeof node.getBoundingClientRect === "function" ? node.getBoundingClientRect() : { x: 0, y: 0 };
            collectFromRoot(fdoc.body, ox + Number(fr.x || 0), oy + Number(fr.y || 0), depth + 1, inShadow);
          }
        } catch (_) {}
      }
    }
  }

  let textExcerpt = root && typeof root.innerText === "string" ? root.innerText.slice(0, 12000) : "";
  let transient_events = [];
  let inline_errors = [];
  let observer_seq = 0;
  try {
    const obs = window.__fabushiObserver;
    if (obs) {
      if (typeof obs.scanVisible === "function") obs.scanVisible();
      if (typeof obs.seq === "function") observer_seq = Number(obs.seq() || 0);
      if (typeof obs.recent === "function") transient_events = obs.recent(20000, 12) || [];
      if (typeof obs.inlineErrors === "function") inline_errors = obs.inlineErrors() || [];
    }
  } catch (_) {}

  if (root) collectFromRoot(root, 0, 0, 0, false);
  collected.sort((a, b) => (a.tier - b.tier) || (a.order - b.order));
  const selectedItems = collected.slice(0, 220);

  const prevRev = (window.__fabushiSnapshot && Number(window.__fabushiSnapshot.rev)) || 0;
  const refMap = new Map();
  let redactedCount = 0;
  const interactive_elements = selectedItems.map((item, idx) => {
    const el = item.el;
    const refId = "el_" + (idx + 1);
    refMap.set(refId, { el, ox: item.ox, oy: item.oy });
    const sensitive = isSensitiveField(el);
    if (sensitive) redactedCount += 1;
    const frameOrigin = (el.ownerDocument && el.ownerDocument.location && el.ownerDocument.location.origin) || pageOrigin || null;
    const tag = String(el.tagName || "").toLowerCase();
    const rawVal = typeof el.value === "string" ? el.value : null;
    let rawText = cleanElementText(el);
    if (!sensitive && item.hoverReveal) {
      rawText = rawText ? (rawText + " [hover-reveal]") : "[hover-reveal]";
    }
    if (!sensitive && tag === "a") {
      const hrefVal = String(el.getAttribute("href") || el.href || "").trim();
      if (hrefVal && /^(https?:|blob:)/i.test(hrefVal) && hrefVal.length <= 512) {
        rawText = rawText ? (rawText + " (" + hrefVal + ")") : hrefVal;
      }
    }
    if (sensitive) {
      if (rawText.length >= 4 && rawText !== "[REDACTED]") {
        textExcerpt = textExcerpt.split(rawText).join("[REDACTED]");
      }
      if (rawVal !== null) {
        const trimmedVal = rawVal.trim();
        if (trimmedVal.length >= 4 && trimmedVal !== "[REDACTED]") {
          textExcerpt = textExcerpt.split(trimmedVal).join("[REDACTED]");
        }
      }
    }
    const value = sensitive ? "[REDACTED]" : (rawVal !== null ? rawVal.slice(0, 500) : null);
    const text = sensitive ? "[REDACTED]" : rawText.slice(0, 560);
    const disabled = Boolean(el.disabled) || el.getAttribute("aria-disabled") === "true" || (el.classList && (el.classList.contains("is-disabled") || el.classList.contains("ant-select-item-option-disabled")));
    const readonly = Boolean(el.readOnly) || el.getAttribute("aria-readonly") === "true";
    const expAttr = el.getAttribute("aria-expanded");
    const expanded = expAttr === "true" ? true : (expAttr === "false" ? false : null);
    const selAttr = el.getAttribute("aria-selected") || el.getAttribute("aria-checked") || el.getAttribute("aria-pressed");
    const selected = selAttr === "true" ? true : (selAttr === "false" ? false : (el.classList && (el.classList.contains("selected") || el.classList.contains("is-active") || el.classList.contains("ant-select-item-option-selected")) ? true : null));
    let options = [];
    if (tag === "select" && !sensitive && el.options) {
      options = Array.from(el.options).slice(0, 24).map((o) => String(o.textContent || o.label || o.value || "").replace(/\s+/g, " ").trim()).filter(Boolean);
    }
    return {
      ref_id: refId,
      tag,
      input_type: el.getAttribute("type") || (typeof el.type === "string" ? el.type : null),
      name: el.getAttribute("name"),
      id: el.getAttribute("id"),
      aria_label: el.getAttribute("aria-label"),
      placeholder: el.getAttribute("placeholder"),
      test_id: el.getAttribute("data-testid"),
      role: el.getAttribute("role"),
      autocomplete: el.getAttribute("autocomplete"),
      text,
      value,
      is_password: sensitive,
      selector: cssPath(el),
      frame_origin: frameOrigin,
      rect: item.rect,
      in_overlay: item.inOv,
      in_viewport: item.inVp,
      disabled,
      readonly,
      expanded,
      selected,
      options
    };
  });

  try {
    window.__fabushiSnapshot = { rev: prevRev + 1, refs: refMap };
  } catch (_) {}

  return JSON.stringify({
    url: pageUrl,
    origin: pageOrigin,
    title,
    text_excerpt: textExcerpt,
    interactive_elements,
    redacted_field_count: redactedCount,
    viewport: {
      width: vw,
      height: vh,
      device_pixel_ratio: dpr
    },
    transient_events,
    inline_errors,
    observer_seq,
    media_elements
  });
})()"####;

type WkBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl BrowserSessionBackend for WkWebViewBackend {
    fn backend_kind(&self) -> BrowserBackendKind {
        BrowserBackendKind::WkWebView
    }

    fn sync_origin_policy(&self, policy: Option<browser_policy::OriginPolicyConfig>) {
        *self.origin_policy.write() = policy;
    }

    fn grant_session_allowed_origin(&self, origin: &str) {
        let trimmed = origin.trim();
        if trimmed.is_empty() {
            return;
        }
        let norm = NormalizedOrigin::parse(trimmed)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|_| trimmed.to_string());
        let mut allows = self.session_allowed_origins.write();
        if !allows.iter().any(|existing| existing.eq_ignore_ascii_case(&norm)) {
            allows.push(norm);
        }
    }

    fn navigate<'life0, 'life1, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
    ) -> WkBoxFuture<'async_trait, Result<NavigationResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let allow_file = self.shared.allow_file_urls.load(Ordering::Acquire);
        let validated_origin = validate_wk_navigation_url(url, allow_file)?;
        if super::fapp_host::is_fabushi_app_uri(url) {
            let pinned = self.shared.pinned_fapp_id.read().clone();
            super::fapp_host::validate_fapp_scheme_pinning(url, pinned.as_deref())
                .map_err(BotBrowserError::InvalidOrigin)?;
        }
        if let Err(err) = self.enforce_origin_policy(url) {
            self.record_op("navigate", url, started, false, Some(err.to_string()));
            return Err(err);
        }

        let prev_seq = self.shared.nav_seq.load(Ordering::Acquire);
        *self.shared.last_nav_error.write() = None;
        let id = self.shared.id;
        let url_owned = url.trim().to_string();
        let shared_clone = Arc::clone(&self.shared);
        let (dispatch_tx, dispatch_rx) = oneshot::channel::<Result<(), BotBrowserError>>();

        run_on_main_thread(move || {
            if !shared_clone.alive.load(Ordering::Acquire) {
                let _ = dispatch_tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
                return;
            }
            WEBVIEW_REGISTRY.with(|reg| {
                let map = reg.borrow();
                let Some(handles) = map.get(&id) else {
                    let _ = dispatch_tx.send(Err(BotBrowserError::Cdp(
                        "WKWebView handle not registered".to_string(),
                    )));
                    return;
                };
                unsafe {
                    let ns_url_str = alloc_nsstring(&url_owned);
                    let ns_url: *mut Object = msg_send![class!(NSURL), URLWithString: ns_url_str];
                    let _: () = msg_send![ns_url_str, release];
                    if ns_url.is_null() {
                        let _ = dispatch_tx.send(Err(BotBrowserError::InvalidOrigin(format!(
                            "invalid URL `{url_owned}`"
                        ))));
                        return;
                    }
                    let req: *mut Object = msg_send![class!(NSURLRequest), requestWithURL: ns_url];
                    if req.is_null() {
                        let _ = dispatch_tx.send(Err(BotBrowserError::Cdp(
                            "failed creating NSURLRequest".to_string(),
                        )));
                        return;
                    }
                    let _: *mut Object = msg_send![handles.webview, loadRequest: req];
                    let _ = dispatch_tx.send(Ok(()));
                }
            });
        });

        match tokio::time::timeout(DEFAULT_NAV_TIMEOUT, dispatch_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => {
                self.record_op("navigate", url, started, false, Some(e.to_string()));
                return Err(e);
            }
            Ok(Err(_)) => {
                let err = BotBrowserError::Cdp("navigation dispatch cancelled".to_string());
                self.record_op("navigate", url, started, false, Some(err.to_string()));
                return Err(err);
            }
            Err(_) => {
                let err = BotBrowserError::Cdp(format!(
                    "WKWebView navigation dispatch timed out for {url}"
                ));
                self.record_op("navigate", url, started, false, Some(err.to_string()));
                return Err(err);
            }
        }

        let wait_res = tokio::time::timeout(DEFAULT_NAV_TIMEOUT, async {
            loop {
                let notified = self.shared.nav_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if !self.shared.alive.load(Ordering::Acquire) {
                    return Err(BotBrowserError::Cdp(
                        "WKWebView closed during navigation".to_string(),
                    ));
                }
                if self.shared.nav_seq.load(Ordering::Acquire) > prev_seq {
                    if let Some(err_msg) = self.shared.last_nav_error.read().clone() {
                        return Err(BotBrowserError::Cdp(err_msg));
                    }
                    return Ok(());
                }
                notified.await;
            }
        })
        .await;

        if let Err(_) = wait_res {
            let err = BotBrowserError::Cdp(format!("WKWebView navigation timed out for {url}"));
            self.record_op("navigate", url, started, false, Some(err.to_string()));
            return Err(err);
        }
        if let Ok(Err(err)) = wait_res {
            self.record_op("navigate", url, started, false, Some(err.to_string()));
            return Err(err);
        }

        let cur_url = self.current_url().await.unwrap_or_else(|_| url.trim().to_string());
        if let Err(err) = self.enforce_origin_policy(&cur_url) {
            self.reset_to_blank_best_effort().await;
            self.record_op("navigate", &cur_url, started, false, Some(err.to_string()));
            return Err(err);
        }
        let title = self.page_title().await.unwrap_or_default();
        let origin_str = NormalizedOrigin::parse(&cur_url)
            .ok()
            .or(validated_origin)
            .map(|o| o.as_str().to_string())
            .unwrap_or_else(|| cur_url.clone());

        let duration_ms = self.record_op("navigate", &cur_url, started, true, None);
        Ok(NavigationResult {
            url: cur_url,
            origin: origin_str,
            title,
            duration_ms,
            backend: BrowserBackendKind::WkWebView,
        })
        })
    }

    fn go_back<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let id = self.shared.id;
        let shared_clone = Arc::clone(&self.shared);
        let (tx, rx) = oneshot::channel::<Result<(), BotBrowserError>>();

        run_on_main_thread(move || {
            if !shared_clone.alive.load(Ordering::Acquire) {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
                return;
            }
            WEBVIEW_REGISTRY.with(|reg| {
                let map = reg.borrow();
                let Some(handles) = map.get(&id) else {
                    let _ = tx.send(Err(BotBrowserError::Cdp(
                        "WKWebView handle not registered".to_string(),
                    )));
                    return;
                };
                unsafe {
                    let can: BOOL = msg_send![handles.webview, canGoBack];
                    if can == NO {
                        let _ = tx.send(Err(BotBrowserError::Cdp(
                            "WKWebView has no back history entry".to_string(),
                        )));
                        return;
                    }
                    let _: *mut Object = msg_send![handles.webview, goBack];
                    let _ = tx.send(Ok(()));
                }
            });
        });

        let mut res = match tokio::time::timeout(DEFAULT_NAV_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(BotBrowserError::Cdp("go_back channel closed".to_string())),
            Err(_) => Err(BotBrowserError::Cdp("WKWebView go_back timed out".to_string())),
        };
        if res.is_ok() {
            if let Ok(cur_url) = self.current_url().await {
                if let Err(err) = self.enforce_origin_policy(&cur_url) {
                    self.reset_to_blank_best_effort().await;
                    res = Err(err);
                }
            }
        }
        self.record_op(
            "go_back",
            "history",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn go_forward<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let id = self.shared.id;
        let shared_clone = Arc::clone(&self.shared);
        let (tx, rx) = oneshot::channel::<Result<(), BotBrowserError>>();

        run_on_main_thread(move || {
            if !shared_clone.alive.load(Ordering::Acquire) {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
                return;
            }
            WEBVIEW_REGISTRY.with(|reg| {
                let map = reg.borrow();
                let Some(handles) = map.get(&id) else {
                    let _ = tx.send(Err(BotBrowserError::Cdp(
                        "WKWebView handle not registered".to_string(),
                    )));
                    return;
                };
                unsafe {
                    let can: BOOL = msg_send![handles.webview, canGoForward];
                    if can == NO {
                        let _ = tx.send(Err(BotBrowserError::Cdp(
                            "WKWebView has no forward history entry".to_string(),
                        )));
                        return;
                    }
                    let _: *mut Object = msg_send![handles.webview, goForward];
                    let _ = tx.send(Ok(()));
                }
            });
        });

        let mut res = match tokio::time::timeout(DEFAULT_NAV_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(BotBrowserError::Cdp("go_forward channel closed".to_string())),
            Err(_) => Err(BotBrowserError::Cdp("WKWebView go_forward timed out".to_string())),
        };
        if res.is_ok() {
            if let Ok(cur_url) = self.current_url().await {
                if let Err(err) = self.enforce_origin_policy(&cur_url) {
                    self.reset_to_blank_best_effort().await;
                    res = Err(err);
                }
            }
        }
        self.record_op(
            "go_forward",
            "history",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn reload<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let id = self.shared.id;
        let shared_clone = Arc::clone(&self.shared);
        let fallback_url = {
            let cur = self.shared.current_url.read().clone();
            let t = cur.trim();
            (!t.is_empty() && !t.eq_ignore_ascii_case("about:blank")).then(|| t.to_string())
        };
        if let Some(ref target) = fallback_url {
            if let Err(err) = self.enforce_origin_policy(target) {
                self.record_op("reload", target, started, false, Some(err.to_string()));
                return Err(err);
            }
        }
        let (tx, rx) = oneshot::channel::<Result<(), BotBrowserError>>();

        run_on_main_thread(move || {
            if !shared_clone.alive.load(Ordering::Acquire) {
                let _ = tx.send(Err(BotBrowserError::Cdp("WKWebView is closed".to_string())));
                return;
            }
            WEBVIEW_REGISTRY.with(|reg| {
                let map = reg.borrow();
                let Some(handles) = map.get(&id) else {
                    let _ = tx.send(Err(BotBrowserError::Cdp(
                        "WKWebView handle not registered".to_string(),
                    )));
                    return;
                };
                unsafe {
                    let url_obj: *mut Object = msg_send![handles.webview, URL];
                    let live = if url_obj.is_null() {
                        String::new()
                    } else {
                        let abs: *mut Object = msg_send![url_obj, absoluteString];
                        nsstring_to_rust(abs)
                    };
                    let is_blank =
                        live.trim().is_empty() || live.trim().eq_ignore_ascii_case("about:blank");
                    if is_blank {
                        if let Some(ref target) = fallback_url {
                            let ns_str = alloc_nsstring(target);
                            let ns_url: *mut Object =
                                msg_send![class!(NSURL), URLWithString: ns_str];
                            let _: () = msg_send![ns_str, release];
                            if !ns_url.is_null() {
                                let req: *mut Object =
                                    msg_send![class!(NSURLRequest), requestWithURL: ns_url];
                                if !req.is_null() {
                                    let _: *mut Object =
                                        msg_send![handles.webview, loadRequest: req];
                                    let _ = tx.send(Ok(()));
                                    return;
                                }
                            }
                        }
                    }
                    let _: *mut Object = msg_send![handles.webview, reload];
                    let _ = tx.send(Ok(()));
                }
            });
        });

        let mut res = match tokio::time::timeout(DEFAULT_NAV_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(BotBrowserError::Cdp("reload channel closed".to_string())),
            Err(_) => Err(BotBrowserError::Cdp("WKWebView reload timed out".to_string())),
        };
        if res.is_ok() {
            if let Ok(cur_url) = self.current_url().await {
                if let Err(err) = self.enforce_origin_policy(&cur_url) {
                    self.reset_to_blank_best_effort().await;
                    res = Err(err);
                }
            }
        }
        self.record_op(
            "reload",
            "reload",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn current_url<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        self.ensure_alive()?;
        if let Ok(val) = self.eval_js("String(window.location.href || '')").await {
            if let Some(s) = val.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    if !trimmed.eq_ignore_ascii_case("about:blank") {
                        *self.shared.current_url.write() = trimmed.to_string();
                        return Ok(trimmed.to_string());
                    }
                    let prev = self.shared.current_url.read().clone();
                    if !prev.trim().is_empty() && !prev.trim().eq_ignore_ascii_case("about:blank") {
                        return Ok(prev);
                    }
                    return Ok(trimmed.to_string());
                }
            }
        }
        Ok(self.shared.current_url.read().clone())
        })
    }

    fn page_title<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        self.ensure_alive()?;
        if let Ok(val) = self.eval_js("String(document.title || '')").await {
            if let Some(s) = val.as_str() {
                *self.shared.page_title.write() = s.to_string();
                return Ok(s.to_string());
            }
        }
        Ok(self.shared.page_title.read().clone())
        })
    }

    fn snapshot_dom<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<BrowserSnapshot, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let opts = SnapshotCaptureOptions::full_page();
            self.snapshot_dom_with_options(&opts).await
        })
    }

    fn snapshot_dom_with_options<'life0, 'life1, 'async_trait>(
        &'life0 self,
        options: &'life1 SnapshotCaptureOptions,
    ) -> WkBoxFuture<'async_trait, Result<BrowserSnapshot, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let recent_downloads = self
                .shared
                .download_tracker
                .lock()
                .map(|t| t.recent_downloaded_files(12))
                .unwrap_or_default();
            let active_dialog = self
                .shared
                .pending_dialogs
                .lock()
                .ok()
                .and_then(|q| q.active_summary());
            if let Some(dialog_summary) = active_dialog.clone() {
                let url = self.shared.current_url.read().clone();
                let title = self.shared.page_title.read().clone();
                let origin = NormalizedOrigin::parse(&url)
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default();
                let mut snap = BrowserSnapshot {
                    url,
                    origin,
                    title,
                    text_excerpt: format!(
                        "Active JavaScript dialog is blocking the page: {dialog_summary}. Call browser_dialog to accept or dismiss it."
                    ),
                    recent_downloads,
                    active_dialog: Some(dialog_summary),
                    snapshot_rev: 1,
                    scope: options.scope.clone(),
                    media_elements: Vec::new(),
                    unsupported_video: None,
                    ..Default::default()
                };
                apply_wk_snapshot_v2_fields(&mut snap, options, 1, None, None, None);
                self.record_op("snapshot_dom", "dialog_blocked", started, true, None);
                return Ok(snap);
            }

            let (root_selector, root_ref, viewport_only) = match &options.scope {
                SnapshotScope::Viewport => (options.root_selector.as_deref(), None, true),
                SnapshotScope::FullPage => (options.root_selector.as_deref(), None, false),
                SnapshotScope::Subtree { root_ref } => (
                    options.root_selector.as_deref(),
                    Some(root_ref.as_str()),
                    false,
                ),
            };
            let capture_js = match build_capture_snapshot_js_with_options(
                root_selector,
                root_ref,
                viewport_only,
            ) {
                Ok(js) => js,
                Err(_) => WK_CAPTURE_SNAPSHOT_JS.to_string(),
            };
            let snapshot_script = format!("{FABUSHI_OBSERVER_BOOT_JS};\n{capture_js}");
            let mut res = match self.eval_js(&snapshot_script).await {
                Ok(val) => parse_wk_json_value::<RawWkSnapshot>(val, "snapshot_dom").map(|raw| {
                    let rev = raw.snapshot_rev;
                    let scroll_y = raw.scroll_y;
                    let page_height = raw.page_height;
                    let mut snap = sanitize_wk_snapshot(raw, recent_downloads);
                    apply_wk_snapshot_v2_fields(
                        &mut snap,
                        options,
                        rev,
                        scroll_y,
                        page_height,
                        active_dialog,
                    );
                    snap
                }),
                Err(e) => Err(e),
            };
            if let Ok(ref mut snap) = res {
                if snap.media_elements.is_empty() {
                    if let Ok(media_val) = self.eval_js(WK_EXTRACT_MEDIA_ELEMENTS_JS).await {
                        snap.media_elements = parse_wk_media_elements(&media_val);
                    }
                }
            }
            self.record_op(
                "snapshot_dom",
                "document",
                started,
                res.is_ok(),
                res.as_ref().err().map(ToString::to_string),
            );
            res
        })
    }

    fn eval_js<'life0, 'life1, 'async_trait>(
        &'life0 self,
        script: &'life1 str,
    ) -> WkBoxFuture<'async_trait, Result<Value, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { eval_js_with_shared(&self.shared, script).await })
    }

    fn click_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.shared
            .last_action_started_ms
            .store(Utc::now().timestamp_millis(), Ordering::Release);
        let label = locator.display_label();
        self.ensure_alive()?;
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op("click_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let click_js = match build_wk_locator_action_js(locator, true, false, WkLocatorAction::Click) {
            Ok(js) => js,
            Err(e) => {
                self.record_op("click_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        let resolved: ResolvedWkLocator = match self.eval_js(&click_js).await {
            Ok(val) => match parse_wk_json_value(val, "click_locator") {
                Ok(r) => r,
                Err(e) => {
                    self.record_op("click_locator", &label, started, false, Some(e.to_string()));
                    return Err(e);
                }
            },
            Err(e) => {
                self.record_op("click_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        if !resolved.found || !resolved.acted {
            let err = BotBrowserError::LocatorNotFound(label.clone());
            self.record_op("click_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let duration_ms = self.record_op("click_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "click_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: resolved.center_x,
            y: resolved.center_y,
            extracted_text: None,
        })
        })
    }

    fn hover_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        let label = locator.display_label();
        self.ensure_alive()?;
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op("hover_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let hover_js = match build_wk_locator_action_js(locator, true, false, WkLocatorAction::Hover) {
            Ok(js) => js,
            Err(e) => {
                self.record_op("hover_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        let resolved: ResolvedWkLocator = match self.eval_js(&hover_js).await {
            Ok(val) => match parse_wk_json_value(val, "hover_locator") {
                Ok(r) => r,
                Err(e) => {
                    self.record_op("hover_locator", &label, started, false, Some(e.to_string()));
                    return Err(e);
                }
            },
            Err(e) => {
                self.record_op("hover_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };
        if !resolved.found || !resolved.acted {
            let err = BotBrowserError::LocatorNotFound(label.clone());
            self.record_op("hover_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }
        let duration_ms = self.record_op("hover_locator", &label, started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "hover_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: resolved.center_x,
            y: resolved.center_y,
            extracted_text: None,
        })
        })
    }

    fn fill_locator<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        value: &'life2 str,
        is_secret: bool,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        let label = locator.display_label();
        self.ensure_alive()?;
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if !is_secret && is_sensitive_locator_hint(locator) {
            let err = BotBrowserError::Cdp(format!(
                "refusing non-secret fill into sensitive locator ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let fill_js = match build_wk_locator_action_js(
            locator,
            true,
            true,
            WkLocatorAction::Fill {
                value,
                allow_sensitive: is_secret,
            },
        ) {
            Ok(js) => js,
            Err(e) => {
                self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        let resolved: ResolvedWkLocator = match self.eval_js(&fill_js).await {
            Ok(val) => match parse_wk_json_value(val, "fill_locator") {
                Ok(r) => r,
                Err(e) => {
                    self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
                    return Err(e);
                }
            },
            Err(e) => {
                self.record_op("fill_locator", &label, started, false, Some(e.to_string()));
                return Err(e);
            }
        };

        if !resolved.found {
            let err = BotBrowserError::LocatorNotFound(label.clone());
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if resolved.refused_sensitive || (!is_secret && resolved.is_sensitive) {
            let err = BotBrowserError::Cdp(format!(
                "refusing non-secret fill into sensitive/password element ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if resolved.refused_disabled {
            let err = BotBrowserError::Cdp(format!(
                "refusing fill into disabled element ({label})"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if resolved.refused_readonly {
            let err = BotBrowserError::Cdp(format!(
                "refusing fill into readonly element ({label}); use browser_select / browser_click instead"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        if !resolved.acted {
            let err = BotBrowserError::Cdp(format!(
                "target element ({label}) is not an editable input/textarea/contenteditable control"
            ));
            self.record_op("fill_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let detail = if is_secret {
            Some("secret_filled".to_string())
        } else {
            None
        };
        let duration_ms = self.record_op("fill_locator", &label, started, true, detail);
        Ok(ActionOutcome {
            ok: true,
            operation: "fill_locator".to_string(),
            duration_ms,
            matched_strategy: resolved.strategy,
            matched_selector: resolved.selector,
            x: resolved.center_x,
            y: resolved.center_y,
            extracted_text: None,
        })
        })
    }

    fn press_key<'life0, 'life1, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { self.press_key_with_options(key, None, 0).await })
    }

    fn press_key_with_options<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        key: &'life1 str,
        locator: Option<&'life2 SemanticLocator>,
        modifiers: u8,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let spec = match resolve_key_chord(key, modifiers) {
                Ok(s) => s,
                Err(e) => {
                    self.record_op("press_key", key, started, false, Some(e.to_string()));
                    return Err(e);
                }
            };

            let mut matched_selector: Option<String> = None;
            let mut matched_x: Option<f64> = None;
            let mut matched_y: Option<f64> = None;
            if let Some(loc) = locator {
                if !loc.is_empty() {
                    let focus_js = match build_wk_locator_action_js_core(
                        loc,
                        true,
                        true,
                        "focus_for_key",
                        None,
                        false,
                    ) {
                        Ok(js) => js,
                        Err(e) => {
                            self.record_op("press_key", key, started, false, Some(e.to_string()));
                            return Err(e);
                        }
                    };
                    let resolved: ResolvedWkLocator = match self.eval_js(&focus_js).await {
                        Ok(val) => match parse_wk_json_value(val, "press_key_focus") {
                            Ok(r) => r,
                            Err(e) => {
                                self.record_op(
                                    "press_key",
                                    key,
                                    started,
                                    false,
                                    Some(e.to_string()),
                                );
                                return Err(e);
                            }
                        },
                        Err(e) => {
                            self.record_op("press_key", key, started, false, Some(e.to_string()));
                            return Err(e);
                        }
                    };
                    if !resolved.found {
                        let err = BotBrowserError::LocatorNotFound(loc.display_label());
                        self.record_op("press_key", key, started, false, Some(err.to_string()));
                        return Err(err);
                    }
                    matched_selector = resolved.selector;
                    matched_x = resolved.center_x;
                    matched_y = resolved.center_y;
                }
            } else {
                let _ = self.eval_js(&build_wk_refocus_for_key_js()).await;
            }

            // Defense-in-depth Stage 1: deliver a genuine macOS AppKit NSEvent (`keyDown:` +
            // `keyUp:`) and verify via navigation/dialog deltas + one-shot `window.__fabushiKeyProbe`
            // whether WebProcess handled the key (never double-dispatch JS on navigation/submit or
            // hang 15s on a blocking JS dialog!).
            let mut stage1_strategy: Option<&'static str> = None;
            let mut active_tag_hint: Option<String> = None;
            if let Some(native_params) = build_native_key_params(&spec) {
                let pre_nav_seq = self.shared.nav_seq.load(Ordering::Acquire);
                let pre_url = self.shared.current_url.read().clone();
                let pre_loading = self.shared.is_loading.load(Ordering::Acquire);
                let pre_dialog_len = self
                    .shared
                    .pending_dialogs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .len();
                let probe_installed = self
                    .eval_js(&build_wk_install_key_probe_js())
                    .await
                    .is_ok();
                if probe_installed {
                    if let Some(focus_restore) =
                        send_native_key_event_with_shared(&self.shared, native_params).await
                    {
                        tokio::time::sleep(Duration::from_millis(35)).await;
                        let post_nav_seq = self.shared.nav_seq.load(Ordering::Acquire);
                        let post_url = self.shared.current_url.read().clone();
                        let post_loading = self.shared.is_loading.load(Ordering::Acquire);
                        let post_dialog_len = self
                            .shared
                            .pending_dialogs
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .len();
                        if let Some(early_reason) = should_skip_wk_key_fallback_after_native(
                            pre_nav_seq,
                            post_nav_seq,
                            &pre_url,
                            &post_url,
                            pre_loading,
                            post_loading,
                            pre_dialog_len,
                            post_dialog_len,
                            None,
                        ) {
                            focus_restore.restore_now().await;
                            stage1_strategy = Some(early_reason);
                        } else {
                            let probe_opt = match tokio::time::timeout(
                                Duration::from_millis(800),
                                self.eval_js(&build_wk_read_key_probe_js()),
                            )
                            .await
                            {
                                Ok(Ok(probe_val)) => parse_wk_json_value::<WkKeyProbeResult>(
                                    probe_val,
                                    "press_key_probe",
                                )
                                .ok(),
                                _ => None,
                            };
                            focus_restore.restore_now().await;
                            let final_nav_seq = self.shared.nav_seq.load(Ordering::Acquire);
                            let final_url = self.shared.current_url.read().clone();
                            let final_loading = self.shared.is_loading.load(Ordering::Acquire);
                            let final_dialog_len = self
                                .shared
                                .pending_dialogs
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .len();
                            if let Some(ref probe) = probe_opt {
                                active_tag_hint = probe.active_tag.clone();
                            }
                            stage1_strategy = should_skip_wk_key_fallback_after_native(
                                pre_nav_seq,
                                final_nav_seq,
                                &pre_url,
                                &final_url,
                                pre_loading,
                                final_loading,
                                pre_dialog_len,
                                final_dialog_len,
                                probe_opt.as_ref(),
                            );
                        }
                    } else {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(500),
                            self.eval_js(&build_wk_read_key_probe_js()),
                        )
                        .await;
                    }
                }
            }

            if let Some(strategy_name) = stage1_strategy {
                let duration_ms = self.record_op(
                    "press_key",
                    key,
                    started,
                    true,
                    Some(strategy_name.to_string()),
                );
                return Ok(ActionOutcome {
                    ok: true,
                    operation: "press_key".to_string(),
                    duration_ms,
                    matched_strategy: Some(strategy_name.to_string()),
                    matched_selector,
                    x: matched_x,
                    y: matched_y,
                    extracted_text: active_tag_hint,
                });
            }

            // Defense-in-depth Stage 2: repaired JS KeyboardEvent with full `key`, `code`,
            // `composed: true`, `Object.defineProperty`-patched `keyCode`/`which`/`charCode`,
            // `keypress`, and HTML default action fallback (`form.requestSubmit()` / click / edit).
            let fallback_js = build_wk_fallback_press_key_js(&spec);
            let fallback_res: WkFallbackKeyResult = match self.eval_js(&fallback_js).await {
                Ok(val) => match parse_wk_json_value(val, "press_key_fallback") {
                    Ok(r) => r,
                    Err(e) => {
                        self.record_op("press_key", key, started, false, Some(e.to_string()));
                        return Err(e);
                    }
                },
                Err(e) => {
                    self.record_op("press_key", key, started, false, Some(e.to_string()));
                    return Err(e);
                }
            };
            if !fallback_res.dispatched {
                let err = BotBrowserError::Cdp(format!(
                    "WKWebView press_key('{key}') could not dispatch key event (no target element)"
                ));
                self.record_op("press_key", key, started, false, Some(err.to_string()));
                return Err(err);
            }
            let strategy = match fallback_res.triggered_default_action {
                Some(ref action_name) => format!("js_fallback:{action_name}"),
                None => "js_fallback".to_string(),
            };
            let duration_ms = self.record_op("press_key", key, started, true, Some(strategy.clone()));
            Ok(ActionOutcome {
                ok: true,
                operation: "press_key".to_string(),
                duration_ms,
                matched_strategy: Some(strategy),
                matched_selector,
                x: matched_x,
                y: matched_y,
                extracted_text: fallback_res.active_tag,
            })
        })
    }

    fn scroll<'life0, 'async_trait>(
        &'life0 self,
        delta_x: f64,
        delta_y: f64,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            let err = BotBrowserError::Cdp(format!(
                "scroll requires finite deltas, got ({delta_x}, {delta_y})"
            ));
            self.record_op(
                "scroll",
                format!("({delta_x}, {delta_y})"),
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let js = build_wk_scroll_viewport_js(delta_x, delta_y);
        let res = self.eval_js(&js).await.map(|_| ());
        if let Err(e) = res {
            self.record_op(
                "scroll",
                format!("({delta_x}, {delta_y})"),
                started,
                false,
                Some(e.to_string()),
            );
            return Err(e);
        }
        let duration_ms =
            self.record_op("scroll", format!("({delta_x}, {delta_y})"), started, true, None);
        Ok(ActionOutcome {
            ok: true,
            operation: "scroll".to_string(),
            duration_ms,
            matched_strategy: None,
            matched_selector: None,
            x: None,
            y: None,
            extracted_text: None,
        })
        })
    }

    fn wait_for_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        let label = locator.display_label();
        self.ensure_alive()?;
        if locator.is_empty() {
            let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
            self.record_op("wait_for_locator", &label, started, false, Some(err.to_string()));
            return Err(err);
        }

        let deadline = tokio::time::Instant::now()
            .checked_add(Duration::from_millis(timeout_ms.max(1)));
        loop {
            match self.resolve_locator_internal(locator, false, false).await {
                Ok(resolved) if resolved.visible => {
                    let duration_ms =
                        self.record_op("wait_for_locator", &label, started, true, None);
                    return Ok(ActionOutcome {
                        ok: true,
                        operation: "wait_for_locator".to_string(),
                        duration_ms,
                        matched_strategy: resolved.strategy,
                        matched_selector: resolved.selector,
                        x: resolved.center_x,
                        y: resolved.center_y,
                        extracted_text: None,
                    });
                }
                Ok(_) | Err(BotBrowserError::LocatorNotFound(_)) => {
                    if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                        let err = BotBrowserError::LocatorNotFound(format!(
                            "timed out after {timeout_ms}ms waiting for visible {label}"
                        ));
                        self.record_op(
                            "wait_for_locator",
                            &label,
                            started,
                            false,
                            Some(err.to_string()),
                        );
                        return Err(err);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(err) => {
                    self.record_op(
                        "wait_for_locator",
                        &label,
                        started,
                        false,
                        Some(err.to_string()),
                    );
                    return Err(err);
                }
            }
        }
        })
    }

    fn extract_text_locator<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> WkBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        let label = locator.display_label();
        self.ensure_alive()?;
        if is_sensitive_locator_hint(locator) {
            let err = BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive locator ({label})"
            ));
            self.record_op(
                "extract_text_locator",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        let resolved = match self.resolve_locator_internal(locator, false, false).await {
            Ok(r) => r,
            Err(e) => {
                self.record_op(
                    "extract_text_locator",
                    &label,
                    started,
                    false,
                    Some(e.to_string()),
                );
                return Err(e);
            }
        };
        if resolved.is_sensitive {
            let err = BotBrowserError::Cdp(format!(
                "refusing to extract value from sensitive field ({label})"
            ));
            self.record_op(
                "extract_text_locator",
                &label,
                started,
                false,
                Some(err.to_string()),
            );
            return Err(err);
        }
        self.record_op("extract_text_locator", &label, started, true, None);
        Ok(resolved.text.unwrap_or_default())
        })
    }

    fn capture_screenshot<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<Vec<u8>, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let res = capture_snapshot_with_shared(&self.shared).await;
        self.record_op(
            "capture_screenshot",
            "viewport",
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn export_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        domain_filter: Option<&'life1 str>,
    ) -> WkBoxFuture<'async_trait, Result<Vec<BrowserCookie>, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let res = export_cookies_with_shared(&self.shared, domain_filter).await;
        self.record_op(
            "export_cookies",
            domain_filter.unwrap_or("*"),
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn import_cookies<'life0, 'life1, 'async_trait>(
        &'life0 self,
        cookies: &'life1 [BrowserCookie],
    ) -> WkBoxFuture<'async_trait, Result<usize, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        let started = Instant::now();
        self.ensure_alive()?;
        let res = import_cookies_with_shared(&self.shared, cookies).await;
        self.record_op(
            "import_cookies",
            format!("{} cookies", cookies.len()),
            started,
            res.is_ok(),
            res.as_ref().err().map(ToString::to_string),
        );
        res
        })
    }

    fn import_local_storage<'life0, 'life1, 'async_trait>(
        &'life0 self,
        storage: &'life1 LocalStorageMap,
    ) -> WkBoxFuture<'async_trait, Result<usize, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            const MAX_IMPORT_KEYS: usize = 512;
            const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;
            let started = Instant::now();
            self.ensure_alive()?;
            let cur_url = self.current_url().await?;
            let cur_origin = NormalizedOrigin::parse(&cur_url).map_err(|e| {
                BotBrowserError::InvalidOrigin(format!(
                    "cannot import localStorage on non-HTTP(S) page '{cur_url}': {e}"
                ))
            })?;

            let mut matching_entries: std::collections::BTreeMap<String, String> =
                std::collections::BTreeMap::new();
            let mut total_bytes = 0usize;
            for (raw_origin, entries) in storage {
                let Ok(norm) = NormalizedOrigin::parse(raw_origin) else {
                    continue;
                };
                if norm != cur_origin {
                    continue;
                }
                for (k, v) in entries {
                    if matching_entries.len() >= MAX_IMPORT_KEYS {
                        break;
                    }
                    total_bytes = total_bytes.saturating_add(k.len()).saturating_add(v.len());
                    if total_bytes > MAX_IMPORT_BYTES {
                        break;
                    }
                    matching_entries.insert(k.clone(), v.clone());
                }
            }

            if matching_entries.is_empty() {
                self.record_op(
                    "import_local_storage",
                    cur_origin.as_str(),
                    started,
                    true,
                    None,
                );
                return Ok(0);
            }

            let entries_json = serde_json::to_string(&matching_entries)
                .map_err(|e| BotBrowserError::Cdp(format!("failed serializing localStorage: {e}")))?
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            let script = format!(
                r#"(() => {{
  const entries = {entries_json};
  let count = 0;
  for (const [k, v] of Object.entries(entries)) {{
    window.localStorage.setItem(k, String(v));
    count++;
  }}
  return count;
}})()"#
            );
            let val = self.eval_js(&script).await?;
            let count = val
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(matching_entries.len());
            self.record_op(
                "import_local_storage",
                cur_origin.as_str(),
                started,
                true,
                Some(format!("keys={count}")),
            );
            Ok(count)
        })
    }

    fn export_local_storage<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<LocalStorageMap, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let cur_url = self.current_url().await?;
            let cur_origin = NormalizedOrigin::parse(&cur_url).map_err(|e| {
                BotBrowserError::InvalidOrigin(format!(
                    "cannot export localStorage on non-HTTP(S) page '{cur_url}': {e}"
                ))
            })?;

            let script = r#"(() => {
  const out = {};
  let totalBytes = 0;
  const maxKeys = 512;
  const maxBytes = 2 * 1024 * 1024;
  const len = Math.min(window.localStorage.length || 0, maxKeys);
  for (let i = 0; i < len; i++) {
    const k = window.localStorage.key(i);
    if (k === null) continue;
    const v = window.localStorage.getItem(k);
    if (v === null) continue;
    totalBytes += k.length + v.length;
    if (totalBytes > maxBytes) break;
    out[k] = v;
  }
  return out;
})()"#;
            let val = self.eval_js(script).await?;
            let mut entries = std::collections::BTreeMap::new();
            if let Some(obj) = val.as_object() {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        entries.insert(k.clone(), s.to_string());
                    }
                }
            }
            let mut out = LocalStorageMap::new();
            if !entries.is_empty() {
                out.insert(cur_origin.as_str().to_string(), entries);
            }
            self.record_op(
                "export_local_storage",
                cur_origin.as_str(),
                started,
                true,
                None,
            );
            Ok(out)
        })
    }

    fn dispatch_pointer_event<'life0, 'async_trait>(
        &'life0 self,
        event: PointerInputEvent,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
        self.ensure_alive()?;
        if !event.x.is_finite()
            || !event.y.is_finite()
            || !event.delta_x.is_finite()
            || !event.delta_y.is_finite()
        {
            return Err(BotBrowserError::Cdp(format!(
                "dispatch_pointer_event requires finite coordinates and deltas, got ({}, {}) delta ({}, {})",
                event.x, event.y, event.delta_x, event.delta_y
            )));
        }
        let event_name = match event.kind {
            PointerEventKind::Move => "mousemove",
            PointerEventKind::Down => "mousedown",
            PointerEventKind::Up => "mouseup",
            PointerEventKind::Wheel => "wheel",
        };
        let button_idx: i32 = match event.button {
            PointerButton::None | PointerButton::Left => 0,
            PointerButton::Middle => 1,
            PointerButton::Right => 2,
        };
        let should_synth_click =
            event.kind == PointerEventKind::Up && matches!(event.button, PointerButton::Left);
        let x = event.x;
        let y = event.y;
        let dx = event.delta_x;
        let dy = event.delta_y;
        let alt = (event.modifiers & 1) != 0;
        let ctrl = (event.modifiers & 2) != 0;
        let meta = (event.modifiers & 4) != 0;
        let shift = (event.modifiers & 8) != 0;
        let js = format!(
            r#"(() => {{
  const target = document.elementFromPoint({x}, {y}) || document.body || document.documentElement;
  if (!target) return false;
  if ("{event_name}" === "wheel") {{
    target.dispatchEvent(new WheelEvent("wheel", {{
      bubbles: true, cancelable: true, clientX: {x}, clientY: {y},
      deltaX: {dx}, deltaY: {dy},
      altKey: {alt}, ctrlKey: {ctrl}, metaKey: {meta}, shiftKey: {shift}
    }}));
    window.scrollBy({dx}, {dy});
    return true;
  }}
  target.dispatchEvent(new MouseEvent("{event_name}", {{
    bubbles: true, cancelable: true, clientX: {x}, clientY: {y},
    button: {button_idx},
    altKey: {alt}, ctrlKey: {ctrl}, metaKey: {meta}, shiftKey: {shift}
  }}));
  if ({should_synth_click} && typeof target.click === "function") {{
    target.click();
  }}
  return true;
}})()"#
        );
        self.eval_js(&js).await.map(|_| ())
        })
    }

    fn dispatch_key_event<'life0, 'async_trait>(
        &'life0 self,
        event: KeyInputEvent,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let js = build_wk_dispatch_single_key_event_js(&event);
            self.eval_js(&js).await.map(|_| ())
        })
    }

    fn handle_js_dialog<'life0, 'life1, 'async_trait>(
        &'life0 self,
        accept: bool,
        prompt_text: Option<&'life1 str>,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let popped = {
                let mut q = self
                    .shared
                    .pending_dialogs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.take_active()
            };
            let Some((info, mut handle)) = popped else {
                let err = BotBrowserError::Cdp(
                    "No active JavaScript dialog pending on WKWebView".to_string(),
                );
                self.record_op(
                    "handle_js_dialog",
                    if accept { "accept" } else { "dismiss" },
                    started,
                    false,
                    Some(err.to_string()),
                );
                return Err(err);
            };
            let prompt_owned = prompt_text.map(ToString::to_string);
            let (tx, rx) = oneshot::channel::<()>();
            run_on_main_thread(move || {
                unsafe {
                    handle.complete_on_main_thread(accept, prompt_owned.as_deref());
                }
                let _ = tx.send(());
            });
            let _ = tokio::time::timeout(Duration::from_secs(3), rx).await;
            let summary = info.summary();
            let duration_ms = self.record_op(
                "handle_js_dialog",
                if accept { "accept" } else { "dismiss" },
                started,
                true,
                Some(summary.clone()),
            );
            Ok(ActionOutcome {
                ok: true,
                operation: "handle_js_dialog".to_string(),
                duration_ms,
                matched_strategy: Some(info.kind.as_str().to_string()),
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: Some(summary),
            })
        })
    }

    fn health_report<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, BrowserHealthReport>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let url = self.shared.current_url.read().clone();
            let title = self.shared.page_title.read().clone();
            if !self.shared.alive.load(Ordering::Acquire) {
                return BrowserHealthReport {
                    healthy: false,
                    state: BrowserHealthState::EngineDisconnected,
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: false,
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: Some("WKWebView session is closed".to_string()),
                    blocking_dialog: None,
                    consecutive_cdp_timeouts: 0,
                    recent_diagnostics: Vec::new(),
                    suggested_recovery: Some("restart_tab".to_string()),
                    profile_id: None,
                    isolated: Some(false),
                    summary: "WKWebView session is closed or disconnected.".to_string(),
                };
            }
            let blocking_dialog = self
                .shared
                .pending_dialogs
                .lock()
                .ok()
                .and_then(|q| q.active_summary());
            if let Some(dialog_summary) = blocking_dialog {
                return BrowserHealthReport {
                    healthy: false,
                    state: BrowserHealthState::DialogBlocked,
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: self.shared.is_loading.load(Ordering::Acquire),
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: None,
                    blocking_dialog: Some(dialog_summary.clone()),
                    consecutive_cdp_timeouts: 0,
                    recent_diagnostics: vec![format!("Pending JS dialog: {dialog_summary}")],
                    suggested_recovery: Some("dismiss_dialog".to_string()),
                    profile_id: None,
                    isolated: Some(false),
                    summary: format!(
                        "WKWebView is waiting on JavaScript dialog ({dialog_summary})."
                    ),
                };
            }
            if let Some(err) = self.shared.last_nav_error.read().clone() {
                let crashed = err.to_ascii_lowercase().contains("terminated");
                return BrowserHealthReport {
                    healthy: false,
                    state: if crashed {
                        BrowserHealthState::RendererCrashed
                    } else {
                        BrowserHealthState::LoadError
                    },
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: false,
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: Some(err.clone()),
                    blocking_dialog: None,
                    consecutive_cdp_timeouts: 0,
                    recent_diagnostics: vec![err.clone()],
                    suggested_recovery: Some(if crashed { "restart_tab" } else { "reload" }.to_string()),
                    profile_id: None,
                    isolated: Some(false),
                    summary: format!("WKWebView reported navigation error: {err}"),
                };
            }
            let is_loading = self.shared.is_loading.load(Ordering::Acquire);
            let probe = tokio::time::timeout(
                Duration::from_secs(3),
                self.eval_js("document.readyState || 'complete'"),
            )
            .await;
            match probe {
                Ok(Ok(_)) => BrowserHealthReport {
                    healthy: true,
                    state: if is_loading {
                        BrowserHealthState::Loading
                    } else {
                        BrowserHealthState::Healthy
                    },
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: is_loading,
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: None,
                    blocking_dialog: None,
                    consecutive_cdp_timeouts: 0,
                    recent_diagnostics: Vec::new(),
                    suggested_recovery: None,
                    profile_id: None,
                    isolated: Some(false),
                    summary: if is_loading {
                        "WKWebView tab is currently loading.".to_string()
                    } else {
                        "WKWebView tab is healthy and responsive.".to_string()
                    },
                },
                Ok(Err(e)) => BrowserHealthReport {
                    healthy: false,
                    state: BrowserHealthState::EngineHung,
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: is_loading,
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: Some(e.to_string()),
                    blocking_dialog: None,
                    consecutive_cdp_timeouts: 1,
                    recent_diagnostics: vec![e.to_string()],
                    suggested_recovery: Some("reload".to_string()),
                    profile_id: None,
                    isolated: Some(false),
                    summary: format!("WKWebView JS probe failed: {e}"),
                },
                Err(_) => BrowserHealthReport {
                    healthy: false,
                    state: BrowserHealthState::EngineHung,
                    backend: BrowserBackendKind::WkWebView,
                    url,
                    title,
                    loading: is_loading,
                    loading_ms: None,
                    frame_age_ms: None,
                    frame_count: 0,
                    load_error: Some("WKWebView JS probe timed out".to_string()),
                    blocking_dialog: None,
                    consecutive_cdp_timeouts: 1,
                    recent_diagnostics: vec!["WKWebView JS probe timed out after 3s".to_string()],
                    suggested_recovery: Some("hard_reload".to_string()),
                    profile_id: None,
                    isolated: Some(false),
                    summary: "WKWebView WebContent process did not respond within 3s.".to_string(),
                },
            }
        })
    }

    fn recover<'life0, 'life1, 'async_trait>(
        &'life0 self,
        action: &'life1 str,
    ) -> WkBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            match action.trim().to_ascii_lowercase().as_str() {
                "inspect" | "" => {
                    let report = self.health_report().await;
                    Ok(report.summary)
                }
                "dismiss_dialog" => match self.handle_js_dialog(false, None).await {
                    Ok(outcome) => Ok(format!(
                        "Dismissed WKWebView JavaScript dialog ({}).",
                        outcome.extracted_text.unwrap_or_default()
                    )),
                    Err(e) => Err(e),
                },
                "reload" => {
                    self.reload().await?;
                    Ok("Reloaded WKWebView tab.".to_string())
                }
                "hard_reload" | "restart_tab" => {
                    let id = self.shared.id;
                    let shared_clone = Arc::clone(&self.shared);
                    let fallback_url = {
                        let cur = self.shared.current_url.read().clone();
                        let t = cur.trim();
                        (!t.is_empty() && !t.eq_ignore_ascii_case("about:blank"))
                            .then(|| t.to_string())
                    };
                    if let Some(ref target) = fallback_url {
                        self.enforce_origin_policy(target)?;
                    }
                    let (tx, rx) = oneshot::channel::<Result<(), BotBrowserError>>();
                    run_on_main_thread(move || {
                        if !shared_clone.alive.load(Ordering::Acquire) {
                            let _ = tx.send(Err(BotBrowserError::Cdp(
                                "WKWebView is closed".to_string(),
                            )));
                            return;
                        }
                        WEBVIEW_REGISTRY.with(|reg| {
                            let map = reg.borrow();
                            let Some(handles) = map.get(&id) else {
                                let _ = tx.send(Err(BotBrowserError::Cdp(
                                    "WKWebView handle not registered".to_string(),
                                )));
                                return;
                            };
                            if handles.webview.is_null() {
                                let _ = tx.send(Err(BotBrowserError::Cdp(
                                    "WKWebView is null".to_string(),
                                )));
                                return;
                            }
                            unsafe {
                                let _: () = msg_send![handles.webview, stopLoading];
                                let url_obj: *mut Object = msg_send![handles.webview, URL];
                                let live = if url_obj.is_null() {
                                    String::new()
                                } else {
                                    let abs: *mut Object = msg_send![url_obj, absoluteString];
                                    nsstring_to_rust(abs)
                                };
                                let is_blank = live.trim().is_empty()
                                    || live.trim().eq_ignore_ascii_case("about:blank");
                                if is_blank {
                                    if let Some(ref target) = fallback_url {
                                        let ns_str = alloc_nsstring(target);
                                        let ns_url: *mut Object =
                                            msg_send![class!(NSURL), URLWithString: ns_str];
                                        let _: () = msg_send![ns_str, release];
                                        if !ns_url.is_null() {
                                            let req: *mut Object = msg_send![
                                                class!(NSURLRequest),
                                                requestWithURL: ns_url
                                            ];
                                            if !req.is_null() {
                                                let _: *mut Object =
                                                    msg_send![handles.webview, loadRequest: req];
                                                let _ = tx.send(Ok(()));
                                                return;
                                            }
                                        }
                                    }
                                }
                                let _: *mut Object = msg_send![handles.webview, reloadFromOrigin];
                            }
                            let _ = tx.send(Ok(()));
                        });
                    });
                    match tokio::time::timeout(DEFAULT_NAV_TIMEOUT, rx).await {
                        Ok(Ok(Ok(()))) => Ok("Hard-reloaded WKWebView tab from origin.".to_string()),
                        Ok(Ok(Err(e))) => Err(e),
                        Ok(Err(_)) => Err(BotBrowserError::Cdp(
                            "WKWebView hard_reload channel closed".to_string(),
                        )),
                        Err(_) => Err(BotBrowserError::Cdp(
                            "WKWebView hard_reload timed out".to_string(),
                        )),
                    }
                }
                other => Err(BotBrowserError::Cdp(format!(
                    "recovery action '{other}' is not supported by WkWebView backend"
                ))),
            }
        })
    }

    fn performance_metrics(&self) -> BrowserPerformanceMetrics {
        match self.telemetry.lock() {
            Ok(guard) => guard.snapshot(),
            Err(_) => BrowserPerformanceMetrics {
                backend: Some(BrowserBackendKind::WkWebView),
                ..Default::default()
            },
        }
    }

    fn click_locator_with_options<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        options: &'life2 ClickOptions,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.shared
                .last_action_started_ms
                .store(Utc::now().timestamp_millis(), Ordering::Release);
            let label = locator.display_label();
            self.ensure_alive()?;
            if locator.is_empty() {
                let err = BotBrowserError::LocatorNotFound("empty semantic locator".to_string());
                self.record_op("click_locator_with_options", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
            let js = build_wk_click_with_options_js(locator, options)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator = parse_wk_json_value(val, "click_locator_with_options")?;
            if !resolved.found || !resolved.acted {
                let err = BotBrowserError::LocatorNotFound(label.clone());
                self.record_op("click_locator_with_options", &label, started, false, Some(err.to_string()));
                return Err(err);
            }
            let duration_ms = self.record_op("click_locator_with_options", &label, started, true, None);
            Ok(ActionOutcome {
                ok: true,
                operation: "click_locator_with_options".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            })
        })
    }

    fn fill_locator_with_options<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        value: &'life2 str,
        options: &'life3 FillOptions,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            if locator.is_empty() {
                return Err(BotBrowserError::LocatorNotFound("empty semantic locator".to_string()));
            }
            if !options.is_secret && is_sensitive_locator_hint(locator) {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing non-secret fill into sensitive locator ({label})"
                )));
            }
            let js = build_wk_locator_fill_js(locator, value, options.is_secret, options.clear_first)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator = parse_wk_json_value(val, "fill_locator_with_options")?;
            if !resolved.found {
                return Err(BotBrowserError::LocatorNotFound(label));
            }
            if resolved.refused_sensitive || (!options.is_secret && resolved.is_sensitive) {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing non-secret fill into sensitive/password element ({label})"
                )));
            }
            if resolved.refused_disabled {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing fill into disabled element ({label})"
                )));
            }
            if resolved.refused_readonly {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing fill into readonly element ({label})"
                )));
            }
            if !resolved.acted {
                return Err(BotBrowserError::Cdp(format!(
                    "target element ({label}) is not an editable control"
                )));
            }
            let duration_ms = self.record_op("fill_locator_with_options", &label, started, true, None);
            Ok(ActionOutcome {
                ok: true,
                operation: "fill_locator_with_options".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            })
        })
    }

    fn select_options_multi<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        selections: &'life2 [SelectChoice],
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            let js = build_wk_select_options_multi_js(locator, selections)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator = parse_wk_json_value(val, "select_options_multi")?;
            if !resolved.found || !resolved.acted {
                return Err(BotBrowserError::LocatorNotFound(format!(
                    "could not match requested select option(s) on {label}"
                )));
            }
            let duration_ms = self.record_op("select_options_multi", &label, started, true, None);
            Ok(ActionOutcome {
                ok: true,
                operation: "select_options_multi".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: resolved.text,
            })
        })
    }

    fn scroll_target_into_view_or_container<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            let js = build_wk_scroll_target_into_view_js(locator)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator =
                parse_wk_json_value(val, "scroll_target_into_view_or_container")?;
            if !resolved.found {
                return Err(BotBrowserError::LocatorNotFound(label));
            }
            let duration_ms = self.record_op(
                "scroll_target_into_view_or_container",
                &label,
                started,
                true,
                None,
            );
            Ok(ActionOutcome {
                ok: true,
                operation: "scroll_target_into_view_or_container".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            })
        })
    }

    fn drag_locator<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        source: &'life1 SemanticLocator,
        target: &'life2 SemanticLocator,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let src = self.resolve_locator_internal(source, true, false).await?;
            let dst = self.resolve_locator_internal(target, true, false).await?;
            let (Some(fx), Some(fy), Some(tx), Some(ty)) =
                (src.center_x, src.center_y, dst.center_x, dst.center_y)
            else {
                return Err(BotBrowserError::Cdp(
                    "drag_locator could not resolve bounding coordinates".to_string(),
                ));
            };
            let js = build_wk_drag_coords_js(fx, fy, tx, ty);
            let _ = self.eval_js(&js).await?;
            let duration_ms = self.record_op(
                "drag_locator",
                format!("{} -> {}", source.display_label(), target.display_label()),
                started,
                true,
                None,
            );
            Ok(ActionOutcome {
                ok: true,
                operation: "drag_locator".to_string(),
                duration_ms,
                matched_strategy: dst.strategy,
                matched_selector: dst.selector,
                x: Some(tx),
                y: Some(ty),
                extracted_text: None,
            })
        })
    }

    fn drag_coords<'life0, 'async_trait>(
        &'life0 self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            if !from_x.is_finite() || !from_y.is_finite() || !to_x.is_finite() || !to_y.is_finite()
            {
                return Err(BotBrowserError::Cdp(
                    "drag_coords requires finite coordinates".to_string(),
                ));
            }
            let js = build_wk_drag_coords_js(from_x, from_y, to_x, to_y);
            let _ = self.eval_js(&js).await?;
            let duration_ms = self.record_op(
                "drag_coords",
                format!("({from_x},{from_y})->({to_x},{to_y})"),
                started,
                true,
                None,
            );
            Ok(ActionOutcome {
                ok: true,
                operation: "drag_coords".to_string(),
                duration_ms,
                matched_strategy: Some("coords".to_string()),
                matched_selector: None,
                x: Some(to_x),
                y: Some(to_y),
                extracted_text: None,
            })
        })
    }

    fn paste_rich_text<'life0, 'life1, 'life2, 'life3, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        text: &'life2 str,
        html: Option<&'life3 str>,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            if is_sensitive_locator_hint(locator) {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing paste_rich_text into sensitive locator ({label})"
                )));
            }
            let js = build_wk_paste_rich_text_js(locator, text, html)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator = parse_wk_json_value(val, "paste_rich_text")?;
            if !resolved.found {
                return Err(BotBrowserError::LocatorNotFound(label));
            }
            if resolved.refused_sensitive || resolved.is_sensitive {
                return Err(BotBrowserError::Cdp(format!(
                    "refusing paste_rich_text into sensitive element ({label})"
                )));
            }
            if !resolved.acted {
                return Err(BotBrowserError::Cdp(format!(
                    "paste_rich_text could not paste into ({label})"
                )));
            }
            let duration_ms = self.record_op("paste_rich_text", &label, started, true, None);
            Ok(ActionOutcome {
                ok: true,
                operation: "paste_rich_text".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            })
        })
    }

    fn stop_loading_and_probe<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<NavigationRecoveryReport, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let id = self.shared.id;
            let shared_clone = Arc::clone(&self.shared);
            let (tx, rx) = oneshot::channel::<()>();
            run_on_main_thread(move || {
                if shared_clone.alive.load(Ordering::Acquire) {
                    WEBVIEW_REGISTRY.with(|reg| {
                        if let Some(handles) = reg.borrow().get(&id) {
                            if !handles.webview.is_null() {
                                unsafe {
                                    let _: () = msg_send![handles.webview, stopLoading];
                                }
                            }
                        }
                    });
                }
                shared_clone.is_loading.store(false, Ordering::Release);
                let _ = tx.send(());
            });
            let _ = tokio::time::timeout(Duration::from_secs(2), rx).await;
            let url = self.current_url().await.unwrap_or_default();
            let committed = !url.trim().is_empty() && !url.eq_ignore_ascii_case("about:blank");
            Ok(NavigationRecoveryReport {
                committed,
                stopped: true,
                current_url: url,
            })
        })
    }

    fn evaluate_readonly_isolated<'life0, 'life1, 'async_trait>(
        &'life0 self,
        expression: &'life1 str,
    ) -> WkBoxFuture<'async_trait, Result<ReadOnlyEvalResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let wrapped = bot_browser::readonly_eval::build_readonly_proxy_eval_js(expression)?;
            let body = format!("return ({wrapped});");
            let raw = match call_async_js_with_shared(&self.shared, &body, true).await {
                Ok(v) => v,
                Err(_) => eval_js_with_shared(&self.shared, &wrapped).await?,
            };
            bot_browser::readonly_eval::parse_and_sanitize_readonly_eval(raw)
        })
    }

    fn page_fetch<'life0, 'life1, 'life2, 'life3, 'life4, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
        method: &'life2 str,
        headers: &'life3 HashMap<String, String>,
        body: Option<&'life4 str>,
    ) -> WkBoxFuture<'async_trait, Result<PageFetchResponse, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        'life3: 'async_trait,
        'life4: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let trimmed = url.trim();
            let allow_file = self.shared.allow_file_urls.load(Ordering::Acquire);
            validate_wk_navigation_url(trimmed, allow_file)?;
            let policy = self.origin_policy.read().clone();
            let allows = self.session_allowed_origins.read().clone();
            let active_url = self.shared.current_url.read().clone();
            let src_opt = (!active_url.trim().is_empty()).then_some(active_url.as_str());
            evaluate_wk_page_fetch_origin_policy(trimmed, src_opt, policy.as_ref(), &allows)?;
            let async_body =
                build_wk_page_fetch_async_body(trimmed, method, headers, body, 64 * 1024)?;
            let raw = call_async_js_with_shared(&self.shared, &async_body, false).await?;
            let resp: PageFetchResponse = parse_wk_json_value(raw, "page_fetch")?;
            let final_url = resp.url.trim();
            if final_url.is_empty() {
                let err = BotBrowserError::OriginDenied {
                    code: "missing_final_url".to_string(),
                    reason: "page_fetch response omitted authoritative final URL".to_string(),
                };
                self.record_op("page_fetch", trimmed, started, false, Some(err.to_string()));
                return Err(err);
            }
            if let Err(err) = validate_wk_navigation_url(final_url, allow_file)
                .and_then(|_| {
                    evaluate_wk_page_fetch_origin_policy(
                        final_url,
                        src_opt,
                        policy.as_ref(),
                        &allows,
                    )
                })
            {
                self.record_op("page_fetch", final_url, started, false, Some(err.to_string()));
                return Err(err);
            }
            self.record_op("page_fetch", trimmed, started, resp.ok, None);
            Ok(resp)
        })
    }

    fn wait_for_locator_state<'life0, 'life1, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        state: WaitElementState,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            if state == WaitElementState::Visible {
                return self.wait_for_locator(locator, timeout_ms).await;
            }
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            let deadline = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(timeout_ms.max(1)));
            loop {
                let probe = self.resolve_locator_internal(locator, false, false).await;
                let satisfied = match (state, &probe) {
                    (WaitElementState::Attached, Ok(_)) => true,
                    (WaitElementState::Detached, Err(BotBrowserError::LocatorNotFound(_))) => true,
                    (WaitElementState::Hidden, Ok(r)) => !r.visible,
                    (WaitElementState::Hidden, Err(BotBrowserError::LocatorNotFound(_))) => true,
                    (WaitElementState::Visible, Ok(r)) => r.visible,
                    _ => false,
                };
                if satisfied {
                    let (strategy, selector, cx, cy) = match probe {
                        Ok(r) => (r.strategy, r.selector, r.center_x, r.center_y),
                        Err(_) => (None, None, None, None),
                    };
                    let duration_ms =
                        self.record_op("wait_for_locator_state", &label, started, true, None);
                    return Ok(ActionOutcome {
                        ok: true,
                        operation: "wait_for_locator_state".to_string(),
                        duration_ms,
                        matched_strategy: strategy,
                        matched_selector: selector,
                        x: cx,
                        y: cy,
                        extracted_text: None,
                    });
                }
                if let Err(err) = probe {
                    if !matches!(err, BotBrowserError::LocatorNotFound(_)) {
                        return Err(err);
                    }
                }
                if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                    return Err(BotBrowserError::LocatorNotFound(format!(
                        "timed out after {timeout_ms}ms waiting for {label} to reach state {state:?}"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
    }

    fn wait_for_function<'life0, 'life1, 'async_trait>(
        &'life0 self,
        expression: &'life1 str,
        timeout_ms: u64,
        polling_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<ReadOnlyEvalResult, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let poll = Duration::from_millis(polling_ms.clamp(25, 2_000));
            let deadline = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(timeout_ms.max(1)));
            loop {
                let res = self.evaluate_readonly_isolated(expression).await?;
                let truthy = match &res.value {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
                    Value::String(s) => !s.is_empty(),
                    Value::Array(_) | Value::Object(_) => true,
                };
                if truthy {
                    return Ok(res);
                }
                if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_function".to_string(),
                        timeout_ms,
                    });
                }
                tokio::time::sleep(poll).await;
            }
        })
    }

    fn wait_for_url_match<'life0, 'life1, 'async_trait>(
        &'life0 self,
        pattern: &'life1 str,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<String, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let deadline = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(timeout_ms.max(1)));
            loop {
                let cur = self.current_url().await.unwrap_or_default();
                if url_matches_pattern(&cur, pattern)? {
                    return Ok(cur);
                }
                let Some(d) = deadline else {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_url_match".to_string(),
                        timeout_ms,
                    });
                };
                let now = tokio::time::Instant::now();
                if now >= d {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_url_match".to_string(),
                        timeout_ms,
                    });
                }
                let step = (d - now).min(Duration::from_millis(120));
                let notified = self.shared.nav_notify.notified();
                let _ = tokio::time::timeout(step, notified).await;
            }
        })
    }

    fn intercept_unexpected_file_chooser<'life0, 'async_trait>(
        &'life0 self,
        enabled: bool,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            if let Ok(mut q) = self.shared.file_chooser_queue.lock() {
                q.set_intercept_enabled(enabled);
            }
            Ok(())
        })
    }

    fn wait_for_file_chooser<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<FileChooserEvent, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            if let Ok(mut q) = self.shared.file_chooser_queue.lock() {
                q.set_intercept_enabled(true);
                if let Some(ev) = q.peek_latest_event() {
                    return Ok(ev);
                }
            }
            let deadline = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(timeout_ms.max(1)));
            loop {
                let notified = self.shared.file_chooser_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Ok(q) = self.shared.file_chooser_queue.lock() {
                    if let Some(ev) = q.peek_latest_event() {
                        return Ok(ev);
                    }
                }
                let Some(d) = deadline else {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_file_chooser".to_string(),
                        timeout_ms,
                    });
                };
                let now = tokio::time::Instant::now();
                if now >= d {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_file_chooser".to_string(),
                        timeout_ms,
                    });
                }
                let _ = tokio::time::timeout((d - now).min(Duration::from_millis(150)), notified).await;
            }
        })
    }

    fn set_file_chooser_files<'life0, 'life1, 'async_trait>(
        &'life0 self,
        backend_node_id: i64,
        verified_paths: &'life1 [PathBuf],
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let popped = self
                .shared
                .file_chooser_queue
                .lock()
                .ok()
                .and_then(|mut q| q.take_by_node_id(backend_node_id));
            let Some((_, mut handle)) = popped else {
                return Err(BotBrowserError::Cdp(
                    "No intercepted WKWebView file chooser pending".to_string(),
                ));
            };
            let paths_owned = verified_paths.to_vec();
            let (tx, rx) = oneshot::channel::<()>();
            run_on_main_thread(move || {
                unsafe {
                    handle.complete_on_main_thread(Some(&paths_owned));
                }
                let _ = tx.send(());
            });
            let _ = tokio::time::timeout(Duration::from_secs(3), rx).await;
            let duration_ms = self.record_op(
                "set_file_chooser_files",
                format!("{} file(s)", verified_paths.len()),
                started,
                true,
                None,
            );
            Ok(ActionOutcome {
                ok: true,
                operation: "set_file_chooser_files".to_string(),
                duration_ms,
                matched_strategy: Some("wk_open_panel".to_string()),
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        })
    }

    fn upload_sandboxed_files<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        verified_paths: &'life2 [PathBuf],
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            if verified_paths.is_empty() {
                return Err(BotBrowserError::Cdp(
                    "upload_sandboxed_files requires at least one verified path".to_string(),
                ));
            }
            if let Ok(drop_js) = build_wk_drop_files_js(locator, verified_paths) {
                if let Ok(val) = self.eval_js(&drop_js).await {
                    if let Ok(resolved) = parse_wk_json_value::<ResolvedWkLocator>(val, "upload_sandboxed_files") {
                        if resolved.found && resolved.acted {
                            let duration_ms =
                                self.record_op("upload_sandboxed_files", &label, started, true, None);
                            return Ok(ActionOutcome {
                                ok: true,
                                operation: "upload_sandboxed_files".to_string(),
                                duration_ms,
                                matched_strategy: resolved.strategy,
                                matched_selector: resolved.selector,
                                x: resolved.center_x,
                                y: resolved.center_y,
                                extracted_text: None,
                            });
                        }
                    }
                }
            }
            // Fallback for large files (>16 MiB) or indirect button triggers: pre-arm NSOpenPanel
            // completion with verified NSURLs and click the upload trigger!
            if let Ok(mut q) = self.shared.file_chooser_queue.lock() {
                q.arm_next_paths(verified_paths.to_vec());
            }
            let click_res = self.click_locator(locator).await;
            if click_res.is_err() {
                if let Ok(mut q) = self.shared.file_chooser_queue.lock() {
                    let _ = q.take_armed_paths();
                }
            }
            click_res
        })
    }

    fn drop_sandboxed_files<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        locator: &'life1 SemanticLocator,
        verified_paths: &'life2 [PathBuf],
    ) -> WkBoxFuture<'async_trait, Result<ActionOutcome, BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            let label = locator.display_label();
            self.ensure_alive()?;
            let js = build_wk_drop_files_js(locator, verified_paths)?;
            let val = self.eval_js(&js).await?;
            let resolved: ResolvedWkLocator = parse_wk_json_value(val, "drop_sandboxed_files")?;
            if !resolved.found || !resolved.acted {
                return Err(BotBrowserError::LocatorNotFound(label));
            }
            let duration_ms = self.record_op("drop_sandboxed_files", &label, started, true, None);
            Ok(ActionOutcome {
                ok: true,
                operation: "drop_sandboxed_files".to_string(),
                duration_ms,
                matched_strategy: resolved.strategy,
                matched_selector: resolved.selector,
                x: resolved.center_x,
                y: resolved.center_y,
                extracted_text: None,
            })
        })
    }

    fn trigger_browser_download<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        url: &'life1 str,
        suggested_filename: Option<&'life2 str>,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let trimmed = url.trim();
            if !browser_policy::download_url_allowed(trimmed) {
                return Err(BotBrowserError::InvalidOrigin(format!(
                    "download URL is not allowed: {trimmed}"
                )));
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                let policy = self.origin_policy.read().clone();
                let allows = self.session_allowed_origins.read().clone();
                let active_url = self.shared.current_url.read().clone();
                let src_opt = (!active_url.trim().is_empty()).then_some(active_url.as_str());
                evaluate_wk_page_fetch_origin_policy(trimmed, src_opt, policy.as_ref(), &allows)?;
            }
            self.shared
                .last_action_started_ms
                .store(Utc::now().timestamp_millis(), Ordering::Release);
            let js = build_wk_trigger_download_js(trimmed, suggested_filename)?;
            let _ = self.eval_js(&js).await?;
            self.record_op("trigger_browser_download", trimmed, started, true, None);
            Ok(())
        })
    }

    fn wait_for_download<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<SandboxDownloadRecord, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let started = Instant::now();
            self.ensure_alive()?;
            let now_ms = Utc::now().timestamp_millis();
            let last_action_ms = self.shared.last_action_started_ms.load(Ordering::Acquire);
            let recency_cutoff_ms = Some(last_action_ms.max(now_ms.saturating_sub(2_500)));

            let (baseline_completed, baseline_failed, initial_progress_ms) = {
                let guard = self
                    .shared
                    .download_tracker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(rec) = guard.find_new_completed(&std::collections::HashSet::new(), recency_cutoff_ms) {
                    self.record_op("wait_for_download", &rec.file_name, started, true, None);
                    return Ok(rec);
                }
                (
                    guard.snapshot_completed_ids(),
                    guard.snapshot_failed_ids(),
                    guard.last_progress_at_ms(),
                )
            };

            let stall_window = Duration::from_millis(timeout_ms.max(1));
            let hard_ceiling = tokio::time::Instant::now()
                + Duration::from_millis(timeout_ms.saturating_mul(3).clamp(30_000, 300_000));
            let mut stall_deadline = tokio::time::Instant::now() + stall_window;
            let mut last_seen_progress_ms = initial_progress_ms;

            loop {
                let notified = self.shared.downloads_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                if !self.shared.alive.load(Ordering::Acquire) {
                    return Err(BotBrowserError::Cdp(
                        "WKWebView closed while waiting for download".to_string(),
                    ));
                }

                {
                    let guard = self
                        .shared
                        .download_tracker
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if let Some(rec) = guard.find_new_completed(&baseline_completed, None) {
                        self.record_op("wait_for_download", &rec.file_name, started, true, None);
                        return Ok(rec);
                    }
                    if let Some(err_msg) = guard.find_new_failed(&baseline_failed) {
                        let err = BotBrowserError::Cdp(format!("WKWebView download failed: {err_msg}"));
                        self.record_op("wait_for_download", "failed", started, false, Some(err.to_string()));
                        return Err(err);
                    }
                    let prog_ms = guard.last_progress_at_ms();
                    if guard.has_in_progress() && prog_ms > last_seen_progress_ms {
                        last_seen_progress_ms = prog_ms;
                        stall_deadline = (tokio::time::Instant::now() + stall_window).min(hard_ceiling);
                    }
                }

                let now = tokio::time::Instant::now();
                let effective_deadline = stall_deadline.min(hard_ceiling);
                if now >= effective_deadline {
                    let err = BotBrowserError::SidecarTimeout {
                        method: "wait_for_download".to_string(),
                        timeout_ms,
                    };
                    self.record_op("wait_for_download", "timeout", started, false, Some(err.to_string()));
                    return Err(err);
                }
                let step = (effective_deadline - now).min(Duration::from_millis(150));
                let _ = tokio::time::timeout(step, notified).await;
            }
        })
    }

    fn wait_for_popup<'life0, 'async_trait>(
        &'life0 self,
        timeout_ms: u64,
    ) -> WkBoxFuture<'async_trait, Result<PopupEvent, BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.ensure_alive()?;
            let cutoff_ms = Utc::now().timestamp_millis().saturating_sub(1_000);
            let deadline = tokio::time::Instant::now()
                .checked_add(Duration::from_millis(timeout_ms.max(1)));
            loop {
                let notified = self.shared.popup_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let Ok(mut pq) = self.shared.popup_queue.lock() {
                    if let Some(ev) = pq.pop_since(cutoff_ms) {
                        return Ok(ev);
                    }
                }
                let Some(d) = deadline else {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_popup".to_string(),
                        timeout_ms,
                    });
                };
                let now = tokio::time::Instant::now();
                if now >= d {
                    return Err(BotBrowserError::SidecarTimeout {
                        method: "wait_for_popup".to_string(),
                        timeout_ms,
                    });
                }
                let _ = tokio::time::timeout((d - now).min(Duration::from_millis(150)), notified).await;
            }
        })
    }

    fn active_js_dialog(&self) -> Option<JsDialogState> {
        let q = self.shared.pending_dialogs.lock().ok()?;
        let info = q.peek_active()?;
        Some(JsDialogState {
            dialog_type: info.kind.as_str().to_string(),
            message: info.message.clone(),
            url: Some(self.shared.current_url.read().clone()),
            default_prompt: info.default_text.clone(),
            has_browser_handler: true,
            opened_at_ms: Utc::now().timestamp_millis(),
        })
    }

    fn take_recent_popups(&self) -> Vec<PopupEvent> {
        self.shared
            .popup_queue
            .lock()
            .map(|mut pq| pq.drain_all())
            .unwrap_or_default()
    }

    fn bind_sandbox(&self, sandbox: Arc<SessionSandbox>) {
        *self.shared.session_sandbox.write() = Some(sandbox);
    }

    fn bound_sandbox(&self) -> Option<Arc<SessionSandbox>> {
        self.shared.session_sandbox.read().clone()
    }

    fn close<'life0, 'async_trait>(
        &'life0 self,
    ) -> WkBoxFuture<'async_trait, Result<(), BotBrowserError>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.shared.alive.store(false, Ordering::Release);
            self.shared.ai_controlling.store(false, Ordering::Release);
            self.shared.nav_notify.notify_waiters();
            self.shared.downloads_notify.notify_waiters();
            self.shared.popup_notify.notify_waiters();
            self.shared.file_chooser_notify.notify_waiters();
            let pending = {
                let mut q = self
                    .shared
                    .pending_dialogs
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.drain_all()
            };
            let pending_choosers = {
                let mut q = self
                    .shared
                    .file_chooser_queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                q.drain_all()
            };
            if !pending.is_empty() || !pending_choosers.is_empty() {
                run_on_main_thread(move || {
                    for (_, mut handle) in pending {
                        unsafe {
                            handle.complete_on_main_thread(false, None);
                        }
                    }
                    for (_, mut handle) in pending_choosers {
                        unsafe {
                            handle.complete_on_main_thread(None);
                        }
                    }
                });
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miniapp_http_response_error_flags_gateway_and_empty_failures_only_for_miniapp_main_frame() {
        assert!(miniapp_http_response_error(true, true, 200, 1024).is_none());
        assert!(miniapp_http_response_error(true, true, 302, 0).is_none());
        assert!(miniapp_http_response_error(true, false, 502, 0).is_none());
        assert!(miniapp_http_response_error(false, true, 502, 0).is_none());
        assert!(miniapp_http_response_error(false, true, 404, 0).is_none());
        // Interactive 401/403 HTML pages with non-empty or chunked (-1) bodies remain visible.
        assert!(miniapp_http_response_error(true, true, 403, -1).is_none());
        assert!(miniapp_http_response_error(true, true, 401, 512).is_none());
        // Empty 4xx, 404, and all 5xx main-frame MiniApp responses fail fast with HTTP diagnostics.
        assert!(miniapp_http_response_error(true, true, 403, 0)
            .is_some_and(|e| e.contains("HTTP 403")));
        assert!(miniapp_http_response_error(true, true, 404, 256)
            .is_some_and(|e| e.contains("HTTP 404")));
        assert!(miniapp_http_response_error(true, true, 502, -1)
            .is_some_and(|e| e.contains("HTTP 502") && e.contains("Bad Gateway")));
        assert!(miniapp_http_response_error(true, true, 504, 0)
            .is_some_and(|e| e.contains("HTTP 504") && e.contains("Gateway Timeout")));
    }

    #[test]
    fn shared_state_emit_navigation_failed_queues_error_and_clears_loading() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = SharedWebViewState::new(999, &WkWebViewConfig::miniapp_default(), tx);
        assert!(state.is_miniapp_surface);
        state.is_loading.store(true, Ordering::Release);
        state.emit_navigation_failed("http://34.46.77.133", "timed out".to_string());
        assert!(!state.is_loading.load(Ordering::Acquire));
        assert_eq!(state.last_nav_error.read().as_deref(), Some("timed out"));
        assert!(rx.try_recv().is_ok());
        let events: Vec<WkWebViewEvent> = state
            .event_queue
            .lock()
            .expect("lock queue")
            .drain(..)
            .collect();
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0],
            WkWebViewEvent::NavigationFailed { url, error }
                if url == "http://34.46.77.133" && error == "timed out"
        ));
        assert!(matches!(
            &events[1],
            WkWebViewEvent::LoadingChanged { is_loading: false }
        ));
    }

    #[test]
    fn shared_state_push_event_coalesces_burst_wakeups_and_rearms_after_drain() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = SharedWebViewState::new(1001, &WkWebViewConfig::miniapp_default(), tx);

        for i in 0..32 {
            state.push_event(WkWebViewEvent::FabushiHostRpc {
                request_json: format!(r#"{{"id":"req-{i}"}}"#),
            });
        }
        assert!(rx.try_recv().is_ok(), "first burst event must trigger wakeup");
        assert!(
            rx.try_recv().is_err(),
            "subsequent burst events before drain must coalesce into a single wakeup"
        );
        assert!(state.wakeup_pending.load(Ordering::Acquire));

        let drained = state.drain_queued_events();
        assert_eq!(drained.len(), 32);
        assert!(!state.wakeup_pending.load(Ordering::Acquire));

        state.push_event(WkWebViewEvent::FabushiHostRpc {
            request_json: r#"{"id":"req-32"}"#.to_string(),
        });
        assert!(
            rx.try_recv().is_ok(),
            "push after drain_queued_events must re-arm wakeup"
        );
        assert_eq!(state.drain_queued_events().len(), 1);
    }

    #[test]
    fn scene_slot_isolated_config_and_shared_state_invariants() {
        let cfg0 = WkWebViewConfig::scene_slot_isolated(0);
        let cfg1 = WkWebViewConfig::scene_slot_isolated(1);
        assert!(!cfg0.non_persistent_data_store);
        assert!(!cfg0.ephemeral);
        assert!(cfg0.disable_inactive_throttling);
        assert!(cfg0.is_scene_slot);
        assert!(!cfg0.require_isolated_data_store);
        assert!(!cfg0.inject_telegram_proxy);
        assert!(cfg0.disable_navigation_gestures);
        assert_eq!(cfg0.profile_id.as_deref(), Some("fabushi:scenes-slot-v2-0"));
        assert_eq!(cfg1.profile_id.as_deref(), Some("fabushi:scenes-slot-v2-1"));
        assert_ne!(cfg0.profile_id, cfg1.profile_id);

        let pooled = WkWebViewConfig::scene_loopback_pooled();
        assert!(!pooled.non_persistent_data_store);
        assert!(pooled.disable_inactive_throttling);
        assert!(pooled.is_scene_slot);
        assert!(!pooled.require_isolated_data_store);

        let (tx, _rx) = mpsc::unbounded_channel();
        let scene_state = SharedWebViewState::new(2001, &cfg0, tx);
        assert!(scene_state.is_scene_slot);
        assert!(!scene_state.is_miniapp_surface);
        assert!(!scene_state.require_user_click_for_focus.load(Ordering::Acquire));
        assert!(!scene_state.scene_interactive.load(Ordering::Acquire));
        assert!(!scene_state.desired_media_suspended.load(Ordering::Acquire));
        assert!(!scene_state.media_suspended_applied.load(Ordering::Acquire));

        let (tx2, _rx2) = mpsc::unbounded_channel();
        let miniapp_state = SharedWebViewState::new(2002, &WkWebViewConfig::miniapp_default(), tx2);
        assert!(!miniapp_state.is_scene_slot);
        assert!(miniapp_state.is_miniapp_surface);
        assert!(miniapp_state.scene_interactive.load(Ordering::Acquire));

        assert_ne!(SceneSlotPresentation::Active, SceneSlotPresentation::Prewarming);
        assert_ne!(SceneSlotPresentation::Prewarming, SceneSlotPresentation::Parked);
        assert_ne!(SceneSlotPresentation::WarmStandby, SceneSlotPresentation::Parked);
        assert_eq!(scene_slot_presentation_role_code(SceneSlotPresentation::Active), 0);
        assert_eq!(scene_slot_presentation_role_code(SceneSlotPresentation::Prewarming), 1);
        assert_eq!(scene_slot_presentation_role_code(SceneSlotPresentation::Parked), 2);
        assert_eq!(scene_slot_presentation_role_code(SceneSlotPresentation::WarmStandby), 3);
    }

    #[test]
    fn scene_bridge_xpc_url_filter_and_deck_cstring_hygiene() {
        assert!(is_loopback_scene_bridge_url("http://127.0.0.1:42421/s/tok/fapp/world"));
        assert!(is_loopback_scene_bridge_url("http://localhost:8080/scene"));
        assert!(is_loopback_scene_bridge_url("http://[::1]:9000/scene"));
        assert!(is_loopback_scene_bridge_url("fabushi-app://local.world/index.html"));
        assert!(!is_loopback_scene_bridge_url("https://example.com/evil"));
        assert!(!is_loopback_scene_bridge_url("http://127.0.0.1:80@evil.com/scene"));
        assert!(!is_loopback_scene_bridge_url("http://localhost@evil.com/scene"));
        assert!(!is_loopback_scene_bridge_url("fabushi-app://user@evil/index.html"));
        assert!(!is_loopback_scene_bridge_url("javascript:alert(1)"));
        assert!(!is_loopback_scene_bridge_url(""));

        assert!(sanitize_opt_c_string(None).is_none());
        assert!(sanitize_opt_c_string(Some("   ")).is_none());
        assert_eq!(
            sanitize_opt_c_string(Some("World\0XXL")).unwrap().to_str().unwrap(),
            "WorldXXL"
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = SharedWebViewState::new(2003, &WkWebViewConfig::scene_slot_isolated(0), tx);
        state.push_event(WkWebViewEvent::SceneBridgeJson {
            payload_json: r#"{"kind":"first_frame_ready","slug":"world-slices-xxl"}"#.to_string(),
        });
        assert!(rx.try_recv().is_ok());
        let events = state.drain_queued_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            WkWebViewEvent::SceneBridgeJson { payload_json }
                if payload_json.contains("first_frame_ready")
        ));
    }

    #[test]
    fn wk_cookie_host_only_origin_url_and_samesite_contract() {
        let mut wx_sid = BrowserCookie::new("slave_sid", "sid_live", ".mp.weixin.qq.com");
        wx_sid.secure = true;
        wx_sid.http_only = true;
        wx_sid.same_site = Some(SameSitePolicy::Lax);
        validate_and_normalize_wk_cookie(&mut wx_sid).expect("normalize WeChat slave_sid");
        assert!(wx_sid.host_only, "WeChat MP slave_sid must normalize to host_only");
        assert_eq!(wx_sid.domain, "mp.weixin.qq.com");
        assert_eq!(wk_ns_cookie_domain(&wx_sid), "mp.weixin.qq.com");
        assert_eq!(
            wk_ns_cookie_origin_url(&wx_sid).as_deref(),
            Some("https://mp.weixin.qq.com/")
        );

        let mut domain_cookie = BrowserCookie::new("auth_token", "tok_x", ".x.com");
        domain_cookie.secure = true;
        domain_cookie.host_only = false;
        validate_and_normalize_wk_cookie(&mut domain_cookie).expect("normalize domain cookie");
        assert!(!domain_cookie.host_only);
        assert_eq!(wk_ns_cookie_domain(&domain_cookie), ".x.com");
        assert!(wk_ns_cookie_origin_url(&domain_cookie).is_none());

        assert_eq!(wk_ns_cookie_same_site_value(SameSitePolicy::Lax), Some("Lax"));
        assert_eq!(
            wk_ns_cookie_same_site_value(SameSitePolicy::Strict),
            Some("Strict")
        );
        assert_eq!(wk_ns_cookie_same_site_value(SameSitePolicy::None), None);
    }
}
