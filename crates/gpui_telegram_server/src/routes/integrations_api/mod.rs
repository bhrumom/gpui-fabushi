//! OpenCode v2–compatible Integrations, 5-Method Connect Flows, Well-Known
//! Discovery, and Encrypted Multi-Account Credentials REST API (`OC-F14`..`OC-F17`).
//!
//! All routes are mounted under BOTH `/api/v1/*` and OpenCode v2 aliases
//! (`/api/integration*`, `/api/experimental/integration/wellknown`, `/api/credential*`)
//! and enforce strict `AuthBearer` tenant (`user_id`) isolation.

pub mod connect;
pub mod credentials;
pub mod oauth_connect;
pub(crate) mod oauth_device;
pub(crate) mod oauth_exchange;
pub(crate) mod oauth_lifecycle;
pub mod store;
pub(crate) mod store_import;
pub mod wellknown;

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Arc;

use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use fabushi_harness::gateway::oauth::{
    ChatGptExpiredClientTracker, ChatGptSignInPlan, GoogleAiPlanReconsentStore, IntegrationInfo,
    WellKnownRegistry, builtin_integrations, canonical_integration_id, get_builtin_integration,
    normalize_wellknown_origin,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

use self::store::{derive_credential_key, list_credentials, normalize_stored_integration_id};

/// Server-configured upstream OAuth endpoint overrides (trusted server/test config only;
/// NEVER populated from untrusted client request payloads).
#[derive(Debug, Clone, Default)]
pub struct DriverEndpointOverride {
    pub authorize_url: Option<String>,
    pub token_url: Option<String>,
    pub device_code_url: Option<String>,
    pub revoke_url: Option<String>,
    pub jwks_url: Option<String>,
    pub copilot_api_base_url: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub device_poll_interval_ms: Option<u64>,
}

/// Extra server-side state bound to an in-flight OAuth attempt (never returned raw to clients).
#[derive(Clone)]
pub struct OAuthAttemptExtra {
    pub user_id: u64,
    pub integration_id: String,
    pub method_id: String,
    pub label: Option<String>,
    pub activate: Option<bool>,
    pub authorize_url: String,
    pub verification_uri: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub token_url: Option<String>,
    pub jwks_url: Option<String>,
    pub copilot_api_base_url: Option<String>,
    pub dpop_key_pkcs8_b64: Option<String>,
    pub dpop_thumbprint: Option<String>,
    pub is_device_flow: bool,
    pub is_codex_device: bool,
    pub device_code: Option<String>,
    pub user_code: Option<String>,
    pub chatgpt_plan: Option<ChatGptSignInPlan>,
    pub saved_credential_id: Arc<RwLock<Option<String>>>,
    pub finalization_lock: Arc<tokio::sync::Mutex<()>>,
}

/// Server-side ownership and persistence metadata for an in-flight `Command` attempt.
#[derive(Clone)]
pub struct CommandAttemptMeta {
    pub user_id: u64,
    pub integration_id: String,
    pub method_id: String,
    pub label: Option<String>,
    pub activate: Option<bool>,
    pub env_var: Option<String>,
    pub metadata: BTreeMap<String, Value>,
    pub saved_credential_id: Arc<RwLock<Option<String>>>,
    pub finalization_lock: Arc<tokio::sync::Mutex<()>>,
}

/// Shared runtime coordinator attached to `AppState` for integrations & OAuth attempts.
#[derive(Clone, Default)]
pub struct IntegrationsRuntime {
    pub chatgpt_expired_clients: ChatGptExpiredClientTracker,
    pub google_reconsent_store: GoogleAiPlanReconsentStore,
    driver_overrides: Arc<RwLock<HashMap<String, DriverEndpointOverride>>>,
    oauth_extras: Arc<RwLock<HashMap<String, OAuthAttemptExtra>>>,
    command_owners: Arc<RwLock<HashMap<String, CommandAttemptMeta>>>,
    user_wellknown_registries: Arc<RwLock<HashMap<u64, Arc<WellKnownRegistry>>>>,
}

impl IntegrationsRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures server-side OAuth/device/revoke endpoints for a specific integration
    /// (for enterprise deployments and local integration tests).
    pub fn set_driver_endpoints(&self, integration_id: &str, override_cfg: DriverEndpointOverride) {
        let key = normalize_stored_integration_id(integration_id);
        self.driver_overrides.write().insert(key, override_cfg);
    }

    pub fn driver_override(&self, integration_id: &str) -> Option<DriverEndpointOverride> {
        let key = normalize_stored_integration_id(integration_id);
        self.driver_overrides.read().get(&key).cloned()
    }

    pub fn revoke_override_for(&self, integration_id: &str) -> Option<String> {
        self.driver_override(integration_id)
            .and_then(|o| o.revoke_url)
    }

    pub fn insert_oauth_extra(&self, attempt_id: String, extra: OAuthAttemptExtra) {
        self.oauth_extras.write().insert(attempt_id, extra);
    }

    pub fn get_oauth_extra(&self, attempt_id: &str) -> Option<OAuthAttemptExtra> {
        self.oauth_extras.read().get(attempt_id).cloned()
    }

    pub fn insert_command_meta(&self, attempt_id: String, meta: CommandAttemptMeta) {
        self.command_owners.write().insert(attempt_id, meta);
    }

    pub fn get_command_meta(&self, attempt_id: &str) -> Option<CommandAttemptMeta> {
        self.command_owners.read().get(attempt_id).cloned()
    }

    pub fn prune_evicted(&self, attempts: &fabushi_harness::gateway::OAuthAttemptManager) {
        self.oauth_extras
            .write()
            .retain(|id, _| attempts.oauth_attempt_status(id).is_some());
        self.command_owners
            .write()
            .retain(|id, _| attempts.command_attempt_status(id).is_some());
    }

    /// Returns a strictly per-user `WellKnownRegistry` so user-registered manifests and
    /// resolved configs can never leak across tenants.
    pub fn wellknown_registry_for_user(
        &self,
        user_id: u64,
        base_cache_dir: Option<&std::path::Path>,
    ) -> Arc<WellKnownRegistry> {
        if let Some(existing) = self.user_wellknown_registries.read().get(&user_id) {
            return Arc::clone(existing);
        }
        let mut map = self.user_wellknown_registries.write();
        Arc::clone(map.entry(user_id).or_insert_with(|| {
            let user_dir = base_cache_dir.map(|d| d.join(format!("u_{user_id}")));
            Arc::new(WellKnownRegistry::new(user_dir))
        }))
    }
}

/// Public integration response view embedding `IntegrationInfo` plus per-user
/// connection counts and active credential ID (never raw secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationView {
    #[serde(flatten)]
    pub info: IntegrationInfo,
    pub connected_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_config: Option<Value>,
}

/// Mounts all OC-M3 integration, well-known, and credential routes under BOTH
/// `/api/v1/*` and OpenCode v2 aliases (`/api/integration*`,
/// `/api/experimental/integration/wellknown`, `/api/credential*`).
pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // --- Primary /api/v1/* routes ---
        .route("/api/v1/integrations", get(list_integrations))
        .route(
            "/api/v1/integrations/wellknown",
            post(wellknown::register_wellknown),
        )
        .route("/api/v1/integrations/{id}", get(get_integration))
        .route(
            "/api/v1/integrations/{id}/connect/key",
            post(connect::connect_key),
        )
        .route(
            "/api/v1/integrations/{id}/connect/external",
            post(connect::connect_external),
        )
        .route(
            "/api/v1/integrations/{id}/connect/oauth",
            post(oauth_connect::start_oauth),
        )
        .route(
            "/api/v1/integrations/{id}/connect/oauth/{attempt_id}",
            get(oauth_connect::get_oauth_attempt).delete(oauth_connect::cancel_oauth_attempt),
        )
        .route(
            "/api/v1/integrations/{id}/connect/oauth/{attempt_id}/complete",
            post(oauth_connect::complete_oauth_attempt),
        )
        .route(
            "/api/v1/integrations/{id}/connect/command",
            post(connect::start_command),
        )
        .route(
            "/api/v1/integrations/{id}/connect/command/{attempt_id}",
            get(connect::get_command_attempt).delete(connect::cancel_command_attempt),
        )
        .route(
            "/api/v1/credentials",
            get(credentials::list_credentials_handler).post(credentials::create_credential),
        )
        .route(
            "/api/v1/credentials/export",
            get(credentials::export_credentials),
        )
        .route(
            "/api/v1/credentials/import",
            post(credentials::import_credentials),
        )
        .route(
            "/api/v1/credentials/{id}",
            get(credentials::get_credential)
                .patch(credentials::patch_credential)
                .delete(credentials::delete_credential),
        )
        .route(
            "/api/v1/credentials/{id}/activate",
            post(credentials::activate_credential),
        )
        // --- OpenCode v2 alias routes ---
        .route("/api/integration", get(list_integrations))
        .route(
            "/api/experimental/integration/wellknown",
            post(wellknown::register_wellknown),
        )
        .route("/api/integration/{id}", get(get_integration))
        .route(
            "/api/integration/{id}/connect/key",
            post(connect::connect_key),
        )
        .route(
            "/api/integration/{id}/connect/external",
            post(connect::connect_external),
        )
        .route(
            "/api/integration/{id}/connect/oauth",
            post(oauth_connect::start_oauth),
        )
        .route(
            "/api/integration/{id}/connect/oauth/{attempt_id}",
            get(oauth_connect::get_oauth_attempt).delete(oauth_connect::cancel_oauth_attempt),
        )
        .route(
            "/api/integration/{id}/connect/oauth/{attempt_id}/complete",
            post(oauth_connect::complete_oauth_attempt),
        )
        .route(
            "/api/integration/{id}/connect/command",
            post(connect::start_command),
        )
        .route(
            "/api/integration/{id}/connect/command/{attempt_id}",
            get(connect::get_command_attempt).delete(connect::cancel_command_attempt),
        )
        .route(
            "/api/credential",
            get(credentials::list_credentials_handler).post(credentials::create_credential),
        )
        .route(
            "/api/credential/export",
            get(credentials::export_credentials),
        )
        .route(
            "/api/credential/import",
            post(credentials::import_credentials),
        )
        .route(
            "/api/credential/{id}",
            get(credentials::get_credential)
                .patch(credentials::patch_credential)
                .delete(credentials::delete_credential),
        )
        .route(
            "/api/credential/{id}/activate",
            post(credentials::activate_credential),
        )
}

pub(crate) struct ResolvedIntegration {
    pub info: IntegrationInfo,
    pub resolved_config: Option<Value>,
}

/// Resolves an integration by built-in ID (or canonical alias) or the caller's own
/// registered well-known origin.
pub(crate) fn resolve_integration(
    state: &AppState,
    user_id: gpui_telegram_core::types::UserId,
    raw_id: &str,
) -> Option<ResolvedIntegration> {
    let trimmed = raw_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(info) = get_builtin_integration(trimmed) {
        return Some(ResolvedIntegration {
            info,
            resolved_config: None,
        });
    }
    let user_wk = state
        .integrations_runtime
        .wellknown_registry_for_user(user_id.0, state.wellknown_registry.cache_dir());
    if let Some(entry) = user_wk.get_cached_entry(trimmed) {
        return Some(ResolvedIntegration {
            info: WellKnownRegistry::to_integration_info(&entry),
            resolved_config: entry.resolved_config,
        });
    }
    let normalized = normalize_wellknown_origin(trimmed).ok();
    for entry in user_wk.list_entries() {
        if entry.origin.eq_ignore_ascii_case(trimmed)
            || normalized
                .as_deref()
                .is_some_and(|n| entry.origin.eq_ignore_ascii_case(n))
        {
            return Some(ResolvedIntegration {
                info: WellKnownRegistry::to_integration_info(&entry),
                resolved_config: entry.resolved_config,
            });
        }
    }
    None
}

pub(crate) fn integration_id_matches(stored: &str, path_param: &str) -> bool {
    let a = normalize_stored_integration_id(stored);
    let b = normalize_stored_integration_id(path_param);
    a.eq_ignore_ascii_case(&b)
        || canonical_integration_id(stored)
            .eq_ignore_ascii_case(canonical_integration_id(path_param))
}

pub(crate) fn is_loopback_host(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost") | Some("127.0.0.1") | Some("::1") | Some("[::1]") => true,
        Some(h) => h
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

pub use crate::routes::magpie_api::sync_active_integration_to_magpie;

/// Validates a user-provided form URL (`server`, `enterpriseUrl`, `instanceUrl`, well-known origin)
/// to block non-HTTP schemes, embedded credentials, RFC 1918 private IPs, CGNAT, link-local cloud
/// metadata endpoints (`169.254.*` / `fe80::`), internal hostnames, and insecure plain HTTP for
/// non-loopback hosts.
pub(crate) fn validate_safe_upstream_url(
    raw: &str,
    allow_private_nets: bool,
) -> Result<Url, String> {
    let (parsed, _, _) = crate::security::ssrf::validate_url_syntax(raw, allow_private_nets)?;
    let loopback = is_loopback_host(&parsed);
    match parsed.scheme() {
        "https" => {}
        "http" if allow_private_nets && loopback => {}
        "http" => {
            return Err("plain HTTP is only permitted for loopback hosts; use HTTPS".to_string());
        }
        other => {
            return Err(format!("unsupported URL scheme '{other}'"));
        }
    }
    Ok(parsed)
}

pub(crate) fn validate_metadata_urls(
    metadata: &BTreeMap<String, Value>,
    allow_private_nets: bool,
) -> Result<(), String> {
    for key in [
        "instanceUrl",
        "enterpriseUrl",
        "baseUrl",
        "base_url",
        "endpoint",
        "server",
    ] {
        if let Some(raw) = metadata
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_safe_upstream_url(raw, allow_private_nets)
                .map_err(|reason| format!("metadata.{key}: {reason}"))?;
        }
    }
    Ok(())
}

pub(crate) async fn validate_and_build_ssrf_http_client(
    raw_url: &str,
    allow_private_nets: bool,
    connect_timeout: std::time::Duration,
    total_timeout: std::time::Duration,
) -> Result<(crate::security::ssrf::ValidatedOutboundUrl, reqwest::Client), String> {
    let _ = validate_safe_upstream_url(raw_url, allow_private_nets)?;
    let validated =
        crate::security::ssrf::validate_outbound_url(raw_url, allow_private_nets).await?;
    let client = crate::security::ssrf::ssrf_http_client_for(
        &validated,
        false,
        connect_timeout,
        total_timeout,
    )
    .map_err(|e| format!("http client error: {e}"))?;
    Ok((validated, client))
}

pub(crate) fn attach_user_connections(
    mut info: IntegrationInfo,
    resolved_config: Option<Value>,
    creds: &[store::CredentialSummary],
) -> IntegrationView {
    let mut active_credential_id = None;
    let mut connections = Vec::with_capacity(creds.len());
    for cred in creds {
        if cred.active && active_credential_id.is_none() {
            active_credential_id = Some(cred.credential_id.clone());
        }
        connections.push(cred.to_integration_connection());
    }
    let connected_count = connections.len();
    info.connections = connections;
    IntegrationView {
        info,
        connected_count,
        active_credential_id,
        resolved_config,
    }
}

async fn list_integrations(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let all_creds = match list_credentials(&state.db, &key, auth.user_id, None) {
        Ok(c) => c,
        Err(e) => return map_telegram_err(e),
    };
    let mut grouped: HashMap<String, Vec<store::CredentialSummary>> = HashMap::new();
    for cred in all_creds {
        let k = normalize_stored_integration_id(&cred.integration_id);
        grouped.entry(k).or_default().push(cred);
    }

    let mut views: Vec<IntegrationView> = Vec::new();
    for info in builtin_integrations() {
        let k = normalize_stored_integration_id(&info.id);
        let creds = grouped.get(&k).map(Vec::as_slice).unwrap_or(&[]);
        views.push(attach_user_connections(info, None, creds));
    }
    let user_wk = state
        .integrations_runtime
        .wellknown_registry_for_user(auth.user_id.0, state.wellknown_registry.cache_dir());
    let mut wk_entries = user_wk.list_entries();
    wk_entries.sort_by(|a, b| a.origin.cmp(&b.origin));
    for entry in wk_entries {
        let info = WellKnownRegistry::to_integration_info(&entry);
        let k = normalize_stored_integration_id(&info.id);
        let creds = grouped.get(&k).map(Vec::as_slice).unwrap_or(&[]);
        views.push(attach_user_connections(info, entry.resolved_config, creds));
    }

    let total = views.len();
    (
        StatusCode::OK,
        Json(json!({ "integrations": views, "total": total, })),
    )
        .into_response()
}

async fn get_integration(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(resolved) = resolve_integration(&state, auth.user_id, &id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "integration_not_found",
            &format!("Unknown integration '{id}'"),
        );
    };
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let creds = match list_credentials(&state.db, &key, auth.user_id, Some(&resolved.info.id)) {
        Ok(c) => c,
        Err(e) => return map_telegram_err(e),
    };
    let view = attach_user_connections(resolved.info, resolved.resolved_config, &creds);
    (StatusCode::OK, Json(view)).into_response()
}
