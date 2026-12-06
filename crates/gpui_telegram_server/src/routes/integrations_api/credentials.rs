//! Encrypted multi-account credentials CRUD, atomic active switching,
//! 5s best-effort remote revocation on delete + fallback activation, and
//! OpenCode `auth export` / `auth import` (including legacy `auth.json`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
};
use chrono::Utc;
use fabushi_harness::gateway::oauth::default_revoke_endpoint_for_integration;
use fabushi_harness::gateway::{
    CredentialValue, CredentialsExportPayload, RevokeReport, RevokeRequest,
    parse_legacy_opencode_auth_json, revoke_provider_credential,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::routes::{err_resp, map_telegram_err};
use crate::server::{AppState, AuthBearer};

use super::validate_and_build_ssrf_http_client;
use super::store::{
    ImportCredentialItem, InsertCredentialInput, UpdateCredentialInput,
    activate_credential as db_activate_credential, delete_credential as db_delete_credential,
    derive_credential_key, export_user_credentials, get_credential_decrypted,
    get_credential_summary, import_credentials_batch, insert_credential, list_credentials,
    update_credential,
};

#[derive(Debug, Default, Deserialize)]
pub struct ListCredentialsQuery {
    #[serde(default, alias = "integrationID")]
    pub integration_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCredentialRequest {
    #[serde(alias = "integrationID")]
    pub integration_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, alias = "methodID")]
    pub method_id: Option<String>,
    pub value: CredentialValue,
    #[serde(default)]
    pub metadata: BTreeMap<String, Value>,
    #[serde(default)]
    pub activate: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchCredentialRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub metadata: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub value: Option<CredentialValue>,
    #[serde(default)]
    pub activate: Option<bool>,
}

const CREDENTIAL_METADATA_SSRF_KEYS: &[&str] = &[
    "baseUrl",
    "base_url",
    "endpoint",
    "server",
    "url",
    "apiUrl",
    "api_url",
    "tokenUrl",
    "token_url",
    "issuer",
    "origin",
    "chatUrl",
    "chat_url",
];

const EXTERNAL_SETTINGS_URL_KEYS: &[&str] = &[
    "baseUrl",
    "base_url",
    "endpoint",
    "instanceUrl",
    "enterpriseUrl",
    "server",
    "url",
    "apiUrl",
    "api_url",
    "tokenUrl",
    "token_url",
    "issuer",
    "origin",
    "chatUrl",
    "chat_url",
];

fn validate_credential_value(value: &CredentialValue) -> Result<(), &'static str> {
    match value {
        CredentialValue::Key { api_key } => {
            if api_key.trim().is_empty() {
                return Err("api_key cannot be empty");
            }
        }
        CredentialValue::OAuth { access_token, .. } => {
            if access_token.trim().is_empty() {
                return Err("OAuth access_token cannot be empty");
            }
        }
        CredentialValue::External { method_id, .. } => {
            if method_id.trim().is_empty() {
                return Err("external method_id cannot be empty");
            }
        }
    }
    Ok(())
}

fn has_explicit_endpoint_url(
    metadata: &BTreeMap<String, Value>,
    value: &CredentialValue,
) -> bool {
    const KEYS: &[&str] = &["baseUrl", "base_url", "endpoint", "instanceUrl", "server"];
    let in_meta = KEYS.iter().any(|k| {
        metadata
            .get(*k)
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    });
    if in_meta {
        return true;
    }
    if let CredentialValue::External { settings, .. } = value {
        return KEYS.iter().any(|k| {
            settings
                .get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
        });
    }
    false
}

/// Validates ALL URL fields in credential `metadata`, `CredentialValue::External { settings }`,
/// well-known origin `integration_id`, AND rejects loopback-default integrations (`ollama`,
/// `lmstudio`, `vllm`, etc.) when `!state.config.ssrf_allow_private_nets` and no valid external
/// endpoint URL is supplied.
pub(crate) async fn validate_credential_outbound_policy(
    state: &AppState,
    integration_id: &str,
    metadata: &BTreeMap<String, Value>,
    value: &CredentialValue,
) -> Result<(), Response> {
    let allow_private = state.config.ssrf_allow_private_nets;

    // Preserve `unsafe_upstream_url` error code for instanceUrl/enterpriseUrl while enforcing
    // full DNS + SSRF outbound URL validation.
    for key in ["instanceUrl", "enterpriseUrl"] {
        if let Some(raw) = metadata
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(reason) = super::validate_safe_upstream_url(raw, allow_private) {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "unsafe_upstream_url",
                    &format!("metadata.{key}: {reason}"),
                ));
            }
            if let Err(reason) =
                crate::security::ssrf::validate_outbound_url(raw, allow_private).await
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "unsafe_upstream_url",
                    &format!("metadata.{key}: {reason}"),
                ));
            }
        }
    }

    for key in CREDENTIAL_METADATA_SSRF_KEYS {
        if let Some(raw) = metadata
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(reason) = super::validate_safe_upstream_url(raw, allow_private) {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "ssrf_blocked",
                    &format!("metadata.{key}: {reason}"),
                ));
            }
            if let Err(reason) =
                crate::security::ssrf::validate_outbound_url(raw, allow_private).await
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "ssrf_blocked",
                    &format!("metadata.{key}: {reason}"),
                ));
            }
        }
    }

    if let CredentialValue::External { settings, .. } = value {
        for key in EXTERNAL_SETTINGS_URL_KEYS {
            if let Some(raw) = settings
                .get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Err(reason) = super::validate_safe_upstream_url(raw, allow_private) {
                    return Err(err_resp(
                        StatusCode::BAD_REQUEST,
                        "ssrf_blocked",
                        &format!("value.settings.{key}: {reason}"),
                    ));
                }
                if let Err(reason) =
                    crate::security::ssrf::validate_outbound_url(raw, allow_private).await
                {
                    return Err(err_resp(
                        StatusCode::BAD_REQUEST,
                        "ssrf_blocked",
                        &format!("value.settings.{key}: {reason}"),
                    ));
                }
            }
        }
    }

    let trimmed_id = integration_id.trim();
    if trimmed_id.starts_with("http://") || trimmed_id.starts_with("https://") {
        if let Err(reason) = super::validate_safe_upstream_url(trimmed_id, allow_private) {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "ssrf_blocked",
                &format!("integration_id: {reason}"),
            ));
        }
        if let Err(reason) =
            crate::security::ssrf::validate_outbound_url(trimmed_id, allow_private).await
        {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "ssrf_blocked",
                &format!("integration_id: {reason}"),
            ));
        }
    }

    if !has_explicit_endpoint_url(metadata, value) {
        if let Some(default_url) =
            crate::routes::magpie_api::resolved_integration_default_base_url(trimmed_id)
        {
            if let Err(reason) =
                crate::security::ssrf::validate_url_syntax(&default_url, allow_private)
            {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    "ssrf_blocked",
                    &format!(
                        "Integration '{trimmed_id}' defaults to blocked endpoint '{default_url}' ({reason}); supply a valid external HTTPS baseUrl"
                    ),
                ));
            }
        }
    }

    Ok(())
}

pub async fn list_credentials_handler(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListCredentialsQuery>,
) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    match list_credentials(
        &state.db,
        &key,
        auth.user_id,
        query.integration_id.as_deref(),
    ) {
        Ok(credentials) => {
            let total = credentials.len();
            (
                StatusCode::OK,
                Json(json!({ "credentials": credentials, "total": total, })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}

pub async fn get_credential(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    match get_credential_summary(&state.db, &key, auth.user_id, &id) {
        Ok(Some(summary)) => (StatusCode::OK, Json(summary)).into_response(),
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "credential_not_found",
            "Credential not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn create_credential(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateCredentialRequest>,
) -> Response {
    let integration_id = req.integration_id.trim();
    if integration_id.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_integration_id",
            "integration_id cannot be empty",
        );
    }
    if let Err(msg) = validate_credential_value(&req.value) {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_credential_value", msg);
    }
    if let Err(resp) =
        validate_credential_outbound_policy(&state, integration_id, &req.metadata, &req.value).await
    {
        return resp;
    }
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let method_id = req
        .method_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| req.value.kind_str().to_string());
    let label = req
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{integration_id} ({method_id})"));

    let input = InsertCredentialInput {
        credential_id: None,
        user_id: auth.user_id,
        integration_id: integration_id.to_string(),
        label,
        method_id,
        value: req.value,
        metadata: req.metadata,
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

pub async fn patch_credential(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<PatchCredentialRequest>,
) -> Response {
    if let Some(ref val) = req.value
        && let Err(msg) = validate_credential_value(val)
    {
        return err_resp(StatusCode::BAD_REQUEST, "invalid_credential_value", msg);
    }
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let existing = match get_credential_decrypted(&state.db, &key, auth.user_id, &id) {
        Ok(Some(cred)) => cred,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "credential_not_found",
                "Credential not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    let effective_meta = req.metadata.as_ref().unwrap_or(&existing.summary.metadata);
    let effective_val = req.value.as_ref().unwrap_or(&existing.value);
    if let Err(resp) = validate_credential_outbound_policy(
        &state,
        &existing.summary.integration_id,
        effective_meta,
        effective_val,
    )
    .await
    {
        return resp;
    }
    let input = UpdateCredentialInput {
        label: req.label,
        metadata: req.metadata,
        value: req.value,
        activate: req.activate,
    };
    match update_credential(&state.db, &key, auth.user_id, &id, input) {
        Ok(Some(summary)) => {
            super::sync_active_integration_to_magpie(&state, auth.user_id, &summary.integration_id)
                .await;
            (StatusCode::OK, Json(summary)).into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "credential_not_found",
            "Credential not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn delete_credential(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let existing = match get_credential_decrypted(&state.db, &key, auth.user_id, &id) {
        Ok(Some(cred)) => cred,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "credential_not_found",
                "Credential not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };

    // Best-effort 5s remote provider revocation BEFORE deleting from local storage.
    let revoke_report = match &existing.value {
        CredentialValue::OAuth {
            access_token,
            refresh_token,
            client_id,
            ..
        } => {
            let (token, hint) = match refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(rt) => (rt.to_string(), Some("refresh_token".to_string())),
                None => (access_token.clone(), Some("access_token".to_string())),
            };
            let instance_url = existing
                .summary
                .metadata
                .get("instanceUrl")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let endpoint_override = state
                .integrations_runtime
                .revoke_override_for(&existing.summary.integration_id);
            let concrete_revoke_url = endpoint_override.clone().or_else(|| {
                default_revoke_endpoint_for_integration(
                    &existing.summary.integration_id,
                    instance_url.as_deref(),
                )
            });
            if let Some(ref revoke_url) = concrete_revoke_url {
                match validate_and_build_ssrf_http_client(
                    revoke_url,
                    state.config.ssrf_allow_private_nets,
                    Duration::from_secs(3),
                    Duration::from_secs(5),
                )
                .await
                {
                    Ok((_, http)) => {
                        let req = RevokeRequest {
                            integration_id: existing.summary.integration_id.clone(),
                            token,
                            token_type_hint: hint,
                            client_id: client_id.clone(),
                            instance_url,
                            endpoint_override,
                        };
                        Some(revoke_provider_credential(&http, &req).await)
                    }
                    Err(reason) => Some(RevokeReport {
                        integration_id: existing.summary.integration_id.clone(),
                        endpoint: None,
                        attempted: false,
                        succeeded: false,
                        http_status: None,
                        warning: Some(format!("remote revoke blocked by SSRF policy: {reason}")),
                    }),
                }
            } else {
                None
            }
        }
        _ => None,
    };

    match db_delete_credential(&state.db, auth.user_id, &id) {
        Ok(Some(outcome)) => {
            super::sync_active_integration_to_magpie(&state, auth.user_id, &outcome.integration_id)
                .await;
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "deleted_credential_id": outcome.deleted_credential_id,
                    "integration_id": outcome.integration_id,
                    "was_active": outcome.was_active,
                    "fallback_active_credential_id": outcome.fallback_active_credential_id,
                    "revoke": revoke_report,
                })),
            )
                .into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "credential_not_found",
            "Credential not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn activate_credential(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let existing = match get_credential_decrypted(&state.db, &key, auth.user_id, &id) {
        Ok(Some(cred)) => cred,
        Ok(None) => {
            return err_resp(
                StatusCode::NOT_FOUND,
                "credential_not_found",
                "Credential not found",
            );
        }
        Err(e) => return map_telegram_err(e),
    };
    if let Err(resp) = validate_credential_outbound_policy(
        &state,
        &existing.summary.integration_id,
        &existing.summary.metadata,
        &existing.value,
    )
    .await
    {
        return resp;
    }
    match db_activate_credential(&state.db, &key, auth.user_id, &id) {
        Ok(Some(summary)) => {
            super::sync_active_integration_to_magpie(&state, auth.user_id, &summary.integration_id)
                .await;
            (StatusCode::OK, Json(summary)).into_response()
        }
        Ok(None) => err_resp(
            StatusCode::NOT_FOUND,
            "credential_not_found",
            "Credential not found",
        ),
        Err(e) => map_telegram_err(e),
    }
}

pub async fn export_credentials(auth: AuthBearer, State(state): State<Arc<AppState>>) -> Response {
    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    let records = match export_user_credentials(&state.db, &key, auth.user_id) {
        Ok(r) => r,
        Err(e) => return map_telegram_err(e),
    };
    let payload = CredentialsExportPayload {
        version: 1,
        exported_at_ms: Utc::now().timestamp_millis(),
        credentials: records,
    };
    let mut resp = (StatusCode::OK, Json(payload)).into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

pub async fn import_credentials(
    auth: AuthBearer,
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if body.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "empty_body",
            "Import JSON payload cannot be empty",
        );
    }
    let root: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("Malformed import JSON: {e}"),
            );
        }
    };
    let Some(obj) = root.as_object() else {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "invalid_import_payload",
            "Expected OpenCode CredentialsExportPayload or legacy auth.json object",
        );
    };

    let (format, items): (&'static str, Vec<ImportCredentialItem>) =
        if obj.get("credentials").is_some_and(Value::is_array) {
            let export: CredentialsExportPayload = match serde_json::from_value(root) {
                Ok(p) => p,
                Err(e) => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_export_payload",
                        &format!("Invalid OpenCode export payload: {e}"),
                    );
                }
            };
            let mapped = export
                .credentials
                .into_iter()
                .map(|r| ImportCredentialItem {
                    credential_id: Some(r.credential_id),
                    integration_id: r.integration_id,
                    label: r.label,
                    method_id: r.method_id,
                    active: r.active,
                    value: r.value,
                    metadata: r.metadata,
                    created_at_ms: Some(r.created_at_ms),
                    updated_at_ms: Some(r.updated_at_ms),
                })
                .collect();
            ("opencode_export", mapped)
        } else {
            let raw_str = match std::str::from_utf8(&body) {
                Ok(s) => s,
                Err(_) => {
                    return err_resp(
                        StatusCode::BAD_REQUEST,
                        "invalid_utf8",
                        "Import payload must be valid UTF-8 JSON",
                    );
                }
            };
            let legacy = match parse_legacy_opencode_auth_json(raw_str) {
                Ok(list) => list,
                Err(e) => {
                    return err_resp(StatusCode::BAD_REQUEST, "invalid_legacy_auth_json", &e);
                }
            };
            let mapped = legacy
                .into_iter()
                .map(|r| ImportCredentialItem {
                    credential_id: None,
                    integration_id: r.integration_id,
                    label: r.label,
                    method_id: r.method_id,
                    active: false,
                    value: r.value,
                    metadata: r.metadata,
                    created_at_ms: None,
                    updated_at_ms: None,
                })
                .collect();
            ("legacy_auth_json", mapped)
        };

    for item in &items {
        if let Err(msg) = validate_credential_value(&item.value) {
            return err_resp(StatusCode::BAD_REQUEST, "invalid_credential_value", msg);
        }
        if let Err(resp) = validate_credential_outbound_policy(
            &state,
            &item.integration_id,
            &item.metadata,
            &item.value,
        )
        .await
        {
            return resp;
        }
    }

    let key = match derive_credential_key(&state) {
        Ok(k) => k,
        Err(e) => return map_telegram_err(e),
    };
    match import_credentials_batch(&state.db, &key, auth.user_id, items) {
        Ok(outcome) => {
            let mut synced_integrations = std::collections::BTreeSet::new();
            for cred in &outcome.imported {
                if synced_integrations.insert(cred.integration_id.clone()) {
                    super::sync_active_integration_to_magpie(
                        &state,
                        auth.user_id,
                        &cred.integration_id,
                    )
                    .await;
                }
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "format": format,
                    "imported_count": outcome.imported_count,
                    "skipped_count": outcome.skipped_count,
                    "imported_ids": outcome.imported_ids,
                    "skipped_ids": outcome.skipped_ids,
                    "credentials": outcome.imported,
                })),
            )
                .into_response()
        }
        Err(e) => map_telegram_err(e),
    }
}
