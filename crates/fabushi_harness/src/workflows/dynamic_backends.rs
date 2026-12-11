//! Pluggable workflow driver traits (`WorkflowHttpClient`, `WorkflowSecretResolver`,
//! `WorkflowAiDriver`, `AiStepRequest`, `AiStepOutcome`), error taxonomy (`WorkflowEngineError`),
//! and thread-safe late-bindable runtime backend slots (`WorkflowBackendSlots`).
//!
//! Allows Desktop and Server hosts to attach live `WorkflowAiDriver`, `WorkflowComputerBackend`,
//! `ToolExecutor`, `WorkflowBrowserBackend`, and `WorkflowEventSink` implementations post-init
//! via `&self` without restarting the reactive `FabushiScheduler`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::engine::runner::ToolExecutor;
use crate::storage::StorageError;
use crate::workflows::browser_bridge::{BrowserRouteError, WorkflowBrowserBackend};
use crate::workflows::computer_bridge::WorkflowComputerBackend;
use crate::workflows::model::{
    DurableWorkflow, FlowNode, SelfHealPatchProposal, WorkflowRunStatus,
};
use crate::workflows::service_types::WorkflowEventSink;
use crate::workflows::plugin_bridge::WorkflowPluginBackend;
use crate::workflows::runtime::DurableWorkflowEngine;
use crate::workflows::wasm_bridge::WorkflowWasmBackend;

/// Errors produced by [`super::runtime::DurableWorkflowEngine`].
#[derive(Debug, Error)]
pub enum WorkflowEngineError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("workflow run `{run_id}` not found")]
    RunNotFound { run_id: String },
    #[error("workflow run `{run_id}` belongs to workflow `{actual_workflow_id}`, not `{expected_workflow_id}`")]
    WorkflowMismatch {
        run_id: String,
        expected_workflow_id: String,
        actual_workflow_id: String,
    },
    #[error("workflow run `{run_id}` has invalid resume state: {reason}")]
    InvalidResumeState { run_id: String, reason: String },
    #[error("workflow run `{run_id}` is in terminal state `{status:?}` and cannot be resumed")]
    RunNotResumable {
        run_id: String,
        status: WorkflowRunStatus,
    },
    #[error("browser routing error: {0}")]
    BrowserRoute(#[from] BrowserRouteError),
    #[error("node `{node_id}` failed: {reason}")]
    NodeExecutionFailed { node_id: String, reason: String },
}

/// Pluggable HTTP client for `RunOp::HttpFetch` (production wires [`crate::workflows::SafeWorkflowHttpClient`]).
#[async_trait]
pub trait WorkflowHttpClient: Send + Sync {
    async fn fetch(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&Value>,
    ) -> Result<Value, String>;
}

/// Pluggable secret lookup for `{{ $secrets.<key> }}` (production wires [`crate::workflows::VaultWorkflowSecretResolver`]).
pub trait WorkflowSecretResolver: Send + Sync {
    fn get_secret(&self, key: &str) -> Option<String>;
}

/// Context-rich request passed to [`WorkflowAiDriver::run_ai_step_with_request`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiStepRequest {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    pub workflow_id: String,
    pub workflow_name: String,
    pub run_id: String,
    pub node_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_chat_id: Option<i64>,
    pub trigger_source: String,
    pub dry_run: bool,
    #[serde(default)]
    pub inputs: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_plugin_app_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_plugin_automation_id: Option<String>,
}

/// Output returned by an optional [`WorkflowAiDriver`] for `FlowNodeKind::AiStep`.
#[derive(Debug, Clone)]
pub struct AiStepOutcome {
    pub output: Value,
    pub tokens_used: u64,
}

/// Pluggable AI driver used ONLY for explicit `AiStep` nodes and `SelfHealPolicy` proposals.
#[async_trait]
pub trait WorkflowAiDriver: Send + Sync {
    async fn run_ai_step(
        &self,
        prompt: &str,
        model: Option<&str>,
        max_tokens: Option<u32>,
    ) -> Result<AiStepOutcome, String>;

    /// Legacy/lightweight context hook carrying `owner_bot_id` and `workflow_id`.
    /// Default delegates to [`Self::run_ai_step`].
    async fn run_ai_step_with_context(
        &self,
        prompt: &str,
        model: Option<&str>,
        max_tokens: Option<u32>,
        _owner_bot_id: Option<&str>,
        _workflow_id: &str,
    ) -> Result<AiStepOutcome, String> {
        self.run_ai_step(prompt, model, max_tokens).await
    }

    /// Context-rich execution hook carrying workflow identity, owner bot/user, target chat,
    /// trigger source, `inputs`, bound plugin apps, and `dry_run` flag.
    ///
    /// Default implementation delegates to [`Self::run_ai_step_with_context`]. Production drivers
    /// should override this to route to the owning bot engine and verify provider readiness without
    /// side effects when `req.dry_run == true`.
    async fn run_ai_step_with_request(
        &self,
        req: &AiStepRequest,
    ) -> Result<AiStepOutcome, String> {
        self.run_ai_step_with_context(
            &req.prompt,
            req.model.as_deref(),
            req.max_tokens,
            req.owner_bot_id.as_deref(),
            &req.workflow_id,
        )
        .await
    }

    async fn propose_self_heal_patch(
        &self,
        workflow: &DurableWorkflow,
        failed_node: &FlowNode,
        error_summary: &str,
    ) -> Result<SelfHealPatchProposal, String>;
}

/// Shared, late-bindable backend slot table owned by [`super::runtime::DurableWorkflowEngine`].
#[derive(Clone, Default)]
pub(crate) struct WorkflowBackendSlots {
    tool_executor: Arc<RwLock<Option<Arc<dyn ToolExecutor>>>>,
    http_client: Arc<RwLock<Option<Arc<dyn WorkflowHttpClient>>>>,
    browser_backend: Arc<RwLock<Option<Arc<dyn WorkflowBrowserBackend>>>>,
    computer_backend: Arc<RwLock<Option<Arc<dyn WorkflowComputerBackend>>>>,
    wasm_backend: Arc<RwLock<Option<Arc<dyn WorkflowWasmBackend>>>>,
    plugin_backend: Arc<RwLock<Option<Arc<dyn WorkflowPluginBackend>>>>,
    secret_resolver: Arc<RwLock<Option<Arc<dyn WorkflowSecretResolver>>>>,
    ai_driver: Arc<RwLock<Option<Arc<dyn WorkflowAiDriver>>>>,
    event_sink: Arc<RwLock<Option<Arc<dyn WorkflowEventSink>>>>,
    has_remote_daemon: Arc<AtomicBool>,
}

impl WorkflowBackendSlots {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_tool_executor(&self, exec: Arc<dyn ToolExecutor>) {
        *self.tool_executor.write() = Some(exec);
    }

    pub(crate) fn tool_executor(&self) -> Option<Arc<dyn ToolExecutor>> {
        self.tool_executor.read().clone()
    }

    pub(crate) fn has_tool_executor(&self) -> bool {
        self.tool_executor.read().is_some()
    }

    pub(crate) fn set_http_client(&self, client: Arc<dyn WorkflowHttpClient>) {
        *self.http_client.write() = Some(client);
    }

    pub(crate) fn http_client(&self) -> Option<Arc<dyn WorkflowHttpClient>> {
        self.http_client.read().clone()
    }

    pub(crate) fn set_browser_backend(&self, backend: Arc<dyn WorkflowBrowserBackend>) {
        *self.browser_backend.write() = Some(backend);
    }

    pub(crate) fn browser_backend(&self) -> Option<Arc<dyn WorkflowBrowserBackend>> {
        self.browser_backend.read().clone()
    }

    pub(crate) fn has_browser_backend(&self) -> bool {
        self.browser_backend.read().is_some()
    }

    pub(crate) fn set_computer_backend(&self, backend: Arc<dyn WorkflowComputerBackend>) {
        *self.computer_backend.write() = Some(backend);
    }

    pub(crate) fn computer_backend(&self) -> Option<Arc<dyn WorkflowComputerBackend>> {
        self.computer_backend.read().clone()
    }

    pub(crate) fn has_computer_backend(&self) -> bool {
        self.computer_backend.read().is_some()
    }

    pub(crate) fn set_wasm_backend(&self, backend: Arc<dyn WorkflowWasmBackend>) {
        *self.wasm_backend.write() = Some(backend);
    }

    pub(crate) fn wasm_backend(&self) -> Option<Arc<dyn WorkflowWasmBackend>> {
        self.wasm_backend.read().clone()
    }

    pub(crate) fn has_wasm_backend(&self) -> bool {
        self.wasm_backend.read().is_some()
    }

    pub(crate) fn set_plugin_backend(&self, backend: Arc<dyn WorkflowPluginBackend>) {
        *self.plugin_backend.write() = Some(backend);
    }

    pub(crate) fn plugin_backend(&self) -> Option<Arc<dyn WorkflowPluginBackend>> {
        self.plugin_backend.read().clone()
    }

    pub(crate) fn has_plugin_backend(&self) -> bool {
        self.plugin_backend.read().is_some()
    }

    pub(crate) fn set_secret_resolver(&self, resolver: Arc<dyn WorkflowSecretResolver>) {
        *self.secret_resolver.write() = Some(resolver);
    }

    pub(crate) fn secret_resolver(&self) -> Option<Arc<dyn WorkflowSecretResolver>> {
        self.secret_resolver.read().clone()
    }

    pub(crate) fn set_ai_driver(&self, driver: Arc<dyn WorkflowAiDriver>) {
        *self.ai_driver.write() = Some(driver);
    }

    pub(crate) fn ai_driver(&self) -> Option<Arc<dyn WorkflowAiDriver>> {
        self.ai_driver.read().clone()
    }

    pub(crate) fn has_ai_driver(&self) -> bool {
        self.ai_driver.read().is_some()
    }

    pub(crate) fn set_event_sink(&self, sink: Arc<dyn WorkflowEventSink>) {
        *self.event_sink.write() = Some(sink);
    }

    pub(crate) fn event_sink(&self) -> Option<Arc<dyn WorkflowEventSink>> {
        self.event_sink.read().clone()
    }

    pub(crate) fn has_event_sink(&self) -> bool {
        self.event_sink.read().is_some()
    }

    pub(crate) fn set_remote_daemon_available(&self, available: bool) {
        self.has_remote_daemon.store(available, Ordering::SeqCst);
    }

    pub(crate) fn has_remote_daemon(&self) -> bool {
        self.has_remote_daemon.load(Ordering::SeqCst)
    }
}

impl DurableWorkflowEngine {
    pub fn with_tool_executor(self, exec: Arc<dyn ToolExecutor>) -> Self {
        self.backends.set_tool_executor(exec);
        self
    }

    pub fn with_http_client(self, client: Arc<dyn WorkflowHttpClient>) -> Self {
        self.backends.set_http_client(client);
        self
    }

    pub fn with_browser_backend(self, backend: Arc<dyn WorkflowBrowserBackend>) -> Self {
        self.backends.set_browser_backend(backend);
        self
    }

    pub fn with_computer_backend(self, backend: Arc<dyn WorkflowComputerBackend>) -> Self {
        self.backends.set_computer_backend(backend);
        self
    }

    pub fn with_wasm_backend(self, backend: Arc<dyn WorkflowWasmBackend>) -> Self {
        self.backends.set_wasm_backend(backend);
        self
    }

    pub fn with_plugin_backend(self, backend: Arc<dyn WorkflowPluginBackend>) -> Self {
        self.backends.set_plugin_backend(backend);
        self
    }

    pub fn with_secret_resolver(self, resolver: Arc<dyn WorkflowSecretResolver>) -> Self {
        self.backends.set_secret_resolver(resolver);
        self
    }

    pub fn with_ai_driver(self, driver: Arc<dyn WorkflowAiDriver>) -> Self {
        self.backends.set_ai_driver(driver);
        self
    }

    pub fn with_managed_scripts_root(mut self, root: std::path::PathBuf) -> Self {
        self.managed_scripts_root = Some(root);
        self
    }

    pub fn with_remote_daemon_available(self, available: bool) -> Self {
        self.backends.set_remote_daemon_available(available);
        self
    }

    pub fn set_tool_executor(&self, exec: Arc<dyn ToolExecutor>) {
        self.backends.set_tool_executor(exec);
    }

    pub fn set_http_client(&self, client: Arc<dyn WorkflowHttpClient>) {
        self.backends.set_http_client(client);
    }

    pub fn set_browser_backend(&self, backend: Arc<dyn WorkflowBrowserBackend>) {
        self.backends.set_browser_backend(backend);
    }

    pub fn set_computer_backend(&self, backend: Arc<dyn WorkflowComputerBackend>) {
        self.backends.set_computer_backend(backend);
    }

    pub fn set_wasm_backend(&self, backend: Arc<dyn WorkflowWasmBackend>) {
        self.backends.set_wasm_backend(backend);
    }

    pub fn set_plugin_backend(&self, backend: Arc<dyn WorkflowPluginBackend>) {
        self.backends.set_plugin_backend(backend);
    }

    pub fn set_secret_resolver(&self, resolver: Arc<dyn WorkflowSecretResolver>) {
        self.backends.set_secret_resolver(resolver);
    }

    pub fn set_ai_driver(&self, driver: Arc<dyn WorkflowAiDriver>) {
        self.backends.set_ai_driver(driver);
    }

    pub fn set_event_sink(&self, sink: Arc<dyn WorkflowEventSink>) {
        self.backends.set_event_sink(sink);
    }

    pub fn set_remote_daemon_available(&self, available: bool) {
        self.backends.set_remote_daemon_available(available);
    }

    pub fn has_tool_executor(&self) -> bool {
        self.backends.has_tool_executor()
    }

    pub fn has_browser_backend(&self) -> bool {
        self.backends.has_browser_backend()
    }

    pub fn has_computer_backend(&self) -> bool {
        self.backends.has_computer_backend()
    }

    pub fn has_wasm_backend(&self) -> bool {
        self.backends.has_wasm_backend()
    }

    pub fn has_plugin_backend(&self) -> bool {
        self.backends.has_plugin_backend()
    }

    pub fn has_ai_driver(&self) -> bool {
        self.backends.has_ai_driver()
    }

    pub fn has_event_sink(&self) -> bool {
        self.backends.has_event_sink()
    }

    pub(crate) fn event_sink(&self) -> Option<Arc<dyn WorkflowEventSink>> {
        self.backends.event_sink()
    }
}
