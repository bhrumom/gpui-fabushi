use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use url::Url;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::backend::BrowserSessionBackend;
use crate::totp::generate_totp_now;
use crate::types::{BotBrowserError, NormalizedOrigin, ReusePolicy};
use crate::vault::CredentialVault;

pub use crate::types::{SemanticLocator, StepTimingMetric};

pub const SCRIPT_APP_SCHEMA_VERSION: u32 = 1;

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
        let _waiter_guard = self.register_waiter();
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            if self.cancelled.load(Ordering::Acquire) {
                return Err(BotBrowserError::ControlCancelled(format!(
                    "cancelled at step {step_idx}"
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

            notified.await;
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
                let origin = NormalizedOrigin::parse(&dummy_url).map_err(|e| {
                    BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] invalid navigate url_template: {e}"
                    ))
                })?;
                if origin.host() == "169.254.169.254" || origin.host() == "metadata.google.internal"
                {
                    return Err(BotBrowserError::ScriptValidation(format!(
                        "step[{idx}] blocked metadata URL"
                    )));
                }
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

pub struct DeterministicScriptRunner;

impl DeterministicScriptRunner {
    pub async fn run(
        backend: &dyn BrowserSessionBackend,
        app: &AutomationScriptApp,
        params: &BTreeMap<String, String>,
        vault_resolver: Option<&dyn VaultSecretResolver>,
        control: Option<&BrowserControlGate>,
    ) -> Result<ScriptReplayReport, BotBrowserError> {
        if app.steps.is_empty() {
            return Err(BotBrowserError::ScriptReplay(
                "cannot execute AutomationScriptApp with zero steps".to_string(),
            ));
        }

        // Verify all required non-vault parameters are supplied or have non-secret defaults.
        for p in &app.parameters {
            if p.required && !p.is_secret {
                let supplied = params.get(&p.name).is_some();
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

        let mut extracted_outputs: BTreeMap<String, String> = BTreeMap::new();
        let mut step_timings: Vec<StepTimingMetric> = Vec::with_capacity(app.steps.len());

        for (idx, step) in app.steps.iter().enumerate() {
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
            let step_res: Result<(), BotBrowserError> = async {
                match step {
                    ScriptStep::Navigate { url_template } => {
                        let rendered = render_template(url_template, params, &app.parameters)?;
                        let _ = NormalizedOrigin::parse(&rendered)?;
                        backend.navigate(&rendered).await.map(|_| ())
                    }
                    ScriptStep::WaitFor {
                        locator,
                        timeout_ms,
                    } => backend
                        .wait_for_locator(locator, *timeout_ms)
                        .await
                        .map(|_| ()),
                    ScriptStep::Click { locator } => backend.click_locator(locator).await.map(|_| ()),
                    ScriptStep::Fill {
                        locator,
                        value_template,
                        secret_vault_key,
                    } => {
                        let is_secret = secret_vault_key.is_some()
                            || locator.is_sensitive_hint()
                            || template_uses_secret_param(value_template, &app.parameters);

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
                                        .and_then(|p| params.get(&p.name))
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
                            Zeroizing::new(render_template(
                                value_template,
                                params,
                                &app.parameters,
                            )?)
                        };

                        backend
                            .fill_locator(locator, resolved_value.as_str(), is_secret)
                            .await
                            .map(|_| ())
                    }
                    ScriptStep::PressKey { key } => backend.press_key(key).await.map(|_| ()),
                    ScriptStep::Scroll { delta_x, delta_y } => {
                        backend.scroll(*delta_x, *delta_y).await.map(|_| ())
                    }
                    ScriptStep::ExtractText {
                        locator,
                        output_key,
                    } => {
                        let txt = backend.extract_text_locator(locator).await?;
                        extracted_outputs.insert(output_key.clone(), txt);
                        Ok(())
                    }
                    ScriptStep::AssertVisible { locator } => {
                        backend.wait_for_locator(locator, 2_000).await.map(|_| ())
                    }
                    ScriptStep::AssertTextContains {
                        locator,
                        expected_template,
                    } => {
                        let expected =
                            render_template(expected_template, params, &app.parameters)?;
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
                            Ok(())
                        }
                    }
                    ScriptStep::HumanCheckpoint { reason } => {
                        if let Some(gate) = control {
                            gate.request_takeover(reason.clone());
                            gate.wait_if_paused_or_cancelled(idx).await
                        } else {
                            Err(BotBrowserError::ScriptReplay(format!(
                                "human checkpoint '{reason}' requires BrowserControlGate"
                            )))
                        }
                    }
                }
            }
            .await;

            let duration_ms = step_start.elapsed().as_millis() as u64;
            let succeeded = step_res.is_ok();
            step_timings.push(StepTimingMetric {
                step_index: Some(idx),
                operation: kind_name.to_string(),
                label,
                backend: Some(backend.backend_kind()),
                duration_ms,
                success: succeeded,
                timestamp_ms: Utc::now().timestamp_millis(),
                detail: step_res.as_ref().err().map(ToString::to_string),
            });

            if let Err(err) = step_res {
                if let Some(gate) = control {
                    gate.complete_ai();
                }
                gate_guard.disarm();

                if matches!(
                    err,
                    BotBrowserError::ControlCancelled(_)
                        | BotBrowserError::ApprovalRequired { .. }
                        | BotBrowserError::CredentialNotFound(_)
                ) {
                    return Err(err);
                }

                let final_url = backend.current_url().await.ok();
                return Ok(ScriptReplayReport {
                    app_id: app.app_id.clone(),
                    version: app.version.clone(),
                    success: false,
                    steps_executed: step_timings.len(),
                    extracted_outputs,
                    step_timings,
                    total_duration_ms: run_start.elapsed().as_millis() as u64,
                    used_llm: false,
                    final_url,
                    error: Some(err.to_string()),
                });
            }
        }

        if let Some(gate) = control {
            gate.complete_ai();
        }
        gate_guard.disarm();

        let final_url = backend.current_url().await.ok();
        Ok(ScriptReplayReport {
            app_id: app.app_id.clone(),
            version: app.version.clone(),
            success: true,
            steps_executed: app.steps.len(),
            extracted_outputs,
            step_timings,
            total_duration_ms: run_start.elapsed().as_millis() as u64,
            used_llm: false,
            final_url,
            error: None,
        })
    }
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

fn render_template(
    template: &str,
    supplied: &BTreeMap<String, String>,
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
        let val = if let Some(v) = supplied.get(key) {
            v.as_str()
        } else if let Some(param) = declared.iter().find(|p| p.name == key) {
            if let Some(def) = param.default_value.as_deref() {
                def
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
        out.push_str(val);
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
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;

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
}
