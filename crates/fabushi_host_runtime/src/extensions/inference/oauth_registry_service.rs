//! OpenClaw LLM OAuth Provider Registry & Token Refresh
//!
//! Mirrors:
//! - `src/llm/oauth.ts`
//! - `src/llm/utils/oauth/index.ts`
//! - `src/llm/utils/oauth/types.ts`
//! - `src/llm/utils/oauth/anthropic.ts`
//! - `src/llm/utils/oauth/openai-chatgpt.ts`
//! - `src/llm/utils/oauth/abort.ts`

use std::collections::HashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;




#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OAuthProviderId {
    Anthropic,
    OpenAICodex,
}

impl OAuthProviderId {
    pub fn as_str(&self) -> &'static str {
        match self {
            OAuthProviderId::Anthropic => "anthropic",
            OAuthProviderId::OpenAICodex => "openai",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthCredentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: u64,
    pub token_type: String,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OAuthError {
    NotConfigured,
    TokenExpired { expires_at_ms: u64, now_ms: u64 },
    RefreshFailed(String),
}

#[derive(Debug, Default)]
pub struct OAuthProviderRegistry {
    credentials: HashMap<OAuthProviderId, OAuthCredentials>,
}

impl OAuthProviderRegistry {
    pub fn new() -> Self {
        Self {
            credentials: HashMap::new(),
        }
    }




}
