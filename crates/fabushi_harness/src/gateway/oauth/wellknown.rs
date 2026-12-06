//! Organizational `/.well-known/opencode` (and `/.well-known/fabushi` fallback)
//! discovery, `{env:VAR}` placeholder substitution, `remote_config` resolution,
//! owner-only `0600` offline disk caching, and `Command`-method integration synthesis.

use crate::gateway::oauth::flows::{ConnectMethod, ConnectMethodKind, IntegrationInfo};
use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub const WELLKNOWN_FETCH_TIMEOUT_SECS: u64 = 15;
pub const WELLKNOWN_OPENCODE_PATH: &str = "/.well-known/opencode";
pub const WELLKNOWN_FABUSHI_PATH: &str = "/.well-known/fabushi";
pub const MAX_WELLKNOWN_BODY_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellKnownAuth {
    pub command: Vec<String>,
    pub env: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellKnownRemoteConfig {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WellKnownManifest {
    pub auth: WellKnownAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_config: Option<WellKnownRemoteConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WellKnownEntry {
    pub origin: String,
    pub manifest: WellKnownManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_config: Option<Value>,
    pub fetched_at_ms: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum WellKnownError {
    #[error("invalid well-known origin URL '{0}': {1}")]
    InvalidOrigin(String, String),
    #[error("well-known manifest fetch failed for '{origin}': {detail}")]
    FetchFailed { origin: String, detail: String },
    #[error("invalid well-known manifest: {0}")]
    InvalidManifest(String),
    #[error("well-known remote_config fetch failed for '{url}': {detail}")]
    RemoteConfigFailed { url: String, detail: String },
    #[error("unsafe well-known URL '{url}': {detail}")]
    UnsafeUrl { url: String, detail: String },
}

/// Normalizes an origin URL down to `scheme://host[:port]` without trailing slash.
///
/// Rejects empty origins, non-`http`/`https` schemes (such as `file://`, `javascript:`,
/// `ftp://`, `data:`), embedded userinfo credentials (`user:pass@host`), and missing hosts.
pub fn normalize_wellknown_origin(raw: &str) -> Result<String, WellKnownError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WellKnownError::InvalidOrigin(
            raw.to_string(),
            "empty origin".to_string(),
        ));
    }
    let has_explicit_scheme = trimmed.contains("://")
        || (!trimmed.starts_with('[')
            && trimmed.find(':').is_some_and(|idx| {
                let before = &trimmed[..idx];
                let after = &trimmed[idx + 1..];
                let scheme_like = !before.is_empty()
                    && before.as_bytes()[0].is_ascii_alphabetic()
                    && before
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
                let port_part = after.split(['/', '?', '#']).next().unwrap_or("");
                let is_port =
                    !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit());
                scheme_like && !is_port
            }));
    let with_scheme = if has_explicit_scheme {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme)
        .map_err(|e| WellKnownError::InvalidOrigin(raw.to_string(), e.to_string()))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(WellKnownError::InvalidOrigin(
                raw.to_string(),
                format!("unsupported scheme '{other}'"),
            ));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WellKnownError::InvalidOrigin(
            raw.to_string(),
            "embedded credentials in origin URL are forbidden".to_string(),
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(WellKnownError::InvalidOrigin(
            raw.to_string(),
            "missing host".to_string(),
        ));
    };
    let origin = match parsed.port() {
        Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
        None => format!("{}://{}", parsed.scheme(), host),
    };
    Ok(origin)
}

/// Substitutes every `{env:VAR_NAME}` token inside a string using `env_lookup`.
pub fn substitute_env_placeholders_str(
    input: &str,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{env:") {
        out.push_str(&rest[..start]);
        let after_prefix = &rest[start + 5..];
        if let Some(end) = after_prefix.find('}') {
            let var_name = after_prefix[..end].trim();
            if var_name.is_empty() {
                out.push_str("{env:}");
            } else if let Some(val) = env_lookup(var_name) {
                out.push_str(&val);
            }
            rest = &after_prefix[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Recursively substitutes `{env:VAR}` placeholders across JSON strings, arrays, and objects.
pub fn substitute_env_placeholders(
    val: &Value,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Value {
    match val {
        Value::String(s) => Value::String(substitute_env_placeholders_str(s, env_lookup)),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|item| substitute_env_placeholders(item, env_lookup))
                .collect(),
        ),
        Value::Object(map) => {
            let mut next = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                next.insert(k.clone(), substitute_env_placeholders(v, env_lookup));
            }
            Value::Object(next)
        }
        other => other.clone(),
    }
}

fn validate_manifest(manifest: &WellKnownManifest) -> Result<(), WellKnownError> {
    if manifest.auth.command.is_empty()
        || manifest
            .auth
            .command
            .first()
            .is_none_or(|c| c.trim().is_empty())
    {
        return Err(WellKnownError::InvalidManifest(
            "manifest.auth.command must contain a non-empty executable".to_string(),
        ));
    }
    if manifest.auth.env.trim().is_empty() {
        return Err(WellKnownError::InvalidManifest(
            "manifest.auth.env must be non-empty".to_string(),
        ));
    }
    Ok(())
}

fn merge_json_configs(base: Option<Value>, overlay: Option<Value>) -> Option<Value> {
    match (base, overlay) {
        (None, None) => None,
        (Some(b), None) => Some(b),
        (None, Some(o)) => Some(o),
        (Some(Value::Object(mut b_map)), Some(Value::Object(o_map))) => {
            for (k, v) in o_map {
                let merged = match b_map.remove(&k) {
                    Some(existing) => {
                        merge_json_configs(Some(existing), Some(v)).unwrap_or(Value::Null)
                    }
                    None => v,
                };
                b_map.insert(k, merged);
            }
            Some(Value::Object(b_map))
        }
        (_, Some(o)) => Some(o),
    }
}

/// Registry caching organizational `/.well-known/opencode` manifests & resolved configs
/// in memory and optionally in an owner-only (`0600`) disk cache directory for offline resilience.
#[derive(Clone, Default)]
pub struct WellKnownRegistry {
    entries: Arc<RwLock<HashMap<String, WellKnownEntry>>>,
    cache_dir: Option<PathBuf>,
}

impl WellKnownRegistry {
    pub fn new(cache_dir: Option<PathBuf>) -> Self {
        Self {
            entries: Arc::new(RwLock::new(HashMap::new())),
            cache_dir,
        }
    }

    pub fn list_entries(&self) -> Vec<WellKnownEntry> {
        self.entries.read().values().cloned().collect()
    }

    pub fn get_cached_entry(&self, origin: &str) -> Option<WellKnownEntry> {
        let normalized = normalize_wellknown_origin(origin).ok()?;
        if let Some(entry) = self.entries.read().get(&normalized) {
            return Some(entry.clone());
        }
        self.read_disk_cache(&normalized)
    }

    pub fn list_integrations(&self) -> Vec<IntegrationInfo> {
        self.entries
            .read()
            .values()
            .map(Self::to_integration_info)
            .collect()
    }

    /// Converts a registered well-known origin entry into a `Command`-method [`IntegrationInfo`].
    pub fn to_integration_info(entry: &WellKnownEntry) -> IntegrationInfo {
        IntegrationInfo {
            id: entry.origin.clone(),
            name: entry
                .origin
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string(),
            description: Some(format!(
                "Organization well-known integration ({})",
                entry.manifest.auth.env
            )),
            popular: false,
            methods: vec![ConnectMethod {
                id: "command".to_string(),
                kind: ConnectMethodKind::Command,
                label: "Authenticate with organization command".to_string(),
                description: Some(format!(
                    "Runs `{}` and binds token to {}",
                    entry.manifest.auth.command.join(" "),
                    entry.manifest.auth.env
                )),
                mode: None,
                paste: false,
                fields: Vec::new(),
                env_vars: vec![entry.manifest.auth.env.clone()],
                command: entry.manifest.auth.command.clone(),
            }],
            connections: Vec::new(),
        }
    }

    fn cache_file_for_origin(&self, normalized_origin: &str) -> Option<PathBuf> {
        let dir = self.cache_dir.as_ref()?;
        let hash = hex::encode(Sha256::digest(normalized_origin.as_bytes()));
        Some(dir.join(format!("wellknown-{}.json", &hash[..24])))
    }

    fn write_disk_cache(&self, entry: &WellKnownEntry) {
        let Some(path) = self.cache_file_for_origin(&entry.origin) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(raw) = serde_json::to_vec_pretty(entry)
            && std::fs::write(&path, raw).is_ok()
        {
            let _ = opencode_core::enforce_owner_only_0600(&path);
        }
    }

    fn read_disk_cache(&self, normalized_origin: &str) -> Option<WellKnownEntry> {
        let path = self.cache_file_for_origin(normalized_origin)?;
        let raw = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str::<WellKnownEntry>(&raw).ok()
    }

    async fn fetch_manifest_live(
        client: &reqwest::Client,
        normalized_origin: &str,
    ) -> Result<WellKnownManifest, WellKnownError> {
        let primary_url = format!("{normalized_origin}{WELLKNOWN_OPENCODE_PATH}");
        let timeout = Duration::from_secs(WELLKNOWN_FETCH_TIMEOUT_SECS);
        let resp = tokio::time::timeout(timeout, client.get(&primary_url).send())
            .await
            .map_err(|_| WellKnownError::FetchFailed {
                origin: normalized_origin.to_string(),
                detail: format!("timed out after {WELLKNOWN_FETCH_TIMEOUT_SECS}s"),
            })?
            .map_err(|e| WellKnownError::FetchFailed {
                origin: normalized_origin.to_string(),
                detail: e.to_string(),
            })?;

        let mut final_resp = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            let fallback_url = format!("{normalized_origin}{WELLKNOWN_FABUSHI_PATH}");
            tokio::time::timeout(timeout, client.get(&fallback_url).send())
                .await
                .map_err(|_| WellKnownError::FetchFailed {
                    origin: normalized_origin.to_string(),
                    detail: format!("fallback timed out after {WELLKNOWN_FETCH_TIMEOUT_SECS}s"),
                })?
                .map_err(|e| WellKnownError::FetchFailed {
                    origin: normalized_origin.to_string(),
                    detail: e.to_string(),
                })?
        } else {
            resp
        };

        if !final_resp.status().is_success() {
            return Err(WellKnownError::FetchFailed {
                origin: normalized_origin.to_string(),
                detail: format!("HTTP {}", final_resp.status()),
            });
        }

        let body_bytes = crate::security::http_client::read_body_bounded(
            &mut final_resp,
            MAX_WELLKNOWN_BODY_BYTES,
        )
        .await
        .map_err(|e| WellKnownError::FetchFailed {
            origin: normalized_origin.to_string(),
            detail: format!("failed reading body: {e}"),
        })?;
        let body = String::from_utf8(body_bytes).map_err(|e| {
            WellKnownError::InvalidManifest(format!("UTF-8 decode error: {e}"))
        })?;
        let manifest: WellKnownManifest = serde_json::from_str(&body)
            .map_err(|e| WellKnownError::InvalidManifest(format!("JSON parse error: {e}")))?;
        validate_manifest(&manifest)?;
        Ok(manifest)
    }

    async fn resolve_config_for_manifest(
        client: &reqwest::Client,
        manifest: &WellKnownManifest,
        env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
        allow_private_remote_config: bool,
    ) -> Result<Option<Value>, WellKnownError> {
        let base_cfg = manifest
            .config
            .as_ref()
            .map(|c| substitute_env_placeholders(c, env_lookup));

        let Some(ref remote) = manifest.remote_config else {
            return Ok(base_cfg);
        };

        let resolved_url = substitute_env_placeholders_str(&remote.url, env_lookup);
        let parsed = Url::parse(resolved_url.trim()).map_err(|e| WellKnownError::UnsafeUrl {
            url: resolved_url.clone(),
            detail: format!("invalid remote_config URL: {e}"),
        })?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(WellKnownError::UnsafeUrl {
                    url: resolved_url,
                    detail: format!("unsupported scheme '{other}' in remote_config.url"),
                });
            }
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(WellKnownError::UnsafeUrl {
                url: resolved_url,
                detail: "embedded credentials in remote_config.url are forbidden".to_string(),
            });
        }

        let timeout = Duration::from_secs(WELLKNOWN_FETCH_TIMEOUT_SECS);
        let remote_bytes: Vec<u8> = if !allow_private_remote_config {
            if parsed.scheme() != "https" {
                return Err(WellKnownError::UnsafeUrl {
                    url: resolved_url,
                    detail: "remote_config.url must use https".to_string(),
                });
            }
            crate::security::policy::SafeHttpPolicy::validate_url_syntax(&resolved_url).map_err(
                |e| WellKnownError::UnsafeUrl {
                    url: resolved_url.clone(),
                    detail: e.to_string(),
                },
            )?;
            let mut header_map = reqwest::header::HeaderMap::new();
            for (k, v) in &remote.headers {
                let resolved_v = substitute_env_placeholders_str(v, env_lookup);
                let name = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
                    WellKnownError::InvalidManifest(format!(
                        "invalid remote_config header name '{k}': {e}"
                    ))
                })?;
                let val = reqwest::header::HeaderValue::from_str(&resolved_v).map_err(|e| {
                    WellKnownError::InvalidManifest(format!(
                        "invalid remote_config header value for '{k}': {e}"
                    ))
                })?;
                header_map.insert(name, val);
            }
            let safe_client = crate::security::http_client::SafeHttpClient::default_pooled()
                .map_err(|e| WellKnownError::RemoteConfigFailed {
                    url: resolved_url.clone(),
                    detail: e.to_string(),
                })?;
            let safe_resp = tokio::time::timeout(
                timeout,
                safe_client.send_once(
                    reqwest::Method::GET,
                    &resolved_url,
                    Some(header_map),
                    None,
                    MAX_WELLKNOWN_BODY_BYTES,
                ),
            )
            .await
            .map_err(|_| WellKnownError::RemoteConfigFailed {
                url: resolved_url.clone(),
                detail: format!("timed out after {WELLKNOWN_FETCH_TIMEOUT_SECS}s"),
            })?
            .map_err(|e| match e {
                crate::security::policy::HttpPolicyError::UrlNotPublic { .. }
                | crate::security::policy::HttpPolicyError::InvalidUrl { .. }
                | crate::security::policy::HttpPolicyError::MissingHostOrPort { .. }
                | crate::security::policy::HttpPolicyError::NonPublicResolvedIp { .. } => {
                    WellKnownError::UnsafeUrl {
                        url: resolved_url.clone(),
                        detail: e.to_string(),
                    }
                }
                other => WellKnownError::RemoteConfigFailed {
                    url: resolved_url.clone(),
                    detail: other.to_string(),
                },
            })?;
            if !safe_resp.status.is_success() {
                return Err(WellKnownError::RemoteConfigFailed {
                    url: resolved_url,
                    detail: format!("HTTP {}", safe_resp.status),
                });
            }
            safe_resp.body
        } else {
            // Even when private/loopback endpoints are permitted, always block cloud link-local IMDS.
            let is_imds = match parsed.host() {
                Some(url::Host::Ipv4(v4)) => v4.is_link_local(),
                Some(url::Host::Ipv6(v6)) => {
                    (v6.segments()[0] & 0xffc0) == 0xfe80
                        || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local())
                }
                Some(url::Host::Domain(d)) => {
                    let norm = d.trim().trim_end_matches('.').to_ascii_lowercase();
                    norm == "metadata" || norm == "metadata.google.internal"
                }
                None => true,
            };
            if is_imds {
                return Err(WellKnownError::UnsafeUrl {
                    url: resolved_url,
                    detail: "link-local / cloud metadata targets are forbidden in remote_config.url"
                        .to_string(),
                });
            }
            let mut req = client.get(&resolved_url);
            for (k, v) in &remote.headers {
                let resolved_v = substitute_env_placeholders_str(v, env_lookup);
                req = req.header(k.as_str(), resolved_v);
            }
            let mut resp = tokio::time::timeout(timeout, req.send())
                .await
                .map_err(|_| WellKnownError::RemoteConfigFailed {
                    url: resolved_url.clone(),
                    detail: format!("timed out after {WELLKNOWN_FETCH_TIMEOUT_SECS}s"),
                })?
                .map_err(|e| WellKnownError::RemoteConfigFailed {
                    url: resolved_url.clone(),
                    detail: e.to_string(),
                })?;
            if !resp.status().is_success() {
                return Err(WellKnownError::RemoteConfigFailed {
                    url: resolved_url,
                    detail: format!("HTTP {}", resp.status()),
                });
            }
            crate::security::http_client::read_body_bounded(&mut resp, MAX_WELLKNOWN_BODY_BYTES)
                .await
                .map_err(|e| WellKnownError::RemoteConfigFailed {
                    url: resolved_url.clone(),
                    detail: format!("failed reading remote_config body: {e}"),
                })?
        };

        let remote_val: Value = serde_json::from_slice(&remote_bytes).map_err(|e| {
            WellKnownError::RemoteConfigFailed {
                url: resolved_url,
                detail: format!("JSON parse error: {e}"),
            }
        })?;
        let substituted_remote = substitute_env_placeholders(&remote_val, env_lookup);
        Ok(merge_json_configs(base_cfg, Some(substituted_remote)))
    }

    /// Fetches, validates, resolves, and registers a well-known origin (strict live fetch,
    /// fail-closed SSRF policy on `remote_config.url`).
    pub async fn register_origin(
        &self,
        client: &reqwest::Client,
        origin: &str,
        env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<WellKnownEntry, WellKnownError> {
        self.register_origin_with_policy(client, origin, env_lookup, false)
            .await
    }

    /// Fetches, validates, resolves, and registers a well-known origin with explicit
    /// `remote_config.url` private-network policy control.
    pub async fn register_origin_with_policy(
        &self,
        client: &reqwest::Client,
        origin: &str,
        env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
        allow_private_remote_config: bool,
    ) -> Result<WellKnownEntry, WellKnownError> {
        let normalized = normalize_wellknown_origin(origin)?;
        let manifest = Self::fetch_manifest_live(client, &normalized).await?;
        let resolved_config = Self::resolve_config_for_manifest(
            client,
            &manifest,
            env_lookup,
            allow_private_remote_config,
        )
        .await?;
        let entry = WellKnownEntry {
            origin: normalized.clone(),
            manifest,
            resolved_config,
            fetched_at_ms: Utc::now().timestamp_millis(),
        };
        self.entries.write().insert(normalized, entry.clone());
        self.write_disk_cache(&entry);
        Ok(entry)
    }

    /// Attempts a live refresh of `origin`, falling back to the cached in-memory or
    /// `0600` disk entry if the remote origin is temporarily unreachable.
    pub async fn load_origin_with_offline_fallback(
        &self,
        client: &reqwest::Client,
        origin: &str,
        env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
    ) -> Result<WellKnownEntry, WellKnownError> {
        self.load_origin_with_offline_fallback_with_policy(client, origin, env_lookup, false)
            .await
    }

    /// Attempts a live refresh of `origin` with explicit `remote_config.url` policy control,
    /// falling back to the cached entry only on transient fetch errors (never on unsafe URLs).
    pub async fn load_origin_with_offline_fallback_with_policy(
        &self,
        client: &reqwest::Client,
        origin: &str,
        env_lookup: &(dyn Fn(&str) -> Option<String> + Sync),
        allow_private_remote_config: bool,
    ) -> Result<WellKnownEntry, WellKnownError> {
        let normalized = normalize_wellknown_origin(origin)?;
        match self
            .register_origin_with_policy(
                client,
                &normalized,
                env_lookup,
                allow_private_remote_config,
            )
            .await
        {
            Ok(entry) => Ok(entry),
            Err(
                live_err @ (WellKnownError::UnsafeUrl { .. }
                | WellKnownError::InvalidManifest(_)
                | WellKnownError::InvalidOrigin(_, _)),
            ) => Err(live_err),
            Err(live_err) => {
                if let Some(cached) = self.get_cached_entry(&normalized) {
                    self.entries.write().insert(normalized, cached.clone());
                    Ok(cached)
                } else {
                    Err(live_err)
                }
            }
        }
    }

    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }
}
