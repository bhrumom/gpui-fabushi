//! The engine's authority over a tab's frames and child targets for typed agent CDP. The engine
//! arms auto-attach itself, prepares and resumes every child target in the observer callback, and
//! decides every frame, session, context and object rule; the app keeps only a routing cache.
//! Official: `child-targets.ts:8-29`, `chromium.ts:617-637, 1106-1188, 1391-1398, 1612-1625,
//! 2167-2198`, `policy.ts:216-336`, `diagnostics.ts:103-134` (opencode `b9a60d9d`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use browser_policy::extension_origin;
use serde_json::{Value, json};

/// Past this many tracked frames every frame is unavailable until the main frame commits again.
const MAX_FRAMES: usize = 1024;
/// Remote objects from the engine's own verified `DOM.resolveNode` replies.
const MAX_OBJECTS: usize = 512;
/// Engine-verified isolated worlds returned by `Page.createIsolatedWorld` on non-extension frames.
const MAX_ISOLATED_CONTEXTS: usize = 256;
/// Engine-sent message ids start here, far above the app's ids (CEF refuses negative ids).
pub const INTERNAL_ID_BASE: i32 = 1_600_000_000;

pub(crate) const EXTENSION_FRAME: &str = "Agent browser tools cannot use extension frames: the frame shows an extension's document, which runs with that extension's privileges. Omit frameID to use the page around it, or use another frame from browser.frames({tabID}).";
pub(crate) const UNAVAILABLE_FRAME: &str = "Frame is unavailable. Call browser.frames({tabID}) and use a current frameID from this tab; omit frameID for the main frame.";
pub(crate) const UNPREPARED: &str = "This page's frames could not be prepared for agent browser tools. Reload the page and retry.";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Frame,
    Extension,
    Unavailable,
}

/// What a typed call's reply still needs once Chromium answers.
pub enum Post {
    None,
    /// The frame must still be usable when the reply arrives (`chromium.ts:1623-1625`).
    Frame(String),
    /// As `Frame`, and the returned `objectId` becomes usable on this session.
    Resolve(String),
    /// `Page.createIsolatedWorld`: re-verify frame at reply time and register the returned
    /// `executionContextId` as an engine-verified isolated world on this session.
    IsolatedWorld(String),
    /// `DOM.getNodeForLocation`: the hit frame must be usable.
    Hit,
    /// `Page.getFrameTree`: ingest, then remove excluded subtrees before the app sees it.
    Tree,
}

/// How the engine handles a verified typed call.
pub enum Dispatch {
    Send(Post),
    /// `Page.enable` on root: replay already-attached web OOPIFs to a late-attaching app without
    /// letting the app drive `Target.setAutoAttach`.
    ReplayWebTargets { replay: Vec<(Value, Option<String>)> },
    /// `Runtime.enable` the engine already sent at arm time: disable first so Chromium reports
    /// the existing contexts again to the app.
    ReEnable,
}

/// What an agent call can act in (`EngineCdpLedger::reach`), checked against inherited grants
/// when it is sent and again when its reply comes back.
#[derive(Clone, Debug)]
pub enum Reach {
    Frames(Vec<String>),
    /// These frames and every frame of `session` when checked, so a same-process frame attached
    /// while the call is in flight is still checked at reply time.
    Session { session: Option<String>, frames: Vec<String> },
    WholeTab,
}

enum Internal {
    Resume { session: String, worker: bool },
    /// `Fetch.enable` on an extension frame's session, for the dedicated workers waiting on it.
    Guard { session: String },
    Prepare { session: Option<String> },
    Tree { session: Option<String> },
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ArmState {
    #[default]
    Armed,
    /// Extension page or popup: `Page.enable` + `Runtime.enable` active for per-tab gates
    /// (`media_gate`, `clipboard_gate`), without `Target.setAutoAttach` (owned by `ExtensionHost`).
    /// Transitions to `Armed` via `self.arm()` if the root frame later commits a non-extension URL.
    ExtensionDeferred,
    Unprepared,
}

struct Frame {
    parent: Option<String>,
    session: Option<String>,
    url: Option<String>,
    origin: String,
    extension: bool,
    rev: u64,
}

struct WebTarget {
    target: String,
    parent_session: Option<String>,
    attach: Value,
    /// Held `false` while `waitForDebuggerOnStart` delivered an empty pre-commit `targetInfo.url`,
    /// so an extension iframe is never announced before its URL commits.
    announced: bool,
}

/// What the observer does with one event after the ledger saw it.
#[derive(Default)]
pub struct Observed {
    pub send: Vec<String>,
    pub forward: bool,
    /// Deferred `Target.attachedToTarget` events released once a clean web OOPIF commits its URL.
    pub announce: Vec<(Value, Option<String>)>,
    /// URL-free `(frameId, sessionId)` pairs that just left the agent's reach.
    pub excluded: Vec<(String, Option<String>)>,
    /// Newly attached non-extension OOPIF session awaiting `Runtime.runIfWaitingForDebugger`
    /// (last message in `send`), so per-tab gates can attach before the iframe executes script.
    pub new_web_session: Option<String>,
}

#[derive(Default)]
pub struct EngineCdpLedger {
    state: ArmState,
    frames: HashMap<String, Frame>,
    overflow: bool,
    main_frame: Option<String>,
    web_sessions: HashMap<String, WebTarget>,
    extension_targets: HashMap<String, String>,
    extension_contexts: HashSet<String>,
    contexts: HashMap<(i64, Option<String>), String>,
    /// Execution contexts returned by engine-verified `Page.createIsolatedWorld` calls on clean
    /// non-extension web frames (strictly distinct from extension content-script isolated worlds).
    isolated_contexts: HashMap<(i64, Option<String>), String>,
    /// Each frame's main-world context origin as V8 reported it, by frame id (`on_context`).
    context_origins: HashMap<String, String>,
    objects: HashMap<String, (Option<String>, String)>,
    object_order: VecDeque<String>,
    internal: HashMap<i32, Internal>,
    next_internal: u32,
    tree_retry: bool,
    /// Engine-sent messages queued inside an observer callback, where CEF forbids sending; the
    /// engine sends them right after the same `do_message_loop_work` turn.
    pub outbox: Vec<String>,
    /// The app has spoken CDP to this tab; events are forwarded only from then on.
    pub app_attached: bool,
    pub revision: u64,
    /// Mirror of `ExtensionHost`'s registered extension IDs (`self.extensions.keys()`), used so
    /// `on_attached` detaches-without-resuming ONLY workers owned by `ExtensionHost` (`#695-F1`).
    registered_ext_ids: Arc<Mutex<HashSet<String>>>,
    /// Extension frames inside this tab whose session carries the `file:` guard for their dedicated
    /// workers (`ExtensionHost` is attached to neither): `false` while `Fetch.enable` is in flight.
    guarded_ext_frames: HashMap<String, bool>,
    /// Paused worker sessions waiting for their frame's guard to confirm, by frame session.
    guard_waiters: HashMap<String, Vec<String>>,
    /// Bumped only on security-relevant frame-tree transitions (main-frame commit, extension target/
    /// frame/context change, overflow, or `Unprepared`) so unrelated background ad/analytics
    /// subframes reloading do not cause false `InputGuard` refusals.
    pub exclusion_revision: u64,
    /// When `true` (e.g. during human login takeover), keep `Runtime.enable` disabled on web
    /// sessions so anti-bot checks (X / Cloudflare / Arkose) do not detect an active CDP Runtime.
    runtime_suppressed: bool,
    /// Sessions (`None` = root, `Some(sid)` = web OOPIF) where `Runtime.enable` is currently
    /// active. Clean web tabs start empty to avoid eager `Runtime.enable` anti-bot fingerprinting.
    runtime_enabled: HashSet<Option<String>>,
    /// `true` once an explicit caller (`Runtime.enable`) or bound gate required `Runtime` on this tab.
    runtime_requested: bool,
}

impl EngineCdpLedger {
    pub fn with_registered_exts(registered_ext_ids: Arc<Mutex<HashSet<String>>>) -> Self {
        Self { registered_ext_ids, ..Self::default() }
    }

    /// Messages that arm a clean web tab: auto-attach with every child paused at start, `Page`,
    /// and the frame tree (`chromium.ts:1391-1398`, `child-targets.ts:8-19`).
    ///
    /// Stealth invariant: clean web tabs do NOT eagerly send `Runtime.enable` at arm time so
    /// anti-bot scripts cannot fingerprint an active DevTools Runtime domain via `console` /
    /// `Error.stack` traps. `Runtime.enable` is deferred until explicitly requested by a caller
    /// (`verify_typed_call("Runtime.enable")`) or an active bound gate (`enable_runtime_for_gate`).
    pub fn arm(&mut self) -> Vec<String> {
        self.state = ArmState::Armed;
        let prepare = Some(Internal::Prepare { session: None });
        let tree = Some(Internal::Tree { session: None });
        let mut msgs = vec![
            self.msg("Target.setAutoAttach", auto_attach(true), None, prepare),
            self.msg("Page.enable", json!({}), None, None),
        ];
        if self.runtime_requested && !self.runtime_suppressed && !self.runtime_enabled.contains(&None) {
            self.runtime_enabled.insert(None);
            msgs.push(self.msg("Runtime.enable", json!({}), None, None));
        }
        msgs.push(self.msg("Page.getFrameTree", json!({}), None, tree));
        msgs
    }

    /// Arms an extension page or popup with ONLY `Page.enable` and `Runtime.enable` (no
    /// `Target.setAutoAttach`, so `TabCdpObserver` never races `ExtensionHost`'s `Fetch.enable`
    /// pause while `media_gate` / `clipboard_gate` still observe root contexts and navigations;
    /// READER-7 `#695-B1`). Stays fail-closed (`ExtensionDeferred`) until a non-extension commit
    /// promotes it via `self.arm()`.
    pub fn arm_extension_tab(&mut self) -> Vec<String> {
        self.state = ArmState::ExtensionDeferred;
        self.runtime_enabled.insert(None);
        vec![
            self.msg("Page.enable", json!({}), None, None),
            self.msg("Runtime.enable", json!({}), None, None),
        ]
    }

    pub fn has_excluded(&self) -> bool {
        !self.extension_targets.is_empty()
            || !self.extension_contexts.is_empty()
            || self.frames.values().any(|f| f.extension)
    }

    /// The tab's main frame id, once the arm's frame tree or a main-frame commit named it.
    pub fn main_frame_id(&self) -> Option<String> {
        self.main_frame.clone()
    }

    /// Whether `frame_id` is a frame the engine knows on the tab's own (root) session.
    pub fn is_root_session_frame(&self, frame_id: &str) -> bool {
        self.frames.get(frame_id).is_some_and(|f| f.session.is_none())
    }

    /// Returns currently attached web OOPIF session IDs so per-tab renderer gates (e.g.
    /// `Page.setInterceptFileChooserDialog`) can update every live child target.
    pub fn web_session_ids(&self) -> Vec<String> {
        self.web_sessions.keys().cloned().collect()
    }

    /// Whether `Runtime.enable` is currently active on `session` (`None` = root).
    pub fn is_runtime_enabled(&self, session: Option<&str>) -> bool {
        self.runtime_enabled.contains(&session.map(str::to_owned))
    }

    /// Whether a caller or bound gate has explicitly requested `Runtime` on this tab.
    #[cfg(test)]
    pub fn is_runtime_requested(&self) -> bool {
        self.runtime_requested
    }

    pub fn mark_runtime_requested(&mut self) {
        self.runtime_requested = true;
        self.runtime_suppressed = false;
    }

    pub fn mark_runtime_enabled(&mut self, session: Option<&str>) {
        self.runtime_enabled.insert(session.map(str::to_owned));
    }

    pub fn mark_runtime_disabled(&mut self, session: Option<&str>) {
        self.runtime_enabled.remove(&session.map(str::to_owned));
    }

    /// Lazily enables `Runtime` on `session` when explicitly needed by a bound gate (e.g.
    /// mixed-origin same-process frame attribution), respecting `runtime_suppressed`.
    pub fn enable_runtime_for_gate(&mut self, session: Option<&str>) -> Option<String> {
        if self.runtime_suppressed {
            return None;
        }
        self.runtime_requested = true;
        let key = session.map(str::to_owned);
        if self.runtime_enabled.insert(key) {
            Some(self.msg("Runtime.enable", json!({}), session, None))
        } else {
            None
        }
    }

    /// Returns the single browser-process-authoritative origin shared by EVERY tracked frame in
    /// `session` (`Page.getFrameTree` / `Page.frameNavigated`), or `None` (fail closed) if the
    /// tab is unprepared or overflowed, contains any extension frame, has zero known frames in
    /// `session`, has any frame with an empty/opaque (`"null"`) origin, or mixes multiple origins.
    ///
    /// Allows per-tab gates (`clipboard_gate`, `media_gate`) to verify origin authority on clean
    /// single-origin sessions without eagerly sending `Runtime.enable`.
    pub fn session_unique_origin(&self, session: Option<&str>) -> Option<String> {
        if self.state != ArmState::Armed || self.overflow || self.has_excluded() {
            return None;
        }
        let mut unique: Option<String> = None;
        for (id, f) in &self.frames {
            if f.session.as_deref() != session {
                continue;
            }
            if f.extension || self.extension_contexts.contains(id) {
                return None;
            }
            let raw_origin = f.origin.trim();
            if raw_origin.is_empty()
                || raw_origin == "null"
                || raw_origin.starts_with("://")
                || extension_origin(raw_origin)
            {
                return None;
            }
            let normalized = crate::prompts::origin_of(raw_origin)?;
            match &unique {
                None => unique = Some(normalized),
                Some(prev) if prev == &normalized => {}
                Some(_) => return None,
            }
        }
        unique
    }

    /// Every frame an agent call can act in, so a controlled `Default` tab refuses calls into a
    /// frame whose origin holds an inherited grant (READER-9 #411 C3): the app's ref frame, a
    /// `frameId` parameter, the frames of `contextId` / `executionContextId`, of `objectId` and of
    /// each `arguments[*].objectId`, and the session's own root. Input lands wherever the pointer
    /// or focus is, and a context or object the engine cannot place could be in any frame, so
    /// those reach the whole tab.
    ///
    /// Same-site frames share one renderer process and so one session, and node ids
    /// (`backendNodeId`, `nodeId`) are that process's, not a frame's: a call carrying one, or
    /// reading the renderer as a whole (`DOM.getDocument`, the heap and CPU profilers, tracing),
    /// reaches every frame of its session (READER-12 #451 critical 1).
    pub fn reach(&self, method: &str, session: Option<&str>, frame_id: Option<&str>, params: &Value) -> Reach {
        // A screenshot captures every frame's pixels, out-of-process ones included.
        if method.starts_with("Input.") || method == "Page.captureScreenshot" || params.get("uniqueContextId").is_some() {
            return Reach::WholeTab;
        }
        let sess = session.map(str::to_owned);
        let mut frames: Vec<String> = frame_id.map(str::to_owned).into_iter().collect();
        frames.extend(params.get("frameId").and_then(Value::as_str).map(str::to_owned));
        for key in ["contextId", "executionContextId"] {
            if let Some(cid) = params.get(key).and_then(Value::as_i64) {
                let Some(fid) = self
                    .contexts
                    .get(&(cid, sess.clone()))
                    .or_else(|| self.isolated_contexts.get(&(cid, sess.clone())))
                else {
                    return Reach::WholeTab;
                };
                frames.push(fid.clone());
            }
        }
        let args = params.get("arguments").and_then(Value::as_array).into_iter().flatten();
        let object_ids = params.get("objectId").into_iter().chain(args.filter_map(|a| a.get("objectId")));
        for oid in object_ids {
            let Some(oid) = oid.as_str() else { return Reach::WholeTab };
            // The object's own context decides, whatever frame the engine tagged it with.
            let Some(fid) = self.object_context_frame(oid, session) else { return Reach::WholeTab };
            frames.push(fid);
            frames.extend(self.objects.get(oid).map(|(_, f)| f.clone()));
        }
        // A network request id names any request of the session's process, like a node id.
        let renderer_wide = [
            "DOM.getDocument",
            "DOM.getFlattenedDocument",
            "HeapProfiler.",
            "Profiler.",
            "Tracing.",
            "Network.getResponseBody",
            "Network.getRequestPostData",
        ]
        .iter()
        .any(|m| method.starts_with(m));
        let node_ids = ["backendNodeId", "nodeId", "nodeIds", "backendNodeIds"].iter().any(|k| params.get(k).is_some());
        frames.extend(self.session_root(session));
        if renderer_wide || node_ids {
            return Reach::Session { session: sess, frames };
        }
        Reach::Frames(frames)
    }

    /// The frame of the context a V8 remote object id names (`<isolate>.<context>.<id>`).
    fn object_context_frame(&self, object_id: &str, session: Option<&str>) -> Option<String> {
        let cid = object_id.split('.').nth(1)?.parse::<i64>().ok()?;
        self.contexts.get(&(cid, session.map(str::to_owned))).cloned()
    }

    /// The first origin in `reach` that `granted` says holds an inherited grant (`Some(None)` when
    /// the engine cannot tell: the frame table overflowed, or a frame's origin cannot be worked
    /// out). An empty reach, or a frame the engine does not know, widens the check to the whole tab.
    pub fn granted_origin(&self, reach: &Reach, granted: &dyn Fn(&str) -> bool) -> Option<Option<String>> {
        if self.overflow {
            return Some(None);
        }
        let known = |ids: &Vec<String>| !ids.is_empty() && ids.iter().all(|id| self.frames.contains_key(id));
        let ids: Vec<&String> = match reach {
            Reach::Frames(ids) if known(ids) => ids.iter().collect(),
            Reach::Session { session, frames } if known(frames) => frames
                .iter()
                .chain(self.frames.iter().filter(|(_, f)| f.session == *session).map(|(id, _)| id))
                .collect(),
            _ => self.frames.keys().collect(),
        };
        ids.into_iter().find_map(|id| match self.frame_origins(id) {
            None => Some(None),
            Some(origins) => origins.into_iter().find(|o| granted(o)).map(Some),
        })
    }

    /// The origins a frame's document can run as: the origin Chromium reports for it and for its
    /// main-world context, its own URL, and for a document that inherits its creator's origin
    /// (`about:blank`, `about:srcdoc`, or not yet committed) every ancestor's too, so a blank or
    /// `srcdoc` child of a granted frame is decided as the granted frame. `None` (unknown: refuse)
    /// when the walk meets a parent the engine does not know, runs in a cycle, or ends on a
    /// sub-frame with no origin at all (READER-12 #451 critical 2). A top-level document with none
    /// is opaque and holds no grant.
    fn frame_origins(&self, frame_id: &str) -> Option<Vec<String>> {
        let usable = |o: &str| !o.is_empty() && o != "null" && !o.starts_with("://");
        let mut out = Vec::new();
        let mut id = frame_id;
        for _ in 0..=self.frames.len() {
            let f = self.frames.get(id)?;
            out.extend([f.origin.as_str()].into_iter().chain(self.context_origins.get(id).map(String::as_str)).filter(|o| usable(o)).map(str::to_owned));
            match f.url.as_deref() {
                Some(u) if !inherits_origin(u) => {
                    out.push(u.to_owned());
                    return Some(out);
                }
                _ => {}
            }
            match &f.parent {
                Some(p) => id = p,
                // Only the tab's own main frame may end the walk with no origin (an opaque
                // top-level document); any other parentless frame is one the engine has not
                // placed yet, such as an out-of-process frame attached before its tree arrived.
                None if out.is_empty() && (f.session.is_some() || Some(id) != self.main_frame.as_deref()) => return None,
                None => return Some(out),
            }
        }
        None
    }

    pub fn is_unprepared(&self) -> bool {
        self.state != ArmState::Armed
    }

    pub fn session_for_frame(&self, frame_id: &str) -> Option<String> {
        self.frames.get(frame_id).and_then(|f| f.session.clone())
    }

    /// Scoped revision hash across `frame_id` and its ancestors up to the root; returns `None` if
    /// any frame in the chain is missing or excluded.
    pub fn frame_chain_rev(&self, frame_id: &str) -> Option<u64> {
        if self.access(frame_id) != Access::Frame {
            return None;
        }
        let mut acc = 1u64;
        let mut cur = Some(frame_id);
        let mut seen = HashSet::new();
        for _ in 0..64 {
            let Some(id) = cur else { break };
            if !seen.insert(id) {
                return None;
            }
            let f = self.frames.get(id)?;
            acc = acc.wrapping_mul(31).wrapping_add(f.rev);
            cur = f.parent.as_deref();
        }
        Some(acc)
    }

    /// Verifies that the main frame in `EngineCdpLedger` is prepared, non-excluded, and its tracked
    /// `(url, origin)` satisfies `input_document` (catching `about:blank`/`about:srcdoc` inheriting
    /// a `chrome-extension://` origin; READER-12 #444 Blocker #4).
    pub fn main_frame_input_ok(&self) -> bool {
        if self.state != ArmState::Armed || self.overflow {
            return false;
        }
        let Some(mf) = self.main_frame.as_deref() else {
            return !self.has_excluded();
        };
        if self.access(mf) != Access::Frame || self.extension_contexts.contains(mf) {
            return false;
        }
        self.frames
            .get(mf)
            .is_some_and(|f| input_document(f.url.as_deref().unwrap_or(""), &f.origin))
    }

    fn msg(&mut self, method: &str, params: Value, session: Option<&str>, track: Option<Internal>) -> String {
        self.next_internal = (self.next_internal + 1) % 500_000_000;
        let id = INTERNAL_ID_BASE + self.next_internal as i32;
        if let Some(t) = track {
            self.internal.insert(id, t);
        }
        let mut m = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        m.to_string()
    }

    /// Official's ancestor walk, bounded by the number of frames (`policy.ts:279-293`).
    pub fn access(&self, frame_id: &str) -> Access {
        if self.overflow {
            return Access::Unavailable;
        }
        let mut id = frame_id;
        for _ in 0..=self.frames.len() {
            if self.extension_contexts.contains(id) {
                return Access::Extension;
            }
            let Some(f) = self.frames.get(id) else { return Access::Unavailable };
            if f.extension {
                return Access::Extension;
            }
            if !f.url.as_deref().is_some_and(|u| input_document(u, &f.origin)) {
                return Access::Unavailable;
            }
            match &f.parent {
                None => return Access::Frame,
                Some(p) => id = p,
            }
        }
        Access::Unavailable
    }

    fn excluded(&self, frame_id: &str) -> bool {
        self.access(frame_id) == Access::Extension
    }

    fn session_root(&self, session: Option<&str>) -> Option<String> {
        match session {
            None => self.main_frame.clone(),
            Some(s) => self.web_sessions.get(s).map(|w| w.target.clone()),
        }
    }

    fn check_frame(&self, frame_id: &str, session: Option<&str>) -> Result<(), String> {
        if self.frames.get(frame_id).is_none_or(|f| f.session.as_deref() != session) && !self.excluded(frame_id) {
            return Err(UNAVAILABLE_FRAME.into());
        }
        match self.access(frame_id) {
            Access::Frame => Ok(()),
            Access::Extension => Err(EXTENSION_FRAME.into()),
            Access::Unavailable => Err(UNAVAILABLE_FRAME.into()),
        }
    }

    /// Verifies an OOPIF or frame target before `DOM.setFileInputFiles` (`UploadFiles`).
    pub fn check_upload_target(&self, session: Option<&str>, frame_id: Option<&str>) -> Result<(), String> {
        if let Some(sid) = session
            && !self.web_sessions.contains_key(sid)
        {
            return Err("UploadFiles sessionId is not an engine-verified web iframe session.".into());
        }
        let target_frame = frame_id.map(str::to_owned).or_else(|| self.session_root(session));
        if let Some(fid) = target_frame {
            self.check_frame(&fid, session)?;
        }
        Ok(())
    }

    fn post_check(&self, frame_id: &str) -> Result<(), String> {
        match self.access(frame_id) {
            Access::Frame => Ok(()),
            Access::Extension => Err(EXTENSION_FRAME.into()),
            Access::Unavailable => Err(UNAVAILABLE_FRAME.into()),
        }
    }

    /// Verifies that `session` is an engine-known, announced, non-extension web OOPIF session
    /// whose root frame and ancestor chain satisfy `Access::Frame` (fail-closed on unprepared /
    /// overflowed tabs, `chrome-extension://` targets, extension iframes, or unknown session IDs).
    /// Returns the verified web OOPIF root frame ID.
    pub fn verify_web_session(&self, session: &str) -> Result<String, String> {
        if self.state != ArmState::Armed {
            return Err(UNPREPARED.into());
        }
        if self.overflow {
            return Err(UNAVAILABLE_FRAME.into());
        }
        if self.extension_targets.contains_key(session) {
            return Err(EXTENSION_FRAME.into());
        }
        let Some(wt) = self.web_sessions.get(session) else {
            return Err(
                "Cross-session DevTools targeting requires an engine-verified non-extension web iframe session."
                    .into(),
            );
        };
        if !wt.announced {
            return Err(
                "Cross-session DevTools target has not committed a verified web origin yet.".into(),
            );
        }
        self.check_frame(&wt.target, Some(session))?;
        if self.frames.iter().any(|(id, f)| {
            f.session.as_deref() == Some(session)
                && (f.extension || self.extension_contexts.contains(id))
        }) {
            return Err(EXTENSION_FRAME.into());
        }
        Ok(wt.target.clone())
    }

    /// Verifies that the tab's root main frame (when known) is a verified non-extension web frame.
    pub fn verify_root_web_frame(&self) -> Result<String, String> {
        if self.state != ArmState::Armed {
            return Err(UNPREPARED.into());
        }
        if self.overflow {
            return Err(UNAVAILABLE_FRAME.into());
        }
        let Some(mf) = self.main_frame.as_deref() else {
            return Err(UNAVAILABLE_FRAME.into());
        };
        self.check_frame(mf, None)?;
        Ok(mf.to_owned())
    }

    /// Verifies one typed call. `frame_id` is the app's claim for a ref's frame; it must belong to
    /// the call's session. Without it, a node call names the session's own root frame.
    pub fn verify_typed_call(
        &mut self,
        method: &str,
        params: &mut Value,
        session: Option<&str>,
        frame_id: Option<&str>,
    ) -> Result<Dispatch, String> {
        self.app_attached = true;
        if self.state != ArmState::Armed {
            return Err(UNPREPARED.into());
        }
        if let Some(s) = session {
            self.verify_web_session(s)?;
        }
        let node_frame = || frame_id.map(str::to_owned).or_else(|| self.session_root(session));
        match method {
            "Target.setAutoAttach"
            | "Target.attachToTarget"
            | "Target.detachFromTarget"
            | "Target.setDiscoverTargets"
            | "Runtime.runIfWaitingForDebugger" => {
                Err(format!("DevTools method '{method}' is owned by the browser engine."))
            }
            "Page.enable" if session.is_none() => Ok(Dispatch::ReplayWebTargets {
                replay: self.ordered_web_targets(),
            }),
            "Page.createIsolatedWorld" => {
                let fid = params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(node_frame)
                    .ok_or(UNAVAILABLE_FRAME)?;
                self.check_frame(&fid, session)?;
                params["frameId"] = json!(fid);
                Ok(Dispatch::Send(Post::IsolatedWorld(fid)))
            }
            "Runtime.enable" => {
                self.runtime_requested = true;
                self.runtime_suppressed = false;
                let key = session.map(str::to_owned);
                if self.runtime_enabled.contains(&key) {
                    Ok(Dispatch::ReEnable)
                } else {
                    self.runtime_enabled.insert(key);
                    Ok(Dispatch::Send(Post::None))
                }
            }
            "DOM.enable" => {
                if let Some(fid) = node_frame() {
                    self.check_frame(&fid, session)?;
                    Ok(Dispatch::Send(Post::Frame(fid)))
                } else if session.is_none() && !self.has_excluded() {
                    Ok(Dispatch::Send(Post::None))
                } else {
                    Err(UNAVAILABLE_FRAME.into())
                }
            }
            "DOM.getDocument" => {
                let fid = node_frame().ok_or(UNAVAILABLE_FRAME)?;
                self.check_frame(&fid, session)?;
                Ok(Dispatch::Send(Post::Frame(fid)))
            }
            "Accessibility.getFullAXTree" => {
                let fid = params
                    .get("frameId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(node_frame)
                    .ok_or(UNAVAILABLE_FRAME)?;
                self.check_frame(&fid, session)?;
                params["frameId"] = json!(fid);
                Ok(Dispatch::Send(Post::Frame(fid)))
            }
            "DOM.getFrameOwner" => {
                let fid = params.get("frameId").and_then(Value::as_str).ok_or(UNAVAILABLE_FRAME)?;
                self.post_check(fid)?;
                Ok(Dispatch::Send(Post::None))
            }
            "DOM.resolveNode"
            | "DOM.describeNode"
            | "DOM.getBoxModel"
            | "DOM.getContentQuads"
            | "DOM.scrollIntoViewIfNeeded"
            | "DOM.focus"
            | "DOM.querySelector"
            | "DOM.querySelectorAll"
            | "Accessibility.getPartialAXTree" => {
                let fid = if let Some(oid) = params.get("objectId").and_then(Value::as_str) {
                    let Some((osid, ofid)) = self.objects.get(oid).cloned() else {
                        return Err("TypedCdpCall objectId was not produced by an engine-verified DOM.resolveNode.".into());
                    };
                    if osid.as_deref() != session {
                        return Err("TypedCdpCall objectId belongs to another session.".into());
                    }
                    if frame_id.is_some_and(|claimed| claimed != ofid) {
                        return Err(UNAVAILABLE_FRAME.into());
                    }
                    ofid
                } else {
                    node_frame().ok_or(UNAVAILABLE_FRAME)?
                };
                self.check_frame(&fid, session)?;
                Ok(Dispatch::Send(if method == "DOM.resolveNode" { Post::Resolve(fid) } else { Post::Frame(fid) }))
            }
            "Runtime.callFunctionOn" | "Runtime.releaseObject" => {
                let oid = params.get("objectId").and_then(Value::as_str).unwrap_or("");
                let Some((osid, fid)) = self.objects.get(oid).cloned() else {
                    return Err("TypedCdpCall objectId was not produced by an engine-verified DOM.resolveNode.".into());
                };
                if osid.as_deref() != session {
                    return Err("TypedCdpCall objectId belongs to another session.".into());
                }
                if method == "Runtime.releaseObject" {
                    self.objects.remove(oid);
                    return Ok(Dispatch::Send(Post::None));
                }
                let foreign = params["arguments"].as_array().is_some_and(|args| {
                    args.iter().filter_map(|a| a.get("objectId").and_then(Value::as_str)).any(|a| {
                        self.objects.get(a).is_none_or(|(s, f)| s.as_deref() != session || self.post_check(f).is_err())
                    })
                });
                if foreign {
                    return Err("TypedCdpCall argument objectId was not produced by an engine-verified DOM.resolveNode.".into());
                }
                self.post_check(&fid)?;
                Ok(Dispatch::Send(Post::Frame(fid)))
            }
            "Runtime.evaluate" => {
                let Some(cid) = params.get("contextId").and_then(Value::as_i64) else {
                    return Err("TypedCdpCall Runtime.evaluate requires a verified integer contextId.".into());
                };
                let key = (cid, session.map(str::to_owned));
                let Some(fid) = self
                    .contexts
                    .get(&key)
                    .or_else(|| self.isolated_contexts.get(&key))
                    .cloned()
                else {
                    return Err("TypedCdpCall contextId is not an engine-verified execution context.".into());
                };
                self.post_check(&fid)?;
                Ok(Dispatch::Send(Post::Frame(fid)))
            }
            "DOM.getNodeForLocation" => Ok(Dispatch::Send(Post::Hit)),
            "Page.getFrameTree" => Ok(Dispatch::Send(Post::Tree)),
            _ => Ok(Dispatch::Send(Post::None)),
        }
    }

    /// Checks a successful typed reply again and rewrites what the app may see.
    pub fn finish_typed(&mut self, post: &Post, session: Option<&str>, result: &mut Value) -> Result<(), String> {
        match post {
            Post::None => Ok(()),
            Post::Frame(fid) => self.post_check(fid),
            Post::IsolatedWorld(fid) => {
                self.post_check(fid)?;
                if let Some(cid) = result.get("executionContextId").and_then(Value::as_i64)
                    && cid > 0
                {
                    if self.isolated_contexts.len() >= MAX_ISOLATED_CONTEXTS {
                        self.isolated_contexts.clear();
                    }
                    self.isolated_contexts
                        .insert((cid, session.map(str::to_owned)), fid.clone());
                }
                Ok(())
            }
            Post::Resolve(fid) => {
                let oid = result.get("object").and_then(|o| o.get("objectId")).and_then(Value::as_str);
                if let Err(err) = self.post_check(fid) {
                    if let Some(oid) = oid {
                        let release = self.msg("Runtime.releaseObject", json!({ "objectId": oid }), session, None);
                        self.outbox.push(release);
                    }
                    return Err(err);
                }
                if let Some(oid) = oid {
                    if self.objects.len() >= MAX_OBJECTS
                        && let Some(old) = self.object_order.pop_front()
                    {
                        self.objects.remove(&old);
                    }
                    // Tagged with the frame of the context the object really lives in: a node id is
                    // the renderer's, so the resolved node can be in another same-process frame.
                    let tag = self.object_context_frame(oid, session).unwrap_or_else(|| fid.clone());
                    self.objects.insert(oid.to_owned(), (session.map(str::to_owned), tag));
                    self.object_order.push_back(oid.to_owned());
                }
                Ok(())
            }
            Post::Hit => match result.get("frameId").and_then(Value::as_str) {
                Some(fid) => self.post_check(fid),
                None => Err(UNAVAILABLE_FRAME.into()),
            },
            Post::Tree => {
                self.ingest_tree(result, session);
                if let Some(root) = result.get_mut("frameTree") {
                    self.prune(root);
                }
                Ok(())
            }
        }
    }

    fn prune(&self, tree: &mut Value) {
        if let Some(children) = tree.get_mut("childFrames").and_then(Value::as_array_mut) {
            children.retain(|c| {
                c.get("frame").and_then(|f| f.get("id")).and_then(Value::as_str).is_some_and(|id| !self.excluded(id))
            });
            for c in children {
                self.prune(c);
            }
        }
    }

    fn ingest_tree(&mut self, result: &Value, session: Option<&str>) {
        let Some(root) = result.get("frameTree") else { return };
        let all_excluded = session.is_some_and(|s| self.extension_targets.contains_key(s));
        let keep_parent = root
            .get("frame")
            .and_then(|f| f.get("id"))
            .and_then(Value::as_str)
            .and_then(|id| self.frames.get(id))
            .and_then(|f| f.parent.clone());
        self.frames.retain(|_, f| f.session.as_deref() != session);
        let mut stack = vec![(root, keep_parent)];
        while let Some((node, parent)) = stack.pop() {
            let Some(frame) = node.get("frame") else { continue };
            let Some(id) = frame.get("id").and_then(Value::as_str) else { continue };
            let parent = frame.get("parentId").and_then(Value::as_str).map(str::to_owned).or(parent);
            if session.is_none() && parent.is_none() {
                self.main_frame = Some(id.to_owned());
            }
            let url = frame.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()).map(str::to_owned);
            let origin = frame.get("securityOrigin").and_then(Value::as_str).unwrap_or("").to_owned();
            self.upsert(id, parent, session, url, origin, all_excluded);
            if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
                stack.extend(children.iter().map(|c| (c, Some(id.to_owned()))));
            }
        }
    }

    fn upsert(&mut self, id: &str, parent: Option<String>, session: Option<&str>, url: Option<String>, origin: String, force_ext: bool) {
        let extension = force_ext || url.as_deref().is_some_and(extension_origin) || extension_origin(&origin);
        if let Some(f) = self.frames.get_mut(id) {
            let mut changed = false;
            if parent.is_some() && f.parent != parent {
                f.parent = parent;
                changed = true;
            }
            if url.is_some() && (f.url != url || f.origin != origin) {
                f.url = url;
                f.origin = origin;
                changed = true;
            }
            let newly_ext = extension && !f.extension;
            f.extension |= extension;
            if changed || newly_ext {
                f.rev = f.rev.wrapping_add(1);
            }
            if newly_ext {
                self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            }
            return;
        }
        if self.frames.len() >= MAX_FRAMES {
            self.overflow = true;
            self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            return;
        }
        if extension {
            self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
        }
        self.frames.insert(
            id.to_owned(),
            Frame { parent, session: session.map(str::to_owned), url, origin, extension, rev: 1 },
        );
    }

    /// Moves a web OOPIF whose document became an extension's into `extension_targets` (out of
    /// every agent path, diagnostics disabled, while staying attached so nested iframes inside it
    /// are still auto-attached and excluded, matching `chromium.ts:1146-1157`).
    fn exclude_web_session(&mut self, sid: &str, obs: &mut Observed) {
        if let Some(w) = self.web_sessions.remove(sid) {
            self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            let runtime_was_on = self.runtime_enabled.remove(&Some(sid.to_owned()));
            self.drop_session_state(sid);
            if let Some(f) = self.frames.get_mut(&w.target) {
                f.extension = true;
            }
            self.extension_targets.insert(sid.to_owned(), w.target.clone());
            obs.excluded.push((w.target, w.announced.then(|| sid.to_owned())));
            if runtime_was_on {
                obs.send.push(self.msg("Runtime.disable", json!({}), Some(sid), None));
            }
            obs.send.push(self.msg("Page.disable", json!({}), Some(sid), None));
            let tree = Some(Internal::Tree { session: Some(sid.to_owned()) });
            obs.send.push(self.msg("Page.getFrameTree", json!({}), Some(sid), tree));
        }
    }

    fn announce_web_session(&mut self, sid: &str, url: &str, obs: &mut Observed) {
        if url.is_empty() || extension_origin(url) {
            return;
        }
        if let Some(w) = self.web_sessions.get_mut(sid) {
            if let Some(info) = w.attach.get_mut("targetInfo").and_then(Value::as_object_mut) {
                info.insert("url".into(), json!(url));
            }
            if !w.announced {
                w.announced = true;
                obs.announce.push((w.attach.clone(), w.parent_session.clone()));
            }
        }
    }

    fn drop_session_state(&mut self, sid: &str) {
        self.runtime_enabled.remove(&Some(sid.to_owned()));
        self.contexts.retain(|(_, s), _| s.as_deref() != Some(sid));
        self.isolated_contexts.retain(|(_, s), _| s.as_deref() != Some(sid));
        self.objects.retain(|_, (s, _)| s.as_deref() != Some(sid));
    }

    /// Updates the ledger from one event and returns what to send and whether to forward it. The
    /// resume of a paused child goes out here, before any filter, with no app round trip.
    pub fn observe_event(&mut self, method: &str, params: &Value, session: Option<&str>) -> Observed {
        let mut obs = Observed::default();
        let from_extension = session.is_some_and(|s| self.extension_targets.contains_key(s));
        let known = session.is_none_or(|s| self.web_sessions.get(s).is_some_and(|w| w.announced));
        match method {
            "Target.attachedToTarget" => {
                self.on_attached(params, session, &mut obs);
                return obs;
            }
            "Fetch.requestPaused" if session.is_some_and(|s| self.guarded_ext_frames.contains_key(s)) => {
                // Only `file:` requests match the guard's patterns: fail them, as the host does.
                if let Some(request) = params.get("requestId").and_then(Value::as_str) {
                    let fail = json!({ "requestId": request, "errorReason": "BlockedByClient" });
                    obs.send.push(self.msg("Fetch.failRequest", fail, session, None));
                }
                return obs;
            }
            "Target.detachedFromTarget" => {
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    self.guarded_ext_frames.remove(sid);
                    self.guard_waiters.remove(sid);
                    self.guard_waiters.values_mut().for_each(|waiting| waiting.retain(|w| w != sid));
                    if self.web_sessions.remove(sid).is_some_and(|w| w.announced) {
                        obs.forward = true;
                    }
                    if self.extension_targets.remove(sid).is_some() {
                        self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
                    }
                    self.frames.retain(|_, f| f.session.as_deref() != Some(sid));
                    self.drop_session_state(sid);
                }
                return obs;
            }
            "Target.targetInfoChanged" => {
                let info = &params["targetInfo"];
                let target = info.get("targetId").and_then(Value::as_str).unwrap_or("");
                let url = info.get("url").and_then(Value::as_str).unwrap_or("");
                let sid = self.web_sessions.iter().find(|(_, w)| w.target == target).map(|(s, _)| s.clone());
                if let Some(sid) = sid {
                    if extension_origin(url) {
                        self.exclude_web_session(&sid, &mut obs);
                    } else {
                        self.announce_web_session(&sid, url, &mut obs);
                        obs.forward = self.web_sessions.get(&sid).is_some_and(|w| w.announced);
                    }
                }
                return obs;
            }
            "Page.frameAttached" => {
                if let Some(id) = params.get("frameId").and_then(Value::as_str) {
                    let parent = params.get("parentFrameId").and_then(Value::as_str).map(str::to_owned);
                    self.upsert(id, parent, session, None, String::new(), from_extension);
                }
            }
            "Page.frameNavigated" => {
                if self.on_navigated(&params["frame"], session, from_extension, &mut obs) {
                    return obs;
                }
            }
            "Page.navigatedWithinDocument" => {
                if let (Some(id), Some(url)) = (params["frameId"].as_str(), params["url"].as_str())
                    && let Some(f) = self.frames.get_mut(id)
                {
                    let prev_origin = f.url.as_deref().and_then(crate::prompts::origin_of);
                    let next_origin = crate::prompts::origin_of(url);
                    let became_ext = extension_origin(url) && !f.extension;
                    let origin_changed = prev_origin != next_origin;
                    f.url = Some(url.to_owned());
                    if became_ext {
                        f.extension = true;
                        self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
                    }
                    if became_ext || origin_changed {
                        f.rev = f.rev.wrapping_add(1);
                    }
                }
            }
            "Page.frameDetached" => {
                if let Some(id) = params.get("frameId").and_then(Value::as_str) {
                    self.revision += 1;
                    // A swap moves the frame to another process; keep what is known (`chromium.ts:632-637`).
                    if params.get("reason").and_then(Value::as_str) != Some("swap") {
                        self.extension_contexts.remove(id);
                        if self.frames.get(id).is_some_and(|f| f.session.as_deref() == session) {
                            self.frames.remove(id);
                        }
                        self.contexts.retain(|_, f| f != id);
                        self.isolated_contexts.retain(|_, f| f != id);
                        self.context_origins.remove(id);
                    }
                }
            }
            "Runtime.executionContextCreated" => {
                self.on_context(&params["context"], session, from_extension, &mut obs);
                return obs;
            }
            "Runtime.executionContextDestroyed" => {
                if let Some(cid) = params.get("executionContextId").and_then(Value::as_i64) {
                    let key = (cid, session.map(str::to_owned));
                    self.contexts.remove(&key);
                    self.isolated_contexts.remove(&key);
                }
            }
            "Runtime.executionContextsCleared" => {
                self.contexts.retain(|(_, s), _| s.as_deref() != session);
                self.isolated_contexts.retain(|(_, s), _| s.as_deref() != session);
                self.objects.retain(|_, (s, _)| s.as_deref() != session);
            }
            "Runtime.consoleAPICalled" => {
                let cid = params.get("executionContextId").and_then(Value::as_i64);
                obs.forward = known && !from_extension && self.page_context(cid, session) && !extension_stack(&params["stackTrace"]);
                return obs;
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let cid = details.get("executionContextId").and_then(Value::as_i64);
                obs.forward = known
                    && !from_extension
                    && self.page_context(cid, session)
                    && !details.get("url").and_then(Value::as_str).is_some_and(extension_origin)
                    && !extension_stack(&details["stackTrace"]);
                return obs;
            }
            "Log.entryAdded" => {
                let entry = &params["entry"];
                obs.forward = known
                    && !from_extension
                    && !entry.get("url").and_then(Value::as_str).is_some_and(extension_origin)
                    && !extension_stack(&entry["stackTrace"]);
                return obs;
            }
            _ if method.starts_with("Network.") => {
                let urls = [
                    &params["request"]["url"],
                    &params["response"]["url"],
                    &params["redirectResponse"]["url"],
                    &params["documentURL"],
                    &params["initiator"]["url"],
                ];
                obs.forward = known
                    && !from_extension
                    && !urls.iter().any(|u| u.as_str().is_some_and(extension_origin))
                    && !extension_stack(&params["initiator"]["stack"]);
                return obs;
            }
            _ => {}
        }
        obs.forward = known && !from_extension;
        obs
    }

    fn page_context(&self, cid: Option<i64>, session: Option<&str>) -> bool {
        cid.and_then(|c| self.contexts.get(&(c, session.map(str::to_owned))))
            .is_some_and(|fid| !self.excluded(fid))
    }

    fn on_attached(&mut self, params: &Value, parent: Option<&str>, obs: &mut Observed) {
        let info = &params["targetInfo"];
        let Some(child) = params.get("sessionId").and_then(Value::as_str) else { return };
        let ty = info.get("type").and_then(Value::as_str).unwrap_or("");
        let target = info.get("targetId").and_then(Value::as_str).unwrap_or("").to_owned();
        let url = info.get("url").and_then(Value::as_str).unwrap_or("");
        if ty != "iframe" {
            // Extension workers/targets owned by `ExtensionHost` (`cdp.rs:766-768, 865-867`:
            // `extension_id_from_target_url(url)` + registered in `ExtensionHost`): detach only,
            // never resume. Web (`http(s)://`, `blob:https://`, `data:`), unowned component
            // workers, and non-owned target types (e.g. `worklet`) resume normally (`#695-F1`).
            let ext_owned_ty = matches!(
                ty,
                "worker" | "shared_worker" | "service_worker" | "page" | "other" | "background_page"
            );
            let ext_worker = ext_owned_ty
                && crate::extensions::manifest::extension_id_from_target_url(url)
                    .is_some_and(|id| self.registered_ext_ids.lock().unwrap().contains(id));
            let detach = self.msg("Target.detachFromTarget", json!({ "sessionId": child }), None, None);
            if ext_worker
                && ty == "worker"
                && let Some(frame_session) = parent
            {
                // A dedicated worker of an extension frame inside this tab: `ExtensionHost` is attached
                // to neither, so nobody else would ever resume it. A worker target has no `Fetch`
                // domain; its requests go through its frame, so the `file:` guard (the host's own,
                // `cdp.rs` `fetch_enable_cmd`) goes on the frame's session and the worker runs only
                // once that guard confirmed.
                match self.guarded_ext_frames.get(frame_session).copied() {
                    Some(true) => {
                        let worker = Some(Internal::Resume { session: child.to_owned(), worker: true });
                        let resume = self.msg("Runtime.runIfWaitingForDebugger", json!({}), Some(child), worker);
                        obs.send.extend([resume, detach]);
                    }
                    Some(false) => self.guard_waiters.entry(frame_session.to_owned()).or_default().push(child.to_owned()),
                    None => {
                        self.guarded_ext_frames.insert(frame_session.to_owned(), false);
                        self.guard_waiters.entry(frame_session.to_owned()).or_default().push(child.to_owned());
                        let guard = Some(Internal::Guard { session: frame_session.to_owned() });
                        obs.send.push(self.msg("Fetch.enable", file_guard_patterns(), Some(frame_session), guard));
                    }
                }
                return;
            }
            if ext_worker {
                obs.send.push(detach);
                return;
            }
            // A web worker opens no chooser and asks for no device: let it run and leave its session
            // (`child-targets.ts:22-29`). Its errors never matter.
            let worker = Some(Internal::Resume { session: child.to_owned(), worker: true });
            let resume = self.msg("Runtime.runIfWaitingForDebugger", json!({}), Some(child), worker);
            obs.send.extend([resume, detach]);
            return;
        }
        let parent_frame = info
            .get("parentFrameId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| self.session_root(parent));
        let extension = extension_origin(url)
            || parent.is_some_and(|p| self.extension_targets.contains_key(p))
            || parent_frame.as_deref().is_some_and(|p| self.excluded(p));
        let page_url = (!url.is_empty()).then(|| url.to_owned());
        self.frames.remove(&target);
        self.upsert(&target, parent_frame, Some(child), page_url, String::new(), extension);
        self.contexts.retain(|_, f| *f != target);
        self.isolated_contexts.retain(|_, f| *f != target);
        let prepare = Some(Internal::Prepare { session: Some(child.to_owned()) });
        obs.send.push(self.msg("Target.setAutoAttach", auto_attach(true), Some(child), prepare));
        if extension {
            // Stays attached and paused-free, out of every agent path (`chromium.ts:1146-1157`).
            // Fetch its frame tree too so same-process child frames under it are marked excluded.
            self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            self.extension_targets.insert(child.to_owned(), target.clone());
            let tree = Some(Internal::Tree { session: Some(child.to_owned()) });
            obs.send.push(self.msg("Page.getFrameTree", json!({}), Some(child), tree));
            obs.excluded.push((target, None));
        } else {
            let announced = !url.is_empty();
            self.web_sessions.insert(
                child.to_owned(),
                WebTarget { target, parent_session: parent.map(str::to_owned), attach: params.clone(), announced },
            );
            obs.send.push(self.msg("Page.enable", json!({}), Some(child), None));
            if self.runtime_requested && !self.runtime_suppressed {
                self.runtime_enabled.insert(Some(child.to_owned()));
                obs.send.push(self.msg("Runtime.enable", json!({}), Some(child), None));
            }
            let tree = Some(Internal::Tree { session: Some(child.to_owned()) });
            obs.send.push(self.msg("Page.getFrameTree", json!({}), Some(child), tree));
            obs.new_web_session = Some(child.to_owned());
            obs.forward = announced;
        }
        let resume = Some(Internal::Resume { session: child.to_owned(), worker: false });
        obs.send.push(self.msg("Runtime.runIfWaitingForDebugger", json!({}), Some(child), resume));
    }

    /// Returns `true` when the frame is excluded, so the event goes no further.
    fn on_navigated(&mut self, frame: &Value, session: Option<&str>, from_extension: bool, obs: &mut Observed) -> bool {
        let Some(id) = frame.get("id").and_then(Value::as_str) else { return false };
        let parent = frame.get("parentId").and_then(Value::as_str).map(str::to_owned);
        self.revision += 1;
        let url = frame.get("url").and_then(Value::as_str).filter(|u| !u.is_empty()).map(str::to_owned);
        if session.is_none() && parent.is_none() {
            // The main frame committed: a fresh document, so drop stale root-owned frames and
            // root-owned extension/isolated contexts; re-arm if needed, refetch tree if the first fetch failed.
            self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            self.extension_contexts.retain(|fid| self.frames.get(fid).is_some_and(|f| f.session.is_some()));
            self.isolated_contexts.retain(|(_, s), _| s.is_some());
            self.frames.retain(|_, f| f.session.is_some());
            self.overflow = false;
            self.main_frame = Some(id.to_owned());
            let promote_ext = self.state == ArmState::ExtensionDeferred
                && url.as_deref().is_some_and(|u| u != "about:blank" && !extension_origin(u));
            if self.state == ArmState::Unprepared || promote_ext {
                obs.send.extend(self.arm());
            } else if std::mem::take(&mut self.tree_retry) {
                let tree = Some(Internal::Tree { session: None });
                obs.send.push(self.msg("Page.getFrameTree", json!({}), None, tree));
            }
        }
        self.isolated_contexts.retain(|_, f| f != id);
        let origin = frame.get("securityOrigin").and_then(Value::as_str).unwrap_or("").to_owned();
        // A document with its own origin replaces the last one's context origin; a blank or
        // `srcdoc` document keeps it until its own context reports (`on_context`).
        if url.as_deref().is_some_and(|u| !inherits_origin(u)) {
            self.context_origins.remove(id);
        }
        let was_excluded = self.excluded(id);
        self.upsert(id, parent, session, url.clone(), origin, from_extension);
        if self.excluded(id) && !was_excluded {
            match session.filter(|s| self.web_sessions.get(*s).is_some_and(|w| w.target == id)) {
                Some(sid) => {
                    let sid = sid.to_owned();
                    self.exclude_web_session(&sid, obs);
                }
                None => obs.excluded.push((id.to_owned(), session.map(str::to_owned))),
            }
        } else if !self.excluded(id)
            && let Some(u) = url.as_deref()
            && let Some(sid) = session.filter(|s| self.web_sessions.get(*s).is_some_and(|w| w.target == id))
        {
            self.announce_web_session(sid, u, obs);
        }
        self.excluded(id)
    }

    fn on_context(&mut self, ctx: &Value, session: Option<&str>, from_extension: bool, obs: &mut Observed) {
        let aux = &ctx["auxData"];
        let (Some(cid), Some(fid)) = (ctx.get("id").and_then(Value::as_i64), aux.get("frameId").and_then(Value::as_str)) else {
            return;
        };
        if from_extension || aux.get("isDefault").and_then(Value::as_bool) != Some(true) {
            return;
        }
        if extension_origin(ctx.get("origin").and_then(Value::as_str).unwrap_or("")) {
            // A frame that becomes an extension's document is no target (`chromium.ts:1112-1126`).
            self.contexts.retain(|_, f| f != fid);
            self.isolated_contexts.retain(|_, f| f != fid);
            if self.extension_contexts.insert(fid.to_owned()) {
                self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
            }
            match self.web_sessions.iter().find(|(_, w)| w.target == fid).map(|(s, _)| s.clone()) {
                Some(sid) => self.exclude_web_session(&sid, obs),
                None => obs.excluded.push((fid.to_owned(), session.map(str::to_owned))),
            }
            return;
        }
        self.extension_contexts.remove(fid);
        self.contexts.insert((cid, session.map(str::to_owned)), fid.to_owned());
        // The document's own origin, which a blank frame's `Page` events may not carry yet.
        if self.context_origins.len() >= 2 * MAX_FRAMES {
            let frames = &self.frames;
            self.context_origins.retain(|id, _| frames.contains_key(id));
        }
        match ctx.get("origin").and_then(Value::as_str).filter(|o| !o.is_empty() && *o != "null" && !o.starts_with("://")) {
            Some(origin) => self.context_origins.insert(fid.to_owned(), origin.to_owned()),
            None => self.context_origins.remove(fid),
        };
        obs.forward = session.is_none_or(|s| self.web_sessions.get(s).is_some_and(|w| w.announced)) && !self.excluded(fid);
    }

    /// Handles the reply to an engine-sent message. Returns `None` when the id isn't the engine's.
    /// A worker's errors, and errors for a target that is already gone, never matter; any other
    /// failure to prepare a live target refuses typed calls until the main frame commits again.
    pub fn on_internal_reply(&mut self, id: i32, ok: bool, body: Option<&Value>) -> Option<Vec<String>> {
        if id < INTERNAL_ID_BASE {
            return None;
        }
        let Some(kind) = self.internal.remove(&id) else { return Some(Vec::new()) };
        let message = body
            .and_then(|b| b.get("message").or_else(|| b.get("error").and_then(|e| e.get("message"))))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let gone = ["no session", "session with given id not found", "no target", "target closed", "not attached"]
            .iter()
            .any(|m| message.contains(m));
        let live = |s: &Option<String>| {
            s.as_deref().is_none_or(|s| self.web_sessions.contains_key(s) || self.extension_targets.contains_key(s))
        };
        match kind {
            Internal::Tree { session } => {
                if ok && let Some(b) = body {
                    self.ingest_tree(b, session.as_deref());
                } else if session.is_none() {
                    self.tree_retry = true;
                }
                Some(Vec::new())
            }
            Internal::Guard { session } => {
                let waiting = self.guard_waiters.remove(&session).unwrap_or_default();
                // A guard that did not go on leaves its workers paused: none runs unguarded.
                if !ok {
                    self.guarded_ext_frames.remove(&session);
                    return Some(Vec::new());
                }
                let Some(confirmed) = self.guarded_ext_frames.get_mut(&session) else { return Some(Vec::new()) };
                *confirmed = true;
                let mut out = Vec::new();
                for child in waiting {
                    let worker = Some(Internal::Resume { session: child.clone(), worker: true });
                    out.push(self.msg("Runtime.runIfWaitingForDebugger", json!({}), Some(&child), worker));
                    out.push(self.msg("Target.detachFromTarget", json!({ "sessionId": child }), None, None));
                }
                Some(out)
            }
            Internal::Resume { worker: true, .. } => Some(Vec::new()),
            Internal::Resume { session, worker: false } if !ok && !gone && live(&Some(session.clone())) => Some(self.unprepare()),
            Internal::Prepare { session } if !ok && !gone && live(&session) => Some(self.unprepare()),
            _ => Some(Vec::new()),
        }
    }

    /// Disarms the tab (Chromium detaches the auto-attached sessions and releases their start
    /// throttles) and resumes every known child; re-armed on the next main-frame commit.
    fn unprepare(&mut self) -> Vec<String> {
        self.state = ArmState::Unprepared;
        self.exclusion_revision = self.exclusion_revision.wrapping_add(1);
        self.internal.clear();
        self.guarded_ext_frames.clear();
        self.guard_waiters.clear();
        self.isolated_contexts.clear();
        let sessions: Vec<String> = self.web_sessions.keys().chain(self.extension_targets.keys()).cloned().collect();
        let mut out: Vec<String> = sessions
            .iter()
            .map(|s| self.msg("Runtime.runIfWaitingForDebugger", json!({}), Some(s), None))
            .collect();
        out.push(self.msg("Target.setAutoAttach", auto_attach(false), None, None));
        self.runtime_enabled.retain(|s| s.is_none());
        self.objects.clear();
        self.object_order.clear();
        out
    }

    /// An internal `Runtime.disable` on `session`, sent before the app's own `Runtime.enable`.
    pub fn runtime_disable(&mut self, session: Option<&str>) -> String {
        self.runtime_enabled.remove(&session.map(str::to_owned));
        self.msg("Runtime.disable", json!({}), session, None)
    }

    /// Toggles `Runtime` domain suppression across root and attached web child sessions.
    /// Disabling `Runtime` during human takeover avoids CDP `Runtime.enable` leak detection
    /// on strict login flows (e.g. X.com / Cloudflare / Arkose).
    ///
    /// Stealth invariant: never sends `Runtime.disable` for sessions where `Runtime` was never
    /// enabled (avoiding unnecessary `Runtime.addBinding` teardown), and never eagerly sends
    /// `Runtime.enable` when unsuppressing unless a caller or bound gate explicitly requested it.
    pub fn set_runtime_suppressed(&mut self, suppressed: bool) -> Vec<String> {
        if self.runtime_suppressed == suppressed {
            return Vec::new();
        }
        self.runtime_suppressed = suppressed;
        if suppressed {
            let mut out = Vec::with_capacity(self.runtime_enabled.len());
            if self.runtime_enabled.remove(&None) {
                out.push(self.msg("Runtime.disable", json!({}), None, None));
            }
            let child_sids: Vec<String> = self
                .runtime_enabled
                .iter()
                .filter_map(|s| s.clone())
                .collect();
            for sid in child_sids {
                self.runtime_enabled.remove(&Some(sid.clone()));
                out.push(self.msg("Runtime.disable", json!({}), Some(&sid), None));
            }
            out
        } else {
            if !self.runtime_requested {
                return Vec::new();
            }
            let sessions: Vec<String> = self.web_sessions.keys().cloned().collect();
            let mut out = Vec::with_capacity(1 + sessions.len());
            if self.runtime_enabled.insert(None) {
                out.push(self.msg("Runtime.enable", json!({}), None, None));
            }
            for sid in sessions {
                if self.runtime_enabled.insert(Some(sid.clone())) {
                    out.push(self.msg("Runtime.enable", json!({}), Some(&sid), None));
                }
            }
            out
        }
    }

    /// Returns announced web OOPIFs ordered parents-before-children so nested clean OOPIFs attach
    /// under an already-known parent session in `TabFrameState`.
    fn ordered_web_targets(&self) -> Vec<(Value, Option<String>)> {
        let mut emitted: HashSet<&str> = HashSet::new();
        let mut out: Vec<(Value, Option<String>)> = Vec::with_capacity(self.web_sessions.len());
        loop {
            let before = out.len();
            for (sid, w) in &self.web_sessions {
                if !w.announced || emitted.contains(sid.as_str()) {
                    continue;
                }
                let parent_ready = w.parent_session.as_deref().is_none_or(|p| emitted.contains(p));
                if parent_ready {
                    emitted.insert(sid.as_str());
                    out.push((w.attach.clone(), w.parent_session.clone()));
                }
            }
            if out.len() == before {
                break;
            }
        }
        for (sid, w) in &self.web_sessions {
            if w.announced && emitted.insert(sid.as_str()) {
                out.push((w.attach.clone(), w.parent_session.clone()));
            }
        }
        out
    }
}

/// The `file:` guard `ExtensionHost` puts on its own extension targets (`cdp.rs`, `fetch_enable_cmd`).
fn file_guard_patterns() -> Value {
    json!({
        "patterns": [
            { "urlPattern": "file://*" },
            { "urlPattern": "blob:file://*" },
            { "urlPattern": "filesystem:file://*" }
        ]
    })
}

fn auto_attach(on: bool) -> Value {
    json!({
        "autoAttach": on,
        "waitForDebuggerOnStart": on,
        "flatten": true,
        "filter": [{ "type": "iframe", "exclude": false }, { "type": "worker", "exclude": false }, { "exclude": true }],
    })
}

/// Documents that run as the origin of the frame that created them (HTML "about:blank" and
/// `srcdoc` origin inheritance), plus a frame with nothing committed yet.
fn inherits_origin(url: &str) -> bool {
    let l = url.trim().to_ascii_lowercase();
    l.is_empty()
        || ["about:blank", "about:srcdoc"]
            .iter()
            .any(|p| l.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['?', '#'])))
}

/// Documents that may receive agent input (`policy.ts:216-222`), without `file://` (`#303` bans it).
pub(crate) fn input_document(url: &str, origin: &str) -> bool {
    if extension_origin(origin) || extension_origin(url) {
        return false;
    }
    let l = url.to_ascii_lowercase();
    ["http://", "https://", "oc-preview://", "data:", "blob:http://", "blob:https://", "blob:null/", "blob:oc-preview://"]
        .iter()
        .any(|p| l.starts_with(p))
        || ["about:blank", "about:srcdoc"]
            .iter()
            .any(|p| l.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['?', '#'])))
}

/// Direct or async caller attributed to an extension (`diagnostics-machine.ts:344-349`).
/// Walks `stack["parent"]` up to 64 hops, failing closed if a deeper/cyclic chain appears.
fn extension_stack(stack: &Value) -> bool {
    let mut cur = stack;
    for _ in 0..64 {
        if cur
            .get("callFrames")
            .and_then(Value::as_array)
            .is_some_and(|frames| frames.iter().any(|f| f.get("url").and_then(Value::as_str).is_some_and(extension_origin)))
        {
            return true;
        }
        let Some(parent) = cur.get("parent").filter(|p| p.is_object()) else {
            return false;
        };
        cur = parent;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn methods_of(msgs: &[String]) -> Vec<String> {
        msgs.iter()
            .map(|raw| {
                let v: Value = serde_json::from_str(raw).expect("valid cdp json");
                v["method"].as_str().expect("method string").to_owned()
            })
            .collect()
    }

    fn session_methods_of(msgs: &[String]) -> Vec<(Option<String>, String)> {
        msgs.iter()
            .map(|raw| {
                let v: Value = serde_json::from_str(raw).expect("valid cdp json");
                (
                    v.get("sessionId").and_then(Value::as_str).map(str::to_owned),
                    v["method"].as_str().expect("method string").to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn clean_web_tab_arm_omits_eager_runtime_enable_and_preserves_page_and_auto_attach() {
        let mut ledger = EngineCdpLedger::default();
        let msgs = ledger.arm();
        let methods = methods_of(&msgs);

        assert_eq!(
            methods,
            vec!["Target.setAutoAttach", "Page.enable", "Page.getFrameTree"]
        );
        assert!(
            !methods.iter().any(|m| m == "Runtime.enable"),
            "clean web tab arming must not eagerly send Runtime.enable"
        );
        assert!(!ledger.is_unprepared());
        assert!(!ledger.is_runtime_enabled(None));
        assert!(!ledger.is_runtime_requested());

        // Toggling human/agent suppression before Runtime is ever requested must send nothing.
        assert!(ledger.set_runtime_suppressed(true).is_empty());
        assert!(ledger.set_runtime_suppressed(false).is_empty());
        assert!(!ledger.is_runtime_enabled(None));
    }

    #[test]
    fn clean_web_oopif_attach_omits_eager_runtime_enable_while_preserving_tracking() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();

        // Commit clean root main frame.
        let nav = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://app.example.com/",
                    "securityOrigin": "https://app.example.com"
                }
            }),
            None,
        );
        assert!(nav.forward);
        assert!(ledger.main_frame_input_ok());
        assert!(matches!(ledger.access("main-1"), Access::Frame));

        // Attach a clean web OOPIF iframe.
        let obs = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-web-1",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-child-1",
                    "parentFrameId": "main-1",
                    "url": "https://widget.example.org/embed"
                }
            }),
            None,
        );
        let child_methods = methods_of(&obs.send);
        assert_eq!(
            child_methods,
            vec![
                "Target.setAutoAttach",
                "Page.enable",
                "Page.getFrameTree",
                "Runtime.runIfWaitingForDebugger",
            ]
        );
        assert!(!child_methods.iter().any(|m| m == "Runtime.enable"));
        assert_eq!(obs.new_web_session.as_deref(), Some("sid-web-1"));
        assert!(obs.forward);
        assert_eq!(ledger.web_session_ids(), vec!["sid-web-1".to_owned()]);
        assert!(!ledger.is_runtime_enabled(Some("sid-web-1")));
        assert!(matches!(ledger.access("frame-child-1"), Access::Frame));
    }

    #[test]
    fn explicit_runtime_enable_activates_lazily_and_re_enables_only_when_already_active() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();

        // First explicit Runtime.enable on root: dispatches directly (no redundant ReEnable).
        let mut params = json!({});
        let first = ledger
            .verify_typed_call("Runtime.enable", &mut params, None, None)
            .expect("first Runtime.enable allowed");
        assert!(matches!(first, Dispatch::Send(Post::None)));
        assert!(ledger.is_runtime_requested());
        assert!(ledger.is_runtime_enabled(None));

        // Second explicit Runtime.enable on root: triggers ReEnable so existing contexts replay.
        let second = ledger
            .verify_typed_call("Runtime.enable", &mut params, None, None)
            .expect("second Runtime.enable allowed");
        assert!(matches!(second, Dispatch::ReEnable));

        // Subsequent web OOPIFs inherit Runtime.enable once explicitly requested.
        let obs = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-web-2",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-child-2",
                    "url": "https://widget.example.org/a"
                }
            }),
            None,
        );
        let child_methods = methods_of(&obs.send);
        assert!(child_methods.iter().any(|m| m == "Runtime.enable"));
        assert!(ledger.is_runtime_enabled(Some("sid-web-2")));

        // Suppression disables only active sessions; unsuppression re-enables because requested.
        let suppressed = session_methods_of(&ledger.set_runtime_suppressed(true));
        assert!(suppressed.contains(&(None, "Runtime.disable".to_owned())));
        assert!(suppressed.contains(&(Some("sid-web-2".to_owned()), "Runtime.disable".to_owned())));
        assert!(!ledger.is_runtime_enabled(None));
        assert!(!ledger.is_runtime_enabled(Some("sid-web-2")));

        let restored = session_methods_of(&ledger.set_runtime_suppressed(false));
        assert!(restored.contains(&(None, "Runtime.enable".to_owned())));
        assert!(restored.contains(&(Some("sid-web-2".to_owned()), "Runtime.enable".to_owned())));
        assert!(ledger.is_runtime_enabled(None));
        assert!(ledger.is_runtime_enabled(Some("sid-web-2")));
    }

    #[test]
    fn extension_isolation_and_frame_authority_invariants_hold_without_runtime_enable() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();

        // Main frame commits clean web document.
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://shop.example.com/",
                    "securityOrigin": "https://shop.example.com"
                }
            }),
            None,
        );
        let excl_before = ledger.exclusion_revision;

        // Extension OOPIF attaches inside web page -> must be excluded immediately.
        let obs = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-ext-1",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-ext-1",
                    "parentFrameId": "main-1",
                    "url": "chrome-extension://abcdefghijklmnop/inject.html"
                }
            }),
            None,
        );
        assert!(obs.new_web_session.is_none());
        assert!(!obs.forward);
        assert!(ledger.has_excluded());
        assert!(ledger.exclusion_revision > excl_before);
        assert!(ledger.web_session_ids().is_empty());
        assert!(matches!(ledger.access("frame-ext-1"), Access::Extension));
        assert!(ledger.check_upload_target(Some("sid-ext-1"), Some("frame-ext-1")).is_err());

        // Page.getFrameTree pruning strips extension subframes without needing Runtime.enable.
        let mut tree_reply = json!({
            "frameTree": {
                "frame": {
                    "id": "main-1",
                    "url": "https://shop.example.com/",
                    "securityOrigin": "https://shop.example.com"
                },
                "childFrames": [
                    {
                        "frame": {
                            "id": "frame-ext-1",
                            "parentId": "main-1",
                            "url": "chrome-extension://abcdefghijklmnop/inject.html",
                            "securityOrigin": "chrome-extension://abcdefghijklmnop"
                        }
                    },
                    {
                        "frame": {
                            "id": "frame-ok-1",
                            "parentId": "main-1",
                            "url": "https://shop.example.com/sub",
                            "securityOrigin": "https://shop.example.com"
                        }
                    }
                ]
            }
        });
        ledger
            .finish_typed(&Post::Tree, None, &mut tree_reply)
            .expect("tree prune succeeds");
        let kept = tree_reply["frameTree"]["childFrames"]
            .as_array()
            .expect("childFrames array");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["frame"]["id"], "frame-ok-1");
    }

    #[test]
    fn session_unique_origin_is_authoritative_and_fails_closed_on_mixed_opaque_or_extension() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();

        // Empty before frame commit -> fail closed.
        assert_eq!(ledger.session_unique_origin(None), None);

        // Single clean root origin -> authoritative match.
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://docs.example.com/guide",
                    "securityOrigin": "https://docs.example.com"
                }
            }),
            None,
        );
        assert_eq!(
            ledger.session_unique_origin(None).as_deref(),
            Some("https://docs.example.com")
        );

        // Same-origin subframe in root session preserves unique origin.
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "sub-same",
                    "parentId": "main-1",
                    "url": "https://docs.example.com/embed",
                    "securityOrigin": "https://docs.example.com"
                }
            }),
            None,
        );
        assert_eq!(
            ledger.session_unique_origin(None).as_deref(),
            Some("https://docs.example.com")
        );

        // Sandboxed opaque ("null") subframe in same session -> fail closed!
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "sub-sandbox",
                    "parentId": "main-1",
                    "url": "about:srcdoc",
                    "securityOrigin": "null"
                }
            }),
            None,
        );
        assert_eq!(ledger.session_unique_origin(None), None);

        // Detaching sandboxed subframe restores single origin.
        let _ = ledger.observe_event(
            "Page.frameDetached",
            &json!({ "frameId": "sub-sandbox", "reason": "remove" }),
            None,
        );
        assert_eq!(
            ledger.session_unique_origin(None).as_deref(),
            Some("https://docs.example.com")
        );

        // Cross-origin same-process subframe -> fail closed!
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "sub-other",
                    "parentId": "main-1",
                    "url": "https://sub.docs.example.com/x",
                    "securityOrigin": "https://sub.docs.example.com"
                }
            }),
            None,
        );
        assert_eq!(ledger.session_unique_origin(None), None);

        // Gate fallback can lazily request Runtime.enable when needed.
        let gate_msg = ledger.enable_runtime_for_gate(None);
        assert!(gate_msg.is_some());
        assert!(ledger.is_runtime_enabled(None));
        assert!(ledger.enable_runtime_for_gate(None).is_none());
    }

    #[test]
    fn extension_tab_defers_auto_attach_and_promotes_cleanly_on_web_commit() {
        let mut ledger = EngineCdpLedger::default();
        let ext_arm = methods_of(&ledger.arm_extension_tab());
        assert_eq!(ext_arm, vec!["Page.enable", "Runtime.enable"]);
        assert!(ledger.is_unprepared());
        assert!(ledger.is_runtime_enabled(None));

        // Navigating to a web URL promotes to Armed without duplicating Runtime.enable.
        let obs = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-ext-promoted",
                    "url": "https://example.com/",
                    "securityOrigin": "https://example.com"
                }
            }),
            None,
        );
        let promoted = methods_of(&obs.send);
        assert_eq!(
            promoted,
            vec!["Target.setAutoAttach", "Page.enable", "Page.getFrameTree"]
        );
        assert!(!ledger.is_unprepared());
    }

    #[test]
    fn same_origin_navigated_within_document_preserves_frame_rev_while_extension_bumps_it() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://search.google.com/search-console?resource_id=sc-domain:example.com",
                    "securityOrigin": "https://search.google.com"
                }
            }),
            None,
        );
        let rev_before = ledger.frame_chain_rev("main-1").expect("main frame tracked");
        let excl_before = ledger.exclusion_revision;

        // Same-origin SPA pushState / hash change must NOT spuriously invalidate InputGuard.
        let _ = ledger.observe_event(
            "Page.navigatedWithinDocument",
            &json!({
                "frameId": "main-1",
                "url": "https://search.google.com/search-console/inspect?resource_id=sc-domain:example.com#url"
            }),
            None,
        );
        assert_eq!(ledger.frame_chain_rev("main-1"), Some(rev_before));
        assert_eq!(ledger.exclusion_revision, excl_before);

        // Transitioning to an extension URL must still bump both frame rev and exclusion_revision.
        let _ = ledger.observe_event(
            "Page.navigatedWithinDocument",
            &json!({
                "frameId": "main-1",
                "url": "chrome-extension://abcdefghijklmnop/page.html"
            }),
            None,
        );
        assert_ne!(ledger.frame_chain_rev("main-1"), Some(rev_before));
        assert!(ledger.exclusion_revision > excl_before);
        assert!(matches!(ledger.access("main-1"), Access::Extension));
    }

    #[test]
    fn verify_web_session_allows_announced_web_oopif_and_rejects_extension_or_unknown() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://app.example.com/",
                    "securityOrigin": "https://app.example.com"
                }
            }),
            None,
        );

        // Unknown session must fail closed.
        assert!(ledger.verify_web_session("sid-unknown").is_err());

        // Pre-commit empty-URL web OOPIF is unannounced -> fail closed until URL commits.
        let _ = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-pending",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-pending",
                    "parentFrameId": "main-1",
                    "url": ""
                }
            }),
            None,
        );
        assert!(ledger.verify_web_session("sid-pending").is_err());

        // Announced non-extension web OOPIF succeeds.
        let _ = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-web",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-web",
                    "parentFrameId": "main-1",
                    "url": "https://widget.example.org/panel"
                }
            }),
            None,
        );
        assert_eq!(
            ledger.verify_web_session("sid-web").as_deref(),
            Ok("frame-web")
        );

        // Extension OOPIF must fail closed even when attached.
        let _ = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-ext",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-ext",
                    "parentFrameId": "main-1",
                    "url": "chrome-extension://abcdefghijklmnop/frame.html"
                }
            }),
            None,
        );
        assert!(ledger.verify_web_session("sid-ext").is_err());

        // DOM.getDocument / Accessibility.getFullAXTree succeed on verified web OOPIF even while
        // a sibling extension OOPIF exists on the tab.
        let mut dom_params = json!({ "depth": 2 });
        assert!(
            ledger
                .verify_typed_call("DOM.getDocument", &mut dom_params, Some("sid-web"), None)
                .is_ok()
        );
        let mut ax_params = json!({});
        assert!(
            ledger
                .verify_typed_call("Accessibility.getFullAXTree", &mut ax_params, Some("sid-web"), None)
                .is_ok()
        );
        assert_eq!(ax_params["frameId"], "frame-web");
        assert!(
            ledger
                .verify_typed_call("DOM.getDocument", &mut dom_params, Some("sid-ext"), None)
                .is_err()
        );
    }

    #[test]
    fn isolated_world_typed_cdp_tracks_verified_context_and_rejects_extension_or_forged_ids() {
        let mut ledger = EngineCdpLedger::default();
        let _ = ledger.arm();
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://app.example.com/",
                    "securityOrigin": "https://app.example.com"
                }
            }),
            None,
        );
        let _ = ledger.observe_event(
            "Target.attachedToTarget",
            &json!({
                "sessionId": "sid-ext",
                "targetInfo": {
                    "type": "iframe",
                    "targetId": "frame-ext",
                    "parentFrameId": "main-1",
                    "url": "chrome-extension://abcdefghijklmnop/ui.html"
                }
            }),
            None,
        );

        // Creating an isolated world on an extension frame fails closed.
        let mut bad_create = json!({
            "frameId": "frame-ext",
            "worldName": "fabushi_observer",
            "grantUniveralAccess": false
        });
        assert!(
            ledger
                .verify_typed_call("Page.createIsolatedWorld", &mut bad_create, None, None)
                .is_err()
        );

        // Creating an isolated world on the clean web main frame succeeds and registers contextId.
        let mut create = json!({
            "frameId": "main-1",
            "worldName": "fabushi_observer",
            "grantUniveralAccess": false
        });
        let dispatch = ledger
            .verify_typed_call("Page.createIsolatedWorld", &mut create, None, None)
            .expect("createIsolatedWorld permitted on clean web frame");
        let post = match dispatch {
            Dispatch::Send(p) => p,
            _ => panic!("expected Dispatch::Send(Post::IsolatedWorld)"),
        };
        let mut reply = json!({ "executionContextId": 77 });
        ledger
            .finish_typed(&post, None, &mut reply)
            .expect("isolated world registered");

        // Verified isolated contextId works for Runtime.evaluate without eager Runtime.enable!
        assert!(!ledger.is_runtime_enabled(None));
        let mut eval_ok = json!({ "expression": "1+1", "contextId": 77, "returnByValue": true });
        assert!(
            ledger
                .verify_typed_call("Runtime.evaluate", &mut eval_ok, None, None)
                .is_ok()
        );

        // Forged/untracked contextId (e.g. extension content-script isolated world) fails closed!
        let mut eval_forged = json!({ "expression": "1+1", "contextId": 999, "returnByValue": true });
        assert!(
            ledger
                .verify_typed_call("Runtime.evaluate", &mut eval_forged, None, None)
                .is_err()
        );

        // Navigating the frame invalidates the old isolated world contextId.
        let _ = ledger.observe_event(
            "Page.frameNavigated",
            &json!({
                "frame": {
                    "id": "main-1",
                    "url": "https://app.example.com/next",
                    "securityOrigin": "https://app.example.com"
                }
            }),
            None,
        );
        assert!(
            ledger
                .verify_typed_call("Runtime.evaluate", &mut eval_ok, None, None)
                .is_err()
        );
    }
}
