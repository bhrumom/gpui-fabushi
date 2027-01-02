//! OpenClaw LLM Provider Stream Wrappers, Cache Semantics, Tool Compat, and Tier Observation
//!
//! Mirrors:
//! - `src/llm/providers/stream-wrappers/anthropic-family-cache-semantics.ts`
//! - `src/llm/providers/stream-wrappers/anthropic-family-tool-payload-compat.ts`
//! - `src/llm/providers/stream-wrappers/openai-service-tier-observation.ts`
//! - `src/llm/providers/stream-wrappers/google-thinking-payload.ts`
//! - `src/llm/providers/stream-wrappers/stream-payload-utils.ts`
//! - `src/llm/providers/openai-fast-mode.ts`
//! - `src/llm/providers/minimax-fast-mode.ts`

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnthropicCacheFamily {
    AnthropicDirect,
    AnthropicBedrock,
    CustomAnthropicApi,
}

/// Matches Bedrock Application Inference Profile ARNs across all AWS partitions
pub fn is_anthropic_bedrock_model(model_id: &str) -> bool {
    let lower = model_id.to_ascii_lowercase();

    if lower.contains("anthropic.claude") || lower.contains("anthropic/claude") {
        return true;
    }

    let bedrock_re = Regex::new(r"^arn:aws(-cn|-us-gov)?:bedrock:.*:application-inference-profile/").unwrap();
    if bedrock_re.is_match(&lower) && lower.contains("claude") {
        return true;
    }

    false
}



#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiServiceTierObserver {
    pub account_route: String,
    pub requested_tier: Option<String>,
    pub response_tier: Option<String>,
    pub rejections: usize,
    pub cooloff_until_ms: u64,
}

impl OpenAiServiceTierObserver {
    pub fn new(account_route: impl Into<String>, requested_tier: Option<String>) -> Self {
        Self {
            account_route: account_route.into(),
            requested_tier,
            response_tier: None,
            rejections: 0,
            cooloff_until_ms: 0,
        }
    }

    pub fn record_observation(&mut self, response_tier: Option<String>) {
        self.response_tier = response_tier;
    }


}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoogleThinkingLevel {
    Minimal,
    Low,
    Medium,
    High,
}

pub fn is_google_thinking_required_model(model_id: &str) -> bool {
    model_id.to_ascii_lowercase().contains("gemini-2.5-pro")
}

