//! Tier-1 Headless WASM direct invocation pipeline for installed offline `.fapp` Mini-Apps
//! with automatic Tier-2 WebMCP fallback, zero-copy streaming host file handles, shared
//! SQLite KV state, and Circuit Breaker fault isolation.

use std::sync::Arc;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasmi::{Instance, Linker, Store};

use super::installer::InstalledAppStatus;
use super::runtime::HostBridgeDispatcher;
use super::runtime_types::AiToolExecutionMode;
pub use super::wasm_host_imports::HeadlessWasmEmittedEvent;
use super::wasm_host_imports::{
    HeadlessImportRejection, HostFileHandleTable, WasmHostState, link_fabushi_host_imports,
    verify_headless_imports,
};
use super::wasm_runtime::{WasmError, WasmSandboxLimits, validate_wasm_module};
use super::wasmi_backend::{GuestMemoryAbi, build_store_limits, map_wasmi_error};
use crate::miniapp::file_attachment::WEBMCP_FILES_ARG_KEY;
use crate::miniapp::file_lease::{HostFileLeaseRegistry, StagedHostFile};
use crate::miniapp::manifest::is_dom_fallback_tool;
use crate::security::approval::sanitize_tool_arguments;

/// Operation dispatched into a `.fapp`'s verified `logic/plugin.wasm` headless runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadlessWasmOp {
    AiTool,
    ReadResource { uri: String },
    ListTools,
    SlashCommand { command: String },
    ScheduledRun {
        automation_id: String,
        #[serde(default)]
        trigger_payload: Value,
    },
}

/// Request payload for [`HostBridgeDispatcher::invoke_headless_request`].
#[derive(Debug)]
pub struct HeadlessWasmToolRequest {
    pub app_id: String,
    pub op: HeadlessWasmOp,
    pub tool_name: String,
    pub args: Value,
    pub staged_files: Vec<StagedHostFile>,
    pub limits: Option<WasmSandboxLimits>,
}

/// Structured reason why Tier-1 Headless WASM yielded cleanly to Tier-2 WebMCP WebView.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadlessWasmFallbackReason {
    NotInstalled,
    AppQuarantined,
    NoLogicWasmEntrypoint,
    ToolRequiresUi,
    UnsupportedHostImports,
    MissingToolAbiExport,
    WasmRequestedUi,
    ToolUnhandledInWasm,
}

/// Result returned when Tier-1 Headless WASM executes a tool/resource/slash operation directly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadlessWasmExecutionResult {
    pub result: Value,
    pub state_mutated: bool,
    pub mutated_keys: Vec<String>,
    pub emitted_events: Vec<HeadlessWasmEmittedEvent>,
    pub fuel_consumed: u64,
    pub bytes_read_from_files: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_summary: Option<Value>,
}

/// Canonical Tier-1 execution verdict distinguishing direct completion, automatic Tier-2 fallback,
/// domain tool errors, and sandbox/integrity faults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HeadlessWasmOutcome {
    Executed(HeadlessWasmExecutionResult),
    FallbackToWebMcp {
        reason: HeadlessWasmFallbackReason,
        detail: String,
    },
    ToolError(String),
    SandboxFault(String),
}

impl HostBridgeDispatcher {
    /// Returns `true` when `app_id` is an active installed `.fapp` declaring `entry.logicWasm`
    /// and `tool_name` is eligible for Tier-1 headless execution.
    pub fn can_invoke_tool_headlessly(&self, app_id: &str, tool_name: &str) -> bool {
        let Some(rec) = self.installer.get_installed(app_id) else {
            return false;
        };
        if rec.status != InstalledAppStatus::Active || rec.manifest.entry.logic_wasm.is_none() {
            return false;
        }
        if !tool_name.trim().is_empty() && is_dom_fallback_tool(tool_name) {
            return false;
        }
        if let Some(tool) = rec
            .manifest
            .contributions
            .ai_tools
            .iter()
            .find(|t| t.name == tool_name)
        {
            if tool.effective_execution_mode() == AiToolExecutionMode::WebMcpOnly {
                return false;
            }
        }
        true
    }

    /// Convenience wrapper invoking an AI tool headlessly via [`Self::invoke_headless_request`].
    pub fn invoke_headless_tool(
        &self,
        app_id: &str,
        tool_name: &str,
        args: Value,
        staged_files: Vec<StagedHostFile>,
    ) -> HeadlessWasmOutcome {
        self.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::AiTool,
            tool_name: tool_name.to_string(),
            args,
            staged_files,
            limits: None,
        })
    }

    /// Convenience wrapper reading a `miniapp://` resource headlessly via `fabushi_app_invoke`.
    pub fn read_headless_resource(&self, app_id: &str, uri: &str) -> HeadlessWasmOutcome {
        self.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::ReadResource {
                uri: uri.to_string(),
            },
            tool_name: String::new(),
            args: json!({}),
            staged_files: Vec::new(),
            limits: None,
        })
    }

    /// Convenience wrapper listing declared headless WASM tools via `fabushi_app_invoke` / `fabushi_wasm_list_tools`.
    pub fn list_headless_tools(&self, app_id: &str) -> HeadlessWasmOutcome {
        self.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::ListTools,
            tool_name: String::new(),
            args: json!({}),
            staged_files: Vec::new(),
            limits: None,
        })
    }

    /// Convenience wrapper invoking a `/slash` command headlessly via `fabushi_app_invoke` / `fabushi_wasm_handle_slash`.
    pub fn invoke_headless_slash(
        &self,
        app_id: &str,
        command: &str,
        args: &str,
    ) -> HeadlessWasmOutcome {
        self.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::SlashCommand {
                command: command.to_string(),
            },
            tool_name: String::new(),
            args: Value::String(args.to_string()),
            staged_files: Vec::new(),
            limits: None,
        })
    }

    /// Convenience wrapper executing a cross-platform 0-Token scheduled automation headlessly
    /// inside zero-JIT `wasmi` via `fabushi_app_invoke` (`op = "scheduled_run"`) or
    /// `fabushi_wasm_scheduled_run`.
    pub fn invoke_headless_scheduled_run(
        &self,
        app_id: &str,
        automation_id: &str,
        trigger_payload: Value,
        params: Value,
    ) -> HeadlessWasmOutcome {
        self.invoke_headless_request(HeadlessWasmToolRequest {
            app_id: app_id.to_string(),
            op: HeadlessWasmOp::ScheduledRun {
                automation_id: automation_id.to_string(),
                trigger_payload,
            },
            tool_name: automation_id.to_string(),
            args: params,
            staged_files: Vec::new(),
            limits: None,
        })
    }

    /// Executes a verified installed `.fapp`'s `logic/plugin.wasm` headlessly inside zero-JIT `wasmi`,
    /// enforcing constant-time SHA-256 asset verification, attenuated capability tokens, fuel/memory
    /// budgets, zero-copy streaming file handles, and Circuit Breaker fault tracking.
    pub fn invoke_headless_request(&self, req: HeadlessWasmToolRequest) -> HeadlessWasmOutcome {
        let Some(rec) = self.installer.get_installed(&req.app_id) else {
            return HeadlessWasmOutcome::FallbackToWebMcp {
                reason: HeadlessWasmFallbackReason::NotInstalled,
                detail: format!("app `{}` is not installed as a local .fapp", req.app_id),
            };
        };
        if rec.status != InstalledAppStatus::Active {
            return HeadlessWasmOutcome::FallbackToWebMcp {
                reason: HeadlessWasmFallbackReason::AppQuarantined,
                detail: rec
                    .quarantine_reason
                    .unwrap_or_else(|| format!("app `{}` is not active ({:?})", rec.app_id, rec.status)),
            };
        }

        let mut is_wasm_only = false;
        if matches!(req.op, HeadlessWasmOp::AiTool) {
            if is_dom_fallback_tool(&req.tool_name) {
                return HeadlessWasmOutcome::FallbackToWebMcp {
                    reason: HeadlessWasmFallbackReason::ToolRequiresUi,
                    detail: format!("DOM fallback tool `{}` requires live WebView", req.tool_name),
                };
            }
            if let Some(declared) = rec
                .manifest
                .contributions
                .ai_tools
                .iter()
                .find(|t| t.name == req.tool_name)
            {
                match declared.effective_execution_mode() {
                    AiToolExecutionMode::WebMcpOnly => {
                        return HeadlessWasmOutcome::FallbackToWebMcp {
                            reason: HeadlessWasmFallbackReason::ToolRequiresUi,
                            detail: format!("tool `{}` declares requiresUi/web_mcp_only", req.tool_name),
                        };
                    }
                    AiToolExecutionMode::WasmOnly => is_wasm_only = true,
                    AiToolExecutionMode::Auto => {}
                }
            }
        }

        let fallback_or_wasm_only = |reason: HeadlessWasmFallbackReason, detail: String| {
            if is_wasm_only {
                HeadlessWasmOutcome::ToolError(format!(
                    "tool `{}` is execution_mode=wasm_only and cannot fall back to WebMCP: {detail}",
                    req.tool_name
                ))
            } else {
                HeadlessWasmOutcome::FallbackToWebMcp { reason, detail }
            }
        };

        let Some(wasm_rel) = rec.manifest.entry.logic_wasm.as_deref() else {
            return fallback_or_wasm_only(
                HeadlessWasmFallbackReason::NoLogicWasmEntrypoint,
                format!("app `{}` declares no entry.logicWasm", rec.app_id),
            );
        };

        let asset = match self.installer.resolve_verified_asset(&rec.app_id, wasm_rel) {
            Ok(a) => a,
            Err(e) => {
                return HeadlessWasmOutcome::SandboxFault(format!(
                    "verified WASM entrypoint `{wasm_rel}` failed integrity check: {e}"
                ));
            }
        };

        let limits = req
            .limits
            .unwrap_or_else(WasmSandboxLimits::for_headless_tool);
        if let Err(e) = validate_wasm_module(&asset.bytes, &limits) {
            return HeadlessWasmOutcome::SandboxFault(format!(
                "WASM structural validation failed for `{}`: {e}",
                rec.app_id
            ));
        }

        let (engine, module) =
            match self
                .wasmi_cache
                .get_or_compile(&asset.sha256, &asset.bytes, &limits)
            {
                Ok(pair) => pair,
                Err(e) => {
                    return HeadlessWasmOutcome::SandboxFault(format!(
                        "WASM compilation failed for `{}`: {e}",
                        rec.app_id
                    ));
                }
            };

        if let Err(rej) = verify_headless_imports(&module) {
            return match rej {
                HeadlessImportRejection::BrowserJsGlue(imports) => fallback_or_wasm_only(
                    HeadlessWasmFallbackReason::UnsupportedHostImports,
                    format!(
                        "WASM module imports browser/JS bindings ({}); falling back to WebMCP",
                        imports.join(", ")
                    ),
                ),
                HeadlessImportRejection::Disallowed(imp) => HeadlessWasmOutcome::SandboxFault(
                    format!("disallowed WASM host import `{imp}` in `{}`", rec.app_id),
                ),
            };
        }

        let cap_token = match self.derive_app_capability_token(&rec) {
            Ok(tok) => tok,
            Err(e) => {
                return HeadlessWasmOutcome::SandboxFault(format!(
                    "failed deriving attenuated capability token: {e}"
                ));
            }
        };

        let (file_table, guest_files) = HostFileHandleTable::from_staged_files(req.staged_files);
        let mut clean_args = sanitize_tool_arguments(&req.args).value;
        let _ = HostFileLeaseRegistry::extract_and_strip_lease_ids(&mut clean_args);
        if !guest_files.is_empty() {
            if let Some(obj) = clean_args.as_object_mut() {
                obj.insert(WEBMCP_FILES_ARG_KEY.to_string(), Value::Array(guest_files));
            }
        }

        let host_state = WasmHostState {
            app_id: rec.app_id.clone(),
            storage: Arc::clone(&self.storage),
            cap_token: cap_token.clone(),
            files: file_table,
            store_limits: build_store_limits(&limits),
            state_mutated: false,
            mutated_keys: Vec::new(),
            emitted_events: Vec::new(),
            bytes_read_from_files: 0,
        };

        let mut store = Store::new(&engine, host_state);
        store.limiter(|s| &mut s.store_limits);
        if let Err(e) = store.set_fuel(limits.fuel_budget) {
            return HeadlessWasmOutcome::SandboxFault(format!("failed configuring WASM fuel: {e}"));
        }

        let mut linker = Linker::<WasmHostState>::new(&engine);
        if let Err(e) = link_fabushi_host_imports(&mut linker) {
            return HeadlessWasmOutcome::SandboxFault(e.to_string());
        }

        let instance = match linker.instantiate_and_start(&mut store, &module) {
            Ok(inst) => inst,
            Err(e) => {
                let we = map_wasmi_error(e, &limits);
                self.record_wasm_fault_crash(&rec.app_id, &we);
                return HeadlessWasmOutcome::SandboxFault(we.to_string());
            }
        };

        let Some(abi) = GuestMemoryAbi::resolve(&store, &instance) else {
            return fallback_or_wasm_only(
                HeadlessWasmFallbackReason::MissingToolAbiExport,
                format!("WASM module `{wasm_rel}` lacks memory/alloc/result_len exports"),
            );
        };

        let now_ms = Utc::now().timestamp_millis();
        let has_contract6_invoke = instance
            .get_typed_func::<(i32, i32), i32>(&store, "fabushi_app_invoke")
            .is_ok();
        if !has_contract6_invoke {
            if let Err(we) = abi.maybe_run_wasm_init(&mut store, &instance, now_ms as f64, 0, &limits)
            {
                self.record_wasm_fault_crash(&rec.app_id, &we);
                return HeadlessWasmOutcome::SandboxFault(we.to_string());
            }
        }

        let raw_out = match dispatch_guest_op(
            &abi,
            &mut store,
            &instance,
            &req.op,
            &req.tool_name,
            &clean_args,
            now_ms,
            &limits,
        ) {
            GuestDispatchResult::Ok(s) => s,
            GuestDispatchResult::MissingExport(detail) => {
                return fallback_or_wasm_only(
                    HeadlessWasmFallbackReason::MissingToolAbiExport,
                    detail,
                );
            }
            GuestDispatchResult::Fault(we) => {
                self.record_wasm_fault_crash(&rec.app_id, &we);
                return HeadlessWasmOutcome::SandboxFault(we.to_string());
            }
        };

        let fuel_left = store.get_fuel().unwrap_or(0);
        let fuel_consumed = limits.fuel_budget.saturating_sub(fuel_left);
        // Dropping `store` via `into_data()` immediately drops `HostFileHandleTable` & closes FDs.
        let final_state = store.into_data();

        let parsed: Value = match serde_json::from_str(&raw_out) {
            Ok(v) => v,
            Err(e) => {
                return HeadlessWasmOutcome::SandboxFault(format!(
                    "guest returned invalid JSON envelope: {e}"
                ));
            }
        };

        if parsed.get("ok").and_then(Value::as_bool) == Some(false) {
            let err_msg = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("WASM tool execution failed")
                .to_string();
            let code = parsed
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_uppercase();
            let wants_ui = parsed.get("requiresUi").and_then(Value::as_bool) == Some(true)
                || parsed.get("requires_ui").and_then(Value::as_bool) == Some(true)
                || code == "REQUIRES_UI"
                || err_msg.starts_with("REQUIRES_UI:");
            if wants_ui {
                return fallback_or_wasm_only(
                    HeadlessWasmFallbackReason::WasmRequestedUi,
                    err_msg,
                );
            }
            if matches!(code.as_str(), "UNHANDLED_TOOL" | "UNHANDLED_RESOURCE")
                || err_msg.starts_with("UNHANDLED:")
            {
                return fallback_or_wasm_only(
                    HeadlessWasmFallbackReason::ToolUnhandledInWasm,
                    err_msg,
                );
            }
            return HeadlessWasmOutcome::ToolError(err_msg);
        }

        let result_val = if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
            parsed.get("result").cloned().unwrap_or(Value::Null)
        } else {
            parsed
        };

        let mut state_summary: Option<Value> = None;
        for ev in &final_state.emitted_events {
            if ev.kind == "ai.state" {
                self.app_states
                    .lock()
                    .insert(rec.app_id.clone(), ev.payload.clone());
                state_summary = Some(ev.payload.clone());
            } else if ev.kind == "ui.toast" && cap_token.is_toolset_allowed("ui.toast") {
                self.record_shell_action(&rec.app_id, "ui.toast", ev.payload.clone());
            }
        }
        if state_summary.is_none() {
            if let Some(summary) = result_val.get("summary").cloned() {
                state_summary = Some(summary);
            } else if matches!(
                req.tool_name.as_str(),
                "get_offering_summary" | "fabushi_get_status"
            ) && result_val.is_object()
            {
                state_summary = Some(result_val.clone());
            }
            if let Some(ref summary) = state_summary {
                self.app_states
                    .lock()
                    .insert(rec.app_id.clone(), summary.clone());
            }
        }

        HeadlessWasmOutcome::Executed(HeadlessWasmExecutionResult {
            result: result_val,
            state_mutated: final_state.state_mutated,
            mutated_keys: final_state.mutated_keys,
            emitted_events: final_state.emitted_events,
            fuel_consumed,
            bytes_read_from_files: final_state.bytes_read_from_files,
            state_summary,
        })
    }

    fn record_wasm_fault_crash(&self, app_id: &str, err: &WasmError) {
        if matches!(
            err,
            WasmError::Trap { .. }
                | WasmError::FuelExhausted { .. }
                | WasmError::CallStackOverflow { .. }
                | WasmError::MemoryBudgetExceeded { .. }
        ) {
            let now_ms = Utc::now().timestamp_millis();
            let _ = self.installer.record_crash(app_id, &err.to_string(), now_ms);
        }
    }
}

enum GuestDispatchResult {
    Ok(String),
    MissingExport(String),
    Fault(WasmError),
}

fn dispatch_guest_op(
    abi: &GuestMemoryAbi,
    store: &mut Store<WasmHostState>,
    instance: &Instance,
    op: &HeadlessWasmOp,
    tool_name: &str,
    clean_args: &Value,
    now_ms: i64,
    limits: &WasmSandboxLimits,
) -> GuestDispatchResult {
    let app_invoke = instance
        .get_typed_func::<(i32, i32), i32>(&*store, "fabushi_app_invoke")
        .ok();

    match op {
        HeadlessWasmOp::AiTool => {
            if let Some(func) = app_invoke {
                let payload = json!({
                    "op": "ai_tool",
                    "tool": tool_name,
                    "args": clean_args,
                    "now_ms": now_ms,
                })
                .to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            for fallback_name in ["fabushi_wasm_invoke_tool", "fabushi_invoke_tool"] {
                if let Ok(func) = instance.get_typed_func::<(i32, i32), i32>(&*store, fallback_name)
                {
                    let payload = json!({ "tool": tool_name, "args": clean_args }).to_string();
                    return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
                }
            }
            GuestDispatchResult::MissingExport(
                "missing `fabushi_app_invoke` / `fabushi_wasm_invoke_tool` export".to_string(),
            )
        }
        HeadlessWasmOp::ReadResource { uri } => {
            let Some(func) = app_invoke else {
                return GuestDispatchResult::MissingExport(
                    "missing `fabushi_app_invoke` export for read_resource".to_string(),
                );
            };
            let payload = json!({ "op": "read_resource", "uri": uri, "now_ms": now_ms }).to_string();
            wrap_guest_call(abi.call_json_export(store, func, &payload, limits))
        }
        HeadlessWasmOp::ListTools => {
            if let Some(func) = app_invoke {
                let payload = json!({ "op": "list_tools", "now_ms": now_ms }).to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            if let Ok(func) = instance.get_typed_func::<(), i32>(&*store, "fabushi_wasm_list_tools")
            {
                return wrap_guest_call(abi.call_noarg_json_export(store, func, limits));
            }
            GuestDispatchResult::MissingExport(
                "missing `fabushi_app_invoke` / `fabushi_wasm_list_tools` export".to_string(),
            )
        }
        HeadlessWasmOp::SlashCommand { command } => {
            let args_str = clean_args.as_str().unwrap_or_default();
            if let Some(func) = app_invoke {
                let payload = json!({
                    "op": "slash_command",
                    "command": command,
                    "args": args_str,
                    "now_ms": now_ms,
                })
                .to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            if let Ok(func) =
                instance.get_typed_func::<(i32, i32), i32>(&*store, "fabushi_wasm_handle_slash")
            {
                let payload = json!({ "command": command, "args": args_str }).to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            GuestDispatchResult::MissingExport(
                "missing `fabushi_app_invoke` / `fabushi_wasm_handle_slash` export".to_string(),
            )
        }
        HeadlessWasmOp::ScheduledRun {
            automation_id,
            trigger_payload,
        } => {
            if let Some(func) = app_invoke {
                let payload = json!({
                    "op": "scheduled_run",
                    "automation_id": automation_id,
                    "trigger_payload": trigger_payload,
                    "args": clean_args,
                    "now_ms": now_ms,
                })
                .to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            if let Ok(func) =
                instance.get_typed_func::<(i32, i32), i32>(&*store, "fabushi_wasm_scheduled_run")
            {
                let payload = json!({
                    "automation_id": automation_id,
                    "trigger_payload": trigger_payload,
                    "args": clean_args,
                    "now_ms": now_ms,
                })
                .to_string();
                return wrap_guest_call(abi.call_json_export(store, func, &payload, limits));
            }
            GuestDispatchResult::MissingExport(
                "missing `fabushi_app_invoke` / `fabushi_wasm_scheduled_run` export".to_string(),
            )
        }
    }
}

fn wrap_guest_call(res: Result<String, WasmError>) -> GuestDispatchResult {
    match res {
        Ok(s) => GuestDispatchResult::Ok(s),
        Err(e) => GuestDispatchResult::Fault(e),
    }
}
