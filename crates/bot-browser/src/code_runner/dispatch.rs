//! Core RPC coordinator for [`super::BrowserCodeRunner`]: enforces `BrowserRunGuard`,
//! `HardStopQuarantine`, popup/dialog receipt enrichment, `RoundStatusTracker`, and
//! `BrowserActionTrace` distillation recording across every `space.*` and `page.*` RPC call.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde_json::Value;

use super::page_ops::execute_page_rpc;
use super::params::{build_guard_step, error_to_code_runner_hard_stop};
use super::space_ops::{dispatch_close_page, dispatch_space_method};
use super::{BrowserCodeHost, CodeRunnerTaskSpaceInfo};
use crate::backend::BrowserSessionBackend;
use crate::browser_run::{
    ActionReceipt, BrowserRunGuard, GuardDecision, HardStopQuarantine, HardStopReceipt,
};
use crate::host_facts::HostFactsCollector;
use crate::page_ledger::PageOrigin;
use crate::round_status::{
    RoundSpaceState, RoundSpaceStatus, RoundStatusPage, RoundStatusTracker, UnhandledPageNotice,
};
use crate::sandbox::SessionSandbox;
use crate::script_app::BrowserActionTrace;
use crate::types::{BotBrowserError, BrowserSnapshot};

pub(crate) enum DispatchHost<'a> {
    Borrowed {
        backend: &'a dyn BrowserSessionBackend,
        sandbox: Option<Arc<SessionSandbox>>,
        host_facts: Option<Arc<HostFactsCollector>>,
        spaces: Mutex<BorrowedSpaceState>,
    },
    Owned(&'a dyn BrowserCodeHost),
}

pub(crate) struct BorrowedSpaceState {
    pub(crate) spaces: HashMap<u64, CodeRunnerTaskSpaceInfo>,
    pub(crate) next_space_id: u64,
    pub(crate) next_page_nums: HashMap<u64, u64>,
}

impl BorrowedSpaceState {
    pub(crate) fn new(space_id: u64, space_name: &str, tab_label: &str) -> Self {
        let mut spaces = HashMap::new();
        spaces.insert(
            space_id,
            CodeRunnerTaskSpaceInfo {
                space_id,
                name: space_name.to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                pages: vec![RoundStatusPage {
                    label: tab_label.to_string(),
                    title: String::new(),
                    target_id: format!("t{space_id}_1"),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            },
        );
        let mut next_page_nums = HashMap::new();
        next_page_nums.insert(space_id, 2);
        Self {
            spaces,
            next_space_id: space_id.saturating_add(1).max(2),
            next_page_nums,
        }
    }
}

pub(crate) struct RoundSharedState {
    pub(crate) quarantine: HardStopQuarantine,
    pub(crate) tracker: RoundStatusTracker,
    pub(crate) trace: Option<BrowserActionTrace>,
    pub(crate) last_snapshot: Option<BrowserSnapshot>,
    pub(crate) last_screenshot_b64: Option<String>,
    pub(crate) output_lines: Vec<String>,
    pub(crate) output_bytes: usize,
    pub(crate) rpc_calls: usize,
    pub(crate) step_counter: usize,
    pub(crate) last_obs_seq: u64,
}

impl RoundSharedState {
    pub(crate) fn new(session_id: &str, record_trace: bool) -> Self {
        Self {
            quarantine: HardStopQuarantine::new(),
            tracker: RoundStatusTracker::new(),
            trace: record_trace.then(|| BrowserActionTrace::new(session_id)),
            last_snapshot: None,
            last_screenshot_b64: None,
            output_lines: Vec::new(),
            output_bytes: 0,
            rpc_calls: 0,
            step_counter: 0,
            last_obs_seq: 0,
        }
    }

    pub(crate) fn mark_hard_stop(&mut self, receipt: HardStopReceipt) {
        if !self.quarantine.is_hard_stopped() {
            self.output_lines.clear();
            self.output_bytes = 0;
            self.last_snapshot = None;
            self.last_screenshot_b64 = None;
            self.trace = None;
            self.quarantine.mark_hard_stop(receipt);
        }
    }
}

pub(crate) enum RpcDispatchReply {
    Ok(Value),
    Err {
        code: String,
        message: String,
        hard_stop: bool,
    },
}

impl RpcDispatchReply {
    pub(crate) fn err(
        code: impl Into<String>,
        message: impl Into<String>,
        hard_stop: bool,
    ) -> Self {
        Self::Err {
            code: code.into(),
            message: message.into(),
            hard_stop,
        }
    }
}

pub(crate) async fn dispatch_rpc_method(
    host: &DispatchHost<'_>,
    guard: &dyn BrowserRunGuard,
    shared: &Mutex<RoundSharedState>,
    max_rpc_calls: usize,
    method: &str,
    params: &Value,
) -> RpcDispatchReply {
    let step_index = {
        let mut st = shared.lock();
        if let Some(hs) = st.quarantine.hard_stop().cloned() {
            return RpcDispatchReply::err(hs.code, hs.guidance, true);
        }
        st.rpc_calls += 1;
        if st.rpc_calls > max_rpc_calls {
            return RpcDispatchReply::err(
                "RPC_LIMIT_EXCEEDED",
                format!(
                    "Exceeded max_rpc_calls limit ({max_rpc_calls}) in a single browser_code round"
                ),
                false,
            );
        }
        let idx = st.step_counter;
        st.step_counter += 1;
        idx
    };

    if method.starts_with("space.") {
        return dispatch_space_method(host, guard, shared, step_index, method, params).await;
    }

    let space_id = params.get("spaceId").and_then(Value::as_u64).unwrap_or(1);
    let page_label = params
        .get("page")
        .and_then(Value::as_str)
        .unwrap_or("p1")
        .to_string();

    if method == "page.close" {
        return dispatch_close_page(host, shared, space_id, &page_label).await;
    }

    let owned_backend: Option<Arc<dyn BrowserSessionBackend>> = match host {
        DispatchHost::Borrowed { .. } => None,
        DispatchHost::Owned(h) => match h.resolve_page_backend(space_id, &page_label).await {
            Ok(b) => Some(b),
            Err(err) => return map_error_to_reply(&err, shared, step_index, method),
        },
    };
    let backend: &dyn BrowserSessionBackend = match (host, owned_backend.as_deref()) {
        (DispatchHost::Borrowed { backend, .. }, _) => *backend,
        (DispatchHost::Owned(_), Some(b)) => b,
        (DispatchHost::Owned(_), None) => unreachable!(),
    };
    let sandbox: Option<Arc<SessionSandbox>> = match host {
        DispatchHost::Borrowed { sandbox, .. } => sandbox.clone(),
        DispatchHost::Owned(h) => h.sandbox_for_page(space_id, &page_label),
    };

    let synthetic_step = build_guard_step(method, params);
    let is_mutating = synthetic_step.action.is_mutating();
    let is_navigation = synthetic_step.action.is_navigation();
    let status_label = params
        .get("opts")
        .and_then(|o| o.get("label"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| synthetic_step.action.default_status_label());

    match guard
        .before_step(step_index, &synthetic_step, is_mutating)
        .await
    {
        Ok(GuardDecision::Allow) => {}
        Ok(GuardDecision::HardStop(hs)) => {
            let code = hs.code.clone();
            let guidance = hs.guidance.clone();
            shared.lock().mark_hard_stop(hs);
            return RpcDispatchReply::err(code, guidance, true);
        }
        Err(err) => return map_error_to_reply(&err, shared, step_index, method),
    }

    let url_before = backend.current_url().await.ok();
    guard
        .on_action_status(step_index, &status_label, None, None)
        .await;

    let started = Instant::now();
    let out = match execute_page_rpc(
        host,
        backend,
        sandbox.as_deref(),
        guard,
        space_id,
        &page_label,
        method,
        params,
    )
    .await
    {
        Ok(out) => out,
        Err(err) => return map_error_to_reply(&err, shared, step_index, method),
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let url_after = match out.url.clone() {
        Some(u) => Some(u),
        None => backend.current_url().await.ok(),
    };

    let raw_popups = backend.take_recent_popups();
    let mut popup_summaries = Vec::with_capacity(raw_popups.len());
    for pop in &raw_popups {
        let summary = if pop.url.is_empty() {
            pop.target_id.clone()
        } else {
            format!("{} ({})", pop.target_id, pop.url)
        };
        popup_summaries.push(summary);
        let registered = match host {
            DispatchHost::Owned(h) => h
                .register_popup_page(space_id, &page_label, pop)
                .await
                .ok()
                .flatten(),
            DispatchHost::Borrowed { .. } => None,
        };
        let mut st = shared.lock();
        let notice_label = registered
            .as_ref()
            .map(|r| r.label.clone())
            .unwrap_or_else(|| pop.target_id.clone());
        st.tracker.record_unhandled_page(UnhandledPageNotice {
            space_id,
            target_id: pop.target_id.clone(),
            label: notice_label,
            opener_label: Some(page_label.clone()),
            url: (!pop.url.is_empty()).then(|| pop.url.clone()),
        });
    }
    let dialog_summary = backend.active_js_dialog().map(|d| d.summary());

    let transient_events = {
        let mut st = shared.lock();
        let evs = backend.host_observer_events_since(st.last_obs_seq, 8);
        if let Some(max_seq) = evs.iter().map(|e| e.seq).max() {
            st.last_obs_seq = st.last_obs_seq.max(max_seq);
        }
        evs
    };

    let receipt = ActionReceipt {
        step_index,
        action: method.to_string(),
        ok: true,
        duration_ms,
        url: url_after.clone(),
        detail: out.detail,
        saved_var: None,
        value: out.receipt_value,
        popups: popup_summaries,
        dialog: dialog_summary,
        transient_events,
    };

    if out.cursor_x.is_some() || out.cursor_y.is_some() {
        guard
            .on_action_status(step_index, &status_label, out.cursor_x, out.cursor_y)
            .await;
    }

    let url_changed = match (url_before.as_deref(), url_after.as_deref()) {
        (Some(before), Some(after)) => !before.is_empty() && !after.is_empty() && before != after,
        _ => false,
    };
    let effective_is_navigation = is_navigation || url_changed;

    match guard
        .after_step(
            step_index,
            &synthetic_step,
            effective_is_navigation,
            is_mutating,
            &receipt,
        )
        .await
    {
        Ok(GuardDecision::Allow) => {}
        Ok(GuardDecision::HardStop(hs)) => {
            let code = hs.code.clone();
            let guidance = hs.guidance.clone();
            shared.lock().mark_hard_stop(hs);
            return RpcDispatchReply::err(code, guidance, true);
        }
        Err(err) => return map_error_to_reply(&err, shared, step_index, method),
    }

    {
        let mut st = shared.lock();
        if let Some(snap) = out.snapshot {
            st.last_snapshot = Some(snap);
        }
        if let Some(b64) = out.screenshot_b64 {
            st.last_screenshot_b64 = Some(b64);
        }
        if let (Some(tr), Some(rec)) = (st.trace.as_mut(), out.recorded_action) {
            if tr.initial_url.is_none() {
                tr.initial_url = receipt.url.clone();
            }
            tr.push_action(receipt.url.clone(), rec, Some(duration_ms));
        }
        st.quarantine.push_receipt(receipt);
    }

    RpcDispatchReply::Ok(out.rpc_return)
}

pub(crate) fn map_error_to_reply(
    err: &BotBrowserError,
    shared: &Mutex<RoundSharedState>,
    step_index: usize,
    method: &str,
) -> RpcDispatchReply {
    if let Some(hs) = error_to_code_runner_hard_stop(err, step_index, method) {
        let code = hs.code.clone();
        let guidance = hs.guidance.clone();
        shared.lock().mark_hard_stop(hs);
        return RpcDispatchReply::err(code, guidance, true);
    }

    let code = match err {
        BotBrowserError::OriginDenied { code, .. } => code.clone(),
        BotBrowserError::PermissionDenied(_) => "PERMISSION_DENIED".to_string(),
        BotBrowserError::LocatorNotFound(_) => "LOCATOR_NOT_FOUND".to_string(),
        BotBrowserError::AmbiguousLocator { .. } => "AMBIGUOUS_LOCATOR".to_string(),
        BotBrowserError::StaleRef { .. } => "STALE_REF".to_string(),
        BotBrowserError::Sandbox(_) => "SANDBOX_ERROR".to_string(),
        BotBrowserError::Unsupported(_) => "UNSUPPORTED".to_string(),
        _ => "BROWSER_RPC_ERROR".to_string(),
    };
    RpcDispatchReply::err(code, err.to_string(), false)
}

pub(crate) fn record_touched_space(
    shared: &Mutex<RoundSharedState>,
    info: &CodeRunnerTaskSpaceInfo,
    reset_boundary: bool,
) {
    let mut st = shared.lock();
    st.tracker.touch_space(info.space_id, &info.name);
    if reset_boundary {
        st.tracker.forget_space_status(info.space_id);
    }
    let pages = matches!(info.state, RoundSpaceState::Ready | RoundSpaceState::Finished)
        .then(|| info.pages.clone());
    st.tracker.record_space_status(
        info.space_id,
        RoundSpaceStatus {
            state: info.state,
            pages,
            created_by_user: info.created_by_user,
        },
    );
}
