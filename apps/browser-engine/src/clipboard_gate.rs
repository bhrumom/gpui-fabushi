//! Per-tab clipboard write gate matching official `site-permissions.ts:152-157` and
//! `page-prompts.ts:453,468` (READER-7 N5).
//!
//! Chromium's Chrome runtime auto-grants `clipboard-sanitized-write` on user activation without
//! invoking CEF's `on_show_permission_prompt`, so an agent's synthetic click (`Input.dispatch*`)
//! would let a page overwrite the person's OS clipboard via `navigator.clipboard.writeText()`,
//! `navigator.clipboard.write()`, or `document.execCommand("copy"|"cut")`.
//!
//! Parity contract:
//! - Preview tabs (`is_preview`) stay permanently refused (`BrowserSettings.javascript_access_clipboard`
//!   disabled in Blink C++ and `blocked == true` forever).
//! - Actively agent-controlled tabs (`agent_owns_dialogs()`, i.e. `agent_driven && !user_reclaimed`):
//!   every page clipboard write is refused (`NotAllowedError` / `execCommand -> false` /
//!   `permissions.query({ name: "clipboard-write" }) -> "denied"`). Capture-phase `copy`/`cut`
//!   listeners call `stopImmediatePropagation()` ONLY (never `preventDefault()`), so the person's
//!   own `Ctrl+C` / right-click Copy still copies selected text.
//! - Human-driven or human-reclaimed tabs (`!is_preview && !agent_owns_dialogs()`): same-origin
//!   trustworthy contexts (`https:` or loopback) work cleanly even while `Runtime.enable` is
//!   deferred for anti-bot stealth; cross-origin frames and insecure origins stay refused.
//! - Extension pages and popups: allowed iff the extension declared `"clipboardWrite"` in its
//!   manifest (and the tab is non-isolated, non-preview, non-agent-controlled).
//! - The same script makes `window.print()` a sticky no-op on tabs that are or were agent-driven
//!   or preview (extension pages excepted): see `printBlocked` in `clipboard_gate_script`.
//! - Clipboard reads remain separately gated by `TabPermissionHandler::on_show_permission_prompt`
//!   (`CEF_PERMISSION_TYPE_CLIPBOARD` -> `PermissionKind::ClipboardRead`) and inherited-grant checks.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};

/// Internal CDP message ID range owned by `TabClipboardGate` (disjoint above
/// `TabPasskeyGate` `1_500_000_000..1_550_000_000` and `TabMediaGate`
/// `1_550_000_000..1_575_000_000`, below `frame_authority::INTERNAL_ID_BASE = 1_600_000_000`).
pub const CLIPBOARD_GATE_ID_BASE: i32 = 1_575_000_000;

/// Builds `BrowserSettings` for a pane tab, permanently disabling Blink C++
/// `javascript_access_clipboard` & `javascript_dom_paste` on tabs born preview or agent-driven (N5).
pub fn browser_settings(background_color: u32, disable_js_clipboard: bool) -> cef::BrowserSettings {
    let clip = if disable_js_clipboard {
        cef::sys::cef_state_t::STATE_DISABLED
    } else {
        cef::sys::cef_state_t::STATE_DEFAULT
    };
    cef::BrowserSettings {
        windowless_frame_rate: crate::input_fps::pane_fps(),
        background_color,
        javascript_access_clipboard: clip.into(),
        javascript_dom_paste: clip.into(),
        ..Default::default()
    }
}

/// Page-side clipboard write gate injected via `Page.addScriptToEvaluateOnNewDocument`.
///
/// Security invariants:
/// - `secret` is closed inside the IIFE and never stored on `globalThis`.
/// - `answer` and `sync_fn` are defined non-writable, non-configurable, non-enumerable, and
///   require `tok === secret`, so page JS cannot forge an allow or unblock even after inspecting
///   `Object.getOwnPropertyNames(globalThis)`.
/// - `isSameOriginTop` and `isTrustworthy` are frozen ONCE at IIFE boot before page JS runs,
///   defending against `Object.defineProperty(window, "isSecureContext" | "origin", ...)` spoofing.
/// - Binding payloads are built with string concatenation (`'{"id":' + id + '}'`), avoiding
///   `JSON.stringify` / `Object.prototype.toJSON` tampering.
/// - Capture-phase `copy`/`cut` listeners call `stopImmediatePropagation()` ONLY (never
///   `preventDefault()`), preserving human `Ctrl+C` / right-click Copy selection copying while
///   preventing page listeners from overwriting `ev.clipboardData`.
pub fn clipboard_gate_script(
    binding: &str,
    answer: &str,
    sync_fn: &str,
    secret: &str,
    initial_blocked: bool,
    initial_print_blocked: bool,
    ext_clipboard_write: bool,
) -> String {
    let binding_json = serde_json::to_string(binding).unwrap_or_else(|_| "\"_cb\"".to_owned());
    let answer_json = serde_json::to_string(answer).unwrap_or_else(|_| "\"_ca\"".to_owned());
    let sync_json = serde_json::to_string(sync_fn).unwrap_or_else(|_| "\"_cs\"".to_owned());
    let secret_json = serde_json::to_string(secret).unwrap_or_else(|_| "\"_ck\"".to_owned());
    let init_js = if initial_blocked { "true" } else { "false" };
    let print_init_js = if initial_print_blocked { "true" } else { "false" };
    let ext_js = if ext_clipboard_write { "true" } else { "false" };
    format!(
        r#"(() => {{
  "use strict"
  const secret = {secret_json}
  const ask = globalThis[{binding_json}]
  if (typeof ask === "function") {{
    try {{ delete globalThis[{binding_json}] }} catch {{}}
  }}
  if (Object.getOwnPropertyDescriptor(globalThis, {sync_json})) {{
    try {{ globalThis[{sync_json}]({init_js}, {ext_js}, {print_init_js}, secret) }} catch {{}}
    return
  }}
  const apply = Reflect.apply
  const reflectGet = Reflect.get
  const define = Object.defineProperty
  const ProxyCtor = Proxy
  const StringCtor = String
  const fnBind = Function.prototype.bind
  const strToLower = String.prototype.toLowerCase
  const strEndsWith = String.prototype.endsWith
  const MapCtor = Map
  const mapGet = Map.prototype.get
  const mapSet = Map.prototype.set
  const mapDel = Map.prototype.delete
  const PromiseCtor = Promise
  const promiseThen = Promise.prototype.then
  const promiseReject = Promise.reject.bind(Promise)
  const DomExc = DOMException
  const addListener = EventTarget.prototype.addEventListener
  const stopImm = Event.prototype.stopImmediatePropagation
  const waiting = new MapCtor()
  let next = 0
  let blocked = {init_js}
  let printBlocked = {print_init_js}
  let extWriteAllowed = {ext_js}
  const denied = () => new DomExc("Write permission denied.", "NotAllowedError")

  // Freeze frame-origin and secure-context checks ONCE at document boot (before page JS can
  // redefine configurable `window.isSecureContext` or `[Replaceable]` `window.origin`).
  const isSameOriginTop = (() => {{
    try {{
      if (globalThis.top === globalThis) return true
      return globalThis.top.origin === globalThis.origin && globalThis.origin !== "null"
    }} catch {{
      return false
    }}
  }})()

  const isExtPage = (() => {{
    try {{
      return !!(globalThis.location && globalThis.location.protocol === "chrome-extension:")
    }} catch {{
      return false
    }}
  }})()

  const isSecureWeb = (() => {{
    try {{
      if (isExtPage || globalThis.isSecureContext !== true) return false
      const loc = globalThis.location
      const proto = loc && loc.protocol
      if (proto === "https:") return true
      if (proto === "http:") {{
        const host = apply(strToLower, StringCtor((loc && loc.hostname) || ""), [])
        return (
          host === "localhost" ||
          host === "127.0.0.1" ||
          host === "::1" ||
          host === "[::1]" ||
          apply(strEndsWith, host, [".localhost"])
        )
      }}
      return false
    }} catch {{
      return false
    }}
  }})()

  define(globalThis, {answer_json}, {{
    value: (id, allowed, tok) => {{
      if (tok !== secret) return
      const resolve = apply(mapGet, waiting, [id])
      if (!resolve) return
      apply(mapDel, waiting, [id])
      resolve(allowed === true)
    }},
    writable: false,
    configurable: false,
    enumerable: false,
  }})

  define(globalThis, {sync_json}, {{
    value: (nextBlocked, nextExtAllowed, nextPrintBlocked, tok) => {{
      if (tok !== secret) return
      blocked = nextBlocked === true
      if (typeof nextExtAllowed === "boolean") extWriteAllowed = nextExtAllowed
      if (nextPrintBlocked === true) printBlocked = true
    }},
    writable: false,
    configurable: false,
    enumerable: false,
  }})

  const canWriteSync = () => !blocked && isSameOriginTop && (isExtPage ? extWriteAllowed : isSecureWeb)

  const clipProto = globalThis.Clipboard && Clipboard.prototype
  if (clipProto) {{
    for (const name of ["writeText", "write"]) {{
      const orig = clipProto[name]
      if (typeof orig !== "function") continue
      const wrapped = new ProxyCtor(orig, {{
        apply(target, self, args) {{
          if (!canWriteSync()) {{
            return promiseReject(denied())
          }}
          if (isExtPage) {{
            if (typeof ask !== "function") {{
              return promiseReject(denied())
            }}
            const p = new PromiseCtor((resolve) => {{
              const id = ++next
              apply(mapSet, waiting, [id, resolve])
              ask('{{"id":' + id + '}}')
            }})
            return apply(promiseThen, p, [
              (allowed) => (allowed ? apply(target, self, args) : promiseReject(denied())),
            ])
          }}
          // Clean human web tabs intentionally defer `Runtime.enable` for anti-bot stealth, so
          // V8's `V8RuntimeAgentImpl::addBindings` skips installing `ask` on navigated documents.
          // When `ask` is absent on a non-extension web page, `canWriteSync()` has already enforced
          // `!blocked && isSameOriginTop && isSecureWeb` (frozen before page JS ran), so run the
          // native Blink `Clipboard` method synchronously with transient user activation intact.
          if (typeof ask !== "function") {{
            return apply(target, self, args)
          }}
          const p = new PromiseCtor((resolve) => {{
            const id = ++next
            apply(mapSet, waiting, [id, resolve])
            ask('{{"id":' + id + '}}')
          }})
          return apply(promiseThen, p, [
            (allowed) => (allowed ? apply(target, self, args) : promiseReject(denied())),
          ])
        }},
      }})
      define(clipProto, name, {{ value: wrapped, writable: true, configurable: true, enumerable: true }})
    }}
  }}

  const docProto = globalThis.Document && Document.prototype
  if (docProto && typeof docProto.execCommand === "function") {{
    const origExec = docProto.execCommand
    const wrappedExec = new ProxyCtor(origExec, {{
      apply(target, self, args) {{
        let cmd = ""
        try {{
          cmd = apply(strToLower, StringCtor(args[0] ?? ""), [])
        }} catch {{
          return false
        }}
        if ((cmd === "copy" || cmd === "cut") && !canWriteSync()) {{
          return false
        }}
        return apply(target, self, args)
      }},
    }})
    define(docProto, "execCommand", {{ value: wrappedExec, writable: true, configurable: true, enumerable: true }})
  }}

  // Block page `copy`/`cut` listeners from hijacking `ev.clipboardData` while blocked, WITHOUT
  // calling `preventDefault()` so the person's own Ctrl+C / right-click Copy still copies selection.
  for (const evName of ["copy", "cut"]) {{
    apply(addListener, globalThis, [
      evName,
      (ev) => {{
        if (!canWriteSync()) {{
          try {{ apply(stopImm, ev, []) }} catch {{}}
        }}
      }},
      true,
    ])
  }}

  // Print (WS-1): on tabs that are (or were) agent-driven or preview, a page's `print()` does
  // nothing in every frame this script reaches. Its native dialog stops the whole engine until a
  // person closes it, and on these tabs nobody may be there. `printBlocked` stays sticky even when
  // human clicks reclaim clipboard copy access.
  const origPrint = globalThis.print
  const printDesc = Object.getOwnPropertyDescriptor(globalThis, "print")
  if (typeof origPrint === "function" && printDesc && printDesc.configurable) {{
    define(globalThis, "print", {{
      value: new ProxyCtor(origPrint, {{
        apply(target, self, args) {{
          if (printBlocked && !isExtPage) return undefined
          return apply(target, self, args)
        }},
      }}),
      writable: false,
      configurable: false,
      enumerable: true,
    }})
  }}

  const permProto = globalThis.Permissions && Permissions.prototype
  if (permProto && typeof permProto.query === "function") {{
    const origQuery = permProto.query
    const statusNameGetter = globalThis.PermissionStatus && Object.getOwnPropertyDescriptor(PermissionStatus.prototype, "name")?.get
    const wrappedQuery = new ProxyCtor(origQuery, {{
      apply(target, self, args) {{
        let name = ""
        try {{
          name = args[0] && typeof args[0] === "object" ? StringCtor(args[0].name ?? "") : ""
        }} catch {{}}
        return apply(promiseThen, apply(target, self, args), [
          (status) => {{
            let resolvedName = ""
            if (status && statusNameGetter) {{
              try {{ resolvedName = apply(statusNameGetter, status, []) }} catch {{}}
            }}
            const isClipWrite = name === "clipboard-write" || resolvedName === "clipboard-write" || resolvedName === "clipboard_write"
            if (!isClipWrite || canWriteSync()) return status
            return new ProxyCtor(status, {{
              get(t, prop) {{
                if (prop === "state") return "denied"
                const v = reflectGet(t, prop, t)
                return typeof v === "function" ? apply(fnBind, v, [t]) : v
              }},
            }})
          }},
        ])
      }},
    }})
    define(permProto, "query", {{ value: wrappedQuery, writable: true, configurable: true, enumerable: true }})
  }}
}})()"#
    )
}

#[derive(Deserialize)]
struct Ask {
    id: u32,
}

/// A pending async `navigator.clipboard.write{Text}` call awaiting the browser-process verdict.
pub struct ClipboardAsk {
    pub origin: Option<String>,
    pub allow_msg: String,
    pub deny_msg: String,
}

#[derive(Default)]
struct ContextState {
    /// Live `(session_id, execution_context_id)` -> origin (default V8 worlds only).
    contexts: HashMap<(String, i64), String>,
    /// Live attached sessions (`""` for root + every non-extension web OOPIF `session_id`).
    sessions: HashSet<String>,
    /// Current `Page.addScriptToEvaluateOnNewDocument` identifier per session.
    script_ids: HashMap<String, String>,
    /// In-flight `Page.addScriptToEvaluateOnNewDocument` CDP msg id -> `(session_id, generation)`.
    pending_adds: HashMap<i32, (String, u64)>,
}

/// The URL a new tab must hold until its gate script is in place (#643 first-load race, READER-7 22 Nov): a tab born
/// agent-driven opens on `about:blank` and `TabClipboardGate::take_first_load` loads it once the root script is
/// confirmed, so its first document never runs before the wrap. Not for tabs whose context already defers the first
/// load, extension URLs, or `about:blank` itself.
pub fn first_load_hold(agent_driven: bool, context_defers: bool, extension_url: bool, url: &str) -> Option<String> {
    (agent_driven && !context_defers && !extension_url && !url.trim().eq_ignore_ascii_case("about:blank")).then(|| url.to_owned())
}

/// A new tab's `(initial URL, address-bar URL)`, setting `hold` to the URL it must hold (`first_load_hold`).
pub fn first_load_urls(agent_driven: bool, context_defers: bool, extension_url: bool, url: &str, hold: &mut Option<String>) -> (String, String) {
    *hold = first_load_hold(agent_driven, context_defers, extension_url, url);
    let init = if context_defers || hold.is_some() { "about:blank" } else { url };
    (init.to_owned(), hold.as_deref().unwrap_or(init).to_owned())
}

pub struct TabClipboardGate {
    pass_through_popup: bool,
    is_preview: bool,
    blocked: AtomicBool,
    print_blocked: AtomicBool,
    ext_clipboard_write_ids: Arc<Mutex<HashSet<String>>>,
    generation: AtomicU64,
    binding: String,
    answer: String,
    sync_fn: String,
    secret: String,
    next_id: AtomicI32,
    state: Mutex<ContextState>,
    /// The first URL of a tab born agent-driven: it opens on `about:blank` and loads this only
    /// once the root session's gate script is confirmed, so the first document cannot keep a
    /// `Clipboard.prototype.writeText` reference from before the wrap (#643 first-load race).
    first_load: Mutex<Option<String>>,
    first_load_since: Mutex<Option<std::time::Instant>>,
    arm_retry_sent: AtomicBool,
    root_armed: AtomicBool,
}

impl TabClipboardGate {
    /// Maximum time a tab's initial navigation may remain held on `about:blank` waiting for
    /// `Page.addScriptToEvaluateOnNewDocument` before releasing it.
    const FIRST_LOAD_RETRY_AFTER: std::time::Duration = std::time::Duration::from_millis(350);
    const FIRST_LOAD_RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2500);

    pub fn new(
        is_popup: bool,
        is_preview: bool,
        agent_driven: bool,
        initial_ext_cw: bool,
        ext_clipboard_write_ids: Arc<Mutex<HashSet<String>>>,
        first_load: Option<String>,
    ) -> Self {
        // Extension popups that explicitly declared `"clipboardWrite"` (e.g. Bitwarden) pass
        // through without page-side wrapping; popups without `"clipboardWrite"` stay gated.
        let pass_through_popup = is_popup && initial_ext_cw && !is_preview && !agent_driven;
        let initially_blocked = !pass_through_popup && (is_preview || agent_driven || (is_popup && !initial_ext_cw));
        let initially_print_blocked = !pass_through_popup && (is_preview || agent_driven);
        let has_first_load = first_load.is_some();
        Self {
            pass_through_popup,
            is_preview,
            blocked: AtomicBool::new(initially_blocked),
            print_blocked: AtomicBool::new(initially_print_blocked),
            ext_clipboard_write_ids,
            generation: AtomicU64::new(0),
            binding: crate::passkeys::random_token(),
            answer: crate::passkeys::random_token(),
            sync_fn: crate::passkeys::random_token(),
            secret: crate::passkeys::random_token(),
            next_id: AtomicI32::new(0),
            state: Mutex::new(ContextState::default()),
            first_load: Mutex::new(first_load),
            first_load_since: Mutex::new(has_first_load.then(std::time::Instant::now)),
            arm_retry_sent: AtomicBool::new(false),
            root_armed: AtomicBool::new(false),
        }
    }

    /// A navigation while the first load is still held replaces it and waits for the same
    /// confirmation (`true`: the caller must not load). Once armed or once the safety hold
    /// timeout has elapsed, any held URL is dropped and the caller loads immediately (`false`).
    pub fn replace_held_first_load(&self, url: &str) -> bool {
        let mut held = self.first_load.lock().unwrap();
        if held.is_none() {
            return false;
        }
        let timed_out = self
            .first_load_since
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() >= Self::FIRST_LOAD_RELEASE_TIMEOUT);
        if self.root_armed.load(Ordering::Acquire) || timed_out {
            *held = None;
            *self.first_load_since.lock().unwrap() = None;
            return false;
        }
        *held = Some(url.to_owned());
        true
    }

    /// Holds `url` until the root session's gate script is confirmed when `agent_driven` is
    /// true and the root script has not replied yet (e.g. a remote tab whose sign-in cookie gate
    /// released before the root CDP script reply landed).
    pub fn hold_until_root_armed(&self, agent_driven: bool, url: &str) -> bool {
        if !agent_driven
            || self.root_armed.load(Ordering::Acquire)
            || url.trim().eq_ignore_ascii_case("about:blank")
        {
            return false;
        }
        let mut held = self.first_load.lock().unwrap();
        if self.root_armed.load(Ordering::Acquire) {
            return false;
        }
        *held = Some(url.to_owned());
        let mut since = self.first_load_since.lock().unwrap();
        if since.is_none() {
            *since = Some(std::time::Instant::now());
        }
        true
    }

    /// The held first URL, once, after the root session's gate script is confirmed.
    pub fn take_first_load(&self) -> Option<String> {
        if !self.root_armed.load(Ordering::Acquire) {
            return None;
        }
        let url = self.first_load.lock().unwrap().take();
        if url.is_some() {
            *self.first_load_since.lock().unwrap() = None;
        }
        url
    }

    /// Forces taking any held first-load URL (used by `HostMsg::Reload` recovery when a tab is
    /// still sitting on `about:blank`).
    pub fn take_held_first_load_for_reload(&self) -> Option<String> {
        let url = self.first_load.lock().unwrap().take();
        if url.is_some() {
            *self.first_load_since.lock().unwrap() = None;
        }
        url
    }

    /// Marks that initial root `send_dev_tools_message` returned `0`, accelerating retry on the
    /// next engine pump tick without ever resetting the overall 2.5s release watchdog.
    pub fn on_root_attach_send_failed(&self) {
        self.arm_retry_sent.store(false, Ordering::Release);
        let mut since = self.first_load_since.lock().unwrap();
        if let Some(prev) = *since {
            if prev.elapsed() < Self::FIRST_LOAD_RETRY_AFTER {
                *since = Some(
                    std::time::Instant::now()
                        .checked_sub(Self::FIRST_LOAD_RETRY_AFTER)
                        .unwrap_or_else(std::time::Instant::now),
                );
            }
        }
    }

    /// Per-tick watchdog for held initial navigations:
    /// - If `root_armed` is already true (e.g. `main_frame()` was temporarily unavailable in the
    ///   CDP reply callback), releases the held URL immediately.
    /// - If the initial root script reply has not arrived after 350ms, returns a retry batch of
    ///   `attach_messages(None)` once DevTools has finished attaching (bounded to 4 attempts).
    /// - If still unarmed after 2.5s, releases the held URL so the tab is never permanently
    ///   trapped on a dark `about:blank` screen.
    pub fn pump_first_load_hold(&self) -> (Vec<String>, Option<String>) {
        if self.root_armed.load(Ordering::Acquire) {
            return (Vec::new(), self.take_first_load());
        }
        let has_held = self.first_load.lock().unwrap().is_some();
        if !has_held {
            return (Vec::new(), None);
        }
        let elapsed = {
            let mut since = self.first_load_since.lock().unwrap();
            let start = *since.get_or_insert_with(std::time::Instant::now);
            start.elapsed()
        };
        if elapsed >= Self::FIRST_LOAD_RELEASE_TIMEOUT {
            let released = self.first_load.lock().unwrap().take();
            *self.first_load_since.lock().unwrap() = None;
            return (Vec::new(), released);
        }
        if elapsed >= Self::FIRST_LOAD_RETRY_AFTER
            && !self.arm_retry_sent.swap(true, Ordering::AcqRel)
            && self.next_id.load(Ordering::Acquire) < 8
        {
            return (self.attach_messages(None), None);
        }
        (Vec::new(), None)
    }

    pub fn ext_has_clipboard_write(&self, ext_id: &str) -> bool {
        self.ext_clipboard_write_ids.lock().unwrap().contains(ext_id)
    }

    fn build_cdp(&self, method: &str, params: Value, session_id: Option<&str>) -> (i32, String) {
        // Strictly bounded to `1_575_000_000..1_590_000_000`, disjoint from `TabPasskeyGate`
        // (`1_500M..1_550M`), `TabMediaGate` (`1_550M..1_575M`), and `SW_WAKE_ID_BASE` (`1_590M`).
        let id = CLIPBOARD_GATE_ID_BASE + self.next_id.fetch_add(1, Ordering::Relaxed).rem_euclid(15_000_000);
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id.filter(|s| !s.is_empty()) {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        (id, payload.to_string())
    }

    fn add_script_msg(
        &self,
        session_id: Option<&str>,
        blocked: bool,
        print_blocked: bool,
        epoch: u64,
        run_immediately: bool,
    ) -> String {
        // Non-popup extension contexts start fail-closed (`false`) and receive their exact
        // per-extension verdict in `Runtime.executionContextCreated` (`#643-B4`).
        let source = clipboard_gate_script(
            &self.binding,
            &self.answer,
            &self.sync_fn,
            &self.secret,
            blocked,
            print_blocked,
            false,
        );
        let (id, msg) = self.build_cdp(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": source, "runImmediately": run_immediately }),
            session_id,
        );
        let sid = session_id.unwrap_or("").to_owned();
        let mut st = self.state.lock().unwrap();
        st.sessions.insert(sid.clone());
        st.pending_adds.insert(id, (sid, epoch));
        msg
    }

    fn remove_script_msg(&self, session_id: Option<&str>, identifier: &str) -> String {
        self.build_cdp(
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({ "identifier": identifier }),
            session_id,
        )
        .1
    }

    fn sync_context_msg_with_ext(
        &self,
        blocked: bool,
        ext_ok: bool,
        print_blocked: bool,
        context_id: Option<i64>,
        session_id: Option<&str>,
    ) -> String {
        let sync_json = serde_json::to_string(&self.sync_fn).unwrap_or_else(|_| "\"\"".to_owned());
        let secret_json = serde_json::to_string(&self.secret).unwrap_or_else(|_| "\"\"".to_owned());
        let expr = format!(
            "globalThis[{sync_json}]?.({blocked}, {ext_ok}, {print_blocked}, {secret_json})"
        );
        let params = match context_id {
            Some(ctx_id) => json!({ "expression": expr, "contextId": ctx_id }),
            None => json!({ "expression": expr }),
        };
        self.build_cdp("Runtime.evaluate", params, session_id).1
    }

    fn ext_ok_for_origin(&self, origin: &str) -> bool {
        crate::extensions::manifest::extension_id_from_url(origin)
            .is_some_and(|id| self.ext_has_clipboard_write(id))
    }

    fn answer_msg(&self, ask_id: u32, allowed: bool, context_id: i64, session_id: Option<&str>) -> String {
        let answer_json = serde_json::to_string(&self.answer).unwrap_or_else(|_| "\"\"".to_owned());
        let secret_json = serde_json::to_string(&self.secret).unwrap_or_else(|_| "\"\"".to_owned());
        self.build_cdp(
            "Runtime.evaluate",
            json!({
                "expression": format!("globalThis[{answer_json}]?.({ask_id}, {allowed}, {secret_json})"),
                "contextId": context_id,
            }),
            session_id,
        )
        .1
    }

    /// Installs the hidden binding and page-side clipboard gate on root (`None`) or a paused web
    /// OOPIF session (`Some(sid)`). No-op for extension popups with declared `"clipboardWrite"`.
    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        let blocked = self.blocked.load(Ordering::Acquire);
        let print_blocked = self.print_blocked.load(Ordering::Acquire);
        let epoch = self.generation.load(Ordering::Acquire);
        vec![
            self.binding_msg(session_id).expect("gated binding"),
            self.add_script_msg(session_id, blocked, print_blocked, epoch, true),
        ]
    }

    /// `Runtime.addBinding` for the wrapper's channel. Re-sent after any `Runtime.disable`.
    pub fn binding_msg(&self, session_id: Option<&str>) -> Option<String> {
        if self.pass_through_popup {
            return None;
        }
        Some(self.build_cdp("Runtime.addBinding", json!({ "name": self.binding }), session_id).1)
    }

    /// Updates the tab's clipboard blocked state (`is_preview || agent_owns_dialogs()`):
    /// preview tabs stay permanently blocked, while agent-driven tabs unblock whenever human
    /// takeover or a real human click reclaims the tab and re-block on the next agent command.
    /// `print_blocked` stays sticky once true. Returns CDP messages updating every live execution
    /// context (and every stealth session without `Runtime.enable`) plus future navigations.
    pub fn set_blocked_messages(&self, next_blocked: bool) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        let prev = self.blocked.load(Ordering::Acquire);
        let effective = self.is_preview || next_blocked;
        let prev_print = self.print_blocked.load(Ordering::Acquire);
        let effective_print = prev_print || effective;
        if prev == effective && prev_print == effective_print {
            return Vec::new();
        }
        self.blocked.store(effective, Ordering::Release);
        self.print_blocked.store(effective_print, Ordering::Release);
        self.broadcast_state(effective, effective_print)
    }

    /// Updates ONLY contexts whose recorded origin belongs to `ext_id` (preventing any
    /// cross-extension clobber on reload/uninstall; READER-7 `#643-B4`).
    pub fn sync_ext_contexts_for(&self, ext_id: &str, ext_allowed: bool) -> Vec<String> {
        if self.pass_through_popup {
            return Vec::new();
        }
        let blocked = self.blocked.load(Ordering::Acquire);
        let print_blocked = self.print_blocked.load(Ordering::Acquire);
        let matching: Vec<(String, i64)> = self
            .state
            .lock()
            .unwrap()
            .contexts
            .iter()
            .filter(|(_, origin)| crate::extensions::manifest::extension_id_from_url(origin) == Some(ext_id))
            .map(|(k, _)| k.clone())
            .collect();
        matching
            .into_iter()
            .map(|(sid, ctx_id)| {
                let sess = (!sid.is_empty()).then_some(sid.as_str());
                self.sync_context_msg_with_ext(blocked, ext_allowed, print_blocked, Some(ctx_id), sess)
            })
            .collect()
    }

    fn broadcast_state(&self, effective: bool, print_blocked: bool) -> Vec<String> {
        let epoch = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (contexts, sessions, old_scripts): (Vec<(String, i64, String)>, Vec<String>, Vec<(String, String)>) = {
            let mut st = self.state.lock().unwrap();
            let contexts = st.contexts.iter().map(|((s, id), o)| (s.clone(), *id, o.clone())).collect();
            let sessions = st.sessions.iter().cloned().collect();
            let old_scripts = st.script_ids.drain().collect();
            (contexts, sessions, old_scripts)
        };
        let mut synced_sessions = HashSet::new();
        let mut out = Vec::with_capacity(contexts.len() + sessions.len() * 2 + old_scripts.len());
        for (sid, ctx_id, origin) in contexts {
            synced_sessions.insert(sid.clone());
            let sess = (!sid.is_empty()).then_some(sid.as_str());
            let ext_ok = self.ext_ok_for_origin(&origin);
            out.push(self.sync_context_msg_with_ext(effective, ext_ok, print_blocked, Some(ctx_id), sess));
        }
        // Stealth web sessions defer `Runtime.enable`, so `st.contexts` is empty; send a
        // contextId-less `Runtime.evaluate` so the session's active main world updates immediately.
        for sid in &sessions {
            if !synced_sessions.contains(sid) {
                let sess = (!sid.is_empty()).then_some(sid.as_str());
                out.push(self.sync_context_msg_with_ext(effective, false, print_blocked, None, sess));
            }
        }
        for (sid, ident) in old_scripts {
            let sess = (!sid.is_empty()).then_some(sid.as_str());
            out.push(self.remove_script_msg(sess, &ident));
        }
        for sid in sessions {
            let sess = (!sid.is_empty()).then_some(sid.as_str());
            out.push(self.add_script_msg(sess, effective, print_blocked, epoch, false));
        }
        out
    }

    /// Handles a reply to a `CLIPBOARD_GATE_ID_BASE` CDP call, storing the script identifier or
    /// returning a `Page.removeScriptToEvaluateOnNewDocument` message if the reply belongs to a
    /// superseded generation.
    pub fn on_reply(&self, msg_id: i32, ok: bool, body: Option<&Value>) -> Option<String> {
        let (sid, epoch) = self.state.lock().unwrap().pending_adds.remove(&msg_id)?;
        if !ok {
            if sid.is_empty() && !self.arm_retry_sent.swap(true, Ordering::AcqRel) {
                let blocked = self.blocked.load(Ordering::Acquire);
                let print_blocked = self.print_blocked.load(Ordering::Acquire);
                let cur_epoch = self.generation.load(Ordering::Acquire);
                return Some(self.add_script_msg(None, blocked, print_blocked, cur_epoch, true));
            }
            return None;
        }
        let ident = body
            .and_then(|v| v.get("identifier"))
            .and_then(Value::as_str)?
            .to_owned();
        if epoch < self.generation.load(Ordering::Acquire) {
            let sess = (!sid.is_empty()).then_some(sid.as_str());
            return Some(self.remove_script_msg(sess, &ident));
        }
        let mut st = self.state.lock().unwrap();
        if !st.sessions.contains(&sid) {
            return None;
        }
        let replaced = st.script_ids.insert(sid.clone(), ident);
        drop(st);
        if sid.is_empty() {
            self.root_armed.store(true, Ordering::Release);
        }
        replaced.map(|old| {
            let sess = (!sid.is_empty()).then_some(sid.as_str());
            self.remove_script_msg(sess, &old)
        })
    }

    /// Observes a CDP event. Returns `(consumed, sync_msgs, ask)`:
    /// - `consumed`: true when this event was our private binding call (never forwarded to app).
    /// - `sync_msgs`: immediate `Runtime.evaluate` sync for newly created contexts after a toggle.
    /// - `ask`: pending `navigator.clipboard.write{Text}` call awaiting browser-process verdict.
    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
    ) -> (bool, Vec<String>, Option<ClipboardAsk>) {
        if self.pass_through_popup {
            return (false, Vec::new(), None);
        }
        let sid = session_id.unwrap_or("").to_owned();
        match method {
            "Target.detachedFromTarget" => {
                if let Some(detached) = params.get("sessionId").and_then(Value::as_str) {
                    let mut st = self.state.lock().unwrap();
                    st.contexts.retain(|(s, _), _| s != detached);
                    st.sessions.remove(detached);
                    st.script_ids.remove(detached);
                    st.pending_adds.retain(|_, (s, _)| s != detached);
                }
                (false, Vec::new(), None)
            }
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                let mut sync = Vec::new();
                if ctx["auxData"]["isDefault"].as_bool() == Some(true)
                    && let Some(id) = ctx["id"].as_i64()
                {
                    let origin = ctx["origin"].as_str().unwrap_or("").to_owned();
                    let is_ext_ctx = crate::extensions::manifest::is_extension_scheme(&origin);
                    let ext_ok = is_ext_ctx && self.ext_ok_for_origin(&origin);
                    self.state.lock().unwrap().contexts.insert((sid.clone(), id), origin);
                    // Always push per-extension `ext_ok` on `chrome-extension://<id>` contexts
                    // (covers web tabs navigated to extension pages; `#643-B4`), and also push
                    // on any context created after a `blocked` generation swap.
                    if is_ext_ctx || self.generation.load(Ordering::Acquire) > 0 {
                        let sess = session_id.filter(|s| !s.is_empty());
                        sync.push(self.sync_context_msg_with_ext(
                            self.blocked.load(Ordering::Acquire),
                            ext_ok,
                            self.print_blocked.load(Ordering::Acquire),
                            Some(id),
                            sess,
                        ));
                    }
                }
                (false, sync, None)
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(id) = params["executionContextId"].as_i64() {
                    self.state.lock().unwrap().contexts.remove(&(sid, id));
                }
                (false, Vec::new(), None)
            }
            "Runtime.executionContextsCleared" => {
                self.state.lock().unwrap().contexts.retain(|(s, _), _| s != &sid);
                (false, Vec::new(), None)
            }
            "Runtime.bindingCalled" => {
                if params["name"].as_str() != Some(self.binding.as_str()) {
                    return (false, Vec::new(), None);
                }
                let payload = params["payload"].as_str().unwrap_or("");
                let (Some(ctx_id), Ok(ask)) = (params["executionContextId"].as_i64(), serde_json::from_str::<Ask>(payload)) else {
                    return (true, Vec::new(), None);
                };
                if payload.len() > 128 || ask.id == 0 {
                    return (true, Vec::new(), None);
                }
                let origin = self
                    .state
                    .lock()
                    .unwrap()
                    .contexts
                    .get(&(sid, ctx_id))
                    .cloned()
                    .filter(|o| !o.is_empty() && o != "null");
                let session = session_id.filter(|s| !s.is_empty());
                (
                    true,
                    Vec::new(),
                    Some(ClipboardAsk {
                        origin,
                        allow_msg: self.answer_msg(ask.id, true, ctx_id, session),
                        deny_msg: self.answer_msg(ask.id, false, ctx_id, session),
                    }),
                )
            }
            _ => (false, Vec::new(), None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cdp(raw: &str) -> Value {
        serde_json::from_str(raw).expect("valid CDP json")
    }

    #[test]
    fn agent_tab_unblocks_on_human_reclaim_keeps_print_sticky_and_syncs_stealth_session() {
        let ext_ids = Arc::new(Mutex::new(HashSet::new()));
        let gate = TabClipboardGate::new(false, false, true, false, ext_ids, None);

        // Attach root session with Runtime.enable deferred (no executionContextCreated events).
        let attach = gate.attach_messages(None);
        assert_eq!(attach.len(), 2);
        let add_doc = parse_cdp(&attach[1]);
        assert_eq!(add_doc["method"], "Page.addScriptToEvaluateOnNewDocument");
        let init_src = add_doc["params"]["source"].as_str().expect("script source");
        assert!(init_src.contains("let blocked = true"));
        assert!(init_src.contains("let printBlocked = true"));

        // Human click / takeover unblocks clipboard writes while keeping printBlocked sticky true.
        let unblock_msgs = gate.set_blocked_messages(false);
        assert!(
            unblock_msgs.iter().any(|m| {
                let v = parse_cdp(m);
                v["method"] == "Runtime.evaluate"
                    && v["params"].get("contextId").is_none()
                    && v["params"]["expression"]
                        .as_str()
                        .is_some_and(|e| e.contains("(false, false, true,"))
            }),
            "stealth session without Runtime.enable must receive contextId-less Runtime.evaluate sync"
        );
        assert!(
            unblock_msgs.iter().any(|m| {
                let v = parse_cdp(m);
                v["method"] == "Page.addScriptToEvaluateOnNewDocument"
                    && v["params"]["source"]
                        .as_str()
                        .is_some_and(|s| s.contains("let blocked = false") && s.contains("let printBlocked = true"))
            }),
            "replacement new-document script must unblock clipboard while keeping printBlocked sticky"
        );

        // Next agent command immediately re-blocks clipboard writes.
        let reblock_msgs = gate.set_blocked_messages(true);
        assert!(reblock_msgs.iter().any(|m| {
            let v = parse_cdp(m);
            v["method"] == "Runtime.evaluate"
                && v["params"]["expression"]
                    .as_str()
                    .is_some_and(|e| e.contains("(true, false, true,"))
        }));
    }

    #[test]
    fn preview_tab_remains_permanently_blocked() {
        let ext_ids = Arc::new(Mutex::new(HashSet::new()));
        let gate = TabClipboardGate::new(false, true, false, false, ext_ids, None);
        let _ = gate.attach_messages(None);
        assert!(gate.set_blocked_messages(false).is_empty());
    }

    #[test]
    fn base_color_is_standard_white_on_all_platforms() {
        assert_eq!(crate::engine::BASE_COLOR, 0xFFFF_FFFF);
    }
}
