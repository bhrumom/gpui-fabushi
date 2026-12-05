use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// High-level category grouping for a Magpie provider preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetKind {
    Vendor,
    Relay,
    Local,
    Remote,
    Custom,
}

impl PresetKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Vendor => "vendor",
            Self::Relay => "relay",
            Self::Local => "local",
            Self::Remote => "remote",
            Self::Custom => "custom",
        }
    }
}

/// Wire protocol family spoken by an upstream provider endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    ChatCompletions,
    CodexResponses,
    AnthropicMessages,
    GeminiGenerateContent,
}

impl ProtocolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat_completions",
            Self::CodexResponses => "codex_responses",
            Self::AnthropicMessages => "anthropic_messages",
            Self::GeminiGenerateContent => "gemini_generate_content",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "chat_completions" | "chat" | "openai" => Some(Self::ChatCompletions),
            "codex_responses" | "responses" | "codex" => Some(Self::CodexResponses),
            "anthropic_messages" | "anthropic" | "messages" | "claude" => {
                Some(Self::AnthropicMessages)
            }
            "gemini_generate_content" | "gemini" | "google_gemini" | "generate_content" => {
                Some(Self::GeminiGenerateContent)
            }
            _ => None,
        }
    }
}

/// Regional or plan-specific base-URL override option for a preset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetRegion {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
}

/// Built-in Magpie provider preset descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MagpiePreset {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    pub icon: String,
    pub kind: PresetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anthropic_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_url: Option<String>,
    pub default_protocol: ProtocolKind,
    pub supported_protocols: Vec<ProtocolKind>,
    pub default_model: String,
    #[serde(default)]
    pub suggested_models: Vec<String>,
    #[serde(default)]
    pub no_key: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region_label: Option<String>,
    #[serde(default)]
    pub key_plans: bool,
    #[serde(default)]
    pub split_accounts: bool,
    #[serde(default)]
    pub regions: Vec<PresetRegion>,
    #[serde(default)]
    pub header_hints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    #[serde(default)]
    pub env_var_hints: Vec<String>,
}

/// Resolved base URL, protocol, and model metadata after applying region/protocol choices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPresetEndpoint {
    pub preset_id: String,
    pub display_name: String,
    pub region_id: Option<String>,
    pub protocol: ProtocolKind,
    pub base_url: String,
    pub default_model: String,
    pub suggested_models: Vec<String>,
    pub no_key: bool,
    pub website: Option<String>,
    pub keys_url: Option<String>,
}

impl MagpiePreset {
    /// Resolve the best endpoint URL and protocol for an optional region and protocol preference.
    pub fn resolve_endpoint(
        &self,
        region_id: Option<&str>,
        preferred_protocol: Option<ProtocolKind>,
    ) -> Option<ResolvedPresetEndpoint> {
        let region = region_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|rid| {
                let mapped = canonical_region_id(&self.id, rid);
                self.regions
                    .iter()
                    .find(|r| r.id.eq_ignore_ascii_case(mapped))
            })
            .or_else(|| self.regions.first());

        let chat = region
            .and_then(|r| r.chat_url.as_ref())
            .or(self.chat_url.as_ref());
        let responses = region
            .and_then(|r| r.responses_url.as_ref())
            .or(self.responses_url.as_ref());
        let anthropic = region
            .and_then(|r| r.anthropic_url.as_ref())
            .or(self.anthropic_url.as_ref());
        let gemini = region
            .and_then(|r| r.gemini_url.as_ref())
            .or(self.gemini_url.as_ref());

        let pick = |proto: ProtocolKind| -> Option<(ProtocolKind, String)> {
            match proto {
                ProtocolKind::ChatCompletions => chat.cloned().map(|u| (proto, u)),
                ProtocolKind::CodexResponses => responses.cloned().map(|u| (proto, u)),
                ProtocolKind::AnthropicMessages => anthropic.cloned().map(|u| (proto, u)),
                ProtocolKind::GeminiGenerateContent => gemini.cloned().map(|u| (proto, u)),
            }
        };

        let (protocol, base_url) = preferred_protocol
            .and_then(pick)
            .or_else(|| pick(self.default_protocol))
            .or_else(|| pick(ProtocolKind::ChatCompletions))
            .or_else(|| pick(ProtocolKind::AnthropicMessages))
            .or_else(|| pick(ProtocolKind::GeminiGenerateContent))
            .or_else(|| pick(ProtocolKind::CodexResponses))?;

        let mut models = region
            .map(|r| r.models.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| self.suggested_models.clone());
        let default_model = models
            .first()
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_model.clone());
        if !default_model.is_empty() && !models.iter().any(|m| m == &default_model) {
            models.insert(0, default_model.clone());
        }

        Some(ResolvedPresetEndpoint {
            preset_id: self.id.clone(),
            display_name: self.name.clone(),
            region_id: region.map(|r| r.id.clone()),
            protocol,
            base_url,
            default_model,
            suggested_models: models,
            no_key: self.no_key,
            website: region
                .and_then(|r| r.website.clone())
                .or_else(|| self.website.clone()),
            keys_url: region
                .and_then(|r| r.keys_url.clone())
                .or_else(|| self.keys_url.clone()),
        })
    }
}

struct PresetBuilder(MagpiePreset);

impl PresetBuilder {
    fn new(id: &str, name: &str, icon: &str, kind: PresetKind, default_model: &str) -> Self {
        Self(MagpiePreset {
            id: id.to_string(),
            name: name.to_string(),
            short_name: None,
            icon: icon.to_string(),
            kind,
            chat_url: None,
            responses_url: None,
            anthropic_url: None,
            gemini_url: None,
            default_protocol: ProtocolKind::ChatCompletions,
            supported_protocols: Vec::new(),
            default_model: default_model.to_string(),
            suggested_models: vec![default_model.to_string()],
            no_key: false,
            key_hint: None,
            region_label: None,
            key_plans: false,
            split_accounts: false,
            regions: Vec::new(),
            header_hints: Vec::new(),
            website: None,
            keys_url: None,
            note: None,
            catalog: None,
            env_var_hints: Vec::new(),
        })
    }

    fn short(mut self, s: &str) -> Self {
        self.0.short_name = Some(s.to_string());
        self
    }

    fn chat(mut self, url: &str) -> Self {
        self.0.chat_url = Some(url.to_string());
        self.push_proto(ProtocolKind::ChatCompletions);
        self
    }

    fn responses(mut self, url: &str) -> Self {
        self.0.responses_url = Some(url.to_string());
        self.push_proto(ProtocolKind::CodexResponses);
        self
    }

    fn anthropic(mut self, url: &str) -> Self {
        self.0.anthropic_url = Some(url.to_string());
        self.push_proto(ProtocolKind::AnthropicMessages);
        self
    }

    fn gemini(mut self, url: &str) -> Self {
        self.0.gemini_url = Some(url.to_string());
        self.push_proto(ProtocolKind::GeminiGenerateContent);
        self
    }

    fn default_proto(mut self, proto: ProtocolKind) -> Self {
        self.0.default_protocol = proto;
        self.push_proto(proto);
        self
    }

    fn push_proto(&mut self, proto: ProtocolKind) {
        if !self.0.supported_protocols.contains(&proto) {
            self.0.supported_protocols.push(proto);
        }
    }

    fn models(mut self, list: &[&str]) -> Self {
        self.0.suggested_models = list.iter().map(|s| (*s).to_string()).collect();
        self
    }

    fn no_key(mut self, hint: Option<&str>) -> Self {
        self.0.no_key = true;
        self.0.key_hint = hint.map(ToString::to_string);
        self
    }

    fn region_label(mut self, label: &str) -> Self {
        self.0.region_label = Some(label.to_string());
        self
    }

    fn key_plans(mut self) -> Self {
        self.0.key_plans = true;
        self
    }

    fn split_accounts(mut self) -> Self {
        self.0.split_accounts = true;
        self
    }

    fn regions(mut self, regs: Vec<PresetRegion>) -> Self {
        self.0.regions = regs;
        self
    }

    fn headers(mut self, hints: &[&str]) -> Self {
        self.0.header_hints = hints.iter().map(|s| (*s).to_string()).collect();
        self
    }

    fn links(mut self, website: &str, keys_url: &str) -> Self {
        self.0.website = Some(website.to_string());
        if !keys_url.is_empty() {
            self.0.keys_url = Some(keys_url.to_string());
        }
        self
    }

    fn note(mut self, note: &str) -> Self {
        self.0.note = Some(note.to_string());
        self
    }

    fn catalog(mut self, catalog: &str) -> Self {
        self.0.catalog = Some(catalog.to_string());
        self
    }

    fn envs(mut self, envs: &[&str]) -> Self {
        self.0.env_var_hints = envs.iter().map(|s| (*s).to_string()).collect();
        self
    }

    fn build(self) -> MagpiePreset {
        self.0
    }
}

fn region(
    id: &str,
    name: &str,
    chat: Option<&str>,
    responses: Option<&str>,
    anthropic: Option<&str>,
) -> PresetRegion {
    PresetRegion {
        id: id.to_string(),
        name: name.to_string(),
        chat_url: chat.map(ToString::to_string),
        responses_url: responses.map(ToString::to_string),
        anthropic_url: anthropic.map(ToString::to_string),
        gemini_url: None,
        keys_url: None,
        website: None,
        models: Vec::new(),
    }
}

mod part_2;
use part_2::canonical_region_id;
pub use part_2::*;

mod part_3;
