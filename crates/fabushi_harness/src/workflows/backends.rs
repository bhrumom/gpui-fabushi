//! Production workflow backends wired directly to `fabushi_harness`'s hardened
//! `SafeHttpClient` (SSRF/DNS/redirect protection), `SecretStore` (OS keyring, fail-closed),
//! and `bot_browser::BotBrowserOrchestrator` (built-in CEF 156 / CDP zero-LLM browser stack).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use bot_browser::orchestrator::BotBrowserOrchestrator;
use bot_browser::script_app::{ScriptRunOptions, WorkflowBrowserScriptStatus};
use reqwest::Method;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use crate::security::http_client::SafeHttpClient;
use crate::security::policy::{HttpPolicyError, SafeHttpConfig};
use crate::vault::{KeyringBackend, OsKeyringProvider, SecretStore};
use crate::workflows::browser_bridge::{
    BrowserRunOutcome, BrowserRunRequest, WorkflowBrowserBackend,
};
use crate::workflows::model::TakeoverRequest;
use crate::workflows::runtime::{WorkflowHttpClient, WorkflowSecretResolver};

/// Production [`WorkflowHttpClient`] backed by [`SafeHttpClient`].
///
/// Enforces public-only URL validation, connect-time DNS validation against private/loopback/IMDS
/// IP ranges, per-hop redirect validation, explicit timeouts, and bounded response streaming.
#[derive(Debug, Clone)]
pub struct SafeWorkflowHttpClient {
    client: SafeHttpClient,
}

impl SafeWorkflowHttpClient {
    pub fn new(config: SafeHttpConfig) -> Result<Self, HttpPolicyError> {
        Ok(Self {
            client: SafeHttpClient::new(config)?,
        })
    }

    pub fn from_client(client: SafeHttpClient) -> Self {
        Self { client }
    }

    pub fn default_client() -> Result<Self, HttpPolicyError> {
        Ok(Self {
            client: SafeHttpClient::default_pooled()?.clone(),
        })
    }
}

#[async_trait]
impl WorkflowHttpClient for SafeWorkflowHttpClient {
    async fn fetch(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let http_method = Method::from_bytes(method.trim().to_ascii_uppercase().as_bytes())
            .map_err(|e| format!("invalid HTTP method `{method}`: {e}"))?;

        let mut header_map = HeaderMap::new();
        let mut has_content_type = false;
        for (k, v) in headers {
            let name = HeaderName::from_bytes(k.trim().as_bytes())
                .map_err(|e| format!("invalid HTTP header name `{k}`: {e}"))?;
            if name == CONTENT_TYPE {
                has_content_type = true;
            }
            let val = HeaderValue::from_str(v)
                .map_err(|e| format!("invalid HTTP header value for `{k}`: {e}"))?;
            header_map.insert(name, val);
        }

        let body_bytes = match body {
            Some(Value::String(s)) => Some(s.as_bytes().to_vec()),
            Some(Value::Null) | None => None,
            Some(other) => {
                if !has_content_type {
                    header_map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                }
                let encoded = serde_json::to_vec(other)
                    .map_err(|e| format!("failed serializing HTTP request body: {e}"))?;
                Some(encoded)
            }
        };

        let cfg = self.client.config();
        let resp = self
            .client
            .send_with_redirects(
                http_method,
                url,
                if header_map.is_empty() {
                    None
                } else {
                    Some(header_map)
                },
                body_bytes,
                cfg.max_redirects,
                cfg.max_response_bytes,
            )
            .await
            .map_err(|e| format!("SafeWorkflowHttpClient error: {e}"))?;

        let status = resp.status.as_u16();
        let ok = resp.status.is_success();
        let mut resp_headers = Map::new();
        for (name, val) in &resp.headers {
            if let Ok(s) = val.to_str() {
                resp_headers.insert(name.as_str().to_string(), Value::String(s.to_string()));
            }
        }
        let body_text = String::from_utf8_lossy(&resp.body).to_string();
        let parsed_json = serde_json::from_slice::<Value>(&resp.body).ok();

        Ok(json!({
            "status": status,
            "ok": ok,
            "final_url": resp.final_url.as_str(),
            "redirects_followed": resp.redirects_followed,
            "headers": resp_headers,
            "body": body_text,
            "data": parsed_json.unwrap_or_else(|| Value::String(body_text.clone())),
        }))
    }
}

/// Production fail-closed [`WorkflowSecretResolver`] backed by [`SecretStore`].
///
/// Reads from canonical `com.fabushi.harness*` (with read-only legacy dual-read fallback)
/// and NEVER fabricates keys or degrades to an in-memory secret store.
pub struct VaultWorkflowSecretResolver<B: KeyringBackend = OsKeyringProvider> {
    store: Arc<SecretStore<B>>,
    migrate_legacy_on_read: bool,
}

impl VaultWorkflowSecretResolver<OsKeyringProvider> {
    pub fn open_default_os_keyring() -> Self {
        Self::new(Arc::new(SecretStore::open_default_os_keyring()), false)
    }
}

impl<B: KeyringBackend> VaultWorkflowSecretResolver<B> {
    pub fn new(store: Arc<SecretStore<B>>, migrate_legacy_on_read: bool) -> Self {
        Self {
            store,
            migrate_legacy_on_read,
        }
    }
}

impl<B: KeyringBackend + 'static> WorkflowSecretResolver for VaultWorkflowSecretResolver<B> {
    fn get_secret(&self, key: &str) -> Option<String> {
        match self.store.get_secret(key, self.migrate_legacy_on_read) {
            Ok(Some(res)) => Some((*res.secret).clone()),
            Ok(None) => None,
            Err(err) => {
                // Fail-closed: log key name and error reason, NEVER any secret value.
                tracing::warn!(
                    secret_key = %key,
                    error = %err,
                    "VaultWorkflowSecretResolver failed reading secret from keyring"
                );
                None
            }
        }
    }
}

/// Production [`WorkflowBrowserBackend`] driving Fabushi's built-in [`BotBrowserOrchestrator`]
/// (shared CEF 156 / CDP engine with persistent per-workflow cookie restoration, SSRF/origin
/// policy enforcement, `BrowserHostFacts`, and automatic protected-page `HumanCheckpoint` pause).
pub struct BotBrowserWorkflowBackend {
    orchestrator: Arc<BotBrowserOrchestrator>,
}

impl BotBrowserWorkflowBackend {
    pub fn new(orchestrator: Arc<BotBrowserOrchestrator>) -> Self {
        Self { orchestrator }
    }

    pub fn orchestrator(&self) -> &Arc<BotBrowserOrchestrator> {
        &self.orchestrator
    }
}

#[async_trait]
impl WorkflowBrowserBackend for BotBrowserWorkflowBackend {
    async fn run_script(&self, req: &BrowserRunRequest) -> Result<BrowserRunOutcome, String> {
        let session_namespace = req
            .session_namespace
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("wf:{}", req.workflow_id));
        let session_id = format!("wf_{}_{}", req.workflow_id, req.node_id);

        let opts = ScriptRunOptions {
            params: req.params.clone(),
            dry_run: req.dry_run,
            auto_checkpoint_on_protected_page: req.auto_checkpoint_on_protected_page,
            start_step_index: req.start_step_index,
            session_namespace: Some(session_namespace),
            screenshot_dir: req.screenshot_dir.clone(),
            ..ScriptRunOptions::workflow_default()
        };

        let outcome = self
            .orchestrator
            .run_workflow_script_app(&session_id, &req.app, opts)
            .await
            .map_err(|e| format!("BotBrowserWorkflowBackend error: {e}"))?;

        match outcome.status {
            WorkflowBrowserScriptStatus::Completed => {
                let extracted = if !outcome.extracted.is_empty() {
                    serde_json::to_value(&outcome.extracted).unwrap_or(Value::Null)
                } else {
                    serde_json::to_value(&outcome.extracted_outputs).unwrap_or(Value::Null)
                };
                let step_traces: Vec<Value> = outcome
                    .step_traces
                    .into_iter()
                    .filter_map(|t| serde_json::to_value(t).ok())
                    .collect();
                let screenshot_path = outcome
                    .screenshot_path
                    .map(|p| p.to_string_lossy().to_string());
                let host_facts = outcome
                    .host_facts
                    .and_then(|f| serde_json::to_value(f).ok());
                Ok(BrowserRunOutcome::Completed {
                    route: req.route,
                    extracted,
                    final_url: outcome.final_url,
                    step_traces,
                    screenshot_path,
                    host_facts,
                })
            }
            WorkflowBrowserScriptStatus::HumanCheckpoint => {
                let cp = outcome.human_checkpoint;
                let (reason, page_url, checkpoint_kind, screenshot_path, step_index) = match cp {
                    Some(c) => (
                        c.reason,
                        Some(c.url),
                        Some(c.protected_kind),
                        c.screenshot_path
                            .or(outcome.screenshot_path)
                            .map(|p| p.to_string_lossy().to_string()),
                        Some(c.resume_step_index),
                    ),
                    None => (
                        "Human checkpoint required during browser workflow".to_string(),
                        outcome.final_url,
                        Some("human_checkpoint".to_string()),
                        outcome
                            .screenshot_path
                            .map(|p| p.to_string_lossy().to_string()),
                        outcome.resume_step_index,
                    ),
                };
                Ok(BrowserRunOutcome::HumanCheckpointRequired(TakeoverRequest {
                    run_id: req.run_id.clone(),
                    node_id: req.node_id.clone(),
                    reason,
                    page_url,
                    remote_stream_hint: None,
                    checkpoint_kind,
                    screenshot_path,
                    step_index,
                }))
            }
            WorkflowBrowserScriptStatus::Failed => Err(outcome
                .error
                .unwrap_or_else(|| "browser workflow script failed".to_string())),
        }
    }
}
