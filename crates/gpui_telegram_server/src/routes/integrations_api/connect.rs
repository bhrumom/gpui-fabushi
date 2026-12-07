//! Handlers for `connect/key`, `connect/external` (cloud chains, `claude-login`
//! multi-`configDir`, local zero-auth discovery), and `connect/command`
//! (registered well-known command execution only, stderr streaming, cancel/kill).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use fabushi_harness::gateway::oauth::{
    AttemptError, AttemptState, ClaudeConfigDirRotator, ConnectMethod, ConnectMethodKind,
    CredentialValue, FormFieldType, LMSTUDIO_DEFAULT_BASE_URL, OLLAMA_DEFAULT_BASE_URL,
    VLLM_DEFAULT_BASE_URL, probe_local_runtime, validate_form_answers,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

use super::store::{InsertCredentialInput, derive_credential_key, insert_credential};
use super::{
    integration_id_matches, resolve_integration, validate_and_build_ssrf_http_client,
    validate_metadata_urls, validate_safe_upstream_url,
};

#[derive(Debug, Deserialize)]
pub struct ConnectKeyRequest {
    #[serde(alias = "apiKey", alias = "api_key", alias = "token")]
    pub key: String,
    #[serde(default, alias = "methodID")]
    pub method_id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, alias = "answers", alias = "form")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub activate: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ConnectExternalRequest {
    #[serde(default, alias = "methodID")]
    pub method_id: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, alias = "answers", alias = "form", alias = "settings")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub activate: Option<bool>,
    #[serde(default, alias = "baseUrl")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub discover: Option<bool>,
}

pub(crate) fn select_connect_method<'a>(
    methods: &'a [ConnectMethod],
    kind: ConnectMethodKind,
    requested_id: Option<&str>,
) -> Result<&'a ConnectMethod, Response> {
    if let Some(req_id) = requested_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(m) = methods
            .iter()
            .find(|m| m.kind == kind && m.id.eq_ignore_ascii_case(req_id))
        {
            return Ok(m);
        }
        return Err(err_resp(
            StatusCode::NOT_FOUND,
            "integration_method_not_found",
            &format!("Method '{req_id}' not found for kind {kind:?}"),
        ));
    }
    methods.iter().find(|m| m.kind == kind).ok_or_else(|| {
        err_resp(
            StatusCode::BAD_REQUEST,
            "method_not_supported",
            &format!("Integration does not support connect method kind {kind:?}"),
        )
    })
}

pub(crate) fn strip_secret_fields_for_metadata(
    method: &ConnectMethod,
    validated_fields: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut safe = BTreeMap::new();
    for (k, v) in validated_fields {
        let is_secret = method
            .fields
            .iter()
            .find(|f| f.id == *k)
            .is_some_and(|f| f.field_type == FormFieldType::Secret);
        if !is_secret {
            safe.insert(k.clone(), v.clone());
        }
    }
    safe
}

pub async fn connect_key(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ConnectKeyRequest>,
) -> Response {
    let Some(resolved) = resolve_integration(&state, auth.user_id, &id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "integration_not_found",
            &format!("Unknown integration '{id}'"),
        );
    };
    let method = match select_connect_method(
        &resolved.info.methods,
        ConnectMethodKind::Key,
        req.method_id.as_deref(),
    ) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let trimmed_key = req.key.trim();
    if trimmed_key.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_api_key",
            "API key cannot be empty",
        );
    }

    let validated_fields = match validate_form_answers(&method.fields, &req.fields) {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_form_fields",
                &e.to_string(),
            );
        }
    };

    let mut metadata = req.metadata;
    for (k, v) in strip_secret_fields_for_metadata(method, &validated_fields) {
        metadata.insert(k, v);
    }
    if let Err(msg) = validate_metadata_urls(&metadata, state.config.ssrf_allow_private_nets) {
        return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
    }

    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{} API Key", resolved.info.name));

    let cred_value = CredentialValue::Key {
        api_key: trimmed_key.to_string(),
    };
    if let Err(resp) = super::credentials::validate_credential_outbound_policy(
        &state,
        &resolved.info.id,
        &metadata,
        &cred_value,
    )
    .await
    {
        return resp;
    }

    let input = InsertCredentialInput {
        credential_id: None,
        user_id: auth.user_id,
        integration_id: resolved.info.id.clone(),
        label,
        method_id: method.id.clone(),
        value: cred_value,
        metadata,
        activate: req.activate,
    };
    match insert_credential(&state.db, &key, input) {
        Ok(summary) => {
            super::sync_active_integration_to_magpie(&state, auth.user_id, &summary.integration_id)
                .await;
            (StatusCode::CREATED, Json(summary)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

fn normalize_claude_config_dirs(
    fields: &mut BTreeMap<String, Value>,
) -> Result<Option<Vec<String>>, String> {
    let Some(raw) = fields.get("configDir").cloned() else {
        return Ok(None);
    };
    let dirs: Vec<String> = match raw {
        Value::Array(arr) => {
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return Err(
                        "configDir array must contain non-empty directory strings".to_string()
                    );
                };
                parsed.push(s.to_string());
            }
            parsed
        }
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Value::Null => return Ok(None),
        _ => {
            return Err("configDir must be a path string or array of path strings".to_string());
        }
    };
    if dirs.is_empty() {
        return Err("configDir cannot be empty".to_string());
    }
    let rotator = ClaudeConfigDirRotator::new(dirs.clone());
    let normalized = rotator.dirs().to_vec();
    fields.insert("configDir".to_string(), Value::String(normalized.join(",")));
    Ok(Some(normalized))
}

pub async fn connect_external(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<ConnectExternalRequest>,
) -> Response {
    let Some(resolved) = resolve_integration(&state, auth.user_id, &id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "integration_not_found",
            &format!("Unknown integration '{id}'"),
        );
    };

    if resolved.info.id.eq_ignore_ascii_case("fabushi") {
        let req_method = req
            .method_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let supported = req_method.is_none_or(|m| {
            m.eq_ignore_ascii_case("session") || m.eq_ignore_ascii_case("device")
        });
        if !supported {
            return err_resp(
                StatusCode::NOT_FOUND,
                "integration_method_not_found",
                &format!(
                    "Method '{}' not found for first-party Fabushi Cloud",
                    req_method.unwrap_or_default()
                ),
            );
        }
        if let Err(msg) = validate_metadata_urls(&req.metadata, state.config.ssrf_allow_private_nets)
        {
            return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
        }
        if let Some(raw_base) = req
            .base_url
            .as_deref()
            .or_else(|| req.fields.get("baseUrl").and_then(Value::as_str))
            .or_else(|| req.fields.get("base_url").and_then(Value::as_str))
            .or_else(|| req.fields.get("server").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(msg) =
                validate_safe_upstream_url(raw_base, state.config.ssrf_allow_private_nets)
            {
                return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
            }
        }
        return match super::oauth_device::bind_first_party_fabushi_session(
            &state,
            auth.user_id,
            req.label,
            req.activate,
            req.metadata,
        )
        .await
        {
            Ok(summary) => (StatusCode::CREATED, Json(summary)).into_response(),
            Err(resp) => resp,
        };
    }

    let method = match select_connect_method(
        &resolved.info.methods,
        ConnectMethodKind::External,
        req.method_id.as_deref(),
    ) {
        Ok(m) => m,
        Err(resp) => return resp,
    };

    let mut form_answers = req.fields.clone();
    let claude_dirs = if method.id.eq_ignore_ascii_case("claude-login") {
        match normalize_claude_config_dirs(&mut form_answers) {
            Ok(dirs) => dirs,
            Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_config_dir", &msg),
        }
    } else {
        None
    };

    let mut validated_fields = match validate_form_answers(&method.fields, &form_answers) {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_form_fields",
                &e.to_string(),
            );
        }
    };

    if method.id.eq_ignore_ascii_case("claude-login") {
        let resolved_dirs = claude_dirs.unwrap_or_else(|| {
            validated_fields
                .get("configDir")
                .and_then(Value::as_str)
                .map(|s| {
                    s.split(',')
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec!["~/.claude".to_string()])
        });
        validated_fields.insert("configDirs".to_string(), json!(resolved_dirs));
        if resolved_dirs.len() == 1 {
            validated_fields.insert("configDir".to_string(), json!(resolved_dirs[0]));
        } else {
            validated_fields.insert("configDir".to_string(), json!(resolved_dirs));
        }
    }

    // Local zero-auth runtimes: optional live discovery for ollama / lmstudio / vllm.
    let int_id = resolved.info.id.as_str();
    if matches!(int_id, "ollama" | "lmstudio" | "vllm") {
        let default_url = match int_id {
            "ollama" => OLLAMA_DEFAULT_BASE_URL,
            "lmstudio" => LMSTUDIO_DEFAULT_BASE_URL,
            _ => VLLM_DEFAULT_BASE_URL,
        };
        let requested_url = req
            .base_url
            .as_deref()
            .or_else(|| req.fields.get("baseUrl").and_then(Value::as_str))
            .or_else(|| req.fields.get("endpoint").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_url);

        let parsed = match validate_safe_upstream_url(
            requested_url,
            state.config.ssrf_allow_private_nets,
        ) {
            Ok(u) => u,
            Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_endpoint", &msg),
        };
        let clean_endpoint = parsed.as_str().trim_end_matches('/').to_string();
        validated_fields.insert("endpoint".to_string(), json!(clean_endpoint));
        validated_fields.insert("tools_enabled_default".to_string(), json!(int_id != "vllm"));

        let should_probe = req.discover.unwrap_or(req.base_url.is_some());
        if should_probe {
            let (_, http) = match validate_and_build_ssrf_http_client(
                &clean_endpoint,
                state.config.ssrf_allow_private_nets,
                Duration::from_secs(1),
                Duration::from_secs(2),
            )
            .await
            {
                Ok(pair) => pair,
                Err(msg) => return err_resp(StatusCode::BAD_REQUEST, "invalid_endpoint", &msg),
            };
            let rt =
                probe_local_runtime(&http, int_id, &clean_endpoint, Duration::from_secs(1)).await;
            validated_fields.insert("reachable".to_string(), json!(rt.reachable));
            validated_fields.insert("discovered_models".to_string(), json!(rt.models));
            validated_fields.insert(
                "tools_enabled_default".to_string(),
                json!(rt.tools_enabled_default),
            );
        }
    }

    let mut metadata = req.metadata;
    for (k, v) in strip_secret_fields_for_metadata(method, &validated_fields) {
        metadata.insert(k, v);
    }
    // Preserve normalized local/claude keys inside metadata as well.
    for extra_key in [
        "configDir",
        "configDirs",
        "endpoint",
        "reachable",
        "discovered_models",
        "tools_enabled_default",
    ] {
        if let Some(v) = validated_fields.get(extra_key) {
            metadata.insert(extra_key.to_string(), v.clone());
        }
    }
    if let Err(msg) = validate_metadata_urls(&metadata, state.config.ssrf_allow_private_nets) {
        return err_resp(StatusCode::BAD_REQUEST, "unsafe_upstream_url", &msg);
    }

    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{} ({})", resolved.info.name, method.label));

    let cred_value = CredentialValue::External {
        method_id: method.id.clone(),
        settings: validated_fields,
    };
    if let Err(resp) = super::credentials::validate_credential_outbound_policy(
        &state,
        &resolved.info.id,
        &metadata,
        &cred_value,
    )
    .await
    {
        return resp;
    }

    let input = InsertCredentialInput {
        credential_id: None,
        user_id: auth.user_id,
        integration_id: resolved.info.id.clone(),
        label,
        method_id: method.id.clone(),
        value: cred_value,
        metadata,
        activate: req.activate,
    };
    match insert_credential(&state.db, &key, input) {
        Ok(summary) => {
            super::sync_active_integration_to_magpie(&state, auth.user_id, &summary.integration_id)
                .await;
            (StatusCode::CREATED, Json(summary)).into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn start_command(
    _auth: AuthBearer,
    State(_state): State<Arc<AppState>>,
    Path(_id): Path<String>,
    _body: Bytes,
) -> Response {
    err_resp(
        StatusCode::FORBIDDEN,
        "command_auth_disabled_on_server",
        "Server-side subprocess execution via connect/command is disabled. Run organization auth commands locally on your client and submit the resulting token.",
    )
}

pub async fn get_command_attempt(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((id, attempt_id)): Path<(String, String)>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);
    state
        .integrations_runtime
        .prune_evicted(&state.oauth_attempts);

    let Some(meta) = state.integrations_runtime.get_command_meta(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        );
    };
    if meta.user_id != auth.user_id.0 || !integration_id_matches(&meta.integration_id, &id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        );
    }
    let Some(mut status) = state.oauth_attempts.command_attempt_status(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        );
    };

    if status.status == AttemptState::Complete {
        let _guard = meta.finalization_lock.lock().await;
        let existing_id = meta.saved_credential_id.read().clone();
        if let Some(cid) = existing_id {
            status.credential_id = Some(cid);
        } else if let Some(secret) = state.oauth_attempts.command_attempt_output(&attempt_id) {
            let trimmed = secret.trim();
            if !trimmed.is_empty() {
                let key = match derive_credential_key(&state) {
                    Ok(k) => k,
                    Err(e) => return map_telegram_err(e),
                };
                let label = meta
                    .label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if let Some(ref ev) = meta.env_var {
                            format!("{} ({ev})", meta.integration_id)
                        } else {
                            format!("{} (command)", meta.integration_id)
                        }
                    });
                let input = InsertCredentialInput {
                    credential_id: None,
                    user_id: auth.user_id,
                    integration_id: meta.integration_id.clone(),
                    label,
                    method_id: meta.method_id.clone(),
                    value: CredentialValue::Key {
                        api_key: trimmed.to_string(),
                    },
                    metadata: meta.metadata.clone(),
                    activate: meta.activate,
                };
                match insert_credential(&state.db, &key, input) {
                    Ok(summary) => {
                        super::sync_active_integration_to_magpie(
                            &state,
                            auth.user_id,
                            &summary.integration_id,
                        )
                        .await;
                        *meta.saved_credential_id.write() = Some(summary.credential_id.clone());
                        status.credential_id = Some(summary.credential_id);
                    }
                    Err(e) => return map_telegram_err(e),
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "attempt_id": status.attempt_id,
            "attemptID": status.attempt_id,
            "integration_id": status.integration_id,
            "method_id": status.method_id,
            "status": status.status,
            "message": status.message,
            "credential_id": status.credential_id,
            "time": status.time,
        })),
    )
        .into_response()
}

pub async fn cancel_command_attempt(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path((id, attempt_id)): Path<(String, String)>,
) -> Response {
    let now_ms = Utc::now().timestamp_millis();
    state.oauth_attempts.scrub_at(now_ms);

    let Some(meta) = state.integrations_runtime.get_command_meta(&attempt_id) else {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        );
    };
    if meta.user_id != auth.user_id.0 || !integration_id_matches(&meta.integration_id, &id) {
        return err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        );
    }
    match state
        .oauth_attempts
        .cancel_command_attempt(&attempt_id, now_ms)
    {
        Ok(status) => (
            StatusCode::OK,
            Json(json!({
                "attempt_id": status.attempt_id,
                "attemptID": status.attempt_id,
                "integration_id": status.integration_id,
                "method_id": status.method_id,
                "status": status.status,
                "message": status.message,
                "credential_id": status.credential_id,
                "time": status.time,
            })),
        )
            .into_response(),
        Err(AttemptError::NotFound(_)) => err_resp(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "Command attempt not found",
        ),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, "cancel_failed", &e.to_string()),
    }
}
