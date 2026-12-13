//! CEF subprocess handler (`HelperCefApp` + `HelperRenderProcessHandler`), shared by:
//! - Windows: `RunWinMain` in `opencode-browser-engine.dll` (launched via CEF's sandboxed `bootstrap.exe`).
//! - macOS / Linux: `opencode-browser-engine-helper` binary (macOS initializes `libcef_sandbox.dylib`
//!   before loading `Chromium Embedded Framework.framework`).
//!
//! Runs inside sandboxed renderer, GPU, and utility subprocesses: never touches the filesystem,
//! registry, sockets, or pipes directly.

use std::sync::atomic::{AtomicU64, Ordering};

use cef::rc::Rc as _;
use cef::{
    App, Browser, CefString, DictionaryValue, Frame, ImplApp, ImplBrowser, ImplDictionaryValue,
    ImplFrame, ImplListValue, ImplProcessMessage, ImplRenderProcessHandler, ImplV8Context,
    ImplV8Handler, ImplV8Value, ProcessId, ProcessMessage, RenderProcessHandler, SchemeRegistrar,
    V8Context, V8Handler, V8Propertyattribute, V8Value, WrapApp, WrapRenderProcessHandler,
    WrapV8Handler, sys, v8_context_get_current_context, v8_value_create_function, wrap_app,
    wrap_render_process_handler, wrap_v8_handler,
};

use crate::preview::scheme as preview_scheme;

/// Process-message name emitted from the renderer after Blink's own clipboard write succeeds,
/// allowing the browser process to mirror the copied text to the foreground host OS clipboard.
pub(crate) const CLIPBOARD_WRITE_TEXT_MSG: &str = "fabushi.clipboard_write_text";

static CLIPBOARD_MIRROR_SEQ: AtomicU64 = AtomicU64::new(1);

wrap_v8_handler! {
    struct HostClipboardV8Handler;

    impl V8Handler {
        fn execute(
            &self,
            _name: Option<&CefString>,
            _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>,
            _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>,
        ) -> ::std::os::raw::c_int {
            let Some(arg) = arguments
                .and_then(|args| args.first())
                .and_then(|opt| opt.as_ref())
                .filter(|val| val.is_string() != 0)
            else {
                return 1;
            };
            let raw = CefString::from(&arg.string_value()).to_string();
            if raw.is_empty() {
                return 1;
            }
            let text =
                crate::menu_extras::truncate_utf8(&raw, crate::menu_extras::MAX_COPIED_TEXT_BYTES);
            if let Some(frame) = v8_context_get_current_context().and_then(|ctx| ctx.frame())
                && let Some(mut msg) =
                    cef::process_message_create(Some(&CefString::from(CLIPBOARD_WRITE_TEXT_MSG)))
                && let Some(args) = msg.argument_list()
            {
                args.set_string(0, Some(&CefString::from(text.as_str())));
                frame.send_process_message(
                    sys::cef_process_id_t::PID_BROWSER.into(),
                    Some(&mut msg),
                );
            }
            1
        }
    }
}

/// Generates the zero-leakage IIFE evaluated inside `on_context_created` BEFORE page scripts or
/// `Page.addScriptToEvaluateOnNewDocument` (`clipboard_gate_script`) run:
/// - Captures and immediately deletes the ephemeral native V8 bridge function from `globalThis`.
/// - Mirrors `navigator.clipboard.writeText(text)` and `navigator.clipboard.write(items)` ONLY
///   after Blink's native Promise resolves (preserving Blink's secure-context, focus,
///   Permissions-Policy, and transient user activation enforcement).
/// - Mirrors `document.execCommand("copy"|"cut")` ONLY after Blink's native call returns `true`.
/// - Runs beneath `clipboard_gate_script`, so blocked preview/agent/cross-origin calls are
///   rejected before ever reaching this wrapper.
pub(crate) fn build_host_clipboard_mirror_js(key: &str) -> String {
    let key_json = serde_json::to_string(key).unwrap_or_else(|_| "\"__fabushi_cb\"".to_owned());
    format!(
        r#"(() => {{
  "use strict";
  const mirror = globalThis[{key_json}];
  try {{ delete globalThis[{key_json}]; }} catch {{}}
  if (typeof mirror !== "function") return;
  const apply = Reflect.apply;
  const define = Object.defineProperty;
  const ProxyCtor = Proxy;
  const StringCtor = String;
  const isArray = Array.isArray;
  const promiseThen = Promise.prototype.then;
  const strToLower = String.prototype.toLowerCase;
  const addListener = EventTarget.prototype.addEventListener;
  const removeListener = EventTarget.prototype.removeEventListener;
  const clipProto = globalThis.Clipboard && Clipboard.prototype;
  if (clipProto) {{
    if (typeof clipProto.writeText === "function") {{
      const origWriteText = clipProto.writeText;
      const wrappedWriteText = new ProxyCtor(origWriteText, {{
        apply(target, self, args) {{
          const text = args.length > 0 ? StringCtor(args[0]) : "";
          const res = apply(target, self, args);
          if (res && typeof res.then === "function") {{
            try {{
              apply(promiseThen, res, [
                () => {{ try {{ mirror(text); }} catch {{}} }},
                () => {{}},
              ]);
            }} catch {{}}
          }}
          return res;
        }},
      }});
      define(clipProto, "writeText", {{
        value: wrappedWriteText,
        writable: true,
        configurable: true,
        enumerable: true,
      }});
    }}
    if (typeof clipProto.write === "function") {{
      const origWrite = clipProto.write;
      const wrappedWrite = new ProxyCtor(origWrite, {{
        apply(target, self, args) {{
          const items = args.length > 0 ? args[0] : null;
          const res = apply(target, self, args);
          if (res && typeof res.then === "function" && items && typeof items[Symbol.iterator] === "function") {{
            let plainBlobPromise = null;
            try {{
              for (const item of items) {{
                if (item && typeof item.getType === "function" && isArray(item.types) && item.types.includes("text/plain")) {{
                  plainBlobPromise = item.getType("text/plain");
                  break;
                }}
              }}
            }} catch {{}}
            if (plainBlobPromise && typeof plainBlobPromise.then === "function") {{
              try {{
                apply(promiseThen, res, [
                  () => {{
                    try {{
                      apply(promiseThen, plainBlobPromise, [
                        (blob) => {{
                          if (blob && typeof blob.text === "function") {{
                            apply(promiseThen, blob.text(), [
                              (t) => {{ if (typeof t === "string" && t.length > 0) {{ try {{ mirror(t); }} catch {{}} }} }},
                              () => {{}},
                            ]);
                          }}
                        }},
                        () => {{}},
                      ]);
                    }} catch {{}}
                  }},
                  () => {{}},
                ]);
              }} catch {{}}
            }}
          }}
          return res;
        }},
      }});
      define(clipProto, "write", {{
        value: wrappedWrite,
        writable: true,
        configurable: true,
        enumerable: true,
      }});
    }}
  }}
  const docProto = globalThis.Document && Document.prototype;
  if (docProto && typeof docProto.execCommand === "function") {{
    const origExec = docProto.execCommand;
    const wrappedExec = new ProxyCtor(origExec, {{
      apply(target, self, args) {{
        let cmd = "";
        try {{ cmd = apply(strToLower, StringCtor(args[0] ?? ""), []); }} catch {{}}
        if (cmd !== "copy" && cmd !== "cut") {{
          return apply(target, self, args);
        }}
        let captured = null;
        let selected = "";
        try {{
          const doc = self && self.nodeType === 9 ? self : document;
          let root = doc;
          let active = doc && doc.activeElement;
          for (let depth = 0; depth < 16 && active && active.shadowRoot && active.shadowRoot.activeElement; depth++) {{
            root = active.shadowRoot;
            active = active.shadowRoot.activeElement;
          }}
          if (active && (active.tagName === "TEXTAREA" || active.tagName === "INPUT")) {{
            const t = apply(strToLower, StringCtor(active.type || ""), []);
            if (t !== "password") {{
              const s = typeof active.selectionStart === "number" ? active.selectionStart : 0;
              const e = typeof active.selectionEnd === "number" ? active.selectionEnd : 0;
              if (e > s) selected = StringCtor(active.value || "").slice(s, e);
            }}
          }}
          if (!selected) {{
            let sel = root && typeof root.getSelection === "function" ? root.getSelection() : null;
            if (!sel || !sel.toString()) sel = doc && typeof doc.getSelection === "function" ? doc.getSelection() : null;
            if (sel) selected = StringCtor(sel.toString() || "");
          }}
        }} catch {{}}
        const onCopy = (ev) => {{
          try {{
            const dt = ev && ev.clipboardData;
            if (dt && typeof dt.setData === "function") {{
              const origSetData = dt.setData;
              dt.setData = function(type, val) {{
                if (apply(strToLower, StringCtor(type || ""), []) === "text/plain") {{
                  captured = StringCtor(val ?? "");
                }}
                return apply(origSetData, this, arguments);
              }};
            }}
          }} catch {{}}
        }};
        try {{ apply(addListener, globalThis, [cmd, onCopy, true]); }} catch {{}}
        let ok = false;
        try {{
          ok = apply(target, self, args);
        }} finally {{
          try {{ apply(removeListener, globalThis, [cmd, onCopy, true]); }} catch {{}}
        }}
        if (ok) {{
          const out = captured !== null ? captured : selected;
          if (out) {{
            try {{ mirror(out); }} catch {{}}
          }}
        }}
        return ok;
      }},
    }});
    define(docProto, "execCommand", {{
      value: wrappedExec,
      writable: true,
      configurable: true,
      enumerable: true,
    }});
  }}
}})()"#
    )
}

fn install_host_clipboard_mirror(context: Option<&V8Context>) {
    let Some(ctx) = context else { return };
    if ctx.enter() == 0 {
        return;
    }
    if let Some(global) = ctx.global() {
        let seq = CLIPBOARD_MIRROR_SEQ.fetch_add(1, Ordering::Relaxed);
        let key_str = format!("__fabushi_cb_m_{}_{}", std::process::id(), seq);
        let key = CefString::from(key_str.as_str());
        let mut handler = HostClipboardV8Handler::new();
        if let Some(mut func) = v8_value_create_function(Some(&key), Some(&mut handler))
            && global.set_value_bykey(Some(&key), Some(&mut func), V8Propertyattribute::default())
                != 0
        {
            let js = build_host_clipboard_mirror_js(&key_str);
            let (mut retval, mut exception) = (None, None);
            let _ = ctx.eval(
                Some(&CefString::from(js.as_str())),
                Some(&CefString::from("fabushi-clipboard-mirror.js")),
                1,
                Some(&mut retval),
                Some(&mut exception),
            );
            let _ = global.delete_value_bykey(Some(&key));
        }
    }
    let _ = ctx.exit();
}

/// DENY-BY-DEFAULT V8 lockdown for ANY non-main extension subframe (any depth, including
/// `chrome-extension://`, `about:blank`, `about:srcdoc`, `blob:`, `data:`).
/// Walks `chrome` / `browser`'s own property keys and locks every key NOT in
/// `{runtime, i18n, storage, dom}` (plus `alwaysLock` lazy API names and
/// `runtime.{connectNative,sendNativeMessage}`) to non-configurable `undefined` BEFORE line 1 of
/// any script runs.
const CHILD_FRAME_V8_LOCKDOWN_JS: &str = r#"(function(){
  var allowed = { runtime: 1, i18n: 1, storage: 1, dom: 1 };
  var alwaysLock = [
    "tabs","windows","action","browserAction","pageAction","contextMenus","webNavigation",
    "downloads","management","notifications","permissions","history","bookmarks","sessions",
    "privacy","fontSettings","identity","sidePanel","search","contentSettings",
    "desktopCapture","tabCapture","pageCapture","webAuthenticationProxy","browsingData",
    "system","userScripts","tts","ttsEngine","debugger","proxy","topSites","readingList",
    "tabGroups","omnibox","devtools","extension","commands","webRequest",
    "declarativeNetRequest","scripting","offscreen","cookies","alarms","idle","power",
    "app","csi","loadTimes","gcm","instanceID","declarativeContent"
  ];
  var lockProp = function(obj, key) {
    try {
      Object.defineProperty(obj, key, {
        value: undefined,
        configurable: false,
        enumerable: false,
        writable: false
      });
    } catch (e) {}
  };
  var roots = ["chrome","browser"];
  for (var r = 0; r < roots.length; r++) {
    var root;
    try { root = globalThis[roots[r]]; } catch (e) { continue; }
    if (!root || typeof root !== "object") continue;
    var keys = [];
    try { keys = Object.getOwnPropertyNames(root); } catch (e) {}
    for (var k = 0; k < keys.length; k++) {
      var name = keys[k];
      if (!Object.prototype.hasOwnProperty.call(allowed, name)) {
        lockProp(root, name);
      }
    }
    for (var i = 0; i < alwaysLock.length; i++) {
      lockProp(root, alwaysLock[i]);
    }
    try {
      var rt = root.runtime;
      if (rt && typeof rt === "object") {
        lockProp(rt, "connectNative");
        lockProp(rt, "sendNativeMessage");
      }
    } catch (e) {}
  }
})();"#;

fn is_extension_url(url: &str) -> bool {
    (url.len() >= 19 && url.as_bytes()[..19].eq_ignore_ascii_case(b"chrome-extension://"))
        || (url.len() >= 24 && url.as_bytes()[..24].eq_ignore_ascii_case(b"blob:chrome-extension://"))
}

fn is_extension_tree(browser: Option<&Browser>, frame: &Frame) -> bool {
    let mut cur = Some(frame.clone());
    for _ in 0..64 {
        let Some(f) = cur else { break };
        if is_extension_url(&CefString::from(&f.url()).to_string()) {
            return true;
        }
        cur = f.parent();
    }
    browser
        .and_then(|b| b.main_frame())
        .is_some_and(|mf| is_extension_url(&CefString::from(&mf.url()).to_string()))
}

/// Neutralizes every non-allow-listed `chrome.*` / `browser.*` API in ANY non-main extension
/// subframe directly inside V8's `on_context_created` BEFORE line 1 of any script (or synchronous
/// `document.write` / Custom Element `connectedCallback` / `Range.insertNode` / `setHTMLUnsafe`)
/// can observe `window[0]`.
fn lockdown_extension_child_frame(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(frame), Some(ctx)) = (frame, context) else { return };
    if frame.is_main() != 0 {
        return;
    }
    if ctx.enter() == 0 {
        return;
    }
    let has_ext_root = is_extension_tree(browser, frame)
        || ctx
            .global()
            .and_then(|g| g.value_bykey(Some(&CefString::from("chrome"))))
            .filter(|c| c.is_object() != 0)
            .and_then(|c| c.value_bykey(Some(&CefString::from("runtime"))))
            .filter(|r| r.is_object() != 0)
            .and_then(|r| r.value_bykey(Some(&CefString::from("id"))))
            .is_some_and(|id| id.is_string() != 0);
    if has_ext_root {
        let mut retval = None;
        let mut exception = None;
        let _ = ctx.eval(
            Some(&CefString::from(CHILD_FRAME_V8_LOCKDOWN_JS)),
            Some(&CefString::from("opencode-child-lockdown.js")),
            1,
            Some(&mut retval),
            Some(&mut exception),
        );
    }
    let _ = ctx.exit();
}

/// Browsers the engine created print-gated (agent-driven or preview at birth: `extra_info`'s
/// `opencode.print_gated`). Every frame's context in them gets `PRINT_LOCK_JS` before any page
/// script, so `window.print()` can never open the native dialog that stops the whole engine (#662).
static PRINT_GATED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

const PRINT_LOCK_JS: &str = r#"(function(){
  var p = globalThis.print;
  if (typeof p !== "function") return;
  Object.defineProperty(globalThis, "print", {
    value: new Proxy(p, { apply: function() { return undefined; } }),
    writable: false, configurable: false, enumerable: true
  });
})();"#;

fn lock_print(browser: Option<&Browser>, context: Option<&V8Context>) {
    let (Some(browser), Some(ctx)) = (browser, context) else { return };
    if !PRINT_GATED.lock().unwrap().contains(&browser.identifier()) || ctx.enter() == 0 {
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let _ = ctx.eval(Some(&CefString::from(PRINT_LOCK_JS)), Some(&CefString::from("opencode-print-lock.js")), 1, Some(&mut retval), Some(&mut exception));
    let _ = ctx.exit();
}

/// Per-browser V8 early-injection stealth scripts keyed by `browser.identifier()`, populated from
/// `extra_info["fabushi.fingerprint_json"]` on browser creation and updated via
/// `"fabushi.update_fingerprint"` process messages.
static FINGERPRINT_STEALTH_JS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<i32, String>>,
> = std::sync::OnceLock::new();

fn fingerprint_scripts() -> &'static std::sync::Mutex<std::collections::HashMap<i32, String>> {
    FINGERPRINT_STEALTH_JS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn store_fingerprint_script(browser_id: i32, raw_json: &str) {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() {
        fingerprint_scripts().lock().unwrap().remove(&browser_id);
        return;
    }
    if let Ok(spec) = serde_json::from_str::<browser_policy::FingerprintProfileSpec>(trimmed) {
        let script = browser_policy::build_fingerprint_stealth_js(&spec);
        fingerprint_scripts().lock().unwrap().insert(browser_id, script);
    }
}

fn inject_fingerprint_stealth(
    browser: Option<&Browser>,
    frame: Option<&Frame>,
    context: Option<&V8Context>,
) {
    let (Some(browser), Some(frame), Some(ctx)) = (browser, frame, context) else {
        return;
    };
    if is_extension_tree(Some(browser), frame) {
        return;
    }
    let script = {
        let map = fingerprint_scripts().lock().unwrap();
        map.get(&browser.identifier()).cloned()
    };
    let Some(script) = script else { return };
    if ctx.enter() == 0 {
        return;
    }
    let (mut retval, mut exception) = (None, None);
    let _ = ctx.eval(
        Some(&CefString::from(script.as_str())),
        Some(&CefString::from("fabushi-fingerprint-stealth.js")),
        1,
        Some(&mut retval),
        Some(&mut exception),
    );
    let _ = ctx.exit();
}

fn send_renderer_pid(frame: Option<Frame>) {
    let Some(frame) = frame else { return };
    if frame.is_main() == 0 {
        return;
    }
    let Some(mut msg) = cef::process_message_create(Some(&"opencode.renderer_pid".into())) else {
        return;
    };
    if let Some(args) = msg.argument_list() {
        args.set_int(0, std::process::id() as i32);
        frame.send_process_message(sys::cef_process_id_t::PID_BROWSER.into(), Some(&mut msg));
    }
}

wrap_render_process_handler! {
    struct HelperRenderProcessHandler;

    impl RenderProcessHandler {
        fn on_browser_created(&self, browser: Option<&mut Browser>, extra_info: Option<&mut DictionaryValue>) {
            if let Some(d) = extra_info.as_deref() {
                let gated = d.bool(Some(&CefString::from("opencode.print_gated"))) != 0;
                if let Some(b) = browser.as_deref().filter(|_| gated) {
                    PRINT_GATED.lock().unwrap().push(b.identifier());
                }
                let fp_key = CefString::from("fabushi.fingerprint_json");
                if d.has_key(Some(&fp_key)) != 0
                    && let Some(b) = browser.as_deref()
                {
                    let raw = CefString::from(&d.string(Some(&fp_key))).to_string();
                    store_fingerprint_script(b.identifier(), &raw);
                }
            }
            send_renderer_pid(browser.and_then(|b| b.main_frame()));
        }

        fn on_browser_destroyed(&self, browser: Option<&mut Browser>) {
            if let Some(b) = browser {
                let id = b.identifier();
                PRINT_GATED.lock().unwrap().retain(|g| *g != id);
                fingerprint_scripts().lock().unwrap().remove(&id);
            }
        }

        fn on_context_created(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            context: Option<&mut V8Context>,
        ) {
            send_renderer_pid(frame.as_deref().cloned());
            install_host_clipboard_mirror(context.as_deref());
            lock_print(browser.as_deref(), context.as_deref());
            inject_fingerprint_stealth(browser.as_deref(), frame.as_deref(), context.as_deref());
            lockdown_extension_child_frame(browser.as_deref(), frame.as_deref(), context.as_deref());
        }

        fn on_process_message_received(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if source_process != ProcessId::from(sys::cef_process_id_t::PID_BROWSER) {
                return 0;
            }
            let Some(msg) = message else { return 0 };
            let name = CefString::from(&msg.name()).to_string();
            if name == "opencode.renderer_pid_ping" {
                send_renderer_pid(frame.cloned().or_else(|| browser.and_then(|b| b.main_frame())));
                return 1;
            }
            if name == "fabushi.update_fingerprint" {
                if let Some(b) = browser.as_deref()
                    && let Some(args) = msg.argument_list()
                    && args.size() > 0
                {
                    let raw = CefString::from(&args.string(0)).to_string();
                    store_fingerprint_script(b.identifier(), &raw);
                }
                return 1;
            }
            0
        }
    }
}

wrap_app! {
    pub struct HelperCefApp;

    impl App {
        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            preview_scheme::register(registrar);
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(HelperRenderProcessHandler::new())
        }
    }
}

pub fn new_helper_app() -> App {
    HelperCefApp::new()
}
