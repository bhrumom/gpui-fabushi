//! Per-method handlers for [`super::runtime::HostBridgeDispatcher`] (`storage.*`, `vault.*`,
//! SSRF-hardened `net.fetch`, `ui.*`, `ai.*`, and `workflow.trigger`).

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use super::installer::InstalledAppRecord;
use super::manifest::{
    AppTrustTier, FABUSHI_HOST_PROTOCOL_V1, HIGH_RISK_CAPABILITIES, default_host_capabilities,
};
use super::package::is_host_allowed_by_policy;
use super::runtime::HostBridgeDispatcher;
use super::runtime_types::*;
use super::sync_store::{StorageNamespace, SyncStoreError};
use crate::security::capability::CapabilityToken;
use crate::security::policy::SafeHttpPolicy;
use crate::tools::catalog::{ToolDefinition, ToolExposureTier, ToolSource};

const APP_VAULT_SERVICE: &str = "com.fabushi.apps";
const MAX_NET_FETCH_RESPONSE_BYTES: usize = 1024 * 1024;

impl HostBridgeDispatcher {

    pub(super) fn handle_get_capabilities(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        cap_token: &CapabilityToken,
    ) -> HostBridgeResponse {
        let host_caps = default_host_capabilities(self.platform);
        let granted: Vec<String> = rec
            .granted_capabilities
            .iter()
            .filter(|c| cap_token.is_toolset_allowed(c))
            .cloned()
            .collect();
        let unsupported: Vec<String> = rec
            .manifest
            .capabilities
            .optional
            .iter()
            .filter(|c| !host_caps.contains(*c))
            .cloned()
            .collect();
        let snapshot = HostCapabilitiesSnapshot {
            protocol: FABUSHI_HOST_PROTOCOL_V1.to_string(),
            host_api_version: self.host_api_version.clone(),
            platform: self.platform,
            offline_mode: self.is_offline_mode(),
            granted_capabilities: granted,
            unsupported_capabilities: unsupported,
            allowed_hosts: rec.manifest.network.allow_hosts.clone(),
            ai_tools_enabled: self.tool_catalog.is_some() && cap_token.is_toolset_allowed("ai.tools"),
            takeover_active: self.takeover_active.load(Ordering::Relaxed),
        };
        HostBridgeResponse::ok(&req.id, serde_json::to_value(snapshot).unwrap_or(Value::Null))
    }

    pub(super) fn handle_get_context(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        cap_token: &CapabilityToken,
    ) -> HostBridgeResponse {
        let identity_allowed = cap_token.is_toolset_allowed("identity.read");
        let theme_allowed = cap_token.is_toolset_allowed("theme.read");
        let payments_allowed = cap_token.is_toolset_allowed("payments");
        let granted_identity_capabilities: Vec<&'static str> = [
            "identity.read",
            "identity.profile",
            "identity.email",
            "identity.phone",
        ]
        .into_iter()
        .filter(|cap| cap_token.is_toolset_allowed(cap))
        .collect();
        HostBridgeResponse::ok(
            &req.id,
            json!({
                "appId": rec.app_id,
                "version": rec.version,
                "platform": self.platform,
                "offlineMode": self.is_offline_mode(),
                "trustTier": rec.trust_tier,
                "identityAuthorized": identity_allowed,
                "themeAuthorized": theme_allowed,
                "paymentsAuthorized": payments_allowed,
                "grantedIdentityCapabilities": granted_identity_capabilities,
                "serverBaseUrl": self.host_server_url(),
            }),
        )
    }

    pub(super) fn handle_storage(
        &self,
        req: &HostBridgeRequest,
        ns: StorageNamespace,
        params: &Value,
    ) -> HostBridgeResponse {
        let op = req.method.rsplit('.').next().unwrap_or("");
        let res = match op {
            "get" => {
                let keys: Vec<String> = match params.get("keys").and_then(|v| v.as_array()) {
                    Some(arr) => arr
                        .iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect(),
                    None => {
                        return HostBridgeResponse::err(
                            &req.id,
                            RPC_ERR_INVALID_PARAMS,
                            "INVALID_PARAMS",
                            "`keys` must be an array of strings",
                            None,
                        );
                    }
                };
                self.storage
                    .get_items(&req.app_id, ns, &keys)
                    .map(|items| json!({ "items": items }))
            }
            "set" => {
                let Some(obj) = params.get("items").and_then(|v| v.as_object()) else {
                    return HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_INVALID_PARAMS,
                        "INVALID_PARAMS",
                        "`items` must be a JSON object of string values",
                        None,
                    );
                };
                let mut map = BTreeMap::new();
                for (k, v) in obj {
                    let Some(s) = v.as_str() else {
                        return HostBridgeResponse::err(
                            &req.id,
                            RPC_ERR_INVALID_PARAMS,
                            "INVALID_PARAMS",
                            format!("value for key `{k}` must be a string"),
                            None,
                        );
                    };
                    map.insert(k.clone(), s.to_string());
                }
                self.storage
                    .set_items(&req.app_id, ns, &map)
                    .map(|rev| json!({ "ok": true, "revision": rev }))
            }
            "remove" => {
                let keys: Vec<String> = match params.get("keys").and_then(|v| v.as_array()) {
                    Some(arr) => arr
                        .iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect(),
                    None => {
                        return HostBridgeResponse::err(
                            &req.id,
                            RPC_ERR_INVALID_PARAMS,
                            "INVALID_PARAMS",
                            "`keys` must be an array of strings",
                            None,
                        );
                    }
                };
                self.storage
                    .remove_items(&req.app_id, ns, &keys)
                    .map(|rev| json!({ "ok": true, "revision": rev }))
            }
            "keys" => self
                .storage
                .list_keys(&req.app_id, ns)
                .map(|keys| json!({ "keys": keys })),
            _ => unreachable!(),
        };
        match res {
            Ok(v) => HostBridgeResponse::ok(&req.id, v),
            Err(SyncStoreError::QuotaExceeded { reason, .. }) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_QUOTA_EXCEEDED,
                "QUOTA_EXCEEDED",
                reason,
                None,
            ),
            Err(SyncStoreError::InvalidKey { reason, .. }) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                reason,
                None,
            ),
            Err(e) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INTERNAL_ERROR,
                "INTERNAL_ERROR",
                e.to_string(),
                None,
            ),
        }
    }

    pub(super) fn handle_vault(&self, req: &HostBridgeRequest, params: &Value) -> HostBridgeResponse {
        let Some(backend) = &self.vault_backend else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_CAPABILITY_UNSUPPORTED,
                "CAPABILITY_UNSUPPORTED",
                "OS keyring vault backend is unavailable (fail-closed)",
                None,
            );
        };
        let Some(key) = params.get("key").and_then(|v| v.as_str()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`key` string is required",
                None,
            );
        };
        let Ok(scoped_account) = scoped_vault_account(&req.app_id, key) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "invalid vault key (must match `[A-Za-z0-9._-]{1,96}`)",
                None,
            );
        };
        match req.method.as_str() {
            "vault.get" => match backend.get_secret(APP_VAULT_SERVICE, &scoped_account) {
                Ok(opt) => HostBridgeResponse::ok(
                    &req.id,
                    json!({ "value": opt.map(|z| z.to_string()) }),
                ),
                Err(e) => HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    e.to_string(),
                    None,
                ),
            },
            "vault.set" => {
                let Some(val) = params.get("value").and_then(|v| v.as_str()) else {
                    return HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_INVALID_PARAMS,
                        "INVALID_PARAMS",
                        "`value` string is required",
                        None,
                    );
                };
                match backend.set_secret(APP_VAULT_SERVICE, &scoped_account, val) {
                    Ok(()) => HostBridgeResponse::ok(&req.id, json!({ "saved": true })),
                    Err(e) => HostBridgeResponse::err(
                        &req.id,
                        RPC_ERR_INTERNAL_ERROR,
                        "INTERNAL_ERROR",
                        e.to_string(),
                        None,
                    ),
                }
            }
            "vault.delete" => match backend.delete_secret(APP_VAULT_SERVICE, &scoped_account) {
                Ok(()) => HostBridgeResponse::ok(&req.id, json!({ "deleted": true })),
                Err(e) => HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_INTERNAL_ERROR,
                    "INTERNAL_ERROR",
                    e.to_string(),
                    None,
                ),
            },
            _ => unreachable!(),
        }
    }

    pub(super) async fn handle_net_fetch(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(raw_url) = params.get("url").and_then(|v| v.as_str()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`url` string is required",
                None,
            );
        };
        let parsed = match SafeHttpPolicy::validate_url_syntax(raw_url) {
            Ok(u) => u,
            Err(err) => {
                return HostBridgeResponse::err(
                    &req.id,
                    RPC_ERR_NETWORK_BLOCKED,
                    "NETWORK_BLOCKED",
                    format!("URL blocked by SSRF/public-network policy: {err}"),
                    None,
                );
            }
        };
        let host = parsed.host_str().unwrap_or("");
        if !is_host_allowed_by_policy(host, &rec.manifest.network) {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                format!(
                    "host `{host}` is not declared in manifest.network.allowHosts for `{}`",
                    rec.app_id
                ),
                None,
            );
        }
        if self.is_offline_mode() {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_OFFLINE_UNAVAILABLE,
                "OFFLINE_UNAVAILABLE",
                "host is currently offline; net.fetch unavailable",
                None,
            );
        }
        let Some(client) = &self.http_client else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INTERNAL_ERROR,
                "INTERNAL_ERROR",
                "SafeHttpClient unavailable",
                None,
            );
        };
        let method_str = params
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let Ok(method) = Method::from_bytes(method_str.as_bytes()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                format!("unsupported HTTP method `{method_str}`"),
                None,
            );
        };
        let hdrs = params
            .get("headers")
            .and_then(|v| v.as_object())
            .map(filter_outbound_fetch_headers)
            .unwrap_or_default();
        let body = params
            .get("body")
            .and_then(|v| v.as_str())
            .map(|s| s.as_bytes().to_vec());
        match client
            .send_once(
                method,
                parsed.as_str(),
                (!hdrs.is_empty()).then_some(hdrs),
                body,
                MAX_NET_FETCH_RESPONSE_BYTES,
            )
            .await
        {
            Ok(resp) => HostBridgeResponse::ok(
                &req.id,
                json!({
                    "status": resp.status.as_u16(),
                    "finalUrl": resp.final_url.as_str(),
                    "body": String::from_utf8_lossy(&resp.body),
                }),
            ),
            Err(err) => HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                err.to_string(),
                None,
            ),
        }
    }

    pub(super) fn handle_ui_action(
        &self,
        req: &HostBridgeRequest,
        cap_token: &CapabilityToken,
        cap: &str,
        params: &Value,
    ) -> HostBridgeResponse {
        if let Some(err) = require_cap(req, cap_token, cap) {
            return err;
        }
        self.record_shell_action(&req.app_id, &req.method, params.clone());
        HostBridgeResponse::ok(&req.id, json!({ "ok": true }))
    }

    pub(super) fn handle_open_external(
        &self,
        req: &HostBridgeRequest,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(url) = params.get("url").and_then(|v| v.as_str()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`url` string is required",
                None,
            );
        };
        if !browser_policy::is_public_http_url(url) {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_NETWORK_BLOCKED,
                "NETWORK_BLOCKED",
                "external URL rejected by browser_policy",
                None,
            );
        }
        if let Some(err) = self.require_high_risk_approval(req, "ui.openExternal", params) {
            return err;
        }
        self.record_shell_action(&req.app_id, "ui.openExternal", params.clone());
        HostBridgeResponse::ok(&req.id, json!({ "opened": true }))
    }

    pub(super) fn handle_ai_register_tools(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(catalog_arc) = &self.tool_catalog else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_CAPABILITY_UNSUPPORTED,
                "CAPABILITY_UNSUPPORTED",
                "FabushiToolCatalog is not attached to this bridge instance",
                None,
            );
        };
        let Some(tools) = params.get("tools").and_then(|v| v.as_array()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`tools` array is required",
                None,
            );
        };
        let mut catalog = catalog_arc.lock();
        let mut registered = Vec::new();
        for item in tools {
            let Some(raw_name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let namespaced = format!("app.{}.{}", rec.slug, raw_name.trim());
            let desc = item
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let schema = item
                .get("inputSchema")
                .cloned()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({ "type": "object" }));
            let requires_approval = item
                .get("requiresApproval")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let _ = catalog.unregister(&namespaced);
            let def = ToolDefinition {
                name: namespaced.clone(),
                short_summary: desc.clone(),
                description: desc,
                parameters_schema: schema,
                tags: vec!["fapp".to_string(), rec.slug.clone(), rec.app_id.clone()],
                tier: ToolExposureTier::Deferred,
                source: ToolSource::Mcp {
                    server_id: format!("fapp:{}", rec.app_id),
                },
                concurrency_safe: !requires_approval,
            };
            if catalog.register(def).is_ok() {
                registered.push(namespaced);
            }
        }
        HostBridgeResponse::ok(&req.id, json!({ "registered": registered }))
    }

    pub(super) fn handle_ai_unregister_tools(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(catalog_arc) = &self.tool_catalog else {
            return HostBridgeResponse::ok(&req.id, json!({ "removed": [] }));
        };
        let names = params
            .get("names")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut catalog = catalog_arc.lock();
        let mut removed = Vec::new();
        for n in names {
            if let Some(raw) = n.as_str() {
                let namespaced = if raw.starts_with(&format!("app.{}.", rec.slug)) {
                    raw.to_string()
                } else {
                    format!("app.{}.{}", rec.slug, raw)
                };
                if catalog.unregister(&namespaced) {
                    removed.push(namespaced);
                }
            }
        }
        HostBridgeResponse::ok(&req.id, json!({ "removed": removed }))
    }

    pub(super) fn handle_workflow_trigger(
        &self,
        req: &HostBridgeRequest,
        rec: &InstalledAppRecord,
        params: &Value,
    ) -> HostBridgeResponse {
        let Some(workflow_id) = params.get("workflowId").and_then(|v| v.as_str()) else {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_INVALID_PARAMS,
                "INVALID_PARAMS",
                "`workflowId` string is required",
                None,
            );
        };
        let declared_in_manifest = rec
            .manifest
            .contributions
            .workflows
            .iter()
            .any(|w| w.id == workflow_id);
        let declared_in_automations = if declared_in_manifest {
            false
        } else {
            super::automation_lifecycle::load_verified_installed_plugin_automations(
                &self.installer,
                &rec.app_id,
            )
            .map(|(_, _, autos)| {
                autos.iter().any(|a| {
                    a.spec.id == workflow_id
                        || super::automation_lifecycle::plugin_scoped_workflow_id(
                            &rec.slug,
                            &a.spec.id,
                        ) == workflow_id
                })
            })
            .unwrap_or(false)
        };
        if !declared_in_manifest && !declared_in_automations {
            return HostBridgeResponse::err(
                &req.id,
                RPC_ERR_PERMISSION_DENIED,
                "PERMISSION_DENIED",
                format!("workflow `{workflow_id}` is not declared in manifest or automations"),
                None,
            );
        }
        if rec.trust_tier != AppTrustTier::Official {
            if let Some(err) = self.require_high_risk_approval(req, "workflow.trigger", params) {
                return err;
            }
        }
        self.record_shell_action(&req.app_id, "workflow.trigger", params.clone());
        HostBridgeResponse::ok(
            &req.id,
            json!({ "workflowId": workflow_id, "queued": true }),
        )
    }

    pub(super) fn require_high_risk_approval(
        &self,
        req: &HostBridgeRequest,
        capability: &str,
        sanitized_params: &Value,
    ) -> Option<HostBridgeResponse> {
        if !HIGH_RISK_CAPABILITIES.contains(&capability) {
            return None;
        }
        let check = self.approvals.check_and_consume(
            &format!("fapp:{}", req.app_id),
            &req.method,
            sanitized_params,
            None,
        );
        if check.is_approved() {
            None
        } else {
            Some(HostBridgeResponse::err(
                &req.id,
                RPC_ERR_APPROVAL_REQUIRED,
                "APPROVAL_REQUIRED",
                format!(
                    "explicit single-use user approval required for high-risk operation `{}`",
                    req.method
                ),
                Some(json!({ "capability": capability, "method": req.method })),
            ))
        }
    }

    pub(super) fn record_shell_action(&self, app_id: &str, method: &str, payload: Value) {
        self.shell_actions.lock().push(HostShellAction {
            app_id: app_id.to_string(),
            method: method.to_string(),
            payload,
        });
    }
}

pub(super) fn require_cap(
    req: &HostBridgeRequest,
    cap_token: &CapabilityToken,
    cap: &str,
) -> Option<HostBridgeResponse> {
    if cap_token.is_toolset_allowed(cap) {
        None
    } else {
        Some(HostBridgeResponse::err(
            &req.id,
            RPC_ERR_PERMISSION_DENIED,
            "PERMISSION_DENIED",
            format!("app `{}` lacks required capability `{cap}`", req.app_id),
            Some(json!({ "requiredCapability": cap })),
        ))
    }
}

fn scoped_vault_account(app_id: &str, key: &str) -> Result<String, ()> {
    if key.is_empty()
        || key.len() > 96
        || key.contains(':')
        || key.contains("..")
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(());
    }
    Ok(format!("app:{app_id}:{key}"))
}

const FORBIDDEN_OUTBOUND_FETCH_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "set-cookie",
    "origin",
    "referer",
    "proxy-authorization",
    "connection",
    "transfer-encoding",
    "content-length",
    "te",
    "upgrade",
    "keep-alive",
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
];

pub(super) fn filter_outbound_fetch_headers(
    map: &serde_json::Map<String, Value>,
) -> HeaderMap {
    let mut hdrs = HeaderMap::new();
    for (k, v) in map {
        let lower = k.trim().to_ascii_lowercase();
        if FORBIDDEN_OUTBOUND_FETCH_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let (Ok(name), Some(val_str)) = (HeaderName::from_bytes(lower.as_bytes()), v.as_str()) {
            if let Ok(val) = HeaderValue::from_str(val_str) {
                hdrs.insert(name, val);
            }
        }
    }
    hdrs
}

