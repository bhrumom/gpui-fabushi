//! Zero-token Headless WASM scheduled automation bridge (`WorkflowWasmBackend`).
//!
//! Allows installed cross-platform `.zip` plugin packages with `logic/plugin.wasm` to run
//! deterministic scheduled automations inside `wasmi` without launching a browser or LLM.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workflows::browser_bridge::ExecutionSurface;
use crate::workflows::model::TakeoverRequest;

fn default_notify_true() -> bool {
    true
}

/// Request payload dispatched to [`WorkflowWasmBackend::run_wasm_automation`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WasmAutomationRequest {
    pub run_id: String,
    pub workflow_id: String,
    pub node_id: String,
    pub app_id: String,
    pub automation_id: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub trigger_payload: Value,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub surface: ExecutionSurface,
}

/// Structured outcome returned by a headless WASM scheduled automation (`0`/`10`/`20` parity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WasmAutomationOutcome {
    /// Completed normally (equivalent to script exit `0`; delivers output unless `notify == false`).
    Completed {
        #[serde(default)]
        output: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        markdown: Option<String>,
        #[serde(default = "default_notify_true")]
        notify: bool,
        #[serde(default)]
        fuel_consumed: u64,
        #[serde(default)]
        state_mutated: bool,
    },
    /// Clean `NO_OP` skip (equivalent to script exit `10`; suppresses downstream delivery cleanly).
    Skipped {
        reason: String,
        #[serde(default)]
        output: Value,
        #[serde(default)]
        fuel_consumed: u64,
    },
    /// Human intervention required (equivalent to script exit `20`; pauses as `PausedForTakeover`).
    NeedsHuman(TakeoverRequest),
}

/// Pluggable backend executing `RunOp::WasmAutomation` steps inside an installed plugin's
/// `logic/plugin.wasm` sandbox (`HostBridgeDispatcher` adapter wired in `crate::apps`).
#[async_trait]
pub trait WorkflowWasmBackend: Send + Sync {
    async fn run_wasm_automation(
        &self,
        req: &WasmAutomationRequest,
    ) -> Result<WasmAutomationOutcome, String>;
}
