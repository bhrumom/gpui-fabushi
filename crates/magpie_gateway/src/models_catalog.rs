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

use crate::subscriptions::SubscriptionKind;

pub const MODELS_DEV_API_URL: &str = "https://models.dev/api.json";
pub const MODELS_DEV_V2_API_URL: &str = "https://models.dev/experimental/v2.0/api.json";
pub const MODELS_DEV_CACHE_TTL_MS: i64 = 6 * 60 * 60 * 1_000; // 6 hours
pub const OPENAI_CHATGPT_ALLOWLIST_KEY: &str = "openai-chatgpt";
pub const OPENAI_CODEX_ALLOWLIST_KEY: &str = "openai-codex";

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

/// Loads a fresh `CompactModelsCatalog` from disk cache if valid, otherwise fetches live from
/// `https://models.dev/api.json` (using gzip compression) and updates the disk cache.
pub async fn fetch_models_dev_catalog(
    client: &reqwest::Client,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<CompactModelsCatalog, String> {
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
        Ok(Ok(resp)) if resp.status().is_success() => {
            let body = resp
                .text()
                .await
                .map_err(|e| format!("Failed reading models.dev body: {e}"))?;
            let catalog = parse_models_dev_json(&body, now_ms)?;
            if let Some(p) = cache_path {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(serialized) = serde_json::to_string(&catalog) {
                    let _ = std::fs::write(p, serialized);
                }
            }
            Ok(catalog)
        }
        Ok(Ok(resp)) => {
            if let Some(cached) = stale_cache {
                return Ok(cached);
            }
            Err(format!("models.dev returned HTTP {}", resp.status()))
        }
        Ok(Err(e)) => {
            if let Some(cached) = stale_cache {
                return Ok(cached);
            }
            Err(format!("models.dev request failed: {e}"))
        }
        Err(_) => {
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
        let clean = raw_name
            .rsplit('/')
            .next()
            .unwrap_or(raw_name)
            .trim();
        if clean.is_empty()
            || !clean.starts_with("gemini-")
            || is_non_chat_utility_model(clean)
        {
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
                return Err("Missing Google Vertex OAuth2 bearer token".to_string());
            };
            let loc = location.unwrap_or("global");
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
                return Err(format!("Vertex AI models endpoint returned HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Failed parsing Vertex AI models JSON: {e}"))?;
            let models = parse_vertex_or_gemini_models_response(&val);
            if models.is_empty() {
                Err("Vertex AI returned no publisher Gemini models".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::CodexChatGpt => {
            let Some(bearer) = tok else {
                return Err("Missing Codex OAuth bearer token".to_string());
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
                return Err(format!("Codex models endpoint returned HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Failed parsing Codex models JSON: {e}"))?;
            let models = parse_openai_or_codex_models_response(&val);
            if models.is_empty() {
                Err("Codex returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::ClaudeCode => {
            let Some(bearer) = tok else {
                return Err("Missing Anthropic token".to_string());
            };
            let base = base_url
                .map(|s| s.trim_end_matches('/'))
                .filter(|s| !s.is_empty())
                .unwrap_or("https://api.anthropic.com/v1");
            let url = format!("{base}/models");
            let mut req = client
                .get(&url)
                .header("anthropic-version", "2023-06-01");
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
                return Err(format!("Anthropic models endpoint returned HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Failed parsing Anthropic models JSON: {e}"))?;
            let models = parse_openai_or_codex_models_response(&val);
            if models.is_empty() {
                Err("Anthropic returned empty models list".to_string())
            } else {
                Ok(models)
            }
        }
        SubscriptionKind::GeminiCodeAssist | SubscriptionKind::Antigravity => {
            let Some(bearer) = tok else {
                return Err("Missing Google OAuth token".to_string());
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
                return Err(format!("Gemini models endpoint returned HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Failed parsing Gemini models JSON: {e}"))?;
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
                .ok_or_else(|| "Missing base_url for live models fetch".to_string())?;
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
                return Err(format!("Upstream models endpoint returned HTTP {}", resp.status()));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| format!("Failed parsing upstream models JSON: {e}"))?;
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

// --- models.dev v2 Structured Catalog (with v1 fallback & bundled offline snapshot) ---

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCacheCostV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_5m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_1h: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCostOverrideV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_over: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCostV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<ModelCacheCostV2>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<ModelCostOverrideV2>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub multipliers: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelLimitV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelReasoningCapabilityV2 {
    #[serde(default)]
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilitiesV2 {
    #[serde(default)]
    pub attachment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ModelReasoningCapabilityV2>,
    #[serde(default)]
    pub temperature: bool,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub structured_output: bool,
    #[serde(default)]
    pub interleaved: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub service_tiers: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelModalitiesV2 {
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub output: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelApiRouteV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevModelV2 {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(default)]
    pub open_weights: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCostV2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<ModelLimitV2>,
    #[serde(default)]
    pub capabilities: ModelCapabilitiesV2,
    #[serde(default)]
    pub modalities: ModelModalitiesV2,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<ModelApiRouteV2>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevProviderV2 {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub npm: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelsDevModelV2>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelsDevV2Catalog {
    #[serde(default)]
    pub fetched_at_ms: i64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub schema_version: String,
    #[serde(default)]
    pub providers: BTreeMap<String, ModelsDevProviderV2>,
    #[serde(default)]
    pub subscription_allowlists: BTreeMap<String, Vec<String>>,
}

pub fn default_openai_chatgpt_allowlist() -> &'static [&'static str] {
    &[
        "gpt-5.4",
        "gpt-5.4-codex",
        "gpt-5.3-codex",
        "gpt-5.2",
        "gpt-5.2-codex",
        "gpt-5.1-codex",
        "gpt-5.1-codex-mini",
        "gpt-5",
        "gpt-5-mini",
        "gpt-4.1",
        "gpt-4o",
        "o3",
        "o4-mini",
    ]
}

pub fn default_openai_codex_allowlist() -> &'static [&'static str] {
    &[
        "gpt-6.2-sol",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-5.4-codex",
        "gpt-5.3-codex",
        "gpt-5.2-codex",
        "gpt-5.1-codex",
        "gpt-5.1-codex-mini",
        "codex-mini-latest",
        "gpt-4o",
        "o3-mini",
    ]
}

impl ModelsDevV2Catalog {
    pub fn is_fresh(&self, now_ms: i64) -> bool {
        self.fetched_at_ms > 0
            && !self.providers.is_empty()
            && now_ms.saturating_sub(self.fetched_at_ms) < MODELS_DEV_CACHE_TTL_MS
    }

    pub fn to_compact_catalog(&self) -> CompactModelsCatalog {
        let mut providers = HashMap::new();
        for (prov_id, prov) in &self.providers {
            let mut entries: Vec<(String, String)> = prov
                .models
                .values()
                .filter(|m| !is_non_chat_utility_model(&m.id))
                .map(|m| (m.release_date.clone().unwrap_or_default(), m.id.clone()))
                .collect();
            entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let mut unique = Vec::new();
            for (_, id) in entries {
                if !unique.contains(&id) {
                    unique.push(id);
                }
                if unique.len() >= 32 {
                    break;
                }
            }
            if !unique.is_empty() {
                providers.insert(prov_id.clone(), unique);
            }
        }
        CompactModelsCatalog {
            fetched_at_ms: self.fetched_at_ms,
            source: self.source.clone(),
            providers,
        }
    }

    pub fn allowlist(&self, key: &str) -> Vec<String> {
        if let Some(list) = self.subscription_allowlists.get(key)
            && !list.is_empty()
        {
            return list.clone();
        }
        match key {
            OPENAI_CHATGPT_ALLOWLIST_KEY => default_openai_chatgpt_allowlist()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            OPENAI_CODEX_ALLOWLIST_KEY => default_openai_codex_allowlist()
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            _ => Vec::new(),
        }
    }
}

fn default_subscription_allowlists_map() -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    map.insert(
        OPENAI_CHATGPT_ALLOWLIST_KEY.to_string(),
        default_openai_chatgpt_allowlist()
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    );
    map.insert(
        OPENAI_CODEX_ALLOWLIST_KEY.to_string(),
        default_openai_codex_allowlist()
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    );
    map
}

fn json_str_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn parse_cost_v2(val: &Value) -> Option<ModelCostV2> {
    let obj = val.as_object()?;
    let input = obj.get("input").and_then(Value::as_f64);
    let output = obj.get("output").and_then(Value::as_f64);
    let reasoning = obj.get("reasoning").and_then(Value::as_f64);

    let cache = if let Some(cache_obj) = obj.get("cache").and_then(Value::as_object) {
        Some(ModelCacheCostV2 {
            read: cache_obj.get("read").and_then(Value::as_f64),
            write: cache_obj.get("write").and_then(Value::as_f64),
            write_5m: cache_obj
                .get("write_5m")
                .or_else(|| cache_obj.get("write5m"))
                .and_then(Value::as_f64),
            write_1h: cache_obj
                .get("write_1h")
                .or_else(|| cache_obj.get("write1h"))
                .and_then(Value::as_f64),
        })
    } else {
        // v1 fallback: flat cache_read / cache_write fields
        let read = obj.get("cache_read").and_then(Value::as_f64);
        let write = obj.get("cache_write").and_then(Value::as_f64);
        if read.is_some() || write.is_some() {
            Some(ModelCacheCostV2 {
                read,
                write,
                write_5m: None,
                write_1h: None,
            })
        } else {
            None
        }
    };

    let overrides = obj
        .get("overrides")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let o = item.as_object()?;
                    Some(ModelCostOverrideV2 {
                        context_over: o
                            .get("context_over")
                            .or_else(|| o.get("context"))
                            .and_then(Value::as_u64),
                        tier: o.get("tier").and_then(Value::as_str).map(ToOwned::to_owned),
                        input: o.get("input").and_then(Value::as_f64),
                        output: o.get("output").and_then(Value::as_f64),
                        cache_read: o.get("cache_read").and_then(Value::as_f64),
                        cache_write: o.get("cache_write").and_then(Value::as_f64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut multipliers = BTreeMap::new();
    if let Some(m_obj) = obj.get("multipliers").and_then(Value::as_object) {
        for (k, v) in m_obj {
            if let Some(f) = v.as_f64() {
                multipliers.insert(k.clone(), f);
            }
        }
    }

    Some(ModelCostV2 {
        input,
        output,
        reasoning,
        cache,
        overrides,
        multipliers,
    })
}

fn parse_reasoning_capability(val: Option<&Value>) -> Option<ModelReasoningCapabilityV2> {
    match val? {
        Value::Bool(b) => Some(ModelReasoningCapabilityV2 {
            supported: *b,
            default_effort: None,
            efforts: Vec::new(),
            budget_tokens: None,
        }),
        Value::Object(map) => Some(ModelReasoningCapabilityV2 {
            supported: map
                .get("supported")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            default_effort: map
                .get("default")
                .or_else(|| map.get("default_effort"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            efforts: json_str_vec(map.get("efforts").or_else(|| map.get("levels"))),
            budget_tokens: map.get("budget_tokens").and_then(Value::as_u64),
        }),
        _ => None,
    }
}

fn parse_model_v2(model_key: &str, model_val: &Value) -> ModelsDevModelV2 {
    let id = model_val
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_key)
        .to_string();
    let name = model_val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(&id)
        .to_string();
    let cost = model_val.get("cost").and_then(parse_cost_v2);
    let limit = model_val.get("limit").and_then(Value::as_object).map(|l| {
        ModelLimitV2 {
            context: l.get("context").and_then(Value::as_u64),
            input: l.get("input").and_then(Value::as_u64),
            output: l.get("output").and_then(Value::as_u64),
        }
    });

    let caps_obj = model_val.get("capabilities").and_then(Value::as_object);
    let reasoning = parse_reasoning_capability(
        caps_obj
            .and_then(|c| c.get("reasoning"))
            .or_else(|| model_val.get("reasoning")),
    );
    let capabilities = ModelCapabilitiesV2 {
        attachment: caps_obj
            .and_then(|c| c.get("attachment"))
            .or_else(|| model_val.get("attachment"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        reasoning,
        temperature: caps_obj
            .and_then(|c| c.get("temperature"))
            .or_else(|| model_val.get("temperature"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        tool_call: caps_obj
            .and_then(|c| c.get("tool_call").or_else(|| c.get("tools")))
            .or_else(|| model_val.get("tool_call"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        structured_output: caps_obj
            .and_then(|c| c.get("structured_output"))
            .or_else(|| model_val.get("structured_output"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        interleaved: caps_obj
            .and_then(|c| c.get("interleaved"))
            .or_else(|| model_val.get("interleaved"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        service_tiers: json_str_vec(
            caps_obj
                .and_then(|c| c.get("service_tier").or_else(|| c.get("service_tiers")))
                .or_else(|| model_val.get("service_tiers")),
        ),
    };

    let modalities = model_val
        .get("modalities")
        .and_then(Value::as_object)
        .map(|m| ModelModalitiesV2 {
            input: json_str_vec(m.get("input")),
            output: json_str_vec(m.get("output")),
        })
        .unwrap_or_else(|| ModelModalitiesV2 {
            input: vec!["text".to_string()],
            output: vec!["text".to_string()],
        });

    let api = model_val.get("api").and_then(|a| match a {
        Value::String(url) => Some(ModelApiRouteV2 {
            url: Some(url.clone()),
            ..Default::default()
        }),
        Value::Object(m) => Some(ModelApiRouteV2 {
            url: m.get("url").and_then(Value::as_str).map(ToOwned::to_owned),
            npm: m.get("npm").and_then(Value::as_str).map(ToOwned::to_owned),
            protocol: m
                .get("protocol")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            path: m.get("path").and_then(Value::as_str).map(ToOwned::to_owned),
        }),
        _ => None,
    });

    ModelsDevModelV2 {
        id,
        name,
        family: model_val
            .get("family")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        release_date: model_val
            .get("release_date")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        last_updated: model_val
            .get("last_updated")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        open_weights: model_val
            .get("open_weights")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        status: model_val
            .get("status")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        cost,
        limit,
        capabilities,
        modalities,
        api,
    }
}

/// Parses `models.dev` v2 JSON (`https://models.dev/experimental/v2.0/api.json`) with
/// seamless fallback to v1 JSON (`https://models.dev/api.json`).
pub fn parse_models_dev_v2_json(raw: &str, now_ms: i64) -> Result<ModelsDevV2Catalog, String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("Failed to parse models.dev v2 JSON: {e}"))?;
    let Some(root_obj) = root.as_object() else {
        return Err("models.dev v2 JSON root must be an object".to_string());
    };

    let (providers_obj, is_v2_envelope) = match root_obj.get("providers").and_then(Value::as_object)
    {
        Some(p) => (p, true),
        None => (root_obj, false),
    };

    let mut detected_v2 = is_v2_envelope
        || root_obj
            .get("version")
            .and_then(Value::as_str)
            .is_some_and(|v| v.starts_with('2'));

    let mut providers = BTreeMap::new();
    for (prov_id, prov_val) in providers_obj {
        let Some(models_obj) = prov_val.get("models").and_then(Value::as_object) else {
            continue;
        };
        let mut models = BTreeMap::new();
        for (model_key, model_val) in models_obj {
            if model_val.get("capabilities").is_some()
                || model_val
                    .get("cost")
                    .and_then(|c| c.get("cache"))
                    .is_some()
            {
                detected_v2 = true;
            }
            let parsed = parse_model_v2(model_key, model_val);
            models.insert(parsed.id.clone(), parsed);
        }
        let prov = ModelsDevProviderV2 {
            id: prov_val
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(prov_id)
                .to_string(),
            name: prov_val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(prov_id)
                .to_string(),
            api: prov_val
                .get("api")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            npm: prov_val
                .get("npm")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            env: json_str_vec(prov_val.get("env")),
            doc: prov_val
                .get("doc")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            models,
        };
        providers.insert(prov_id.clone(), prov);
    }

    let mut subscription_allowlists = default_subscription_allowlists_map();
    if let Some(al_obj) = root_obj
        .get("subscription_allowlists")
        .or_else(|| root_obj.get("allowlists"))
        .and_then(Value::as_object)
    {
        for (k, v) in al_obj {
            let list = json_str_vec(Some(v));
            if !list.is_empty() {
                subscription_allowlists.insert(k.clone(), list);
            }
        }
    }

    Ok(ModelsDevV2Catalog {
        fetched_at_ms: now_ms,
        source: if detected_v2 {
            "models.dev/v2".to_string()
        } else {
            "models.dev/v1-fallback".to_string()
        },
        schema_version: if detected_v2 {
            "2.0".to_string()
        } else {
            "1.0".to_string()
        },
        providers,
        subscription_allowlists,
    })
}

struct OfflineModelSpec<'a> {
    id: &'a str,
    name: &'a str,
    release_date: &'a str,
    input_cost: f64,
    output_cost: f64,
    cache_read: Option<f64>,
    context: u64,
    max_output: u64,
    reasoning_efforts: &'a [&'a str],
    tool_call: bool,
    vision: bool,
}

fn offline_model(spec: OfflineModelSpec<'_>) -> ModelsDevModelV2 {
    let mut input_mods = vec!["text".to_string()];
    if spec.vision {
        input_mods.push("image".to_string());
    }
    ModelsDevModelV2 {
        id: spec.id.to_string(),
        name: spec.name.to_string(),
        family: None,
        release_date: Some(spec.release_date.to_string()),
        last_updated: Some(spec.release_date.to_string()),
        open_weights: false,
        status: Some("active".to_string()),
        cost: Some(ModelCostV2 {
            input: Some(spec.input_cost),
            output: Some(spec.output_cost),
            reasoning: None,
            cache: spec.cache_read.map(|r| ModelCacheCostV2 {
                read: Some(r),
                write: None,
                write_5m: None,
                write_1h: None,
            }),
            overrides: Vec::new(),
            multipliers: BTreeMap::new(),
        }),
        limit: Some(ModelLimitV2 {
            context: Some(spec.context),
            input: Some(spec.context),
            output: Some(spec.max_output),
        }),
        capabilities: ModelCapabilitiesV2 {
            attachment: spec.vision,
            reasoning: if spec.reasoning_efforts.is_empty() {
                None
            } else {
                Some(ModelReasoningCapabilityV2 {
                    supported: true,
                    default_effort: Some(spec.reasoning_efforts[0].to_string()),
                    efforts: spec
                        .reasoning_efforts
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                    budget_tokens: None,
                })
            },
            temperature: true,
            tool_call: spec.tool_call,
            structured_output: true,
            interleaved: false,
            service_tiers: vec!["default".to_string()],
        },
        modalities: ModelModalitiesV2 {
            input: input_mods,
            output: vec!["text".to_string()],
        },
        api: None,
    }
}

/// Returns a curated bundled offline `models.dev` v2 snapshot covering Fabushi Cloud,
/// OpenCode Go, OpenAI, Anthropic, Google, GitHub Copilot, xAI, DeepSeek, and OpenRouter,
/// together with `openai-chatgpt` and `openai-codex` subscription allowlists.
pub fn bundled_offline_models_v2_catalog() -> ModelsDevV2Catalog {
    let mut providers = BTreeMap::new();

    let mut add_provider = |id: &str, name: &str, api: &str, models: Vec<ModelsDevModelV2>| {
        let mut map = BTreeMap::new();
        for m in models {
            map.insert(m.id.clone(), m);
        }
        providers.insert(
            id.to_string(),
            ModelsDevProviderV2 {
                id: id.to_string(),
                name: name.to_string(),
                api: Some(api.to_string()),
                npm: None,
                env: Vec::new(),
                doc: None,
                models: map,
            },
        );
    };

    add_provider(
        "fabushi",
        "Fabushi Cloud",
        "https://connect.ombhrum.com/api/v1/inference/openai/v1",
        vec![
            offline_model(OfflineModelSpec { id: "deepseek-chat", name: "DeepSeek V3", release_date: "2025-12-01", input_cost: 0.27, output_cost: 1.10, cache_read: Some(0.07), context: 128_000, max_output: 8_192, reasoning_efforts: &[], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "deepseek-reasoner", name: "DeepSeek R1", release_date: "2025-12-01", input_cost: 0.55, output_cost: 2.19, cache_read: Some(0.14), context: 128_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "qwen3-coder-plus", name: "Qwen3 Coder Plus", release_date: "2026-02-01", input_cost: 0.40, output_cost: 1.60, cache_read: Some(0.10), context: 256_000, max_output: 16_384, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "glm-5", name: "GLM-5", release_date: "2026-03-01", input_cost: 0.50, output_cost: 2.00, cache_read: Some(0.10), context: 200_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "opencode",
        "OpenCode Go / Console",
        "https://opencode.ai/inference/go/v1",
        vec![
            offline_model(OfflineModelSpec { id: "big-pickle", name: "Big Pickle (Free)", release_date: "2026-01-15", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 200_000, max_output: 16_384, reasoning_efforts: &["medium"], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "deepseek-v4.1-flash-free", name: "DeepSeek V4.1 Flash Free", release_date: "2026-05-01", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 128_000, max_output: 8_192, reasoning_efforts: &[], tool_call: true, vision: false }),
            offline_model(OfflineModelSpec { id: "kimi-k2.5", name: "Kimi K2.5", release_date: "2026-03-10", input_cost: 0.60, output_cost: 2.40, cache_read: Some(0.15), context: 256_000, max_output: 16_384, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "openai",
        "OpenAI",
        "https://api.openai.com/v1",
        vec![
            offline_model(OfflineModelSpec { id: "gpt-5.4-codex", name: "GPT-5.4 Codex", release_date: "2026-06-01", input_cost: 2.50, output_cost: 10.00, cache_read: Some(0.625), context: 400_000, max_output: 64_000, reasoning_efforts: &["low", "medium", "high", "xhigh"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "gpt-4o", name: "GPT-4o", release_date: "2024-05-13", input_cost: 2.50, output_cost: 10.00, cache_read: Some(1.25), context: 128_000, max_output: 16_384, reasoning_efforts: &[], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "o3", name: "o3", release_date: "2025-04-16", input_cost: 2.00, output_cost: 8.00, cache_read: Some(0.50), context: 200_000, max_output: 100_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "anthropic",
        "Anthropic",
        "https://api.anthropic.com/v1",
        vec![
            offline_model(OfflineModelSpec { id: "claude-opus-4-6", name: "Claude Opus 4.6", release_date: "2026-02-05", input_cost: 15.00, output_cost: 75.00, cache_read: Some(1.50), context: 200_000, max_output: 32_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", release_date: "2026-02-05", input_cost: 3.00, output_cost: 15.00, cache_read: Some(0.30), context: 200_000, max_output: 32_000, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-haiku-4-5", name: "Claude Haiku 4.5", release_date: "2025-10-15", input_cost: 0.80, output_cost: 4.00, cache_read: Some(0.08), context: 200_000, max_output: 16_384, reasoning_efforts: &["low", "medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "google",
        "Google",
        "https://generativelanguage.googleapis.com/v1beta",
        vec![
            offline_model(OfflineModelSpec { id: "gemini-2.5-pro", name: "Gemini 2.5 Pro", release_date: "2025-03-25", input_cost: 1.25, output_cost: 10.00, cache_read: Some(0.31), context: 1_048_576, max_output: 65_536, reasoning_efforts: &["low", "medium", "high"], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "gemini-2.5-flash", name: "Gemini 2.5 Flash", release_date: "2025-04-17", input_cost: 0.15, output_cost: 0.60, cache_read: Some(0.0375), context: 1_048_576, max_output: 65_536, reasoning_efforts: &["low", "medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "github-copilot",
        "GitHub Copilot",
        "https://api.githubcopilot.com",
        vec![
            offline_model(OfflineModelSpec { id: "gpt-4.1", name: "GPT-4.1 (Copilot)", release_date: "2025-04-14", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 128_000, max_output: 16_384, reasoning_efforts: &[], tool_call: true, vision: true }),
            offline_model(OfflineModelSpec { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6 (Copilot)", release_date: "2026-02-05", input_cost: 0.0, output_cost: 0.0, cache_read: None, context: 200_000, max_output: 32_000, reasoning_efforts: &["medium"], tool_call: true, vision: true }),
        ],
    );
    add_provider(
        "xai",
        "xAI",
        "https://api.x.ai/v1",
        vec![
            offline_model(OfflineModelSpec { id: "grok-4", name: "Grok 4", release_date: "2025-07-09", input_cost: 3.00, output_cost: 15.00, cache_read: Some(0.75), context: 256_000, max_output: 32_000, reasoning_efforts: &["medium", "high"], tool_call: true, vision: true }),
        ],
    );

    ModelsDevV2Catalog {
        fetched_at_ms: 0,
        source: "bundled-offline".to_string(),
        schema_version: "2.0".to_string(),
        providers,
        subscription_allowlists: default_subscription_allowlists_map(),
    }
}

/// Fetches the `models.dev` v2 catalog (`https://models.dev/experimental/v2.0/api.json`),
/// automatically falling back to v1 (`https://models.dev/api.json`), stale disk cache,
/// and finally [`bundled_offline_models_v2_catalog`].
pub async fn fetch_models_dev_v2_catalog(
    client: &reqwest::Client,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<ModelsDevV2Catalog, String> {
    fetch_models_dev_v2_catalog_from_urls(
        client,
        MODELS_DEV_V2_API_URL,
        MODELS_DEV_API_URL,
        cache_path,
        force_refresh,
    )
    .await
}

pub async fn fetch_models_dev_v2_catalog_from_urls(
    client: &reqwest::Client,
    v2_url: &str,
    v1_fallback_url: &str,
    cache_path: Option<&Path>,
    force_refresh: bool,
) -> Result<ModelsDevV2Catalog, String> {
    let now_ms = Utc::now().timestamp_millis();

    let stale_cache = cache_path.and_then(|p| {
        std::fs::read_to_string(p)
            .ok()
            .and_then(|raw| serde_json::from_str::<ModelsDevV2Catalog>(&raw).ok())
    });

    if !force_refresh
        && let Some(ref cached) = stale_cache
        && cached.is_fresh(now_ms)
    {
        return Ok(cached.clone());
    }

    for candidate_url in [v2_url, v1_fallback_url] {
        let fetch_res = tokio::time::timeout(
            Duration::from_secs(20),
            client
                .get(candidate_url)
                .header(reqwest::header::USER_AGENT, "fabushi-gateway/2.0")
                .send(),
        )
        .await;
        if let Ok(Ok(resp)) = fetch_res
            && resp.status().is_success()
            && let Ok(body) = resp.text().await
            && let Ok(catalog) = parse_models_dev_v2_json(&body, now_ms)
            && !catalog.providers.is_empty()
        {
            if let Some(p) = cache_path {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(serialized) = serde_json::to_string(&catalog) {
                    let _ = std::fs::write(p, serialized);
                }
            }
            return Ok(catalog);
        }
    }

    if let Some(cached) = stale_cache {
        return Ok(cached);
    }
    Ok(bundled_offline_models_v2_catalog())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    #[test]
    fn test_parse_models_dev_json_sorts_newest_first_and_filters_utility_models() {
        let sample = json!({
            "google-vertex": {
                "id": "google-vertex",
                "models": {
                    "gemini-2.5-flash": { "id": "gemini-2.5-flash", "release_date": "2025-04-17" },
                    "gemini-3.8-flash": { "id": "gemini-3.8-flash", "release_date": "2026-09-01" },
                    "text-embedding-005": { "id": "text-embedding-005", "release_date": "2025-01-01" },
                    "imagen-3.0-generate": { "id": "imagen-3.0-generate", "release_date": "2025-02-01" }
                }
            },
            "openai": {
                "id": "openai",
                "models": {
                    "gpt-4o": { "id": "gpt-4o", "release_date": "2024-05-13" },
                    "gpt-6.1-sol": { "id": "gpt-6.1-sol", "release_date": "2026-10-15" },
                    "whisper-1": { "id": "whisper-1", "release_date": "2023-01-01" }
                }
            }
        })
        .to_string();

        let catalog = parse_models_dev_json(&sample, 1_700_000_000_000).unwrap();
        assert_eq!(
            catalog.models_for_subscription(SubscriptionKind::GoogleVertex),
            vec!["gemini-3.8-flash".to_string(), "gemini-2.5-flash".to_string()]
        );
        assert_eq!(
            catalog.models_for_subscription(SubscriptionKind::CodexChatGpt),
            vec!["gpt-6.1-sol".to_string(), "gpt-4o".to_string()]
        );
    }

    #[test]
    fn test_parse_vertex_and_codex_live_model_responses() {
        let vertex_json = json!({
            "publisherModels": [
                { "name": "publishers/google/models/gemini-2.5-pro" },
                { "name": "publishers/google/models/gemini-3.8-flash" },
                { "name": "publishers/google/models/text-embedding-004" }
            ]
        });
        assert_eq!(
            parse_vertex_or_gemini_models_response(&vertex_json),
            vec!["gemini-3.8-flash".to_string(), "gemini-2.5-pro".to_string()]
        );

        let codex_json = json!({
            "models": [
                { "slug": "gpt-6.1-sol", "visibility": "list" },
                { "slug": "internal-hidden", "visibility": "hide" },
                { "slug": "gpt-reserve", "visibility": "list" },
                { "slug": "gpt-5.6-luna", "visibility": "list" }
            ]
        });
        assert_eq!(
            parse_openai_or_codex_models_response(&codex_json),
            vec!["gpt-6.1-sol".to_string(), "gpt-5.6-luna".to_string()]
        );
    }

    #[test]
    fn test_parse_models_dev_v2_and_v1_fallback_and_bundled_snapshot() {
        let v2_json = json!({
            "version": "2.0",
            "providers": {
                "anthropic": {
                    "id": "anthropic",
                    "name": "Anthropic",
                    "api": "https://api.anthropic.com/v1",
                    "models": {
                        "claude-sonnet-4-6": {
                            "id": "claude-sonnet-4-6",
                            "name": "Claude Sonnet 4.6",
                            "release_date": "2026-02-05",
                            "cost": {
                                "input": 3.0,
                                "output": 15.0,
                                "cache": { "read": 0.30, "write_5m": 3.75, "write_1h": 6.0 },
                                "overrides": [{ "context_over": 200000, "input": 6.0, "output": 22.5 }],
                                "multipliers": { "peak": 1.0 }
                            },
                            "limit": { "context": 1000000, "output": 64000 },
                            "capabilities": {
                                "tool_call": true,
                                "attachment": true,
                                "reasoning": { "supported": true, "default": "medium", "efforts": ["low", "medium", "high"] },
                                "service_tiers": ["standard", "priority"]
                            },
                            "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] },
                            "api": { "protocol": "anthropic", "path": "/messages" }
                        }
                    }
                }
            }
        })
        .to_string();

        let v2 = parse_models_dev_v2_json(&v2_json, 1_750_000_000_000).unwrap();
        assert_eq!(v2.schema_version, "2.0");
        let m = &v2.providers["anthropic"].models["claude-sonnet-4-6"];
        assert_eq!(m.cost.as_ref().unwrap().cache.as_ref().unwrap().write_5m, Some(3.75));
        assert_eq!(m.cost.as_ref().unwrap().overrides[0].context_over, Some(200_000));
        assert_eq!(
            m.capabilities.reasoning.as_ref().unwrap().efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(m.modalities.input, vec!["text", "image", "pdf"]);
        assert!(v2.allowlist(OPENAI_CHATGPT_ALLOWLIST_KEY).contains(&"gpt-5.4-codex".to_string()));
        assert!(v2.allowlist(OPENAI_CODEX_ALLOWLIST_KEY).contains(&"codex-mini-latest".to_string()));

        // v1 fallback parsing
        let v1_json = json!({
            "openai": {
                "id": "openai",
                "name": "OpenAI",
                "models": {
                    "gpt-4o": {
                        "id": "gpt-4o",
                        "name": "GPT-4o",
                        "tool_call": true,
                        "reasoning": false,
                        "cost": { "input": 2.5, "output": 10.0, "cache_read": 1.25 }
                    }
                }
            }
        })
        .to_string();
        let v1_parsed = parse_models_dev_v2_json(&v1_json, 1_750_000_000_000).unwrap();
        assert_eq!(v1_parsed.schema_version, "1.0");
        assert_eq!(
            v1_parsed.providers["openai"].models["gpt-4o"]
                .cost
                .as_ref()
                .unwrap()
                .cache
                .as_ref()
                .unwrap()
                .read,
            Some(1.25)
        );

        // Bundled offline snapshot
        let offline = bundled_offline_models_v2_catalog();
        assert!(offline.providers.contains_key("fabushi"));
        assert!(offline.providers.contains_key("opencode"));
        let compact = offline.to_compact_catalog();
        assert!(!compact.models_for_subscription(SubscriptionKind::FabushiCloud).is_empty());
        assert!(!compact.models_for_subscription(SubscriptionKind::OpenCodeGo).is_empty());
    }

    #[tokio::test]
    async fn test_fetch_models_dev_v2_falls_back_to_v1_and_offline_snapshot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new()
            .route("/v2", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
            .route(
                "/v1",
                get(|| async {
                    Json(json!({
                        "deepseek": {
                            "id": "deepseek",
                            "name": "DeepSeek",
                            "models": {
                                "deepseek-chat": { "id": "deepseek-chat", "name": "DeepSeek Chat", "cost": { "input": 0.27, "output": 1.1 } }
                            }
                        }
                    }))
                }),
            )
            .route("/down", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }));
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("v2_cache.json");

        // v2 503 -> falls back cleanly to v1 and writes cache
        let cat = fetch_models_dev_v2_catalog_from_urls(
            &client,
            &format!("{base}/v2"),
            &format!("{base}/v1"),
            Some(&cache),
            true,
        )
        .await
        .unwrap();
        assert!(cat.providers.contains_key("deepseek"));
        assert!(cache.is_file());

        // Both endpoints failing with no cache -> returns bundled offline catalog!
        let offline = fetch_models_dev_v2_catalog_from_urls(
            &client,
            &format!("{base}/down"),
            &format!("{base}/down"),
            None,
            true,
        )
        .await
        .unwrap();
        assert_eq!(offline.source, "bundled-offline");
        assert!(offline.providers.contains_key("fabushi"));
    }
}

