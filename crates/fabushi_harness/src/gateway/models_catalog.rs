//! Live two-tier dynamic model discovery:
//! 1. **Upstream Provider `/models` APIs**: directly queries Vertex AI (`publishers/google/models`),
//!    Codex (`/backend-api/codex/models`), Gemini (`/v1beta/models`), Anthropic (`/v1/models`),
//!    OpenAI-compatible (`/v1/models`), and Ollama (`/api/tags`) using the active credential.
//! 2. **Live `models.dev` catalog (`https://models.dev/api.json`)**: downloads compressed JSON,
//!    compacts it into a lightweight provider->models map sorted by newest `release_date`, and
//!    persists a small local disk cache (~15 KB, 6h TTL) so newly released models appear
//!    automatically without hardcoding or app updates.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gateway::subscriptions::SubscriptionKind;

pub const MODELS_DEV_API_URL: &str = "https://models.dev/api.json";
pub const MODELS_DEV_CACHE_TTL_MS: i64 = 6 * 60 * 60 * 1_000; // 6 hours

/// Compact cached snapshot of `https://models.dev/api.json` mapping provider IDs to sorted model IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactModelsCatalog {
    #[serde(default)]
    pub fetched_at_ms: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub providers: HashMap<String, Vec<String>>,
}

impl CompactModelsCatalog {
    pub fn is_fresh(&self, now_ms: i64) -> bool {
        self.fetched_at_ms > 0
            && !self.providers.is_empty()
            && now_ms.saturating_sub(self.fetched_at_ms) < MODELS_DEV_CACHE_TTL_MS
    }

    pub fn models_for_subscription(&self, kind: SubscriptionKind) -> Vec<String> {
        let primary_key = models_dev_provider_id_for_subscription(kind);
        let mut out = self.providers.get(primary_key).cloned().unwrap_or_default();
        // For Google Vertex, only include direct Google Gemini publisher models in the primary
        // selector so every clickable model works against `/publishers/google/models/{model}`
        if kind == SubscriptionKind::GoogleVertex {
            let mut gemini_only: Vec<String> = out
                .iter()
                .filter(|m| m.starts_with("gemini-") && !m.contains('/'))
                .cloned()
                .collect();
            if gemini_only.is_empty()
                && let Some(google_models) = self.providers.get("google")
            {
                gemini_only = google_models
                    .iter()
                    .filter(|m| m.starts_with("gemini-") && !m.contains('/'))
                    .cloned()
                    .collect();
            }
            out = gemini_only;
        }
        if kind == SubscriptionKind::FabushiCloud
            && out.is_empty()
            && let Some(oc) = self.providers.get("opencode")
        {
            out = oc.clone();
        }
        out
    }
}

pub fn models_dev_provider_id_for_subscription(kind: SubscriptionKind) -> &'static str {
    match kind {
        SubscriptionKind::GoogleVertex => "google-vertex",
        SubscriptionKind::CodexChatGpt => "openai",
        SubscriptionKind::GeminiCodeAssist => "google",
        SubscriptionKind::ClaudeCode => "anthropic",
        SubscriptionKind::GitHubCopilot => "github-copilot",
        SubscriptionKind::Antigravity => "google",
        SubscriptionKind::GrokSuperGrok => "xai",
        SubscriptionKind::FabushiCloud => "fabushi",
        SubscriptionKind::OpenCodeGo => "opencode",
    }
}

fn is_non_chat_utility_model(id: &str) -> bool {
    let lo = id.to_ascii_lowercase();
    lo.contains("embedding")
        || lo.contains("embed-")
        || lo.starts_with("text-embedding")
        || lo.contains("whisper")
        || lo.contains("tts-")
        || lo.starts_with("tts")
        || lo.contains("dall-e")
        || lo.contains("imagen")
        || lo.contains("veo-")
        || lo.contains("lyria-")
        || lo.contains("gpt-image")
        || lo.contains("imagine-video")
        || lo.contains("imagine-image")
        || lo.ends_with("-image")
        || lo.contains("moderation")
        || lo.contains("transcribe")
        || lo.contains("realtime")
        || lo.contains("audio-preview")
        || lo.contains("babbage")
        || lo.contains("davinci")
        || lo.contains("aqa")
}

/// Parses `https://models.dev/api.json` into a compact provider->models map sorted by newest
/// `release_date` first (up to 32 chat-capable models per provider).
pub fn parse_models_dev_json(raw: &str, now_ms: i64) -> Result<CompactModelsCatalog, String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("Failed to parse models.dev JSON: {e}"))?;
    let Some(obj) = root.as_object() else {
        return Err("models.dev JSON root is not an object".to_string());
    };

    let mut providers = HashMap::new();
    for (prov_id, prov_val) in obj {
        let Some(models_obj) = prov_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let mut entries: Vec<(String, String)> = Vec::new();
        for (model_key, model_val) in models_obj {
            let model_id = model_val
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(model_key.as_str());
            if is_non_chat_utility_model(model_id) {
                continue;
            }
            let release_date = model_val
                .get("release_date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            entries.push((release_date, model_id.to_string()));
        }
        // Sort newest release_date first, then reverse-lexicographical by model ID so newer
        // versions (e.g. gemini-3.8 before gemini-2.5, gpt-6 before gpt-5) surface first.
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        let mut unique = Vec::new();
        for (_, mid) in entries {
            if !unique.contains(&mid) {
                unique.push(mid);
            }
            if unique.len() >= 32 {
                break;
            }
        }
        if !unique.is_empty() {
            providers.insert(prov_id.clone(), unique);
        }
    }

    Ok(CompactModelsCatalog {
        fetched_at_ms: now_ms,
        source: "models.dev".to_string(),
        providers,
    })
}

const MAX_MODELS_DEV_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_UPSTREAM_MODELS_BODY_BYTES: usize = 2 * 1024 * 1024;
const MODELS_BODY_READ_TIMEOUT: Duration = Duration::from_secs(12);

async fn read_response_json_bounded_timed(
    mut resp: reqwest::Response,
    max_bytes: usize,
    timeout: Duration,
    label: &str,
) -> Result<Value, String> {
    let bytes = tokio::time::timeout(
        timeout,
        crate::security::http_client::read_body_bounded(&mut resp, max_bytes),
    )
    .await
    .map_err(|_| {
        format!(
            "{label} response body read timed out after {}ms",
            timeout.as_millis()
        )
    })?
    .map_err(|e| format!("Failed reading {label} response body: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("Failed parsing {label} JSON: {e}"))
}

/// Loads a fresh `CompactModelsCatalog` from disk cache if valid, otherwise fetches live from
/// `https://models.dev/api.json` (using gzip compression) and updates the disk cache atomically.
pub async fn fetch_models_dev_catalog(
    client: &reqwest::Client,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<CompactModelsCatalog, String> {
    let started = std::time::Instant::now();
    let now_ms = Utc::now().timestamp_millis();

    let stale_cache = cache_path.and_then(|p| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|raw| serde_json::from_str::<CompactModelsCatalog>(&raw).ok())
    });

    if !force_refresh
        && let Some(ref cached) = stale_cache
        && cached.is_fresh(now_ms)
    {
        return Ok(cached.clone());
    }

    let fetch_res = tokio::time::timeout(
        Duration::from_secs(25),
        client
            .get(MODELS_DEV_API_URL)
            .header(reqwest::header::USER_AGENT, "fabushi-gateway/1.3")
            .send(),
    )
    .await;

    match fetch_res {
        Ok(Ok(mut resp)) if resp.status().is_success() => {
            let body_bytes = tokio::time::timeout(
                Duration::from_secs(20),
                crate::security::http_client::read_body_bounded(&mut resp, MAX_MODELS_DEV_BODY_BYTES),
            )
            .await
            .map_err(|_| "Timed out reading models.dev response body".to_string())?
            .map_err(|e| format!("Failed reading models.dev body: {e}"))?;
            let body = String::from_utf8(body_bytes)
                .map_err(|e| format!("models.dev body is not valid UTF-8: {e}"))?;
            let catalog = parse_models_dev_json(&body, now_ms)?;
            if let Some(p) = cache_path {
                match serde_json::to_vec(&catalog) {
                    Ok(serialized) => {
                        if let Err(err) = crate::atomic_io::write_file_atomic(p, &serialized, false) {
                            tracing::warn!(
                                path = %p.display(),
                                phase = "models_catalog_cache_write",
                                error_code = "models_cache_write_failed",
                                error = %err,
                                "Failed writing models.dev compact disk cache"
                            );
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            phase = "models_catalog_cache_serialize",
                            error_code = "models_cache_serialize_failed",
                            error = %err,
                            "Failed serializing models.dev compact disk cache"
                        );
                    }
                }
            }
            tracing::info!(
                provider = "models.dev",
                providers_count = catalog.providers.len(),
                phase = "models_catalog_fetch",
                elapsed_ms = started.elapsed().as_millis() as u64,
                "Refreshed live models.dev catalog"
            );
            Ok(catalog)
        }
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            tracing::warn!(
                provider = "models.dev",
                status,
                used_stale_cache = stale_cache.is_some(),
                phase = "models_catalog_fetch",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "models_dev_http_error",
                "models.dev returned non-success HTTP status"
            );
            if let Some(cached) = stale_cache {
                return Ok(cached);
            }
            Err(format!("models.dev returned HTTP {status}"))
        }
        Ok(Err(e)) => {
            let safe_err = crate::engine::p0::bounded_diag_snippet(&e.to_string(), 240);
            tracing::warn!(
                provider = "models.dev",
                used_stale_cache = stale_cache.is_some(),
                phase = "models_catalog_fetch",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "models_dev_network_error",
                error = %safe_err,
                "models.dev fetch failed"
            );
            if let Some(cached) = stale_cache {
                return Ok(cached);
            }
            Err(format!("models.dev request failed: {safe_err}"))
        }
        Err(_) => {
            tracing::warn!(
                provider = "models.dev",
                used_stale_cache = stale_cache.is_some(),
                phase = "models_catalog_fetch",
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = "models_dev_timeout",
                "models.dev request timed out"
            );
            if let Some(cached) = stale_cache {
                return Ok(cached);
            }
            Err("models.dev request timed out".to_string())
        }
    }
}

/// Parses Google Vertex AI / Gemini models list JSON responses:
/// - Vertex AI `{"publisherModels": [{"name": "publishers/google/models/gemini-2.5-pro"}]}`
/// - Gemini API `{"models": [{"name": "models/gemini-2.5-pro"}]}`
pub fn parse_vertex_or_gemini_models_response(val: &Value) -> Vec<String> {
    let arr = val
        .get("publisherModels")
        .and_then(Value::as_array)
        .or_else(|| val.get("models").and_then(Value::as_array));
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let raw_name = item
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .unwrap_or("");
        let clean = raw_name.rsplit('/').next().unwrap_or(raw_name).trim();
        if clean.is_empty() || !clean.starts_with("gemini-") || is_non_chat_utility_model(clean) {
            continue;
        }
        if !out.iter().any(|x| x == clean) {
            out.push(clean.to_string());
        }
    }
    out.sort_by(|a, b| b.cmp(a));
    out
}

/// Parses OpenAI `/v1/models`, Anthropic `/v1/models`, Codex `/backend-api/codex/models`,
/// and Ollama `/api/tags` JSON responses.
pub fn parse_openai_or_codex_models_response(val: &Value) -> Vec<String> {
    let mut out = Vec::new();

    if let Some(data) = val.get("data").and_then(Value::as_array) {
        for item in data {
            if let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim)
                && !id.is_empty()
                && !is_non_chat_utility_model(id)
                && !out.iter().any(|x| x == id)
            {
                out.push(id.to_string());
            }
        }
    }

    if let Some(models) = val.get("models").and_then(Value::as_array) {
        for item in models {
            let hidden = item
                .get("visibility")
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case("hide"));
            if hidden {
                continue;
            }
            let slug = item
                .get("slug")
                .and_then(Value::as_str)
                .or_else(|| item.get("id").and_then(Value::as_str))
                .or_else(|| item.get("name").and_then(Value::as_str))
                .map(str::trim)
                .unwrap_or("");
            if !slug.is_empty()
                && slug != "gpt-reserve"
                && !is_non_chat_utility_model(slug)
                && !out.iter().any(|x| x == slug)
            {
                out.push(slug.to_string());
            }
        }
    }

    out
}

/// Queries the upstream provider's live `/models` endpoint directly using the provided credential.
pub async fn fetch_live_upstream_models(
    client: &reqwest::Client,
    kind: SubscriptionKind,
    base_url: Option<&str>,
    bearer_token: Option<&str>,
    headers: &BTreeMap<String, String>,
    project_id: Option<&str>,
    location: Option<&str>,
) -> Result<Vec<String>, String> {
    let tok = bearer_token.map(str::trim).filter(|s| !s.is_empty());

    match kind {
        SubscriptionKind::GoogleVertex => {
            let Some(bearer) = tok else {
                return Err(
                    "Missing Google Vertex OAuth2 bearer token. Fix: authenticate Google Cloud ADC or pass a valid bearer token".to_string(),
                );
            };
            let loc = location
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("global");
            if loc.len() > 64
                || loc.starts_with('-')
                || loc.ends_with('-')
                || !loc
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(format!(
                    "Invalid Google Vertex `location` (`{loc}`; expected lowercase GCP region like `global`, `us-central1`, or `europe-west4`). Fix: remove dots, slashes, or uppercase characters"
                ));
            }
            let host = if loc == "global" {
                "https://aiplatform.googleapis.com".to_string()
            } else {
                format!("https://{loc}-aiplatform.googleapis.com")
            };
            let url = format!("{host}/v1beta1/publishers/google/models?pageSize=100");
            let mut req = client.get(&url).bearer_auth(bearer);
            if let Some(proj) = project_id
                .or_else(|| headers.get("x-goog-user-project").map(String::as_str))
                .filter(|s| !s.trim().is_empty())
            {
                req = req.header("x-goog-user-project", proj);
            }
            let resp = tokio::time::timeout(Duration::from_secs(12), req.send())
                .await
                .map_err(|_| "Vertex AI models request timed out".to_string())?
                .map_err(|e| format!("Vertex AI models request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Vertex AI models endpoint returned HTTP {}",
                    resp.status()
                ));
            }
            let val = read_response_json_bounded_timed(
                resp,
                MAX_UPSTREAM_MODELS_BODY_BYTES,
                MODELS_BODY_READ_TIMEOUT,
                "Vertex AI models",
            )
            .await?;
            let models = parse_vertex_or_gemini_models_response(&val);
            if models.is_empty() {
                Err("Vertex AI returned no publisher Gemini models".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::CodexChatGpt => {
            let Some(bearer) = tok else {
                return Err(
                    "Missing Codex OAuth bearer token. Fix: authenticate Codex subscription first"
                        .to_string(),
                );
            };
            let base = base_url
                .map(|s| s.trim_end_matches('/'))
                .filter(|s| !s.is_empty())
                .unwrap_or("https://chatgpt.com/backend-api/codex");
            let url = format!("{base}/models?client_version=0.1.0");
            let mut req = client
                .get(&url)
                .bearer_auth(bearer)
                .header(reqwest::header::ACCEPT, "application/json");
            let mut has_originator = false;
            for (k, v) in headers {
                let lo = k.to_ascii_lowercase();
                if lo == "originator" {
                    has_originator = true;
                }
                if !lo.starts_with("x-codex-") && !lo.starts_with("x-adc-") {
                    req = req.header(k.as_str(), v.as_str());
                }
            }
            if !has_originator {
                req = req.header("originator", "codex_cli_rs");
            }
            let resp = tokio::time::timeout(Duration::from_secs(12), req.send())
                .await
                .map_err(|_| "Codex models request timed out".to_string())?
                .map_err(|e| format!("Codex models request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Codex models endpoint returned HTTP {}",
                    resp.status()
                ));
            }
            let val = read_response_json_bounded_timed(
                resp,
                MAX_UPSTREAM_MODELS_BODY_BYTES,
                MODELS_BODY_READ_TIMEOUT,
                "Codex models",
            )
            .await?;
            let models = parse_openai_or_codex_models_response(&val);
            if models.is_empty() {
                Err("Codex returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::ClaudeCode => {
            let Some(bearer) = tok else {
                return Err(
                    "Missing Anthropic token. Fix: configure an Anthropic API key or Claude OAuth token"
                        .to_string(),
                );
            };
            let base = base_url
                .map(|s| s.trim_end_matches('/'))
                .filter(|s| !s.is_empty())
                .unwrap_or("https://api.anthropic.com/v1");
            let url = format!("{base}/models");
            let mut req = client.get(&url).header("anthropic-version", "2023-06-01");
            if bearer.starts_with("sk-ant-") {
                req = req.header("x-api-key", bearer);
            } else {
                req = req.bearer_auth(bearer);
            }
            let resp = tokio::time::timeout(Duration::from_secs(12), req.send())
                .await
                .map_err(|_| "Anthropic models request timed out".to_string())?
                .map_err(|e| format!("Anthropic models request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Anthropic models endpoint returned HTTP {}",
                    resp.status()
                ));
            }
            let val = read_response_json_bounded_timed(
                resp,
                MAX_UPSTREAM_MODELS_BODY_BYTES,
                MODELS_BODY_READ_TIMEOUT,
                "Anthropic models",
            )
            .await?;
            let models = parse_openai_or_codex_models_response(&val);
            if models.is_empty() {
                Err("Anthropic returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::GeminiCodeAssist | SubscriptionKind::Antigravity => {
            let Some(bearer) = tok else {
                return Err(
                    "Missing Google OAuth token. Fix: re-authenticate your Google provider credential"
                        .to_string(),
                );
            };
            let url = "https://generativelanguage.googleapis.com/v1beta/models?pageSize=100";
            let resp = tokio::time::timeout(
                Duration::from_secs(12),
                client.get(url).bearer_auth(bearer).send(),
            )
            .await
            .map_err(|_| "Gemini models request timed out".to_string())?
            .map_err(|e| format!("Gemini models request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Gemini models endpoint returned HTTP {}",
                    resp.status()
                ));
            }
            let val = read_response_json_bounded_timed(
                resp,
                MAX_UPSTREAM_MODELS_BODY_BYTES,
                MODELS_BODY_READ_TIMEOUT,
                "Gemini models",
            )
            .await?;
            let models = parse_vertex_or_gemini_models_response(&val);
            if models.is_empty() {
                Err("Gemini returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
        _ => {
            let base = base_url
                .map(|s| s.trim_end_matches('/'))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "Missing `base_url` for live models fetch. Fix: configure provider `base_url` (e.g. `https://api.openai.com/v1`)"
                        .to_string()
                })?;
            let url = format!("{base}/models");
            let mut req = client.get(&url);
            if let Some(bearer) = tok {
                req = req.bearer_auth(bearer);
            }
            let resp = tokio::time::timeout(Duration::from_secs(12), req.send())
                .await
                .map_err(|_| "Upstream models request timed out".to_string())?
                .map_err(|e| format!("Upstream models request failed: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!(
                    "Upstream models endpoint returned HTTP {}",
                    resp.status()
                ));
            }
            let val = read_response_json_bounded_timed(
                resp,
                MAX_UPSTREAM_MODELS_BODY_BYTES,
                MODELS_BODY_READ_TIMEOUT,
                "Upstream models",
            )
            .await?;
            let models = parse_openai_or_codex_models_response(&val);
            if models.is_empty() {
                Err("Upstream returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
    }
}

/// Merges multiple model sources in priority order (upstream live -> models.dev -> local cache),
/// preserving order and deduplicating.
pub fn merge_discovered_models(sources: &[&[String]]) -> Vec<String> {
    let mut out = Vec::new();
    for src in sources {
        for m in *src {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fetch_live_upstream_models_rejects_invalid_vertex_location_dns_labels() {
        let client = reqwest::Client::new();
        let headers = BTreeMap::new();
        for bad in ["-us-central1", "us-central1-", "evil.com/x", "US-CENTRAL1"] {
            let err = fetch_live_upstream_models(
                &client,
                SubscriptionKind::GoogleVertex,
                None,
                Some("ya29.fake-token"),
                &headers,
                Some("proj-1"),
                Some(bad),
            )
            .await
            .expect_err("invalid Vertex location must fail fast");
            assert!(err.contains("Invalid Google Vertex `location`"), "got: {err}");
        }
    }
}
