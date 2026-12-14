//! Atomic step execution, popup/dialog receipt enrichment, and template interpolation for
//! [`super::BrowserRunEngine`].

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use super::{
    ActionReceipt, BrowserRunGuard, BrowserRunStep, BrowserRunStepAction, BrowserRunTabHost,
    BrowserRunTabInfo, BrowserRunTabQuery,
};
use crate::backend::{BrowserSessionBackend, validate_and_canonicalize_navigation_url};
use crate::engine::{CefEngineBackend, CefEngineHost};
use crate::page_ledger::PageOrigin;
use crate::round_status::{RoundStatusPage, RoundStatusTracker, UnhandledPageNotice};
use crate::script_app::RecordedActionKind;
use crate::types::{
    BotBrowserError, BrowserSnapshot, ClickOptions, PointerButton, PopupEvent, SemanticLocator,
};

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_NETWORK_IDLE_MS: u64 = 500;

pub(crate) struct StepExecutionOutput {
    pub(crate) receipt: ActionReceipt,
    pub(crate) cursor_x: Option<f64>,
    pub(crate) cursor_y: Option<f64>,
    pub(crate) snapshot: Option<BrowserSnapshot>,
    pub(crate) screenshot_b64: Option<String>,
    pub(crate) recorded_action: Option<RecordedActionKind>,
    pub(crate) switched_backend: Option<(String, String, Arc<dyn BrowserSessionBackend>)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RunTabEntry {
    pub(crate) label: String,
    pub(crate) tab_id: String,
    pub(crate) cef_tab_id: Option<u64>,
    pub(crate) url: String,
    pub(crate) title: String,
    pub(crate) opener_tab_id: Option<String>,
    pub(crate) opened_by: PageOrigin,
}

#[derive(Debug, Default)]
pub(crate) struct RunTabRegistry {
    pub(crate) next_label_num: u64,
    pub(crate) tabs: Vec<RunTabEntry>,
    pub(crate) active_label: String,
    pub(crate) active_tab_id: String,
    pub(crate) pending_popups: VecDeque<(PopupEvent, RunTabEntry)>,
}

pub(crate) fn parse_cef_tab_id(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(id) = trimmed.parse::<u64>() {
        return Some(id);
    }
    for prefix in ["cef-tab-", "cef_tab_", "atab_pop_", "tab_cef_"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if let Ok(id) = rest.parse::<u64>() {
                return Some(id);
            }
        }
    }
    None
}

impl RunTabRegistry {
    pub(crate) fn new(
        initial_tab_id: String,
        initial_cef_tab: Option<u64>,
        initial_url: String,
        initial_title: String,
    ) -> Self {
        let entry = RunTabEntry {
            label: "p1".to_string(),
            tab_id: initial_tab_id.clone(),
            cef_tab_id: initial_cef_tab,
            url: initial_url,
            title: initial_title,
            opener_tab_id: None,
            opened_by: PageOrigin::Agent,
        };
        Self {
            next_label_num: 2,
            tabs: vec![entry],
            active_label: "p1".to_string(),
            active_tab_id: initial_tab_id,
            pending_popups: VecDeque::new(),
        }
    }

    pub(crate) fn alloc_label(&mut self) -> String {
        loop {
            let candidate = format!("p{}", self.next_label_num);
            self.next_label_num += 1;
            if !self.tabs.iter().any(|t| t.label == candidate) {
                return candidate;
            }
        }
    }

    pub(crate) fn sync_from_host_tabs(&mut self, infos: Vec<BrowserRunTabInfo>) {
        for info in infos {
            if let Some(existing) = self.tabs.iter_mut().find(|t| {
                t.tab_id == info.tab_id
                    || (info.cef_tab_id.is_some() && t.cef_tab_id == info.cef_tab_id)
            }) {
                if !info.url.is_empty() {
                    existing.url = info.url;
                }
                if !info.title.is_empty() {
                    existing.title = info.title;
                }
                if existing.cef_tab_id.is_none() {
                    existing.cef_tab_id = info.cef_tab_id;
                }
                if existing.opener_tab_id.is_none() {
                    existing.opener_tab_id = info.opener_tab_id;
                }
            } else {
                let label = if !info.label.trim().is_empty()
                    && !self.tabs.iter().any(|t| t.label == info.label)
                {
                    info.label.clone()
                } else {
                    self.alloc_label()
                };
                self.tabs.push(RunTabEntry {
                    label,
                    tab_id: info.tab_id,
                    cef_tab_id: info.cef_tab_id,
                    url: info.url,
                    title: info.title,
                    opener_tab_id: info.opener_tab_id,
                    opened_by: info.opened_by,
                });
            }
        }
    }

    pub(crate) fn sync_from_cef_host(&mut self, host: &CefEngineHost, initial_cef_tab: Option<u64>) {
        let initial_meta = initial_cef_tab.and_then(|tid| host.tab(tid));
        let scope_profile = initial_meta.as_ref().and_then(|t| t.profile_id.clone());
        let scope_isolated = initial_meta.as_ref().is_some_and(|t| t.isolated);
        for tab in host.tabs_snapshot() {
            if tab.profile_id != scope_profile || tab.isolated != scope_isolated {
                continue;
            }
            let computed_opener_tab_id = tab.opener_tab_id.map(|oid| {
                self.tabs
                    .iter()
                    .find(|x| x.cef_tab_id == Some(oid))
                    .map(|x| x.tab_id.clone())
                    .unwrap_or_else(|| format!("cef-tab-{oid}"))
            });
            if let Some(existing) = self.tabs.iter_mut().find(|t| t.cef_tab_id == Some(tab.id)) {
                if !tab.url.is_empty() {
                    existing.url = tab.url;
                }
                if !tab.title.is_empty() {
                    existing.title = tab.title;
                }
                if existing.opener_tab_id.is_none() {
                    existing.opener_tab_id = computed_opener_tab_id;
                }
            } else {
                let opener_tab_id = computed_opener_tab_id;
                let label = self.alloc_label();
                self.tabs.push(RunTabEntry {
                    label,
                    tab_id: format!("cef-tab-{}", tab.id),
                    cef_tab_id: Some(tab.id),
                    url: tab.url,
                    title: tab.title,
                    opener_tab_id,
                    opened_by: PageOrigin::Agent,
                });
            }
        }
    }

    pub(crate) fn upsert_popup(
        &mut self,
        pop: &PopupEvent,
        host: Option<&CefEngineHost>,
        active_cef_tid: Option<u64>,
        adopted: Option<&BrowserRunTabInfo>,
    ) -> RunTabEntry {
        let mut cef_tid = adopted
            .and_then(|a| a.cef_tab_id)
            .or_else(|| parse_cef_tab_id(&pop.target_id));
        if cef_tid.is_none() {
            if let (Some(h), Some(opener_id)) = (host, active_cef_tid) {
                if let Some(child) = h
                    .child_tabs(opener_id)
                    .into_iter()
                    .rev()
                    .find(|c| !self.tabs.iter().any(|t| t.cef_tab_id == Some(c.id)))
                {
                    cef_tid = Some(child.id);
                }
            }
        }
        let tab_id = adopted
            .map(|a| a.tab_id.clone())
            .or_else(|| cef_tid.map(|id| format!("cef-tab-{id}")))
            .unwrap_or_else(|| pop.target_id.clone());
        let host_tab = host.and_then(|h| cef_tid.and_then(|id| h.tab(id)));
        let url = adopted
            .map(|a| a.url.clone())
            .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
            .or_else(|| {
                host_tab
                    .as_ref()
                    .map(|t| t.url.clone())
                    .filter(|u| !u.is_empty() && !u.eq_ignore_ascii_case("about:blank"))
            })
            .unwrap_or_else(|| pop.url.clone());
        let title = adopted
            .map(|a| a.title.clone())
            .filter(|t| !t.is_empty())
            .or_else(|| {
                host_tab
                    .as_ref()
                    .map(|t| t.title.clone())
                    .filter(|t| !t.is_empty())
            })
            .unwrap_or_else(|| pop.title.clone());

        if let Some(existing) = self.tabs.iter_mut().find(|t| {
            t.tab_id == tab_id || (cef_tid.is_some() && t.cef_tab_id == cef_tid)
        }) {
            if !url.is_empty() {
                existing.url = url;
            }
            if !title.is_empty() {
                existing.title = title;
            }
            return existing.clone();
        }
        let label = adopted
            .map(|a| a.label.clone())
            .filter(|l| !l.trim().is_empty() && !self.tabs.iter().any(|t| t.label == *l))
            .unwrap_or_else(|| self.alloc_label());
        let entry = RunTabEntry {
            label,
            tab_id,
            cef_tab_id: cef_tid,
            url,
            title,
            opener_tab_id: Some(self.active_tab_id.clone()),
            opened_by: PageOrigin::Agent,
        };
        self.tabs.push(entry.clone());
        entry
    }

    pub(crate) fn update_active_metadata(&mut self, url: Option<&str>, title: Option<&str>) {
        if let Some(entry) = self
            .tabs
            .iter_mut()
            .find(|t| t.tab_id == self.active_tab_id || t.label == self.active_label)
        {
            if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
                entry.url = u.to_string();
            }
            if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
                entry.title = t.to_string();
            }
        }
    }

    pub(crate) fn describe_available(&self) -> String {
        self.tabs
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let act = if t.tab_id == self.active_tab_id { "*" } else { "" };
                format!(
                    "{act}[{idx}] {} (tab_id=\"{}\", title={:?}, url={:?})",
                    t.label, t.tab_id, t.title, t.url
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn resolve(&self, query: &BrowserRunTabQuery) -> Option<RunTabEntry> {
        let lbl_opt = query.label.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let tid_opt = query
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let url_opt = query.url.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let title_opt = query.title.as_deref().map(str::trim).filter(|s| !s.is_empty());

        let resolve_keyword = |kw: &str| -> Option<RunTabEntry> {
            match kw.to_ascii_lowercase().as_str() {
                "latest" | "newest" | "popup" | "new" | "last" => self
                    .tabs
                    .iter()
                    .rev()
                    .find(|t| {
                        t.opener_tab_id.as_deref() == Some(self.active_tab_id.as_str())
                            && t.tab_id != self.active_tab_id
                    })
                    .or_else(|| {
                        self.tabs
                            .iter()
                            .rev()
                            .find(|t| t.tab_id != self.active_tab_id)
                    })
                    .or_else(|| self.tabs.last())
                    .cloned(),
                "opener" | "parent" | "previous" | "prev" => {
                    let cur_opener = self
                        .tabs
                        .iter()
                        .find(|t| t.tab_id == self.active_tab_id)
                        .and_then(|t| t.opener_tab_id.as_deref());
                    if let Some(oid) = cur_opener {
                        if let Some(found) = self.tabs.iter().find(|t| t.tab_id == oid) {
                            return Some(found.clone());
                        }
                    }
                    let pos = self
                        .tabs
                        .iter()
                        .position(|t| t.tab_id == self.active_tab_id)
                        .unwrap_or(0);
                    if pos > 0 {
                        self.tabs.get(pos - 1).cloned()
                    } else {
                        self.tabs.first().cloned()
                    }
                }
                "first" | "main" => self.tabs.first().cloned(),
                "next" => {
                    if self.tabs.is_empty() {
                        return None;
                    }
                    let pos = self
                        .tabs
                        .iter()
                        .position(|t| t.tab_id == self.active_tab_id)
                        .unwrap_or(0);
                    self.tabs.get((pos + 1) % self.tabs.len()).cloned()
                }
                _ => None,
            }
        };

        if let Some(lbl) = lbl_opt {
            if let Some(found) = self
                .tabs
                .iter()
                .find(|t| t.label.eq_ignore_ascii_case(lbl) || t.tab_id == lbl)
            {
                return Some(found.clone());
            }
            if let Some(kw_match) = resolve_keyword(lbl) {
                return Some(kw_match);
            }
        }
        if let Some(tid_str) = tid_opt {
            if let Some(found) = self
                .tabs
                .iter()
                .find(|t| t.tab_id == tid_str || t.label.eq_ignore_ascii_case(tid_str))
            {
                return Some(found.clone());
            }
            if let Some(kw_match) = resolve_keyword(tid_str) {
                return Some(kw_match);
            }
            if let Some(cid) = parse_cef_tab_id(tid_str) {
                if let Some(found) = self.tabs.iter().find(|t| t.cef_tab_id == Some(cid)) {
                    return Some(found.clone());
                }
                return Some(RunTabEntry {
                    label: tid_str.to_string(),
                    tab_id: format!("cef-tab-{cid}"),
                    cef_tab_id: Some(cid),
                    url: String::new(),
                    title: String::new(),
                    opener_tab_id: None,
                    opened_by: PageOrigin::Agent,
                });
            }
        }
        if let Some(needle) = url_opt {
            let low = needle.to_ascii_lowercase();
            if let Some(found) = self
                .tabs
                .iter()
                .rev()
                .find(|t| t.url.to_ascii_lowercase().contains(&low))
            {
                return Some(found.clone());
            }
        }
        if let Some(needle) = title_opt {
            let low = needle.to_ascii_lowercase();
            if let Some(found) = self
                .tabs
                .iter()
                .rev()
                .find(|t| t.title.to_ascii_lowercase().contains(&low))
            {
                return Some(found.clone());
            }
        }
        if let Some(idx) = query.index {
            if let Some(found) = self.tabs.get(idx) {
                return Some(found.clone());
            }
        }
        // Fallback: if label or target_id looks like a title/URL substring (e.g. "视频" or "editor").
        if let Some(needle) = lbl_opt.or(tid_opt) {
            let low = needle.to_ascii_lowercase();
            if let Some(found) = self.tabs.iter().rev().find(|t| {
                t.title.to_ascii_lowercase().contains(&low)
                    || t.url.to_ascii_lowercase().contains(&low)
            }) {
                return Some(found.clone());
            }
        }
        // If caller omitted all selectors, default to switching to the latest popup/other tab.
        if lbl_opt.is_none()
            && tid_opt.is_none()
            && url_opt.is_none()
            && title_opt.is_none()
            && query.index.is_none()
        {
            return resolve_keyword("popup");
        }
        None
    }
}

pub(crate) fn resolve_var_path<'a>(vars: &'a BTreeMap<String, Value>, expr: &str) -> Option<&'a Value> {
    let key = expr.trim();
    if let Some(direct) = vars.get(key) {
        return Some(direct);
    }
    let mut parts = key.split('.');
    let root = parts.next()?;
    let mut cur = vars.get(root)?;
    for seg in parts {
        cur = match cur {
            Value::Object(map) => map.get(seg)?,
            Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

pub(crate) fn interpolate_vars(template: &str, vars: &BTreeMap<String, Value>) -> String {
    if vars.is_empty() || !template.contains("{{") {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = after[..end].trim();
        if let Some(val) = resolve_var_path(vars, key) {
            match val {
                Value::String(s) => out.push_str(s),
                other => out.push_str(&other.to_string()),
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn interpolate_locator(
    locator: &SemanticLocator,
    vars: &BTreeMap<String, Value>,
) -> SemanticLocator {
    if vars.is_empty() {
        return locator.clone();
    }
    SemanticLocator {
        ref_id: locator.ref_id.as_deref().map(|s| interpolate_vars(s, vars)),
        test_id: locator.test_id.as_deref().map(|s| interpolate_vars(s, vars)),
        aria_label: locator
            .aria_label
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        role: locator.role.as_deref().map(|s| interpolate_vars(s, vars)),
        text_anchor: locator
            .text_anchor
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        css_selector: locator
            .css_selector
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
        name_attr: locator
            .name_attr
            .as_deref()
            .map(|s| interpolate_vars(s, vars)),
    }
}

/// Resolves template `{{var}}` references inside a [`BrowserRunStep`] before passing it to
/// [`BrowserRunGuard::before_step`] so templated URLs, selectors, upload filenames, and readonly
/// JS expressions can never bypass origin policy, SSRF, or sensitive-locator guards.
pub(crate) fn interpolate_step(
    step: &BrowserRunStep,
    vars: &BTreeMap<String, Value>,
) -> BrowserRunStep {
    if vars.is_empty() {
        return step.clone();
    }
    let action = match &step.action {
        BrowserRunStepAction::Navigate { url } => BrowserRunStepAction::Navigate {
            url: interpolate_vars(url, vars),
        },
        BrowserRunStepAction::PageFetch {
            url,
            method,
            headers,
            body,
        } => BrowserRunStepAction::PageFetch {
            url: interpolate_vars(url, vars),
            method: method.clone(),
            headers: headers.clone(),
            body: body.as_deref().map(|b| interpolate_vars(b, vars)),
        },
        BrowserRunStepAction::NewTab { url } => BrowserRunStepAction::NewTab {
            url: url.as_deref().map(|u| interpolate_vars(u, vars)),
        },
        BrowserRunStepAction::Fill {
            locator,
            value,
            is_secret,
        } => BrowserRunStepAction::Fill {
            locator: interpolate_locator(locator, vars),
            value: if *is_secret {
                value.clone()
            } else {
                interpolate_vars(value, vars)
            },
            is_secret: *is_secret,
        },
        BrowserRunStepAction::SelectOption {
            locator,
            label,
            value,
            index,
        } => BrowserRunStepAction::SelectOption {
            locator: interpolate_locator(locator, vars),
            label: label.as_deref().map(|s| interpolate_vars(s, vars)),
            value: value.as_deref().map(|s| interpolate_vars(s, vars)),
            index: *index,
        },
        BrowserRunStepAction::PasteRich {
            locator,
            text,
            html,
        } => BrowserRunStepAction::PasteRich {
            locator: interpolate_locator(locator, vars),
            text: interpolate_vars(text, vars),
            html: html.as_deref().map(|s| interpolate_vars(s, vars)),
        },
        BrowserRunStepAction::UploadFiles { locator, paths } => BrowserRunStepAction::UploadFiles {
            locator: interpolate_locator(locator, vars),
            paths: paths.iter().map(|p| interpolate_vars(p, vars)).collect(),
        },
        BrowserRunStepAction::EvalReadonly { expression } => BrowserRunStepAction::EvalReadonly {
            expression: interpolate_vars(expression, vars),
        },
        BrowserRunStepAction::WaitForFunction {
            expression,
            timeout_ms,
            polling_ms,
        } => BrowserRunStepAction::WaitForFunction {
            expression: interpolate_vars(expression, vars),
            timeout_ms: *timeout_ms,
            polling_ms: *polling_ms,
        },
        BrowserRunStepAction::SwitchTab {
            label,
            target_id,
            index,
            url,
            title,
        } => BrowserRunStepAction::SwitchTab {
            label: label.as_deref().map(|s| interpolate_vars(s, vars)),
            target_id: target_id.as_deref().map(|s| interpolate_vars(s, vars)),
            index: *index,
            url: url.as_deref().map(|s| interpolate_vars(s, vars)),
            title: title.as_deref().map(|s| interpolate_vars(s, vars)),
        },
        BrowserRunStepAction::CloseTab { label, target_id } => BrowserRunStepAction::CloseTab {
            label: label.as_deref().map(|s| interpolate_vars(s, vars)),
            target_id: target_id.as_deref().map(|s| interpolate_vars(s, vars)),
        },
        other => other.clone(),
    };
    BrowserRunStep {
        action,
        label: step.label.clone(),
        if_visible: step.if_visible.clone(),
        on_error: step.on_error,
        save_as: step.save_as.clone(),
    }
}

pub(crate) fn evaluate_if_var_condition(
    vars: &BTreeMap<String, Value>,
    var_name: &str,
    equals: Option<&Value>,
    contains: Option<&str>,
    negate: bool,
) -> bool {
    let val = resolve_var_path(vars, var_name);
    let raw_match = if let Some(expected) = equals {
        val == Some(expected)
    } else if let Some(needle) = contains {
        let resolved_needle = interpolate_vars(needle, vars);
        match val {
            Some(Value::String(s)) => s.contains(&resolved_needle),
            Some(Value::Array(arr)) => arr.iter().any(|item| match item {
                Value::String(s) => s == &resolved_needle,
                other => other.to_string() == resolved_needle,
            }),
            Some(other) => other.to_string().contains(&resolved_needle),
            None => false,
        }
    } else {
        match val {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Object(m)) => !m.is_empty(),
            Some(Value::Bool(true)) => true,
        }
    };
    if negate { !raw_match } else { raw_match }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_single_step(
    backend: &dyn BrowserSessionBackend,
    tab_host: Option<&dyn BrowserRunTabHost>,
    guard: &dyn BrowserRunGuard,
    step_index: usize,
    step: &BrowserRunStep,
    vars: &BTreeMap<String, Value>,
    last_obs_seq: &mut u64,
    tracker: &mut RoundStatusTracker,
    tab_registry: &mut RunTabRegistry,
    space_id: u64,
) -> Result<StepExecutionOutput, BotBrowserError> {
    let started = Instant::now();
    let action_name = step.action.action_name().to_string();
    let mut cursor_x = None;
    let mut cursor_y = None;
    let mut detail = None;
    let mut value: Option<Value> = None;
    let mut url: Option<String> = None;
    let mut snapshot: Option<BrowserSnapshot> = None;
    let mut screenshot_b64: Option<String> = None;
    let mut recorded_action: Option<RecordedActionKind> = None;
    let mut switched_backend: Option<(String, String, Arc<dyn BrowserSessionBackend>)> = None;

    match &step.action {
        BrowserRunStepAction::Navigate { url: target } => {
            let resolved_url = interpolate_vars(target, vars);
            let nav = backend.navigate(&resolved_url).await?;
            url = Some(nav.url.clone());
            value = Some(json!({ "url": nav.url, "title": nav.title, "origin": nav.origin }));
            recorded_action = Some(RecordedActionKind::Navigate { url: resolved_url });
        }
        BrowserRunStepAction::GoBack => {
            backend.go_back().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::GoForward => {
            backend.go_forward().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::Reload => {
            backend.reload().await?;
            let cur = backend.current_url().await.ok();
            url = cur.clone();
            value = Some(json!({ "ok": true, "url": cur }));
        }
        BrowserRunStepAction::Fill {
            locator,
            value: raw_val,
            is_secret,
        } => {
            let loc = interpolate_locator(locator, vars);
            let fill_val = if *is_secret {
                raw_val.clone()
            } else {
                interpolate_vars(raw_val, vars)
            };
            let out = backend.fill_locator(&loc, &fill_val, *is_secret).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Fill {
                locator: loc,
                value: if *is_secret {
                    "[REDACTED]".to_string()
                } else {
                    fill_val
                },
                is_secret: *is_secret,
                vault_key_hint: None,
                parameter_name_hint: None,
            });
        }
        BrowserRunStepAction::Click { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend.click_locator(&loc).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::DblClick { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend
                .click_locator_with_options(&loc, &ClickOptions::double_click())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::RightClick { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend
                .click_locator_with_options(&loc, &ClickOptions::right_click())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Click { locator: loc });
        }
        BrowserRunStepAction::ClickCoords {
            x,
            y,
            button,
            click_count,
        } => {
            let btn = match button
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("right") => PointerButton::Right,
                Some("middle") => PointerButton::Middle,
                _ => PointerButton::Left,
            };
            let opts = ClickOptions {
                button: btn,
                click_count: click_count.unwrap_or(1).clamp(1, 3),
                ..ClickOptions::left()
            };
            let out = backend.click_coords_with_options(*x, *y, &opts).await?;
            cursor_x = out.x.or(Some(*x));
            cursor_y = out.y.or(Some(*y));
        }
        BrowserRunStepAction::Hover { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend.hover_locator(&loc).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.clone();
            recorded_action = Some(RecordedActionKind::Hover { locator: loc });
        }
        BrowserRunStepAction::Drag {
            source,
            target,
            from_x,
            from_y,
            to_x,
            to_y,
        } => {
            let resolved_src = source.as_ref().map(|l| interpolate_locator(l, vars));
            let resolved_dst = target.as_ref().map(|l| interpolate_locator(l, vars));
            let out = match (&resolved_src, &resolved_dst) {
                (Some(s), Some(t)) => backend.drag_locator(s, t).await?,
                _ => match (from_x, from_y, to_x, to_y) {
                    (Some(fx), Some(fy), Some(tx), Some(ty)) => {
                        backend.drag_coords(*fx, *fy, *tx, *ty).await?
                    }
                    _ => {
                        return Err(BotBrowserError::ScriptValidation(
                            "drag step requires either (source, target) locators or (from_x, from_y, to_x, to_y)"
                                .to_string(),
                        ));
                    }
                },
            };
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::Drag {
                source: resolved_src,
                target: resolved_dst,
                from_x: *from_x,
                from_y: *from_y,
                to_x: *to_x,
                to_y: *to_y,
            });
        }
        BrowserRunStepAction::SelectOption {
            locator,
            label,
            value: opt_val,
            index,
        } => {
            let loc = interpolate_locator(locator, vars);
            let resolved_label = label.as_deref().map(|l| interpolate_vars(l, vars));
            let resolved_val = opt_val.as_deref().map(|v| interpolate_vars(v, vars));
            let out = backend
                .select_option_locator(
                    &loc,
                    resolved_label.as_deref(),
                    resolved_val.as_deref(),
                    *index,
                )
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector;
            recorded_action = Some(RecordedActionKind::SelectOption {
                locator: loc,
                value: resolved_val,
                label: resolved_label,
                index: *index,
            });
        }
        BrowserRunStepAction::PressKey {
            key,
            locator,
            modifiers,
        } => {
            let loc = locator.as_ref().map(|l| interpolate_locator(l, vars));
            let mod_mask = crate::backend::parse_modifier_names(modifiers)?;
            let spec = crate::backend::resolve_key_chord(key, mod_mask)?;
            let pre_baseline = if spec.is_enter
                && backend.backend_kind() != crate::types::BrowserBackendKind::MockCdp
            {
                Some(crate::observer::capture_pre_action_baseline(backend).await)
            } else {
                None
            };
            let out = backend
                .press_key_with_options(key, loc.as_ref(), mod_mask)
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector.or(out.extracted_text);
            if let Some(ref baseline) = pre_baseline {
                let _ = crate::observer::adaptive_post_action_probe_with_baseline(
                    backend, baseline, 50, 250, 800,
                )
                .await;
            }
            let recorded_key = crate::backend::format_key_chord_with_modifiers(&spec);
            recorded_action = Some(RecordedActionKind::PressKey { key: recorded_key });
        }
        BrowserRunStepAction::Scroll {
            delta_x,
            delta_y,
            locator,
        } => {
            if let Some(loc) = locator {
                let resolved = interpolate_locator(loc, vars);
                let out = backend.scroll_target_into_view_or_container(&resolved).await?;
                cursor_x = out.x;
                cursor_y = out.y;
            } else {
                let _ = backend.scroll(*delta_x, *delta_y).await?;
                recorded_action = Some(RecordedActionKind::Scroll {
                    delta_x: *delta_x,
                    delta_y: *delta_y,
                });
            }
        }
        BrowserRunStepAction::PasteRich {
            locator,
            text,
            html,
        } => {
            let loc = interpolate_locator(locator, vars);
            let resolved_text = interpolate_vars(text, vars);
            let resolved_html = html.as_deref().map(|h| interpolate_vars(h, vars));
            let out = backend
                .paste_rich_text(&loc, &resolved_text, resolved_html.as_deref())
                .await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::PasteRich {
                locator: loc,
                text: resolved_text,
                html: resolved_html,
            });
        }
        BrowserRunStepAction::UploadFiles { locator, paths } => {
            let loc = interpolate_locator(locator, vars);
            if paths.is_empty() {
                return Err(BotBrowserError::ScriptValidation(
                    "upload_files requires at least one path".to_string(),
                ));
            }
            let mut resolved_strs = Vec::with_capacity(paths.len());
            let mut path_bufs = Vec::with_capacity(paths.len());
            for raw in paths {
                let rendered = interpolate_vars(raw, vars);
                let pb = PathBuf::from(&rendered);
                if rendered.trim().is_empty()
                    || pb
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return Err(BotBrowserError::Sandbox(format!(
                        "refusing unsafe upload path '{rendered}'"
                    )));
                }
                resolved_strs.push(rendered);
                path_bufs.push(pb);
            }
            let out = backend.upload_sandboxed_files(&loc, &path_bufs).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = out.matched_selector;
            recorded_action = Some(RecordedActionKind::UploadFiles {
                locator: loc,
                paths: resolved_strs,
            });
        }
        BrowserRunStepAction::HandleDialog {
            accept,
            prompt_text,
        } => {
            let resolved_prompt = prompt_text.as_deref().map(|p| interpolate_vars(p, vars));
            let _ = backend
                .handle_js_dialog(*accept, resolved_prompt.as_deref())
                .await?;
            recorded_action = Some(RecordedActionKind::HandleDialog {
                accept: *accept,
                prompt_text: resolved_prompt,
            });
        }
        BrowserRunStepAction::WaitForSelector {
            locator,
            timeout_ms,
        } => {
            let loc = interpolate_locator(locator, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let out = backend.wait_for_locator(&loc, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::WaitFor {
                locator: loc,
                timeout_ms: t,
            });
        }
        BrowserRunStepAction::WaitForSelectorState {
            locator,
            state,
            timeout_ms,
        } => {
            let loc = interpolate_locator(locator, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let out = backend.wait_for_locator_state(&loc, *state, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            detail = Some(format!("state={state:?}"));
        }
        BrowserRunStepAction::WaitForUrl {
            pattern,
            timeout_ms,
        } => {
            let want = interpolate_vars(pattern, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(1, 30_000);
            let matched = wait_for_url_cancellable(backend, guard, step_index, &want, t).await?;
            url = Some(matched.clone());
            value = Some(Value::String(matched));
            recorded_action = Some(RecordedActionKind::WaitForUrl {
                pattern: want,
                timeout_ms: Some(t),
            });
        }
        BrowserRunStepAction::WaitForText { text, timeout_ms } => {
            let want = interpolate_vars(text, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let loc = SemanticLocator::by_text(&want);
            let out = backend.wait_for_locator(&loc, t).await?;
            cursor_x = out.x;
            cursor_y = out.y;
        }
        BrowserRunStepAction::WaitForFunction {
            expression,
            timeout_ms,
            polling_ms,
        } => {
            let expr = interpolate_vars(expression, vars);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 30_000);
            let poll = polling_ms.unwrap_or(100).clamp(25, 2_000);
            let eval = backend.wait_for_function(&expr, t, poll).await?;
            value = Some(eval.value);
        }
        BrowserRunStepAction::WaitForDownload { timeout_ms } => {
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 180_000);
            let rec = backend.wait_for_download(t).await?;
            detail = Some(rec.file_name.clone());
            value = Some(serde_json::to_value(&rec).unwrap_or(Value::Null));
        }
        BrowserRunStepAction::WaitForPopup {
            timeout_ms,
            auto_switch,
        } => {
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).clamp(50, 30_000);
            let (pop, entry, pre_adopted_backend) =
                if let Some((queued_pop, queued_entry)) = tab_registry.pending_popups.pop_front() {
                    let adopted = if let Some(th) = tab_host {
                        th.adopt_popup(&tab_registry.active_tab_id, &queued_pop).await
                    } else {
                        None
                    };
                    let refreshed = if let Some(ref res) = adopted {
                        let host_pair = backend.cef_surface_target();
                        let updated = tab_registry.upsert_popup(
                            &queued_pop,
                            host_pair.as_ref().map(|(h, _)| h.as_ref()),
                            host_pair.as_ref().map(|(_, tid)| *tid),
                            Some(&res.info),
                        );
                        (updated, Some(Arc::clone(&res.backend)))
                    } else {
                        (queued_entry, None)
                    };
                    (queued_pop, refreshed.0, refreshed.1)
                } else {
                    let pop = backend.wait_for_popup(t).await?;
                    let adopted = if let Some(th) = tab_host {
                        th.adopt_popup(&tab_registry.active_tab_id, &pop).await
                    } else {
                        None
                    };
                    let host_pair = backend.cef_surface_target();
                    let entry = tab_registry.upsert_popup(
                        &pop,
                        host_pair.as_ref().map(|(h, _)| h.as_ref()),
                        host_pair.as_ref().map(|(_, tid)| *tid),
                        adopted.as_ref().map(|a| &a.info),
                    );
                    tracker.add_page(
                        space_id,
                        RoundStatusPage {
                            label: entry.label.clone(),
                            title: if entry.title.is_empty() {
                                entry.url.clone()
                            } else {
                                entry.title.clone()
                            },
                            target_id: entry.tab_id.clone(),
                            opened_by: entry.opened_by,
                            created_in_task: true,
                        },
                    );
                    (pop, entry, adopted.map(|a| a.backend))
                };
            let mut switched = false;
            if *auto_switch {
                if let Some(new_backend) = pre_adopted_backend {
                    if let Some(th) = tab_host {
                        th.on_active_tab_changed(&super::ResolvedRunTab {
                            info: BrowserRunTabInfo {
                                tab_id: entry.tab_id.clone(),
                                label: entry.label.clone(),
                                url: entry.url.clone(),
                                title: entry.title.clone(),
                                opener_tab_id: entry.opener_tab_id.clone(),
                                cef_tab_id: entry.cef_tab_id,
                                active: true,
                                opened_by: entry.opened_by,
                            },
                            backend: Arc::clone(&new_backend),
                        })
                        .await;
                    }
                    switched_backend = Some((entry.label.clone(), entry.tab_id.clone(), new_backend));
                    switched = true;
                } else if let (Some((host, _)), Some(cid)) =
                    (backend.cef_surface_target(), entry.cef_tab_id)
                {
                    host.focus_tab(cid);
                    let next_backend = build_cef_tab_backend(Arc::clone(&host), cid, backend);
                    switched_backend = Some((entry.label.clone(), entry.tab_id.clone(), next_backend));
                    switched = true;
                } else if let Some(th) = tab_host {
                    let q = BrowserRunTabQuery {
                        label: Some(entry.label.clone()),
                        target_id: Some(entry.tab_id.clone()),
                        ..BrowserRunTabQuery::default()
                    };
                    if let Ok(resolved) = th.switch_tab(&q).await {
                        th.on_active_tab_changed(&resolved).await;
                        switched_backend = Some((
                            entry.label.clone(),
                            resolved.info.tab_id.clone(),
                            resolved.backend,
                        ));
                        switched = true;
                    }
                }
            }
            detail = Some(if switched {
                format!("popup {} ({}) [switched]", entry.label, entry.url)
            } else {
                format!("popup {} ({})", entry.label, entry.url)
            });
            value = Some(json!({
                "label": entry.label,
                "tab_id": entry.tab_id,
                "target_id": pop.target_id,
                "cef_tab_id": entry.cef_tab_id,
                "url": if entry.url.is_empty() { pop.url } else { entry.url },
                "title": if entry.title.is_empty() { pop.title } else { entry.title },
                "opener_target_id": pop.opener_target_id,
                "switched": switched,
            }));
        }
        BrowserRunStepAction::WaitForNetworkIdle {
            idle_ms,
            timeout_ms,
        } => {
            let idle = idle_ms.unwrap_or(DEFAULT_NETWORK_IDLE_MS).clamp(100, 10_000);
            let t = timeout_ms.unwrap_or(DEFAULT_WAIT_TIMEOUT_MS).min(30_000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(t.max(1));
            let is_ws_real = backend
                .cdp_bridge()
                .is_some_and(|b| b.transport().is_real_browser_transport());
            let mut quiet_since: Option<Instant> = None;
            let mut poll_iter: u32 = 0;
            loop {
                if guard.is_cancelled().await {
                    return Err(BotBrowserError::ControlCancelled(format!(
                        "cancelled during wait_for_network_idle at step {step_index}"
                    )));
                }
                if is_ws_real && poll_iter % 3 == 0 {
                    let _ = tokio::time::timeout(Duration::from_millis(250), backend.current_url())
                        .await;
                }
                poll_iter = poll_iter.wrapping_add(1);
                let inflight = backend.inflight_network_count();
                if inflight == 0 {
                    let qs = *quiet_since.get_or_insert_with(Instant::now);
                    if qs.elapsed() >= Duration::from_millis(idle) {
                        detail = Some(format!("network_idle_{idle}ms"));
                        break;
                    }
                } else {
                    quiet_since = None;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(BotBrowserError::Cdp(format!(
                        "timed out after {t}ms waiting for network idle ({inflight} requests still in flight)"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        BrowserRunStepAction::ExtractText { locator } => {
            let loc = interpolate_locator(locator, vars);
            let text = backend.extract_text_locator(&loc).await?;
            value = Some(Value::String(text));
            let key = step
                .save_as
                .clone()
                .unwrap_or_else(|| format!("extract_{step_index}"));
            recorded_action = Some(RecordedActionKind::ExtractText {
                locator: loc,
                output_key: key,
            });
        }
        BrowserRunStepAction::EvalReadonly { expression } => {
            let expr = interpolate_vars(expression, vars);
            let res = backend.evaluate_readonly_isolated(&expr).await?;
            value = Some(res.value);
        }
        BrowserRunStepAction::PageFetch {
            url: fetch_url,
            method,
            headers,
            body,
        } => {
            let resolved_url = interpolate_vars(fetch_url, vars);
            let resolved_body = body.as_deref().map(|b| interpolate_vars(b, vars));
            let resp = backend
                .page_fetch(
                    &resolved_url,
                    method.as_deref().unwrap_or("GET"),
                    headers,
                    resolved_body.as_deref(),
                )
                .await?;
            value = Some(serde_json::to_value(&resp).unwrap_or(Value::Null));
            detail = Some(format!("status={}", resp.status));
        }
        BrowserRunStepAction::AssertVisible { locator } => {
            let loc = interpolate_locator(locator, vars);
            let out = backend.wait_for_locator(&loc, 1_500).await?;
            cursor_x = out.x;
            cursor_y = out.y;
            recorded_action = Some(RecordedActionKind::AssertVisible { locator: loc });
        }
        BrowserRunStepAction::AssertText {
            locator,
            expected,
            exact,
        } => {
            let loc = interpolate_locator(locator, vars);
            let want = interpolate_vars(expected, vars);
            let actual = backend.extract_text_locator(&loc).await?;
            let matched = if *exact {
                actual.trim() == want.trim()
            } else {
                actual.contains(&want)
            };
            if !matched {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "assert_text failed: expected '{}' (exact={exact}), got '{}'",
                    want, actual
                )));
            }
            value = Some(Value::String(actual));
            recorded_action = Some(RecordedActionKind::AssertTextContains {
                locator: loc,
                expected: want,
            });
        }
        BrowserRunStepAction::Snapshot { options } => {
            let snap = backend.snapshot_dom_with_options(options).await?;
            url = Some(snap.url.clone());
            detail = Some(format!(
                "rev={} elements={}",
                snap.snapshot_rev,
                snap.interactive_elements.len()
            ));
            snapshot = Some(snap);
        }
        BrowserRunStepAction::Screenshot { full_page } => {
            let png = if *full_page {
                if let Some(bridge) = backend.cdp_bridge() {
                    bridge.capture_screenshot_png(true).await?
                } else {
                    backend.capture_screenshot().await?
                }
            } else {
                backend.capture_screenshot().await?
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
            detail = Some(format!("bytes={}", png.len()));
            screenshot_b64 = Some(b64);
            recorded_action = Some(RecordedActionKind::Screenshot {
                name: None,
                full_page: Some(*full_page),
            });
        }
        BrowserRunStepAction::NewTab { url: tab_url } => {
            let target_url = match tab_url.as_deref() {
                Some(raw) if !raw.trim().is_empty() => {
                    let rendered = interpolate_vars(raw, vars);
                    let (canon, _) = validate_and_canonicalize_navigation_url(&rendered, None, &[])?;
                    Some(canon)
                }
                _ => None,
            };
            if let Some(th) = tab_host {
                let opened = th.open_tab(target_url.as_deref()).await?;
                let label = if !opened.info.label.trim().is_empty()
                    && !tab_registry.tabs.iter().any(|t| t.label == opened.info.label)
                {
                    opened.info.label.clone()
                } else {
                    tab_registry.alloc_label()
                };
                let entry = RunTabEntry {
                    label: label.clone(),
                    tab_id: opened.info.tab_id.clone(),
                    cef_tab_id: opened.info.cef_tab_id,
                    url: opened.info.url.clone(),
                    title: opened.info.title.clone(),
                    opener_tab_id: Some(tab_registry.active_tab_id.clone()),
                    opened_by: opened.info.opened_by,
                };
                tab_registry.tabs.push(entry);
                tracker.add_page(
                    space_id,
                    RoundStatusPage {
                        label: label.clone(),
                        title: if opened.info.title.is_empty() {
                            opened.info.url.clone()
                        } else {
                            opened.info.title.clone()
                        },
                        target_id: opened.info.tab_id.clone(),
                        opened_by: opened.info.opened_by,
                        created_in_task: true,
                    },
                );
                th.on_active_tab_changed(&opened).await;
                url = (!opened.info.url.is_empty()).then(|| opened.info.url.clone());
                value = Some(json!({
                    "label": label,
                    "tab_id": opened.info.tab_id,
                    "cef_tab_id": opened.info.cef_tab_id,
                    "url": opened.info.url,
                    "title": opened.info.title,
                }));
                detail = Some(format!("opened {label} (tab_id={})", opened.info.tab_id));
                switched_backend = Some((label, opened.info.tab_id, opened.backend));
            } else {
                let Some((host, _)) = backend.cef_surface_target() else {
                    return Err(BotBrowserError::Unsupported(
                        "new_tab requires a multi-tab CEF host or BrowserRunTabHost".to_string(),
                    ));
                };
                let open_url = target_url.unwrap_or_else(|| "about:blank".to_string());
                let tid = host.open_tab(&open_url, false, true);
                let label = tab_registry.alloc_label();
                let tab_id_str = format!("cef-tab-{tid}");
                tab_registry.tabs.push(RunTabEntry {
                    label: label.clone(),
                    tab_id: tab_id_str.clone(),
                    cef_tab_id: Some(tid),
                    url: open_url.clone(),
                    title: String::new(),
                    opener_tab_id: Some(tab_registry.active_tab_id.clone()),
                    opened_by: PageOrigin::Agent,
                });
                tracker.add_page(
                    space_id,
                    RoundStatusPage {
                        label: label.clone(),
                        title: open_url.clone(),
                        target_id: tab_id_str.clone(),
                        opened_by: PageOrigin::Agent,
                        created_in_task: true,
                    },
                );
                host.focus_tab(tid);
                let next_backend = build_cef_tab_backend(Arc::clone(&host), tid, backend);
                url = Some(open_url.clone());
                value = Some(json!({
                    "label": label,
                    "tab_id": tab_id_str,
                    "cef_tab_id": tid,
                    "url": open_url,
                }));
                detail = Some(format!("opened {label} (tab_id={tid})"));
                switched_backend = Some((label, tab_id_str, next_backend));
            }
        }
        BrowserRunStepAction::SwitchTab {
            label,
            target_id,
            index,
            url: match_url,
            title: match_title,
        } => {
            // Sync any newly opened tabs/popups before resolving!
            if let Some(th) = tab_host {
                let live_tabs = th.list_tabs().await;
                tab_registry.sync_from_host_tabs(live_tabs);
            }
            if let Some((ref host, cur_tid)) = backend.cef_surface_target() {
                tab_registry.sync_from_cef_host(host, Some(cur_tid));
            }
            let query = BrowserRunTabQuery {
                label: label.as_deref().map(|s| interpolate_vars(s, vars)),
                target_id: target_id.as_deref().map(|s| interpolate_vars(s, vars)),
                index: *index,
                url: match_url.as_deref().map(|s| interpolate_vars(s, vars)),
                title: match_title.as_deref().map(|s| interpolate_vars(s, vars)),
            };
            if let Some(th) = tab_host {
                // Prefer resolving through RunTabRegistry first so local labels (`p1`, `p2`,
                // `latest`, `popup`, `opener`) map cleanly to the host's authoritative tab_id.
                let host_query = if let Some(local_entry) = tab_registry.resolve(&query) {
                    BrowserRunTabQuery {
                        label: Some(local_entry.label),
                        target_id: Some(local_entry.tab_id),
                        index: None,
                        url: None,
                        title: None,
                    }
                } else {
                    query.clone()
                };
                match th.switch_tab(&host_query).await {
                    Ok(resolved) => {
                        let local_label = tab_registry
                            .tabs
                            .iter()
                            .find(|t| t.tab_id == resolved.info.tab_id)
                            .map(|t| t.label.clone())
                            .unwrap_or_else(|| {
                                let l = if !resolved.info.label.trim().is_empty()
                                    && !tab_registry
                                        .tabs
                                        .iter()
                                        .any(|t| t.label == resolved.info.label)
                                {
                                    resolved.info.label.clone()
                                } else {
                                    tab_registry.alloc_label()
                                };
                                tab_registry.tabs.push(RunTabEntry {
                                    label: l.clone(),
                                    tab_id: resolved.info.tab_id.clone(),
                                    cef_tab_id: resolved.info.cef_tab_id,
                                    url: resolved.info.url.clone(),
                                    title: resolved.info.title.clone(),
                                    opener_tab_id: resolved.info.opener_tab_id.clone(),
                                    opened_by: resolved.info.opened_by,
                                });
                                l
                            });
                        th.on_active_tab_changed(&resolved).await;
                        let new_url = if !resolved.info.url.is_empty() {
                            Some(resolved.info.url.clone())
                        } else {
                            resolved.backend.current_url().await.ok()
                        };
                        let new_title = if !resolved.info.title.is_empty() {
                            resolved.info.title.clone()
                        } else {
                            resolved.backend.page_title().await.unwrap_or_default()
                        };
                        tracker.add_page(
                            space_id,
                            RoundStatusPage {
                                label: local_label.clone(),
                                title: if new_title.is_empty() {
                                    new_url.clone().unwrap_or_default()
                                } else {
                                    new_title.clone()
                                },
                                target_id: resolved.info.tab_id.clone(),
                                opened_by: resolved.info.opened_by,
                                created_in_task: true,
                            },
                        );
                        url = new_url.clone();
                        value = Some(json!({
                            "label": local_label,
                            "tab_id": resolved.info.tab_id,
                            "cef_tab_id": resolved.info.cef_tab_id,
                            "url": new_url,
                            "title": new_title,
                        }));
                        detail = Some(format!(
                            "switched to {local_label} (tab_id={})",
                            resolved.info.tab_id
                        ));
                        switched_backend =
                            Some((local_label, resolved.info.tab_id, resolved.backend));
                    }
                    Err(err) => {
                        let available = tab_registry.describe_available();
                        return Err(BotBrowserError::ScriptReplay(format!(
                            "switch_tab could not resolve target tab ({err}); available tabs: [{available}]"
                        )));
                    }
                }
            } else {
                let Some((host, _)) = backend.cef_surface_target() else {
                    return Err(BotBrowserError::Unsupported(
                        "switch_tab requires a multi-tab CEF host or BrowserRunTabHost".to_string(),
                    ));
                };
                let Some(entry) = tab_registry.resolve(&query) else {
                    let available = tab_registry.describe_available();
                    return Err(BotBrowserError::ScriptReplay(format!(
                        "switch_tab could not resolve target tab; available tabs: [{available}]"
                    )));
                };
                let Some(tid) = entry
                    .cef_tab_id
                    .or_else(|| parse_cef_tab_id(&entry.tab_id))
                else {
                    let available = tab_registry.describe_available();
                    return Err(BotBrowserError::ScriptReplay(format!(
                        "switch_tab matched '{}' without a live CEF tab id; available tabs: [{available}]",
                        entry.label
                    )));
                };
                host.focus_tab(tid);
                let next_backend = build_cef_tab_backend(Arc::clone(&host), tid, backend);
                let live_tab = host.tab(tid);
                let new_url = live_tab
                    .as_ref()
                    .map(|t| t.url.clone())
                    .filter(|u| !u.is_empty())
                    .or_else(|| (!entry.url.is_empty()).then(|| entry.url.clone()));
                let new_title = live_tab
                    .as_ref()
                    .map(|t| t.title.clone())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| entry.title.clone());
                tracker.add_page(
                    space_id,
                    RoundStatusPage {
                        label: entry.label.clone(),
                        title: if new_title.is_empty() {
                            new_url.clone().unwrap_or_default()
                        } else {
                            new_title.clone()
                        },
                        target_id: entry.tab_id.clone(),
                        opened_by: entry.opened_by,
                        created_in_task: true,
                    },
                );
                url = new_url.clone();
                value = Some(json!({
                    "label": entry.label,
                    "tab_id": entry.tab_id,
                    "cef_tab_id": tid,
                    "url": new_url,
                    "title": new_title,
                }));
                detail = Some(format!("switched to {} (tab_id={tid})", entry.label));
                switched_backend = Some((entry.label, entry.tab_id, next_backend));
            }
        }
        BrowserRunStepAction::CloseTab { label, target_id } => {
            if let Some(th) = tab_host {
                let live_tabs = th.list_tabs().await;
                tab_registry.sync_from_host_tabs(live_tabs);
            }
            if let Some((ref host, cur_tid)) = backend.cef_surface_target() {
                tab_registry.sync_from_cef_host(host, Some(cur_tid));
            }
            let query = BrowserRunTabQuery {
                label: label.as_deref().map(|s| interpolate_vars(s, vars)),
                target_id: target_id.as_deref().map(|s| interpolate_vars(s, vars)),
                ..BrowserRunTabQuery::default()
            };
            if let Some(th) = tab_host {
                let host_query = if let Some(local_entry) = tab_registry.resolve(&query) {
                    BrowserRunTabQuery {
                        label: Some(local_entry.label),
                        target_id: Some(local_entry.tab_id),
                        ..BrowserRunTabQuery::default()
                    }
                } else {
                    query
                };
                let closed = th.close_tab(&host_query).await?;
                let removed_label = tab_registry
                    .tabs
                    .iter()
                    .find(|t| t.tab_id == closed.tab_id)
                    .map(|t| t.label.clone())
                    .unwrap_or_else(|| closed.label.clone());
                let closed_was_active = tab_registry.active_tab_id == closed.tab_id;
                tab_registry.tabs.retain(|t| t.tab_id != closed.tab_id);
                tracker.remove_page(space_id, &removed_label);
                if closed_was_active {
                    if let Some(fallback) = tab_registry.tabs.last().cloned() {
                        let fq = BrowserRunTabQuery {
                            target_id: Some(fallback.tab_id.clone()),
                            ..BrowserRunTabQuery::default()
                        };
                        if let Ok(resolved) = th.switch_tab(&fq).await {
                            th.on_active_tab_changed(&resolved).await;
                            switched_backend = Some((
                                fallback.label,
                                resolved.info.tab_id,
                                resolved.backend,
                            ));
                        }
                    }
                }
                value = Some(json!({
                    "closed": true,
                    "label": removed_label,
                    "tab_id": closed.tab_id,
                }));
                detail = Some(format!("closed {removed_label}"));
            } else {
                let Some((host, _)) = backend.cef_surface_target() else {
                    return Err(BotBrowserError::Unsupported(
                        "close_tab requires a multi-tab CEF host or BrowserRunTabHost".to_string(),
                    ));
                };
                let Some(entry) = tab_registry.resolve(&query) else {
                    let available = tab_registry.describe_available();
                    return Err(BotBrowserError::ScriptReplay(format!(
                        "close_tab could not resolve target tab; available tabs: [{available}]"
                    )));
                };
                let Some(tid) = entry
                    .cef_tab_id
                    .or_else(|| parse_cef_tab_id(&entry.tab_id))
                else {
                    return Err(BotBrowserError::ScriptReplay(format!(
                        "close_tab matched '{}' without a live CEF tab id",
                        entry.label
                    )));
                };
                host.close_tab(tid);
                let closed_was_active = tab_registry.active_tab_id == entry.tab_id;
                tab_registry
                    .tabs
                    .retain(|t| t.cef_tab_id != Some(tid) && t.tab_id != entry.tab_id);
                tracker.remove_page(space_id, &entry.label);
                if closed_was_active {
                    if let Some(fallback) = tab_registry.tabs.last().cloned() {
                        if let Some(ftid) = fallback.cef_tab_id {
                            host.focus_tab(ftid);
                            let next_backend =
                                build_cef_tab_backend(Arc::clone(&host), ftid, backend);
                            switched_backend =
                                Some((fallback.label, fallback.tab_id, next_backend));
                        }
                    }
                }
                value = Some(json!({
                    "closed": true,
                    "label": entry.label,
                    "tab_id": entry.tab_id,
                    "cef_tab_id": tid,
                }));
                detail = Some(format!("closed {}", entry.label));
            }
        }
        BrowserRunStepAction::ForEach { .. } | BrowserRunStepAction::IfVar { .. } => {
            return Err(BotBrowserError::ScriptReplay(
                "control-flow step must be handled by BrowserRunEngine dispatcher".to_string(),
            ));
        }
    }

    let opener_label_for_popups = tab_registry.active_label.clone();
    let opener_tab_id_for_popups = tab_registry.active_tab_id.clone();
    if let Some((ref new_label, ref new_tab_id, _)) = switched_backend {
        tab_registry.active_label = new_label.clone();
        tab_registry.active_tab_id = new_tab_id.clone();
        tracker.mark_page_observed(space_id, new_tab_id);
    }

    let effective_backend: &dyn BrowserSessionBackend = switched_backend
        .as_ref()
        .map(|(_, _, b)| b.as_ref())
        .unwrap_or(backend);

    if url.is_none() {
        url = effective_backend.current_url().await.ok();
    }
    tab_registry.update_active_metadata(url.as_deref(), None);

    // Collect popups from BOTH `backend.take_recent_popups()` AND any newly adopted child tabs on
    // `CefEngineHost` so clicking a popup button ALWAYS registers the popup into `tab_registry`.
    let mut raw_popups = backend.take_recent_popups();
    let host_pair = backend.cef_surface_target();
    if let Some((ref host, cur_cef_tid)) = host_pair {
        for child in host.child_tabs(cur_cef_tid) {
            let already_tracked = tab_registry
                .tabs
                .iter()
                .any(|t| t.cef_tab_id == Some(child.id));
            let already_in_raw = raw_popups
                .iter()
                .any(|p| parse_cef_tab_id(&p.target_id) == Some(child.id));
            if !already_tracked && !already_in_raw {
                raw_popups.push(PopupEvent {
                    target_id: format!("cef-tab-{}", child.id),
                    url: child.url,
                    title: child.title,
                    opener_target_id: Some(format!("cef-tab-{cur_cef_tid}")),
                    opener_frame_id: None,
                    opened_at_ms: chrono::Utc::now().timestamp_millis(),
                });
            }
        }
    }

    let mut popups = Vec::with_capacity(raw_popups.len());
    for pop in raw_popups {
        let adopted = if let Some(th) = tab_host {
            th.adopt_popup(&opener_tab_id_for_popups, &pop).await
        } else {
            None
        };
        let entry = tab_registry.upsert_popup(
            &pop,
            host_pair.as_ref().map(|(h, _)| h.as_ref()),
            host_pair.as_ref().map(|(_, tid)| *tid),
            adopted.as_ref().map(|a| &a.info),
        );
        let entry_summary = if entry.url.is_empty() {
            format!("{} (tab_id={})", entry.label, entry.tab_id)
        } else {
            format!("{} (tab_id={}, url={})", entry.label, entry.tab_id, entry.url)
        };
        popups.push(entry_summary);
        tracker.add_page(
            space_id,
            RoundStatusPage {
                label: entry.label.clone(),
                title: if entry.title.is_empty() {
                    entry.url.clone()
                } else {
                    entry.title.clone()
                },
                target_id: entry.tab_id.clone(),
                opened_by: entry.opened_by,
                created_in_task: true,
            },
        );
        tracker.record_unhandled_page(UnhandledPageNotice {
            space_id,
            target_id: entry.tab_id.clone(),
            label: entry.label.clone(),
            opener_label: Some(opener_label_for_popups.clone()),
            url: (!entry.url.is_empty()).then(|| entry.url.clone()),
        });
        tab_registry.pending_popups.push_back((pop, entry));
    }
    let dialog = effective_backend.active_js_dialog().map(|d| d.summary());

    let transient_events = effective_backend.host_observer_events_since(*last_obs_seq, 8);
    if let Some(max_seq) = transient_events.iter().map(|e| e.seq).max() {
        *last_obs_seq = (*last_obs_seq).max(max_seq);
    }

    let duration_ms = started.elapsed().as_millis() as u64;
    Ok(StepExecutionOutput {
        receipt: ActionReceipt {
            step_index,
            action: action_name,
            ok: true,
            duration_ms,
            url,
            detail,
            saved_var: None,
            value,
            popups,
            dialog,
            transient_events,
        },
        cursor_x,
        cursor_y,
        snapshot,
        screenshot_b64,
        recorded_action,
        switched_backend,
    })
}

fn build_cef_tab_backend(
    host: Arc<CefEngineHost>,
    tab_id: u64,
    source_backend: &dyn BrowserSessionBackend,
) -> Arc<dyn BrowserSessionBackend> {
    let next = CefEngineBackend::new(host, tab_id);
    if let Some(sb) = source_backend.bound_sandbox() {
        next.set_sandbox(Some(sb));
    }
    Arc::new(next)
}

async fn wait_for_url_cancellable(
    backend: &dyn BrowserSessionBackend,
    guard: &dyn BrowserRunGuard,
    step_index: usize,
    pattern: &str,
    timeout_ms: u64,
) -> Result<String, BotBrowserError> {
    if guard.is_cancelled().await {
        return Err(BotBrowserError::ControlCancelled(format!(
            "cancelled during wait_for_url at step {step_index}"
        )));
    }
    let cancel_fut = async {
        loop {
            tokio::time::sleep(Duration::from_millis(60)).await;
            if guard.is_cancelled().await {
                break;
            }
        }
    };
    tokio::select! {
        res = backend.wait_for_url_match(pattern, timeout_ms) => res,
        _ = cancel_fut => Err(BotBrowserError::ControlCancelled(format!(
            "cancelled during wait_for_url at step {step_index}"
        ))),
    }
}
