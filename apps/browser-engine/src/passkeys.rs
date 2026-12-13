//! WebAuthn / passkey gate matching official `packages/gui-plugins/src/browser/webauthn-gate.ts`,
//! extended with macOS host-bridged Apple Passkey (`AuthenticationServices`) support.
//!
//! CEF OSR draws no WebAuthn request UI:
//! - On Windows, Chromium delegates WebAuthn to the system Windows Security dialog on human tabs
//!   (`native = true`, `enforced = false`), and permanently switches to `enforced = true` as soon
//!   as the tab becomes agent-driven (`OpenTab.agent_driven`, `SetAgentDriven(true)`, or agent CDP).
//! - On macOS, when the host desktop app advertises `Hello.host_passkeys = true` (indicating Apple's
//!   `com.apple.developer.web-browser.public-key-credential` entitlement is present and the host
//!   can present `ASAuthorizationController` anchored to its live `NSWindow`), human tabs route
//!   `navigator.credentials.{get,create}({ publicKey })` over `EngineMsg::PasskeyRequest` /
//!   `HostMsg::AnswerPasskey` (`host_bridge = true`). Otherwise, human tabs fail fast with
//!   `NotAllowedError` and emit `EngineMsg::PasskeyRefused` so the host UI presents an actionable
//!   system-browser Passkey + sign-in import bar instead of hanging on a missing OSR dialog.
//! - On Linux (and all agent-driven tabs), `enforced = true` (`WebAuthn.enable { enableUI: false }`
//!   plus page-side fast-path refusal).
//!
//! All CDP commands produced inside `DevToolsMessageObserver` callbacks are returned as JSON
//! strings for `cdp_ledger.outbox` (`flush_outbox` + `Event::Pump(0)`) so CEF's non-reentrant
//! observer list is never re-entered (`base/observer_list.h:192`).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU64, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::output::Output;
use crate::wire::{EngineMsg, TabSnapshot};

/// Internal CDP message ID range owned by `TabPasskeyGate` (above app IDs, below
/// `frame_authority::INTERNAL_ID_BASE = 1_600_000_000`).
pub const PASSKEY_ID_BASE: i32 = 1_500_000_000;

/// Maximum serialized WebAuthn options payload accepted over the private binding (64 KiB).
const MAX_PASSKEY_PAYLOAD_BYTES: usize = 65_536;

/// Exact user- and agent-facing refusal message (`webauthn-gate.ts:17-18`).
pub const PASSKEY_REFUSAL: &str = "Passkeys and security keys are not supported in this browser yet. Use another sign-in method, or sign in with your own browser and import the sign-in.";

/// Why an agent command did not run: the tab could not refuse passkeys in the browser process.
pub const PASSKEYS_UNRESTRICTED: &str = "This tab could not turn off passkeys and security keys, so agent browser tools cannot act in it. Open the page in a new tab.";

/// `WebAuthn.enable` for the tab: not sent, sent and unanswered, in effect, or failed.
const ENABLE_IDLE: u8 = 0;
const ENABLE_PENDING: u8 = 1;
const ENABLE_ON: u8 = 2;
const ENABLE_FAILED: u8 = 3;

/// Where an agent command stands against the tab's browser-process refusal (official
/// `afterRefusal`, `webauthn-gate.ts:121-127`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AgentGate {
    Go,
    Wait,
    Refuse,
}

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn fill_os_random(buf: &mut [u8; 16]) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        // SAFETY: `buf` is a valid writable 16-byte buffer and `BCRYPT_USE_SYSTEM_PREFERRED_RNG`
        // uses the OS CSPRNG without requiring an algorithm handle.
        unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG).is_ok() }
    }
    #[cfg(unix)]
    {
        use std::io::Read as _;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(buf))
            .is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = buf;
        false
    }
}

pub fn random_token() -> String {
    let mut bytes = [0u8; 16];
    if !fill_os_random(&mut bytes) {
        let mut h = Sha256::new();
        h.update(TOKEN_SEQ.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        h.update(std::process::id().to_le_bytes());
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.update(d.as_nanos().to_le_bytes());
        }
        bytes.copy_from_slice(&h.finalize()[..16]);
    }
    let mut out = String::with_capacity(33);
    out.push('_');
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Builds the page-side fast-path wrapper (`webauthn-gate.ts:38-108`) with optional macOS
/// host-bridged `ASAuthorizationController` fulfillment (`host_bridge = true`).
pub fn webauthn_gate_script(report: &str, answer: &str, native: bool, host_bridge: bool) -> String {
    let report_json = serde_json::to_string(report).unwrap_or_else(|_| "\"_r\"".to_owned());
    let answer_json = serde_json::to_string(answer).unwrap_or_else(|_| "\"_a\"".to_owned());
    let refusal_json = serde_json::to_string(PASSKEY_REFUSAL).unwrap_or_else(|_| "\"\"".to_owned());
    let native_js = if native { "true" } else { "false" };
    let bridge_js = if host_bridge { "true" } else { "false" };
    let platform_ok_js = if native || host_bridge { "true" } else { "false" };
    format!(
        r#"(() => {{
  let ask = typeof globalThis[{report_json}] === "function" ? globalThis[{report_json}] : null
  if (ask) {{
    try {{ delete globalThis[{report_json}] }} catch (_) {{}}
  }}
  const takeAsk = () => {{
    if (typeof ask === "function") return ask
    const late = globalThis[{report_json}]
    if (typeof late === "function") {{
      ask = late
      try {{ delete globalThis[{report_json}] }} catch (_) {{}}
      return ask
    }}
    return null
  }}
  const proto = globalThis.CredentialsContainer && CredentialsContainer.prototype
  const credential = globalThis.PublicKeyCredential
  if (!proto) return
  const guardSym = Symbol.for({answer_json})
  if (proto[guardSym]) return
  try {{ Object.defineProperty(proto, guardSym, {{ value: 1 }}) }} catch (_) {{}}
  const apply = Reflect.apply
  const listen = EventTarget.prototype.addEventListener
  const warn = console.warn
  const waiting = new Map()
  let next = 0
  const b64uEnc = (src) => {{
    if (!src) return null
    let u8 = null
    if (src instanceof ArrayBuffer) u8 = new Uint8Array(src)
    else if (ArrayBuffer.isView(src)) u8 = new Uint8Array(src.buffer, src.byteOffset, src.byteLength)
    else return null
    let bin = ""
    for (let i = 0; i < u8.length; i++) bin += String.fromCharCode(u8[i])
    return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")
  }}
  const b64uDec = (str) => {{
    if (typeof str !== "string" || !str) return new ArrayBuffer(0)
    let pad = str.replace(/-/g, "+").replace(/_/g, "/")
    while (pad.length % 4) pad += "="
    const bin = atob(pad)
    const u8 = new Uint8Array(bin.length)
    for (let i = 0; i < bin.length; i++) u8[i] = bin.charCodeAt(i)
    return u8.buffer
  }}
  const serCredList = (list) => {{
    if (!Array.isArray(list)) return []
    const out = []
    for (const item of list) {{
      if (!item || typeof item !== "object") continue
      const id = b64uEnc(item.id)
      if (!id) continue
      out.push({{
        type: typeof item.type === "string" ? item.type : "public-key",
        id,
        transports: Array.isArray(item.transports) ? item.transports.filter((t) => typeof t === "string") : [],
      }})
    }}
    return out
  }}
  const serPublicKey = (kind, pk) => {{
    const out = {{
      rpId: (typeof pk.rpId === "string" && pk.rpId) ? pk.rpId : ((pk.rp && typeof pk.rp.id === "string" && pk.rp.id) ? pk.rp.id : (globalThis.location && globalThis.location.hostname ? globalThis.location.hostname : "")),
      challenge: b64uEnc(pk.challenge) || "",
      timeout: typeof pk.timeout === "number" ? pk.timeout : undefined,
      userVerification: typeof pk.userVerification === "string" ? pk.userVerification : (pk.authenticatorSelection && typeof pk.authenticatorSelection.userVerification === "string" ? pk.authenticatorSelection.userVerification : "preferred"),
    }}
    if (kind === "get") {{
      out.allowCredentials = serCredList(pk.allowCredentials)
    }} else {{
      out.rp = pk.rp && typeof pk.rp === "object" ? {{ id: pk.rp.id || out.rpId, name: pk.rp.name || out.rpId }} : {{ id: out.rpId, name: out.rpId }}
      if (pk.user && typeof pk.user === "object") {{
        out.user = {{
          id: b64uEnc(pk.user.id) || "",
          name: typeof pk.user.name === "string" ? pk.user.name : "",
          displayName: typeof pk.user.displayName === "string" ? pk.user.displayName : (typeof pk.user.name === "string" ? pk.user.name : ""),
        }}
      }}
      out.excludeCredentials = serCredList(pk.excludeCredentials)
      if (Array.isArray(pk.pubKeyCredParams)) {{
        out.pubKeyCredParams = pk.pubKeyCredParams.filter((p) => p && typeof p.alg === "number").map((p) => ({{ type: p.type || "public-key", alg: p.alg }}))
      }}
      if (typeof pk.attestation === "string") out.attestation = pk.attestation
      if (pk.authenticatorSelection && typeof pk.authenticatorSelection === "object") {{
        out.authenticatorSelection = {{
          authenticatorAttachment: pk.authenticatorSelection.authenticatorAttachment,
          residentKey: pk.authenticatorSelection.residentKey,
          requireResidentKey: !!pk.authenticatorSelection.requireResidentKey,
          userVerification: pk.authenticatorSelection.userVerification,
        }}
      }}
    }}
    return out
  }}
  const buildCredential = (kind, raw) => {{
    const rawId = b64uDec(raw.rawId || raw.id || "")
    const clientDataJSON = b64uDec(raw.response && raw.response.clientDataJSON || "")
    const attachment = raw.authenticatorAttachment || "platform"
    const transports = Array.isArray(raw.transports) ? raw.transports : ["internal", "hybrid"]
    let response
    if (kind === "get") {{
      const authenticatorData = b64uDec(raw.response && raw.response.authenticatorData || "")
      const signature = b64uDec(raw.response && raw.response.signature || "")
      const userHandle = (raw.response && raw.response.userHandle) ? b64uDec(raw.response.userHandle) : null
      response = {{ clientDataJSON, authenticatorData, signature, userHandle }}
    }} else {{
      const attestationObject = b64uDec(raw.response && raw.response.attestationObject || "")
      const authenticatorData = (raw.response && raw.response.authenticatorData) ? b64uDec(raw.response.authenticatorData) : new ArrayBuffer(0)
      response = {{
        clientDataJSON,
        attestationObject,
        getTransports: () => transports.slice(),
        getAuthenticatorData: () => authenticatorData,
        getPublicKey: () => null,
        getPublicKeyAlgorithm: () => -7,
      }}
    }}
    return {{
      id: raw.id || raw.rawId || "",
      rawId,
      type: "public-key",
      authenticatorAttachment: attachment,
      response,
      getClientExtensionResults: () => ({{}}),
      toJSON: () => ({{
        id: raw.id || raw.rawId || "",
        rawId: raw.rawId || raw.id || "",
        type: "public-key",
        authenticatorAttachment: attachment,
        clientExtensionResults: {{}},
        response: raw.response || {{}},
      }}),
    }}
  }}
  apply(listen, globalThis, [{answer_json}, (event) => {{
    const reply = event.detail
    const id = Array.isArray(reply) ? reply[0] : (reply && reply.id)
    const resolve = id && waiting.get(id)
    if (!resolve) return
    waiting.delete(id)
    resolve(reply)
  }}])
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
    const call = () => apply(target, self, [fixed, ...args.slice(1)])
    if (!publicKey) return call()
    const abortable = signal instanceof AbortSignal
    if (abortable && signal.aborted) return Promise.reject(stopped(signal))
    if (kind === "get" && mediation === "conditional")
      return new Promise((_, reject) => abortable && signal.addEventListener("abort", () => reject(stopped(signal)), {{ once: true }}))
    if (kind === "get" && mediation === "immediate") return Promise.reject(new DOMException("No passkey is available here.", "NotAllowedError"))
    const id = ++next
    const reportFn = takeAsk()
    if ({bridge_js}) {{
      if (!reportFn) {{
        apply(warn, console, ["navigator.credentials." + kind + ": " + {refusal_json}])
        return Promise.reject(refused())
      }}
      let serialized = null
      try {{ serialized = serPublicKey(kind, publicKey) }} catch (_) {{ serialized = null }}
      const decided = new Promise((resolve) => waiting.set(id, resolve))
      if (abortable) {{
        signal.addEventListener("abort", () => {{
          const res = waiting.get(id)
          if (res) {{
            waiting.delete(id)
            res({{ aborted: true }})
          }}
        }}, {{ once: true }})
      }}
      try {{ reportFn(JSON.stringify({{ id, kind, options: serialized }})) }} catch (_) {{
        const res = waiting.get(id)
        if (res) {{
          waiting.delete(id)
          res({{ ok: false }})
        }}
      }}
      return decided.then((reply) => {{
        if (abortable && signal.aborted) return Promise.reject(stopped(signal))
        if (reply && reply.ok === true && reply.credential) {{
          return buildCredential(kind, reply.credential)
        }}
        const errName = (reply && typeof reply.errorName === "string" && reply.errorName) ? reply.errorName : "NotAllowedError"
        const errMsg = (reply && typeof reply.errorMessage === "string" && reply.errorMessage) ? reply.errorMessage : {refusal_json}
        apply(warn, console, ["navigator.credentials." + kind + ": " + errMsg])
        return Promise.reject(new DOMException(errMsg, errName))
      }})
    }}
    if ({native_js}) {{
      if (!reportFn) return call()
      const decided = new Promise((resolve) => waiting.set(id, resolve))
      if (abortable) {{
        signal.addEventListener("abort", () => {{
          const res = waiting.get(id)
          if (res) {{
            waiting.delete(id)
            res([id, false])
          }}
        }}, {{ once: true }})
      }}
      try {{ reportFn(JSON.stringify({{ id, kind }})) }} catch (_) {{
        const res = waiting.get(id)
        if (res) {{
          waiting.delete(id)
          res([id, false])
        }}
      }}
      return decided.then((reply) => {{
        if (abortable && signal.aborted) return Promise.reject(stopped(signal))
        const allowed = Array.isArray(reply) ? reply[1] === true : (reply && reply.allowed === true)
        if (allowed) return call()
        apply(warn, console, ["navigator.credentials." + kind + ": " + {refusal_json}])
        return Promise.reject(refused())
      }})
    }}
    if (reportFn) {{
      try {{ reportFn(JSON.stringify({{ id, kind }})) }} catch (_) {{}}
    }}
    apply(warn, console, ["navigator.credentials." + kind + ": " + {refusal_json}])
    return Promise.reject(refused())
  }}
  const wrap = (kind) => new Proxy(proto[kind], {{ apply: (target, self, args) => request(kind, target, self, args) }})
  for (const kind of ["get", "create"])
    Object.defineProperty(proto, kind, {{ value: wrap(kind), writable: true, configurable: true, enumerable: true }})
  if (!credential) return
  const answerWith = (name, run) => {{
    const original = credential[name]
    if (typeof original === "function")
      Object.defineProperty(credential, name, {{ value: new Proxy(original, {{ apply: (target, self, args) => run(target, self, args) }}), writable: true, configurable: true }})
  }}
  answerWith("isConditionalMediationAvailable", () => Promise.resolve(false))
  if ({bridge_js}) answerWith("isUserVerifyingPlatformAuthenticatorAvailable", () => Promise.resolve(true))
  else if (!{native_js}) answerWith("isUserVerifyingPlatformAuthenticatorAvailable", () => Promise.resolve(false))
  const unavailable = ["conditionalGet", "conditionalCreate", "immediateGet", ...({platform_ok_js} ? [] : ["hybridTransport", "passkeyPlatformAuthenticator", "userVerifyingPlatformAuthenticator", "relatedOrigins", "signalAllAcceptedCredentials", "signalCurrentUserDetails", "signalUnknownCredential"])]
  const forcedAvailable = {bridge_js} ? ["hybridTransport", "passkeyPlatformAuthenticator", "userVerifyingPlatformAuthenticator"] : []
  answerWith("getClientCapabilities", (target, self, args) =>
    Promise.resolve().then(() => apply(target, self, args)).catch(() => ({{}})).then((found) => ({{
      ...(found && typeof found === "object" ? found : {{}}),
      ...Object.fromEntries(forcedAvailable.map((name) => [name, true])),
      ...Object.fromEntries(unavailable.map((name) => [name, false])),
    }})),
  )
}})()"#
    )
}

#[derive(Deserialize)]
struct PasskeyAsk {
    id: u32,
    kind: String,
    #[serde(default)]
    options: Option<Value>,
}

struct PendingHostRequest {
    js_id: u32,
    session_id: Option<String>,
    exec_id: i64,
}

#[derive(Default)]
struct ContextState {
    top_frame: Option<String>,
    /// Keyed by `(session_id, execution_context_id)` -> `(origin, frame_id)`.
    contexts: HashMap<(String, i64), (String, Option<String>)>,
    /// In-flight macOS host-bridged passkey ceremonies keyed by `request_id`.
    pending_host: HashMap<u64, PendingHostRequest>,
    next_host_req_id: u64,
}

/// Per-tab WebAuthn / passkey gate coordinated over internal CDP.
pub struct TabPasskeyGate {
    tab_id: u64,
    native: bool,
    host_bridge: bool,
    enforced: AtomicBool,
    enable_state: AtomicU8,
    enable_msg_id: AtomicI32,
    /// A native failure stopped the tab's page (once).
    ended: AtomicBool,
    next_id: AtomicI32,
    retry_count: AtomicU8,
    pending_since: Mutex<Option<std::time::Instant>>,
    report: String,
    answer: String,
    state: Mutex<ContextState>,
}

impl TabPasskeyGate {
    pub fn new(tab_id: u64, initially_enforced: bool, host_passkeys: bool) -> Self {
        let native = cfg!(windows);
        let host_bridge = cfg!(target_os = "macos") && host_passkeys && !initially_enforced;
        Self {
            tab_id,
            native,
            host_bridge,
            enforced: AtomicBool::new((!native && !host_bridge) || initially_enforced),
            enable_state: AtomicU8::new(ENABLE_IDLE),
            enable_msg_id: AtomicI32::new(0),
            ended: AtomicBool::new(false),
            next_id: AtomicI32::new(0),
            retry_count: AtomicU8::new(0),
            pending_since: Mutex::new(None),
            report: random_token(),
            answer: random_token(),
            state: Mutex::new(ContextState::default()),
        }
    }

    pub fn native(&self) -> bool {
        self.native
    }

    pub fn host_bridge(&self) -> bool {
        self.host_bridge
    }

    fn alloc_id(&self) -> i32 {
        // Strictly bounded to 1_500M..1_525M so notification_gate (1_525M..1_550M) never collides.
        let n = self.next_id.fetch_add(1, Ordering::Relaxed).rem_euclid(25_000_000);
        PASSKEY_ID_BASE + n
    }

    fn build_cdp(&self, method: &str, params: Value, session_id: Option<&str>) -> (i32, String) {
        let id = self.alloc_id();
        let mut payload = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_owned());
        }
        (id, payload.to_string())
    }

    /// CDP messages installing the hidden binding and page-side fast-path wrapper on the root
    /// session (`None`) or a paused web OOPIF session (`Some(sid)`).
    pub fn attach_messages(&self, session_id: Option<&str>) -> Vec<String> {
        let add_binding = self.binding_msg(session_id);
        let (_, add_script) = self.build_cdp(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({
                "source": webauthn_gate_script(&self.report, &self.answer, self.native, self.host_bridge),
                "runImmediately": true,
            }),
            session_id,
        );
        vec![add_binding, add_script]
    }

    /// `Runtime.addBinding` for the wrapper's report channel on `session_id`. A `Runtime.disable`
    /// on that session drops it (V8 `V8RuntimeAgentImpl::disable` removes `globalBindings`), so
    /// the engine sends it again after each `Runtime.disable` it sends.
    pub fn binding_msg(&self, session_id: Option<&str>) -> String {
        self.build_cdp("Runtime.addBinding", json!({ "name": self.report }), session_id).1
    }

    /// Builds `Page.setInterceptFileChooserDialog` (`file-choosers.ts:19`) for root (`None`) or
    /// an OOPIF session (`Some(sid)`), suppressing HTML file inputs & File System Access pickers
    /// in Blink while the tab is agent-driven or a preview.
    pub fn file_chooser_intercept_msg(&self, enabled: bool, session_id: Option<&str>) -> String {
        self.build_cdp(
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": enabled, "cancel": enabled }),
            session_id,
        )
        .1
    }

    /// Permanently enforces passkey refusal for this tab (idempotent, never undone): returns
    /// `WebAuthn.enable { enableUI: false }` the first time so every frame in the tab's tree
    /// (including OOPIFs) fails inside Chromium without touching OS UI. A failed attempt is sent
    /// again on macOS and Linux; on Windows it is final and the tab's page is stopped
    /// (`chromium.ts:834-842`). Also cancels any in-flight macOS host passkey requests.
    pub fn enforce_messages(&self) -> Vec<String> {
        self.enforced.store(true, Ordering::Release);
        let mut out = Vec::new();
        let drained: Vec<PendingHostRequest> = self
            .state
            .lock()
            .unwrap()
            .pending_host
            .drain()
            .map(|(_, v)| v)
            .collect();
        for req in drained {
            out.push(self.build_host_reply_cdp(
                &req,
                false,
                None,
                Some("NotAllowedError"),
                Some(PASSKEY_REFUSAL),
            ));
        }
        let from = self.enable_state.load(Ordering::Acquire);
        let send = from == ENABLE_IDLE || (from == ENABLE_FAILED && !self.native);
        if !send
            || self
                .enable_state
                .compare_exchange(from, ENABLE_PENDING, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return out;
        }
        // Debug builds only: `OPENCODE_BROWSER_FAULT_WEBAUTHN_ENABLE=1` makes the command fail
        // (an unknown method), to prove the failure path; release builds never read it.
        let method = if cfg!(debug_assertions)
            && std::env::var_os("OPENCODE_BROWSER_FAULT_WEBAUTHN_ENABLE").as_deref() == Some(std::ffi::OsStr::new("1"))
        {
            "WebAuthn.enableFault"
        } else {
            "WebAuthn.enable"
        };
        let (id, raw) = self.build_cdp(method, json!({ "enableUI": false }), None);
        self.enable_msg_id.store(id, Ordering::Release);
        *self.pending_since.lock().unwrap() = Some(std::time::Instant::now());
        out.push(raw);
        out
    }

    /// Called when `send_dev_tools_message` returns `0` for `WebAuthn.enable` (e.g. DevTools agent
    /// not yet attached right after `browser_host_create_browser_sync`). Reverts `ENABLE_PENDING`
    /// back to `ENABLE_IDLE` so the next tick or command retries cleanly instead of wedging
    /// `passkey_held` forever.
    pub fn on_enforce_send_failed(&self) {
        if self
            .enable_state
            .compare_exchange(ENABLE_PENDING, ENABLE_IDLE, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            *self.pending_since.lock().unwrap() = None;
        }
    }

    /// Retries a stalled `WebAuthn.enable` after 1.2s (or an initial `ENABLE_IDLE` send failure
    /// while enforced) up to 2 retries, and fails cleanly to `ENABLE_FAILED` if Chromium never
    /// responds within the retry budget, preventing agent CDP commands from waiting forever in
    /// `passkey_held`.
    /// Returns `(retry_cdp_messages, notify_unrestricted_on_native)`.
    pub fn pump_timeout_or_retry(&self) -> (Vec<String>, bool) {
        let state = self.enable_state.load(Ordering::Acquire);
        if state == ENABLE_IDLE && self.enforced.load(Ordering::Acquire) {
            let retries = self.retry_count.load(Ordering::Acquire);
            if retries < 2 {
                self.retry_count.fetch_add(1, Ordering::AcqRel);
                return (self.enforce_messages(), false);
            }
            return (Vec::new(), false);
        }
        if state != ENABLE_PENDING {
            return (Vec::new(), false);
        }
        let elapsed = {
            let guard = self.pending_since.lock().unwrap();
            guard.map(|t| t.elapsed())
        };
        let Some(elapsed) = elapsed else {
            return (Vec::new(), false);
        };
        if elapsed < std::time::Duration::from_millis(1200) {
            return (Vec::new(), false);
        }
        let retries = self.retry_count.load(Ordering::Acquire);
        if retries < 2 {
            self.retry_count.fetch_add(1, Ordering::AcqRel);
            if self
                .enable_state
                .compare_exchange(ENABLE_PENDING, ENABLE_IDLE, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                *self.pending_since.lock().unwrap() = None;
                return (self.enforce_messages(), false);
            }
            return (Vec::new(), false);
        }
        if self
            .enable_state
            .compare_exchange(ENABLE_PENDING, ENABLE_FAILED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            *self.pending_since.lock().unwrap() = None;
            return (Vec::new(), self.native);
        }
        (Vec::new(), false)
    }

    fn build_host_reply_cdp(
        &self,
        req: &PendingHostRequest,
        ok: bool,
        credential_json: Option<&str>,
        error_name: Option<&str>,
        error_message: Option<&str>,
    ) -> String {
        let answer_json = serde_json::to_string(&self.answer).unwrap_or_else(|_| "\"\"".to_owned());
        let cred_val: Value = credential_json
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let detail = json!({
            "id": req.js_id,
            "ok": ok,
            "credential": cred_val,
            "errorName": error_name,
            "errorMessage": error_message,
        });
        let detail_json = serde_json::to_string(&detail).unwrap_or_else(|_| "{}".to_owned());
        let expr = format!(
            "EventTarget.prototype.dispatchEvent.call(globalThis, new CustomEvent({answer_json}, {{ detail: {detail_json} }}))"
        );
        self.build_cdp(
            "Runtime.evaluate",
            json!({ "expression": expr, "contextId": req.exec_id }),
            req.session_id.as_deref(),
        )
        .1
    }

    /// Delivers the host desktop app's `HostMsg::AnswerPasskey` response back into the waiting
    /// page execution context.
    pub fn answer_host_request(
        &self,
        request_id: u64,
        ok: bool,
        credential_json: Option<&str>,
        error_name: Option<&str>,
        error_message: Option<&str>,
    ) -> Option<String> {
        let pending = self.state.lock().unwrap().pending_host.remove(&request_id)?;
        let effective_ok = ok && !self.enforced.load(Ordering::Acquire);
        Some(self.build_host_reply_cdp(
            &pending,
            effective_ok,
            if effective_ok { credential_json } else { None },
            if effective_ok { None } else { error_name.or(Some("NotAllowedError")) },
            if effective_ok { None } else { error_message.or(Some(PASSKEY_REFUSAL)) },
        ))
    }

    /// Handles a reply in `PASSKEY_ID_BASE..INTERNAL_ID_BASE`. Returns `true` when
    /// `WebAuthn.enable` failed on a native-WebAuthn platform (Windows), where failing open would
    /// leave the system dialog reachable on an agent tab (`chromium.ts:839`).
    pub fn on_reply(&self, msg_id: i32, ok: bool) -> bool {
        if self.enable_msg_id.load(Ordering::Acquire) != msg_id {
            return false;
        }
        *self.pending_since.lock().unwrap() = None;
        if ok {
            self.retry_count.store(0, Ordering::Release);
        }
        self.enable_state.store(if ok { ENABLE_ON } else { ENABLE_FAILED }, Ordering::Release);
        !ok && self.native
    }

    /// An agent command runs only once `WebAuthn.enable` is in effect, waits while it is
    /// unanswered, and is refused when it failed (official `afterRefusal`, `chromium.ts:1554`).
    pub fn agent_gate(&self) -> AgentGate {
        match self.enable_state.load(Ordering::Acquire) {
            ENABLE_ON => AgentGate::Go,
            ENABLE_PENDING => AgentGate::Wait,
            _ => AgentGate::Refuse,
        }
    }

    /// `true` once, when `WebAuthn.enable` failed on Windows: the caller stops the tab's page
    /// (official `end({ cause: "passkeys-unrestricted" })`, `chromium.ts:839`).
    pub fn take_end(&self) -> bool {
        self.native
            && self.enable_state.load(Ordering::Acquire) == ENABLE_FAILED
            && !self.ended.swap(true, Ordering::AcqRel)
    }

    /// Observes a CDP event. Returns `(queued_cdp_messages, consumed)` where `consumed == true`
    /// indicates our private `Runtime.bindingCalled` token and MUST NOT be forwarded to the host.
    ///
    /// `fallback_origin` is the CDP ledger's authoritative unique session origin, used when
    /// `Runtime.enable` is deferred for anti-bot stealth and `Runtime.executionContextCreated`
    /// has not populated `self.state.contexts`.
    pub fn observe_event(
        &self,
        method: &str,
        params: &Value,
        session_id: Option<&str>,
        fallback_origin: Option<&str>,
        snap: &Mutex<TabSnapshot>,
        out_tx: &Output,
    ) -> (Vec<String>, bool) {
        let sid = session_id.unwrap_or("").to_owned();
        match method {
            "Page.frameNavigated" => {
                if sid.is_empty()
                    && params["frame"]["parentId"].is_null()
                    && let Some(id) = params["frame"]["id"].as_str()
                {
                    self.state.lock().unwrap().top_frame = Some(id.to_owned());
                }
                (Vec::new(), false)
            }
            "Target.detachedFromTarget" => {
                if let Some(detached) = params.get("sessionId").and_then(Value::as_str) {
                    let mut st = self.state.lock().unwrap();
                    st.contexts.retain(|(k_sid, _), _| k_sid != detached);
                    st.pending_host.retain(|_, r| r.session_id.as_deref() != Some(detached));
                }
                (Vec::new(), false)
            }
            "Runtime.executionContextCreated" => {
                let ctx = &params["context"];
                if ctx["auxData"]["isDefault"].as_bool() == Some(true)
                    && let Some(id) = ctx["id"].as_i64()
                {
                    let origin = ctx["origin"].as_str().unwrap_or("").to_owned();
                    let frame_id = ctx["auxData"]["frameId"].as_str().map(str::to_owned);
                    self.state
                        .lock()
                        .unwrap()
                        .contexts
                        .insert((sid, id), (origin, frame_id));
                }
                (Vec::new(), false)
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(id) = params["executionContextId"].as_i64() {
                    let mut st = self.state.lock().unwrap();
                    st.contexts.remove(&(sid.clone(), id));
                    st.pending_host.retain(|_, r| {
                        !(r.exec_id == id && r.session_id.as_deref().unwrap_or("") == sid.as_str())
                    });
                }
                (Vec::new(), false)
            }
            "Runtime.executionContextsCleared" => {
                let mut st = self.state.lock().unwrap();
                st.contexts.retain(|(k_sid, _), _| k_sid != &sid);
                st.pending_host.retain(|_, r| r.session_id.as_deref().unwrap_or("") != sid.as_str());
                (Vec::new(), false)
            }
            "Runtime.bindingCalled" => {
                if params["name"].as_str() != Some(self.report.as_str()) {
                    return (Vec::new(), false);
                }
                let payload = params["payload"].as_str().unwrap_or("");
                if payload.len() > MAX_PASSKEY_PAYLOAD_BYTES {
                    return (Vec::new(), true);
                }
                let Ok(ask) = serde_json::from_str::<PasskeyAsk>(payload) else {
                    return (Vec::new(), true);
                };
                if ask.id == 0 || (ask.kind != "get" && ask.kind != "create") {
                    return (Vec::new(), true);
                }
                let ctx_id = params["executionContextId"].as_i64();
                let (origin, main_frame, deferred_runtime_ctx) = {
                    let st = self.state.lock().unwrap();
                    let entry = ctx_id.and_then(|id| st.contexts.get(&(sid.clone(), id)));
                    if let Some((o, fid)) = entry {
                        let ctx_origin = (!o.is_empty() && o != "null").then(|| o.clone());
                        let ctx_main_frame = sid.is_empty()
                            && fid
                                .as_deref()
                                .is_some_and(|f| st.top_frame.as_deref() == Some(f));
                        (ctx_origin, ctx_main_frame, false)
                    } else {
                        let fb_origin = fallback_origin
                            .map(str::trim)
                            .filter(|o| !o.is_empty() && *o != "null")
                            .map(str::to_owned);
                        let fb_main = sid.is_empty() && fb_origin.is_some();
                        (fb_origin, fb_main, true)
                    }
                };
                let allowed = !self.enforced.load(Ordering::Acquire);
                if self.host_bridge {
                    if let Some(exec_id) = ctx_id {
                        let req = PendingHostRequest {
                            js_id: ask.id,
                            session_id: session_id.map(str::to_owned),
                            exec_id,
                        };
                        if allowed
                            && let Some(ref orig) = origin
                            && let Some(opts) = ask.options
                        {
                            let request_id = {
                                let mut st = self.state.lock().unwrap();
                                st.next_host_req_id = st.next_host_req_id.wrapping_add(1).max(1);
                                let rid = st.next_host_req_id;
                                st.pending_host.insert(rid, req);
                                rid
                            };
                            let _ = out_tx.send(EngineMsg::PasskeyRequest {
                                tab_id: self.tab_id,
                                request_id,
                                origin: orig.clone(),
                                kind: ask.kind,
                                options_json: opts.to_string(),
                            });
                            return (Vec::new(), true);
                        }
                        let reply = self.build_host_reply_cdp(
                            &req,
                            false,
                            None,
                            Some("NotAllowedError"),
                            Some(PASSKEY_REFUSAL),
                        );
                        return (vec![reply], true);
                    }
                    return (Vec::new(), true);
                }
                if !allowed {
                    // Cross-origin subframes are refused silently (`chromium.ts:813`).
                    // Under strict Site Isolation, cross-site iframes run in OOPIFs (`!sid.is_empty()`).
                    // When `Runtime.enable` is deferred and a login page (e.g. `accounts.google.com`)
                    // embeds an `about:blank`/helper iframe in the root session, `session_unique_origin`
                    // conservatively returns `None`; still emit the non-privileged info banner for
                    // root-session refusals using the tab's main origin so the user sees recovery help.
                    let main_origin = browser_policy::destination_origin(&snap.lock().unwrap().url);
                    let root_deferred_fallback =
                        deferred_runtime_ctx && sid.is_empty() && origin.is_none() && main_origin.is_some();
                    let speaks_for_page = main_frame
                        || (origin.is_some() && origin == main_origin)
                        || root_deferred_fallback;
                    if speaks_for_page {
                        let _ = out_tx.send(EngineMsg::PasskeyRefused {
                            tab_id: self.tab_id,
                            origin: origin.or(main_origin),
                            main_frame: main_frame || root_deferred_fallback,
                            kind: ask.kind,
                        });
                    }
                }
                let mut send = Vec::new();
                if self.native
                    && let Some(exec_id) = ctx_id
                {
                    let answer_json =
                        serde_json::to_string(&self.answer).unwrap_or_else(|_| "\"\"".to_owned());
                    let expr = format!(
                        "EventTarget.prototype.dispatchEvent.call(globalThis, new CustomEvent({answer_json}, {{ detail: [{}, {}] }}))",
                        ask.id,
                        if allowed { "true" } else { "false" }
                    );
                    let (_, raw) = self.build_cdp(
                        "Runtime.evaluate",
                        json!({ "expression": expr, "contextId": exec_id }),
                        session_id,
                    );
                    send.push(raw);
                }
                (send, true)
            }
            _ => (Vec::new(), false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{ContextKind, CursorKind};

    fn dummy_snap(tab_id: u64, url: &str) -> Mutex<TabSnapshot> {
        Mutex::new(TabSnapshot {
            tab_id,
            url: url.to_owned(),
            title: String::new(),
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            cursor: CursorKind::Default,
            load_error: None,
            favicon: None,
            context: ContextKind::Default,
            preview: None,
            agent_driven: false,
            document: 1,
            audible: false,
        })
    }

    #[test]
    fn webauthn_gate_script_never_bails_out_when_binding_missing() {
        let js = webauthn_gate_script("_report_tok", "_answer_tok", false, false);
        assert!(!js.contains("if (typeof ask !== \"function\") return"));
        assert!(js.contains("takeAsk"));
        assert!(js.contains("isUserVerifyingPlatformAuthenticatorAvailable"));
        assert!(js.contains("passkeyPlatformAuthenticator"));
        assert!(js.contains("hybridTransport"));
        assert!(js.contains("Promise.reject(refused())"));
    }

    #[test]
    fn observe_event_emits_passkey_refused_with_fallback_origin_when_runtime_deferred() {
        let gate = TabPasskeyGate::new(42, true, false);
        let snap = dummy_snap(42, "https://accounts.google.com/v3/signin/challenge/pk/presend");
        let (out_tx, mut rx) = Output::channel();
        let params = json!({
            "name": gate.report,
            "payload": r#"{"id":1,"kind":"get"}"#,
            "executionContextId": 7
        });
        let (_, consumed) = gate.observe_event(
            "Runtime.bindingCalled",
            &params,
            None,
            Some("https://accounts.google.com"),
            &snap,
            &out_tx,
        );
        assert!(consumed);
        drop(out_tx);
        let msgs: Vec<EngineMsg> = rx.by_ref().map(|(m, _)| m).collect();
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            EngineMsg::PasskeyRefused {
                tab_id,
                origin,
                main_frame,
                kind,
            } => {
                assert_eq!(*tab_id, 42);
                assert_eq!(origin.as_deref(), Some("https://accounts.google.com"));
                assert!(*main_frame);
                assert_eq!(kind, "get");
            }
            other => panic!("expected PasskeyRefused, got {other:?}"),
        }
    }

    #[test]
    fn observe_event_suppresses_cross_origin_subframe_refusal_banner() {
        let gate = TabPasskeyGate::new(43, true, false);
        let snap = dummy_snap(43, "https://accounts.google.com/signin");
        let (out_tx, mut rx) = Output::channel();
        let params = json!({
            "name": gate.report,
            "payload": r#"{"id":1,"kind":"get"}"#,
            "executionContextId": 9
        });
        let (_, consumed) = gate.observe_event(
            "Runtime.bindingCalled",
            &params,
            Some("oopif-session-1"),
            Some("https://thirdparty.example.com"),
            &snap,
            &out_tx,
        );
        assert!(consumed);
        drop(out_tx);
        assert!(rx.next().is_none());
    }

    #[test]
    fn observe_event_emits_root_session_refusal_even_when_mixed_subframe_clears_fallback_origin() {
        let gate = TabPasskeyGate::new(45, true, false);
        let snap = dummy_snap(45, "https://accounts.google.com/v3/signin/challenge/pk/presend");
        let (out_tx, mut rx) = Output::channel();
        let params = json!({
            "name": gate.report,
            "payload": r#"{"id":1,"kind":"get"}"#,
            "executionContextId": 11
        });
        let (_, consumed) = gate.observe_event(
            "Runtime.bindingCalled",
            &params,
            None,
            None,
            &snap,
            &out_tx,
        );
        assert!(consumed);
        drop(out_tx);
        let msgs: Vec<EngineMsg> = rx.by_ref().map(|(m, _)| m).collect();
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            EngineMsg::PasskeyRefused {
                tab_id,
                origin,
                main_frame,
                kind,
            } => {
                assert_eq!(*tab_id, 45);
                assert_eq!(origin.as_deref(), Some("https://accounts.google.com"));
                assert!(*main_frame);
                assert_eq!(kind, "get");
            }
            other => panic!("expected PasskeyRefused, got {other:?}"),
        }
    }

    #[test]
    fn pump_retries_webauthn_enable_after_initial_send_failure() {
        let gate = TabPasskeyGate::new(44, true, false);
        let initial = gate.enforce_messages();
        assert_eq!(initial.len(), 1);
        gate.on_enforce_send_failed();
        let (retry_msgs, notify_native) = gate.pump_timeout_or_retry();
        assert!(!notify_native);
        assert_eq!(retry_msgs.len(), 1);
        assert!(retry_msgs[0].contains("WebAuthn.enable"));
    }
}