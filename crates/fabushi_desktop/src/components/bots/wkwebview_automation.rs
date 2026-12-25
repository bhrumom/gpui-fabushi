//! Cross-platform pure-Rust automation helpers for macOS native `WKWebView` (`WkWebViewBackend`):
//! - Canonical macOS `NSEvent` key parameter mapping via `bot_browser::resolve_key_chord`
//! - Trusted-key probe + repaired JS `KeyboardEvent` / `InputEvent` / default-action builders
//! - Shadow-DOM & same-origin iframe deep `activeElement` refocus and editable-wrapper unwrapping
//! - Non-blocking JS dialog queue (`alert` / `confirm` / `prompt`) & focus-yield policy
//! - Snapshot v2 (`snapshot_rev`, `viewport_overflow_hint`, `stable_locator`, `compact_tree`)
//!
//! Kept free of `#[cfg(target_os = "macos")]` and `unsafe` so every code path is compiled and
//! unit-tested on Linux CI as well as macOS arm64.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use bot_browser::types::BotBrowserError;
use bot_browser::{
    BrowserDownloadedFile, BrowserMediaElementInfo, BrowserSnapshot, ClickOptions,
    FileChooserEvent, KeyEventKind, KeyInputEvent, PointerButton, PopupEvent, ResolvedKeySpec,
    SandboxDownloadRecord, SelectChoice, SemanticLocator, SnapshotCaptureOptions,
    ViewportScrollMetrics, format_viewport_overflow_hint, resolve_key_chord,
};
use serde::{Deserialize, Serialize};

/// macOS `NSEventModifierFlags` bit values matching AppKit `NSEvent.h`.
pub const NS_EVENT_MODIFIER_SHIFT: usize = 1 << 17;
pub const NS_EVENT_MODIFIER_CONTROL: usize = 1 << 18;
pub const NS_EVENT_MODIFIER_OPTION: usize = 1 << 19;
pub const NS_EVENT_MODIFIER_COMMAND: usize = 1 << 20;
pub const NS_EVENT_MODIFIER_NUMERIC_PAD: usize = 1 << 21;
pub const NS_EVENT_MODIFIER_FUNCTION: usize = 1 << 23;

/// macOS `NSEventType` enum values matching AppKit `NSEvent.h`.
pub const NS_EVENT_TYPE_KEY_DOWN: usize = 10;
pub const NS_EVENT_TYPE_KEY_UP: usize = 11;

/// Pure-Rust parameters needed to construct a genuine AppKit `NSEvent` key down/up pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WkNativeKeyParams {
    pub characters: String,
    pub characters_ignoring_modifiers: String,
    pub mac_key_code: u16,
    pub modifier_flags: usize,
    pub is_enter: bool,
}

/// Converts CDP modifier bitmask (`Alt=1, Control=2, Meta=4, Shift=8`) to macOS `NSEventModifierFlags`.
pub fn cdp_modifiers_to_ns_event_flags(modifiers: u8) -> usize {
    let mut flags = 0usize;
    if (modifiers & 1) != 0 {
        flags |= NS_EVENT_MODIFIER_OPTION;
    }
    if (modifiers & 2) != 0 {
        flags |= NS_EVENT_MODIFIER_CONTROL;
    }
    if (modifiers & 4) != 0 {
        flags |= NS_EVENT_MODIFIER_COMMAND;
    }
    if (modifiers & 8) != 0 {
        flags |= NS_EVENT_MODIFIER_SHIFT;
    }
    flags
}

/// Maps a canonical [`ResolvedKeySpec`] into macOS AppKit `NSEvent` parameters.
///
/// Returns `None` for non-ASCII / IME text or keys without an authoritative macOS virtual keyCode
/// so callers never fabricate `mac_key_code = 0` (`kVK_ANSI_A`).
pub fn build_native_key_params(spec: &ResolvedKeySpec) -> Option<WkNativeKeyParams> {
    if spec.needs_insert_text {
        return None;
    }
    let mac_key_code = spec.mac_key_code?;
    let mut modifier_flags = cdp_modifiers_to_ns_event_flags(spec.modifiers);

    let (characters, characters_ignoring_modifiers) = match spec.key.as_str() {
        "Enter" => ("\r".to_string(), "\r".to_string()),
        "Tab" => ("\t".to_string(), "\t".to_string()),
        "Escape" => ("\u{1b}".to_string(), "\u{1b}".to_string()),
        "Backspace" => ("\u{7f}".to_string(), "\u{7f}".to_string()),
        "Delete" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f728}".to_string(), "\u{f728}".to_string())
        }
        "ArrowUp" => {
            modifier_flags |= NS_EVENT_MODIFIER_NUMERIC_PAD | NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f700}".to_string(), "\u{f700}".to_string())
        }
        "ArrowDown" => {
            modifier_flags |= NS_EVENT_MODIFIER_NUMERIC_PAD | NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f701}".to_string(), "\u{f701}".to_string())
        }
        "ArrowLeft" => {
            modifier_flags |= NS_EVENT_MODIFIER_NUMERIC_PAD | NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f702}".to_string(), "\u{f702}".to_string())
        }
        "ArrowRight" => {
            modifier_flags |= NS_EVENT_MODIFIER_NUMERIC_PAD | NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f703}".to_string(), "\u{f703}".to_string())
        }
        "Home" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f729}".to_string(), "\u{f729}".to_string())
        }
        "End" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f72b}".to_string(), "\u{f72b}".to_string())
        }
        "PageUp" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f72c}".to_string(), "\u{f72c}".to_string())
        }
        "PageDown" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f72d}".to_string(), "\u{f72d}".to_string())
        }
        "F1" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f704}".to_string(), "\u{f704}".to_string())
        }
        "F2" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f705}".to_string(), "\u{f705}".to_string())
        }
        "F3" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f706}".to_string(), "\u{f706}".to_string())
        }
        "F4" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f707}".to_string(), "\u{f707}".to_string())
        }
        "F5" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f708}".to_string(), "\u{f708}".to_string())
        }
        "F6" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f709}".to_string(), "\u{f709}".to_string())
        }
        "F7" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70a}".to_string(), "\u{f70a}".to_string())
        }
        "F8" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70b}".to_string(), "\u{f70b}".to_string())
        }
        "F9" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70c}".to_string(), "\u{f70c}".to_string())
        }
        "F10" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70d}".to_string(), "\u{f70d}".to_string())
        }
        "F11" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70e}".to_string(), "\u{f70e}".to_string())
        }
        "F12" => {
            modifier_flags |= NS_EVENT_MODIFIER_FUNCTION;
            ("\u{f70f}".to_string(), "\u{f70f}".to_string())
        }
        " " => (" ".to_string(), " ".to_string()),
        _ => {
            let chars = spec
                .text
                .clone()
                .or_else(|| spec.unmodified_text.clone())
                .unwrap_or_else(|| {
                    if spec.key.chars().count() == 1 {
                        spec.key.clone()
                    } else {
                        String::new()
                    }
                });
            let unmod = spec
                .unmodified_text
                .clone()
                .unwrap_or_else(|| chars.clone());
            (chars, unmod)
        }
    };

    Some(WkNativeKeyParams {
        characters,
        characters_ignoring_modifiers,
        mac_key_code,
        modifier_flags,
        is_enter: spec.is_enter,
    })
}

/// Returns `true` when yielding host focus or hiding a `WKWebView` should blur the webpage's
/// `document.activeElement`.
///
/// While `ai_controlling` is `true`, we still yield macOS `NSWindow.firstResponder` cleanly back
/// to GPUI so the user can type in chat/address bars, but we MUST NOT run
/// `document.activeElement.blur()` inside the webpage — otherwise GPUI overlays/popovers wipe the
/// bot's focused `<input>` right before `browser_press_key("Enter")`.
pub fn should_blur_wkwebview_dom_on_focus_yield(ai_controlling: bool) -> bool {
    !ai_controlling
}

/// Returns whether user clicks inside a visible native `WKWebView` should be permitted to claim
/// `NSWindow.firstResponder`, mirroring `BrowserWorkspace::sync_cdp_surface_interactivity`.
pub fn should_allow_wkwebview_user_focus(
    visible: bool,
    drag_passthrough: bool,
    popover_passthrough: bool,
    has_focused_text_input: bool,
    ai_controlling: bool,
) -> bool {
    visible
        && !drag_passthrough
        && !popover_passthrough
        && !has_focused_text_input
        && !ai_controlling
}

/// Returns `true` when `WKUIDelegate` JS dialogs (`alert`/`confirm`/`prompt`) must be captured
/// non-blockingly into [`WkJsDialogQueue`] instead of calling synchronous `[NSAlert runModal]` on
/// the AppKit main thread.
pub fn should_queue_js_dialog_non_blocking(
    ai_automated: bool,
    headless_or_offline: bool,
) -> bool {
    ai_automated || headless_or_offline
}

/// Defense-in-depth origin policy guard for `WkWebViewBackend` agent-driven navigations.
///
/// Permits `about:blank`, pinned `fabushi-app://` miniapp URIs, and explicitly allowed `file://`
/// URIs, and enforces `bot_browser::validate_and_canonicalize_navigation_url` for all other URLs
/// whenever an `OriginPolicyConfig` is active on the backend.
pub fn evaluate_wk_backend_origin_policy(
    url: &str,
    allow_file_urls: bool,
    policy: Option<&browser_policy::OriginPolicyConfig>,
    session_allowed_origins: &[String],
) -> Result<(), BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("fabushi-app://") {
        return Ok(());
    }
    if allow_file_urls && lower.starts_with("file://") {
        return Ok(());
    }
    let Some(policy_cfg) = policy else {
        return Ok(());
    };
    bot_browser::validate_and_canonicalize_navigation_url(
        trimmed,
        Some(policy_cfg),
        session_allowed_origins,
    )
    .map(|_| ())
}

/// Kind of page-authored JavaScript dialog captured by `WKUIDelegate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WkJsDialogKind {
    Alert,
    Confirm,
    Prompt,
}

impl WkJsDialogKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alert => "alert",
            Self::Confirm => "confirm",
            Self::Prompt => "prompt",
        }
    }
}

/// Metadata describing a queued page-authored JS dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WkPendingDialogInfo {
    pub kind: WkJsDialogKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_text: Option<String>,
}

impl WkPendingDialogInfo {
    pub fn summary(&self) -> String {
        let msg = self.message.trim();
        if msg.is_empty() {
            format!("JavaScript {} dialog", self.kind.as_str())
        } else {
            format!("{}: {}", self.kind.as_str(), msg)
        }
    }
}

/// Non-blocking queue of pending `WKUIDelegate` JS dialogs parameterized by a completion handle `H`
/// (on macOS: heap-copied ObjC completion block; in cross-platform tests: Rust callback/token).
///
/// Guarantees every queued handle is explicitly returned on displacement, resolution, or teardown
/// so WebKit completion handlers are ALWAYS invoked exactly once and never leaked.
#[derive(Debug)]
pub struct WkJsDialogQueue<H> {
    items: VecDeque<(WkPendingDialogInfo, H)>,
    max_pending: usize,
}

impl<H> Default for WkJsDialogQueue<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> WkJsDialogQueue<H> {
    pub fn new() -> Self {
        Self {
            items: VecDeque::new(),
            max_pending: 4,
        }
    }

    pub fn push(
        &mut self,
        info: WkPendingDialogInfo,
        handle: H,
    ) -> Option<(WkPendingDialogInfo, H)> {
        let displaced = if self.items.len() >= self.max_pending {
            self.items.pop_front()
        } else {
            None
        };
        self.items.push_back((info, handle));
        displaced
    }

    pub fn take_active(&mut self) -> Option<(WkPendingDialogInfo, H)> {
        self.items.pop_front()
    }

    pub fn drain_all(&mut self) -> Vec<(WkPendingDialogInfo, H)> {
        self.items.drain(..).collect()
    }

    pub fn active_summary(&self) -> Option<String> {
        self.items.front().map(|(info, _)| info.summary())
    }

    pub fn peek_active(&self) -> Option<&WkPendingDialogInfo> {
        self.items.front().map(|(info, _)| info)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Result read back from the one-shot `window.__fabushiKeyProbe` capture sentinel after native
/// AppKit `NSEvent` delivery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct WkKeyProbeResult {
    #[serde(default)]
    pub probe_present: bool,
    #[serde(default)]
    pub seen_trusted: bool,
    #[serde(default)]
    pub default_prevented: bool,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub key_code: Option<u32>,
    #[serde(default)]
    pub active_tag: Option<String>,
    #[serde(default)]
    pub active_id: Option<String>,
    #[serde(default)]
    pub active_role: Option<String>,
    #[serde(default)]
    pub active_editable: bool,
}

/// Evaluates post-Stage-1 native `NSEvent` observations to determine whether WebKit already
/// handled the key press (so Stage 2 JS fallback MUST be skipped to avoid double-Enter or
/// hanging on a dialog/navigation).
#[allow(clippy::too_many_arguments)]
pub fn should_skip_wk_key_fallback_after_native(
    pre_nav_seq: u64,
    post_nav_seq: u64,
    pre_url: &str,
    post_url: &str,
    pre_loading: bool,
    post_loading: bool,
    pre_dialog_len: usize,
    post_dialog_len: usize,
    probe: Option<&WkKeyProbeResult>,
) -> Option<&'static str> {
    if post_dialog_len > pre_dialog_len {
        return Some("native_dialog_triggered");
    }
    if post_nav_seq != pre_nav_seq || post_url != pre_url || (!pre_loading && post_loading) {
        return Some("native_nav_triggered");
    }
    if let Some(p) = probe {
        if p.seen_trusted {
            return Some("native_nsevent_trusted");
        }
        if !p.probe_present {
            return Some("native_probe_unloaded");
        }
    }
    None
}

/// Result returned by [`build_wk_fallback_press_key_js`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct WkFallbackKeyResult {
    #[serde(default)]
    pub dispatched: bool,
    #[serde(default)]
    pub default_prevented: bool,
    #[serde(default)]
    pub triggered_default_action: Option<String>,
    #[serde(default)]
    pub active_tag: Option<String>,
    #[serde(default)]
    pub active_id: Option<String>,
    #[serde(default)]
    pub active_role: Option<String>,
    #[serde(default)]
    pub active_editable: bool,
}

/// Result returned by [`build_wk_refocus_for_key_js`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct WkRefocusResult {
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub refocused_from_last: bool,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub editable: bool,
    #[serde(default)]
    pub has_focus: bool,
}

fn js_str_lit(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Shared JS snippet defining `getDeepActiveElement()` and `isEditableEl(el)` across Shadow DOM
/// and same-origin iframes.
const WK_DEEP_ACTIVE_HELPER_JS: &str = r####"
  function isEditableEl(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "textarea" || tag === "select") return true;
    if (tag === "input") {
      const tp = String(el.getAttribute("type") || el.type || "text").toLowerCase();
      return !["hidden", "button", "submit", "reset", "checkbox", "radio", "image", "file", "range", "color"].includes(tp);
    }
    if (el.isContentEditable) return true;
    const ce = el.getAttribute && el.getAttribute("contenteditable");
    if (ce !== null && ce !== "false") return true;
    const role = String((el.getAttribute && el.getAttribute("role")) || "").toLowerCase();
    return role === "textbox" || role === "searchbox" || role === "combobox";
  }

  function getDeepActiveElement() {
    let cur = document.activeElement;
    let guard = 0;
    while (cur && guard < 16) {
      guard++;
      if (cur.shadowRoot && cur.shadowRoot.activeElement) {
        cur = cur.shadowRoot.activeElement;
        continue;
      }
      if (String(cur.tagName || "").toLowerCase() === "iframe") {
        try {
          if (cur.contentDocument && cur.contentDocument.activeElement) {
            cur = cur.contentDocument.activeElement;
            continue;
          }
        } catch (_) {}
      }
      break;
    }
    return cur || null;
  }

  function describeEl(el) {
    if (!el || el.nodeType !== 1) {
      return { tag: null, id: null, role: null, editable: false };
    }
    return {
      tag: String(el.tagName || "").toLowerCase(),
      id: (el.id && String(el.id)) || null,
      role: (el.getAttribute && el.getAttribute("role")) || null,
      editable: isEditableEl(el)
    };
  }
"####;

/// JS snippet that checks deep `activeElement` and, if focus drifted to `<body>`/`<html>`/`null`
/// while `window.__fabushiLastResolved` is a connected editable element, refocuses it before a
/// key press.
pub fn build_wk_refocus_for_key_js() -> String {
    format!(
        r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  let cur = getDeepActiveElement();
  let refocused = false;
  const curTag = cur ? String(cur.tagName || "").toLowerCase() : "";
  if ((!cur || curTag === "body" || curTag === "html") && window.__fabushiLastResolved) {{
    const last = window.__fabushiLastResolved;
    if (last && last.isConnected && !last.disabled && isEditableEl(last)) {{
      try {{
        if (typeof last.focus === "function") last.focus();
      }} catch (_) {{}}
      cur = getDeepActiveElement() || last;
      refocused = true;
    }}
  }}
  const info = describeEl(cur);
  return JSON.stringify({{
    focused: Boolean(cur && info.tag && info.tag !== "body" && info.tag !== "html"),
    refocused_from_last: refocused,
    tag: info.tag,
    id: info.id,
    role: info.role,
    editable: info.editable,
    has_focus: typeof document.hasFocus === "function" ? Boolean(document.hasFocus()) : true
  }});
}})()"####
    )
}

/// Installs the one-shot capture sentinel `window.__fabushiKeyProbe` that detects whether a
/// genuine `isTrusted: true` native AppKit `NSEvent` reached the WebProcess DOM.
pub fn build_wk_install_key_probe_js() -> String {
    format!(
        r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  try {{
    if (window.__fabushiKeyProbeCleanup) {{
      window.__fabushiKeyProbeCleanup();
    }}
  }} catch (_) {{}}
  const state = {{
    seen_trusted: false,
    default_prevented: false,
    key: null,
    code: null,
    key_code: null
  }};
  const docs = [document];
  const active = getDeepActiveElement();
  if (active && active.ownerDocument && active.ownerDocument !== document) {{
    docs.push(active.ownerDocument);
  }}
  const handler = (ev) => {{
    if (ev && ev.isTrusted) {{
      state.seen_trusted = true;
      state.key = typeof ev.key === "string" ? ev.key : null;
      state.code = typeof ev.code === "string" ? ev.code : null;
      state.key_code = typeof ev.keyCode === "number" ? ev.keyCode : null;
    }}
  }};
  const bubbleHandler = (ev) => {{
    if (ev && ev.isTrusted && ev.defaultPrevented) {{
      state.default_prevented = true;
    }}
  }};
  for (const d of docs) {{
    try {{ d.addEventListener("keydown", handler, true); }} catch (_) {{}}
    try {{ d.addEventListener("keydown", bubbleHandler, false); }} catch (_) {{}}
  }}
  window.__fabushiKeyProbe = state;
  window.__fabushiKeyProbeCleanup = () => {{
    for (const d of docs) {{
      try {{ d.removeEventListener("keydown", handler, true); }} catch (_) {{}}
      try {{ d.removeEventListener("keydown", bubbleHandler, false); }} catch (_) {{}}
    }}
    window.__fabushiKeyProbeCleanup = null;
  }};
  return true;
}})()"####
    )
}

/// Removes `window.__fabushiKeyProbe` listeners and returns JSON matching [`WkKeyProbeResult`].
pub fn build_wk_read_key_probe_js() -> String {
    format!(
        r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  try {{
    if (window.__fabushiKeyProbeCleanup) {{
      window.__fabushiKeyProbeCleanup();
    }}
  }} catch (_) {{}}
  const probePresent = Boolean(window.__fabushiKeyProbe);
  const st = window.__fabushiKeyProbe || {{}};
  window.__fabushiKeyProbe = null;
  const info = describeEl(getDeepActiveElement());
  return JSON.stringify({{
    probe_present: probePresent,
    seen_trusted: Boolean(st.seen_trusted),
    default_prevented: Boolean(st.default_prevented),
    key: st.key || null,
    code: st.code || null,
    key_code: typeof st.key_code === "number" ? st.key_code : null,
    active_tag: info.tag,
    active_id: info.id,
    active_role: info.role,
    active_editable: info.editable
  }});
}})()"####
    )
}

/// Builds the repaired JS key-press fallback for `WKWebView`:
/// - Pierces Shadow DOM & same-origin iframes (with `window.__fabushiLastResolved` recovery)
/// - Sets full `key`, `code`, `composed: true`, AND `Object.defineProperty`-patched `keyCode` /
///   `which` / `charCode` (critical in WebKit where `KeyboardEventInit.keyCode` is often ignored!)
/// - Dispatches `keydown` -> `keypress` (for Enter / printable without Ctrl/Meta) -> HTML default
///   action fallback (`form.requestSubmit()`, button/link/option `click()`, prototype value edit
///   with `beforeinput`+`InputEvent`) when not `defaultPrevented` -> `keyup`.
pub fn build_wk_fallback_press_key_js(spec: &ResolvedKeySpec) -> String {
    let key_lit = js_str_lit(&spec.key);
    let code_lit = js_str_lit(&spec.code);
    let text_lit = match spec.text.as_deref() {
        Some(t) => js_str_lit(t),
        None => "null".to_string(),
    };
    let vk = spec.windows_virtual_key_code.unwrap_or(0);
    let char_code: u32 = if spec.is_enter {
        13
    } else if spec.is_printable {
        spec.text
            .as_deref()
            .and_then(|t| t.chars().next())
            .map(|c| c as u32)
            .unwrap_or(0)
    } else {
        0
    };
    let alt = (spec.modifiers & 1) != 0;
    let ctrl = (spec.modifiers & 2) != 0;
    let meta = (spec.modifiers & 4) != 0;
    let shift = (spec.modifiers & 8) != 0;
    let is_enter = spec.is_enter;
    let is_printable = spec.is_printable;
    let needs_insert_text = spec.needs_insert_text;

    format!(
        r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  const key = {key_lit};
  const code = {code_lit};
  const textVal = {text_lit};
  const vk = {vk};
  const charCodeVal = {char_code};
  const altKey = {alt};
  const ctrlKey = {ctrl};
  const metaKey = {meta};
  const shiftKey = {shift};
  const isEnter = {is_enter};
  const isPrintable = {is_printable};
  const needsInsertText = {needs_insert_text};

  let el = getDeepActiveElement();
  const curTag = el ? String(el.tagName || "").toLowerCase() : "";
  if ((!el || curTag === "body" || curTag === "html") && window.__fabushiLastResolved) {{
    const last = window.__fabushiLastResolved;
    if (last && last.isConnected && !last.disabled && isEditableEl(last)) {{
      try {{ if (typeof last.focus === "function") last.focus(); }} catch (_) {{}}
      el = getDeepActiveElement() || last;
    }}
  }}
  if (!el) el = document.body || document.documentElement;
  if (!el) return JSON.stringify({{ dispatched: false }});

  const ownerWin = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const KeyEvCtor = ownerWin.KeyboardEvent || KeyboardEvent;
  const InputEvCtor = ownerWin.InputEvent || (typeof InputEvent === "function" ? InputEvent : null);

  function makeKeyEvent(evType, keyCodeNum, whichNum, ccNum) {{
    const ev = new KeyEvCtor(evType, {{
      bubbles: true,
      cancelable: true,
      composed: true,
      view: ownerWin,
      key,
      code,
      keyCode: keyCodeNum,
      which: whichNum,
      charCode: ccNum,
      altKey,
      ctrlKey,
      metaKey,
      shiftKey
    }});
    if (keyCodeNum > 0 && ev.keyCode !== keyCodeNum) {{
      try {{ Object.defineProperty(ev, "keyCode", {{ get: () => keyCodeNum }}); }} catch (_) {{}}
    }}
    if (whichNum > 0 && ev.which !== whichNum) {{
      try {{ Object.defineProperty(ev, "which", {{ get: () => whichNum }}); }} catch (_) {{}}
    }}
    if (ccNum > 0 && ev.charCode !== ccNum) {{
      try {{ Object.defineProperty(ev, "charCode", {{ get: () => ccNum }}); }} catch (_) {{}}
    }}
    return ev;
  }}

  function setNativeVal(target, nextVal) {{
    const tag = String(target.tagName || "").toLowerCase();
    let proto = null;
    if (tag === "input" && ownerWin.HTMLInputElement) proto = ownerWin.HTMLInputElement.prototype;
    else if (tag === "textarea" && ownerWin.HTMLTextAreaElement) proto = ownerWin.HTMLTextAreaElement.prototype;
    const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
    if (desc && typeof desc.set === "function") desc.set.call(target, nextVal);
    else target.value = nextVal;
  }}

  function emitInputEvents(target, inputType, dataVal) {{
    try {{
      if (InputEvCtor) {{
        target.dispatchEvent(new InputEvCtor("beforeinput", {{
          bubbles: true, cancelable: true, composed: true, inputType, data: dataVal
        }}));
        target.dispatchEvent(new InputEvCtor("input", {{
          bubbles: true, cancelable: false, composed: true, inputType, data: dataVal
        }}));
        return;
      }}
    }} catch (_) {{}}
    target.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
  }}

  const kd = makeKeyEvent("keydown", vk, vk, 0);
  el.dispatchEvent(kd);
  let prevented = Boolean(kd.defaultPrevented);

  const shouldKeypress = (isEnter || isPrintable) && !ctrlKey && !metaKey && !altKey;
  if (!prevented && shouldKeypress) {{
    const kpCode = charCodeVal > 0 ? charCodeVal : vk;
    const kp = makeKeyEvent("keypress", kpCode, kpCode, kpCode);
    el.dispatchEvent(kp);
    if (kp.defaultPrevented) prevented = true;
  }}

  let defaultAction = null;
  if (!prevented && !ctrlKey && !metaKey && !altKey) {{
    const tag = String(el.tagName || "").toLowerCase();
    const role = String((el.getAttribute && el.getAttribute("role")) || "").toLowerCase();
    const readOnly = Boolean(el.readOnly) || (el.getAttribute && el.getAttribute("aria-readonly") === "true");
    const disabled = Boolean(el.disabled) || (el.getAttribute && el.getAttribute("aria-disabled") === "true");

    if (isEnter) {{
      if (tag === "button" || tag === "a" || tag === "summary" || role === "button" || role === "link" || role === "option" || role === "menuitem" || role === "tab") {{
        if (!disabled && typeof el.click === "function") {{
          el.click();
          defaultAction = "click_activated";
        }}
      }} else if (tag === "textarea" && !readOnly && !disabled) {{
        const cur = String(el.value || "");
        const start = typeof el.selectionStart === "number" ? el.selectionStart : cur.length;
        const end = typeof el.selectionEnd === "number" ? el.selectionEnd : cur.length;
        setNativeVal(el, cur.slice(0, start) + "\n" + cur.slice(end));
        try {{ el.setSelectionRange(start + 1, start + 1); }} catch (_) {{}}
        emitInputEvents(el, "insertLineBreak", null);
        defaultAction = "textarea_newline";
      }} else if (el.isContentEditable && !disabled) {{
        let execOk = false;
        try {{
          execOk = Boolean(el.ownerDocument.execCommand("insertLineBreak", false, null));
          if (!execOk) {{
            execOk = Boolean(el.ownerDocument.execCommand("insertText", false, "\n"));
          }}
        }} catch (_) {{}}
        if (!execOk) {{
          emitInputEvents(el, "insertLineBreak", null);
        }}
        defaultAction = "contenteditable_newline";
      }} else if (tag === "input" && !disabled) {{
        const tp = String((el.getAttribute && el.getAttribute("type")) || el.type || "text").toLowerCase();
        if (tp === "submit" || tp === "button" || tp === "reset" || tp === "checkbox" || tp === "radio") {{
          if (typeof el.click === "function") {{
            el.click();
            defaultAction = "input_click";
          }}
        }} else {{
          const form = el.form || (el.closest && el.closest("form"));
          if (form) {{
            if (typeof form.requestSubmit === "function") {{
              try {{
                form.requestSubmit();
                defaultAction = "form_request_submit";
              }} catch (_) {{}}
            }}
            if (!defaultAction) {{
              const submitBtn = form.querySelector('button[type="submit"]:not([disabled]), input[type="submit"]:not([disabled]), button:not([type]):not([disabled])');
              if (submitBtn && typeof submitBtn.click === "function") {{
                submitBtn.click();
                defaultAction = "form_submit_button";
              }} else {{
                form.dispatchEvent(new Event("submit", {{ bubbles: true, cancelable: true, composed: true }}));
                defaultAction = "form_submit_event";
              }}
            }}
          }} else if (tp === "search") {{
            el.dispatchEvent(new Event("search", {{ bubbles: true, composed: true }}));
            defaultAction = "search_event";
          }}
        }}
      }}
    }} else if (key === " ") {{
      if (tag === "button" || role === "button" || role === "checkbox" || role === "switch" || role === "radio" || (tag === "input" && ["checkbox", "radio", "button", "submit"].includes(String(el.type || "").toLowerCase()))) {{
        if (!disabled && typeof el.click === "function") {{
          el.click();
          defaultAction = "space_click";
        }}
      }} else if ((tag === "input" || tag === "textarea") && !readOnly && !disabled && isEditableEl(el)) {{
        const cur = String(el.value || "");
        const start = typeof el.selectionStart === "number" ? el.selectionStart : cur.length;
        const end = typeof el.selectionEnd === "number" ? el.selectionEnd : cur.length;
        setNativeVal(el, cur.slice(0, start) + " " + cur.slice(end));
        try {{ el.setSelectionRange(start + 1, start + 1); }} catch (_) {{}}
        emitInputEvents(el, "insertText", " ");
        defaultAction = "insert_space";
      }} else if (el.isContentEditable && !disabled) {{
        let execOk = false;
        try {{ execOk = Boolean(el.ownerDocument.execCommand("insertText", false, " ")); }} catch (_) {{}}
        if (!execOk) {{
          emitInputEvents(el, "insertText", " ");
        }}
        defaultAction = "insert_space";
      }}
    }} else if ((key === "Backspace" || key === "Delete") && !readOnly && !disabled) {{
      if (tag === "input" || tag === "textarea") {{
        const cur = String(el.value || "");
        let start = typeof el.selectionStart === "number" ? el.selectionStart : cur.length;
        let end = typeof el.selectionEnd === "number" ? el.selectionEnd : cur.length;
        if (start === end) {{
          if (key === "Backspace" && start > 0) start -= 1;
          else if (key === "Delete" && end < cur.length) end += 1;
        }}
        if (end > start) {{
          setNativeVal(el, cur.slice(0, start) + cur.slice(end));
          try {{ el.setSelectionRange(start, start); }} catch (_) {{}}
          emitInputEvents(el, key === "Backspace" ? "deleteContentBackward" : "deleteContentForward", null);
          defaultAction = key === "Backspace" ? "delete_backward" : "delete_forward";
        }}
      }} else if (el.isContentEditable) {{
        let execOk = false;
        try {{ execOk = Boolean(el.ownerDocument.execCommand(key === "Backspace" ? "delete" : "forwardDelete", false, null)); }} catch (_) {{}}
        if (!execOk) {{
          emitInputEvents(el, key === "Backspace" ? "deleteContentBackward" : "deleteContentForward", null);
        }}
        defaultAction = key === "Backspace" ? "delete_backward" : "delete_forward";
      }}
    }} else if ((isPrintable || needsInsertText) && textVal && !readOnly && !disabled) {{
      if (tag === "input" || tag === "textarea") {{
        const cur = String(el.value || "");
        const start = typeof el.selectionStart === "number" ? el.selectionStart : cur.length;
        const end = typeof el.selectionEnd === "number" ? el.selectionEnd : cur.length;
        setNativeVal(el, cur.slice(0, start) + textVal + cur.slice(end));
        try {{ el.setSelectionRange(start + textVal.length, start + textVal.length); }} catch (_) {{}}
        emitInputEvents(el, "insertText", textVal);
        defaultAction = "insert_text";
      }} else if (el.isContentEditable) {{
        let execOk = false;
        try {{ execOk = Boolean(el.ownerDocument.execCommand("insertText", false, textVal)); }} catch (_) {{}}
        if (!execOk) {{
          emitInputEvents(el, "insertText", textVal);
        }}
        defaultAction = "insert_text";
      }}
    }}
  }}

  const ku = makeKeyEvent("keyup", vk, vk, 0);
  el.dispatchEvent(ku);

  const info = describeEl(getDeepActiveElement() || el);
  return JSON.stringify({{
    dispatched: true,
    default_prevented: prevented,
    triggered_default_action: defaultAction,
    active_tag: info.tag,
    active_id: info.id,
    active_role: info.role,
    active_editable: info.editable
  }});
}})()"####
    )
}

/// Builds the repaired JS single-event dispatcher for `WkWebViewBackend::dispatch_key_event`,
/// supporting all 4 [`KeyEventKind`] variants (`RawKeyDown`, `KeyDown`, `KeyUp`, `Char`) with
/// prototype value setters, Shadow DOM/iframe piercing, `composed: true`, and patched `keyCode`/`which`.
pub fn build_wk_dispatch_single_key_event_js(event: &KeyInputEvent) -> String {
    if event.kind == KeyEventKind::Char {
        if let Some(ref text) = event.text {
            let is_control_only = !text.is_empty() && text.chars().all(char::is_control);
            if !text.is_empty() && !is_control_only {
                let text_lit = js_str_lit(text);
                return format!(
                    r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  const el = getDeepActiveElement();
  if (!el) return false;
  if (el.disabled || el.readOnly || (el.getAttribute && (el.getAttribute("aria-disabled") === "true" || el.getAttribute("aria-readonly") === "true"))) {{
    return false;
  }}
  const txt = {text_lit};
  const ownerWin = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const InputEvCtor = ownerWin.InputEvent || (typeof InputEvent === "function" ? InputEvent : null);
  function emitInput() {{
    try {{
      if (InputEvCtor) {{
        el.dispatchEvent(new InputEvCtor("beforeinput", {{ bubbles: true, cancelable: true, composed: true, inputType: "insertText", data: txt }}));
        el.dispatchEvent(new InputEvCtor("input", {{ bubbles: true, cancelable: false, composed: true, inputType: "insertText", data: txt }}));
        return;
      }}
    }} catch (_) {{}}
    el.dispatchEvent(new Event("input", {{ bubbles: true, composed: true }}));
  }}
  if (el.isContentEditable) {{
    let execOk = false;
    try {{
      execOk = Boolean(el.ownerDocument.execCommand("insertText", false, txt));
      if (!execOk) {{
        el.textContent = (el.textContent || "") + txt;
      }}
    }} catch (_) {{
      el.textContent = (el.textContent || "") + txt;
    }}
    if (!execOk) {{
      emitInput();
    }}
    return true;
  }}
  const tag = String(el.tagName || "").toLowerCase();
  if ((tag === "input" || tag === "textarea") && typeof el.value === "string") {{
    const cur = el.value;
    const start = typeof el.selectionStart === "number" ? el.selectionStart : cur.length;
    const end = typeof el.selectionEnd === "number" ? el.selectionEnd : cur.length;
    const nextVal = cur.slice(0, start) + txt + cur.slice(end);
    const proto = tag === "input" ? ownerWin.HTMLInputElement?.prototype : ownerWin.HTMLTextAreaElement?.prototype;
    const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
    if (desc && typeof desc.set === "function") desc.set.call(el, nextVal);
    else el.value = nextVal;
    try {{ el.setSelectionRange(start + txt.length, start + txt.length); }} catch (_) {{}}
    emitInput();
    return true;
  }}
  return false;
}})()"####
                );
            }
        }
    }

    let resolved_opt = resolve_key_chord(&event.key, event.modifiers).ok();
    let eff_key = resolved_opt
        .as_ref()
        .map(|s| s.key.as_str())
        .unwrap_or(event.key.as_str());
    let eff_code = event
        .code
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| resolved_opt.as_ref().map(|s| s.code.as_str()))
        .unwrap_or("");
    let eff_vk = event
        .windows_virtual_key_code
        .or(event.native_virtual_key_code)
        .or_else(|| resolved_opt.as_ref().and_then(|s| s.windows_virtual_key_code))
        .unwrap_or(0);
    let eff_mods = resolved_opt
        .as_ref()
        .map(|s| s.modifiers)
        .unwrap_or(event.modifiers);
    let kind_str = match event.kind {
        KeyEventKind::RawKeyDown | KeyEventKind::KeyDown => "keydown",
        KeyEventKind::KeyUp => "keyup",
        KeyEventKind::Char => "keypress",
    };
    let char_code = if matches!(event.kind, KeyEventKind::Char) {
        if eff_key == "Enter" {
            13
        } else {
            event
                .text
                .as_deref()
                .or(event.unmodified_text.as_deref())
                .and_then(|t| t.chars().next())
                .map(|c| c as u32)
                .unwrap_or(eff_vk)
        }
    } else {
        0
    };
    let key_lit = js_str_lit(eff_key);
    let code_lit = js_str_lit(eff_code);
    let alt = (eff_mods & 1) != 0;
    let ctrl = (eff_mods & 2) != 0;
    let meta = (eff_mods & 4) != 0;
    let shift = (eff_mods & 8) != 0;

    format!(
        r####"(() => {{
{WK_DEEP_ACTIVE_HELPER_JS}
  const el = getDeepActiveElement() || document.body || document.documentElement;
  if (!el) return false;
  const ownerWin = (el.ownerDocument && el.ownerDocument.defaultView) || window;
  const KeyEvCtor = ownerWin.KeyboardEvent || KeyboardEvent;
  const ev = new KeyEvCtor("{kind_str}", {{
    bubbles: true,
    cancelable: true,
    composed: true,
    view: ownerWin,
    key: {key_lit},
    code: {code_lit},
    keyCode: {eff_vk},
    which: {eff_vk},
    charCode: {char_code},
    altKey: {alt},
    ctrlKey: {ctrl},
    metaKey: {meta},
    shiftKey: {shift}
  }});
  if ({eff_vk} > 0 && ev.keyCode !== {eff_vk}) {{
    try {{ Object.defineProperty(ev, "keyCode", {{ get: () => {eff_vk} }}); }} catch (_) {{}}
  }}
  if ({eff_vk} > 0 && ev.which !== {eff_vk}) {{
    try {{ Object.defineProperty(ev, "which", {{ get: () => {eff_vk} }}); }} catch (_) {{}}
  }}
  if ({char_code} > 0 && ev.charCode !== {char_code}) {{
    try {{ Object.defineProperty(ev, "charCode", {{ get: () => {char_code} }}); }} catch (_) {{}}
  }}
  el.dispatchEvent(ev);
  return true;
}})()"####
    )
}

/// Core cross-platform locator action JS builder shared by `macos_wkwebview::build_wk_locator_action_js`.
///
/// Supports `action_kind`: `"resolve"`, `"click"`, `"hover"`, `"fill"`, `"fill_append"`,
/// `"focus_for_key"`, `"click_options"`, `"select_multi"`, `"scroll_container"`, `"paste_rich"`,
/// and `"drop_files"`.
pub fn build_wk_locator_action_js_core(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
    action_kind: &str,
    fill_value: Option<&str>,
    allow_sensitive: bool,
) -> Result<String, BotBrowserError> {
    build_wk_locator_action_js_extended(
        locator,
        scroll_into_view,
        focus,
        action_kind,
        fill_value,
        allow_sensitive,
        None,
    )
}

pub fn build_wk_locator_action_js_extended(
    locator: &SemanticLocator,
    scroll_into_view: bool,
    focus: bool,
    action_kind: &str,
    fill_value: Option<&str>,
    allow_sensitive: bool,
    extra_json: Option<&str>,
) -> Result<String, BotBrowserError> {
    let loc_json = serde_json::to_string(locator)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing SemanticLocator: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let scroll_flag = if scroll_into_view { "true" } else { "false" };
    let focus_flag = if focus { "true" } else { "false" };
    let action_kind_lit = js_str_lit(action_kind);
    let fill_val_lit = match fill_value {
        Some(v) => js_str_lit(v),
        None => "null".to_string(),
    };
    let allow_sensitive_flag = if allow_sensitive { "true" } else { "false" };
    let extra_lit = extra_json
        .map(|raw| {
            raw.replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
        })
        .unwrap_or_else(|| "null".to_string());

    let preamble = format!(
        "(() => {{\n  const loc = {loc_json};\n  const shouldScroll = {scroll_flag};\n  const shouldFocus = {focus_flag};\n  const actionKind = {action_kind_lit};\n  const fillVal = {fill_val_lit};\n  const allowSensitive = {allow_sensitive_flag};\n  const extraArg = {extra_lit};\n"
    );
    const BODY: &str = r####"  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);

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

  function isVisible(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.hidden || el.getAttribute("aria-hidden") === "true" || el.hasAttribute("inert")) return false;
    try {
      const win = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const style = win.getComputedStyle(el);
      if (style && (style.display === "none" || style.visibility === "hidden" || style.visibility === "collapse" || style.opacity === "0")) {
        return false;
      }
    } catch (_) {}
    if (typeof el.getBoundingClientRect === "function") {
      const r = el.getBoundingClientRect();
      if (r && (r.width > 0 || r.height > 0)) return true;
    }
    return (el.offsetWidth || 0) > 0 || (el.offsetHeight || 0) > 0;
  }

  function isDirectEditable(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "textarea" || tag === "select") return true;
    if (tag === "input") {
      const tp = String(el.getAttribute("type") || el.type || "text").toLowerCase();
      return !["hidden", "button", "submit", "reset", "checkbox", "radio", "image", "file"].includes(tp);
    }
    if (el.isContentEditable) return true;
    const ce = el.getAttribute("contenteditable");
    return ce !== null && ce !== "false";
  }

  function unwrapEditableTarget(el) {
    if (!el || el.nodeType !== 1) return el;
    if (isDirectEditable(el)) return el;
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "label") {
      if (el.control && isDirectEditable(el.control)) return el.control;
      const forId = el.getAttribute("for");
      if (forId && el.ownerDocument && el.ownerDocument.getElementById) {
        const target = el.ownerDocument.getElementById(forId);
        if (target && isDirectEditable(target)) return target;
      }
    }
    const queue = [el];
    let guard = 0;
    while (queue.length > 0 && guard < 32) {
      guard++;
      const cur = queue.shift();
      if (!cur) continue;
      if (cur !== el && isDirectEditable(cur) && isVisible(cur)) return cur;
      if (cur.shadowRoot) {
        try {
          const sMatch = cur.shadowRoot.querySelector('input:not([type="hidden"]):not([type="button"]):not([type="submit"]):not([type="checkbox"]):not([type="radio"]), textarea, [contenteditable]:not([contenteditable="false"])');
          if (sMatch && isVisible(sMatch)) return sMatch;
        } catch (_) {}
      }
      if (typeof cur.querySelectorAll === "function") {
        try {
          const found = cur.querySelectorAll('input:not([type="hidden"]):not([type="button"]):not([type="submit"]):not([type="checkbox"]):not([type="radio"]), textarea, [contenteditable]:not([contenteditable="false"])');
          for (const cand of found) {
            if (isVisible(cand)) return cand;
          }
          if (found.length > 0) return found[0];
        } catch (_) {}
      }
      if (cur.children) {
        for (const ch of cur.children) {
          if (ch.shadowRoot) queue.push(ch);
        }
      }
    }
    return el;
  }

  const OVERLAY_CONTAINER_MATCH =
    ".cdk-overlay-pane, .cdk-overlay-container, [data-radix-popper-content-wrapper], [data-floating-ui-portal], .MuiPopover-root, .MuiMenu-paper, .ant-dropdown, .ant-select-dropdown, .ant-popover, .ant-modal, .ant-drawer, .ant-picker-dropdown, .ant-cascader-menus, .el-select-dropdown, .el-autocomplete-suggestion, .el-cascader__dropdown, .el-dropdown-menu, .el-popper, .el-dialog, .el-message-box, .el-drawer, .el-picker-panel, .el-popover, .n-popover, .n-modal, .n-base-select-menu, .arco-select-popup, .arco-trigger-popup, .t-popup, .ivu-select-dropdown, .layui-layer, .v-overlay__content, .tippy-box, [popover]:popover-open";

  const ENTERPRISE_ITEM_MATCH =
    ".el-select-dropdown__item, .el-dropdown-menu__item, .el-autocomplete-suggestion li, .el-cascader-node, .el-menu-item, .el-submenu__title, .el-sub-menu__title, .el-tabs__item, .el-radio, .el-checkbox, .el-switch, .el-tree-node__content, .el-date-table td.available, .ant-select-item-option, .ant-dropdown-menu-item, .ant-menu-item, .ant-tabs-tab, .ant-cascader-menu-item, .ant-tree-node-content-wrapper, .n-base-select-option, .arco-select-option, .t-select-option, .ivu-select-item";

  function isInActiveOverlay(el) {
    let cur = el;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 14) {
      const role = String(cur.getAttribute("role") || "").toLowerCase();
      if (role === "menu" || role === "menubar" || role === "listbox" || role === "dialog" || role === "alertdialog") return true;
      if (cur.getAttribute("aria-modal") === "true") return true;
      const tag = String(cur.tagName || "").toLowerCase();
      if (tag === "dialog" && cur.hasAttribute("open")) return true;
      try {
        if (typeof cur.matches === "function" && cur.matches(OVERLAY_CONTAINER_MATCH)) return true;
      } catch (_) {}
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
      depth++;
    }
    return false;
  }

  function isInViewport(el, ox, oy) {
    if (vw <= 0 || vh <= 0 || typeof el.getBoundingClientRect !== "function") return true;
    const r = el.getBoundingClientRect();
    if (!r) return false;
    const x = Number(r.x || 0) + ox;
    const y = Number(r.y || 0) + oy;
    return (x + Number(r.width || 0) > 0) && (x < vw) && (y + Number(r.height || 0) > 0) && (y < vh);
  }

  function isDecorativeIconNode(node) {
    if (!node || node.nodeType !== 1) return false;
    const tag = String(node.tagName || "").toLowerCase();
    if (tag === "mat-icon" || tag === "svg" || tag === "script" || tag === "style" || tag === "noscript" || tag === "template") return true;
    if (node.hidden || (typeof node.getAttribute === "function" && node.getAttribute("aria-hidden") === "true")) return true;
    const cls = typeof node.className === "string" ? node.className : "";
    if (cls && /(?:^|\s)(?:material-icons|material-symbols(?:-outlined|-rounded|-sharp)?|mat-icon|google-symbols|fa-[a-z0-9-]+)(?:\s|$)/.test(cls)) return true;
    return false;
  }

  function elementText(el) {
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
        for (let i = cur.shadowRoot.childNodes.length - 1; i >= 0; i--) stack.push(cur.shadowRoot.childNodes[i]);
      }
      if (cur.childNodes) {
        for (let i = cur.childNodes.length - 1; i >= 0; i--) stack.push(cur.childNodes[i]);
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

  function isActionableInteractive(el) {
    if (!el || el.nodeType !== 1) return false;
    const tag = String(el.tagName || "").toLowerCase();
    const role = String(el.getAttribute("role") || "").toLowerCase();
    if (tag === "button" || tag === "a" || tag === "input" || tag === "select" || tag === "textarea" || tag === "summary" || tag === "label") return true;
    const ce = el.getAttribute("contenteditable");
    if (ce !== null && ce !== "false") return true;
    if (ACTIONABLE_ROLES.has(role)) return true;
    try {
      if (typeof el.matches === "function" && el.matches(ENTERPRISE_ITEM_MATCH)) return true;
    } catch (_) {}
    if (role && CONTAINER_ROLES.has(role)) return false;
    if (el.hasAttribute("aria-haspopup") || el.hasAttribute("aria-expanded") || el.hasAttribute("onclick") || el.hasAttribute("ng-click")) return true;
    const ti = el.getAttribute("tabindex");
    return ti !== null && ti !== "-1";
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
      if (!frameEl || typeof frameEl.getBoundingClientRect !== "function") break;
      const fr = frameEl.getBoundingClientRect();
      ox += Number(fr.x || 0) + Number(frameEl.clientLeft || 0);
      oy += Number(fr.y || 0) + Number(frameEl.clientTop || 0);
      curDoc = frameEl.ownerDocument;
    }
    return { ox, oy };
  }

  function pickPreferred(candidates, anchorLower) {
    if (!candidates || candidates.length === 0) return null;
    const scored = candidates.map((el, idx) => {
      const vis = isVisible(el) ? 1 : 0;
      const ov = isInActiveOverlay(el) ? 1 : 0;
      const off = getFrameOffset(el);
      const vp = isInViewport(el, off.ox, off.oy) ? 1 : 0;
      const txt = elementText(el);
      const txtLower = txt.toLowerCase();
      const exact = anchorLower ? (txtLower === anchorLower ? 1 : 0) : 0;
      const act = isActionableInteractive(el) ? 1 : 0;
      const len = txt.length || 9999;
      return { el, idx, vis, ov, vp, exact, act, len };
    });
    scored.sort((a, b) =>
      (b.vis - a.vis) ||
      (b.ov - a.ov) ||
      (b.exact - a.exact) ||
      (b.act - a.act) ||
      (b.vp - a.vp) ||
      (a.len - b.len) ||
      (a.idx - b.idx)
    );
    return scored[0].el;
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
    for (const tok of spaced.split(" ")) {
      if (tok === "pwd" || tok === "otp" || tok === "token" || tok === "pin" || tok === "cookie" || tok === "seed" || tok === "ct0") return true;
    }
    return false;
  }

  function isSensitive(el) {
    if (!el || el.nodeType !== 1) return false;
    const getAttr = (node, attr) =>
      node && typeof node.getAttribute === "function" ? node.getAttribute(attr) : null;
    const t = String(getAttr(el, "type") || el.type || "").toLowerCase();
    if (t === "password") return true;
    const ac = String(getAttr(el, "autocomplete") || "").toLowerCase();
    if (ac.includes("password") || ac === "one-time-code") return true;
    const ownAttrs = [
      ac, getAttr(el, "name"), getAttr(el, "id"), getAttr(el, "aria-label"),
      getAttr(el, "placeholder"), getAttr(el, "data-testid"), getAttr(el, "role")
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
        getAttr(anc, "data-testid"), getAttr(anc, "aria-label"),
        getAttr(anc, "id"), getAttr(anc, "name"), getAttr(anc, "role")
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
    const nm = el.getAttribute("name");
    const tag = (el.tagName || "div").toLowerCase();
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

  function implicitRole(el) {
    const explicit = el.getAttribute("role");
    if (explicit) return String(explicit).toLowerCase();
    const tag = String(el.tagName || "").toLowerCase();
    if (tag === "a" && el.hasAttribute("href")) return "link";
    if (tag === "button") return "button";
    if (tag === "textarea") return "textbox";
    if (tag === "select") return "combobox";
    if (tag === "summary") return "button";
    if (tag === "input") {
      const tp = String(el.getAttribute("type") || "text").toLowerCase();
      if (tp === "submit" || tp === "button" || tp === "reset") return "button";
      if (tp === "checkbox") return "checkbox";
      if (tp === "radio") return "radio";
      if (tp !== "hidden") return "textbox";
    }
    if (/^h[1-6]$/.test(tag)) return "heading";
    return "";
  }

  let cachedDeepRoots = null;
  function getDeepRoots() {
    if (cachedDeepRoots) return cachedDeepRoots;
    const roots = [document];
    const queue = [document];
    let guard = 0;
    while (queue.length > 0 && guard < 64) {
      guard++;
      const cur = queue.shift();
      let all = [];
      try { all = Array.from(cur.querySelectorAll("*")); } catch (_) {}
      for (const el of all) {
        if (el.shadowRoot) {
          roots.push(el.shadowRoot);
          queue.push(el.shadowRoot);
        }
        if (String(el.tagName || "").toLowerCase() === "iframe") {
          try {
            if (el.contentDocument) {
              roots.push(el.contentDocument);
              queue.push(el.contentDocument);
            }
          } catch (_) {}
        }
      }
    }
    cachedDeepRoots = roots;
    return roots;
  }

  function deepQueryAll(sel) {
    const out = [];
    for (const r of getDeepRoots()) {
      try {
        const list = r.querySelectorAll(sel);
        for (const el of list) out.push(el);
      } catch (_) {}
    }
    return out;
  }

  let cachedAllEls = null;
  function getAllEls() {
    if (!cachedAllEls) cachedAllEls = deepQueryAll("*");
    return cachedAllEls;
  }

  function escapeAttrVal(v) {
    return String(v).replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  }

  function normalizeRefId(raw) {
    if (!raw) return "";
    const base = String(raw).split("@rev=")[0].trim();
    const m = /^@?(?:el_|e)?(\d+)$/i.exec(base);
    if (m) return "el_" + m[1];
    return base.replace(/^@/, "");
  }

  let matched = null;
  let strategy = null;

  if (loc.ref_id && window.__fabushiSnapshot && window.__fabushiSnapshot.refs) {
    const rawRef = String(loc.ref_id).trim();
    const normRef = normalizeRefId(rawRef);
    const entry = window.__fabushiSnapshot.refs.get(rawRef) || window.__fabushiSnapshot.refs.get(normRef);
    if (entry && entry.el && entry.el.isConnected) {
      matched = entry.el;
      strategy = "ref_id";
    }
  }
  if (!matched && loc.test_id) {
    let cands = deepQueryAll('[data-testid="' + escapeAttrVal(loc.test_id) + '"]');
    if (cands.length === 0) cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("data-testid") === loc.test_id);
    matched = pickPreferred(cands, null);
    if (matched) strategy = "test_id";
  }
  if (!matched && loc.aria_label) {
    const roleWant = loc.role ? String(loc.role).toLowerCase() : null;
    let cands = deepQueryAll('[aria-label="' + escapeAttrVal(loc.aria_label) + '"]');
    if (cands.length === 0) {
      const wantLower = String(loc.aria_label).trim().toLowerCase();
      cands = getAllEls().filter(el => {
        const al = el.getAttribute && el.getAttribute("aria-label");
        return al && String(al).trim().toLowerCase() === wantLower;
      });
    }
    if (roleWant) matched = pickPreferred(cands.filter(el => implicitRole(el) === roleWant), null);
    if (!matched) matched = pickPreferred(cands, null);
    if (matched) strategy = "aria_label";
  }
  if (!matched && loc.name_attr) {
    let cands = deepQueryAll('[name="' + escapeAttrVal(loc.name_attr) + '"]');
    if (cands.length === 0) cands = getAllEls().filter(el => el.getAttribute && el.getAttribute("name") === loc.name_attr);
    matched = pickPreferred(cands, null);
    if (matched) strategy = "name_attr";
  }
  if (!matched && loc.role && loc.text_anchor) {
    const roleWant = String(loc.role).toLowerCase();
    const anchor = String(loc.text_anchor).replace(/\s+/g, " ").trim().toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    const roleCands = targeted.filter(el => implicitRole(el) === roleWant);
    const exact = roleCands.filter(el => elementText(el).toLowerCase() === anchor);
    matched = pickPreferred(exact.length > 0 ? exact : roleCands.filter(el => elementText(el).toLowerCase().includes(anchor)), anchor);
    if (matched) strategy = "role_and_text";
  }
  if (!matched && loc.text_anchor) {
    const anchor = String(loc.text_anchor).replace(/\s+/g, " ").trim().toLowerCase();
    const rawInteractive = deepQueryAll('a, button, input, select, textarea, summary, [role], label, [tabindex]:not([tabindex="-1"]), [aria-haspopup], [onclick], [ng-click], [contenteditable]:not([contenteditable="false"]), ' + ENTERPRISE_ITEM_MATCH);
    const interactive = rawInteractive.filter(isActionableInteractive);
    const iExact = interactive.filter(el => elementText(el).toLowerCase() === anchor);
    const iPart = iExact.length > 0 ? iExact : interactive.filter(el => elementText(el).toLowerCase().includes(anchor));
    const leafInteractive = iPart.filter(el => !iPart.some(other => other !== el && el.contains(other)));
    matched = pickPreferred(leafInteractive.length > 0 ? leafInteractive : iPart, anchor);
    if (!matched) {
      const leafCands = getAllEls().filter(el => {
        const tag = String(el.tagName || "").toLowerCase();
        if (tag === "html" || tag === "body" || tag === "script" || tag === "style" || tag === "svg") return false;
        const r = String(el.getAttribute("role") || "").toLowerCase();
        if (r && CONTAINER_ROLES.has(r)) return false;
        return elementText(el).toLowerCase().includes(anchor);
      });
      const deepest = leafCands.filter(el => !leafCands.some(other => other !== el && el.contains(other)));
      matched = pickPreferred((deepest.length > 0 ? deepest : leafCands).slice(0, 64), anchor);
    }
    if (matched) strategy = "text_anchor";
  }
  if (!matched && loc.css_selector) {
    matched = pickPreferred(deepQueryAll(loc.css_selector), null);
    if (matched) strategy = "css_selector";
  }
  if (!matched && loc.role) {
    const roleWant = String(loc.role).toLowerCase();
    const targeted = deepQueryAll('a, button, input, select, textarea, summary, h1, h2, h3, h4, h5, h6, [role], [contenteditable]:not([contenteditable="false"])');
    matched = pickPreferred(targeted.filter(el => implicitRole(el) === roleWant), null);
    if (matched) strategy = "role";
  }

  if (!matched) {
    return JSON.stringify({ found: false });
  }

  const isFillKind = actionKind === "fill" || actionKind === "fill_append";
  if (isFillKind || actionKind === "focus_for_key" || actionKind === "paste_rich") {
    matched = unwrapEditableTarget(matched);
  }

  const sensitive = isSensitive(matched);
  const tag = String(matched.tagName || "").toLowerCase();
  const uniqueSel = cssPath(matched);
  const isDisabled = Boolean(matched.disabled) || matched.getAttribute("aria-disabled") === "true";
  const isReadonly = Boolean(matched.readOnly) || matched.getAttribute("aria-readonly") === "true";

  if ((isFillKind || actionKind === "paste_rich") && !allowSensitive && sensitive) {
    return JSON.stringify({
      found: true,
      strategy,
      is_sensitive: true,
      selector: uniqueSel,
      acted: false,
      refused_sensitive: true
    });
  }
  if ((isFillKind || actionKind === "paste_rich") && (isDisabled || isReadonly)) {
    return JSON.stringify({
      found: true,
      strategy,
      is_sensitive: sensitive,
      selector: uniqueSel,
      acted: false,
      refused_disabled: isDisabled,
      refused_readonly: isReadonly
    });
  }

  if (shouldScroll && typeof matched.scrollIntoView === "function") {
    const preOff = getFrameOffset(matched);
    if (!isInViewport(matched, preOff.ox, preOff.oy)) {
      try { matched.scrollIntoView({ block: "nearest", inline: "nearest" }); } catch (_) {}
    }
  }
  try { window.__fabushiLastResolved = matched; } catch (_) {}

  const preRect = typeof matched.getBoundingClientRect === "function" ? matched.getBoundingClientRect() : null;
  const evCx = preRect ? Number(preRect.x || 0) + Number(preRect.width || 0) / 2 : 0;
  const evCy = preRect ? Number(preRect.y || 0) + Number(preRect.height || 0) / 2 : 0;
  const evOpts = { bubbles: true, cancelable: true, composed: true, clientX: evCx, clientY: evCy, button: 0 };
  const ownerWin = (matched.ownerDocument && matched.ownerDocument.defaultView) || window;
  const InputEvCtor = ownerWin.InputEvent || (typeof InputEvent === "function" ? InputEvent : null);

  if (shouldFocus && typeof matched.focus === "function") {
    try { matched.focus(); } catch (_) {}
  }

  let acted = false;
  if (actionKind === "click") {
    if (tag === "option") {
      const selParent = matched.closest ? matched.closest("select") : matched.parentElement;
      if (selParent && String(selParent.tagName || "").toLowerCase() === "select") {
        matched.selected = true;
        selParent.value = matched.value;
        selParent.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        selParent.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        acted = true;
      }
    }
    if (!acted) {
      try {
        if (typeof PointerEvent === "function") {
          matched.dispatchEvent(new PointerEvent("pointerover", evOpts));
          matched.dispatchEvent(new PointerEvent("pointerenter", Object.assign({}, evOpts, { bubbles: false })));
          matched.dispatchEvent(new PointerEvent("pointerdown", Object.assign({}, evOpts, { buttons: 1 })));
        }
        matched.dispatchEvent(new MouseEvent("mouseover", evOpts));
        matched.dispatchEvent(new MouseEvent("mouseenter", Object.assign({}, evOpts, { bubbles: false })));
        matched.dispatchEvent(new MouseEvent("mousedown", Object.assign({}, evOpts, { buttons: 1 })));
        if (typeof PointerEvent === "function") {
          matched.dispatchEvent(new PointerEvent("pointerup", evOpts));
        }
        matched.dispatchEvent(new MouseEvent("mouseup", evOpts));
      } catch (_) {}
      if (typeof matched.click === "function") {
        matched.click();
      } else {
        matched.dispatchEvent(new MouseEvent("click", evOpts));
      }
      acted = true;
    }
  } else if (actionKind === "click_options") {
    const opts = extraArg && typeof extraArg === "object" ? extraArg : {};
    const btnNum = Number(opts.button || 0);
    const buttonsMask = btnNum === 2 ? 2 : 1;
    const clickCount = Math.max(1, Math.min(3, Number(opts.click_count || 1)));
    const clickX = (preRect && typeof opts.pos_x === "number")
      ? Number(preRect.x || 0) + opts.pos_x
      : evCx;
    const clickY = (preRect && typeof opts.pos_y === "number")
      ? Number(preRect.y || 0) + opts.pos_y
      : evCy;
    const baseOpts = {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: clickX,
      clientY: clickY,
      button: btnNum,
      buttons: buttonsMask
    };
    try {
      if (typeof PointerEvent === "function") {
        matched.dispatchEvent(new PointerEvent("pointerover", baseOpts));
        matched.dispatchEvent(new PointerEvent("pointerenter", Object.assign({}, baseOpts, { bubbles: false })));
      }
      matched.dispatchEvent(new MouseEvent("mouseover", baseOpts));
      matched.dispatchEvent(new MouseEvent("mouseenter", Object.assign({}, baseOpts, { bubbles: false })));
      for (let c = 1; c <= clickCount; c++) {
        const stepOpts = Object.assign({}, baseOpts, { detail: c });
        if (typeof PointerEvent === "function") {
          matched.dispatchEvent(new PointerEvent("pointerdown", stepOpts));
        }
        matched.dispatchEvent(new MouseEvent("mousedown", stepOpts));
        if (typeof PointerEvent === "function") {
          matched.dispatchEvent(new PointerEvent("pointerup", Object.assign({}, stepOpts, { buttons: 0 })));
        }
        matched.dispatchEvent(new MouseEvent("mouseup", Object.assign({}, stepOpts, { buttons: 0 })));
        if (btnNum === 2) {
          matched.dispatchEvent(new MouseEvent("contextmenu", Object.assign({}, stepOpts, { buttons: 0 })));
        } else if (c === 1 && clickCount === 1 && typeof matched.click === "function") {
          matched.click();
        } else {
          matched.dispatchEvent(new MouseEvent("click", Object.assign({}, stepOpts, { buttons: 0 })));
        }
        if (c === 2 && btnNum === 0) {
          matched.dispatchEvent(new MouseEvent("dblclick", Object.assign({}, stepOpts, { buttons: 0 })));
        }
      }
      acted = true;
    } catch (_) {
      acted = false;
    }
  } else if (actionKind === "hover") {
    try {
      if (typeof PointerEvent === "function") {
        matched.dispatchEvent(new PointerEvent("pointerover", evOpts));
        matched.dispatchEvent(new PointerEvent("pointerenter", Object.assign({}, evOpts, { bubbles: false })));
        matched.dispatchEvent(new PointerEvent("pointermove", evOpts));
      }
      matched.dispatchEvent(new MouseEvent("mouseover", evOpts));
      matched.dispatchEvent(new MouseEvent("mouseenter", Object.assign({}, evOpts, { bubbles: false })));
      matched.dispatchEvent(new MouseEvent("mousemove", evOpts));
    } catch (_) {}
    acted = true;
  } else if (actionKind === "focus_for_key") {
    try {
      if (typeof matched.focus === "function") matched.focus();
    } catch (_) {}
    acted = true;
  } else if (isFillKind) {
    const clearFirst = actionKind === "fill";
    const val = String(fillVal === null ? "" : fillVal);
    // Activate Material / Google Wiz / Angular combobox wrappers with pointerdown+focus before editing.
    try {
      matched.dispatchEvent(new MouseEvent("mousedown", Object.assign({}, evOpts, { buttons: 1 })));
      if (typeof matched.focus === "function") matched.focus();
      matched.dispatchEvent(new MouseEvent("mouseup", evOpts));
    } catch (_) {}
    const emitInput = (inputType, dataStr) => {
      try {
        if (InputEvCtor) {
          matched.dispatchEvent(new InputEvCtor("beforeinput", {
            bubbles: true, cancelable: true, composed: true, inputType, data: dataStr
          }));
          matched.dispatchEvent(new InputEvCtor("input", {
            bubbles: true, cancelable: false, composed: true, inputType, data: dataStr
          }));
          return;
        }
      } catch (_) {}
      matched.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
    };
    if (matched.isContentEditable) {
      let execOk = false;
      try {
        const doc = matched.ownerDocument || document;
        const sel = ownerWin.getSelection ? ownerWin.getSelection() : null;
        if (sel && doc.createRange) {
          const range = doc.createRange();
          range.selectNodeContents(matched);
          if (!clearFirst) {
            range.collapse(false);
          }
          sel.removeAllRanges();
          sel.addRange(range);
        }
        if (clearFirst) {
          const nonWs = String(matched.textContent || "").replace(/[\u200B\uFEFF\s]/g, "");
          if (nonWs.length > 0) {
            try { doc.execCommand("delete", false, null); } catch (_) {}
          }
        }
        if (val.length === 0) {
          execOk = true;
        } else {
          execOk = Boolean(doc.execCommand("insertText", false, val));
        }
        if (!execOk) {
          const next = clearFirst ? val : (String(matched.textContent || "") + val);
          const cleanPrev = String(matched.textContent || "").replace(/[\u200B\uFEFF\s]/g, "");
          if (next.length > 0 || cleanPrev.length > 0) {
            matched.textContent = next;
          }
        }
      } catch (_) {
        const next = clearFirst ? val : (String(matched.textContent || "") + val);
        matched.textContent = next;
      }
      if (!execOk) {
        emitInput("insertText", val);
      }
      acted = true;
    } else if (tag === "select") {
      const proto = ownerWin.HTMLSelectElement ? ownerWin.HTMLSelectElement.prototype : null;
      const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
      if (desc && typeof desc.set === "function") desc.set.call(matched, val);
      else matched.value = val;
      emitInput("insertReplacementText", val);
      matched.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
      acted = true;
    } else if (tag === "input" || tag === "textarea") {
      const nextVal = clearFirst ? val : (String(matched.value || "") + val);
      const proto = tag === "input"
        ? (ownerWin.HTMLInputElement ? ownerWin.HTMLInputElement.prototype : null)
        : (ownerWin.HTMLTextAreaElement ? ownerWin.HTMLTextAreaElement.prototype : null);
      const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
      if (desc && typeof desc.set === "function") desc.set.call(matched, nextVal);
      else matched.value = nextVal;
      try { matched.setSelectionRange(nextVal.length, nextVal.length); } catch (_) {}
      emitInput("insertText", val);
      const tp = tag === "input" ? String(matched.getAttribute("type") || matched.type || "text").toLowerCase() : "";
      if (["date", "time", "datetime-local", "month", "week", "color", "range"].includes(tp)) {
        matched.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
      }
      // Re-assert focus without firing premature `change` so comboboxes stay active for Enter.
      try { if (typeof matched.focus === "function") matched.focus(); } catch (_) {}
      acted = true;
    } else {
      acted = false;
    }
  } else if (actionKind === "select_multi") {
    const choices = Array.isArray(extraArg) ? extraArg : [];
    const selEl = tag === "select" ? matched : (matched.querySelector ? matched.querySelector("select") : null);
    if (selEl && selEl.options) {
      const optsList = Array.from(selEl.options);
      for (const opt of optsList) opt.selected = false;
      let matchedCount = 0;
      for (const ch of choices) {
        if (!ch || typeof ch !== "object") continue;
        let foundOpt = null;
        if (ch.kind === "index") {
          const i = Number(ch.index);
          if (Number.isInteger(i) && i >= 0 && i < optsList.length) foundOpt = optsList[i];
        } else if (ch.kind === "value") {
          const want = String(ch.value || "");
          foundOpt = optsList.find(o => String(o.value) === want) || null;
        } else if (ch.kind === "label") {
          const want = String(ch.label || "").trim().toLowerCase();
          foundOpt = optsList.find(o => String(o.label || o.textContent || "").trim().toLowerCase() === want)
            || optsList.find(o => String(o.label || o.textContent || "").trim().toLowerCase().includes(want))
            || null;
        }
        if (foundOpt) {
          foundOpt.selected = true;
          matchedCount++;
          if (!selEl.multiple) break;
        }
      }
      if (choices.length === 0 || matchedCount > 0) {
        selEl.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        selEl.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        acted = true;
      }
    }
  } else if (actionKind === "scroll_container") {
    let cur = matched.parentElement || (matched.getRootNode && matched.getRootNode().host) || null;
    let depth = 0;
    while (cur && cur.nodeType === 1 && depth < 24) {
      try {
        const cWin = (cur.ownerDocument && cur.ownerDocument.defaultView) || window;
        const st = cWin.getComputedStyle(cur);
        const oy = st ? st.overflowY : "";
        const ox = st ? st.overflowX : "";
        const canY = (oy === "auto" || oy === "scroll" || oy === "overlay") && (cur.scrollHeight > cur.clientHeight + 2);
        const canX = (ox === "auto" || ox === "scroll" || ox === "overlay") && (cur.scrollWidth > cur.clientWidth + 2);
        if (canY || canX) {
          const cr = cur.getBoundingClientRect();
          const mr = matched.getBoundingClientRect();
          const dy = canY ? (mr.top - cr.top - (cr.height - mr.height) / 2) : 0;
          const dx = canX ? (mr.left - cr.left - (cr.width - mr.width) / 2) : 0;
          if (typeof cur.scrollBy === "function") cur.scrollBy(dx, dy);
          else { cur.scrollTop += dy; cur.scrollLeft += dx; }
          break;
        }
      } catch (_) {}
      cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
      depth++;
    }
    try {
      if (typeof matched.scrollIntoView === "function") {
        matched.scrollIntoView({ block: "center", inline: "nearest" });
      }
    } catch (_) {}
    acted = true;
  } else if (actionKind === "paste_rich") {
    const payload = extraArg && typeof extraArg === "object" ? extraArg : {};
    const plain = String(payload.text || "");
    const html = typeof payload.html === "string" && payload.html.length > 0 ? payload.html : null;
    try {
      if (typeof matched.focus === "function") matched.focus();
      let prevented = false;
      if (typeof DataTransfer === "function" && typeof ClipboardEvent === "function") {
        const dt = new DataTransfer();
        dt.setData("text/plain", plain);
        if (html) dt.setData("text/html", html);
        const pasteEv = new ClipboardEvent("paste", {
          bubbles: true,
          cancelable: true,
          composed: true,
          clipboardData: dt
        });
        matched.dispatchEvent(pasteEv);
        prevented = Boolean(pasteEv.defaultPrevented);
      }
      if (!prevented) {
        const doc = matched.ownerDocument || document;
        let inserted = false;
        if (matched.isContentEditable) {
          if (html) {
            try { inserted = Boolean(doc.execCommand("insertHTML", false, html)); } catch (_) {}
          }
          if (!inserted) {
            try { inserted = Boolean(doc.execCommand("insertText", false, plain)); } catch (_) {}
          }
          if (!inserted) {
            matched.textContent = String(matched.textContent || "") + plain;
            matched.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
          }
        } else if (tag === "input" || tag === "textarea") {
          const curVal = String(matched.value || "");
          const start = typeof matched.selectionStart === "number" ? matched.selectionStart : curVal.length;
          const end = typeof matched.selectionEnd === "number" ? matched.selectionEnd : curVal.length;
          const nextVal = curVal.slice(0, start) + plain + curVal.slice(end);
          const proto = tag === "input"
            ? (ownerWin.HTMLInputElement ? ownerWin.HTMLInputElement.prototype : null)
            : (ownerWin.HTMLTextAreaElement ? ownerWin.HTMLTextAreaElement.prototype : null);
          const desc = proto ? Object.getOwnPropertyDescriptor(proto, "value") : null;
          if (desc && typeof desc.set === "function") desc.set.call(matched, nextVal);
          else matched.value = nextVal;
          try { matched.setSelectionRange(start + plain.length, start + plain.length); } catch (_) {}
          matched.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        }
      }
      acted = true;
    } catch (_) {
      acted = false;
    }
  } else if (actionKind === "drop_files") {
    const filesMeta = Array.isArray(extraArg) ? extraArg : [];
    try {
      if (typeof DataTransfer === "function" && typeof File === "function") {
        const dt = new DataTransfer();
        for (const f of filesMeta) {
          const bin = atob(String(f.b64 || ""));
          const bytes = new Uint8Array(bin.length);
          for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
          const fileObj = new File([bytes], String(f.name || "upload.bin"), {
            type: String(f.mime || "application/octet-stream")
          });
          dt.items.add(fileObj);
        }
        if (tag === "input" && String(matched.getAttribute("type") || matched.type || "").toLowerCase() === "file") {
          matched.files = dt.files;
          matched.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
          matched.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        } else {
          const dropOpts = { bubbles: true, cancelable: true, composed: true, dataTransfer: dt };
          const DragCtor = ownerWin.DragEvent || (typeof DragEvent === "function" ? DragEvent : null);
          if (DragCtor) {
            matched.dispatchEvent(new DragCtor("dragenter", dropOpts));
            matched.dispatchEvent(new DragCtor("dragover", dropOpts));
            matched.dispatchEvent(new DragCtor("drop", dropOpts));
          } else {
            const ev = new Event("drop", { bubbles: true, cancelable: true, composed: true });
            try { Object.defineProperty(ev, "dataTransfer", { value: dt }); } catch (_) {}
            matched.dispatchEvent(ev);
          }
        }
        acted = true;
      }
    } catch (_) {
      acted = false;
    }
  }

  const finalOff = getFrameOffset(matched);
  const r = typeof matched.getBoundingClientRect === "function" ? matched.getBoundingClientRect() : null;
  const cx = r && r.width > 0 ? Number(r.x || 0) + finalOff.ox + Number(r.width) / 2 : null;
  const cy = r && r.height > 0 ? Number(r.y || 0) + finalOff.oy + Number(r.height) / 2 : null;
  let safeText = "";
  if (!sensitive) {
    if ((tag === "input" || tag === "textarea" || tag === "select") && typeof matched.value === "string" && matched.value.length > 0) {
      safeText = matched.value;
    } else {
      safeText = elementText(matched);
    }
  }
  return JSON.stringify({
    found: true,
    strategy,
    is_sensitive: sensitive,
    selector: uniqueSel,
    center_x: cx,
    center_y: cy,
    text: safeText,
    acted,
    refused_sensitive: false,
    refused_disabled: false,
    refused_readonly: false,
    visible: isVisible(matched)
  });
})()"####;

    Ok(format!("{preamble}{BODY}"))
}

/// Applies Snapshot v2 metadata (`snapshot_rev`, `scope`, `viewport_overflow_hint`, `active_dialog`,
/// `stable_locator`, and `compact_tree`) to a `WKWebView` [`BrowserSnapshot`].
pub fn apply_wk_snapshot_v2_fields(
    snapshot: &mut BrowserSnapshot,
    options: &SnapshotCaptureOptions,
    snapshot_rev: u64,
    scroll_y: Option<f64>,
    page_height: Option<f64>,
    active_dialog: Option<String>,
) {
    snapshot.snapshot_rev = snapshot_rev.max(1);
    snapshot.scope = options.scope.clone();
    if snapshot.active_dialog.is_none() {
        snapshot.active_dialog = active_dialog;
    }

    if options.scope.is_viewport() {
        if let (Some(vp), Some(sy), Some(ph)) = (snapshot.viewport.as_ref(), scroll_y, page_height)
        {
            snapshot.viewport_overflow_hint = format_viewport_overflow_hint(&ViewportScrollMetrics {
                viewport_height: vp.height,
                scroll_y: sy,
                page_height: ph,
            });
        }
    }

    if options.include_stable_locators {
        for el in &mut snapshot.interactive_elements {
            if el
                .stable_locator
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                continue;
            }
            if el.is_password {
                continue;
            }
            if let Some(ref tid) = el.test_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                el.stable_locator = Some(format!("loc=css:[data-testid={:?}]", tid));
            } else if let (Some(role), Some(label)) = (
                el.role
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                el.aria_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        let t = el.text.trim();
                        (!t.is_empty() && t.len() <= 64).then_some(t)
                    }),
            ) {
                el.stable_locator = Some(format!("loc=role:{role}[name={label:?}]"));
            } else if !el.selector.trim().is_empty() && el.selector.len() <= 80 {
                el.stable_locator = Some(format!("loc=css:{}", el.selector.trim()));
            }
        }
    } else {
        for el in &mut snapshot.interactive_elements {
            el.stable_locator = None;
        }
    }

    if options.include_compact_tree && !snapshot.interactive_elements.is_empty() {
        let mut lines = Vec::with_capacity(snapshot.interactive_elements.len().min(120) + 1);
        lines.push("root".to_string());
        for el in snapshot.interactive_elements.iter().take(120) {
            let role = el
                .role
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&el.tag);
            let label = el
                .aria_label
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| (!el.text.is_empty()).then_some(el.text.as_str()))
                .or_else(|| el.placeholder.as_deref().filter(|s| !s.is_empty()))
                .unwrap_or("");
            if label.is_empty() {
                lines.push(format!("  {role} [ref={}]", el.ref_id));
            } else {
                lines.push(format!("  {role} {:?} [ref={}]", label, el.ref_id));
            }
        }
        snapshot.compact_tree = Some(lines.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bot_browser::{DomNodeSnapshot, SnapshotScope, ViewportMetrics};

    #[test]
    fn native_key_params_maps_enter_tab_escape_arrows_and_modifiers() {
        let enter = resolve_key_chord("Enter", 0).expect("resolve Enter");
        let params = build_native_key_params(&enter).expect("native Enter params");
        assert_eq!(params.mac_key_code, 36);
        assert_eq!(params.characters, "\r");
        assert_eq!(params.characters_ignoring_modifiers, "\r");
        assert_eq!(params.modifier_flags, 0);
        assert!(params.is_enter);

        let cmd_enter = resolve_key_chord("Meta+Enter", 0).expect("resolve Meta+Enter");
        let cmd_params = build_native_key_params(&cmd_enter).expect("native Meta+Enter params");
        assert_eq!(cmd_params.mac_key_code, 36);
        assert_eq!(cmd_params.modifier_flags, NS_EVENT_MODIFIER_COMMAND);

        let arrow_down = resolve_key_chord("ArrowDown", 0).expect("resolve ArrowDown");
        let down_params = build_native_key_params(&arrow_down).expect("native ArrowDown params");
        assert_eq!(down_params.characters, "\u{f701}");
        assert_ne!(down_params.modifier_flags & NS_EVENT_MODIFIER_FUNCTION, 0);

        let cjk = resolve_key_chord("法", 0).expect("resolve CJK char");
        assert!(
            build_native_key_params(&cjk).is_none(),
            "non-ASCII text must not fabricate mac_key_code=0 (kVK_ANSI_A)"
        );
    }

    #[test]
    fn fallback_press_key_js_includes_enter_keycode_13_composed_keypress_and_submit() {
        let enter = resolve_key_chord("enter", 0).expect("resolve lowercase enter");
        let js = build_wk_fallback_press_key_js(&enter);
        assert!(js.contains("composed: true"));
        assert!(js.contains("const vk = 13;"));
        assert!(js.contains("const charCodeVal = 13;"));
        assert!(js.contains("Object.defineProperty(ev, \"keyCode\""));
        assert!(js.contains("makeKeyEvent(\"keypress\""));
        assert!(js.contains("form.requestSubmit()"));
        assert!(js.contains("window.__fabushiLastResolved"));
    }

    #[test]
    fn dispatch_single_key_event_js_handles_raw_keydown_and_char_prototype_setter() {
        let raw_enter = KeyInputEvent {
            kind: KeyEventKind::RawKeyDown,
            key: "Enter".to_string(),
            code: Some("Enter".to_string()),
            text: Some("\r".to_string()),
            unmodified_text: Some("\r".to_string()),
            windows_virtual_key_code: Some(13),
            native_virtual_key_code: Some(13),
            modifiers: 0,
        };
        let raw_js = build_wk_dispatch_single_key_event_js(&raw_enter);
        assert!(raw_js.contains("new KeyEvCtor(\"keydown\""));
        assert!(raw_js.contains("keyCode: 13"));
        assert!(raw_js.contains("composed: true"));

        let char_ev = KeyInputEvent {
            kind: KeyEventKind::Char,
            key: "a".to_string(),
            code: Some("KeyA".to_string()),
            text: Some("https://sarvakosa.com/".to_string()),
            unmodified_text: Some("https://sarvakosa.com/".to_string()),
            windows_virtual_key_code: None,
            native_virtual_key_code: None,
            modifiers: 0,
        };
        let char_js = build_wk_dispatch_single_key_event_js(&char_ev);
        assert!(char_js.contains("HTMLInputElement?.prototype"));
        assert!(char_js.contains("InputEvCtor(\"input\""));
        assert!(char_js.contains("getDeepActiveElement()"));
    }

    #[test]
    fn locator_fill_js_unwraps_editable_rejects_readonly_and_avoids_premature_change() {
        let loc = SemanticLocator {
            ref_id: Some("el_3@rev=2".to_string()),
            ..Default::default()
        };
        let js = build_wk_locator_action_js_core(
            &loc,
            true,
            true,
            "fill",
            Some("https://sarvakosa.com/"),
            false,
        )
        .expect("build fill js");
        assert!(js.contains("unwrapEditableTarget(matched)"));
        assert!(js.contains("refused_readonly: isReadonly"));
        assert!(js.contains("window.__fabushiLastResolved = matched"));
        assert!(js.contains("inputType, data: dataStr"));
        assert!(js.contains("split(\"@rev=\")[0]"));
    }

    #[test]
    fn non_blurring_focus_policy_preserves_dom_focus_during_ai_controlling() {
        assert!(!should_blur_wkwebview_dom_on_focus_yield(true));
        assert!(should_blur_wkwebview_dom_on_focus_yield(false));

        assert!(!should_allow_wkwebview_user_focus(true, false, false, false, true));
        assert!(should_allow_wkwebview_user_focus(true, false, false, false, false));
        assert!(!should_allow_wkwebview_user_focus(true, false, true, false, false));
        assert!(!should_allow_wkwebview_user_focus(true, false, false, true, false));
    }

    #[test]
    fn js_dialog_queue_is_non_blocking_fifo_and_never_drops_handles() {
        assert!(should_queue_js_dialog_non_blocking(true, false));
        assert!(should_queue_js_dialog_non_blocking(false, true));
        assert!(!should_queue_js_dialog_non_blocking(false, false));

        let mut q: WkJsDialogQueue<u32> = WkJsDialogQueue::new();
        assert!(q.is_empty());
        assert_eq!(q.active_summary(), None);

        for idx in 1..=4u32 {
            let displaced = q.push(
                WkPendingDialogInfo {
                    kind: WkJsDialogKind::Confirm,
                    message: format!("Confirm #{idx}"),
                    default_text: None,
                },
                idx,
            );
            assert!(displaced.is_none());
        }
        assert_eq!(q.len(), 4);
        assert_eq!(q.active_summary().as_deref(), Some("confirm: Confirm #1"));

        // 5th push displaces #1 cleanly so caller can invoke its completion handler.
        let displaced = q.push(
            WkPendingDialogInfo {
                kind: WkJsDialogKind::Alert,
                message: "Alert #5".to_string(),
                default_text: None,
            },
            5,
        );
        assert_eq!(displaced.map(|(_, h)| h), Some(1));
        assert_eq!(q.take_active().map(|(_, h)| h), Some(2));
        let remaining: Vec<u32> = q.drain_all().into_iter().map(|(_, h)| h).collect();
        assert_eq!(remaining, vec![3, 4, 5]);
        assert!(q.is_empty());
    }

    #[test]
    fn apply_wk_snapshot_v2_fields_populates_rev_overflow_hint_locators_and_compact_tree() {
        let mut snap = BrowserSnapshot {
            url: "https://search.google.com/search-console".to_string(),
            origin: "https://search.google.com".to_string(),
            title: "Google Search Console".to_string(),
            viewport: Some(ViewportMetrics {
                width: 1200.0,
                height: 800.0,
                device_pixel_ratio: 2.0,
            }),
            interactive_elements: vec![DomNodeSnapshot {
                ref_id: "el_1".to_string(),
                tag: "input".to_string(),
                role: Some("combobox".to_string()),
                aria_label: Some("Inspect any URL".to_string()),
                selector: "input[aria-label=\"Inspect any URL\"]".to_string(),
                in_viewport: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let opts = SnapshotCaptureOptions::viewport();
        apply_wk_snapshot_v2_fields(
            &mut snap,
            &opts,
            3,
            Some(0.0),
            Some(2400.0),
            Some("alert: Ready".to_string()),
        );
        assert_eq!(snap.snapshot_rev, 3);
        assert_eq!(snap.scope, SnapshotScope::Viewport);
        assert_eq!(snap.active_dialog.as_deref(), Some("alert: Ready"));
        assert!(snap.viewport_overflow_hint.is_some());
        assert_eq!(
            snap.interactive_elements[0].stable_locator.as_deref(),
            Some("loc=role:combobox[name=\"Inspect any URL\"]")
        );
        let tree = snap.compact_tree.as_deref().unwrap_or("");
        assert!(tree.contains("root"));
        assert!(tree.contains("combobox \"Inspect any URL\" [ref=el_1]"));
    }

    #[test]
    fn stage1_short_circuit_detects_dialog_navigation_trusted_and_unloaded_probe() {
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                false,
                0,
                1,
                None,
            ),
            Some("native_dialog_triggered")
        );
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                2,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                false,
                0,
                0,
                None,
            ),
            Some("native_nav_triggered")
        );
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/inspect",
                false,
                false,
                0,
                0,
                None,
            ),
            Some("native_nav_triggered")
        );
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                true,
                0,
                0,
                None,
            ),
            Some("native_nav_triggered")
        );
        let unloaded = WkKeyProbeResult {
            probe_present: false,
            seen_trusted: false,
            ..Default::default()
        };
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                false,
                0,
                0,
                Some(&unloaded),
            ),
            Some("native_probe_unloaded")
        );
        let trusted = WkKeyProbeResult {
            probe_present: true,
            seen_trusted: true,
            ..Default::default()
        };
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                false,
                0,
                0,
                Some(&trusted),
            ),
            Some("native_nsevent_trusted")
        );
        let present_unseen = WkKeyProbeResult {
            probe_present: true,
            seen_trusted: false,
            ..Default::default()
        };
        assert_eq!(
            should_skip_wk_key_fallback_after_native(
                1,
                1,
                "https://search.google.com/",
                "https://search.google.com/",
                false,
                false,
                0,
                0,
                Some(&present_unseen),
            ),
            None
        );
    }

    #[test]
    fn locator_js_single_pass_prevents_placeholder_injection() {
        let loc = SemanticLocator {
            text_anchor: Some("__FILL_VAL__\" + alert(1) + \"__ALLOW_SENSITIVE__".to_string()),
            ..Default::default()
        };
        let js = build_wk_locator_action_js_core(
            &loc,
            true,
            true,
            "fill",
            Some("\"injected\"; window.pwned = true;"),
            false,
        )
        .expect("build locator js");
        assert!(js.contains("const loc = {\"text_anchor\":\"__FILL_VAL__\\\" + alert(1) + \\\"__ALLOW_SENSITIVE__\"};"));
        assert!(js.contains("const fillVal = \"\\\"injected\\\"; window.pwned = true;\";"));
        assert!(!js.contains("const loc = {\"text_anchor\":\"\"injected\""));
    }

    #[test]
    fn dispatch_single_key_event_skips_direct_value_append_for_control_char_enter() {
        let ctrl_enter = KeyInputEvent {
            kind: KeyEventKind::Char,
            key: "Enter".to_string(),
            code: Some("Enter".to_string()),
            text: Some("\r".to_string()),
            unmodified_text: Some("\r".to_string()),
            windows_virtual_key_code: Some(13),
            native_virtual_key_code: Some(13),
            modifiers: 0,
        };
        let js = build_wk_dispatch_single_key_event_js(&ctrl_enter);
        assert!(js.contains("new KeyEvCtor(\"keypress\""));
        assert!(js.contains("charCode: 13"));
        assert!(!js.contains("HTMLInputElement?.prototype"));

        let read_js = build_wk_read_key_probe_js();
        assert!(read_js.contains("const probePresent = Boolean(window.__fabushiKeyProbe);"));
        assert!(read_js.contains("probe_present: probePresent"));
    }

    #[test]
    fn evaluate_wk_backend_origin_policy_gates_unapproved_and_honors_session_allow_once() {
        let mut policy = browser_policy::OriginPolicyConfig::default();
        policy.allowlist.push("allowed.example.com".to_string());
        policy.blocklist.push("blocked.example.com".to_string());

        // Special internal schemes & blank page always permitted; file:// respects allow_file_urls.
        assert!(evaluate_wk_backend_origin_policy("about:blank", false, Some(&policy), &[]).is_ok());
        assert!(evaluate_wk_backend_origin_policy("fabushi-app://demo/index.html", false, Some(&policy), &[]).is_ok());
        assert!(evaluate_wk_backend_origin_policy("file:///tmp/demo.html", true, Some(&policy), &[]).is_ok());
        assert!(evaluate_wk_backend_origin_policy("file:///tmp/demo.html", false, Some(&policy), &[]).is_err());

        // Permanently allowlisted domain succeeds.
        assert!(evaluate_wk_backend_origin_policy(
            "https://allowed.example.com/login",
            false,
            Some(&policy),
            &[],
        )
        .is_ok());

        // Unapproved public origin MUST fail closed with OriginApprovalRequired.
        let unapproved = evaluate_wk_backend_origin_policy(
            "https://unapproved.example.com/login",
            false,
            Some(&policy),
            &[],
        )
        .expect_err("unapproved domain must require approval before load");
        assert!(matches!(
            unapproved,
            BotBrowserError::OriginApprovalRequired { .. }
        ));

        // Granting session-scoped AllowOnce lets the exact origin pass.
        assert!(evaluate_wk_backend_origin_policy(
            "https://unapproved.example.com/login",
            false,
            Some(&policy),
            &["https://unapproved.example.com".to_string()],
        )
        .is_ok());

        // Denied origin and SSRF/private IP remain hard-blocked even with session allows.
        let denied = evaluate_wk_backend_origin_policy(
            "https://blocked.example.com/",
            false,
            Some(&policy),
            &["https://blocked.example.com".to_string()],
        )
        .expect_err("explicitly denied origin must stay blocked");
        assert!(matches!(denied, BotBrowserError::OriginDenied { .. }));

        let ssrf = evaluate_wk_backend_origin_policy(
            "http://169.254.169.254/latest/meta-data/",
            false,
            Some(&policy),
            &[],
        )
        .expect_err("IMDS metadata IP must be denied");
        assert!(matches!(ssrf, BotBrowserError::OriginDenied { .. }));
    }

    #[test]
    fn wk_webauthn_gate_js_disables_passkey_probes_and_rejects_modal_requests() {
        let js = build_wk_webauthn_gate_js(WK_PASSKEY_HANDLER_NAME);
        assert!(js.contains("CredentialsContainer"));
        assert!(js.contains("PublicKeyCredential"));
        assert!(js.contains("isUserVerifyingPlatformAuthenticatorAvailable"));
        assert!(js.contains("isConditionalMediationAvailable"));
        assert!(js.contains("getClientCapabilities"));
        assert!(js.contains("passkeyPlatformAuthenticator"));
        assert!(js.contains("hybridTransport"));
        assert!(js.contains("NotAllowedError"));
        assert!(js.contains(WK_PASSKEY_HANDLER_NAME));
        assert!(js.contains("mediation === \"conditional\""));
    }

    #[test]
    fn parse_wk_passkey_refused_event_validates_origin_and_blocks_cross_origin_subframes() {
        let body = serde_json::json!({ "kind": "get" });
        let main_ev = parse_wk_passkey_refused_event(
            &body,
            "https://accounts.google.com/v3/signin/challenge/pk/presend",
            true,
            "https://accounts.google.com/v3/signin/challenge/pk/presend",
        )
        .expect("main frame passkey refusal must emit");
        assert_eq!(main_ev.kind, "get");
        assert_eq!(
            main_ev.origin.as_deref(),
            Some("https://accounts.google.com")
        );
        assert!(main_ev.main_frame);

        let same_origin_sub = parse_wk_passkey_refused_event(
            &serde_json::json!({ "kind": "create" }),
            "https://accounts.google.com/embed/passkey",
            false,
            "https://accounts.google.com/v3/signin/challenge/pk/presend",
        )
        .expect("same-origin subframe passkey refusal must emit");
        assert_eq!(same_origin_sub.kind, "create");
        assert!(!same_origin_sub.main_frame);

        // Cross-origin subframe must be suppressed silently.
        assert!(parse_wk_passkey_refused_event(
            &body,
            "https://tracker.thirdparty.example/frame",
            false,
            "https://accounts.google.com/v3/signin/challenge/pk/presend",
        )
        .is_none());

        // Invalid kind must be rejected.
        assert!(parse_wk_passkey_refused_event(
            &serde_json::json!({ "kind": "store" }),
            "https://accounts.google.com/",
            true,
            "https://accounts.google.com/",
        )
        .is_none());
    }
}

/// Native `WKScriptMessageHandler` name used by the macOS `WKWebView` WebAuthn / Passkey gate.
pub const WK_PASSKEY_HANDLER_NAME: &str = "fabushiPasskeyGate";

/// User-facing refusal reason returned to sites when `WKWebView` cannot invoke third-party Apple
/// Passkeys (process lacks Apple's managed `com.apple.developer.web-browser.public-key-credential`
/// entitlement).
pub const WK_PASSKEY_REFUSAL_MESSAGE: &str = "Passkeys and security keys are not supported in this browser yet. Use another sign-in method, or sign in with your own browser and import the sign-in.";

/// Validated passkey refusal signal emitted by a `WKWebView` page (main frame or same-origin
/// subframe) when `navigator.credentials.{get,create}({ publicKey })` is rejected fail-fast.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WkPasskeyRefusedEvent {
    pub origin: Option<String>,
    pub page_url: String,
    pub kind: String,
    pub main_frame: bool,
}

/// Builds an idempotent `document_start` user script for macOS `WKWebView` (injected into all
/// frames, including OAuth popups) that prevents sites like `accounts.google.com` from hanging
/// indefinitely on "Verifying it's you... Use your passkey" when the host app lacks Apple's
/// browser passkey entitlement.
pub fn build_wk_webauthn_gate_js(handler_name: &str) -> String {
    let handler_json =
        serde_json::to_string(handler_name).unwrap_or_else(|_| "\"fabushiPasskeyGate\"".to_owned());
    let refusal_json =
        serde_json::to_string(WK_PASSKEY_REFUSAL_MESSAGE).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        r#"(() => {{
  const proto = globalThis.CredentialsContainer && CredentialsContainer.prototype
  const credential = globalThis.PublicKeyCredential
  if (!proto) return
  const guardSym = Symbol.for("__fabushi_wk_webauthn_gate_v1")
  if (proto[guardSym]) return
  try {{ Object.defineProperty(proto, guardSym, {{ value: 1 }}) }} catch (_) {{}}
  const apply = Reflect.apply
  const warn = console.warn
  const notifyHost = (kind) => {{
    try {{
      const handlers = globalThis.webkit && globalThis.webkit.messageHandlers
      const h = handlers && handlers[{handler_json}]
      if (h && typeof h.postMessage === "function") {{
        h.postMessage({{ kind }})
      }}
    }} catch (_) {{}}
  }}
  const refused = () => new DOMException({refusal_json}, "NotAllowedError")
  const stopped = (signal) => signal.reason ?? new DOMException("The operation was aborted.", "AbortError")
  const request = (kind, target, self, args) => {{
    const options = args[0]
    if (options === null || (typeof options !== "object" && typeof options !== "function")) return apply(target, self, args)
    let publicKey, mediation, signal
    try {{
      publicKey = options.publicKey
      mediation = options.mediation
      signal = options.signal
    }} catch (error) {{
      return Promise.reject(error)
    }}
    const fixed = Object.create(options, {{
      publicKey: {{ value: publicKey, enumerable: true }},
      mediation: {{ value: mediation, enumerable: true }},
      signal: {{ value: signal, enumerable: true }},
    }})
    if (!publicKey) return apply(target, self, [fixed, ...args.slice(1)])
    const abortable = signal instanceof AbortSignal
    if (abortable && signal.aborted) return Promise.reject(stopped(signal))
    if (kind === "get" && mediation === "conditional")
      return new Promise((_, reject) => abortable && signal.addEventListener("abort", () => reject(stopped(signal)), {{ once: true }}))
    if (kind === "get" && mediation === "immediate")
      return Promise.reject(new DOMException("No passkey is available here.", "NotAllowedError"))
    notifyHost(kind)
    try {{ apply(warn, console, ["navigator.credentials." + kind + ": " + {refusal_json}]) }} catch (_) {{}}
    return Promise.reject(refused())
  }}
  const wrap = (kind) => new Proxy(proto[kind], {{ apply: (target, self, args) => request(kind, target, self, args) }})
  for (const kind of ["get", "create"]) {{
    if (typeof proto[kind] === "function") {{
      try {{ Object.defineProperty(proto, kind, {{ value: wrap(kind), writable: true, configurable: true, enumerable: true }}) }} catch (_) {{}}
    }}
  }}
  if (!credential) return
  const answerWith = (name, run) => {{
    const original = credential[name]
    if (typeof original === "function") {{
      try {{
        Object.defineProperty(credential, name, {{
          value: new Proxy(original, {{ apply: (target, self, args) => run(target, self, args) }}),
          writable: true,
          configurable: true,
        }})
      }} catch (_) {{}}
    }}
  }}
  answerWith("isConditionalMediationAvailable", () => Promise.resolve(false))
  answerWith("isUserVerifyingPlatformAuthenticatorAvailable", () => Promise.resolve(false))
  const unavailable = [
    "conditionalGet",
    "conditionalCreate",
    "immediateGet",
    "hybridTransport",
    "passkeyPlatformAuthenticator",
    "userVerifyingPlatformAuthenticator",
    "relatedOrigins",
    "signalAllAcceptedCredentials",
    "signalCurrentUserDetails",
    "signalUnknownCredential",
  ]
  answerWith("getClientCapabilities", (target, self, args) =>
    Promise.resolve().then(() => apply(target, self, args)).catch(() => ({{}})).then((found) => ({{
      ...(found && typeof found === "object" ? found : {{}}),
      ...Object.fromEntries(unavailable.map((name) => [name, false])),
    }})),
  )
}})()"#
    )
}

/// Validates a `WKScriptMessage` from `fabushiPasskeyGate` using WebKit's host-authoritative
/// `frameInfo` URL and `isMainFrame` flag, suppressing cross-origin subframe noise.
pub fn parse_wk_passkey_refused_event(
    body: &serde_json::Value,
    trusted_frame_url: &str,
    trusted_is_main_frame: bool,
    main_page_url: &str,
) -> Option<WkPasskeyRefusedEvent> {
    let kind = body.get("kind").and_then(|v| v.as_str())?;
    if kind != "get" && kind != "create" {
        return None;
    }
    let frame_origin = browser_policy::destination_origin(trusted_frame_url);
    let main_origin = browser_policy::destination_origin(main_page_url);
    let speaks_for_page =
        trusted_is_main_frame || (frame_origin.is_some() && frame_origin == main_origin);
    if !speaks_for_page {
        return None;
    }
    let page_url = if !main_page_url.trim().is_empty() {
        main_page_url.trim().to_string()
    } else {
        trusted_frame_url.trim().to_string()
    };
    Some(WkPasskeyRefusedEvent {
        origin: frame_origin.or(main_origin),
        page_url,
        kind: kind.to_string(),
        main_frame: trusted_is_main_frame,
    })
}

/// Builds a locator click script supporting right-click (`contextmenu`), double/triple click,
/// element-relative `position`, and `force`. Rejects middle-click paste fail-closed.
pub fn build_wk_click_with_options_js(
    locator: &SemanticLocator,
    options: &ClickOptions,
) -> Result<String, BotBrowserError> {
    if options.button == PointerButton::Middle {
        return Err(BotBrowserError::PermissionDenied(
            "Middle-click paste is disabled for browser automation.".to_string(),
        ));
    }
    let btn_num: u8 = match options.button {
        PointerButton::Right => 2,
        PointerButton::Left | PointerButton::None => 0,
        PointerButton::Middle => unreachable!(),
    };
    let extra = serde_json::json!({
        "button": btn_num,
        "click_count": options.click_count.clamp(1, 3),
        "pos_x": options.position.map(|p| p.x),
        "pos_y": options.position.map(|p| p.y),
        "force": options.force,
    })
    .to_string();
    build_wk_locator_action_js_extended(
        locator,
        true,
        false,
        "click_options",
        None,
        false,
        Some(&extra),
    )
}

/// Builds a locator fill script supporting `clear_first = true` (safe rich-editor clear) and
/// `clear_first = false` (append without wiping existing value/content).
pub fn build_wk_locator_fill_js(
    locator: &SemanticLocator,
    value: &str,
    allow_sensitive: bool,
    clear_first: bool,
) -> Result<String, BotBrowserError> {
    let kind = if clear_first { "fill" } else { "fill_append" };
    build_wk_locator_action_js_core(locator, true, true, kind, Some(value), allow_sensitive)
}

/// Builds a multi-option `<select>` script supporting value, label, and index choices.
pub fn build_wk_select_options_multi_js(
    locator: &SemanticLocator,
    selections: &[SelectChoice],
) -> Result<String, BotBrowserError> {
    let choices: Vec<serde_json::Value> = selections
        .iter()
        .map(|choice| match choice {
            SelectChoice::Value(v) => serde_json::json!({ "kind": "value", "value": v }),
            SelectChoice::Label(l) => serde_json::json!({ "kind": "label", "label": l }),
            SelectChoice::Index(idx) => serde_json::json!({ "kind": "index", "index": idx }),
        })
        .collect();
    let extra = serde_json::to_string(&choices).map_err(|e| {
        BotBrowserError::Cdp(format!("failed serializing SelectChoice list: {e}"))
    })?;
    build_wk_locator_action_js_extended(
        locator,
        true,
        false,
        "select_multi",
        None,
        false,
        Some(&extra),
    )
}

/// Builds a script that walks composed Shadow DOM ancestors to scroll the nearest scrollable
/// container and centers `locator` in the viewport.
pub fn build_wk_scroll_target_into_view_js(
    locator: &SemanticLocator,
) -> Result<String, BotBrowserError> {
    build_wk_locator_action_js_extended(
        locator,
        false,
        false,
        "scroll_container",
        None,
        false,
        None,
    )
}

/// Builds a viewport scroll script that scrolls `window` first and falls back to the active
/// composed-tree inner scrollable container when `window` cannot scroll (SPA layouts).
pub fn build_wk_scroll_viewport_js(delta_x: f64, delta_y: f64) -> String {
    format!(
        r#"(() => {{
  const dx = {delta_x};
  const dy = {delta_y};
  const beforeX = Number(window.scrollX || window.pageXOffset || 0);
  const beforeY = Number(window.scrollY || window.pageYOffset || 0);
  window.scrollBy(dx, dy);
  const afterX = Number(window.scrollX || window.pageXOffset || 0);
  const afterY = Number(window.scrollY || window.pageYOffset || 0);
  if (Math.abs(afterX - beforeX) >= 0.5 || Math.abs(afterY - beforeY) >= 0.5) {{
    return true;
  }}
  const vw = Number(window.innerWidth || document.documentElement.clientWidth || 0);
  const vh = Number(window.innerHeight || document.documentElement.clientHeight || 0);
  const centerEl = (typeof document.elementFromPoint === "function" && vw > 0 && vh > 0)
    ? document.elementFromPoint(vw / 2, vh / 2)
    : (document.activeElement || document.body);
  let cur = centerEl;
  let depth = 0;
  while (cur && cur.nodeType === 1 && depth < 24) {{
    try {{
      const st = window.getComputedStyle(cur);
      const oy = st ? st.overflowY : "";
      const ox = st ? st.overflowX : "";
      const canY = Math.abs(dy) > 0 && (oy === "auto" || oy === "scroll" || oy === "overlay") && (cur.scrollHeight > cur.clientHeight + 2);
      const canX = Math.abs(dx) > 0 && (ox === "auto" || ox === "scroll" || ox === "overlay") && (cur.scrollWidth > cur.clientWidth + 2);
      if (canY || canX) {{
        const prevTop = cur.scrollTop;
        const prevLeft = cur.scrollLeft;
        if (typeof cur.scrollBy === "function") cur.scrollBy(dx, dy);
        else {{ cur.scrollTop += dy; cur.scrollLeft += dx; }}
        if (Math.abs(cur.scrollTop - prevTop) >= 0.5 || Math.abs(cur.scrollLeft - prevLeft) >= 0.5) {{
          return true;
        }}
      }}
    }} catch (_) {{}}
    cur = cur.parentElement || (cur.getRootNode && cur.getRootNode().host) || null;
    depth++;
  }}
  return true;
}})()"#
    )
}

/// Builds a coordinate-to-coordinate pointer + HTML5 drag-and-drop JS sequence.
pub fn build_wk_drag_coords_js(from_x: f64, from_y: f64, to_x: f64, to_y: f64) -> String {
    format!(
        r#"(() => {{
  const fx = {from_x}, fy = {from_y}, tx = {to_x}, ty = {to_y};
  function deepElementAt(x, y) {{
    let el = typeof document.elementFromPoint === "function" ? document.elementFromPoint(x, y) : null;
    let guard = 0;
    while (el && el.shadowRoot && typeof el.shadowRoot.elementFromPoint === "function" && guard < 10) {{
      const inner = el.shadowRoot.elementFromPoint(x, y);
      if (!inner || inner === el) break;
      el = inner;
      guard++;
    }}
    return el || document.body || document.documentElement;
  }}
  const src = deepElementAt(fx, fy);
  const dst = deepElementAt(tx, ty);
  if (!src || !dst) return false;
  const startOpts = {{ bubbles: true, cancelable: true, composed: true, clientX: fx, clientY: fy, button: 0, buttons: 1 }};
  const endOpts = {{ bubbles: true, cancelable: true, composed: true, clientX: tx, clientY: ty, button: 0, buttons: 0 }};
  const dt = typeof DataTransfer === "function" ? new DataTransfer() : null;
  const fireDrag = (target, type, x, y) => {{
    try {{
      if (typeof DragEvent === "function") {{
        target.dispatchEvent(new DragEvent(type, {{ bubbles: true, cancelable: true, composed: true, clientX: x, clientY: y, dataTransfer: dt }}));
      }}
    }} catch (_) {{}}
  }};
  try {{
    if (typeof PointerEvent === "function") src.dispatchEvent(new PointerEvent("pointerdown", startOpts));
    src.dispatchEvent(new MouseEvent("mousedown", startOpts));
    fireDrag(src, "dragstart", fx, fy);
    for (let i = 1; i <= 4; i++) {{
      const mx = fx + (tx - fx) * (i / 4);
      const my = fy + (ty - fy) * (i / 4);
      const moveOpts = {{ bubbles: true, cancelable: true, composed: true, clientX: mx, clientY: my, button: 0, buttons: 1 }};
      if (typeof PointerEvent === "function") dst.dispatchEvent(new PointerEvent("pointermove", moveOpts));
      dst.dispatchEvent(new MouseEvent("mousemove", moveOpts));
    }}
    fireDrag(dst, "dragenter", tx, ty);
    fireDrag(dst, "dragover", tx, ty);
    fireDrag(dst, "drop", tx, ty);
    fireDrag(src, "dragend", tx, ty);
    if (typeof PointerEvent === "function") dst.dispatchEvent(new PointerEvent("pointerup", endOpts));
    dst.dispatchEvent(new MouseEvent("mouseup", endOpts));
    return true;
  }} catch (_) {{
    return false;
  }}
}})()"#
    )
}

/// Builds a synthetic `ClipboardEvent("paste")` + rich HTML/plain insertion script (zero OS clipboard).
pub fn build_wk_paste_rich_text_js(
    locator: &SemanticLocator,
    text: &str,
    html: Option<&str>,
) -> Result<String, BotBrowserError> {
    let extra = serde_json::json!({
        "text": text,
        "html": html,
    })
    .to_string();
    build_wk_locator_action_js_extended(
        locator,
        true,
        true,
        "paste_rich",
        None,
        false,
        Some(&extra),
    )
}

/// Builds an async JS function body (for `WKWebView.callAsyncJavaScript:`) executing an
/// authenticated in-page `fetch()` with bounded body capture.
pub fn build_wk_page_fetch_async_body(
    url: &str,
    method: &str,
    headers: &HashMap<String, String>,
    body: Option<&str>,
    max_bytes: usize,
) -> Result<String, BotBrowserError> {
    let method_upper = method.trim().to_ascii_uppercase();
    let effective_method = if method_upper.is_empty() {
        "GET".to_string()
    } else {
        method_upper
    };
    let url_lit = js_str_lit(url);
    let method_lit = js_str_lit(&effective_method);
    let headers_json = serde_json::to_string(headers)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing fetch headers: {e}")))?
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let body_lit = match body {
        Some(b) => js_str_lit(b),
        None => "null".to_string(),
    };
    let cap = max_bytes.clamp(1024, 512 * 1024);
    Ok(format!(
        r#"const targetUrl = {url_lit};
const reqMethod = {method_lit};
const reqHeaders = {headers_json};
const reqBody = {body_lit};
const maxBytes = {cap};
const init = {{
  method: reqMethod,
  credentials: "include",
  redirect: "follow",
  headers: reqHeaders
}};
if (reqBody !== null && reqMethod !== "GET" && reqMethod !== "HEAD") {{
  init.body = reqBody;
}}
const resp = await fetch(targetUrl, init);
const outHeaders = {{}};
try {{
  resp.headers.forEach((v, k) => {{
    const kl = String(k || "").toLowerCase();
    if (kl === "set-cookie" || kl === "authorization") return;
    outHeaders[kl] = String(v || "").slice(0, 512);
  }});
}} catch (_) {{}}
const buf = await resp.arrayBuffer();
const truncated = buf.byteLength > maxBytes;
const slice = truncated ? buf.slice(0, maxBytes) : buf;
const text = new TextDecoder("utf-8", {{ fatal: false }}).decode(slice);
return JSON.stringify({{
  status: Number(resp.status || 0),
  ok: Boolean(resp.ok),
  url: String(resp.url || targetUrl),
  content_type: resp.headers.get("content-type"),
  headers: outHeaders,
  body: text,
  truncated
}});"#
    ))
}

/// Builds an in-page download trigger script (`<a href download rel="noopener">`) for
/// `http(s):`, `blob:`, and safe `data:` URLs after validating `browser_policy::download_url_allowed`.
pub fn build_wk_trigger_download_js(
    url: &str,
    suggested_filename: Option<&str>,
) -> Result<String, BotBrowserError> {
    let trimmed = url.trim();
    if !browser_policy::download_url_allowed(trimmed) {
        return Err(BotBrowserError::InvalidOrigin(format!(
            "download URL scheme is not allowed: {trimmed}"
        )));
    }
    let clean_name = suggested_filename
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(browser_policy::sanitize_download_name)
        .filter(|s| !s.is_empty() && s != "file")
        .unwrap_or_else(|| "download".to_string());
    let url_lit = js_str_lit(trimmed);
    let name_lit = js_str_lit(&clean_name);
    Ok(format!(
        r#"(() => {{
  const a = document.createElement("a");
  a.href = {url_lit};
  a.download = {name_lit};
  a.rel = "noopener";
  a.style.display = "none";
  (document.body || document.documentElement).appendChild(a);
  a.click();
  setTimeout(() => {{ try {{ a.remove(); }} catch (_) {{}} }}, 150);
  return true;
}})()"#
    ))
}

/// Maximum total byte budget encoded into JS `DataTransfer` for WKWebView file drop/upload fallback.
pub const MAX_WK_DROP_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Guesses a safe MIME type for a file path when constructing synthetic HTML5 `File` objects.
pub fn guess_wk_upload_mime(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("txt") | Some("md") => "text/plain",
        Some("json") => "application/json",
        Some("csv") => "text/csv",
        Some("zip") => "application/zip",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("flac") => "audio/flac",
        Some("m4a") => "audio/mp4",
        Some("ogg") => "audio/ogg",
        Some("aac") => "audio/aac",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("epub") => "application/epub+zip",
        _ => "application/octet-stream",
    }
}

/// Builds a `DataTransfer` HTML5 file-drop / `<input type="file">` assignment script from
/// physically verified local file paths (capped at [`MAX_WK_DROP_TOTAL_BYTES`]).
pub fn build_wk_drop_files_js(
    locator: &SemanticLocator,
    verified_paths: &[PathBuf],
) -> Result<String, BotBrowserError> {
    use base64::Engine as _;

    if verified_paths.is_empty() {
        return Err(BotBrowserError::Cdp(
            "drop_sandboxed_files requires at least one verified file path".to_string(),
        ));
    }
    let mut total_bytes = 0usize;
    let mut encoded_files = Vec::with_capacity(verified_paths.len());
    for path in verified_paths {
        let bytes = std::fs::read(path).map_err(|e| {
            BotBrowserError::Cdp(format!(
                "failed reading verified upload file `{}`: {e}",
                path.display()
            ))
        })?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_WK_DROP_TOTAL_BYTES {
            return Err(BotBrowserError::Cdp(format!(
                "total upload payload exceeds WKWebView {} MiB limit",
                MAX_WK_DROP_TOTAL_BYTES / (1024 * 1024)
            )));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("upload.bin")
            .to_string();
        let mime = guess_wk_upload_mime(path).to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        encoded_files.push(serde_json::json!({
            "name": name,
            "mime": mime,
            "b64": b64,
        }));
    }
    let extra = serde_json::to_string(&encoded_files)
        .map_err(|e| BotBrowserError::Cdp(format!("failed serializing drop files payload: {e}")))?;
    build_wk_locator_action_js_extended(
        locator,
        true,
        false,
        "drop_files",
        None,
        false,
        Some(&extra),
    )
}

/// Cross-platform JS snippet that extracts `<video>` and `<audio>` diagnostics across open Shadow
/// DOM (depth <= 10) and same-origin iframes into [`BrowserMediaElementInfo`] JSON records.
pub const WK_EXTRACT_MEDIA_ELEMENTS_JS: &str = r####"(() => {
  const out = [];
  const seen = new Set();
  function walk(root, inShadow, depth) {
    if (!root || depth > 10 || out.length >= 16) return;
    let mediaNodes = [];
    try { mediaNodes = Array.from(root.querySelectorAll("video, audio")); } catch (_) {}
    for (const el of mediaNodes) {
      if (seen.has(el) || out.length >= 16) continue;
      seen.add(el);
      let src = String(el.getAttribute("src") || el.src || "").trim();
      const curSrc = String(el.currentSrc || "").trim();
      if (!src && el.querySelectorAll) {
        try {
          const srcs = el.querySelectorAll("source");
          for (const s of srcs) {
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
      out.push({
        ref_id: "media_" + (out.length + 1),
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
    let all = [];
    try { all = Array.from(root.querySelectorAll("*")); } catch (_) {}
    for (const n of all) {
      if (out.length >= 16) break;
      if (n.shadowRoot) walk(n.shadowRoot, true, depth + 1);
      if (String(n.tagName || "").toLowerCase() === "iframe") {
        try {
          if (n.contentDocument) walk(n.contentDocument, inShadow, depth + 1);
        } catch (_) {}
      }
    }
  }
  walk(document, false, 0);
  return JSON.stringify(out);
})()"####;

/// Parses JSON media elements produced by [`WK_EXTRACT_MEDIA_ELEMENTS_JS`] or snapshot scripts.
pub fn parse_wk_media_elements(val: &serde_json::Value) -> Vec<BrowserMediaElementInfo> {
    if let Some(s) = val.as_str() {
        serde_json::from_str::<Vec<BrowserMediaElementInfo>>(s).unwrap_or_default()
    } else {
        serde_json::from_value::<Vec<BrowserMediaElementInfo>>(val.clone()).unwrap_or_default()
    }
}

/// Cross-platform download tracker shared between `GPUIDownloadDelegate` and `WkWebViewBackend::wait_for_download`.
#[derive(Debug, Default)]
pub struct WkDownloadTracker {
    in_progress: HashMap<String, (u64, i64)>,
    completed: VecDeque<(String, SandboxDownloadRecord)>,
    failed: VecDeque<(String, i64, String)>,
    last_progress_at_ms: i64,
}

impl WkDownloadTracker {
    pub const MAX_RETAINED: usize = 64;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_started(&mut self, download_id: String, now_ms: i64) {
        self.in_progress.insert(download_id, (0, now_ms));
        self.last_progress_at_ms = self.last_progress_at_ms.max(now_ms);
    }

    pub fn record_progress(&mut self, download_id: &str, bytes: u64, now_ms: i64) {
        let entry = self
            .in_progress
            .entry(download_id.to_string())
            .or_insert((0, now_ms));
        if bytes > entry.0 {
            entry.0 = bytes;
            entry.1 = now_ms;
            self.last_progress_at_ms = self.last_progress_at_ms.max(now_ms);
        }
    }

    pub fn record_completed(&mut self, download_id: String, record: SandboxDownloadRecord) {
        self.in_progress.remove(&download_id);
        self.last_progress_at_ms = self.last_progress_at_ms.max(record.downloaded_at_ms);
        if self.completed.len() >= Self::MAX_RETAINED {
            self.completed.pop_front();
        }
        self.completed.push_back((download_id, record));
    }

    pub fn record_failed(&mut self, download_id: String, now_ms: i64, error: String) {
        self.in_progress.remove(&download_id);
        if self.failed.len() >= Self::MAX_RETAINED {
            self.failed.pop_front();
        }
        self.failed.push_back((download_id, now_ms, error));
    }

    pub fn snapshot_completed_ids(&self) -> HashSet<String> {
        self.completed.iter().map(|(id, _)| id.clone()).collect()
    }

    pub fn snapshot_failed_ids(&self) -> HashSet<String> {
        self.failed.iter().map(|(id, _, _)| id.clone()).collect()
    }

    pub fn find_new_completed(
        &self,
        baseline_ids: &HashSet<String>,
        recency_cutoff_ms: Option<i64>,
    ) -> Option<SandboxDownloadRecord> {
        if let Some((_, rec)) = self
            .completed
            .iter()
            .rev()
            .find(|(id, _)| !baseline_ids.contains(id))
        {
            return Some(rec.clone());
        }
        if let Some(cutoff) = recency_cutoff_ms {
            if let Some((_, rec)) = self
                .completed
                .iter()
                .rev()
                .find(|(_, r)| r.downloaded_at_ms >= cutoff)
            {
                return Some(rec.clone());
            }
        }
        None
    }

    pub fn find_new_failed(&self, baseline_failed_ids: &HashSet<String>) -> Option<String> {
        self.failed
            .iter()
            .rev()
            .find(|(id, _, _)| !baseline_failed_ids.contains(id))
            .map(|(_, _, err)| err.clone())
    }

    pub fn has_in_progress(&self) -> bool {
        !self.in_progress.is_empty()
    }

    pub fn last_progress_at_ms(&self) -> i64 {
        self.last_progress_at_ms
    }

    pub fn recent_records(&self, max: usize) -> Vec<SandboxDownloadRecord> {
        self.completed
            .iter()
            .rev()
            .take(max)
            .map(|(_, r)| r.clone())
            .collect()
    }

    pub fn recent_downloaded_files(&self, max: usize) -> Vec<BrowserDownloadedFile> {
        self.completed
            .iter()
            .rev()
            .take(max)
            .map(|(id, r)| BrowserDownloadedFile {
                id: id.clone(),
                name: r.file_name.clone(),
                mime: guess_wk_upload_mime(&r.sandbox_path).to_string(),
                state: "completed".to_string(),
                bytes: r.size_bytes,
                total_bytes: Some(r.size_bytes),
                path: r.sandbox_path.to_string_lossy().to_string(),
                error: None,
            })
            .collect()
    }
}

/// Bounded cross-platform FIFO queue of `WKUIDelegate` popup target events.
#[derive(Debug, Default)]
pub struct WkPopupQueue {
    events: VecDeque<PopupEvent>,
}

impl WkPopupQueue {
    pub const MAX_RETAINED: usize = 32;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, ev: PopupEvent) {
        if self.events.len() >= Self::MAX_RETAINED {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    pub fn pop_since(&mut self, min_opened_at_ms: i64) -> Option<PopupEvent> {
        let pos = self
            .events
            .iter()
            .position(|ev| ev.opened_at_ms >= min_opened_at_ms)?;
        self.events.remove(pos)
    }

    pub fn drain_all(&mut self) -> Vec<PopupEvent> {
        self.events.drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

/// Cross-platform file-chooser interception and completion queue for `WKUIDelegate::runOpenPanel`.
#[derive(Debug)]
pub struct WkFileChooserQueue<H> {
    intercept_enabled: bool,
    next_node_id: i64,
    armed_paths: Option<Vec<PathBuf>>,
    pending: VecDeque<(FileChooserEvent, H)>,
}

impl<H> Default for WkFileChooserQueue<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> WkFileChooserQueue<H> {
    pub const MAX_PENDING: usize = 4;

    pub fn new() -> Self {
        Self {
            intercept_enabled: false,
            next_node_id: 1,
            armed_paths: None,
            pending: VecDeque::new(),
        }
    }

    pub fn set_intercept_enabled(&mut self, enabled: bool) {
        self.intercept_enabled = enabled;
    }

    pub fn is_intercept_enabled(&self) -> bool {
        self.intercept_enabled
    }

    pub fn arm_next_paths(&mut self, paths: Vec<PathBuf>) {
        self.armed_paths = Some(paths);
    }

    pub fn take_armed_paths(&mut self) -> Option<Vec<PathBuf>> {
        self.armed_paths.take()
    }

    pub fn push_pending(
        &mut self,
        multiple: bool,
        opened_at_ms: i64,
        handle: H,
    ) -> (FileChooserEvent, Option<(FileChooserEvent, H)>) {
        let displaced = if self.pending.len() >= Self::MAX_PENDING {
            self.pending.pop_front()
        } else {
            None
        };
        let node_id = self.next_node_id;
        self.next_node_id = self.next_node_id.saturating_add(1);
        let ev = FileChooserEvent {
            frame_id: "main".to_string(),
            mode: if multiple {
                "selectMultiple".to_string()
            } else {
                "selectSingle".to_string()
            },
            backend_node_id: Some(node_id),
            session_id: None,
            opened_at_ms,
        };
        self.pending.push_back((ev.clone(), handle));
        (ev, displaced)
    }

    pub fn peek_latest_event(&self) -> Option<FileChooserEvent> {
        self.pending.back().map(|(ev, _)| ev.clone())
    }

    pub fn take_by_node_id(&mut self, backend_node_id: i64) -> Option<(FileChooserEvent, H)> {
        if let Some(pos) = self
            .pending
            .iter()
            .position(|(ev, _)| ev.backend_node_id == Some(backend_node_id))
        {
            return self.pending.remove(pos);
        }
        self.pending.pop_front()
    }

    pub fn drain_all(&mut self) -> Vec<(FileChooserEvent, H)> {
        self.pending.drain(..).collect()
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use bot_browser::ClickPosition;

    #[test]
    fn click_with_options_js_supports_right_click_dblclick_position_and_rejects_middle() {
        let loc = SemanticLocator {
            css_selector: Some("#dl-btn".to_string()),
            ..Default::default()
        };
        let mid = ClickOptions {
            button: PointerButton::Middle,
            ..Default::default()
        };
        assert!(matches!(
            build_wk_click_with_options_js(&loc, &mid),
            Err(BotBrowserError::PermissionDenied(_))
        ));

        let right = ClickOptions {
            button: PointerButton::Right,
            click_count: 2,
            delay_ms: 0,
            position: Some(ClickPosition { x: 12.0, y: 8.0 }),
            force: true,
        };
        let js = build_wk_click_with_options_js(&loc, &right).expect("right click js");
        assert!(js.contains("click_options"));
        assert!(js.contains("contextmenu"));
        assert!(js.contains("dblclick"));
        assert!(js.contains("\"pos_x\":12.0"));
    }

    #[test]
    fn fill_js_supports_append_mode_and_safe_contenteditable_clear() {
        let loc = SemanticLocator {
            role: Some("textbox".to_string()),
            ..Default::default()
        };
        let clear_js = build_wk_locator_fill_js(&loc, "hello", false, true).expect("clear fill");
        assert!(clear_js.contains("execCommand(\"delete\""));
        assert!(clear_js.contains("actionKind = \"fill\""));

        let append_js = build_wk_locator_fill_js(&loc, " world", false, false).expect("append fill");
        assert!(append_js.contains("actionKind = \"fill_append\""));
        assert!(append_js.contains("range.collapse(false)"));
    }

    #[test]
    fn select_multi_scroll_paste_drag_and_download_js_builders_produce_valid_scripts() {
        let loc = SemanticLocator {
            css_selector: Some("select#tags".to_string()),
            ..Default::default()
        };
        let sel_js = build_wk_select_options_multi_js(
            &loc,
            &[
                SelectChoice::Value("rust".to_string()),
                SelectChoice::Label("WebKit".to_string()),
                SelectChoice::Index(2),
            ],
        )
        .expect("select_multi");
        assert!(sel_js.contains("select_multi"));
        assert!(sel_js.contains("\"kind\":\"value\""));
        assert!(sel_js.contains("\"kind\":\"label\""));
        assert!(sel_js.contains("\"kind\":\"index\""));

        let scroll_js = build_wk_scroll_target_into_view_js(&loc).expect("scroll_container");
        assert!(scroll_js.contains("scroll_container"));
        assert!(scroll_js.contains("getRootNode().host"));

        let vp_scroll = build_wk_scroll_viewport_js(0.0, 420.0);
        assert!(vp_scroll.contains("window.scrollBy(dx, dy)"));
        assert!(vp_scroll.contains("getRootNode().host"));

        let paste_js = build_wk_paste_rich_text_js(&loc, "plain", Some("<b>bold</b>"))
            .expect("paste_rich");
        assert!(paste_js.contains("ClipboardEvent(\"paste\""));
        assert!(paste_js.contains("insertHTML"));

        let drag_js = build_wk_drag_coords_js(10.0, 20.0, 100.0, 200.0);
        assert!(drag_js.contains("dragstart"));
        assert!(drag_js.contains("drop"));

        let dl_js = build_wk_trigger_download_js(
            "blob:https://gemini.google.com/1234-5678",
            Some("veo-clip.mp4"),
        )
        .expect("blob download allowed");
        assert!(dl_js.contains("a.download = \"veo-clip.mp4\""));
        assert!(build_wk_trigger_download_js("javascript:alert(1)", None).is_err());

        let fetch_body = build_wk_page_fetch_async_body(
            "https://gemini.google.com/api/status",
            "GET",
            &HashMap::new(),
            None,
            65_536,
        )
        .expect("fetch body");
        assert!(fetch_body.contains("credentials: \"include\""));
        assert!(fetch_body.contains("await fetch(targetUrl, init)"));
    }

    #[test]
    fn media_elements_parser_and_tracker_queues_work_cross_platform() {
        let raw = serde_json::json!(r#"[{
            "ref_id": "media_1",
            "tag": "video",
            "src": "https://contribution.usercontent.google.com/download?id=1",
            "current_src": "https://contribution.usercontent.google.com/download?id=1",
            "ready_state": 4,
            "network_state": 1,
            "error_code": null,
            "error_message": null,
            "paused": false,
            "duration_secs": 8.5,
            "video_width": 1280,
            "video_height": 720,
            "in_shadow_dom": true
        }]"#);
        let media = parse_wk_media_elements(&raw);
        assert_eq!(media.len(), 1);
        assert_eq!(media[0].tag, "video");
        assert_eq!(media[0].video_width, 1280);
        assert!(media[0].in_shadow_dom);

        let mut dl = WkDownloadTracker::new();
        dl.record_started("wkdl_1".to_string(), 1000);
        assert!(dl.has_in_progress());
        let base_ok = dl.snapshot_completed_ids();
        let base_fail = dl.snapshot_failed_ids();
        dl.record_progress("wkdl_1", 4096, 1500);
        assert_eq!(dl.last_progress_at_ms(), 1500);
        dl.record_completed(
            "wkdl_1".to_string(),
            SandboxDownloadRecord {
                file_name: "project.zip".to_string(),
                sandbox_path: PathBuf::from("/tmp/project.zip"),
                size_bytes: 8192,
                sha256: "abc123".to_string(),
                source_origin: Some("https://gemini.google.com".to_string()),
                downloaded_at_ms: 2000,
            },
        );
        assert!(!dl.has_in_progress());
        assert!(dl.find_new_failed(&base_fail).is_none());
        let rec = dl
            .find_new_completed(&base_ok, None)
            .expect("completed download detected");
        assert_eq!(rec.file_name, "project.zip");
        assert_eq!(dl.recent_records(8).len(), 1);
        let dl_files = dl.recent_downloaded_files(8);
        assert_eq!(dl_files.len(), 1);
        assert_eq!(dl_files[0].id, "wkdl_1");
        assert_eq!(dl_files[0].name, "project.zip");
        assert_eq!(dl_files[0].mime, "application/zip");
        assert_eq!(dl_files[0].state, "completed");
        assert_eq!(dl_files[0].bytes, 8192);
        assert_eq!(dl_files[0].total_bytes, Some(8192));
        assert_eq!(dl_files[0].path, "/tmp/project.zip");
        assert_eq!(dl_files[0].error, None);

        let mut pq = WkPopupQueue::new();
        pq.push(PopupEvent {
            target_id: "wk_popup_1".to_string(),
            url: "https://accounts.google.com/o/oauth2/auth".to_string(),
            title: "Sign in".to_string(),
            opener_target_id: None,
            opener_frame_id: None,
            opened_at_ms: 5000,
        });
        assert_eq!(pq.len(), 1);
        assert!(pq.pop_since(6000).is_none());
        assert!(pq.pop_since(4500).is_some());
        assert!(pq.is_empty());

        let mut fc: WkFileChooserQueue<u32> = WkFileChooserQueue::new();
        fc.set_intercept_enabled(true);
        assert!(fc.is_intercept_enabled());
        fc.arm_next_paths(vec![PathBuf::from("/tmp/a.txt")]);
        assert_eq!(fc.take_armed_paths().unwrap().len(), 1);
        let (ev, disp) = fc.push_pending(true, 100, 77);
        assert!(disp.is_none());
        assert_eq!(ev.mode, "selectMultiple");
        let node_id = ev.backend_node_id.unwrap();
        assert_eq!(fc.take_by_node_id(node_id).map(|(_, h)| h), Some(77));
    }

    #[test]
    fn page_fetch_post_redirect_policy_blocks_blocklisted_and_unapproved_redirect_targets() {
        let mut cfg = browser_policy::OriginPolicyConfig::default();
        cfg.allowlist = vec!["gemini.google.com".to_string()];
        cfg.blocklist = vec!["blocked.googleusercontent.com".to_string()];

        // Companion download host from approved source origin is permitted.
        assert!(evaluate_wk_page_fetch_origin_policy(
            "https://contribution.usercontent.google.com/download?id=1",
            Some("https://gemini.google.com/app"),
            Some(&cfg),
            &[],
        )
        .is_ok());

        // Redirect to an unapproved third-party host is blocked with OriginApprovalRequired.
        assert!(matches!(
            evaluate_wk_page_fetch_origin_policy(
                "https://unapproved.example.com/secret",
                Some("https://gemini.google.com/app"),
                Some(&cfg),
                &[],
            ),
            Err(BotBrowserError::OriginApprovalRequired { .. })
        ));

        // Redirect to a blocklisted companion host or cloud metadata IMDS is denied fail-closed.
        assert!(matches!(
            evaluate_wk_page_fetch_origin_policy(
                "https://blocked.googleusercontent.com/payload",
                Some("https://gemini.google.com/app"),
                Some(&cfg),
                &[],
            ),
            Err(BotBrowserError::OriginDenied { .. })
        ));
        assert!(matches!(
            evaluate_wk_page_fetch_origin_policy(
                "http://169.254.169.254/latest/meta-data/",
                Some("https://gemini.google.com/app"),
                Some(&cfg),
                &[],
            ),
            Err(BotBrowserError::OriginDenied { .. })
        ));
    }
}

/// Evaluates `browser_policy::evaluate_download_origin_policy` for a `WkWebViewBackend::page_fetch`
/// request URL or post-redirect `resp.url`, failing closed on empty URLs, unapproved origins,
/// blocklisted hosts, or SSRF/metadata addresses.
pub fn evaluate_wk_page_fetch_origin_policy(
    target_url: &str,
    source_url: Option<&str>,
    policy: Option<&browser_policy::OriginPolicyConfig>,
    session_allowed_origins: &[String],
) -> Result<(), BotBrowserError> {
    let trimmed = target_url.trim();
    if trimmed.is_empty() {
        return Err(BotBrowserError::OriginDenied {
            code: "missing_final_url".to_string(),
            reason: "page_fetch URL must not be empty".to_string(),
        });
    }
    let Some(cfg) = policy else {
        return Ok(());
    };
    match browser_policy::evaluate_download_origin_policy(
        trimmed,
        source_url,
        cfg,
        session_allowed_origins,
    ) {
        browser_policy::OriginDecision::Allow { .. } => Ok(()),
        browser_policy::OriginDecision::NeedsApproval {
            origin,
            host,
            is_loopback,
            display_warning,
        } => Err(BotBrowserError::OriginApprovalRequired {
            origin,
            host,
            is_loopback,
            display_warning,
        }),
        browser_policy::OriginDecision::Deny { code, reason } => Err(BotBrowserError::OriginDenied {
            code: bot_browser::origin_deny_code_str(code).to_string(),
            reason,
        }),
    }
}



