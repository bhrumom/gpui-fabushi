//! Serialized per-tab `Input.*` guard for `HostMsg::TypedCdpCall`, `HostMsg::CdpCall`, and
//! `HostMsg::DropFiles`, matching official's `dispatchInput` (`packages/gui-plugins/src/browser/chromium.ts:2503-2584`,
//! `edacc868`) 1:1 on every pointer/drag/key event with Chromium scroll-offset + device-emulation
//! scale verification, scoped frame revisions, inherited-grant checks, and deadlock-free
//! crash/detach/timeout cleanup.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use cef::{Browser, BrowserHost, CefString, ImplBrowser, ImplBrowserHost, ImplFrame};
use serde_json::{Value, json};

use crate::cdp_ledger::CdpPending;
use crate::engine::{Surface, classify_surface};
use crate::frame_authority::{
    Access, EXTENSION_FRAME, EngineCdpLedger, Reach, UNAVAILABLE_FRAME, UNPREPARED, input_document,
};
use crate::output::Output;
use crate::permissions::{INHERITED_PERMISSION_MSG, PermissionTracker};
use crate::prompts::TabPrompts;
use crate::wire::{EngineMsg, TabSnapshot};

const MAX_QUEUED: usize = 64;
const MAX_FRAME_DEPTH: usize = 64;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CHANGED: &str = "Input target changed or could not be verified. Take a fresh snapshot and use the page outside extension UI.";
const COVERED: &str = "The user is answering a prompt over this page. Wait for them, or use another tab; no input was sent.";
const WHOLE_TAB: &str = "Agent browser tools cannot read or act on extension pages or tabs with extension frames.";
const UNSUPPORTED_INPUT: &str = "Unsupported Input DevTools method.";

pub(crate) struct InputCall {
    pub request_id: u64,
    pub method: String,
    pub params: Value,
    /// When `true` (e.g. `dragEnter`/`dragOver` inside `DropFiles`), success emits no `CdpResponse`,
    /// while failure immediately fails `request_id` and drops all queued calls sharing `group_id`.
    pub silent: bool,
    pub group_id: u64,
}

impl InputCall {
    pub(crate) fn single(request_id: u64, method: String, params: Value) -> Self {
        Self { request_id, method, params, silent: false, group_id: 0 }
    }
}

#[derive(Clone, Copy)]
struct ViewportMetrics {
    page_x: f64,
    page_y: f64,
    offset_x: f64,
    offset_y: f64,
}

impl ViewportMetrics {
    fn parse(val: &Value) -> Option<Self> {
        let vp = val.get("cssVisualViewport").or_else(|| val.get("cssLayoutViewport"))?;
        let page_x = vp.get("pageX").and_then(Value::as_f64).unwrap_or(0.0);
        let page_y = vp.get("pageY").and_then(Value::as_f64).unwrap_or(0.0);
        let offset_x = vp.get("offsetX").and_then(Value::as_f64).unwrap_or(0.0);
        let offset_y = vp.get("offsetY").and_then(Value::as_f64).unwrap_or(0.0);
        if page_x.is_finite() && page_y.is_finite() && offset_x.is_finite() && offset_y.is_finite() {
            Some(Self { page_x, page_y, offset_x, offset_y })
        } else {
            None
        }
    }

    fn matches(self, other: Self) -> bool {
        (self.page_x - other.page_x).abs() < 0.5
            && (self.page_y - other.page_y).abs() < 0.5
            && (self.offset_x - other.offset_x).abs() < 0.5
            && (self.offset_y - other.offset_y).abs() < 0.5
    }
}

enum Stage {
    Metrics1 {
        call: InputCall,
        start_excl_rev: u64,
        rx: f64,
        ry: f64,
        scale1: f64,
    },
    Hit1 {
        call: InputCall,
        start_excl_rev: u64,
        rx: f64,
        ry: f64,
        scale1: f64,
        vp1: ViewportMetrics,
        doc_x: i64,
        doc_y: i64,
    },
    Describe {
        call: InputCall,
        start_excl_rev: u64,
        start_frame_rev: u64,
        rx: f64,
        ry: f64,
        scale1: f64,
        vp1: ViewportMetrics,
        doc_x: i64,
        doc_y: i64,
        backend_id: i64,
        frame_id: String,
        session: Option<String>,
    },
    /// Batched second check (1 round trip): sends `Page.getLayoutMetrics` (`metrics2_id`) and
    /// `DOM.getNodeForLocation` (`hit2_id`) back-to-back and verifies scroll, emulation scale,
    /// node identity, and scoped revisions before dispatching (READER-12 #444 Blockers #1 & #2).
    Verify2 {
        call: InputCall,
        start_excl_rev: u64,
        start_frame_rev: u64,
        rx: f64,
        ry: f64,
        scale1: f64,
        vp1: ViewportMetrics,
        backend_id: i64,
        frame_id: String,
        metrics2_id: i32,
        hit2_id: i32,
        metrics2: Option<Result<ViewportMetrics, ()>>,
        hit2: Option<Result<(i64, String), ()>>,
    },
    Dispatched {
        request_id: u64,
        silent: bool,
        group_id: u64,
        focus_before_send: bool,
    },
}

impl Stage {
    fn request_id(&self) -> u64 {
        match self {
            Self::Metrics1 { call, .. }
            | Self::Hit1 { call, .. }
            | Self::Describe { call, .. }
            | Self::Verify2 { call, .. } => call.request_id,
            Self::Dispatched { request_id, .. } => *request_id,
        }
    }

    fn group_id(&self) -> u64 {
        match self {
            Self::Metrics1 { call, .. }
            | Self::Hit1 { call, .. }
            | Self::Describe { call, .. }
            | Self::Verify2 { call, .. } => call.group_id,
            Self::Dispatched { group_id, .. } => *group_id,
        }
    }

    fn is_probe(&self) -> bool {
        !matches!(self, Self::Dispatched { .. })
    }

    fn needs_focus(&self) -> bool {
        matches!(self, Self::Dispatched { focus_before_send: true, .. })
    }
}

struct ActiveOp {
    msg_ids: Vec<i32>,
    started_at: Instant,
    stage: Stage,
}

impl ActiveOp {
    fn matches_id(&self, msg_id: i32) -> bool {
        self.msg_ids.contains(&msg_id)
    }
}

struct QueuedBatch {
    messages: Vec<(i32, String)>,
    stage: Stage,
}

#[derive(Default)]
pub(crate) struct InputGuard {
    active: Option<ActiveOp>,
    pending_send: Option<QueuedBatch>,
    queue: VecDeque<InputCall>,
    next_group_id: u64,
}

impl InputGuard {
    pub(crate) fn is_busy(&self) -> bool {
        self.active.is_some() || self.pending_send.is_some() || !self.queue.is_empty()
    }

    pub(crate) fn alloc_group_id(&mut self) -> u64 {
        self.next_group_id = self.next_group_id.wrapping_add(1).max(1);
        self.next_group_id
    }

    pub(crate) fn enqueue(&mut self, call: InputCall) -> Result<(), &'static str> {
        if self.queue.len() >= MAX_QUEUED {
            return Err("Too many queued input commands on this tab.");
        }
        self.queue.push_back(call);
        Ok(())
    }

    /// Atomically enqueues a multi-step input group (e.g. `DropFiles`'s 3 drag events) or rejects
    /// all of them without leaving orphan steps queued (READER-12 Round-2 Should-Fix #4).
    pub(crate) fn enqueue_group(&mut self, calls: Vec<InputCall>) -> Result<(), &'static str> {
        if self.queue.len().saturating_add(calls.len()) > MAX_QUEUED {
            return Err("Too many queued input commands on this tab.");
        }
        self.queue.extend(calls);
        Ok(())
    }

    pub(crate) fn active_request_id(&self, msg_id: i32) -> Option<u64> {
        self.active.as_ref().filter(|op| op.matches_id(msg_id)).map(|op| op.stage.request_id())
    }

    /// Fails any active probe/dispatch matching `msg_id` (e.g. Guard 1b refusal or >16 MiB reply)
    /// and returns remaining `msg_id`s to evict from `cdp_id_map` plus whether `pump` should wake.
    pub(crate) fn abort_msg_id(
        &mut self,
        tab_id: u64,
        msg_id: i32,
        out_tx: &Output,
        reason: Option<&str>,
    ) -> (Vec<i32>, bool) {
        let Some(op) = self.active.as_ref() else {
            return (Vec::new(), false);
        };
        if !op.matches_id(msg_id) {
            return (Vec::new(), false);
        }
        let op = self.active.take().unwrap();
        let req_id = op.stage.request_id();
        let gid = op.stage.group_id();
        if let Some(msg) = reason {
            let _ = out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id: req_id,
                ok: false,
                result: json!({ "message": msg }),
            });
        }
        self.drop_group(gid);
        (op.msg_ids, !self.queue.is_empty())
    }

    /// Aborts an in-flight `Stage::Describe` targeting an OOPIF `session_id` that just detached
    /// (`Target.detachedFromTarget`, READER-12 #444 Blocker #5).
    pub(crate) fn abort_session(
        &mut self,
        tab_id: u64,
        detached_sid: &str,
        out_tx: &Output,
    ) -> (Vec<i32>, bool) {
        let hit = self.active.as_ref().is_some_and(|op| {
            matches!(&op.stage, Stage::Describe { session: Some(s), .. } if s == detached_sid)
        });
        if !hit {
            return (Vec::new(), false);
        }
        let op = self.active.take().unwrap();
        let req_id = op.stage.request_id();
        let gid = op.stage.group_id();
        let _ = out_tx.send(EngineMsg::CdpResponse {
            tab_id,
            request_id: req_id,
            ok: false,
            result: json!({ "message": CHANGED }),
        });
        self.drop_group(gid);
        (op.msg_ids, !self.queue.is_empty())
    }

    /// Fails all in-flight and queued calls (e.g. on renderer crash; READER-12 #444 Blocker #5).
    pub(crate) fn reset_all(&mut self, tab_id: u64, out_tx: &Output, reason: &str) {
        let mut failed_reqs = Vec::new();
        if let Some(op) = self.active.take() {
            failed_reqs.push(op.stage.request_id());
        }
        if let Some(pending) = self.pending_send.take() {
            failed_reqs.push(pending.stage.request_id());
        }
        while let Some(call) = self.queue.pop_front() {
            if !failed_reqs.contains(&call.request_id) {
                failed_reqs.push(call.request_id);
            }
        }
        for request_id in failed_reqs {
            let _ = out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": reason }),
            });
        }
    }

    fn drop_group(&mut self, group_id: u64) {
        if group_id != 0 {
            self.queue.retain(|c| c.group_id != group_id);
        }
    }

    /// Advances the active input guard on its CDP reply inside `TabCdpObserver` (NEVER sends to
    /// CEF directly; queues `pending_send` and returns `true` when [`pump`] should run).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_reply(
        &mut self,
        tab_id: u64,
        msg_id: i32,
        ok: bool,
        val: Value,
        browser: Option<&Browser>,
        is_popup: bool,
        isolated: bool,
        is_preview: bool,
        snap: &Mutex<TabSnapshot>,
        prompts: &TabPrompts,
        permissions: &crate::permissions::PermissionTracker,
        ledger: &Mutex<EngineCdpLedger>,
        emulation_scale: &AtomicU32,
        next_cdp_id: &AtomicI32,
        out_tx: &Output,
    ) -> bool {
        let Some(mut op) = self.active.take() else { return false };
        if !op.matches_id(msg_id) {
            self.active = Some(op);
            return false;
        }
        let fail = |guard: &mut Self, request_id: u64, group_id: u64, msg: &str| {
            let _ = out_tx.send(EngineMsg::CdpResponse {
                tab_id,
                request_id,
                ok: false,
                result: json!({ "message": msg }),
            });
            guard.drop_group(group_id);
        };
        match op.stage {
            Stage::Dispatched { request_id, silent, group_id, .. } => {
                if !ok {
                    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok: false, result: val });
                    self.drop_group(group_id);
                } else if !silent {
                    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok: true, result: val });
                }
                !self.queue.is_empty()
            }
            Stage::Metrics1 { call, start_excl_rev, rx, ry, scale1 } => {
                let Some(vp1) = ok.then(|| ViewportMetrics::parse(&val)).flatten() else {
                    fail(self, call.request_id, call.group_id, CHANGED);
                    return !self.queue.is_empty();
                };
                // Convert viewport CSS pixels to root-document CSS pixels, accounting for
                // Chromium's device-emulation scale (`chromium.ts:2494-2499`, READER-12 Blocker #2).
                let doc_x = (rx / scale1 + vp1.page_x).round() as i64;
                let doc_y = (ry / scale1 + vp1.page_y).round() as i64;
                let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let raw = json!({
                    "id": id,
                    "method": "DOM.getNodeForLocation",
                    "params": { "x": doc_x, "y": doc_y, "ignorePointerEventsNone": false },
                })
                .to_string();
                self.pending_send = Some(QueuedBatch {
                    messages: vec![(id, raw)],
                    stage: Stage::Hit1 { call, start_excl_rev, rx, ry, scale1, vp1, doc_x, doc_y },
                });
                true
            }
            Stage::Hit1 { call, start_excl_rev, rx, ry, scale1, vp1, doc_x, doc_y } => {
                let (Some(backend_id), Some(frame_id)) = (
                    ok.then(|| val.get("backendNodeId").and_then(Value::as_i64)).flatten(),
                    ok.then(|| val.get("frameId").and_then(Value::as_str).map(str::to_owned)).flatten(),
                ) else {
                    fail(self, call.request_id, call.group_id, CHANGED);
                    return !self.queue.is_empty();
                };
                let (access, session, start_frame_rev, granted) = {
                    let l = ledger.lock().unwrap();
                    let sid = l.session_for_frame(&frame_id);
                    let g = is_grant_gated(isolated, is_preview, prompts)
                        && (l.granted_origin(&Reach::WholeTab, &|o| permissions.has_inherited_default_grant(o)).is_some()
                            || l.granted_origin(&Reach::Frames(vec![frame_id.clone()]), &|o| permissions.has_inherited_default_grant(o)).is_some());
                    (l.access(&frame_id), sid, l.frame_chain_rev(&frame_id), g)
                };
                match access {
                    Access::Frame => {}
                    Access::Extension => {
                        fail(self, call.request_id, call.group_id, EXTENSION_FRAME);
                        return !self.queue.is_empty();
                    }
                    Access::Unavailable => {
                        fail(self, call.request_id, call.group_id, UNAVAILABLE_FRAME);
                        return !self.queue.is_empty();
                    }
                }
                if granted {
                    fail(self, call.request_id, call.group_id, INHERITED_PERMISSION_MSG);
                    return !self.queue.is_empty();
                }
                let Some(start_frame_rev) = start_frame_rev else {
                    fail(self, call.request_id, call.group_id, UNAVAILABLE_FRAME);
                    return !self.queue.is_empty();
                };
                let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let mut req = json!({ "id": id, "method": "DOM.describeNode", "params": { "backendNodeId": backend_id } });
                if let Some(ref sid) = session {
                    req["sessionId"] = Value::String(sid.clone());
                }
                self.pending_send = Some(QueuedBatch {
                    messages: vec![(id, req.to_string())],
                    stage: Stage::Describe {
                        call,
                        start_excl_rev,
                        start_frame_rev,
                        rx,
                        ry,
                        scale1,
                        vp1,
                        doc_x,
                        doc_y,
                        backend_id,
                        frame_id,
                        session,
                    },
                });
                true
            }
            Stage::Describe {
                call,
                start_excl_rev,
                start_frame_rev,
                rx,
                ry,
                scale1,
                vp1,
                doc_x,
                doc_y,
                backend_id,
                frame_id,
                ..
            } => {
                let name = val.get("node").and_then(|n| n.get("nodeName")).and_then(Value::as_str).unwrap_or("");
                let (has_ext_risk, frame_access) = {
                    let l = ledger.lock().unwrap();
                    (l.has_excluded() || prompts.has_any_pending_ext_subframe(), l.access(&frame_id))
                };
                if !ok
                    || (is_frame_owner(name)
                        && !allow_frame_owner_in_describe(name, has_ext_risk, frame_access))
                {
                    fail(self, call.request_id, call.group_id, CHANGED);
                    return !self.queue.is_empty();
                }
                // Batch `Page.getLayoutMetrics` + `DOM.getNodeForLocation` in a single round trip
                // so scroll shifts between `Metrics1` and `Hit2` are caught at zero extra RT cost.
                let metrics2_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let hit2_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let raw_metrics = json!({ "id": metrics2_id, "method": "Page.getLayoutMetrics", "params": {} }).to_string();
                let raw_hit = json!({
                    "id": hit2_id,
                    "method": "DOM.getNodeForLocation",
                    "params": { "x": doc_x, "y": doc_y, "ignorePointerEventsNone": false },
                })
                .to_string();
                self.pending_send = Some(QueuedBatch {
                    messages: vec![(metrics2_id, raw_metrics), (hit2_id, raw_hit)],
                    stage: Stage::Verify2 {
                        call,
                        start_excl_rev,
                        start_frame_rev,
                        rx,
                        ry,
                        scale1,
                        vp1,
                        backend_id,
                        frame_id,
                        metrics2_id,
                        hit2_id,
                        metrics2: None,
                        hit2: None,
                    },
                });
                true
            }
            Stage::Verify2 {
                mut call,
                start_excl_rev,
                start_frame_rev,
                rx,
                ry,
                scale1,
                vp1,
                backend_id,
                frame_id,
                metrics2_id,
                hit2_id,
                mut metrics2,
                mut hit2,
            } => {
                if msg_id == metrics2_id {
                    metrics2 = Some(ok.then(|| ViewportMetrics::parse(&val)).flatten().ok_or(()));
                } else if msg_id == hit2_id {
                    let parsed = ok
                        .then(|| {
                            Some((
                                val.get("backendNodeId")?.as_i64()?,
                                val.get("frameId")?.as_str()?.to_owned(),
                            ))
                        })
                        .flatten();
                    hit2 = Some(parsed.ok_or(()));
                }
                if metrics2.is_none() || hit2.is_none() {
                    op.msg_ids.retain(|&id| id != msg_id);
                    op.stage = Stage::Verify2 {
                        call,
                        start_excl_rev,
                        start_frame_rev,
                        rx,
                        ry,
                        scale1,
                        vp1,
                        backend_id,
                        frame_id,
                        metrics2_id,
                        hit2_id,
                        metrics2,
                        hit2,
                    };
                    self.active = Some(op);
                    return false;
                }
                let m2 = metrics2.unwrap();
                let h2 = hit2.unwrap();
                if prompts.is_covered() {
                    fail(self, call.request_id, call.group_id, COVERED);
                    return !self.queue.is_empty();
                }
                let (ledger_ok, granted, has_ext_risk) = {
                    let l = ledger.lock().unwrap();
                    let ok = !l.is_unprepared()
                        && l.exclusion_revision == start_excl_rev
                        && l.frame_chain_rev(&frame_id) == Some(start_frame_rev)
                        && l.access(&frame_id) == Access::Frame
                        && l.main_frame_input_ok();
                    let g = is_grant_gated(isolated, is_preview, prompts)
                        && (l.granted_origin(&Reach::WholeTab, &|o| permissions.has_inherited_default_grant(o)).is_some()
                            || l.granted_origin(&Reach::Frames(vec![frame_id.clone()]), &|o| permissions.has_inherited_default_grant(o)).is_some());
                    let ext_risk = l.has_excluded() || prompts.has_any_pending_ext_subframe();
                    (ok, g, ext_risk)
                };
                let scale2 = read_emulation_scale(emulation_scale);
                let motion_and_hit_ok = verify2_motion_and_hit_ok_with_ext_risk(
                    &call.method,
                    &call.params,
                    vp1,
                    m2,
                    scale1,
                    scale2,
                    backend_id,
                    &frame_id,
                    h2,
                    has_ext_risk,
                );
                if granted {
                    fail(self, call.request_id, call.group_id, INHERITED_PERMISSION_MSG);
                    return !self.queue.is_empty();
                }
                let surface_ok = classify_surface(browser, is_popup, snap, prompts, ledger) != Surface::WholeTab;
                let main_ok = browser_main_input_ok(browser, ledger);
                if !motion_and_hit_ok || !ledger_ok || !surface_ok || !main_ok {
                    fail(self, call.request_id, call.group_id, CHANGED);
                    return !self.queue.is_empty();
                }
                set_rounded_coords(&mut call.params, rx, ry);
                if is_mouse_click(&call.method, &call.params) {
                    prompts.agent_mouse_click_input();
                } else {
                    prompts.agent_input();
                }
                let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let raw = json!({ "id": id, "method": call.method, "params": call.params }).to_string();
                self.pending_send = Some(QueuedBatch {
                    messages: vec![(id, raw)],
                    stage: Stage::Dispatched {
                        request_id: call.request_id,
                        silent: call.silent,
                        group_id: call.group_id,
                        focus_before_send: true,
                    },
                });
                true
            }
        }
    }
}

/// Flushes a queued probe/dispatch batch, enforces probe timeout, or starts the next queued
/// `Input.*` call outside any CEF DevTools observer callback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pump(
    tab_id: u64,
    guard: &Mutex<InputGuard>,
    browser: &Browser,
    host: &BrowserHost,
    is_popup: bool,
    isolated: bool,
    is_preview: bool,
    snap: &Mutex<TabSnapshot>,
    prompts: &TabPrompts,
    permissions: &PermissionTracker,
    ledger: &Mutex<EngineCdpLedger>,
    emulation_scale: &AtomicU32,
    cdp_id_map: &Mutex<HashMap<i32, CdpPending>>,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    loop {
        let next = {
            let mut g = guard.lock().unwrap();
            const DISPATCH_TIMEOUT: Duration = Duration::from_secs(10);
            if let Some(ref op) = g.active
                && ((op.stage.is_probe() && op.started_at.elapsed() >= PROBE_TIMEOUT)
                    || (!op.stage.is_probe() && op.started_at.elapsed() >= DISPATCH_TIMEOUT))
            {
                let was_probe = op.stage.is_probe();
                let timed_out = g.active.take().unwrap();
                let req_id = timed_out.stage.request_id();
                let gid = timed_out.stage.group_id();
                g.drop_group(gid);
                drop(g);
                {
                    let mut map = cdp_id_map.lock().unwrap();
                    for mid in timed_out.msg_ids {
                        map.remove(&mid);
                    }
                }
                let _ = out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id: req_id,
                    ok: false,
                    result: json!({
                        "message": if was_probe {
                            CHANGED
                        } else {
                            "Input dispatch timed out: renderer appears unresponsive."
                        }
                    }),
                });
                continue;
            }
            if let Some(batch) = g.pending_send.take() {
                let msg_ids: Vec<i32> = batch.messages.iter().map(|(id, _)| *id).collect();
                let req_id = batch.stage.request_id();
                let gid = batch.stage.group_id();
                let focus_before_send = batch.stage.needs_focus();
                g.active = Some(ActiveOp { msg_ids, started_at: Instant::now(), stage: batch.stage });
                Some((req_id, gid, focus_before_send, batch.messages))
            } else if g.active.is_some() {
                return;
            } else {
                let Some(mut call) = g.queue.pop_front() else { return };
                match prepare_call(
                    &mut call,
                    browser,
                    is_popup,
                    isolated,
                    is_preview,
                    snap,
                    prompts,
                    permissions,
                    ledger,
                    emulation_scale,
                    next_cdp_id,
                ) {
                    Ok(batch) => {
                        let msg_ids: Vec<i32> = batch.messages.iter().map(|(id, _)| *id).collect();
                        let req_id = batch.stage.request_id();
                        let gid = batch.stage.group_id();
                        let focus_before_send = batch.stage.needs_focus();
                        g.active = Some(ActiveOp { msg_ids, started_at: Instant::now(), stage: batch.stage });
                        Some((req_id, gid, focus_before_send, batch.messages))
                    }
                    Err(msg) => {
                        let req_id = call.request_id;
                        let gid = call.group_id;
                        g.drop_group(gid);
                        drop(g);
                        let _ = out_tx.send(EngineMsg::CdpResponse {
                            tab_id,
                            request_id: req_id,
                            ok: false,
                            result: json!({ "message": msg }),
                        });
                        continue;
                    }
                }
            }
        };
        if let Some((request_id, group_id, focus_before_send, messages)) = next {
            // Windowless CEF OSR has no native host window focus; Blink's `FocusController`
            // remains blurred (`document.hasFocus() == false`) unless `set_focus(1)` has been
            // asserted on the `CefBrowserHost`. Ensure OSR focus immediately before dispatching
            // verified bot mouse/key/text input so focus-gated controls (e.g. Google Wiz/Material
            // comboboxes) process Enter and keyboard events reliably.
            if focus_before_send {
                host.set_focus(1);
            }
            {
                let mut map = cdp_id_map.lock().unwrap();
                for (mid, _) in &messages {
                    map.insert(*mid, CdpPending::InputGuard);
                }
            }
            let mut send_failed = false;
            for (_, raw) in &messages {
                if host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
                    send_failed = true;
                    break;
                }
            }
            if send_failed {
                {
                    let mut map = cdp_id_map.lock().unwrap();
                    for (mid, _) in &messages {
                        map.remove(mid);
                    }
                }
                {
                    let mut g = guard.lock().unwrap();
                    g.active = None;
                    g.drop_group(group_id);
                }
                let _ = out_tx.send(EngineMsg::CdpResponse {
                    tab_id,
                    request_id,
                    ok: false,
                    result: json!({ "message": "send_dev_tools_message rejected" }),
                });
                continue;
            }
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_call(
    call: &mut InputCall,
    browser: &Browser,
    is_popup: bool,
    isolated: bool,
    is_preview: bool,
    snap: &Mutex<TabSnapshot>,
    prompts: &TabPrompts,
    permissions: &PermissionTracker,
    ledger: &Mutex<EngineCdpLedger>,
    emulation_scale: &AtomicU32,
    next_cdp_id: &AtomicI32,
) -> Result<QueuedBatch, &'static str> {
    if prompts.is_covered() {
        return Err(COVERED);
    }
    if classify_surface(Some(browser), is_popup, snap, prompts, ledger) == Surface::WholeTab {
        return Err(WHOLE_TAB);
    }
    let (unprepared, start_excl_rev, whole_tab_granted, has_excluded) = {
        let l = ledger.lock().unwrap();
        let g = is_grant_gated(isolated, is_preview, prompts)
            && l.granted_origin(&Reach::WholeTab, &|o| permissions.has_inherited_default_grant(o)).is_some();
        (l.is_unprepared(), l.exclusion_revision, g, l.has_excluded())
    };
    if whole_tab_granted {
        return Err(INHERITED_PERMISSION_MSG);
    }
    if unprepared {
        return Err(UNPREPARED);
    }
    if !browser_main_input_ok(Some(browser), ledger) {
        return Err(CHANGED);
    }
    match call.method.as_str() {
        "Input.dispatchMouseEvent" | "Input.dispatchDragEvent" => {
            let (Some(x), Some(y)) = (
                call.params.get("x").and_then(Value::as_f64).filter(|v| v.is_finite()),
                call.params.get("y").and_then(Value::as_f64).filter(|v| v.is_finite()),
            ) else {
                return Err(CHANGED);
            };
            let (rx, ry) = (x.round(), y.round());
            // Never strand a mouse button stuck down when `mousedown` mutated layout/DOM on a
            // clean web tab, and avoid 4 unnecessary CDP probes on `mouseMoved` when zero
            // extension subframes exist (WholeTab/covered/grants/main-frame already verified above).
            // When any extension subframe exists or is pending, still run the full 4-RT probe.
            let has_ext_risk = has_excluded || prompts.has_any_pending_ext_subframe();
            if !has_ext_risk
                && (is_mouse_release(&call.method, &call.params)
                    || is_mouse_move(&call.method, &call.params))
            {
                set_rounded_coords(&mut call.params, rx, ry);
                if is_mouse_click(&call.method, &call.params) {
                    prompts.agent_mouse_click_input();
                } else {
                    prompts.agent_input();
                }
                let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
                let raw = json!({ "id": id, "method": call.method, "params": call.params }).to_string();
                return Ok(QueuedBatch {
                    messages: vec![(id, raw)],
                    stage: Stage::Dispatched {
                        request_id: call.request_id,
                        silent: call.silent,
                        group_id: call.group_id,
                        focus_before_send: true,
                    },
                });
            }
            let scale1 = read_emulation_scale(emulation_scale);
            let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let raw = json!({ "id": id, "method": "Page.getLayoutMetrics", "params": {} }).to_string();
            let owned = InputCall {
                request_id: call.request_id,
                method: std::mem::take(&mut call.method),
                params: call.params.take(),
                silent: call.silent,
                group_id: call.group_id,
            };
            Ok(QueuedBatch {
                messages: vec![(id, raw)],
                stage: Stage::Metrics1 { call: owned, start_excl_rev, rx, ry, scale1 },
            })
        }
        "Input.dispatchKeyEvent" | "Input.insertText" => {
            check_focused_frame(browser, ledger, prompts)?;
            if is_activating_key(&call.method, &call.params) {
                prompts.agent_mouse_click_input();
            } else {
                prompts.agent_input();
            }
            let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let raw = json!({ "id": id, "method": call.method, "params": call.params }).to_string();
            Ok(QueuedBatch {
                messages: vec![(id, raw)],
                stage: Stage::Dispatched {
                    request_id: call.request_id,
                    silent: call.silent,
                    group_id: call.group_id,
                    focus_before_send: true,
                },
            })
        }
        "Input.setInterceptDrags" => {
            let id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
            let raw = json!({ "id": id, "method": call.method, "params": call.params }).to_string();
            Ok(QueuedBatch {
                messages: vec![(id, raw)],
                stage: Stage::Dispatched {
                    request_id: call.request_id,
                    silent: call.silent,
                    group_id: call.group_id,
                    focus_before_send: false,
                },
            })
        }
        _ => Err(UNSUPPORTED_INPUT),
    }
}

fn is_activating_key(method: &str, params: &Value) -> bool {
    if method != "Input.dispatchKeyEvent" {
        return false;
    }
    let ev_type = params.get("type").and_then(Value::as_str).unwrap_or("");
    if !matches!(ev_type, "keyDown" | "rawKeyDown" | "keyUp" | "char") {
        return false;
    }
    if let Some(vk) = params.get("windowsVirtualKeyCode").and_then(Value::as_i64)
        && matches!(vk, 13 | 32)
    {
        return true;
    }
    matches!(
        params.get("key").and_then(Value::as_str),
        Some("Enter" | "Return" | " " | "Space" | "Spacebar")
    ) || matches!(
        params.get("code").and_then(Value::as_str),
        Some("Enter" | "NumpadEnter" | "Space")
    )
}

fn is_mouse_release(method: &str, params: &Value) -> bool {
    method == "Input.dispatchMouseEvent"
        && params.get("type").and_then(Value::as_str) == Some("mouseReleased")
}

fn is_mouse_press(method: &str, params: &Value) -> bool {
    method == "Input.dispatchMouseEvent"
        && params.get("type").and_then(Value::as_str) == Some("mousePressed")
}

fn is_mouse_click(method: &str, params: &Value) -> bool {
    is_mouse_press(method, params) || is_mouse_release(method, params)
}

fn is_mouse_move(method: &str, params: &Value) -> bool {
    method == "Input.dispatchMouseEvent"
        && params.get("type").and_then(Value::as_str) == Some("mouseMoved")
}

fn is_mouse_wheel(method: &str, params: &Value) -> bool {
    method == "Input.dispatchMouseEvent"
        && params.get("type").and_then(Value::as_str) == Some("mouseWheel")
}

/// On clean web tabs (zero extension subframes excluded or pending), allow dispatching pointer
/// input into a verified non-extension web `<iframe>` (`Access::Frame`) instead of refusing
/// `IFRAME` as a frame owner; keep strict refusal whenever any extension subframe risk exists
/// or for non-iframe embedded plugins (`OBJECT`/`EMBED`/`FENCEDFRAME`/`PORTAL`).
fn allow_frame_owner_in_describe(name: &str, has_ext_risk: bool, frame_access: Access) -> bool {
    !has_ext_risk && frame_access == Access::Frame && name.eq_ignore_ascii_case("iframe")
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn verify2_motion_and_hit_ok(
    method: &str,
    params: &Value,
    vp1: ViewportMetrics,
    m2: Result<ViewportMetrics, ()>,
    scale1: f64,
    scale2: f64,
    backend_id: i64,
    frame_id: &str,
    h2: Result<(i64, String), ()>,
) -> bool {
    verify2_motion_and_hit_ok_with_ext_risk(
        method, params, vp1, m2, scale1, scale2, backend_id, frame_id, h2, true,
    )
}

#[allow(clippy::too_many_arguments)]
fn verify2_motion_and_hit_ok_with_ext_risk(
    method: &str,
    params: &Value,
    vp1: ViewportMetrics,
    m2: Result<ViewportMetrics, ()>,
    scale1: f64,
    scale2: f64,
    backend_id: i64,
    frame_id: &str,
    h2: Result<(i64, String), ()>,
    has_ext_risk: bool,
) -> bool {
    let scale_ok = (scale2 - scale1).abs() < 1e-4;
    if is_mouse_wheel(method, params) {
        // Active smooth scrolling legitimately shifts viewport scroll offset and the DOM node under
        // the cursor between probe 1 and probe 2; verify scale and that the same clean frame still
        // receives the wheel event.
        return m2.is_ok()
            && scale_ok
            && h2.is_ok_and(|(_, f2)| f2 == frame_id);
    }
    let scroll_ok = m2.is_ok_and(|vp2| vp1.matches(vp2)) && scale_ok;
    // On clean web tabs (zero extension risk), tolerate benign same-frame `:hover`/Material-ripple
    // DOM swaps between Hit1 and Verify2 on `mousePressed`, while still enforcing identical frame
    // and scroll stability. Whenever ANY extension subframe risk exists, keep exact node equality.
    let hit2_ok = if !has_ext_risk && is_mouse_press(method, params) {
        h2.is_ok_and(|(_, f2)| f2 == frame_id)
    } else {
        h2.is_ok_and(|(b2, f2)| b2 == backend_id && f2 == frame_id)
    };
    scroll_ok && hit2_ok
}

fn is_grant_gated(isolated: bool, is_preview: bool, prompts: &TabPrompts) -> bool {
    !isolated && !is_preview && prompts.agent_driven.load(Ordering::Acquire)
}

fn read_emulation_scale(scale: &AtomicU32) -> f64 {
    let s = f64::from(f32::from_bits(scale.load(Ordering::Acquire)));
    if s.is_finite() && s >= 0.25 && s <= 4.0 { s } else { 1.0 }
}

fn browser_main_input_ok(browser: Option<&Browser>, ledger: &Mutex<EngineCdpLedger>) -> bool {
    let Some(frame) = browser.and_then(|b| b.main_frame()) else { return false };
    let url = CefString::from(&frame.url()).to_string();
    input_document(&url, "") && ledger.lock().unwrap().main_frame_input_ok()
}

/// Returns `true` for URLs whose security origin is inherited from a creator/parent rather than
/// carried in the URL string itself (including query/fragment forms like `about:blank#x` or
/// `about:srcdoc?q`, plus `javascript:`, `data:`, and `blob:null/`; READER-12 Round-2 Blocker #2).
fn is_ambiguous_focused_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    for prefix in ["about:blank", "about:srcdoc"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with('?') || rest.starts_with('#'))
        {
            return true;
        }
    }
    lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("blob:null/")
}

/// Whether `check_focused_frame` may fall back to `browser.main_frame()` when CEF OSR reports
/// `browser.focused_frame() == None`: permitted ONLY when there is zero extension subframe risk.
/// If any excluded/pending `chrome-extension://` subframe exists, a `None` focused frame could
/// indicate focus inside or transitioning to an extension OOPIF and MUST fail closed.
fn allow_main_frame_fallback_when_unfocused(has_ext_risk: bool) -> bool {
    !has_ext_risk
}

/// Walks `browser.focused_frame()` (falling back to `browser.main_frame()` ONLY when CEF OSR has
/// no explicit subframe focus yet AND there is zero extension risk) through `frame.parent()` to
/// `browser.main_frame()`, checking every ancestor's `url()` with `input_document` AND consulting
/// `EngineCdpLedger`/`TabPrompts` so `about:blank`/`about:srcdoc` (including `?`/`#`) frames that
/// inherited a `chrome-extension://` origin fail closed (`chromium.ts:1121-1124, 2552`; READER-12
/// #444 Blocker #4 & Round-2 #2).
fn check_focused_frame(
    browser: &Browser,
    ledger: &Mutex<EngineCdpLedger>,
    prompts: &TabPrompts,
) -> Result<(), &'static str> {
    let Some(main) = browser.main_frame() else { return Err(CHANGED) };
    let main_id = CefString::from(&main.identifier()).to_string();
    let (has_ext_risk, ledger_main_ok) = {
        let l = ledger.lock().unwrap();
        (l.has_excluded() || prompts.has_any_pending_ext_subframe(), l.main_frame_input_ok())
    };
    let mut cur = match browser.focused_frame() {
        Some(frame) => frame,
        None if allow_main_frame_fallback_when_unfocused(has_ext_risk) => main.clone(),
        None => return Err(CHANGED),
    };
    for _ in 0..MAX_FRAME_DEPTH {
        if cur.is_valid() != 1 {
            return Err(CHANGED);
        }
        let cur_id = CefString::from(&cur.identifier()).to_string();
        let url = CefString::from(&cur.url()).to_string();
        if url.trim().is_empty() {
            // Only tolerate a transient empty URL on the main frame itself when there is zero
            // extension risk and the CDP ledger confirms the main frame is a valid input document.
            if cur_id != main_id || has_ext_risk || !ledger_main_ok {
                return Err(CHANGED);
            }
        } else {
            if !input_document(&url, "") {
                return Err(CHANGED);
            }
            if is_ambiguous_focused_url(&url) && has_ext_risk {
                return Err(CHANGED);
            }
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => {
                return (cur_id == main_id).then_some(()).ok_or(CHANGED);
            }
        }
    }
    Err(CHANGED)
}

fn is_frame_owner(name: &str) -> bool {
    name.eq_ignore_ascii_case("iframe")
        || name.eq_ignore_ascii_case("frame")
        || name.eq_ignore_ascii_case("object")
        || name.eq_ignore_ascii_case("embed")
        || name.eq_ignore_ascii_case("fencedframe")
        || name.eq_ignore_ascii_case("portal")
}

fn set_rounded_coords(params: &mut Value, rx: f64, ry: f64) {
    if let Some(obj) = params.as_object_mut() {
        obj.insert("x".into(), json!(rx));
        obj.insert("y".into(), json!(ry));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_event_subtype_classification_matches_release_move_click_and_wheel() {
        assert!(is_mouse_release(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseReleased", "x": 10, "y": 20 })
        ));
        assert!(is_mouse_click(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseReleased", "x": 10, "y": 20 })
        ));
        assert!(is_mouse_click(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 })
        ));
        assert!(!is_mouse_release(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 })
        ));
        assert!(!is_mouse_release(
            "Input.dispatchDragEvent",
            &json!({ "type": "mouseReleased" })
        ));
        assert!(is_mouse_wheel(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseWheel", "x": 10, "y": 20, "deltaY": 120 })
        ));
        assert!(is_mouse_move(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseMoved", "x": 10, "y": 20 })
        ));
        assert!(!is_mouse_click(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseMoved", "x": 10, "y": 20 })
        ));
        assert!(!is_mouse_wheel(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseMoved", "x": 10, "y": 20 })
        ));
    }

    #[test]
    fn verify2_allows_smooth_scroll_on_wheel_but_keeps_strict_click_stability() {
        let vp1 = ViewportMetrics { page_x: 0.0, page_y: 100.0, offset_x: 0.0, offset_y: 0.0 };
        let vp2_scrolled = ViewportMetrics { page_x: 0.0, page_y: 148.0, offset_x: 0.0, offset_y: 0.0 };

        // Smooth scroll shifts pageY and scrolled node under cursor -> wheel succeeds on same frame.
        assert!(verify2_motion_and_hit_ok(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseWheel", "deltaY": 120 }),
            vp1,
            Ok(vp2_scrolled),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((202, "frame-main".into())),
        ));
        // Wheel still fails closed if frame changed or emulation scale shifted.
        assert!(!verify2_motion_and_hit_ok(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseWheel", "deltaY": 120 }),
            vp1,
            Ok(vp2_scrolled),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((202, "frame-other".into())),
        ));
        assert!(!verify2_motion_and_hit_ok(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mouseWheel", "deltaY": 120 }),
            vp1,
            Ok(vp2_scrolled),
            1.0,
            1.5,
            101,
            "frame-main",
            Ok((101, "frame-main".into())),
        ));

        // mousePressed remains strictly guarded against both scroll shift and node swap when ext risk exists.
        assert!(!verify2_motion_and_hit_ok(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp2_scrolled),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((101, "frame-main".into())),
        ));
        assert!(!verify2_motion_and_hit_ok_with_ext_risk(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp1),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((202, "frame-main".into())),
            true,
        ));
        // Clean tab (no ext risk) tolerates benign same-frame hover/ripple DOM node swap on mousePressed,
        // while still failing closed on cross-frame swap or scroll shift.
        assert!(verify2_motion_and_hit_ok_with_ext_risk(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp1),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((202, "frame-main".into())),
            false,
        ));
        assert!(!verify2_motion_and_hit_ok_with_ext_risk(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp1),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((202, "frame-other".into())),
            false,
        ));
        assert!(!verify2_motion_and_hit_ok_with_ext_risk(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp2_scrolled),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((101, "frame-main".into())),
            false,
        ));
        assert!(verify2_motion_and_hit_ok(
            "Input.dispatchMouseEvent",
            &json!({ "type": "mousePressed", "x": 10, "y": 20 }),
            vp1,
            Ok(vp1),
            1.0,
            1.0,
            101,
            "frame-main",
            Ok((101, "frame-main".into())),
        ));
    }

    #[test]
    fn clean_web_iframe_describe_is_permitted_only_without_extension_risk() {
        assert!(allow_frame_owner_in_describe("IFRAME", false, Access::Frame));
        assert!(!allow_frame_owner_in_describe("IFRAME", true, Access::Frame));
        assert!(!allow_frame_owner_in_describe("IFRAME", false, Access::Extension));
        assert!(!allow_frame_owner_in_describe("IFRAME", false, Access::Unavailable));
        assert!(!allow_frame_owner_in_describe("OBJECT", false, Access::Frame));
        assert!(!allow_frame_owner_in_describe("EMBED", false, Access::Frame));
        assert!(!allow_frame_owner_in_describe("FENCEDFRAME", false, Access::Frame));
    }

    #[test]
    fn reset_all_drains_queued_and_active_requests_and_clears_busy_flag() {
        let (out_tx, mut out_rx) = Output::channel();
        let mut guard = InputGuard::default();
        assert!(!guard.is_busy());
        guard
            .enqueue(InputCall::single(
                11,
                "Input.dispatchKeyEvent".into(),
                json!({ "type": "rawKeyDown", "key": "Enter" }),
            ))
            .unwrap();
        guard
            .enqueue(InputCall::single(
                12,
                "Input.dispatchKeyEvent".into(),
                json!({ "type": "keyUp", "key": "Enter" }),
            ))
            .unwrap();
        assert!(guard.is_busy());

        guard.reset_all(7, &out_tx, "tab closed");
        assert!(!guard.is_busy());
        drop(out_tx);
        let replies: Vec<_> = out_rx.by_ref().map(|(m, _)| m).collect();
        assert_eq!(replies.len(), 2);
        for (idx, expected_req) in [11u64, 12u64].into_iter().enumerate() {
            match &replies[idx] {
                EngineMsg::CdpResponse { tab_id, request_id, ok, result } => {
                    assert_eq!(*tab_id, 7);
                    assert_eq!(*request_id, expected_req);
                    assert!(!ok);
                    assert_eq!(result["message"], "tab closed");
                }
                other => panic!("expected CdpResponse, got {other:?}"),
            }
        }
    }

    #[test]
    fn unfocused_main_frame_fallback_fails_closed_when_extension_risk_present() {
        assert!(
            allow_main_frame_fallback_when_unfocused(false),
            "clean tab with zero extension risk may fall back to main_frame when focused_frame is None"
        );
        assert!(
            !allow_main_frame_fallback_when_unfocused(true),
            "tab with excluded/pending extension subframe MUST fail closed when focused_frame is None"
        );
    }
}
