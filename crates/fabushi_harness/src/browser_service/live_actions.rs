//! Execution handlers (`browser.tabs`, `browser.snapshot`, `browser.run`, `browser.js`/`browser.code`,
//! and `browser.emergency_stop`) for [`LiveBrowserRpcService`].

use std::time::Duration;

use bot_browser::backend::BrowserSessionBackend;
use bot_browser::browser_run::{BrowserRunEngine, NoopBrowserRunGuard};
use bot_browser::code_runner::BrowserCodeRequest;
use bot_browser::extension_protocol::ExtBrowserCommand;
use bot_browser::page_ledger::PageOrigin;
use serde_json::{Value, json};

use super::live::{LiveBrowserRpcService, NO_BROWSER_REMEDIATION};
use super::rpc::{
    parse_chrome_tab_selector, parse_emergency_stop_params, parse_js_params, parse_run_params,
    parse_snapshot_params, parse_tabs_params,
};
use super::types::{BrowserRpcContext, BrowserRpcError, BrowserTabsAction};

impl LiveBrowserRpcService {
    pub(super) async fn handle_tabs(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_tabs_params(params)?;
        let member_id = self.effective_member(ctx);
        let timeout = parsed.timeout_ms.map(Duration::from_millis);

        match parsed.action {
            BrowserTabsAction::List => {
                let include_cef = parsed.source.as_deref() != Some("extension");
                let include_ext = parsed.source.as_deref() != Some("cef");
                let mut tabs = Vec::new();
                if include_cef {
                    let (spaces, _) = self.spaces.list_spaces();
                    for sp in spaces {
                        if parsed.space_id.is_some_and(|want| want != sp.numeric_id) {
                            continue;
                        }
                        for t in sp.tabs {
                            tabs.push(json!({
                                "space_id": sp.space_id,
                                "profile_id": sp.profile_id,
                                "label": t.label,
                                "tab_id": t.target_id,
                                "opened_by": t.opened_by,
                                "active": t.active,
                                "source": t.source,
                            }));
                        }
                    }
                }
                let ext_status = if include_ext {
                    self.extension_hub
                        .as_ref()
                        .map(|hub| hub.member_status(member_id))
                } else {
                    None
                };
                if let Some(ref st) = ext_status {
                    for et in &st.shared_tabs {
                        tabs.push(json!({
                            "tab_id": et.namespaced_tab_id,
                            "chrome_tab_id": et.tab.tab_id,
                            "session_id": et.session_id,
                            "url": et.tab.url,
                            "title": et.tab.title,
                            "active": et.tab.active,
                            "source": "extension",
                        }));
                    }
                }
                let round_status_line = self.spaces.format_round_status_line(parsed.space_id);
                Ok(json!({
                    "ok": true,
                    "action": "list",
                    "tabs": tabs,
                    "sessions": ext_status.as_ref().map(|s| &s.sessions),
                    "cef_available": self.orchestrator.is_some(),
                    "round_status_line": round_status_line,
                }))
            }
            BrowserTabsAction::Open => {
                let raw_url = parsed.url.as_deref().expect("validated by parse_tabs_params");
                let canonical = self.validate_public_url(raw_url, member_id).await?;
                let effective_profile_id = parsed.profile_id.clone().or_else(|| {
                    parsed
                        .space_id
                        .or_else(|| self.spaces.active_space_id())
                        .and_then(|sid| self.spaces.space_profile_id(sid))
                });
                if effective_profile_id.is_some() && parsed.source.as_deref() == Some("extension") {
                    return Err(BrowserRpcError::InvalidArgument(
                        "fingerprint profiles run exclusively in isolated built-in CEF hosts and cannot be opened in Chrome extension tabs"
                            .to_string(),
                    ));
                }
                let prefer_ext = effective_profile_id.is_none()
                    && (parsed.source.as_deref() == Some("extension")
                        || (self.orchestrator.is_none()
                            && self
                                .extension_hub
                                .as_ref()
                                .is_some_and(|h| h.member_status(member_id).connected)));

                if prefer_ext {
                    let hub = self.extension_hub.as_ref().ok_or_else(|| {
                        BrowserRpcError::unavailable(
                            "No Chrome extension hub is configured on this host.",
                            NO_BROWSER_REMEDIATION,
                        )
                    })?;
                    let outcome = hub
                        .execute_command(
                            member_id,
                            parsed.session_id.as_deref(),
                            ExtBrowserCommand::Open {
                                url: canonical.clone(),
                            },
                            timeout,
                        )
                        .await
                        .map_err(Self::map_bot_error)?;
                    return Ok(json!({
                        "ok": outcome.ok,
                        "action": "open",
                        "source": "extension",
                        "url": canonical,
                        "outcome": outcome,
                        "round_status_line": self.spaces.format_round_status_line(parsed.space_id),
                    }));
                }

                let Some(orch) = &self.orchestrator else {
                    return Err(BrowserRpcError::unavailable(
                        "Cannot open browser tab: neither built-in CEF engine nor a connected Chrome extension session is available.",
                        NO_BROWSER_REMEDIATION,
                    ));
                };
                let existing_space_id = parsed.space_id.or_else(|| self.spaces.active_space_id());
                let target_id = match existing_space_id {
                    Some(id) => format!("space-{id}-tab-{}", uuid::Uuid::new_v4().simple()),
                    None => format!("space-tab-{}", uuid::Uuid::new_v4().simple()),
                };
                if let Some(ref pid) = effective_profile_id {
                    self.profiles
                        .prepare_profile_session(ctx, pid, Some(orch), &target_id)
                        .await?;
                }
                let nav = orch
                    .browser_navigate(&target_id, &canonical)
                    .await
                    .map_err(Self::map_bot_error)?;
                let (space_id, tab) = match existing_space_id {
                    Some(id) => {
                        let tab = self.spaces.add_tab(id, &target_id, PageOrigin::Agent)?;
                        (id, tab)
                    }
                    None => {
                        let created = self.spaces.create_space_with_profile(
                            None,
                            Some(&target_id),
                            effective_profile_id.clone(),
                        )?;
                        let space_id = created.numeric_id;
                        let tab = created
                            .tabs
                            .into_iter()
                            .find(|t| t.target_id == target_id)
                            .unwrap_or_else(|| super::types::SpaceTabSummary {
                                label: "p1".to_string(),
                                target_id: target_id.clone(),
                                opened_by: "agent".to_string(),
                                url: None,
                                title: None,
                                active: true,
                                source: "cef".to_string(),
                            });
                        (space_id, tab)
                    }
                };
                Ok(json!({
                    "ok": true,
                    "action": "open",
                    "source": "cef",
                    "space_id": format!("sp_{space_id}"),
                    "profile_id": effective_profile_id,
                    "tab": tab,
                    "navigation": nav,
                    "round_status_line": self.spaces.format_round_status_line(Some(space_id)),
                }))
            }
            BrowserTabsAction::Close => {
                let raw_tab = parsed
                    .tab_id
                    .as_deref()
                    .expect("validated by parse_tabs_params");
                let is_chrome = raw_tab.starts_with("chrome:");
                if is_chrome
                    || parsed.source.as_deref() == Some("extension")
                    || (parsed.space_id.is_none()
                        && self.orchestrator.is_none()
                        && self
                            .extension_hub
                            .as_ref()
                            .is_some_and(|h| h.member_status(member_id).connected))
                {
                    let hub = self.extension_hub.as_ref().ok_or_else(|| {
                        BrowserRpcError::unavailable(
                            "Chrome extension bridge is not available on this host.",
                            NO_BROWSER_REMEDIATION,
                        )
                    })?;
                    let (tid, ntid) = parse_chrome_tab_selector(raw_tab).ok_or_else(|| {
                        BrowserRpcError::InvalidArgument(format!(
                            "invalid Chrome tab_id '{raw_tab}'"
                        ))
                    })?;
                    let cmd = ExtBrowserCommand::CloseTab { tab_id: tid };
                    let outcome = match ntid.as_deref() {
                        Some(ns) => {
                            hub.execute_on_namespaced_tab(member_id, ns, cmd, timeout)
                                .await
                        }
                        None => {
                            hub.execute_command(
                                member_id,
                                parsed.session_id.as_deref(),
                                cmd,
                                timeout,
                            )
                            .await
                        }
                    }
                    .map_err(Self::map_bot_error)?;
                    return Ok(json!({
                        "ok": outcome.ok,
                        "action": "close",
                        "source": "extension",
                        "outcome": outcome,
                        "round_status_line": self.spaces.format_round_status_line(parsed.space_id),
                    }));
                }

                let sid = parsed
                    .space_id
                    .or_else(|| self.spaces.active_space_id())
                    .ok_or_else(|| {
                        BrowserRpcError::InvalidArgument(
                            "closing a CEF tab requires 'space_id' or an active TaskSpace"
                                .to_string(),
                        )
                    })?;
                let closed = self.spaces.close_tab(sid, raw_tab)?;
                if let Some(orch) = &self.orchestrator {
                    let _ = orch.close_session(&closed.target_id).await;
                }
                Ok(json!({
                    "ok": true,
                    "action": "close",
                    "source": "cef",
                    "space_id": format!("sp_{sid}"),
                    "closed_tab": closed,
                    "round_status_line": self.spaces.format_round_status_line(Some(sid)),
                }))
            }
            BrowserTabsAction::Switch => {
                let raw_tab = parsed
                    .tab_id
                    .as_deref()
                    .expect("validated by parse_tabs_params");
                if raw_tab.starts_with("chrome:") {
                    if let Some(hub) = &self.extension_hub {
                        let shared = hub.list_shared_tabs_for_member(member_id);
                        if let Some(found) = shared.into_iter().find(|t| {
                            t.namespaced_tab_id == raw_tab || t.tab.tab_id.to_string() == raw_tab
                        }) {
                            return Ok(json!({
                                "ok": true,
                                "action": "switch",
                                "source": "extension",
                                "tab_id": found.namespaced_tab_id,
                                "active_tab": found,
                                "round_status_line": self.spaces.format_round_status_line(parsed.space_id),
                            }));
                        }
                    }
                    return Err(BrowserRpcError::NotFound(format!(
                        "shared Chrome extension tab '{raw_tab}' not found"
                    )));
                }
                if let Some(sid) = parsed.space_id.or_else(|| self.spaces.active_space_id()) {
                    let tab = self.spaces.switch_tab(sid, raw_tab)?;
                    return Ok(json!({
                        "ok": true,
                        "action": "switch",
                        "space_id": format!("sp_{sid}"),
                        "active_tab": tab,
                        "round_status_line": self.spaces.format_round_status_line(Some(sid)),
                    }));
                }
                if let Some(hub) = &self.extension_hub {
                    let shared = hub.list_shared_tabs_for_member(member_id);
                    if let Some(found) = shared
                        .into_iter()
                        .find(|t| t.namespaced_tab_id == raw_tab || t.tab.tab_id.to_string() == raw_tab)
                    {
                        return Ok(json!({
                            "ok": true,
                            "action": "switch",
                            "source": "extension",
                            "tab_id": found.namespaced_tab_id,
                            "active_tab": found,
                            "round_status_line": self.spaces.format_round_status_line(None),
                        }));
                    }
                }
                Err(BrowserRpcError::NotFound(format!(
                    "tab '{raw_tab}' not found in any active TaskSpace or shared Chrome session"
                )))
            }
        }
    }

    pub(super) async fn handle_snapshot(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_snapshot_params(params)?;
        let member_id = self.effective_member(ctx);
        let is_chrome_tab = parsed
            .tab_id
            .as_deref()
            .is_some_and(|t| t.starts_with("chrome:"));

        if is_chrome_tab || (self.orchestrator.is_none() && parsed.space_id.is_none()) {
            if let Some(hub) = &self.extension_hub {
                let timeout = parsed.timeout_ms.map(Duration::from_millis);
                let resolved = if let Some(ref raw_tab) = parsed.tab_id {
                    parse_chrome_tab_selector(raw_tab)
                } else {
                    let shared = hub.list_shared_tabs_for_member(member_id);
                    shared
                        .iter()
                        .find(|t| t.tab.active)
                        .or(shared.first())
                        .map(|t| (t.tab.tab_id, Some(t.namespaced_tab_id.clone())))
                };
                if let Some((tid, ntid)) = resolved {
                    let cmd = ExtBrowserCommand::Snapshot {
                        tab_id: tid,
                        scope: Some(parsed.scope_name.clone()),
                        all_frames: parsed.all_frames,
                    };
                    let outcome = match ntid.as_deref() {
                        Some(ns) => {
                            hub.execute_on_namespaced_tab(member_id, ns, cmd, timeout)
                                .await
                        }
                        None => {
                            hub.execute_command(
                                member_id,
                                parsed.session_id.as_deref(),
                                cmd,
                                timeout,
                            )
                            .await
                        }
                    }
                    .map_err(Self::map_bot_error)?;
                    return Ok(json!({
                        "ok": outcome.ok,
                        "source": "extension",
                        "scope": parsed.scope_name,
                        "all_frames": parsed.all_frames,
                        "snapshot": outcome.data,
                        "facts": outcome.facts,
                        "error_code": outcome.error_code,
                        "error_message": outcome.error_message,
                        "round_status_line": self.spaces.format_round_status_line(parsed.space_id),
                    }));
                }
            }
        }

        let Some(orch) = &self.orchestrator else {
            return Err(BrowserRpcError::unavailable(
                "Cannot capture browser snapshot: no CEF engine attached and no shared Chrome extension tab is connected.",
                NO_BROWSER_REMEDIATION,
            ));
        };
        let session_id = self
            .spaces
            .resolve_orchestrator_session_id(parsed.space_id, parsed.tab_id.as_deref());
        let backend = orch
            .ensure_session_backend(&session_id, None)
            .await
            .map_err(Self::map_bot_error)?;
        let mut capture_opts = parsed.options.clone();
        if parsed.all_frames {
            capture_opts.include_ax_tree = true;
        }
        let snapshot = backend
            .snapshot_dom_with_options(&capture_opts)
            .await
            .map_err(Self::map_bot_error)?;
        let mut out = serde_json::to_value(&snapshot)
            .map_err(|e| BrowserRpcError::Internal(format!("snapshot serialization failed: {e}")))?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("source".to_string(), json!("cef"));
            obj.insert("session_id".to_string(), json!(session_id));
            obj.insert("all_frames".to_string(), json!(parsed.all_frames));
            if let Some(line) = self.spaces.format_round_status_line(parsed.space_id) {
                obj.insert("round_status_line".to_string(), json!(line));
            }
        }
        Ok(out)
    }

    pub(super) async fn handle_run(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_run_params(params)?;
        let member_id = self.effective_member(ctx);
        let is_chrome_tab = parsed
            .tab_id
            .as_deref()
            .is_some_and(|t| t.starts_with("chrome:"));

        let mut result = if is_chrome_tab || self.orchestrator.is_none() {
            if let Some(ext_backend) = self.resolve_extension_backend(
                member_id,
                parsed.tab_id.as_deref(),
                parsed.session_id.as_deref(),
                parsed.timeout_ms,
            )? {
                BrowserRunEngine::execute(&ext_backend, &parsed.request, &NoopBrowserRunGuard)
                    .await
                    .map_err(Self::map_bot_error)?
            } else {
                return Err(BrowserRpcError::unavailable(
                    "Cannot execute browser.run: no CEF engine attached and no shared Chrome extension tab is connected.",
                    NO_BROWSER_REMEDIATION,
                ));
            }
        } else {
            let orch = self.orchestrator.as_ref().expect("checked above");
            let session_id = self
                .spaces
                .resolve_orchestrator_session_id(parsed.space_id, parsed.tab_id.as_deref());
            let backend = orch
                .ensure_session_backend(&session_id, None)
                .await
                .map_err(Self::map_bot_error)?;
            BrowserRunEngine::execute(backend.as_ref(), &parsed.request, &NoopBrowserRunGuard)
                .await
                .map_err(Self::map_bot_error)?
        };

        if result.round_status_line.is_none() {
            result.round_status_line = self.spaces.format_round_status_line(parsed.space_id);
        }
        serde_json::to_value(&result)
            .map_err(|e| BrowserRpcError::Internal(format!("browser.run serialization failed: {e}")))
    }

    pub(super) async fn handle_js(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_js_params(params, self.config.max_code_bytes)?;
        let member_id = self.effective_member(ctx);
        let is_chrome_tab = parsed
            .tab_id
            .as_deref()
            .is_some_and(|t| t.starts_with("chrome:"));

        let space_name = parsed
            .space_id
            .and_then(|id| self.spaces.get_space(id))
            .map(|s| s.name);
        let effective_code = if let Some(ref args_val) = parsed.args {
            let serialized = serde_json::to_string(args_val)
                .map_err(|e| BrowserRpcError::InvalidArgument(format!("invalid 'args' JSON: {e}")))?
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029");
            format!("const args = {serialized};\n{}", parsed.code)
        } else {
            parsed.code
        };
        let code_req = BrowserCodeRequest {
            code: effective_code,
            timeout_ms: parsed.timeout_ms,
            space_id: parsed.space_id,
            space_name,
            tab_label: parsed.tab_id.clone(),
            session_id: parsed.session_id.clone(),
            record_trace: parsed.distill,
            max_rpc_calls: None,
        };

        let mut result = if is_chrome_tab || self.orchestrator.is_none() {
            if let Some(ext_backend) = self.resolve_extension_backend(
                member_id,
                parsed.tab_id.as_deref(),
                parsed.session_id.as_deref(),
                parsed.timeout_ms,
            )? {
                self.code_runner
                    .execute(&ext_backend, &code_req, &NoopBrowserRunGuard)
                    .await
                    .map_err(Self::map_bot_error)?
            } else {
                return Err(BrowserRpcError::unavailable(
                    "Cannot execute browser.js: no CEF engine attached and no shared Chrome extension tab is connected.",
                    NO_BROWSER_REMEDIATION,
                ));
            }
        } else {
            let orch = self.orchestrator.as_ref().expect("checked above");
            let session_id = self
                .spaces
                .resolve_orchestrator_session_id(parsed.space_id, parsed.tab_id.as_deref());
            orch.execute_browser_code(&session_id, &code_req, &NoopBrowserRunGuard)
                .await
                .map_err(Self::map_bot_error)?
        };

        if result.round_status_line.is_none() {
            result.round_status_line = self.spaces.format_round_status_line(parsed.space_id);
        }
        serde_json::to_value(&result)
            .map_err(|e| BrowserRpcError::Internal(format!("browser.js serialization failed: {e}")))
    }

    pub(super) async fn handle_emergency_stop(
        &self,
        ctx: &BrowserRpcContext,
        params: &Value,
    ) -> Result<Value, BrowserRpcError> {
        let parsed = parse_emergency_stop_params(params)?;
        let member_id = self.effective_member(ctx);
        let initiator = format!("{}:{member_id}", ctx.caller_scope);

        let affected_ext = self
            .extension_hub
            .as_ref()
            .map(|hub| hub.trigger_emergency_stop(member_id, parsed.reason.clone(), Some(initiator)))
            .unwrap_or(0);
        let affected_cef = match &self.orchestrator {
            Some(orch) => orch.close_all_sessions().await,
            None => 0,
        };
        if parsed.space_id.is_none() {
            self.profiles.stop_all_bridges();
        }
        let affected_spaces = self.spaces.emergency_stop_spaces(parsed.space_id);
        let round_status_line = self.spaces.format_round_status_line(parsed.space_id);

        Ok(json!({
            "ok": true,
            "affected_sessions": affected_ext.saturating_add(affected_cef),
            "affected_extension_sessions": affected_ext,
            "affected_cef_sessions": affected_cef,
            "affected_spaces": affected_spaces,
            "reason": parsed.reason,
            "round_status_line": round_status_line,
        }))
    }
}
