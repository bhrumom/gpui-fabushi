use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::backend::{
    BrowserBackendKind, BrowserSessionBackend, origin_deny_code_str,
    validate_and_canonicalize_navigation_url, validate_navigation_dns_ips,
};
use crate::host_facts::{BrowserHostFacts, HostFactsCollector};
use crate::totp::generate_totp_now;
use crate::types::{BotBrowserError, NormalizedOrigin, ReusePolicy, TakeoverReason};
use crate::vault::CredentialVault;

pub use crate::types::{SemanticLocator, StepTimingMetric};

pub const SCRIPT_APP_SCHEMA_VERSION: u32 = 1;
pub const MAX_SCRIPT_WAIT_MS: u64 = 30_000;
pub const DEFAULT_WAIT_FOR_URL_TIMEOUT_MS: u64 = 10_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScriptStep {
    Navigate {
        url_template: String,
    },
    WaitFor {
        locator: SemanticLocator,
        timeout_ms: u64,
    },
    Click {
        locator: SemanticLocator,
    },
    Fill {
        locator: SemanticLocator,
        value_template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_vault_key: Option<String>,
    },
    PressKey {
        key: String,
    },
    Scroll {
        delta_x: f64,
        delta_y: f64,
    },
    ExtractText {
        locator: SemanticLocator,
        output_key: String,
    },
    AssertVisible {
        locator: SemanticLocator,
    },
    AssertTextContains {
        locator: SemanticLocator,
        expected_template: String,
    },
    HumanCheckpoint {
        reason: String,
    },
    SelectOption {
        #[serde(
            alias = "locator",
            deserialize_with = "deserialize_selector_or_locator_string"
        )]
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Hover {
        #[serde(
            alias = "locator",
            deserialize_with = "deserialize_selector_or_locator_string"
        )]
        selector: String,
    },
    Drag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_y: Option<f64>,
    },
    PasteRich {
        locator: SemanticLocator,
        text_template: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        html_template: Option<String>,
    },
    HandleDialog {
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_text_template: Option<String>,
    },
    UploadFiles {
        locator: SemanticLocator,
        paths: Vec<String>,
    },
    WaitMs {
        ms: u64,
    },
    WaitForUrl {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    Screenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full_page: Option<bool>,
    },
    EvalJs {
        expression: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_as: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptParameter {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<String>,
    #[serde(default)]
    pub is_secret: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationScriptApp {
    pub schema_version: u32,
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub category: String,
    #[serde(default)]
    pub target_domains: Vec<String>,
    #[serde(default)]
    pub parameters: Vec<ScriptParameter>,
    pub steps: Vec<ScriptStep>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_trace_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordedActionKind {
    Navigate {
        url: String,
    },
    WaitFor {
        locator: SemanticLocator,
        timeout_ms: u64,
    },
    Click {
        locator: SemanticLocator,
    },
    Fill {
        locator: SemanticLocator,
        value: String,
        #[serde(default)]
        is_secret: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vault_key_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parameter_name_hint: Option<String>,
    },
    PressKey {
        key: String,
    },
    Scroll {
        delta_x: f64,
        delta_y: f64,
    },
    ExtractText {
        locator: SemanticLocator,
        output_key: String,
    },
    AssertVisible {
        locator: SemanticLocator,
    },
    AssertTextContains {
        locator: SemanticLocator,
        expected: String,
    },
    HumanCheckpoint {
        reason: String,
    },
    SelectOption {
        #[serde(
            alias = "selector",
            deserialize_with = "deserialize_semantic_locator_compat"
        )]
        locator: SemanticLocator,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
    },
    Hover {
        #[serde(
            alias = "selector",
            deserialize_with = "deserialize_semantic_locator_compat"
        )]
        locator: SemanticLocator,
    },
    Drag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SemanticLocator>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_y: Option<f64>,
    },
    PasteRich {
        #[serde(
            alias = "selector",
            deserialize_with = "deserialize_semantic_locator_compat"
        )]
        locator: SemanticLocator,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        html: Option<String>,
    },
    HandleDialog {
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_text: Option<String>,
    },
    UploadFiles {
        #[serde(
            alias = "selector",
            deserialize_with = "deserialize_semantic_locator_compat"
        )]
        locator: SemanticLocator,
        paths: Vec<String>,
    },
    WaitMs {
        ms: u64,
    },
    WaitForUrl {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    Screenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full_page: Option<bool>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedBrowserAction {
    pub seq: usize,
    pub timestamp_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    pub action: RecordedActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceParameterBinding {
    pub param_name: String,
    pub literal_value: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub is_secret: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserActionTrace {
    pub trace_id: String,
    pub session_id: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_url: Option<String>,
    pub actions: Vec<RecordedBrowserAction>,
    #[serde(default)]
    pub parameter_bindings: Vec<TraceParameterBinding>,
}

impl BrowserActionTrace {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            trace_id: format!("trace_{}", Uuid::new_v4().simple()),
            session_id: session_id.into(),
            started_at_ms: Utc::now().timestamp_millis(),
            completed_at_ms: None,
            initial_url: None,
            actions: Vec::new(),
            parameter_bindings: Vec::new(),
        }
    }

    pub fn push_action(
        &mut self,
        page_url: Option<String>,
        action: RecordedActionKind,
        duration_ms: Option<u64>,
    ) {
        let next_seq = self.actions.len() + 1;
        self.actions.push(RecordedBrowserAction {
            seq: next_seq,
            timestamp_ms: Utc::now().timestamp_millis(),
            page_url,
            action,
            duration_ms,
        });
    }

    pub fn mark_completed(&mut self) {
        self.completed_at_ms = Some(Utc::now().timestamp_millis());
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptAppMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub target_domains: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    #[serde(default)]
    pub parameter_overrides: Vec<ScriptParameter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptReplayReport {
    pub app_id: String,
    pub version: String,
    pub success: bool,
    pub steps_executed: usize,
    pub extracted_outputs: BTreeMap<String, String>,
    pub step_timings: Vec<StepTimingMetric>,
    pub total_duration_ms: u64,
    pub used_llm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Options governing deterministic zero-LLM script execution in [`DeterministicScriptRunner`]
/// and [`crate::orchestrator::BotBrowserOrchestrator::run_workflow_script_app`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRunOptions {
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub auto_checkpoint_on_protected_page: bool,
    #[serde(default)]
    pub start_step_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_policy: Option<browser_policy::OriginPolicyConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_allowed_origins: Vec<String>,
}

impl ScriptRunOptions {
    /// Production workflow default: automatic protected-page human checkpointing enabled.
    pub fn workflow_default() -> Self {
        Self {
            auto_checkpoint_on_protected_page: true,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStepStatus {
    Completed,
    SkippedDryRun,
    CheckpointPaused,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptStepTrace {
    pub step_index: usize,
    pub step_kind: String,
    pub label: String,
    pub status: ScriptStepStatus,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptCheckpointPause {
    pub step_index: usize,
    /// Step index to supply as [`ScriptRunOptions::start_step_index`] when resuming after takeover.
    pub resume_step_index: usize,
    /// Stable machine-readable checkpoint category (`"auth_required"`, `"captcha_challenge"`,
    /// `"payment_required"`, or `"human_checkpoint"`).
    pub protected_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_page_kind: Option<browser_policy::ProtectedPageKind>,
    pub url: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScriptRunReport {
    pub app_id: String,
    pub version: String,
    pub success: bool,
    #[serde(default)]
    pub paused_for_checkpoint: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub start_step_index: usize,
    pub steps_executed: usize,
    pub extracted_outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extracted_values: BTreeMap<String, Value>,
    pub step_timings: Vec<StepTimingMetric>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_traces: Vec<ScriptStepTrace>,
    pub total_duration_ms: u64,
    pub used_llm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_screenshot_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<ScriptCheckpointPause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_facts: Option<BrowserHostFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ScriptRunReport {
    pub fn into_replay_report(self) -> ScriptReplayReport {
        ScriptReplayReport {
            app_id: self.app_id,
            version: self.version,
            success: self.success,
            steps_executed: self.steps_executed,
            extracted_outputs: self.extracted_outputs,
            step_timings: self.step_timings,
            total_duration_ms: self.total_duration_ms,
            used_llm: self.used_llm,
            final_url: self.final_url,
            error: self.error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowBrowserScriptStatus {
    Completed,
    HumanCheckpoint,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowBrowserScriptOutcome {
    pub status: WorkflowBrowserScriptStatus,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_checkpoint: Option<ScriptCheckpointPause>,
    pub used_llm: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extracted: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extracted_outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_traces: Vec<ScriptStepTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_facts: Option<BrowserHostFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_step_index: Option<usize>,
    pub total_duration_ms: u64,
    #[serde(default)]
    pub cookies_restored: usize,
    #[serde(default)]
    pub cookies_persisted: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl WorkflowBrowserScriptOutcome {
    pub fn is_completed(&self) -> bool {
        self.status == WorkflowBrowserScriptStatus::Completed
    }

    pub fn is_human_checkpoint(&self) -> bool {
        self.status == WorkflowBrowserScriptStatus::HumanCheckpoint
    }

    pub fn from_run_report(
        report: ScriptRunReport,
        cookies_restored: usize,
        cookies_persisted: usize,
    ) -> Self {
        let status = if report.paused_for_checkpoint || report.checkpoint.is_some() {
            WorkflowBrowserScriptStatus::HumanCheckpoint
        } else if report.success {
            WorkflowBrowserScriptStatus::Completed
        } else {
            WorkflowBrowserScriptStatus::Failed
        };
        let resume_step_index = report.checkpoint.as_ref().map(|c| c.resume_step_index);
        let screenshot_path = report
            .checkpoint
            .as_ref()
            .and_then(|c| c.screenshot_path.clone())
            .or(report.latest_screenshot_path);
        Self {
            status,
            completed: status == WorkflowBrowserScriptStatus::Completed,
            human_checkpoint: report.checkpoint,
            used_llm: report.used_llm,
            dry_run: report.dry_run,
            final_url: report.final_url,
            extracted: report.extracted_values,
            extracted_outputs: report.extracted_outputs,
            step_traces: report.step_traces,
            host_facts: report.host_facts,
            screenshot_path,
            resume_step_index,
            total_duration_ms: report.total_duration_ms,
            cookies_restored,
            cookies_persisted,
            error: report.error,
        }
    }
}

#[async_trait]
pub trait VaultSecretResolver: Send + Sync {
    async fn resolve_secret(
        &self,
        secret_vault_key: &str,
        current_origin: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError>;
}

#[derive(Default)]
pub struct InMemoryVaultSecretResolver {
    secrets: RwLock<BTreeMap<String, Zeroizing<String>>>,
}

impl InMemoryVaultSecretResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, key: impl Into<String>, value: impl Into<String>) {
        self.secrets
            .write()
            .insert(key.into(), Zeroizing::new(value.into()));
    }
}

#[async_trait]
impl VaultSecretResolver for InMemoryVaultSecretResolver {
    async fn resolve_secret(
        &self,
        secret_vault_key: &str,
        _current_origin: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError> {
        self.secrets
            .read()
            .get(secret_vault_key)
            .cloned()
            .ok_or_else(|| BotBrowserError::CredentialNotFound(secret_vault_key.to_string()))
    }
}

pub struct CredentialVaultSecretResolver {
    vault: Arc<CredentialVault>,
    confirm_every_time_approved: bool,
}

impl CredentialVaultSecretResolver {
    pub fn new(vault: Arc<CredentialVault>) -> Self {
        Self {
            vault,
            confirm_every_time_approved: false,
        }
    }

    pub fn with_confirm_every_time_approved(mut self, approved: bool) -> Self {
        self.confirm_every_time_approved = approved;
        self
    }
}

fn split_vault_key_field(secret_vault_key: &str) -> (&str, &str) {
    if let Some((id, f)) = secret_vault_key.rsplit_once(':') {
        if matches!(f, "password" | "username" | "totp") {
            return (id, f);
        }
    }
    if let Some((id, f)) = secret_vault_key.rsplit_once('.') {
        if matches!(f, "password" | "username" | "totp") {
            return (id, f);
        }
    }
    (secret_vault_key, "password")
}

#[async_trait]
impl VaultSecretResolver for CredentialVaultSecretResolver {
    async fn resolve_secret(
        &self,
        secret_vault_key: &str,
        current_origin: Option<&str>,
    ) -> Result<Zeroizing<String>, BotBrowserError> {
        let Some(origin_raw) = current_origin.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(BotBrowserError::CredentialNotFound(format!(
                "{secret_vault_key} (missing active origin)"
            )));
        };
        let origin = NormalizedOrigin::parse(origin_raw)?;
        let (cred_part, field) = split_vault_key_field(secret_vault_key);

        let resolved_meta = match self.vault.get_meta(cred_part) {
            Ok(meta) => meta,
            Err(BotBrowserError::CredentialNotFound(_)) => {
                let metas = self.vault.list_for_origin(origin.as_str())?;
                if let Some(found) = metas
                    .iter()
                    .find(|m| m.account_hint == cred_part || m.credential_id == cred_part)
                    .cloned()
                {
                    found
                } else if metas.len() == 1 {
                    metas[0].clone()
                } else {
                    return Err(BotBrowserError::CredentialNotFound(
                        secret_vault_key.to_string(),
                    ));
                }
            }
            Err(e) => return Err(e),
        };

        if resolved_meta.origin != origin.as_str() {
            return Err(BotBrowserError::OriginMismatch {
                expected: resolved_meta.origin,
                actual: origin.as_str().to_string(),
            });
        }

        if resolved_meta.reuse_policy == ReusePolicy::ConfirmEveryTime
            && !self.confirm_every_time_approved
        {
            return Err(BotBrowserError::ApprovalRequired {
                card_id: "script_replay".to_string(),
                credential_id: resolved_meta.credential_id,
                origin: origin.as_str().to_string(),
            });
        }

        let decrypted =
            self.vault
                .decrypt_for_origin(&resolved_meta.credential_id, origin.as_str(), None)?;
        match field {
            "username" => Ok(decrypted.username.clone()),
            "totp" => {
                let Some(totp_secret) = decrypted.totp_secret.as_ref() else {
                    return Err(BotBrowserError::Totp(format!(
                        "credential {} has no TOTP secret",
                        resolved_meta.credential_id
                    )));
                };
                generate_totp_now(totp_secret.as_str())
            }
            _ => Ok(decrypted.password.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum BrowserControlMode {
    Idle,
    AiControlling {
        active_step: usize,
        status_text: String,
    },
    WaitingForTakeover {
        reason: String,
    },
    UserTakeover {
        paused_at_step: usize,
    },
}

/// RAII guard tracking an actively suspended takeover/pause waiter on [`BrowserControlGate`].
pub struct BrowserControlWaiterGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for BrowserControlWaiterGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct BrowserControlGate {
    mode_tx: watch::Sender<BrowserControlMode>,
    _keep_rx: watch::Receiver<BrowserControlMode>,
    state: Mutex<BrowserControlMode>,
    active_step: AtomicUsize,
    active_waiters: AtomicUsize,
    cancelled: AtomicBool,
    notify: Notify,
}

impl Default for BrowserControlGate {
    fn default() -> Self {
        Self::new()
    }
}

impl BrowserControlGate {
    pub fn new() -> Self {
        let (mode_tx, _keep_rx) = watch::channel(BrowserControlMode::Idle);
        Self {
            mode_tx,
            _keep_rx,
            state: Mutex::new(BrowserControlMode::Idle),
            active_step: AtomicUsize::new(0),
            active_waiters: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    pub fn mode(&self) -> BrowserControlMode {
        self.state.lock().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<BrowserControlMode> {
        self.mode_tx.subscribe()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Registers an active waiter for the lifetime of the returned guard so UI resume actions
    /// can distinguish waking a live suspended tool call from resuming a finished/rehydrated turn.
    pub fn register_waiter(&self) -> BrowserControlWaiterGuard<'_> {
        self.active_waiters.fetch_add(1, Ordering::AcqRel);
        BrowserControlWaiterGuard {
            counter: &self.active_waiters,
        }
    }

    pub fn active_waiters(&self) -> usize {
        self.active_waiters.load(Ordering::Acquire)
    }

    pub fn has_active_waiter(&self) -> bool {
        self.active_waiters() > 0
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::Release);
        self.active_step.store(0, Ordering::Release);
        {
            let mut guard = self.state.lock();
            *guard = BrowserControlMode::Idle;
            self.mode_tx.send_replace(BrowserControlMode::Idle);
        }
        self.notify.notify_waiters();
    }

    pub fn start_ai(&self, status_text: impl Into<String>) {
        {
            let mut guard = self.state.lock();
            if self.cancelled.load(Ordering::Acquire) {
                return;
            }
            self.active_step.store(0, Ordering::Release);
            let next = BrowserControlMode::AiControlling {
                active_step: 0,
                status_text: status_text.into(),
            };
            *guard = next.clone();
            self.mode_tx.send_replace(next);
        }
        self.notify.notify_waiters();
    }

    pub fn set_active_step(&self, step: usize, status_text: impl Into<String>) {
        self.active_step.store(step, Ordering::Release);
        let mut guard = self.state.lock();
        if matches!(*guard, BrowserControlMode::AiControlling { .. }) {
            let next = BrowserControlMode::AiControlling {
                active_step: step,
                status_text: status_text.into(),
            };
            *guard = next.clone();
            self.mode_tx.send_replace(next);
        }
    }

    pub fn request_takeover(&self, reason: impl Into<String>) {
        let next = BrowserControlMode::WaitingForTakeover {
            reason: reason.into(),
        };
        let mut guard = self.state.lock();
        *guard = next.clone();
        self.mode_tx.send_replace(next);
    }

    pub fn user_take_over(&self) {
        let step = self.active_step.load(Ordering::Acquire);
        let mut guard = self.state.lock();
        if matches!(
            *guard,
            BrowserControlMode::AiControlling { .. }
                | BrowserControlMode::WaitingForTakeover { .. }
        ) {
            let next = BrowserControlMode::UserTakeover {
                paused_at_step: step,
            };
            *guard = next.clone();
            self.mode_tx.send_replace(next);
        }
    }

    /// Resumes AI control from a takeover pause and returns `true` iff at least one live
    /// coroutine was actively suspended waiting on this gate. When no waiter is active
    /// (e.g. `wait_for_finish = false`, turn ended, or post-restart), transitions cleanly
    /// to `Idle` instead of leaving the browser locked in a bogus `AiControlling` state.
    pub fn user_resume_ai_checked(&self) -> bool {
        let step = self.active_step.load(Ordering::Acquire);
        let woke_waiter = {
            let mut guard = self.state.lock();
            let was_paused = matches!(
                *guard,
                BrowserControlMode::WaitingForTakeover { .. }
                    | BrowserControlMode::UserTakeover { .. }
            );
            let has_waiter = self.active_waiters.load(Ordering::Acquire) > 0;
            if was_paused {
                let next = if has_waiter {
                    BrowserControlMode::AiControlling {
                        active_step: step,
                        status_text: "Resumed by user".to_string(),
                    }
                } else {
                    BrowserControlMode::Idle
                };
                *guard = next.clone();
                self.mode_tx.send_replace(next);
            }
            was_paused && has_waiter
        };
        self.notify.notify_waiters();
        woke_waiter
    }

    pub fn user_resume_ai(&self) {
        let _ = self.user_resume_ai_checked();
    }

    pub fn user_cancel_ai(&self) {
        {
            let mut guard = self.state.lock();
            self.cancelled.store(true, Ordering::Release);
            *guard = BrowserControlMode::Idle;
            self.mode_tx.send_replace(BrowserControlMode::Idle);
        }
        self.notify.notify_waiters();
    }

    pub fn complete_ai(&self) {
        {
            let mut guard = self.state.lock();
            *guard = BrowserControlMode::Idle;
            self.mode_tx.send_replace(BrowserControlMode::Idle);
        }
        self.notify.notify_waiters();
    }

    pub async fn wait_if_paused_or_cancelled(
        &self,
        step_idx: usize,
    ) -> Result<(), BotBrowserError> {
        self.wait_if_paused_or_cancelled_with_cancel(step_idx, None, None, None)
            .await
    }

    /// Waits while paused in `WaitingForTakeover` / `UserTakeover`, exiting immediately if:
    /// - this gate is cancelled (`user_cancel_ai`),
    /// - an external turn `cancel_flag` flips to `true` (woken via `cancel_notify`), or
    /// - an optional safety `timeout` expires (preventing permanent hangs when no UI resume arrives).
    pub async fn wait_if_paused_or_cancelled_with_cancel(
        &self,
        step_idx: usize,
        external_cancel: Option<&AtomicBool>,
        cancel_notify: Option<&tokio::sync::Notify>,
        timeout: Option<std::time::Duration>,
    ) -> Result<(), BotBrowserError> {
        let _waiter_guard = self.register_waiter();
        let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let ext_notified = cancel_notify.map(|cn| cn.notified());
            tokio::pin!(ext_notified);
            if let Some(en) = ext_notified.as_mut().as_pin_mut() {
                en.enable();
            }

            if self.cancelled.load(Ordering::Acquire) {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "cancelled at step {step_idx}"
                )));
            }
            if external_cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "turn cancelled while paused at step {step_idx}"
                )));
            }

            let is_paused = matches!(
                *self.state.lock(),
                BrowserControlMode::WaitingForTakeover { .. }
                    | BrowserControlMode::UserTakeover { .. }
            );
            if !is_paused {
                return Ok(());
            }

            let await_ext = async {
                if let Some(en) = ext_notified.as_mut().as_pin_mut() {
                    en.await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            if let Some(dl) = deadline {
                if tokio::time::Instant::now() >= dl {
                    return Err(BotBrowserError::ControlCancelled(format!(
                        "timed out waiting for user takeover resume at step {step_idx}"
                    )));
                }
                tokio::select! {
                    biased;
                    _ = &mut notified => {}
                    _ = await_ext => {}
                    _ = async {
                        if external_cancel.is_some() {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                    _ = tokio::time::sleep_until(dl) => {
                        return Err(BotBrowserError::ControlCancelled(format!(
                            "timed out waiting for user takeover resume at step {step_idx}"
                        )));
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = &mut notified => {}
                    _ = await_ext => {}
                    _ = async {
                        if external_cancel.is_some() {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                }
            }
        }
    }
}

pub struct ScriptCompiler;

impl ScriptCompiler {
    pub fn compile_from_trace(
        trace: &BrowserActionTrace,
        meta: ScriptAppMetadata,
    ) -> Result<AutomationScriptApp, BotBrowserError> {
        let name = meta.name.trim();
        if name.is_empty() {
            return Err(BotBrowserError::ScriptCompilation(
                "script app name cannot be empty".to_string(),
            ));
        }
        if trace.actions.is_empty() {
            return Err(BotBrowserError::ScriptCompilation(
                "cannot compile empty BrowserActionTrace".to_string(),
            ));
        }

        let mut sorted_actions = trace.actions.clone();
        sorted_actions.sort_by_key(|a| a.seq);

        let mut parameters: BTreeMap<String, ScriptParameter> = BTreeMap::new();
        for p in &meta.parameter_overrides {
            let key = sanitize_param_name(&p.name);
            if !key.is_empty() {
                let mut cloned = p.clone();
                cloned.name = key.clone();
                if is_sensitive_param_name(&key) {
                    cloned.is_secret = true;
                }
                if cloned.is_secret {
                    cloned.default_value = None;
                }
                parameters.insert(key, cloned);
            }
        }

        let mut domains: BTreeSet<String> = BTreeSet::new();
        for d in &meta.target_domains {
            let cleaned = d.trim().to_ascii_lowercase();
            if !cleaned.is_empty() {
                domains.insert(cleaned);
            }
        }
        if let Some(init_url) = trace.initial_url.as_deref() {
            if let Ok(origin) = NormalizedOrigin::parse(init_url) {
                domains.insert(origin.host().to_string());
            }
        }

        let mut steps: Vec<ScriptStep> = Vec::with_capacity(sorted_actions.len());
        for recorded in &sorted_actions {
            if let Some(page_url) = recorded.page_url.as_deref() {
                if let Ok(origin) = NormalizedOrigin::parse(page_url) {
                    domains.insert(origin.host().to_string());
                }
            }

            match &recorded.action {
                RecordedActionKind::Navigate { url } => {
                    let origin = NormalizedOrigin::parse(url).map_err(|e| {
                        BotBrowserError::ScriptCompilation(format!(
                            "unsafe navigate URL at seq {}: {e}",
                            recorded.seq
                        ))
                    })?;
                    domains.insert(origin.host().to_string());
                    let sanitized_url = sanitize_navigate_url_template(
                        url,
                        &trace.parameter_bindings,
                        &mut parameters,
                    )?;
                    steps.push(ScriptStep::Navigate {
                        url_template: sanitized_url,
                    });
                }
                RecordedActionKind::WaitFor {
                    locator,
                    timeout_ms,
                } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty WaitFor locator at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::WaitFor {
                        locator: locator.clone(),
                        timeout_ms: (*timeout_ms).max(100),
                    });
                }
                RecordedActionKind::Click { locator } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty Click locator at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::Click {
                        locator: locator.clone(),
                    });
                }
                RecordedActionKind::Fill {
                    locator,
                    value,
                    is_secret,
                    vault_key_hint,
                    parameter_name_hint,
                } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty Fill locator at seq {}",
                            recorded.seq
                        )));
                    }
                    let binding_match = trace
                        .parameter_bindings
                        .iter()
                        .find(|b| !b.literal_value.is_empty() && b.literal_value == *value);

                    let hint_is_sensitive = parameter_name_hint
                        .as_deref()
                        .is_some_and(is_sensitive_param_name);
                    let binding_is_sensitive = binding_match
                        .is_some_and(|b| b.is_secret || is_sensitive_param_name(&b.param_name));

                    let sensitive = *is_secret
                        || locator.is_sensitive_hint()
                        || contains_secret_material(value)
                        || hint_is_sensitive
                        || binding_is_sensitive;

                    if sensitive {
                        if let Some(vault_key) = vault_key_hint
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            steps.push(ScriptStep::Fill {
                                locator: locator.clone(),
                                value_template: String::new(),
                                secret_vault_key: Some(vault_key.to_string()),
                            });
                        } else {
                            let base_pname = parameter_name_hint
                                .as_deref()
                                .or_else(|| binding_match.map(|b| b.param_name.as_str()))
                                .map(sanitize_param_name)
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| format!("secret_field_{}", recorded.seq));
                            let pname = unique_param_name(&base_pname, true, None, &parameters);
                            let desc = binding_match
                                .map(|b| b.description.clone())
                                .filter(|d| !d.trim().is_empty())
                                .unwrap_or_else(|| {
                                    format!("Secret value for {}", locator.display_label())
                                });
                            parameters
                                .entry(pname.clone())
                                .or_insert_with(|| ScriptParameter {
                                    name: pname.clone(),
                                    description: desc,
                                    required: true,
                                    default_value: None,
                                    is_secret: true,
                                });
                            steps.push(ScriptStep::Fill {
                                locator: locator.clone(),
                                value_template: format!("{{{{{pname}}}}}"),
                                secret_vault_key: Some(format!("secret.{pname}")),
                            });
                        }
                    } else if let Some(binding) = binding_match {
                        let base_pname = Some(sanitize_param_name(&binding.param_name))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("param_{}", recorded.seq));
                        let pname = unique_param_name(
                            &base_pname,
                            false,
                            Some(value.as_str()),
                            &parameters,
                        );
                        parameters
                            .entry(pname.clone())
                            .or_insert_with(|| ScriptParameter {
                                name: pname.clone(),
                                description: if binding.description.trim().is_empty() {
                                    format!("Input for {}", locator.display_label())
                                } else {
                                    binding.description.clone()
                                },
                                required: binding.required,
                                default_value: Some(value.clone()),
                                is_secret: false,
                            });
                        steps.push(ScriptStep::Fill {
                            locator: locator.clone(),
                            value_template: format!("{{{{{pname}}}}}"),
                            secret_vault_key: None,
                        });
                    } else if let Some(hint) = parameter_name_hint
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let base_pname = Some(sanitize_param_name(hint))
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("param_{}", recorded.seq));
                        let pname = unique_param_name(
                            &base_pname,
                            false,
                            Some(value.as_str()),
                            &parameters,
                        );
                        parameters
                            .entry(pname.clone())
                            .or_insert_with(|| ScriptParameter {
                                name: pname.clone(),
                                description: format!("Input for {}", locator.display_label()),
                                required: true,
                                default_value: Some(value.clone()),
                                is_secret: false,
                            });
                        steps.push(ScriptStep::Fill {
                            locator: locator.clone(),
                            value_template: format!("{{{{{pname}}}}}"),
                            secret_vault_key: None,
                        });
                    } else {
                        steps.push(ScriptStep::Fill {
                            locator: locator.clone(),
                            value_template: value.clone(),
                            secret_vault_key: None,
                        });
                    }
                }
                RecordedActionKind::PressKey { key } => {
                    if key.trim().is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty PressKey at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::PressKey { key: key.clone() });
                }
                RecordedActionKind::Scroll { delta_x, delta_y } => {
                    steps.push(ScriptStep::Scroll {
                        delta_x: *delta_x,
                        delta_y: *delta_y,
                    });
                }
                RecordedActionKind::ExtractText {
                    locator,
                    output_key,
                } => {
                    if locator.is_empty() || output_key.trim().is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "invalid ExtractText at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::ExtractText {
                        locator: locator.clone(),
                        output_key: output_key.trim().to_string(),
                    });
                }
                RecordedActionKind::AssertVisible { locator } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty AssertVisible locator at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::AssertVisible {
                        locator: locator.clone(),
                    });
                }
                RecordedActionKind::AssertTextContains { locator, expected } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty AssertTextContains locator at seq {}",
                            recorded.seq
                        )));
                    }
                    let expected_template = apply_non_secret_bindings(
                        expected,
                        &trace.parameter_bindings,
                        &mut parameters,
                    );
                    steps.push(ScriptStep::AssertTextContains {
                        locator: locator.clone(),
                        expected_template,
                    });
                }
                RecordedActionKind::HumanCheckpoint { reason } => {
                    if reason.trim().is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty HumanCheckpoint reason at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::HumanCheckpoint {
                        reason: reason.trim().to_string(),
                    });
                }
                RecordedActionKind::SelectOption {
                    locator,
                    value,
                    label,
                    index,
                } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty SelectOption locator at seq {}",
                            recorded.seq
                        )));
                    }
                    let rendered_val = value.as_deref().map(|v| {
                        apply_non_secret_bindings(v, &trace.parameter_bindings, &mut parameters)
                    });
                    let rendered_label = label
                        .as_deref()
                        .map(|l| {
                            apply_non_secret_bindings(
                                l,
                                &trace.parameter_bindings,
                                &mut parameters,
                            )
                        })
                        .or_else(|| {
                            (rendered_val.is_none())
                                .then(|| index.map(|i| i.to_string()))
                                .flatten()
                        });
                    if rendered_val.as_deref().is_none_or(|s| s.trim().is_empty())
                        && rendered_label
                            .as_deref()
                            .is_none_or(|s| s.trim().is_empty())
                    {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "SelectOption requires value, label, or index at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::SelectOption {
                        selector: encode_locator_as_selector(locator),
                        value: rendered_val,
                        label: rendered_label,
                    });
                }
                RecordedActionKind::Hover { locator } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty Hover locator at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::Hover {
                        selector: encode_locator_as_selector(locator),
                    });
                }
                RecordedActionKind::Drag {
                    source,
                    target,
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                } => {
                    let has_locators = source.as_ref().is_some_and(|l| !l.is_empty())
                        && target.as_ref().is_some_and(|l| !l.is_empty());
                    let has_coords =
                        from_x.is_some() && from_y.is_some() && to_x.is_some() && to_y.is_some();
                    if !has_locators && !has_coords {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "Drag requires source+target locators or coordinates at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::Drag {
                        source: source.clone(),
                        target: target.clone(),
                        from_x: *from_x,
                        from_y: *from_y,
                        to_x: *to_x,
                        to_y: *to_y,
                    });
                }
                RecordedActionKind::PasteRich {
                    locator,
                    text,
                    html,
                } => {
                    if locator.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty PasteRich locator at seq {}",
                            recorded.seq
                        )));
                    }
                    if locator.is_sensitive_hint()
                        || contains_secret_material(text)
                        || html.as_deref().is_some_and(contains_secret_material)
                    {
                        return Err(BotBrowserError::SecretLeakDetected(format!(
                            "refusing to compile sensitive PasteRich content at seq {}",
                            recorded.seq
                        )));
                    }
                    let text_template =
                        apply_non_secret_bindings(text, &trace.parameter_bindings, &mut parameters);
                    let html_template = html.as_deref().map(|h| {
                        apply_non_secret_bindings(h, &trace.parameter_bindings, &mut parameters)
                    });
                    steps.push(ScriptStep::PasteRich {
                        locator: locator.clone(),
                        text_template,
                        html_template,
                    });
                }
                RecordedActionKind::HandleDialog {
                    accept,
                    prompt_text,
                } => {
                    if prompt_text.as_deref().is_some_and(contains_secret_material) {
                        return Err(BotBrowserError::SecretLeakDetected(format!(
                            "refusing to compile sensitive HandleDialog prompt_text at seq {}",
                            recorded.seq
                        )));
                    }
                    let prompt_text_template = prompt_text.as_deref().map(|p| {
                        apply_non_secret_bindings(p, &trace.parameter_bindings, &mut parameters)
                    });
                    steps.push(ScriptStep::HandleDialog {
                        accept: *accept,
                        prompt_text_template,
                    });
                }
                RecordedActionKind::UploadFiles { locator, paths } => {
                    if locator.is_empty() || paths.is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "invalid UploadFiles locator or empty paths at seq {}",
                            recorded.seq
                        )));
                    }
                    steps.push(ScriptStep::UploadFiles {
                        locator: locator.clone(),
                        paths: paths.clone(),
                    });
                }
                RecordedActionKind::WaitMs { ms } => {
                    steps.push(ScriptStep::WaitMs {
                        ms: (*ms).min(MAX_SCRIPT_WAIT_MS),
                    });
                }
                RecordedActionKind::WaitForUrl {
                    pattern,
                    timeout_ms,
                } => {
                    if pattern.trim().is_empty() {
                        return Err(BotBrowserError::ScriptCompilation(format!(
                            "empty WaitForUrl pattern at seq {}",
                            recorded.seq
                        )));
                    }
                    let rendered = apply_non_secret_bindings(
                        pattern,
                        &trace.parameter_bindings,
                        &mut parameters,
                    );
                    steps.push(ScriptStep::WaitForUrl {
                        pattern: rendered,
                        timeout_ms: *timeout_ms,
                    });
                }
                RecordedActionKind::Screenshot { name, full_page } => {
                    steps.push(ScriptStep::Screenshot {
                        name: name.clone(),
                        full_page: *full_page,
                    });
                }
            }
        }

        if steps.is_empty() {
            return Err(BotBrowserError::ScriptCompilation(
                "compiled script has zero steps".to_string(),
            ));
        }

        let app_id = meta
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("app_{}", Uuid::new_v4().simple()));

        let slug = normalize_slug(
            meta.slug
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(name),
        );

        let version = if meta.version.trim().is_empty() {
            "1.0.0".to_string()
        } else {
            meta.version.trim().to_string()
        };

        let category = if meta.category.trim().is_empty() {
            "general".to_string()
        } else {
            meta.category.trim().to_string()
        };

        let target_domains: Vec<String> = domains.into_iter().collect();
        let source_trace_summary = Some(format!(
            "trace={} steps={} domains={}",
            trace.trace_id,
            steps.len(),
            if target_domains.is_empty() {
                "none".to_string()
            } else {
                target_domains.join(",")
            }
        ));

        let app = AutomationScriptApp {
            schema_version: SCRIPT_APP_SCHEMA_VERSION,
            app_id,
            slug,
            name: name.to_string(),
            version,
            description: meta.description.trim().to_string(),
            category,
            target_domains,
            parameters: parameters.into_values().collect(),
            steps,
            required_capabilities: meta.required_capabilities,
            author_id: meta.author_id,
            source_trace_summary,
        };

        validate_script_app_safe_for_publish(&app)?;
        Ok(app)
    }
}

pub fn validate_script_app_safe_for_publish(
    app: &AutomationScriptApp,
) -> Result<(), BotBrowserError> {
    if app.schema_version == 0 {
        return Err(BotBrowserError::ScriptValidation(
            "schema_version must be >= 1".to_string(),
        ));
    }
    if app.app_id.trim().is_empty() {
        return Err(BotBrowserError::ScriptValidation(
            "app_id cannot be empty".to_string(),
        ));
    }
    if app.name.trim().is_empty() {
        return Err(BotBrowserError::ScriptValidation(
            "name cannot be empty".to_string(),
        ));
    }
    if app.version.trim().is_empty() {
        return Err(BotBrowserError::ScriptValidation(
            "version cannot be empty".to_string(),
        ));
    }
    if app.steps.is_empty() {
        return Err(BotBrowserError::ScriptValidation(
            "steps cannot be empty".to_string(),
        ));
    }
    if app.slug.trim().is_empty()
        || !app
            .slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(BotBrowserError::ScriptValidation(format!(
            "invalid slug '{}': must be non-empty [a-z0-9_-]",
            app.slug
        )));
    }

    let mut param_map: BTreeMap<&str, &ScriptParameter> = BTreeMap::new();
    for p in &app.parameters {
        let pname = p.name.trim();
        if pname.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "parameter name cannot be empty".to_string(),
            ));
        }
        if param_map.insert(pname, p).is_some() {
            return Err(BotBrowserError::ScriptValidation(format!(
                "duplicate parameter name '{pname}'"
            )));
        }
        if p.is_secret && p.default_value.as_deref().is_some_and(|v| !v.is_empty()) {
            return Err(BotBrowserError::SecretLeakDetected(format!(
                "secret parameter '{pname}' must not carry a default_value"
            )));
        }
        if is_sensitive_param_name(pname)
            && (!p.is_secret || p.default_value.as_deref().is_some_and(|v| !v.is_empty()))
        {
            return Err(BotBrowserError::SecretLeakDetected(format!(
                "sensitive parameter '{pname}' must be marked is_secret=true with no default_value"
            )));
        }
    }

    let app_val = serde_json::to_value(app).map_err(|e| {
        BotBrowserError::ScriptValidation(format!("failed to serialize app for validation: {e}"))
    })?;
    scan_json_value_for_secret_leaks(&app_val, "app", &app.parameters)?;

    for (idx, step) in app.steps.iter().enumerate() {
        match step {
            ScriptStep::Navigate { url_template } => {
                let dummy_url = replace_placeholders_with(url_template, "example");
                crate::backend::validate_navigation_url(&dummy_url).map_err(|e| {
                    BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] blocked or invalid navigate url_template: {e}"
                    ))
                })?;
            }
            ScriptStep::WaitFor {
                locator,
                timeout_ms,
            } => {
                validate_step_locator_non_empty(locator, idx)?;
                if *timeout_ms == 0 {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] WaitFor timeout_ms must be > 0"
                    )));
                }
            }
            ScriptStep::Click { locator } | ScriptStep::AssertVisible { locator } => {
                validate_step_locator_non_empty(locator, idx)?;
            }
            ScriptStep::Fill {
                locator,
                value_template,
                secret_vault_key,
            } => {
                validate_step_locator_non_empty(locator, idx)?;

                let refs_secret_param = template_uses_secret_param(value_template, &app.parameters);
                if locator.is_sensitive_hint() || refs_secret_param {
                    let has_vault_key = secret_vault_key
                        .as_deref()
                        .is_some_and(|k| !k.trim().is_empty());
                    let pure_secret_placeholder = extract_pure_placeholder(value_template)
                        .and_then(|name| param_map.get(name))
                        .is_some_and(|p| p.is_secret && p.default_value.is_none());

                    let safe_with_vault = has_vault_key
                        && (value_template.trim().is_empty() || pure_secret_placeholder);

                    if !safe_with_vault && !pure_secret_placeholder {
                        return Err(BotBrowserError::SecretLeakDetected(format!(
                            "step[{idx}] sensitive Fill must use secret_vault_key or an is_secret=true placeholder with no default"
                        )));
                    }
                }
            }
            ScriptStep::PressKey { key } => {
                if key.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] PressKey cannot be empty"
                    )));
                }
            }
            ScriptStep::Scroll { .. } => {}
            ScriptStep::ExtractText {
                locator,
                output_key,
            } => {
                validate_step_locator_non_empty(locator, idx)?;
                if output_key.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] ExtractText output_key cannot be empty"
                    )));
                }
            }
            ScriptStep::AssertTextContains { locator, .. } => {
                validate_step_locator_non_empty(locator, idx)?;
            }
            ScriptStep::HumanCheckpoint { reason } => {
                if reason.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] HumanCheckpoint reason cannot be empty"
                    )));
                }
            }
            ScriptStep::SelectOption {
                selector,
                value,
                label,
            } => {
                if selector.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] SelectOption selector cannot be empty"
                    )));
                }
                let has_val = value.as_deref().is_some_and(|s| !s.trim().is_empty());
                let has_label = label.as_deref().is_some_and(|s| !s.trim().is_empty());
                if !has_val && !has_label {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] SelectOption requires non-empty value or label"
                    )));
                }
            }
            ScriptStep::Hover { selector } => {
                if selector.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] Hover selector cannot be empty"
                    )));
                }
            }
            ScriptStep::Drag {
                source,
                target,
                from_x,
                from_y,
                to_x,
                to_y,
            } => {
                let has_locs = source.as_ref().is_some_and(|l| !l.is_empty())
                    && target.as_ref().is_some_and(|l| !l.is_empty());
                let has_coords =
                    from_x.is_some() && from_y.is_some() && to_x.is_some() && to_y.is_some();
                if !has_locs && !has_coords {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] Drag requires source/target locators or coordinates"
                    )));
                }
            }
            ScriptStep::PasteRich {
                locator,
                text_template,
                ..
            } => {
                validate_step_locator_non_empty(locator, idx)?;
                if locator.is_sensitive_hint()
                    || template_uses_secret_param(text_template, &app.parameters)
                {
                    return Err(BotBrowserError::SecretLeakDetected(format!(
                        "step[{idx}] PasteRich cannot target sensitive credential fields"
                    )));
                }
            }
            ScriptStep::HandleDialog { .. } => {}
            ScriptStep::UploadFiles { locator, paths } => {
                validate_step_locator_non_empty(locator, idx)?;
                if paths.is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] UploadFiles requires at least one file path"
                    )));
                }
                for raw in paths {
                    if raw.trim().is_empty()
                        || raw.contains("..")
                        || raw.starts_with('/')
                        || raw.starts_with('\\')
                    {
                        return Err(BotBrowserError::ScriptValidation(format!(
                            "step[{idx}] UploadFiles path '{raw}' must be a relative sandbox filename"
                        )));
                    }
                }
            }
            ScriptStep::WaitMs { .. } => {}
            ScriptStep::WaitForUrl {
                pattern,
                timeout_ms,
            } => {
                let trimmed = pattern.trim();
                if trimmed.is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] WaitForUrl pattern cannot be empty"
                    )));
                }
                if *timeout_ms == Some(0) {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] WaitForUrl timeout_ms must be > 0"
                    )));
                }
                let dummy = replace_placeholders_with(trimmed, "example");
                let lower = dummy.to_ascii_lowercase();
                if lower.starts_with("javascript:")
                    || lower.starts_with("file:")
                    || lower.starts_with("chrome-extension:")
                    || lower.starts_with("chrome:")
                    || lower.starts_with("data:")
                {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] WaitForUrl uses blocked scheme"
                    )));
                }
                if dummy.contains("://") && !dummy.contains('*') {
                    crate::backend::validate_navigation_url(&dummy).map_err(|e| {
                        BotBrowserError::ScriptValidation(format!(
                            "step[{idx}] WaitForUrl literal URL blocked by navigation policy: {e}"
                        ))
                    })?;
                }
            }
            ScriptStep::Screenshot { name, .. } => {
                if let Some(raw) = name.as_deref() {
                    if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
                        return Err(BotBrowserError::ScriptValidation(format!(
                            "step[{idx}] Screenshot name must not contain path separators or '..'"
                        )));
                    }
                }
            }
            ScriptStep::EvalJs { expression, .. } => {
                if expression.trim().is_empty() {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] EvalJs expression cannot be empty"
                    )));
                }
            }
        }
    }

    Ok(())
}

struct ControlGateGuard<'a> {
    gate: Option<&'a BrowserControlGate>,
}

impl<'a> ControlGateGuard<'a> {
    fn disarm(&mut self) {
        self.gate = None;
    }
}

impl Drop for ControlGateGuard<'_> {
    fn drop(&mut self) {
        if let Some(gate) = self.gate {
            gate.complete_ai();
        }
    }
}

struct StepExecResult {
    status: ScriptStepStatus,
    output: Option<Value>,
    screenshot_path: Option<PathBuf>,
    checkpoint: Option<ScriptCheckpointPause>,
    check_protected_page: bool,
}

impl StepExecResult {
    fn completed(output: Option<Value>, check_protected_page: bool) -> Self {
        Self {
            status: ScriptStepStatus::Completed,
            output,
            screenshot_path: None,
            checkpoint: None,
            check_protected_page,
        }
    }

    fn skipped_dry_run(output: Value) -> Self {
        Self {
            status: ScriptStepStatus::SkippedDryRun,
            output: Some(output),
            screenshot_path: None,
            checkpoint: None,
            check_protected_page: false,
        }
    }
}

pub struct DeterministicScriptRunner;

impl DeterministicScriptRunner {
    pub async fn run(
        backend: &dyn BrowserSessionBackend,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
        control: Option<&BrowserControlGate>,
    ) -> Result<ScriptReplayReport, BotBrowserError> {
        let report = Self::run_with_options_and_facts(
            backend,
            app,
            params,
            vault_resolver,
            control,
            &ScriptRunOptions::default(),
            None,
        )
        .await?;
        Ok(report.into_replay_report())
    }

    pub async fn run_with_options(
        backend: &dyn BrowserSessionBackend,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
        control: Option<&BrowserControlGate>,
        options: &ScriptRunOptions,
    ) -> Result<ScriptRunReport, BotBrowserError> {
        Self::run_with_options_and_facts(
            backend,
            app,
            params,
            vault_resolver,
            control,
            options,
            None,
        )
        .await
    }

    pub async fn run_with_options_and_facts(
        backend: &dyn BrowserSessionBackend,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
        control: Option<&BrowserControlGate>,
        options: &ScriptRunOptions,
        host_facts: Option<Arc<HostFactsCollector>>,
    ) -> Result<ScriptRunReport, BotBrowserError> {
        if app.steps.is_empty() {
            return Err(BotBrowserError::ScriptReplay(
                "cannot execute AutomationScriptApp with zero steps".to_string(),
            ));
        }
        if options.start_step_index > app.steps.len() {
            return Err(BotBrowserError::ScriptReplay(format!(
                "start_step_index {} exceeds total step count {}",
                options.start_step_index,
                app.steps.len()
            )));
        }

        let mut effective_params = options.params.clone();
        for (k, v) in params {
            effective_params.insert(k.clone(), v.clone());
        }

        // Verify all required non-vault parameters are supplied or have non-secret defaults.
        for p in &app.parameters {
            if p.required && !p.is_secret {
                let supplied = effective_params.get(&p.name).is_some();
                let has_default = p.default_value.is_some();
                if !supplied && !has_default {
                    return Err(BotBrowserError::ScriptReplay(format!(
                        "missing required script parameter '{}'",
                        p.name
                    )));
                }
            }
        }

        let run_start = Instant::now();
        if let Some(gate) = control {
            if gate.is_cancelled() {
                return Err(BotBrowserError::ControlCancelled(
                    "cancelled before start".to_string(),
                ));
            }
            gate.start_ai(format!("Running {}", app.name));
        }
        let mut gate_guard = ControlGateGuard { gate: control };

        let facts = host_facts.unwrap_or_else(|| {
            Arc::new(HostFactsCollector::new(
                format!("workflow_script:{}", app.app_id),
                options
                    .session_namespace
                    .as_deref()
                    .unwrap_or("script_session"),
            ))
        });
        let is_real_transport = backend
            .cdp_bridge()
            .is_some_and(|b| b.transport().is_real_browser_transport());

        let mut extracted_outputs: BTreeMap<String, String> = BTreeMap::new();
        let mut extracted_values: BTreeMap<String, Value> = BTreeMap::new();
        let remaining_steps = app.steps.len().saturating_sub(options.start_step_index);
        let mut step_timings: Vec<StepTimingMetric> = Vec::with_capacity(remaining_steps);
        let mut step_traces: Vec<ScriptStepTrace> = Vec::with_capacity(remaining_steps);
        let mut latest_screenshot_path: Option<PathBuf> = None;

        for (idx, step) in app.steps.iter().enumerate().skip(options.start_step_index) {
            let label = step_label(step);
            let kind_name = step_kind_name(step);

            if let Some(gate) = control {
                gate.set_active_step(idx, &label);
                if let Err(err) = gate.wait_if_paused_or_cancelled(idx).await {
                    gate.complete_ai();
                    gate_guard.disarm();
                    return Err(err);
                }
            }

            let step_start = Instant::now();
            let step_res: Result<StepExecResult, BotBrowserError> = async {
                match step {
                    ScriptStep::Navigate { url_template } => {
                        let rendered = render_template_with_extracted(
                            url_template,
                            &effective_params,
                            &extracted_outputs,
                            &extracted_values,
                            &app.parameters,
                        )?;
                        let (canonical_url, _) = validate_script_navigation_url(
                            &rendered,
                            options.origin_policy.as_ref(),
                            &options.session_allowed_origins,
                            backend.backend_kind(),
                            &facts,
                        )?;
                        if is_real_transport && !canonical_url.eq_ignore_ascii_case("about:blank") {
                            if let Err(err) = validate_navigation_dns_ips(
                                &canonical_url,
                                options.origin_policy.as_ref(),
                            )
                            .await
                            {
                                record_denied_in_facts(&facts, &canonical_url, &err);
                                return Err(err);
                            }
                        }

                        let nav = backend.navigate(&canonical_url).await?;
                        let final_url = backend
                            .current_url()
                            .await
                            .ok()
                            .filter(|u| !u.trim().is_empty())
                            .unwrap_or_else(|| nav.url.clone());

                        if !final_url.trim().eq_ignore_ascii_case("about:blank") {
                            let post_res = validate_script_navigation_url(
                                &final_url,
                                options.origin_policy.as_ref(),
                                &options.session_allowed_origins,
                                backend.backend_kind(),
                                &facts,
                            );
                            if let Err(err) = post_res {
                                let _ = backend.navigate("about:blank").await;
                                return Err(err);
                            }
                            if is_real_transport {
                                if let Err(err) = validate_navigation_dns_ips(
                                    &final_url,
                                    options.origin_policy.as_ref(),
                                )
                                .await
                                {
                                    let _ = backend.navigate("about:blank").await;
                                    record_denied_in_facts(&facts, &final_url, &err);
                                    return Err(err);
                                }
                            }
                        }

                        let final_origin = if final_url.trim().eq_ignore_ascii_case("about:blank") {
                            "about:blank".to_string()
                        } else {
                            NormalizedOrigin::parse(&final_url)
                                .map(|o| o.as_str().to_string())
                                .unwrap_or_else(|_| nav.origin.clone())
                        };
                        facts.record_navigation_observation(
                            "navigate",
                            &final_origin,
                            &final_url,
                            Some(&nav.title),
                        );
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "url": final_url,
                                "origin": final_origin,
                                "title": nav.title,
                            })),
                            true,
                        ))
                    }
                    ScriptStep::WaitFor {
                        locator,
                        timeout_ms,
                    } => {
                        let bounded = (*timeout_ms).clamp(1, MAX_SCRIPT_WAIT_MS);
                        let outcome = backend.wait_for_locator(locator, bounded).await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "matched_selector": outcome.matched_selector,
                                "matched_strategy": outcome.matched_strategy,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::Click { locator } => {
                        if options.dry_run {
                            let reason = if is_mutating_submit_locator(locator) {
                                "mutating_submit_click_skipped_in_dry_run"
                            } else {
                                "mutating_click_skipped_in_dry_run"
                            };
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": reason,
                                "locator": locator.display_label(),
                            })));
                        }
                        let outcome = backend.click_locator(locator).await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "matched_selector": outcome.matched_selector,
                                "x": outcome.x,
                                "y": outcome.y,
                            })),
                            true,
                        ))
                    }
                    ScriptStep::Fill {
                        locator,
                        value_template,
                        secret_vault_key,
                    } => {
                        let is_secret = secret_vault_key.is_some()
                            || locator.is_sensitive_hint()
                            || template_uses_secret_param(value_template, &app.parameters);

                        if options.dry_run {
                            if !is_secret {
                                let _ = render_template_with_extracted(
                                    value_template,
                                    &effective_params,
                                    &extracted_outputs,
                                    &extracted_values,
                                    &app.parameters,
                                )?;
                            }
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_fill_skipped_in_dry_run",
                                "locator": locator.display_label(),
                                "redacted": is_secret,
                            })));
                        }

                        let resolved_value: Zeroizing<String> = if let Some(vault_key) =
                            secret_vault_key
                        {
                            let current_origin = backend
                                .current_url()
                                .await
                                .ok()
                                .and_then(|u| NormalizedOrigin::parse(&u).ok())
                                .map(|o| o.as_str().to_string());

                            let fallback_secret_value = extract_pure_placeholder(value_template)
                                .and_then(|pname| {
                                    app.parameters
                                        .iter()
                                        .find(|p| {
                                            p.name == pname
                                                && p.is_secret
                                                && p.default_value.is_none()
                                        })
                                        .and_then(|p| effective_params.get(&p.name))
                                        .cloned()
                                });

                            let mut from_vault = None;
                            if let Some(resolver) = vault_resolver {
                                match resolver
                                    .resolve_secret(vault_key, current_origin.as_deref())
                                    .await
                                {
                                    Ok(secret) => from_vault = Some(secret),
                                    Err(BotBrowserError::CredentialNotFound(_))
                                        if fallback_secret_value.is_some() => {}
                                    Err(e) => Err(e)?,
                                }
                            }

                            match from_vault {
                                Some(secret) => secret,
                                None => match fallback_secret_value {
                                    Some(val) => Zeroizing::new(val),
                                    None => Err(BotBrowserError::CredentialNotFound(
                                        vault_key.clone(),
                                    ))?,
                                },
                            }
                        } else {
                            Zeroizing::new(render_template_with_extracted(
                                value_template,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?)
                        };

                        let outcome = backend
                            .fill_locator(locator, resolved_value.as_str(), is_secret)
                            .await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "matched_selector": outcome.matched_selector,
                                "redacted": is_secret,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::PressKey { key } => {
                        let is_enter_key = crate::backend::resolve_key_chord(key, 0)
                            .is_ok_and(|spec| spec.is_enter);
                        if options.dry_run {
                            let reason = if is_enter_key {
                                "enter_submit_skipped_in_dry_run"
                            } else {
                                "mutating_press_key_skipped_in_dry_run"
                            };
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": reason,
                                "key": key,
                            })));
                        }
                        backend.press_key(key).await?;
                        Ok(StepExecResult::completed(Some(json!({ "key": key })), true))
                    }
                    ScriptStep::Scroll { delta_x, delta_y } => {
                        backend.scroll(*delta_x, *delta_y).await?;
                        Ok(StepExecResult::completed(
                            Some(json!({ "delta_x": delta_x, "delta_y": delta_y })),
                            false,
                        ))
                    }
                    ScriptStep::ExtractText {
                        locator,
                        output_key,
                    } => {
                        let txt = backend.extract_text_locator(locator).await?;
                        extracted_outputs.insert(output_key.clone(), txt.clone());
                        extracted_values.insert(output_key.clone(), Value::String(txt.clone()));
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "output_key": output_key,
                                "text": txt,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::AssertVisible { locator } => {
                        let outcome = backend.wait_for_locator(locator, 2_000).await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "visible": true,
                                "matched_selector": outcome.matched_selector,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::AssertTextContains {
                        locator,
                        expected_template,
                    } => {
                        let expected = render_template_with_extracted(
                            expected_template,
                            &effective_params,
                            &extracted_outputs,
                            &extracted_values,
                            &app.parameters,
                        )?;
                        let actual = backend.extract_text_locator(locator).await?;
                        if !actual.contains(&expected) {
                            let expected_display = if template_uses_secret_param(
                                expected_template,
                                &app.parameters,
                            ) || locator.is_sensitive_hint()
                            {
                                "[REDACTED]"
                            } else {
                                expected.as_str()
                            };
                            Err(BotBrowserError::ScriptReplay(format!(
                                "AssertTextContains failed for {}: expected substring '{}', got '{}'",
                                locator.display_label(),
                                expected_display,
                                actual
                            )))
                        } else {
                            Ok(StepExecResult::completed(
                                Some(json!({ "matched": true })),
                                false,
                            ))
                        }
                    }
                    ScriptStep::HumanCheckpoint { reason } => {
                        if let Some(gate) = control {
                            gate.request_takeover(reason.clone());
                            gate.wait_if_paused_or_cancelled(idx).await?;
                            Ok(StepExecResult::completed(
                                Some(json!({ "resumed": true, "reason": reason })),
                                false,
                            ))
                        } else if options.auto_checkpoint_on_protected_page {
                            let cur_url = backend.current_url().await.unwrap_or_default();
                            let shot_path = capture_optional_checkpoint_screenshot(
                                backend,
                                options.screenshot_dir.as_deref(),
                                idx,
                                &facts,
                            )
                            .await;
                            Ok(StepExecResult {
                                status: ScriptStepStatus::CheckpointPaused,
                                output: Some(json!({
                                    "protected_kind": "human_checkpoint",
                                    "reason": reason,
                                })),
                                screenshot_path: shot_path.clone(),
                                checkpoint: Some(ScriptCheckpointPause {
                                    step_index: idx,
                                    resume_step_index: idx + 1,
                                    protected_kind: "human_checkpoint".to_string(),
                                    protected_page_kind: None,
                                    url: cur_url,
                                    reason: reason.clone(),
                                    screenshot_path: shot_path,
                                }),
                                check_protected_page: false,
                            })
                        } else {
                            Err(BotBrowserError::ScriptReplay(format!(
                                "human checkpoint '{reason}' requires BrowserControlGate"
                            )))
                        }
                    }
                    ScriptStep::SelectOption {
                        selector,
                        value,
                        label: opt_label,
                    } => {
                        let locator = parse_selector_or_locator(selector);
                        let rendered_val = match value.as_deref() {
                            Some(v) => Some(render_template_with_extracted(
                                v,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?),
                            None => None,
                        };
                        let rendered_label = match opt_label.as_deref() {
                            Some(l) => Some(render_template_with_extracted(
                                l,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?),
                            None => None,
                        };
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_select_option_skipped_in_dry_run",
                                "selector": selector,
                            })));
                        }
                        let outcome = backend
                            .select_option_locator(
                                &locator,
                                rendered_label.as_deref(),
                                rendered_val.as_deref(),
                                None,
                            )
                            .await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "selector": selector,
                                "selected": outcome.extracted_text,
                                "matched_strategy": outcome.matched_strategy,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::Hover { selector } => {
                        let locator = parse_selector_or_locator(selector);
                        let outcome = backend.hover_locator(&locator).await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "selector": selector,
                                "x": outcome.x,
                                "y": outcome.y,
                                "matched_strategy": outcome.matched_strategy,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::Drag {
                        source,
                        target,
                        from_x,
                        from_y,
                        to_x,
                        to_y,
                    } => {
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_drag_skipped_in_dry_run",
                            })));
                        }
                        let outcome = match (source, target) {
                            (Some(s), Some(t)) => backend.drag_locator(s, t).await?,
                            _ => match (from_x, from_y, to_x, to_y) {
                                (Some(fx), Some(fy), Some(tx), Some(ty)) => {
                                    backend.drag_coords(*fx, *fy, *tx, *ty).await?
                                }
                                _ => {
                                    return Err(BotBrowserError::ScriptReplay(
                                        "Drag step missing source/target or coordinates"
                                            .to_string(),
                                    ));
                                }
                            },
                        };
                        Ok(StepExecResult::completed(
                            Some(json!({ "x": outcome.x, "y": outcome.y })),
                            false,
                        ))
                    }
                    ScriptStep::PasteRich {
                        locator,
                        text_template,
                        html_template,
                    } => {
                        let text = render_template_with_extracted(
                            text_template,
                            &effective_params,
                            &extracted_outputs,
                            &extracted_values,
                            &app.parameters,
                        )?;
                        let html = match html_template.as_deref() {
                            Some(h) => Some(render_template_with_extracted(
                                h,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?),
                            None => None,
                        };
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_paste_rich_skipped_in_dry_run",
                                "locator": locator.display_label(),
                            })));
                        }
                        let outcome = backend
                            .paste_rich_text(locator, &text, html.as_deref())
                            .await?;
                        Ok(StepExecResult::completed(
                            Some(json!({ "x": outcome.x, "y": outcome.y })),
                            false,
                        ))
                    }
                    ScriptStep::HandleDialog {
                        accept,
                        prompt_text_template,
                    } => {
                        let prompt = match prompt_text_template.as_deref() {
                            Some(p) => Some(render_template_with_extracted(
                                p,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?),
                            None => None,
                        };
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_handle_dialog_skipped_in_dry_run",
                                "accept": accept,
                            })));
                        }
                        let _ = backend
                            .handle_js_dialog(*accept, prompt.as_deref())
                            .await?;
                        Ok(StepExecResult::completed(
                            Some(json!({ "accept": accept })),
                            false,
                        ))
                    }
                    ScriptStep::UploadFiles { locator, paths } => {
                        let mut resolved = Vec::with_capacity(paths.len());
                        for p in paths {
                            let rendered = render_template_with_extracted(
                                p,
                                &effective_params,
                                &extracted_outputs,
                                &extracted_values,
                                &app.parameters,
                            )?;
                            resolved.push(PathBuf::from(rendered));
                        }
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "mutating_upload_files_skipped_in_dry_run",
                                "locator": locator.display_label(),
                                "count": resolved.len(),
                            })));
                        }
                        let outcome = backend
                            .upload_sandboxed_files(locator, &resolved)
                            .await?;
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "count": resolved.len(),
                                "matched_selector": outcome.matched_selector,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::WaitMs { ms } => {
                        let bounded = (*ms).min(MAX_SCRIPT_WAIT_MS);
                        let sleep_ms = if options.dry_run {
                            bounded.min(250)
                        } else {
                            bounded
                        };
                        if sleep_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                        }
                        Ok(StepExecResult::completed(
                            Some(json!({
                                "requested_ms": ms,
                                "slept_ms": sleep_ms,
                            })),
                            false,
                        ))
                    }
                    ScriptStep::WaitForUrl {
                        pattern,
                        timeout_ms,
                    } => {
                        let rendered_pattern = render_template_with_extracted(
                            pattern,
                            &effective_params,
                            &extracted_outputs,
                            &extracted_values,
                            &app.parameters,
                        )?;
                        let effective_timeout = timeout_ms
                            .unwrap_or(DEFAULT_WAIT_FOR_URL_TIMEOUT_MS)
                            .clamp(1, MAX_SCRIPT_WAIT_MS);
                        let deadline = Instant::now() + Duration::from_millis(effective_timeout);
                        let mut last_url = String::new();
                        loop {
                            if let Some(gate) = control {
                                if gate.is_cancelled() {
                                    return Err(BotBrowserError::ControlCancelled(format!(
                                        "cancelled during WaitForUrl at step {idx}"
                                    )));
                                }
                            }
                            if let Ok(cur) = backend.current_url().await {
                                if url_matches_pattern(&cur, &rendered_pattern) {
                                    if let Ok(orig) = NormalizedOrigin::parse(&cur) {
                                        facts.record_origin_observation(
                                            "wait_for_url",
                                            orig.as_str(),
                                            &cur,
                                        );
                                    }
                                    return Ok(StepExecResult::completed(
                                        Some(json!({
                                            "url": cur,
                                            "pattern": rendered_pattern,
                                        })),
                                        true,
                                    ));
                                }
                                last_url = cur;
                            }
                            let now = Instant::now();
                            if now >= deadline {
                                return Err(BotBrowserError::ScriptReplay(format!(
                                    "WaitForUrl timed out after {effective_timeout}ms waiting for '{}' (last url: '{}')",
                                    rendered_pattern, last_url
                                )));
                            }
                            let rem = deadline.saturating_duration_since(now);
                            tokio::time::sleep(rem.min(Duration::from_millis(50))).await;
                        }
                    }
                    ScriptStep::Screenshot { name, full_page } => {
                        let want_full = full_page.unwrap_or(false);
                        let png = if want_full {
                            if let Some(bridge) = backend.cdp_bridge() {
                                bridge.capture_screenshot_png(true).await?
                            } else {
                                backend.capture_screenshot().await?
                            }
                        } else {
                            backend.capture_screenshot().await?
                        };
                        let saved_path = if let Some(ref dir) = options.screenshot_dir {
                            let path = save_screenshot_png(dir, name.as_deref(), idx, &png)?;
                            facts.set_latest_screenshot_path(Some(path.clone()));
                            Some(path)
                        } else {
                            None
                        };
                        Ok(StepExecResult {
                            status: ScriptStepStatus::Completed,
                            output: Some(json!({
                                "bytes": png.len(),
                                "full_page": want_full,
                                "screenshot_path": saved_path.as_ref().map(|p| p.display().to_string()),
                            })),
                            screenshot_path: saved_path,
                            checkpoint: None,
                            check_protected_page: false,
                        })
                    }
                    ScriptStep::EvalJs {
                        expression,
                        save_as,
                    } => {
                        let rendered_expr = render_js_template_with_extracted(
                            expression,
                            &effective_params,
                            &extracted_outputs,
                            &extracted_values,
                            &app.parameters,
                        )?;
                        if options.dry_run {
                            return Ok(StepExecResult::skipped_dry_run(json!({
                                "dry_run_skipped": true,
                                "reason": "eval_js_skipped_in_dry_run",
                                "save_as": save_as,
                            })));
                        }
                        let val = backend.eval_observer_js(&rendered_expr).await?;
                        if let Some(key) = save_as
                            .as_deref()
                            .map(str::trim)
                            .filter(|k| !k.is_empty())
                        {
                            let as_str = match &val {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            extracted_outputs.insert(key.to_string(), as_str);
                            extracted_values.insert(key.to_string(), val.clone());
                        }
                        Ok(StepExecResult::completed(Some(val), false))
                    }
                }
            }
            .await;

            let duration_ms = step_start.elapsed().as_millis() as u64;
            let url_after = backend.current_url().await.ok();

            match step_res {
                Ok(mut exec) => {
                    if let Some(ref shot) = exec.screenshot_path {
                        latest_screenshot_path = Some(shot.clone());
                    }

                    // Automatic host-verified protected-page detection (login / CAPTCHA / payment):
                    // stop deterministically and hand off a resumable checkpoint instead of
                    // continuing into a broken login wall or empty page.
                    if exec.checkpoint.is_none()
                        && options.auto_checkpoint_on_protected_page
                        && exec.check_protected_page
                    {
                        if let Ok(Some(matched)) = backend.classify_protected_page().await {
                            let protected_kind = match matched.kind {
                                browser_policy::ProtectedPageKind::AuthRequired => "auth_required",
                                browser_policy::ProtectedPageKind::CaptchaChallenge => {
                                    "captcha_challenge"
                                }
                                browser_policy::ProtectedPageKind::PaymentRequired => {
                                    "payment_required"
                                }
                            };
                            let cur_url = url_after.clone().unwrap_or_default();
                            let origin_str = NormalizedOrigin::parse(&cur_url)
                                .map(|o| o.as_str().to_string())
                                .unwrap_or_else(|_| cur_url.clone());
                            facts.record_takeover(TakeoverReason::from_protected_page(
                                &origin_str,
                                &matched,
                                false,
                            ));
                            let shot_path = capture_optional_checkpoint_screenshot(
                                backend,
                                options.screenshot_dir.as_deref(),
                                idx,
                                &facts,
                            )
                            .await;
                            if let Some(ref shot) = shot_path {
                                latest_screenshot_path = Some(shot.clone());
                            }
                            let reason = format!(
                                "Protected page detected ({}): {}",
                                matched.code, matched.signal
                            );
                            exec.status = ScriptStepStatus::CheckpointPaused;
                            exec.screenshot_path = shot_path.clone();
                            exec.output = Some(json!({
                                "protected_kind": protected_kind,
                                "code": matched.code,
                                "signal": matched.signal,
                                "url": cur_url,
                            }));
                            exec.checkpoint = Some(ScriptCheckpointPause {
                                step_index: idx,
                                resume_step_index: idx + 1,
                                protected_kind: protected_kind.to_string(),
                                protected_page_kind: Some(matched.kind),
                                url: cur_url,
                                reason,
                                screenshot_path: shot_path,
                            });
                        }
                    }

                    let paused_cp = exec.checkpoint.take();
                    step_timings.push(StepTimingMetric {
                        step_index: Some(idx),
                        operation: kind_name.to_string(),
                        label: label.clone(),
                        backend: Some(backend.backend_kind()),
                        duration_ms,
                        success: paused_cp.is_none(),
                        timestamp_ms: Utc::now().timestamp_millis(),
                        detail: paused_cp.as_ref().map(|c| c.reason.clone()),
                    });
                    step_traces.push(ScriptStepTrace {
                        step_index: idx,
                        step_kind: kind_name.to_string(),
                        label,
                        status: exec.status,
                        duration_ms,
                        url_after: url_after.clone(),
                        output: exec.output,
                        screenshot_path: exec.screenshot_path,
                        error: None,
                    });

                    if let Some(cp) = paused_cp {
                        if let Some(gate) = control {
                            gate.complete_ai();
                        }
                        gate_guard.disarm();
                        return Ok(ScriptRunReport {
                            app_id: app.app_id.clone(),
                            version: app.version.clone(),
                            success: false,
                            paused_for_checkpoint: true,
                            dry_run: options.dry_run,
                            start_step_index: options.start_step_index,
                            steps_executed: step_traces.len(),
                            extracted_outputs,
                            extracted_values,
                            step_timings,
                            step_traces,
                            total_duration_ms: run_start.elapsed().as_millis() as u64,
                            used_llm: false,
                            final_url: url_after.or_else(|| Some(cp.url.clone())),
                            latest_screenshot_path,
                            checkpoint: Some(cp),
                            host_facts: Some(facts.snapshot()),
                            error: None,
                        });
                    }
                }
                Err(err) => {
                    let err_msg = err.to_string();
                    step_timings.push(StepTimingMetric {
                        step_index: Some(idx),
                        operation: kind_name.to_string(),
                        label: label.clone(),
                        backend: Some(backend.backend_kind()),
                        duration_ms,
                        success: false,
                        timestamp_ms: Utc::now().timestamp_millis(),
                        detail: Some(err_msg.clone()),
                    });
                    step_traces.push(ScriptStepTrace {
                        step_index: idx,
                        step_kind: kind_name.to_string(),
                        label,
                        status: ScriptStepStatus::Failed,
                        duration_ms,
                        url_after: url_after.clone(),
                        output: None,
                        screenshot_path: None,
                        error: Some(err_msg.clone()),
                    });

                    if let Some(gate) = control {
                        gate.complete_ai();
                    }
                    gate_guard.disarm();

                    if matches!(
                        err,
                        BotBrowserError::ControlCancelled(_)
                            | BotBrowserError::ApprovalRequired { .. }
                            | BotBrowserError::CredentialNotFound(_)
                            | BotBrowserError::OriginDenied { .. }
                            | BotBrowserError::OriginApprovalRequired { .. }
                    ) {
                        return Err(err);
                    }

                    return Ok(ScriptRunReport {
                        app_id: app.app_id.clone(),
                        version: app.version.clone(),
                        success: false,
                        paused_for_checkpoint: false,
                        dry_run: options.dry_run,
                        start_step_index: options.start_step_index,
                        steps_executed: step_traces.len(),
                        extracted_outputs,
                        extracted_values,
                        step_timings,
                        step_traces,
                        total_duration_ms: run_start.elapsed().as_millis() as u64,
                        used_llm: false,
                        final_url: url_after,
                        latest_screenshot_path,
                        checkpoint: None,
                        host_facts: Some(facts.snapshot()),
                        error: Some(err_msg),
                    });
                }
            }
        }

        if let Some(gate) = control {
            gate.complete_ai();
        }
        gate_guard.disarm();

        let final_url = backend.current_url().await.ok();
        Ok(ScriptRunReport {
            app_id: app.app_id.clone(),
            version: app.version.clone(),
            success: true,
            paused_for_checkpoint: false,
            dry_run: options.dry_run,
            start_step_index: options.start_step_index,
            steps_executed: step_traces.len(),
            extracted_outputs,
            extracted_values,
            step_timings,
            step_traces,
            total_duration_ms: run_start.elapsed().as_millis() as u64,
            used_llm: false,
            final_url,
            latest_screenshot_path,
            checkpoint: None,
            host_facts: Some(facts.snapshot()),
            error: None,
        })
    }
}

fn record_denied_in_facts(facts: &HostFactsCollector, url: &str, err: &BotBrowserError) {
    if let BotBrowserError::OriginDenied { code, reason } = err {
        facts.record_blocked_origin(
            url,
            browser_policy::destination_origin(url),
            code.clone(),
            reason.clone(),
        );
    }
}

fn validate_script_navigation_url(
    url: &str,
    explicit_policy: Option<&browser_policy::OriginPolicyConfig>,
    session_allowed_origins: &[String],
    backend_kind: BrowserBackendKind,
    facts: &HostFactsCollector,
) -> Result<(String, Option<NormalizedOrigin>), BotBrowserError> {
    let trimmed = url.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(("about:blank".to_string(), None));
    }

    if let Some(policy) = explicit_policy {
        return match validate_and_canonicalize_navigation_url(
            trimmed,
            Some(policy),
            session_allowed_origins,
        ) {
            Ok(pair) => Ok(pair),
            Err(err) => {
                record_denied_in_facts(facts, trimmed, &err);
                Err(err)
            }
        };
    }

    let default_policy = browser_policy::OriginPolicyConfig {
        allow_loopback_dev: backend_kind == BrowserBackendKind::MockCdp,
        ..Default::default()
    };
    if let browser_policy::OriginDecision::Deny { code, reason } =
        browser_policy::evaluate_origin_policy(trimmed, &default_policy, session_allowed_origins)
    {
        let err = BotBrowserError::OriginDenied {
            code: origin_deny_code_str(code).to_string(),
            reason,
        };
        record_denied_in_facts(facts, trimmed, &err);
        return Err(err);
    }

    let parsed = NormalizedOrigin::parse(trimmed)?;
    Ok((trimmed.to_string(), Some(parsed)))
}

async fn capture_optional_checkpoint_screenshot(
    backend: &dyn BrowserSessionBackend,
    screenshot_dir: Option<&Path>,
    step_idx: usize,
    facts: &HostFactsCollector,
) -> Option<PathBuf> {
    let dir = screenshot_dir?;
    let png = backend.capture_screenshot().await.ok()?;
    if png.is_empty() {
        return None;
    }
    let name = format!("checkpoint_step_{step_idx:03}");
    let path = save_screenshot_png(dir, Some(&name), step_idx, &png).ok()?;
    facts.set_latest_screenshot_path(Some(path.clone()));
    Some(path)
}

fn sanitize_screenshot_filename(name: Option<&str>, step_idx: usize) -> String {
    let raw = name.unwrap_or("").trim();
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            cleaned.push(ch);
        } else if !cleaned.ends_with('_') && !cleaned.is_empty() {
            cleaned.push('_');
        }
    }
    let cleaned = cleaned.trim_matches(['.', '_']);
    if cleaned.is_empty() {
        format!("step_{step_idx:03}.png")
    } else if cleaned.to_ascii_lowercase().ends_with(".png") {
        cleaned.to_string()
    } else {
        format!("{cleaned}.png")
    }
}

fn save_screenshot_png(
    dir: &Path,
    name: Option<&str>,
    step_idx: usize,
    png_bytes: &[u8],
) -> Result<PathBuf, BotBrowserError> {
    std::fs::create_dir_all(dir)?;
    let filename = sanitize_screenshot_filename(name, step_idx);
    let path = dir.join(filename);
    std::fs::write(&path, png_bytes)?;
    Ok(path)
}

fn url_matches_pattern(url: &str, pattern: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if !pat.contains('*') {
        return url.contains(pat);
    }
    let u: Vec<char> = url.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    let (mut ui, mut pi) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);
    while ui < u.len() {
        if pi < p.len() && p[pi] == u[ui] {
            ui += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ui;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ui = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Renders `{{param_name}}` placeholders inside JS expressions when the identifier (or dotted path)
/// matches an extracted step output/value, supplied parameter, or declared script parameter,
/// preserving ordinary JavaScript object literals.
fn render_js_template_with_extracted(
    expression: &str,
    supplied: &BTreeMap<String, String>,
    extracted_outputs: &BTreeMap<String, String>,
    extracted_values: &BTreeMap<String, Value>,
    declared: &[ScriptParameter],
) -> Result<String, BotBrowserError> {
    let mut out = String::with_capacity(expression.len());
    let mut rest = expression;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = after_start[..end].trim();
        let is_ident_path = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        if is_ident_path {
            if let Some(resolved) =
                resolve_extracted_placeholder(key, extracted_outputs, extracted_values)
            {
                out.push_str(&resolved);
                rest = &after_start[end + 2..];
                continue;
            }
            if let Some(v) = supplied.get(key) {
                out.push_str(v);
                rest = &after_start[end + 2..];
                continue;
            }
            if let Some(param) = declared.iter().find(|p| p.name == key) {
                if let Some(def) = param.default_value.as_deref() {
                    out.push_str(def);
                    rest = &after_start[end + 2..];
                    continue;
                }
                return Err(BotBrowserError::ScriptReplay(format!(
                    "missing value for JS template parameter '{key}'"
                )));
            }
        }
        out.push_str(&rest[start..start + 2 + end + 2]);
        rest = &after_start[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn resolve_extracted_placeholder(
    key: &str,
    extracted_outputs: &BTreeMap<String, String>,
    extracted_values: &BTreeMap<String, Value>,
) -> Option<String> {
    if let Some(s) = extracted_outputs.get(key) {
        return Some(s.clone());
    }
    if let Some(val) = extracted_values.get(key) {
        return Some(match val {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    }
    if key.contains('.') {
        let mut parts = key.split('.');
        let root = parts.next()?;
        let mut cur = extracted_values.get(root)?;
        for seg in parts {
            cur = match cur {
                Value::Object(map) => map.get(seg)?,
                Value::Array(arr) => arr.get(seg.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        return Some(match cur {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
    }
    None
}

fn encode_locator_as_selector(locator: &SemanticLocator) -> String {
    if let Some(css) = locator.css_selector.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if locator.test_id.is_none()
            && locator.aria_label.is_none()
            && locator.role.is_none()
            && locator.text_anchor.is_none()
            && locator.name_attr.is_none()
            && locator.ref_id.is_none()
        {
            return css.to_string();
        }
    }
    if let Some(tid) = locator.test_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("testid:{tid}");
    }
    if let Some(aria) = locator.aria_label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("aria:{aria}");
    }
    if let (Some(role), Some(text)) = (
        locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        locator.text_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        let quoted = serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""));
        return format!("loc=role:{role}[name={quoted}]");
    }
    if let Some(nm) = locator.name_attr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("name:{nm}");
    }
    if let Some(rid) = locator.ref_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("ref:{rid}");
    }
    if let Some(css) = locator.css_selector.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return css.to_string();
    }
    if let Some(txt) = locator.text_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("text:{txt}");
    }
    if let Some(role) = locator.role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("loc=role:{role}");
    }
    String::new()
}

fn parse_selector_or_locator(raw: &str) -> SemanticLocator {
    let trimmed = raw.trim();
    if let Some(tid) = trimmed.strip_prefix("testid:") {
        return SemanticLocator::by_test_id(tid.trim());
    }
    if let Some(aria) = trimmed.strip_prefix("aria:") {
        return SemanticLocator::by_aria_label(aria.trim());
    }
    if let Some(nm) = trimmed.strip_prefix("name:") {
        return SemanticLocator::by_name(nm.trim());
    }
    if let Some(rid) = trimmed.strip_prefix("ref:") {
        return SemanticLocator::by_ref_id(rid.trim());
    }
    if let Some(txt) = trimmed.strip_prefix("text:") {
        return SemanticLocator::by_text(txt.trim());
    }
    if trimmed.starts_with("loc=")
        || trimmed.starts_with("xpath=")
        || trimmed.starts_with("el_")
        || trimmed.starts_with('@')
    {
        return SemanticLocator::from_stable_locator(trimmed);
    }
    SemanticLocator::from_css(trimmed)
}

fn deserialize_semantic_locator_compat<'de, D>(
    deserializer: D,
) -> Result<SemanticLocator, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::String(s) => Ok(parse_selector_or_locator(&s)),
        Value::Object(_) => serde_json::from_value(val).map_err(serde::de::Error::custom),
        other => Err(serde::de::Error::custom(format!(
            "expected SemanticLocator object or selector string, got {other}"
        ))),
    }
}

fn deserialize_selector_or_locator_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match val {
        Value::String(s) => Ok(s),
        Value::Object(_) => {
            let loc: SemanticLocator =
                serde_json::from_value(val).map_err(serde::de::Error::custom)?;
            Ok(encode_locator_as_selector(&loc))
        }
        other => Err(serde::de::Error::custom(format!(
            "expected selector string or SemanticLocator object, got {other}"
        ))),
    }
}

fn is_mutating_submit_locator(locator: &SemanticLocator) -> bool {
    const KEYWORDS: &[&str] = &[
        "submit",
        "confirm",
        "checkout",
        "pay",
        "declare",
        "delete",
        "remove",
        "commit",
        "publish",
        "提交",
        "申报",
        "确认",
        "支付",
        "缴税",
        "报税",
        "删除",
    ];
    for field in [
        locator.test_id.as_deref(),
        locator.aria_label.as_deref(),
        locator.text_anchor.as_deref(),
        locator.css_selector.as_deref(),
        locator.name_attr.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let lower = field.to_ascii_lowercase();
        if KEYWORDS.iter().any(|kw| lower.contains(kw)) {
            return true;
        }
    }
    false
}

fn validate_secret_vault_key_at(
    vk: &str,
    context: &str,
    params: &[ScriptParameter],
    depth: usize,
) -> Result<(), BotBrowserError> {
    if vk.contains('=') {
        return Err(BotBrowserError::SecretLeakDetected(format!(
            "plaintext '=' assignment detected in {context}"
        )));
    }
    let trimmed = vk.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(after_basic_idx) = lower.find("basic ") {
        let valid_boundary =
            after_basic_idx == 0 || !lower.as_bytes()[after_basic_idx - 1].is_ascii_alphanumeric();
        if valid_boundary {
            let after_basic = &trimmed[after_basic_idx + 6..];
            let tok = after_basic.split_whitespace().next().unwrap_or("");
            if tok.len() >= 8
                && tok.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-' | ':')
                })
                && tok
                    .chars()
                    .any(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext Basic credential detected in {context}"
                )));
            }
        }
    }

    let scan_target = trimmed
        .strip_suffix(":password")
        .or_else(|| trimmed.strip_suffix(":username"))
        .or_else(|| trimmed.strip_suffix(":totp"))
        .unwrap_or(trimmed);
    scan_text_for_secret_leaks_with_depth(scan_target, context, params, depth)
}

fn validate_step_locator_non_empty(
    locator: &SemanticLocator,
    idx: usize,
) -> Result<(), BotBrowserError> {
    if locator.is_empty() {
        return Err(BotBrowserError::ScriptValidation(format!(
            "step[{idx}] locator cannot be empty"
        )));
    }
    Ok(())
}

fn unique_param_name(
    base: &str,
    want_secret: bool,
    expected_non_secret_default: Option<&str>,
    parameters: &BTreeMap<String, ScriptParameter>,
) -> String {
    let matches_existing = |cand: &str| -> bool {
        match parameters.get(cand) {
            None => true,
            Some(existing) => {
                if existing.is_secret != want_secret {
                    return false;
                }
                if want_secret {
                    existing.default_value.is_none()
                } else {
                    match expected_non_secret_default {
                        Some(val) => existing.default_value.as_deref() == Some(val),
                        None => true,
                    }
                }
            }
        }
    };
    if matches_existing(base) {
        return base.to_string();
    }
    let suffix = if want_secret { "secret" } else { "param" };
    let first_try = format!("{base}_{suffix}");
    if matches_existing(&first_try) {
        return first_try;
    }
    let mut counter = 2usize;
    loop {
        let cand = format!("{base}_{suffix}_{counter}");
        if matches_existing(&cand) {
            return cand;
        }
        counter += 1;
    }
}

fn sanitize_param_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn normalize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "automation-script".to_string()
    } else {
        trimmed.to_string()
    }
}

fn encode_query_component_preserving_placeholders(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        let prefix = &rest[..start];
        if !prefix.is_empty() {
            for chunk in url::form_urlencoded::byte_serialize(prefix.as_bytes()) {
                out.push_str(chunk);
            }
        }
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("}}") {
            out.push_str(&rest[start..start + 2 + end + 2]);
            rest = &after_start[end + 2..];
        } else {
            for chunk in url::form_urlencoded::byte_serialize(rest[start..].as_bytes()) {
                out.push_str(chunk);
            }
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        for chunk in url::form_urlencoded::byte_serialize(rest.as_bytes()) {
            out.push_str(chunk);
        }
    }
    out
}

fn restore_encoded_placeholders(s: &str, parameters: &BTreeMap<String, ScriptParameter>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if i + 6 <= bytes.len() && bytes[i..i + 6].eq_ignore_ascii_case(b"%7b%7b") {
            let tail = &bytes[i + 6..];
            if let Some(rel_end) = tail
                .windows(6)
                .position(|w| w.eq_ignore_ascii_case(b"%7d%7d"))
            {
                if let Ok(name) = std::str::from_utf8(&tail[..rel_end]) {
                    if !name.is_empty()
                        && (parameters.contains_key(name)
                            || name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                    {
                        out.push_str("{{");
                        out.push_str(name);
                        out.push_str("}}");
                        i += 6 + rel_end + 6;
                        continue;
                    }
                }
            }
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn replace_outside_placeholders(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || !input.contains(needle) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        let before = &rest[..start];
        out.push_str(&before.replace(needle, replacement));
        let after_start = &rest[start + 2..];
        if let Some(end) = after_start.find("}}") {
            out.push_str(&rest[start..start + 2 + end + 2]);
            rest = &after_start[end + 2..];
        } else {
            out.push_str(&rest[start..].replace(needle, replacement));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        out.push_str(&rest.replace(needle, replacement));
    }
    out
}

fn sanitize_navigate_url_template(
    raw_url: &str,
    bindings: &[TraceParameterBinding],
    parameters: &mut BTreeMap<String, ScriptParameter>,
) -> Result<String, BotBrowserError> {
    let mut url_out = raw_url.to_string();
    if let Ok(parsed) = Url::parse(&url_out) {
        let mut new_query: Option<String> = None;
        let mut query_modified = false;

        if parsed.query().is_some() {
            let mut encoded_pairs: Vec<String> = Vec::new();
            for (k, v) in parsed.query_pairs() {
                let k_str = k.as_ref();
                let v_str = v.as_ref();
                if (is_sensitive_param_name(k_str) || contains_secret_material(v_str))
                    && extract_pure_placeholder(v_str).is_none()
                {
                    let base_pname = {
                        let s = sanitize_param_name(k_str);
                        if s.is_empty() {
                            "secret_query_param".to_string()
                        } else {
                            s
                        }
                    };
                    let pname = unique_param_name(&base_pname, true, None, parameters);
                    parameters
                        .entry(pname.clone())
                        .or_insert_with(|| ScriptParameter {
                            name: pname.clone(),
                            description: format!("Sensitive query parameter '{k_str}'"),
                            required: true,
                            default_value: None,
                            is_secret: true,
                        });
                    let enc_k = encode_query_component_preserving_placeholders(k_str);
                    encoded_pairs.push(format!("{enc_k}={{{{{pname}}}}}"));
                    query_modified = true;
                } else {
                    let enc_k = encode_query_component_preserving_placeholders(k_str);
                    let enc_v = encode_query_component_preserving_placeholders(v_str);
                    encoded_pairs.push(format!("{enc_k}={enc_v}"));
                }
            }
            if query_modified {
                new_query = Some(encoded_pairs.join("&"));
            }
        }

        let orig_fragment = parsed.fragment().map(ToString::to_string);
        let mut new_fragment: Option<String> = orig_fragment.clone();
        let mut fragment_modified = false;

        if let Some(frag) = orig_fragment.as_deref() {
            if !frag.is_empty() {
                let mut frag_parts: Vec<String> = Vec::new();
                for part in frag.split('&') {
                    if extract_pure_placeholder(part).is_some() {
                        frag_parts.push(part.to_string());
                        continue;
                    }
                    let kv_candidate = if let Some((fk, fv)) = part.split_once('=') {
                        Some((fk.to_string(), fv.to_string(), fk.to_string()))
                    } else {
                        let decoded_part = percent_decode_for_scan(part);
                        decoded_part.split_once('=').map(|(fk, fv)| {
                            (
                                fk.to_string(),
                                fv.to_string(),
                                encode_query_component_preserving_placeholders(fk),
                            )
                        })
                    };

                    if let Some((fk, fv, fk_out)) = kv_candidate {
                        if (is_sensitive_param_name(&fk) || contains_secret_material(&fv))
                            && extract_pure_placeholder(&fv).is_none()
                        {
                            let base_pname = {
                                let s = sanitize_param_name(&fk);
                                if s.is_empty() {
                                    "secret_fragment_param".to_string()
                                } else {
                                    s
                                }
                            };
                            let pname = unique_param_name(&base_pname, true, None, parameters);
                            parameters
                                .entry(pname.clone())
                                .or_insert_with(|| ScriptParameter {
                                    name: pname.clone(),
                                    description: format!("Sensitive fragment parameter '{fk}'"),
                                    required: true,
                                    default_value: None,
                                    is_secret: true,
                                });
                            frag_parts.push(format!("{fk_out}={{{{{pname}}}}}"));
                            fragment_modified = true;
                            continue;
                        }
                    }

                    if contains_secret_material(part) {
                        let pname = unique_param_name("secret_fragment", true, None, parameters);
                        parameters
                            .entry(pname.clone())
                            .or_insert_with(|| ScriptParameter {
                                name: pname.clone(),
                                description: "Sensitive URL fragment".to_string(),
                                required: true,
                                default_value: None,
                                is_secret: true,
                            });
                        frag_parts.push(format!("{{{{{pname}}}}}"));
                        fragment_modified = true;
                        continue;
                    }

                    frag_parts.push(part.to_string());
                }
                if fragment_modified {
                    new_fragment = Some(frag_parts.join("&"));
                }
            }
        }

        if query_modified || fragment_modified {
            let mut rebuilt = parsed.clone();
            rebuilt.set_query(None);
            rebuilt.set_fragment(None);
            let mut out =
                restore_encoded_placeholders(rebuilt.as_str().trim_end_matches('?'), parameters);
            if let Some(q) = new_query.as_deref().or_else(|| parsed.query()) {
                out.push('?');
                out.push_str(q);
            }
            if let Some(f) = new_fragment.as_deref() {
                out.push('#');
                out.push_str(&restore_encoded_placeholders(f, parameters));
            }
            url_out = out;
        }
    }
    Ok(apply_non_secret_bindings(&url_out, bindings, parameters))
}

fn apply_non_secret_bindings(
    raw: &str,
    bindings: &[TraceParameterBinding],
    parameters: &mut BTreeMap<String, ScriptParameter>,
) -> String {
    let mut out = raw.to_string();
    for b in bindings {
        if b.literal_value.is_empty() {
            continue;
        }
        let replaced = replace_outside_placeholders(&out, &b.literal_value, "");
        if replaced.len() != out.len() {
            let base_pname = sanitize_param_name(&b.param_name);
            if base_pname.is_empty() {
                continue;
            }
            let want_secret = b.is_secret || is_sensitive_param_name(&base_pname);
            let expected_default = if want_secret {
                None
            } else {
                Some(b.literal_value.as_str())
            };
            let pname = unique_param_name(&base_pname, want_secret, expected_default, parameters);
            let placeholder = format!("{{{{{pname}}}}}");
            out = replace_outside_placeholders(&out, &b.literal_value, &placeholder);
            parameters
                .entry(pname.clone())
                .or_insert_with(|| ScriptParameter {
                    name: pname,
                    description: b.description.clone(),
                    required: b.required,
                    default_value: if want_secret {
                        None
                    } else {
                        Some(b.literal_value.clone())
                    },
                    is_secret: want_secret,
                });
        }
    }
    out
}

fn render_template_with_extracted(
    template: &str,
    supplied: &BTreeMap<String, String>,
    extracted_outputs: &BTreeMap<String, String>,
    extracted_values: &BTreeMap<String, Value>,
    declared: &[ScriptParameter],
) -> Result<String, BotBrowserError> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let key = after_start[..end].trim();
        let val = if let Some(extracted) =
            resolve_extracted_placeholder(key, extracted_outputs, extracted_values)
        {
            extracted
        } else if let Some(v) = supplied.get(key) {
            v.clone()
        } else if let Some(param) = declared.iter().find(|p| p.name == key) {
            if let Some(def) = param.default_value.as_deref() {
                def.to_string()
            } else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "missing value for template parameter '{key}'"
                )));
            }
        } else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "missing value for template parameter '{key}'"
            )));
        };
        out.push_str(&val);
        rest = &after_start[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn replace_placeholders_with(template: &str, replacement: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            out.push_str(replacement);
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn extract_pure_placeholder(template: &str) -> Option<&str> {
    let trimmed = template.trim();
    let inner = trimmed.strip_prefix("{{")?.strip_suffix("}}")?.trim();
    if inner.is_empty() || inner.contains("{{") || inner.contains("}}") {
        return None;
    }
    Some(inner)
}

fn template_uses_secret_param(template: &str, params: &[ScriptParameter]) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let key = after[..end].trim();
        if params.iter().any(|p| p.name == key && p.is_secret) || is_sensitive_param_name(key) {
            return true;
        }
        rest = &after[end + 2..];
    }
    false
}

fn is_sensitive_param_name(name: &str) -> bool {
    if is_sensitive_json_key(name) {
        return true;
    }
    let segments = split_key_segments(name);
    if segments
        .iter()
        .any(|seg| matches!(seg.as_str(), "bearer" | "basic" | "pin" | "otp" | "totp"))
    {
        return true;
    }
    let lower = name.trim().to_ascii_lowercase();
    lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("passcode")
        || lower.contains("secret")
        || lower.contains("totp")
        || lower.contains("apikey")
}

const MAX_JSON_DEPTH: usize = 16;

const SENSITIVE_KV_KEYS: &[&str] = &[
    "auth_token",
    "auth-token",
    "ct0",
    "password",
    "passwd",
    "passcode",
    "pwd",
    "api_key",
    "api-key",
    "apikey",
    "x-api-key",
    "x_api_key",
    "access_token",
    "refresh_token",
    "id_token",
    "session_id",
    "set-cookie",
    "cookie",
    "authorization",
    "token",
    "secret",
];

fn contains_secret_material(text: &str) -> bool {
    scan_text_for_secret_leaks(text, "input", &[]).is_err()
}

fn percent_decode_for_scan(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_hex4(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> (String, Option<u16>) {
    let mut hex = String::with_capacity(4);
    for _ in 0..4 {
        if let Some(h) = chars.peek().copied().filter(|c| c.is_ascii_hexdigit()) {
            hex.push(h);
            chars.next();
        } else {
            break;
        }
    }
    let parsed = if hex.len() == 4 {
        u16::from_str_radix(&hex, 16).ok()
    } else {
        None
    };
    (hex, parsed)
}

fn unescape_json_for_scan(input: &str) -> String {
    if !input.contains('\\') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek().copied() {
                Some('"') => {
                    out.push('"');
                    chars.next();
                }
                Some('\\') => {
                    out.push('\\');
                    chars.next();
                }
                Some('/') => {
                    out.push('/');
                    chars.next();
                }
                Some('b') => {
                    out.push('\u{0008}');
                    chars.next();
                }
                Some('f') => {
                    out.push('\u{000C}');
                    chars.next();
                }
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('r') => {
                    out.push('\r');
                    chars.next();
                }
                Some('t') => {
                    out.push('\t');
                    chars.next();
                }
                Some('u') => {
                    chars.next();
                    let (hex, code_opt) = parse_hex4(&mut chars);
                    if let Some(cp) = code_opt {
                        if (0xD800..=0xDBFF).contains(&cp) {
                            let mut probe = chars.clone();
                            if probe.next() == Some('\\') && probe.next() == Some('u') {
                                let (_, lo_opt) = parse_hex4(&mut probe);
                                if let Some(lo) = lo_opt.filter(|v| (0xDC00..=0xDFFF).contains(v)) {
                                    let combined = 0x10000
                                        + (((cp as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00));
                                    if let Some(decoded) = char::from_u32(combined) {
                                        chars = probe;
                                        out.push(decoded);
                                        continue;
                                    }
                                }
                            }
                        } else if let Some(decoded) = char::from_u32(cp as u32) {
                            out.push(decoded);
                            continue;
                        }
                    }
                    out.push_str("\\u");
                    out.push_str(&hex);
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_protected_placeholder(val: &str, params: &[ScriptParameter]) -> bool {
    extract_pure_placeholder(val)
        .and_then(|name| params.iter().find(|p| p.name.trim() == name))
        .is_some_and(|p| p.is_secret && p.default_value.is_none())
}

fn unwrap_clean_quote_pair(s: &str) -> Option<&str> {
    let t = s.trim();
    let q = t.chars().next().filter(|&c| c == '"' || c == '\'')?;
    if t.len() >= 2 && t.ends_with(q) {
        let inside = &t[1..t.len() - 1];
        if !inside.contains(['"', '\'']) {
            return Some(inside.trim());
        }
    }
    None
}

fn is_protected_auth_header_value(val: &str, params: &[ScriptParameter]) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() || is_protected_placeholder(trimmed, params) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("bearer")
        .or_else(|| lower.strip_prefix("basic"))
    {
        let scheme_len = lower.len() - rest.len();
        let after_scheme = &trimmed[scheme_len..];
        if after_scheme.chars().next().is_some_and(|c| {
            c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\'' | '(' | '[' | '{' | '<')
        }) {
            let s1 = after_scheme.trim_start();
            let after_assign = if s1.starts_with(':') || s1.starts_with('=') {
                s1[1..].trim_start()
            } else {
                s1
            };
            if after_assign.is_empty() {
                return true;
            }
            if is_protected_placeholder(after_assign, params) {
                return true;
            }
            if let Some(inner) = unwrap_balanced_enclosure(after_assign) {
                return is_protected_placeholder(inner, params)
                    || unwrap_clean_quote_pair(inner)
                        .is_some_and(|q_inner| is_protected_placeholder(q_inner, params));
            }
            if let Some(inner) = unwrap_clean_quote_pair(after_assign) {
                return is_protected_placeholder(inner, params)
                    || unwrap_balanced_enclosure(inner)
                        .is_some_and(|b| is_protected_placeholder(b, params));
            }
        }
    }
    false
}

fn is_array_element_context(context: &str, prefix: &str) -> bool {
    context
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|idx| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
}

fn is_canonical_step_secret_vault_key(context: &str, raw_key: &str) -> bool {
    raw_key == "secret_vault_key"
        && (is_array_element_context(context, "app.steps[")
            || is_array_element_context(context, "request.manifest.steps["))
}

fn is_canonical_param_is_secret(context: &str, raw_key: &str, val: &serde_json::Value) -> bool {
    raw_key == "is_secret"
        && val.is_boolean()
        && (is_array_element_context(context, "app.parameters[")
            || is_array_element_context(context, "request.manifest.parameters["))
}

fn split_key_segments(raw_key: &str) -> Vec<String> {
    let chars: Vec<char> = raw_key.trim().chars().collect();
    let mut segments = Vec::new();
    let mut cur = String::new();
    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                segments.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let prev = chars[idx - 1];
            if ch.is_ascii_uppercase() {
                let next_is_lower = chars.get(idx + 1).is_some_and(|n| n.is_ascii_lowercase());
                if prev.is_ascii_lowercase()
                    || prev.is_ascii_digit()
                    || (prev.is_ascii_uppercase() && next_is_lower)
                {
                    segments.push(std::mem::take(&mut cur));
                }
            } else if (ch.is_ascii_digit() && prev.is_ascii_alphabetic())
                || (ch.is_ascii_lowercase() && prev.is_ascii_digit())
            {
                segments.push(std::mem::take(&mut cur));
            }
        }
        cur.push(ch.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        segments.push(cur);
    }
    segments
}

fn is_sensitive_json_key(raw_key: &str) -> bool {
    let segments = split_key_segments(raw_key);
    is_sensitive_json_key_with_segments(raw_key, &segments)
}

fn is_sensitive_json_key_with_segments(raw_key: &str, segments: &[String]) -> bool {
    const SINGLE_SEGMENTS: &[&str] = &[
        "ct0",
        "password",
        "passwd",
        "passcode",
        "pwd",
        "apikey",
        "authorization",
        "token",
        "secret",
        "cookie",
    ];
    if segments
        .iter()
        .any(|seg| SINGLE_SEGMENTS.contains(&seg.as_str()))
    {
        return true;
    }
    const PAIR_SEGMENTS: &[(&str, &str)] = &[
        ("ct", "0"),
        ("auth", "token"),
        ("api", "key"),
        ("access", "token"),
        ("refresh", "token"),
        ("id", "token"),
        ("session", "id"),
        ("set", "cookie"),
        ("private", "key"),
        ("pass", "word"),
        ("pass", "wd"),
        ("pass", "code"),
    ];
    if segments
        .windows(2)
        .any(|pair| PAIR_SEGMENTS.contains(&(pair[0].as_str(), pair[1].as_str())))
    {
        return true;
    }
    if raw_key.contains(['_', '-']) {
        let k_lower = raw_key.trim().to_ascii_lowercase();
        if SENSITIVE_KV_KEYS.iter().any(|key| {
            k_lower == *key
                || k_lower
                    .strip_suffix(key)
                    .is_some_and(|prefix| prefix.ends_with('_') || prefix.ends_with('-'))
                || k_lower
                    .strip_prefix(key)
                    .is_some_and(|suffix| suffix.starts_with('_') || suffix.starts_with('-'))
        }) {
            return true;
        }
    }
    false
}

fn is_safe_bearer_or_basic_token_with_braces(tok: &str, params: &[ScriptParameter]) -> bool {
    if is_protected_placeholder(tok, params) {
        return true;
    }
    let trimmed = tok.trim_matches(|c: char| {
        matches!(
            c,
            '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';' | '.' | '!' | '?'
        )
    });
    if is_protected_placeholder(trimmed, params) {
        return true;
    }
    if let Some((lhs, rhs)) = trimmed.split_once([':', '=']) {
        if !lhs.is_empty()
            && !lhs.contains(['{', '}', '"', '\''])
            && !rhs.is_empty()
            && is_protected_placeholder(rhs, params)
        {
            return true;
        }
    }
    false
}

fn is_safe_bearer_or_basic_value(
    s: &str,
    is_bearer: bool,
    is_basic: bool,
    params: &[ScriptParameter],
) -> bool {
    let s_trim = s.trim();
    if s_trim.is_empty() || is_protected_placeholder(s_trim, params) {
        return true;
    }
    for raw_tok in s_trim.split_whitespace() {
        if raw_tok.contains("{{") || raw_tok.contains("}}") {
            if !is_safe_bearer_or_basic_token_with_braces(raw_tok, params) {
                return false;
            }
            continue;
        }
        if is_basic && contains_basic_credential_token(raw_tok) {
            return false;
        }
        if is_bearer {
            let core = raw_tok.trim_matches(|c: char| {
                matches!(
                    c,
                    '(' | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '<'
                        | '>'
                        | '"'
                        | '\''
                        | ','
                        | ';'
                        | '.'
                        | '!'
                        | '?'
                        | ':'
                        | '='
                )
            });
            if core.is_empty() {
                continue;
            }
            let ascii_non_ws = core.bytes().filter(|b| b.is_ascii_graphic()).count();
            let has_digit_or_punct = core
                .bytes()
                .any(|b| b.is_ascii_digit() || b.is_ascii_punctuation());
            if !is_allowed_bearer_prose_noun(core)
                && ((ascii_non_ws >= 6 && has_digit_or_punct) || ascii_non_ws >= 12)
            {
                return false;
            }
        }
    }
    true
}

pub fn scan_json_value_for_secret_leaks(
    val: &serde_json::Value,
    context: &str,
    params: &[ScriptParameter],
) -> Result<(), BotBrowserError> {
    scan_json_value_with_depth(val, context, params, 0)
}

fn scan_json_value_with_depth(
    val: &serde_json::Value,
    context: &str,
    params: &[ScriptParameter],
    depth: usize,
) -> Result<(), BotBrowserError> {
    if depth > MAX_JSON_DEPTH {
        return Err(BotBrowserError::SecretLeakDetected(format!(
            "maximum JSON nesting depth ({MAX_JSON_DEPTH}) exceeded in {context}"
        )));
    }
    match val {
        serde_json::Value::String(s) => {
            scan_text_for_secret_leaks_with_depth(s, context, params, depth)
        }
        serde_json::Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                scan_json_value_with_depth(item, &format!("{context}[{idx}]"), params, depth + 1)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                scan_text_for_secret_leaks_with_depth(
                    k,
                    &format!("{context}.<key>"),
                    params,
                    depth,
                )?;
                if is_canonical_param_is_secret(context, k, v) {
                    continue;
                }
                if is_canonical_step_secret_vault_key(context, k) {
                    let vk_ctx = format!("{context}.{k}");
                    match v {
                        serde_json::Value::Null => {}
                        serde_json::Value::String(vk) => {
                            validate_secret_vault_key_at(vk, &vk_ctx, params, depth + 1)?;
                        }
                        _ => {
                            return Err(BotBrowserError::SecretLeakDetected(format!(
                                "invalid non-string secret_vault_key detected in {context}"
                            )));
                        }
                    }
                    continue;
                }
                let k_trimmed = k.trim();
                let k_lower = k_trimmed.to_ascii_lowercase();
                let key_segments = split_key_segments(k);
                let has_bearer_seg =
                    k_lower == "bearer" || key_segments.iter().any(|seg| seg == "bearer");
                let has_basic_seg =
                    k_lower == "basic" || key_segments.iter().any(|seg| seg == "basic");
                if has_bearer_seg || has_basic_seg {
                    let safe = match v {
                        serde_json::Value::Null => true,
                        serde_json::Value::String(s) => {
                            if !is_safe_bearer_or_basic_value(
                                s,
                                has_bearer_seg,
                                has_basic_seg,
                                params,
                            ) {
                                false
                            } else {
                                let bearer_ok = !has_bearer_seg
                                    || scan_text_for_secret_leaks_with_depth(
                                        &format!("Bearer {s}"),
                                        context,
                                        params,
                                        depth + 1,
                                    )
                                    .is_ok();
                                let basic_ok = !has_basic_seg
                                    || scan_text_for_secret_leaks_with_depth(
                                        &format!("Basic {s}"),
                                        context,
                                        params,
                                        depth + 1,
                                    )
                                    .is_ok();
                                bearer_ok && basic_ok
                            }
                        }
                        _ => false,
                    };
                    if !safe {
                        return Err(BotBrowserError::SecretLeakDetected(format!(
                            "sensitive JSON key '{k}' with non-placeholder value detected in {context}"
                        )));
                    }
                }
                if is_sensitive_json_key(k) {
                    let safe = match v {
                        serde_json::Value::Null => true,
                        serde_json::Value::String(s) => {
                            s.trim().is_empty()
                                || is_protected_placeholder(s, params)
                                || ((k_lower == "authorization"
                                    || k_lower.ends_with("-authorization")
                                    || k_lower.ends_with("_authorization"))
                                    && is_protected_auth_header_value(s, params))
                        }
                        _ => false,
                    };
                    if !safe {
                        return Err(BotBrowserError::SecretLeakDetected(format!(
                            "sensitive JSON key '{k}' with non-placeholder value detected in {context}"
                        )));
                    }
                }
                scan_json_value_with_depth(v, &format!("{context}.{k}"), params, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn unwrap_balanced_enclosure(s: &str) -> Option<&str> {
    let t = s.trim();
    let bytes = t.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let close = match bytes[0] {
        b'(' => b')',
        b'[' => b']',
        b'{' => b'}',
        b'<' => b'>',
        _ => return None,
    };
    if *bytes.last()? != close {
        return None;
    }
    Some(t[1..t.len() - 1].trim())
}

fn looks_like_basic_credential(cred: &str) -> bool {
    let trimmed = cred.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '(' | ')' | '[' | ']' | '<' | '>' | ',' | ';'
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    if let Some((u, p)) = trimmed.split_once(':') {
        if !u.is_empty() && !p.is_empty() {
            return true;
        }
    }
    if trimmed.len() >= 8
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
        && trimmed
            .bytes()
            .any(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'=')
    {
        return true;
    }
    false
}

fn contains_basic_credential_token(s: &str) -> bool {
    s.split_whitespace().any(looks_like_basic_credential)
}

fn is_sensitive_kv_key_ext(raw_key: &str) -> bool {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return false;
    }
    let effective = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
    if effective.is_empty() {
        return false;
    }
    if is_sensitive_json_key(effective) {
        return true;
    }
    let segs = split_key_segments(effective);
    segs.iter().any(|s| {
        matches!(
            s.as_str(),
            "pin" | "passcode" | "otp" | "totp" | "cvv" | "credential"
        )
    })
}

pub fn scan_text_for_secret_leaks(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
) -> Result<(), BotBrowserError> {
    scan_text_for_secret_leaks_with_depth(text, context, params, 0)
}

fn scan_text_for_secret_leaks_with_depth(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
    depth: usize,
) -> Result<(), BotBrowserError> {
    if depth > MAX_JSON_DEPTH {
        return Err(BotBrowserError::SecretLeakDetected(format!(
            "maximum nested secret scan depth ({MAX_JSON_DEPTH}) exceeded in {context}"
        )));
    }
    if text.trim().is_empty() {
        return Ok(());
    }

    // Build up to 4 normalized decoding layers (raw, percent-decoded x2, JSON-unescaped + percent-decoded)
    // to catch double-URL-encoding and escaped JSON/Unicode bypasses without exponential blowup.
    let mut variants: Vec<String> = Vec::with_capacity(5);
    variants.push(text.to_string());
    let mut cur = text.to_string();
    for _ in 0..2 {
        let dec = percent_decode_for_scan(&cur);
        if dec != cur && !variants.contains(&dec) {
            variants.push(dec.clone());
        }
        cur = dec;
    }
    if text.contains('\\') {
        let mut unesc = unescape_json_for_scan(text);
        for _ in 0..2 {
            if !variants.contains(&unesc) {
                variants.push(unesc.clone());
            }
            let dec = percent_decode_for_scan(&unesc);
            if dec != unesc && !variants.contains(&dec) {
                variants.push(dec.clone());
            }
            let next = unescape_json_for_scan(&unesc);
            if next == unesc {
                break;
            }
            unesc = next;
        }
    }

    for variant in &variants {
        scan_variant_for_secret_leaks(variant, context, params, depth)?;
    }
    Ok(())
}

fn scan_variant_for_secret_leaks(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
    depth: usize,
) -> Result<(), BotBrowserError> {
    // 1. PEM private key blocks.
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return Err(BotBrowserError::SecretLeakDetected(format!(
            "private key material detected in {context}"
        )));
    }

    // 2. Embedded JSON containers (strict bounded depth).
    let trimmed = text.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            scan_json_value_with_depth(&val, context, params, depth + 1)?;
        }
    }

    // 3. Known secret token prefixes & JWTs.
    scan_known_secret_tokens(text, context, params)?;

    // 4. `Bearer` / `Basic` authorization values.
    scan_bearer_and_basic_leaks(text, context, params)?;

    // 5. Sensitive key=value / key:value assignments (query, fragment, headers, JSON-like).
    scan_sensitive_kv_assignments(text, context, params)?;

    Ok(())
}

fn scan_known_secret_tokens(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
) -> Result<(), BotBrowserError> {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk_live_", 12),
        ("sk_test_", 12),
        ("rk_live_", 12),
        ("pk_live_", 12),
        ("github_pat_", 16),
        ("ghp_", 16),
        ("gho_", 16),
        ("ghu_", 16),
        ("ghs_", 16),
        ("ghr_", 16),
        ("xoxb-", 14),
        ("xoxp-", 14),
        ("xoxa-", 14),
        ("xoxr-", 14),
        ("AKIA", 16),
        ("ASIA", 16),
        ("AIza", 20),
        ("glpat-", 14),
        ("whsec_", 14),
        ("sq0atp-", 14),
        ("sq0csp-", 14),
        ("pypi-", 14),
        ("npm_", 14),
        ("hf_", 14),
        ("SG.", 20),
        ("sk-", 16),
    ];

    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | ',' | ';' | '&' | '=' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
    }) {
        let tok = raw.trim();
        if tok.len() < 12 || is_protected_placeholder(tok, params) {
            continue;
        }
        if tok.starts_with("eyJ") && is_jwt_like(tok) {
            return Err(BotBrowserError::SecretLeakDetected(format!(
                "plaintext JWT detected in {context}"
            )));
        }
        for (prefix, min_len) in PREFIXES {
            if tok.starts_with(prefix) && tok.len() >= *min_len {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext secret token ({prefix}...) detected in {context}"
                )));
            }
        }
    }
    Ok(())
}

/// Finds the end byte index of a value/token while stepping atomically across `{{...}}`
/// double-brace placeholders so closing `}` inside `{{param}}` never truncates the placeholder.
fn find_end_preserving_placeholders(
    s: &str,
    stop_ws: bool,
    stop_hash: bool,
    stop_close_group: bool,
) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{' && bytes.get(i + 1) == Some(&b'{') {
            if let Some(rel_close) = s[i + 2..].find("}}") {
                i = i + 2 + rel_close + 2;
                continue;
            }
        }
        let ch = match s[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        let is_delim = matches!(ch, '&' | ';' | ',' | '}' | '\n' | '\r')
            || (stop_ws && ch.is_whitespace())
            || (stop_hash && ch == '#')
            || (stop_close_group && matches!(ch, ']' | ')'));
        if is_delim {
            return i;
        }
        i += ch.len_utf8();
    }
    bytes.len()
}

fn scan_bearer_and_basic_leaks(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
) -> Result<(), BotBrowserError> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if !text.is_char_boundary(pos) {
            pos += 1;
            continue;
        }
        let is_bearer = lower[pos..].starts_with("bearer");
        let is_basic = !is_bearer && lower[pos..].starts_with("basic");
        if !is_bearer && !is_basic {
            pos += 1;
            continue;
        }
        let kw_len = if is_bearer { 6 } else { 5 };
        let prev_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after_idx = pos + kw_len;
        let next_ch = text[after_idx..].chars().next();
        let next_ok = next_ch.is_some_and(|c| c.is_whitespace() || matches!(c, ':' | '='));
        if !prev_ok || !next_ok {
            pos += kw_len;
            continue;
        }

        // Check whether this appears inside an Authorization header (`Authorization: Bearer ...`)
        // or inside a JSON string (`{"description":"Bearer {{api_token}}"}`).
        let before = text[..pos].trim_end();
        let in_json_str = before.ends_with('"');
        let in_auth_header = !in_json_str && (before.ends_with(':') || before.ends_with('='));

        let after_kw = text[after_idx..].trim_start_matches([' ', '\t']);
        let after_sep = if after_kw.starts_with(':') || after_kw.starts_with('=') {
            after_kw[1..].trim_start_matches([' ', '\t'])
        } else {
            after_kw
        };
        if after_sep.is_empty() || after_sep.starts_with('\n') || after_sep.starts_with('\r') {
            pos = after_idx;
            continue;
        }

        // Extract the first token on this line while preserving `{{...}}` placeholders intact.
        let tok_end = find_end_preserving_placeholders(after_sep, true, false, false);
        let first_tok_raw = &after_sep[..tok_end];
        let first_tok =
            if in_json_str && first_tok_raw.ends_with('"') && !first_tok_raw.starts_with('"') {
                &first_tok_raw[..first_tok_raw.len() - 1]
            } else {
                first_tok_raw
            };
        let after_first = after_sep[tok_end..].trim_start_matches([' ', '\t']);

        // Handle `Bearer auth: <val>` / `Bearer authentication = <val>` patterns.
        let tok_stripped_sep = first_tok
            .strip_suffix(':')
            .or_else(|| first_tok.strip_suffix('='));
        if is_bearer
            && (tok_stripped_sep.is_some()
                || after_first.starts_with(':')
                || after_first.starts_with('='))
        {
            let rhs_raw = if tok_stripped_sep.is_some() {
                after_first
            } else {
                after_first[1..].trim_start_matches([' ', '\t'])
            };
            let rhs_end = find_end_preserving_placeholders(rhs_raw, true, false, false);
            let rhs_slice = &rhs_raw[..rhs_end];
            let rhs = if in_json_str && rhs_slice.ends_with('"') && !rhs_slice.starts_with('"') {
                &rhs_slice[..rhs_slice.len() - 1]
            } else {
                rhs_slice
            };
            if !rhs.is_empty() && !is_safe_bearer_or_basic_token_with_braces(rhs, params) {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext Bearer credential detected in {context}"
                )));
            }
            pos = after_idx;
            continue;
        }
        if is_bearer && first_tok.contains(':') && !first_tok.contains("{{") {
            let (_, rhs) = first_tok.split_once(':').unwrap_or(("", ""));
            if !rhs.is_empty() && !is_safe_bearer_or_basic_token_with_braces(rhs, params) {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext Bearer credential detected in {context}"
                )));
            }
            pos = after_idx;
            continue;
        }

        // Reject unbalanced quotes or placeholders with trailing/leading raw text.
        if first_tok.contains("{{") || first_tok.contains("}}") {
            let clean_tok = first_tok
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(')'))
                .or_else(|| {
                    first_tok
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                })
                .or_else(|| {
                    first_tok
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                })
                .or_else(|| {
                    first_tok
                        .strip_prefix('\'')
                        .and_then(|s| s.strip_suffix('\''))
                })
                .unwrap_or(first_tok);
            if !is_protected_placeholder(clean_tok, params) {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "unsafe placeholder credential in Bearer/Basic value in {context}"
                )));
            }
            pos = after_idx;
            continue;
        }

        if first_tok.starts_with('"') || first_tok.starts_with('\'') {
            let inner = unwrap_clean_quote_pair(first_tok);
            let ok = inner.is_some_and(|v| v.is_empty() || is_protected_placeholder(v, params));
            if !ok {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "quoted plaintext credential in Bearer/Basic value in {context}"
                )));
            }
            pos = after_idx;
            continue;
        }

        if is_basic {
            if contains_basic_credential_token(first_tok) {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext Basic credential detected in {context}"
                )));
            }
        } else if in_auth_header {
            // Inside `Authorization: Bearer <val>`, any non-placeholder value is rejected.
            if !is_protected_placeholder(first_tok, params) {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "non-placeholder Authorization Bearer value detected in {context}"
                )));
            }
        } else {
            // Standalone `Bearer <tok>` in prose: allow known English prose nouns, reject secrets.
            let stripped = first_tok.trim_end_matches(['.', ',', ';', '!', '?']);
            let wrapped = first_tok.starts_with('(') || first_tok.starts_with('[');
            let is_benign_prose = !wrapped
                && (is_allowed_bearer_prose_noun(stripped)
                    || (stripped.len() <= 6
                        && stripped.bytes().all(|b| b.is_ascii_lowercase())
                        && matches!(
                            stripped,
                            "auth"
                                | "token"
                                | "tokens"
                                | "header"
                                | "flow"
                                | "guide"
                                | "mode"
                                | "key"
                                | "scheme"
                                | "helper"
                                | "of"
                                | "in"
                                | "for"
                                | "with"
                        )));
            if !is_benign_prose {
                return Err(BotBrowserError::SecretLeakDetected(format!(
                    "plaintext Bearer token detected in {context}"
                )));
            }
        }
        pos = after_idx;
    }
    Ok(())
}

fn scan_sensitive_kv_assignments(
    text: &str,
    context: &str,
    params: &[ScriptParameter],
) -> Result<(), BotBrowserError> {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'=' && b != b':' {
            continue;
        }
        // Skip URL schemes (`http://`, `https://`) and `==` comparison operators.
        if b == b':' && text[idx..].starts_with("://") {
            continue;
        }
        if b == b'=' && (bytes.get(idx + 1) == Some(&b'=') || (idx > 0 && bytes[idx - 1] == b'=')) {
            continue;
        }

        // Walk backward past whitespace/newlines and optional closing quote to extract key.
        let mut k_end = idx;
        while k_end > 0 && bytes[k_end - 1].is_ascii_whitespace() {
            k_end -= 1;
        }
        let key_was_quoted = k_end > 0 && matches!(bytes[k_end - 1], b'"' | b'\'');
        if key_was_quoted {
            k_end -= 1;
        }
        let mut k_start = k_end;
        while k_start > 0
            && (bytes[k_start - 1].is_ascii_alphanumeric()
                || matches!(bytes[k_start - 1], b'_' | b'-'))
        {
            k_start -= 1;
        }
        if k_start == k_end {
            continue;
        }
        let key = &text[k_start..k_end];
        if !is_sensitive_kv_key_ext(key) {
            continue;
        }
        let key_lower = key.to_ascii_lowercase();
        let after_sep = text[idx + 1..].trim_start_matches([' ', '\t', '\r', '\n']);
        if after_sep.is_empty() {
            continue;
        }

        let is_auth_key = key_lower == "authorization"
            || key_lower.ends_with("-authorization")
            || key_lower.ends_with("_authorization");

        let end = if is_auth_key {
            find_end_preserving_placeholders(after_sep, false, false, false)
        } else if after_sep.starts_with('"') || after_sep.starts_with('\'') {
            find_end_preserving_placeholders(after_sep, false, true, true)
        } else {
            find_end_preserving_placeholders(after_sep, true, true, true)
        };
        let delim = after_sep[end..].chars().next();
        let raw_val = after_sep[..end].trim();
        if raw_val.is_empty() {
            continue;
        }

        // When a URL query parameter like `token={{auth_token}}` is embedded inside a JSON string
        // (`{"url_template":"https://example.com/auth?token={{auth_token}}","next":"home"}`),
        // strip the JSON-string-terminating `"` ONLY if it sits immediately before `,`/`}`/`]`
        // and the value did not open with a quote.
        let val_slice = if !key_was_quoted
            && b == b'='
            && !raw_val.starts_with('"')
            && raw_val.ends_with('"')
            && matches!(delim, Some(',' | '}' | ']'))
        {
            &raw_val[..raw_val.len() - 1]
        } else {
            raw_val
        };

        // Handle quoted values strictly (catch unclosed quotes and trailing raw payloads).
        let unquoted = if val_slice.starts_with('"') || val_slice.starts_with('\'') {
            match unwrap_clean_quote_pair(val_slice) {
                Some(inner) => inner,
                None => {
                    return Err(BotBrowserError::SecretLeakDetected(format!(
                        "malformed or trailing-payload quoted secret for '{key}' in {context}"
                    )));
                }
            }
        } else {
            val_slice
        };

        if unquoted.is_empty()
            || is_protected_placeholder(unquoted, params)
            || (is_auth_key && is_protected_auth_header_value(unquoted, params))
            || matches!(
                unquoted.to_ascii_lowercase().as_str(),
                "null" | "true" | "false" | "none" | "undefined" | "required" | "optional"
            )
        {
            continue;
        }

        return Err(BotBrowserError::SecretLeakDetected(format!(
            "plaintext secret value for sensitive key '{key}' detected in {context}"
        )));
    }
    Ok(())
}

fn is_allowed_bearer_prose_noun(tok: &str) -> bool {
    let word = match tok.strip_suffix('.') {
        Some(w) if !w.contains('.') => w,
        _ => tok,
    };
    if !word.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let mut bytes = word.bytes();
    if bytes.next().is_none() || !bytes.all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    const ALLOWLIST: &[&str] = &[
        "authenticating",
        "authentication",
        "authorization",
        "credential",
        "credentials",
        "certification",
        "implementation",
        "configuration",
        "documentation",
        "verification",
        "specification",
        "integration",
        "management",
        "middleware",
        "protocol",
        "mechanism",
        "framework",
        "architecture",
    ];
    ALLOWLIST.contains(&word.to_ascii_lowercase().as_str())
}

fn is_jwt_like(token: &str) -> bool {
    let mut parts = token.split('.');
    let Some(h) = parts.next() else {
        return false;
    };
    let Some(p) = parts.next() else {
        return false;
    };
    let Some(s) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let is_b64url_10 = |seg: &str| {
        seg.len() >= 10
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let is_b64url_6 = |seg: &str| {
        seg.len() >= 6
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    is_b64url_10(h) && is_b64url_10(p) && is_b64url_6(s)
}

fn step_kind_name(step: &ScriptStep) -> &'static str {
    match step {
        ScriptStep::Navigate { .. } => "navigate",
        ScriptStep::WaitFor { .. } => "wait_for",
        ScriptStep::Click { .. } => "click",
        ScriptStep::Fill { .. } => "fill",
        ScriptStep::PressKey { .. } => "press_key",
        ScriptStep::Scroll { .. } => "scroll",
        ScriptStep::ExtractText { .. } => "extract_text",
        ScriptStep::AssertVisible { .. } => "assert_visible",
        ScriptStep::AssertTextContains { .. } => "assert_text_contains",
        ScriptStep::HumanCheckpoint { .. } => "human_checkpoint",
        ScriptStep::SelectOption { .. } => "select_option",
        ScriptStep::Hover { .. } => "hover",
        ScriptStep::Drag { .. } => "drag",
        ScriptStep::PasteRich { .. } => "paste_rich",
        ScriptStep::HandleDialog { .. } => "handle_dialog",
        ScriptStep::UploadFiles { .. } => "upload_files",
        ScriptStep::WaitMs { .. } => "wait_ms",
        ScriptStep::WaitForUrl { .. } => "wait_for_url",
        ScriptStep::Screenshot { .. } => "screenshot",
        ScriptStep::EvalJs { .. } => "eval_js",
    }
}

fn step_label(step: &ScriptStep) -> String {
    match step {
        ScriptStep::Navigate { url_template } => format!("navigate {url_template}"),
        ScriptStep::WaitFor { locator, .. } => format!("wait_for {}", locator.display_label()),
        ScriptStep::Click { locator } => format!("click {}", locator.display_label()),
        ScriptStep::Fill { locator, .. } => format!("fill {}", locator.display_label()),
        ScriptStep::PressKey { key } => format!("press_key {key}"),
        ScriptStep::Scroll { delta_x, delta_y } => format!("scroll ({delta_x}, {delta_y})"),
        ScriptStep::ExtractText {
            locator,
            output_key,
        } => format!("extract_text {} -> {output_key}", locator.display_label()),
        ScriptStep::AssertVisible { locator } => {
            format!("assert_visible {}", locator.display_label())
        }
        ScriptStep::AssertTextContains { locator, .. } => {
            format!("assert_text_contains {}", locator.display_label())
        }
        ScriptStep::HumanCheckpoint { reason } => format!("human_checkpoint: {reason}"),
        ScriptStep::SelectOption {
            selector,
            value,
            label,
        } => format!(
            "select_option {selector} ({})",
            label
                .as_deref()
                .or(value.as_deref())
                .unwrap_or("unspecified")
        ),
        ScriptStep::Hover { selector } => format!("hover {selector}"),
        ScriptStep::Drag { .. } => "drag".to_string(),
        ScriptStep::PasteRich { locator, .. } => format!("paste_rich {}", locator.display_label()),
        ScriptStep::HandleDialog { accept, .. } => {
            if *accept {
                "handle_dialog accept".to_string()
            } else {
                "handle_dialog dismiss".to_string()
            }
        }
        ScriptStep::UploadFiles { locator, paths } => {
            format!(
                "upload_files {} ({} file(s))",
                locator.display_label(),
                paths.len()
            )
        }
        ScriptStep::WaitMs { ms } => format!("wait_ms {ms}ms"),
        ScriptStep::WaitForUrl { pattern, .. } => format!("wait_for_url {pattern}"),
        ScriptStep::Screenshot { name, .. } => {
            format!("screenshot {}", name.as_deref().unwrap_or("capture"))
        }
        ScriptStep::EvalJs { save_as, .. } => match save_as.as_deref() {
            Some(key) if !key.trim().is_empty() => format!("eval_js -> {key}"),
            _ => "eval_js".to_string(),
        },
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;
    use crate::backend::{
        ActionOutcome, KeyInputEvent, NavigationResult, PointerInputEvent,
    };
    use crate::types::{BrowserCookie, BrowserSnapshot};
    use tempfile::TempDir;

    struct WorkflowMockBackend {
        url: Mutex<String>,
        title: Mutex<String>,
        protected_page: Mutex<Option<browser_policy::ProtectedPageMatch>>,
        extracted_texts: Mutex<BTreeMap<String, String>>,
        eval_result: Mutex<Value>,
        ops_log: Mutex<Vec<String>>,
    }

    impl WorkflowMockBackend {
        fn new(initial_url: &str) -> Self {
            Self {
                url: Mutex::new(initial_url.to_string()),
                title: Mutex::new("Tax Portal".to_string()),
                protected_page: Mutex::new(None),
                extracted_texts: Mutex::new(BTreeMap::new()),
                eval_result: Mutex::new(json!({ "status": "ok", "amount": 0 })),
                ops_log: Mutex::new(Vec::new()),
            }
        }

        fn set_protected(&self, matched: Option<browser_policy::ProtectedPageMatch>) {
            *self.protected_page.lock() = matched;
        }

        fn set_text(&self, key: &str, text: &str) {
            self.extracted_texts
                .lock()
                .insert(key.to_string(), text.to_string());
        }
    }

    #[async_trait]
    impl BrowserSessionBackend for WorkflowMockBackend {
        fn backend_kind(&self) -> BrowserBackendKind {
            BrowserBackendKind::MockCdp
        }

        async fn navigate(&self, url: &str) -> Result<NavigationResult, BotBrowserError> {
            self.ops_log.lock().push(format!("navigate:{url}"));
            *self.url.lock() = url.to_string();
            let origin = NormalizedOrigin::parse(url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| url.to_string());
            Ok(NavigationResult {
                url: url.to_string(),
                origin,
                title: self.title.lock().clone(),
                duration_ms: 1,
                backend: BrowserBackendKind::MockCdp,
            })
        }

        async fn go_back(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn go_forward(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn reload(&self) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn current_url(&self) -> Result<String, BotBrowserError> {
            Ok(self.url.lock().clone())
        }

        async fn page_title(&self) -> Result<String, BotBrowserError> {
            Ok(self.title.lock().clone())
        }

        async fn snapshot_dom(&self) -> Result<BrowserSnapshot, BotBrowserError> {
            Ok(BrowserSnapshot {
                url: self.url.lock().clone(),
                origin: NormalizedOrigin::parse(&self.url.lock())
                    .map(|o| o.as_str().to_string())
                    .unwrap_or_default(),
                title: self.title.lock().clone(),
                ..Default::default()
            })
        }

        async fn eval_js(&self, script: &str) -> Result<Value, BotBrowserError> {
            self.ops_log.lock().push(format!("eval_js:{script}"));
            Ok(self.eval_result.lock().clone())
        }

        async fn click_locator(
            &self,
            locator: &SemanticLocator,
        ) -> Result<ActionOutcome, BotBrowserError> {
            self.ops_log
                .lock()
                .push(format!("click:{}", locator.display_label()));
            Ok(ActionOutcome {
                ok: true,
                operation: "click".to_string(),
                duration_ms: 1,
                matched_strategy: Some("css".to_string()),
                matched_selector: locator.css_selector.clone(),
                x: Some(10.0),
                y: Some(20.0),
                extracted_text: None,
            })
        }

        async fn hover_locator(
            &self,
            locator: &SemanticLocator,
        ) -> Result<ActionOutcome, BotBrowserError> {
            self.ops_log
                .lock()
                .push(format!("hover:{}", locator.display_label()));
            Ok(ActionOutcome {
                ok: true,
                operation: "hover".to_string(),
                duration_ms: 1,
                matched_strategy: Some("css".to_string()),
                matched_selector: locator.css_selector.clone(),
                x: Some(12.0),
                y: Some(24.0),
                extracted_text: None,
            })
        }

        async fn select_option_locator(
            &self,
            locator: &SemanticLocator,
            option_label: Option<&str>,
            option_value: Option<&str>,
            _option_index: Option<usize>,
        ) -> Result<ActionOutcome, BotBrowserError> {
            let chosen = option_label
                .or(option_value)
                .unwrap_or("")
                .to_string();
            self.ops_log
                .lock()
                .push(format!("select:{}:{chosen}", locator.display_label()));
            Ok(ActionOutcome {
                ok: true,
                operation: "select_option".to_string(),
                duration_ms: 1,
                matched_strategy: Some("native_select".to_string()),
                matched_selector: locator.css_selector.clone(),
                x: None,
                y: None,
                extracted_text: Some(chosen),
            })
        }

        async fn fill_locator(
            &self,
            locator: &SemanticLocator,
            _value: &str,
            _is_secret: bool,
        ) -> Result<ActionOutcome, BotBrowserError> {
            self.ops_log
                .lock()
                .push(format!("fill:{}", locator.display_label()));
            Ok(ActionOutcome {
                ok: true,
                operation: "fill".to_string(),
                duration_ms: 1,
                matched_strategy: Some("css".to_string()),
                matched_selector: locator.css_selector.clone(),
                x: None,
                y: None,
                extracted_text: None,
            })
        }

        async fn press_key(&self, key: &str) -> Result<ActionOutcome, BotBrowserError> {
            self.ops_log.lock().push(format!("press_key:{key}"));
            Ok(ActionOutcome {
                ok: true,
                operation: "press_key".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        }

        async fn scroll(
            &self,
            _delta_x: f64,
            _delta_y: f64,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(ActionOutcome {
                ok: true,
                operation: "scroll".to_string(),
                duration_ms: 1,
                matched_strategy: None,
                matched_selector: None,
                x: None,
                y: None,
                extracted_text: None,
            })
        }

        async fn wait_for_locator(
            &self,
            locator: &SemanticLocator,
            _timeout_ms: u64,
        ) -> Result<ActionOutcome, BotBrowserError> {
            Ok(ActionOutcome {
                ok: true,
                operation: "wait_for".to_string(),
                duration_ms: 1,
                matched_strategy: Some("css".to_string()),
                matched_selector: locator.css_selector.clone(),
                x: None,
                y: None,
                extracted_text: None,
            })
        }

        async fn extract_text_locator(
            &self,
            locator: &SemanticLocator,
        ) -> Result<String, BotBrowserError> {
            let key = locator
                .css_selector
                .clone()
                .or_else(|| locator.test_id.clone())
                .unwrap_or_default();
            self.extracted_texts
                .lock()
                .get(&key)
                .cloned()
                .ok_or_else(|| BotBrowserError::LocatorNotFound(locator.display_label()))
        }

        async fn classify_protected_page(
            &self,
        ) -> Result<Option<browser_policy::ProtectedPageMatch>, BotBrowserError> {
            Ok(self.protected_page.lock().clone())
        }

        async fn capture_screenshot(&self) -> Result<Vec<u8>, BotBrowserError> {
            Ok(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        }

        async fn export_cookies(
            &self,
            _domain_filter: Option<&str>,
        ) -> Result<Vec<BrowserCookie>, BotBrowserError> {
            Ok(Vec::new())
        }

        async fn import_cookies(
            &self,
            _cookies: &[BrowserCookie],
        ) -> Result<usize, BotBrowserError> {
            Ok(0)
        }

        async fn dispatch_pointer_event(
            &self,
            _event: PointerInputEvent,
        ) -> Result<(), BotBrowserError> {
            Ok(())
        }

        async fn dispatch_key_event(&self, _event: KeyInputEvent) -> Result<(), BotBrowserError> {
            Ok(())
        }
    }

    fn sample_app(steps: Vec<ScriptStep>) -> AutomationScriptApp {
        AutomationScriptApp {
            schema_version: SCRIPT_APP_SCHEMA_VERSION,
            app_id: "tax_monthly_app".to_string(),
            slug: "tax-monthly".to_string(),
            name: "Monthly Tax Filing".to_string(),
            version: "1.0.0".to_string(),
            description: "Deterministic tax portal workflow".to_string(),
            category: "finance".to_string(),
            target_domains: vec!["etax.example.com".to_string()],
            parameters: vec![ScriptParameter {
                name: "period".to_string(),
                description: "Filing period".to_string(),
                required: false,
                default_value: Some("2026-12".to_string()),
                is_secret: false,
            }],
            steps,
            required_capabilities: Vec::new(),
            author_id: None,
            source_trace_summary: None,
        }
    }

    #[test]
    fn restore_encoded_placeholders_handles_non_ascii_utf8_without_panic() {
        let params = BTreeMap::new();
        let input = "https://example.com/搜索?q=%7B%7Bquery%7D%7D&note=中文%7b%7bitem_id%7d%7d结束";
        let restored = restore_encoded_placeholders(input, &params);
        assert_eq!(
            restored,
            "https://example.com/搜索?q={{query}}&note=中文{{item_id}}结束"
        );
    }

    #[tokio::test]
    async fn new_script_steps_execute_and_round_trip_with_zero_llm() {
        let tmp = TempDir::new().unwrap();
        let app = sample_app(vec![
            ScriptStep::Navigate {
                url_template: "https://etax.example.com/declare?period={{period}}".into(),
            },
            ScriptStep::Hover {
                selector: "#menu-vat".into(),
            },
            ScriptStep::SelectOption {
                selector: "#tax-period".into(),
                value: Some("{{period}}".into()),
                label: None,
            },
            ScriptStep::WaitMs { ms: 5 },
            ScriptStep::WaitForUrl {
                pattern: "https://etax.example.com/*period=2026-12*".into(),
                timeout_ms: Some(500),
            },
            ScriptStep::Screenshot {
                name: Some("pre_submit".into()),
                full_page: Some(true),
            },
            ScriptStep::EvalJs {
                expression: "(() => ({ ok: true, meta: { p: '{{period}}' } }))()".into(),
                save_as: Some("summary".into()),
            },
        ]);

        // Serde & publish-safety validation
        let serialized = serde_json::to_string(&app).expect("serialize new steps");
        let parsed: AutomationScriptApp =
            serde_json::from_str(&serialized).expect("deserialize new steps");
        assert_eq!(parsed, app);
        validate_script_app_safe_for_publish(&parsed).expect("new steps must validate");

        let backend = WorkflowMockBackend::new("about:blank");
        let opts = ScriptRunOptions {
            screenshot_dir: Some(tmp.path().to_path_buf()),
            ..ScriptRunOptions::workflow_default()
        };
        let report = DeterministicScriptRunner::run_with_options(
            &backend,
            &app,
            &BTreeMap::new(),
            None,
            None,
            &opts,
        )
        .await
        .expect("run_with_options must succeed");

        assert!(report.success);
        assert!(!report.used_llm);
        assert_eq!(report.steps_executed, 7);
        assert_eq!(report.step_traces.len(), 7);
        assert!(report
            .step_traces
            .iter()
            .all(|t| t.status == ScriptStepStatus::Completed));
        let shot = report
            .latest_screenshot_path
            .as_ref()
            .expect("screenshot saved");
        assert!(shot.is_file());
        assert_eq!(
            report.extracted_values.get("summary"),
            Some(&json!({ "status": "ok", "amount": 0 }))
        );
        let ops = backend.ops_log.lock().clone();
        assert!(ops.iter().any(|o| o.contains("select:css=#tax-period:2026-12")));
        assert!(ops.iter().any(|o| o.contains("hover:css=#menu-vat")));
        assert!(ops
            .iter()
            .any(|o| o.contains("meta: { p: '2026-12' }")));
    }

    #[tokio::test]
    async fn protected_page_auth_required_auto_checkpoints_and_resumes_from_start_step_index() {
        let tmp = TempDir::new().unwrap();
        let app = sample_app(vec![
            ScriptStep::Navigate {
                url_template: "https://etax.example.com/declare".into(),
            },
            ScriptStep::ExtractText {
                locator: SemanticLocator::from_css("#receipt-id"),
                output_key: "receipt".into(),
            },
        ]);

        let backend = WorkflowMockBackend::new("about:blank");
        backend.set_protected(Some(browser_policy::ProtectedPageMatch {
            kind: browser_policy::ProtectedPageKind::AuthRequired,
            code: "AUTH_REQUIRED",
            signal: "visible password input on login screen".to_string(),
        }));
        backend.set_text("#receipt-id", "TAX-2026-12-001");

        let opts = ScriptRunOptions {
            auto_checkpoint_on_protected_page: true,
            screenshot_dir: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let paused = DeterministicScriptRunner::run_with_options(
            &backend,
            &app,
            &BTreeMap::new(),
            None,
            None,
            &opts,
        )
        .await
        .expect("auth wall must pause cleanly instead of crashing");

        assert!(!paused.success);
        assert!(paused.paused_for_checkpoint);
        assert!(!paused.used_llm);
        let cp = paused.checkpoint.as_ref().expect("checkpoint present");
        assert_eq!(cp.step_index, 0);
        assert_eq!(cp.resume_step_index, 1);
        assert_eq!(cp.protected_kind, "auth_required");
        assert_eq!(
            cp.protected_page_kind,
            Some(browser_policy::ProtectedPageKind::AuthRequired)
        );
        assert!(cp.screenshot_path.as_ref().is_some_and(|p| p.is_file()));
        assert_eq!(
            paused.step_traces[0].status,
            ScriptStepStatus::CheckpointPaused
        );
        assert!(paused.extracted_outputs.is_empty());
        assert_eq!(
            paused
                .host_facts
                .as_ref()
                .map(|f| f.takeovers_triggered.len()),
            Some(1)
        );

        // Simulate user completing login in Fabushi's built-in browser, then resuming.
        backend.set_protected(None);
        let resume_opts = ScriptRunOptions {
            start_step_index: cp.resume_step_index,
            auto_checkpoint_on_protected_page: true,
            screenshot_dir: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let resumed = DeterministicScriptRunner::run_with_options(
            &backend,
            &app,
            &BTreeMap::new(),
            None,
            None,
            &resume_opts,
        )
        .await
        .expect("resume from start_step_index must succeed");

        assert!(resumed.success);
        assert!(!resumed.paused_for_checkpoint);
        assert_eq!(resumed.steps_executed, 1);
        assert_eq!(resumed.step_traces[0].step_index, 1);
        assert_eq!(
            resumed.extracted_outputs.get("receipt").map(String::as_str),
            Some("TAX-2026-12-001")
        );
    }

    #[tokio::test]
    async fn navigation_policy_blocks_imds_and_dry_run_skips_submit_click_without_faking_auth() {
        // 1. Metadata SSRF URL is fail-closed denied and recorded in HostFacts.
        let ssrf_app = sample_app(vec![ScriptStep::Navigate {
            url_template: "http://169.254.169.254/latest/meta-data".into(),
        }]);
        let backend = WorkflowMockBackend::new("about:blank");
        let err = DeterministicScriptRunner::run_with_options(
            &backend,
            &ssrf_app,
            &BTreeMap::new(),
            None,
            None,
            &ScriptRunOptions::workflow_default(),
        )
        .await
        .expect_err("IMDS navigation must fail-closed");
        assert!(matches!(err, BotBrowserError::OriginDenied { .. }));

        // 2. dry_run skips mutating submit click while executing read-only navigate & extract.
        let dry_app = sample_app(vec![
            ScriptStep::Navigate {
                url_template: "https://etax.example.com/declare".into(),
            },
            ScriptStep::ExtractText {
                locator: SemanticLocator::from_css("#due-amount"),
                output_key: "due".into(),
            },
            ScriptStep::Click {
                locator: SemanticLocator::from_css("button[type='submit']#submit-tax"),
            },
        ]);
        backend.set_text("#due-amount", "0.00");
        let dry_opts = ScriptRunOptions {
            dry_run: true,
            auto_checkpoint_on_protected_page: true,
            ..Default::default()
        };
        let dry_report = DeterministicScriptRunner::run_with_options(
            &backend,
            &dry_app,
            &BTreeMap::new(),
            None,
            None,
            &dry_opts,
        )
        .await
        .expect("dry_run must succeed on healthy page");
        assert!(dry_report.success);
        assert!(dry_report.dry_run);
        assert_eq!(dry_report.step_traces[2].status, ScriptStepStatus::SkippedDryRun);
        assert!(!backend
            .ops_log
            .lock()
            .iter()
            .any(|op| op.starts_with("click:")));
    }

    #[tokio::test]
    async fn control_gate_wait_wakes_immediately_on_external_cancel_and_timeout() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let gate = Arc::new(BrowserControlGate::new());
        gate.request_takeover("Login required".to_string());

        // 1. Finite timeout breaks out cleanly instead of hanging forever.
        let timed_out = gate
            .wait_if_paused_or_cancelled_with_cancel(
                0,
                None,
                None,
                Some(Duration::from_millis(40)),
            )
            .await;
        assert!(timed_out.is_err(), "paused gate must exit on timeout");

        // 2. External turn cancellation wakes a paused gate immediately.
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_notify = Arc::new(tokio::sync::Notify::new());
        let flag_bg = Arc::clone(&cancel_flag);
        let notify_bg = Arc::clone(&cancel_notify);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            flag_bg.store(true, Ordering::SeqCst);
            notify_bg.notify_waiters();
        });
        let started = std::time::Instant::now();
        let res = gate
            .wait_if_paused_or_cancelled_with_cancel(
                1,
                Some(&cancel_flag),
                Some(&cancel_notify),
                Some(Duration::from_secs(5)),
            )
            .await;
        assert!(res.is_err(), "external cancel must abort paused gate wait");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "external cancel must wake immediately, elapsed={:?}",
            started.elapsed()
        );
    }
}

