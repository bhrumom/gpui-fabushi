//! Authoritative Official Subscription Moderation Model Policy (`fabushi_subscription::moderation_models`).
//!
//! Enforces strict server-authoritative model selection for all 10 public content domains:
//! - Only curated, capable, moderately-priced, non-free Go-subscription models from
//!   [`crate::catalog::model_catalog`] (`included_in_go == true && !is_free`) are allowed.
//! - Free models, local/Ollama/LMStudio/MLX models, BYOK/custom models, embedding models,
//!   and provider-prefix spoofing (`ollama/deepseek-v3.2`, `byok/gemini-2.5-flash`) are
//!   unconditionally rejected (fail-closed).

use std::fmt;

use gpui_telegram_proto::{
    FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USER_ID,
    FABUSHI_MODERATION_BOT_USERNAME, MODERATION_RUBRIC_VERSION_V1, ModerationContentDomain,
    OfficialModerationDomainPolicyDto, OfficialModerationModelDescriptorDto,
    OfficialModerationModelsResponse, OpenCodeTokenBreakdown,
};
use serde::{Deserialize, Serialize};

use crate::catalog::{builtin_model_alias, calculate_token_cost_micros, lookup_model};

/// All 10 public content domains governed by Fabushi's official moderation model routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationDomainKind {
    Music,
    MiniApp,
    Game,
    Book,
    Product,
    Moment,
    CommunityPost,
    CodeScene,
    MarketplaceApp,
    AutomationApp,
}

impl ModerationDomainKind {
    pub const ALL: [Self; 10] = [
        Self::Music,
        Self::MiniApp,
        Self::Game,
        Self::Book,
        Self::Product,
        Self::Moment,
        Self::CommunityPost,
        Self::CodeScene,
        Self::MarketplaceApp,
        Self::AutomationApp,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Music => "music",
            Self::MiniApp => "mini_app",
            Self::Game => "game",
            Self::Book => "book",
            Self::Product => "product",
            Self::Moment => "moment",
            Self::CommunityPost => "community_post",
            Self::CodeScene => "code_scene",
            Self::MarketplaceApp => "marketplace_app",
            Self::AutomationApp => "automation_app",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        ModerationContentDomain::parse(raw).map(Self::from)
    }

    pub const fn to_proto_domain(self) -> ModerationContentDomain {
        match self {
            Self::Music => ModerationContentDomain::Music,
            Self::MiniApp => ModerationContentDomain::MiniApp,
            Self::Game => ModerationContentDomain::Game,
            Self::Book => ModerationContentDomain::Book,
            Self::Product => ModerationContentDomain::Product,
            Self::Moment => ModerationContentDomain::Moment,
            Self::CommunityPost => ModerationContentDomain::CommunityPost,
            Self::CodeScene => ModerationContentDomain::CodeScene,
            Self::MarketplaceApp => ModerationContentDomain::MarketplaceApp,
            Self::AutomationApp => ModerationContentDomain::AutomationApp,
        }
    }
}

impl From<ModerationContentDomain> for ModerationDomainKind {
    fn from(domain: ModerationContentDomain) -> Self {
        match domain {
            ModerationContentDomain::Music => Self::Music,
            ModerationContentDomain::MiniApp => Self::MiniApp,
            ModerationContentDomain::Game => Self::Game,
            ModerationContentDomain::Book => Self::Book,
            ModerationContentDomain::Product => Self::Product,
            ModerationContentDomain::Moment => Self::Moment,
            ModerationContentDomain::CommunityPost => Self::CommunityPost,
            ModerationContentDomain::CodeScene => Self::CodeScene,
            ModerationContentDomain::MarketplaceApp => Self::MarketplaceApp,
            ModerationContentDomain::AutomationApp => Self::AutomationApp,
        }
    }
}

impl From<ModerationDomainKind> for ModerationContentDomain {
    fn from(domain: ModerationDomainKind) -> Self {
        domain.to_proto_domain()
    }
}

impl fmt::Display for ModerationDomainKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Cost tier classification for curated official moderation models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfficialModerationCostTier {
    Economy,
    Balanced,
    Standard,
}

impl OfficialModerationCostTier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Economy => "economy",
            Self::Balanced => "balanced",
            Self::Standard => "standard",
        }
    }
}

/// Curated policy record for a single approved official Go-subscription moderation model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OfficialModerationModelPolicy {
    pub model_id: &'static str,
    pub vendor: &'static str,
    pub display_name: &'static str,
    pub cost_tier: OfficialModerationCostTier,
    pub rationale: &'static str,
    pub supported_domains: &'static [ModerationDomainKind],
}

/// Strictly curated allowlist of capable, moderately-priced, non-free official Go-subscription models.
pub const OFFICIAL_MODERATION_MODEL_ALLOWLIST: &[&str] = &[
    "deepseek-v3.2",
    "gemini-2.5-flash",
    "qwen3-coder-plus",
    "deepseek-r1",
    "kimi-k2",
    "glm-4.5",
    "minimax-m1",
    "claude-haiku-4.5",
];

const ALL_DOMAINS: &[ModerationDomainKind] = &ModerationDomainKind::ALL;
const CODE_AND_SECURITY_DOMAINS: &[ModerationDomainKind] = &[
    ModerationDomainKind::MiniApp,
    ModerationDomainKind::Game,
    ModerationDomainKind::CodeScene,
    ModerationDomainKind::MarketplaceApp,
    ModerationDomainKind::AutomationApp,
];
const MEDIA_AND_LONGFORM_DOMAINS: &[ModerationDomainKind] = &[
    ModerationDomainKind::Music,
    ModerationDomainKind::Book,
    ModerationDomainKind::Moment,
    ModerationDomainKind::CommunityPost,
];
const COMMERCE_AND_SOCIAL_DOMAINS: &[ModerationDomainKind] = &[
    ModerationDomainKind::Product,
    ModerationDomainKind::Moment,
    ModerationDomainKind::CommunityPost,
    ModerationDomainKind::Book,
];

const OFFICIAL_MODERATION_POLICIES: &[OfficialModerationModelPolicy] = &[
    OfficialModerationModelPolicy {
        model_id: "deepseek-v3.2",
        vendor: "deepseek",
        display_name: "DeepSeek V3.2",
        cost_tier: OfficialModerationCostTier::Economy,
        rationale: "Fast, economical bilingual policy & fraud reasoning across commerce, moments, community posts, and general safety auditing.",
        supported_domains: ALL_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "gemini-2.5-flash",
        vendor: "google",
        display_name: "Gemini 2.5 Flash",
        cost_tier: OfficialModerationCostTier::Economy,
        rationale: "1M-token context window ideal for full-length books, multi-track music lyrics, and large app/scene payloads at moderate cost.",
        supported_domains: ALL_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "qwen3-coder-plus",
        vendor: "qwen",
        display_name: "Qwen3 Coder Plus",
        cost_tier: OfficialModerationCostTier::Economy,
        rationale: "262K-token code-specialized auditor excelling at XSS, sandbox escapes, tool poisoning, SSRF, and script security in apps/games/scenes/plugins.",
        supported_domains: CODE_AND_SECURITY_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "deepseek-r1",
        vendor: "deepseek",
        display_name: "DeepSeek R1",
        cost_tier: OfficialModerationCostTier::Balanced,
        rationale: "Structured reasoning fallback for nuanced security, scam, copyright, and disputed community report investigations.",
        supported_domains: ALL_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "kimi-k2",
        vendor: "moonshot",
        display_name: "Kimi K2",
        cost_tier: OfficialModerationCostTier::Balanced,
        rationale: "Strong Chinese/English contextual moderation for storefront products, social moments, and community discourse.",
        supported_domains: COMMERCE_AND_SOCIAL_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "glm-4.5",
        vendor: "zhipu",
        display_name: "GLM-4.5",
        cost_tier: OfficialModerationCostTier::Balanced,
        rationale: "Strong Chinese cultural, literary, and compliance nuance for music lyrics, books, and public posts.",
        supported_domains: MEDIA_AND_LONGFORM_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "minimax-m1",
        vendor: "minimax",
        display_name: "MiniMax M1",
        cost_tier: OfficialModerationCostTier::Balanced,
        rationale: "1M-token long-context reasoning fallback for large books and multi-file code packages.",
        supported_domains: ALL_DOMAINS,
    },
    OfficialModerationModelPolicy {
        model_id: "claude-haiku-4.5",
        vendor: "anthropic",
        display_name: "Claude Haiku 4.5",
        cost_tier: OfficialModerationCostTier::Standard,
        rationale: "High-precision prompt-injection resistance and strict JSON rubric compliance fallback across all 10 domains.",
        supported_domains: ALL_DOMAINS,
    },
];

const CODE_SECURITY_FALLBACK_CHAIN: &[&str] = &[
    "qwen3-coder-plus",
    "deepseek-v3.2",
    "gemini-2.5-flash",
    "claude-haiku-4.5",
];

const LONG_MEDIA_FALLBACK_CHAIN: &[&str] = &[
    "gemini-2.5-flash",
    "deepseek-v3.2",
    "glm-4.5",
    "claude-haiku-4.5",
];

const COMMERCE_COMMUNITY_FALLBACK_CHAIN: &[&str] = &[
    "deepseek-v3.2",
    "gemini-2.5-flash",
    "kimi-k2",
    "claude-haiku-4.5",
];

const FORBIDDEN_PREFIX_OR_PROVIDER_MARKERS: &[&str] = &[
    "ollama",
    "lmstudio",
    "lm-studio",
    "local",
    "local_hermes",
    "byok",
    "custom",
    "console",
    "vllm",
    "llamacpp",
    "llama.cpp",
    "mlx",
    "gguf",
    "http://",
    "https://",
];

/// Returns the ordered designated official moderation models (primary first, then official fallbacks)
/// for a given publishable content domain.
pub fn designated_moderation_models_for_domain(domain: ModerationDomainKind) -> &'static [&'static str] {
    match domain {
        ModerationDomainKind::MiniApp
        | ModerationDomainKind::Game
        | ModerationDomainKind::CodeScene
        | ModerationDomainKind::MarketplaceApp
        | ModerationDomainKind::AutomationApp => CODE_SECURITY_FALLBACK_CHAIN,
        ModerationDomainKind::Music | ModerationDomainKind::Book => LONG_MEDIA_FALLBACK_CHAIN,
        ModerationDomainKind::Product
        | ModerationDomainKind::Moment
        | ModerationDomainKind::CommunityPost => COMMERCE_COMMUNITY_FALLBACK_CHAIN,
    }
}

/// Returns the primary designated official moderation model ID for `domain`.
pub fn primary_moderation_model_for_domain(domain: ModerationDomainKind) -> &'static str {
    designated_moderation_models_for_domain(domain)[0]
}

/// Returns the full curated official moderation model policy catalog.
pub fn official_moderation_model_catalog() -> &'static [OfficialModerationModelPolicy] {
    OFFICIAL_MODERATION_POLICIES
}

/// Strictly validates that `model_id` is a curated, non-free official Go-subscription moderation model.
///
/// Rejects (fail-closed):
/// - empty or control-character strings
/// - local / Ollama / LMStudio / vLLM / MLX / BYOK / custom / console prefixed or named models
/// - all `is_free` models
/// - embedding models (`text-embedding-3-large`) and internal router models (`system-one-decision`)
/// - arbitrary unknown or non-allowlisted models
pub fn validate_moderation_model_strict(
    model_id: &str,
) -> Result<&'static OfficialModerationModelPolicy, String> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return Err("moderation model_id must not be empty".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("moderation model_id contains forbidden control characters".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    for marker in FORBIDDEN_PREFIX_OR_PROVIDER_MARKERS {
        if lower == *marker
            || lower.starts_with(&format!("{marker}/"))
            || lower.starts_with(&format!("{marker}:"))
            || lower.starts_with(&format!("{marker}-"))
            || lower.contains("://")
        {
            return Err(format!(
                "moderation model `{trimmed}` rejected: local/BYOK/custom providers are strictly forbidden for public moderation"
            ));
        }
    }

    let (prefix_opt, bare_raw) = match lower.split_once('/') {
        Some((prefix, suffix)) => (Some(prefix.trim()), suffix.trim()),
        None => (None, lower.as_str()),
    };
    if bare_raw.is_empty() || bare_raw.contains('/') {
        return Err(format!(
            "moderation model `{trimmed}` rejected: malformed model identifier"
        ));
    }

    let canonical_bare = builtin_model_alias(bare_raw).unwrap_or(bare_raw);
    let policy = OFFICIAL_MODERATION_POLICIES
        .iter()
        .find(|p| p.model_id.eq_ignore_ascii_case(canonical_bare))
        .ok_or_else(|| {
            format!(
                "moderation model `{trimmed}` is not in Fabushi's official Go-subscription moderation allowlist"
            )
        })?;

    if let Some(prefix) = prefix_opt {
        if !prefix.eq_ignore_ascii_case(policy.vendor) {
            return Err(format!(
                "moderation model `{trimmed}` rejected: unexpected provider prefix `{prefix}` for official model `{}`",
                policy.model_id
            ));
        }
    }

    let catalog_entry = lookup_model(policy.model_id).ok_or_else(|| {
        format!(
            "official moderation model `{}` missing from subscription pricing catalog",
            policy.model_id
        )
    })?;
    if catalog_entry.is_free || !catalog_entry.included_in_go {
        return Err(format!(
            "model `{}` is not a paid official Go-subscription model",
            policy.model_id
        ));
    }
    if catalog_entry.input_per_million_micros <= 0 || catalog_entry.output_per_million_micros <= 0 {
        return Err(format!(
            "model `{}` is not a billable text-generation moderation model",
            policy.model_id
        ));
    }

    Ok(policy)
}

/// Returns `true` iff `model_id` passes [`validate_moderation_model_strict`].
pub fn is_official_moderation_model(model_id: &str) -> bool {
    validate_moderation_model_strict(model_id).is_ok()
}

/// Estimates moderation turn cost in USD micro-dollars after strict allowlist validation.
pub fn estimate_moderation_cost_micros(
    model_id: &str,
    estimated_input_tokens: u64,
    estimated_output_tokens: u64,
) -> Result<i64, String> {
    let policy = validate_moderation_model_strict(model_id)?;
    let breakdown = OpenCodeTokenBreakdown {
        input: estimated_input_tokens,
        output: estimated_output_tokens,
        ..Default::default()
    };
    let (cost_micros, _estimated) = calculate_token_cost_micros(policy.model_id, &breakdown, None);
    Ok(cost_micros)
}

/// Builds the complete protocol [`OfficialModerationModelsResponse`] for `GET /api/v1/fabushi/moderation/models`.
pub fn build_official_moderation_models_response() -> OfficialModerationModelsResponse {
    let official_models = OFFICIAL_MODERATION_POLICIES
        .iter()
        .filter_map(|policy| {
            let entry = lookup_model(policy.model_id)?;
            Some(OfficialModerationModelDescriptorDto {
                model_id: policy.model_id.to_string(),
                vendor: policy.vendor.to_string(),
                display_name: policy.display_name.to_string(),
                cost_tier: policy.cost_tier.as_str().to_string(),
                rationale: policy.rationale.to_string(),
                input_per_million_micros: entry.input_per_million_micros,
                output_per_million_micros: entry.output_per_million_micros,
                context_window: entry.context_window,
                supported_domains: policy
                    .supported_domains
                    .iter()
                    .copied()
                    .map(ModerationContentDomain::from)
                    .collect(),
            })
        })
        .collect();

    let domain_policies = ModerationDomainKind::ALL
        .iter()
        .map(|&domain| {
            let proto_domain = domain.to_proto_domain();
            let chain = designated_moderation_models_for_domain(domain);
            OfficialModerationDomainPolicyDto {
                domain: proto_domain,
                display_name_zh: proto_domain.display_name_zh().to_string(),
                display_name_en: proto_domain.display_name_en().to_string(),
                reviewer_persona_zh: proto_domain.reviewer_persona_zh().to_string(),
                reviewer_persona_en: proto_domain.reviewer_persona_en().to_string(),
                primary_model_id: chain[0].to_string(),
                fallback_model_ids: chain[1..].iter().map(|s| (*s).to_string()).collect(),
                min_overall_score: proto_domain.min_overall_score(),
                min_safety_score: proto_domain.min_safety_score(),
            }
        })
        .collect();

    OfficialModerationModelsResponse {
        rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
        reviewer_bot_user_id: FABUSHI_MODERATION_BOT_USER_ID,
        reviewer_bot_username: FABUSHI_MODERATION_BOT_USERNAME.to_string(),
        reviewer_bot_display_name: FABUSHI_MODERATION_BOT_DISPLAY_NAME.to_string(),
        official_models,
        domain_policies,
        local_and_byok_allowed: false,
        free_models_allowed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::model_catalog;

    #[test]
    fn allowlist_contains_only_paid_go_generation_models_from_catalog() {
        assert_eq!(
            OFFICIAL_MODERATION_MODEL_ALLOWLIST.len(),
            OFFICIAL_MODERATION_POLICIES.len()
        );
        for &model_id in OFFICIAL_MODERATION_MODEL_ALLOWLIST {
            let policy = validate_moderation_model_strict(model_id)
                .unwrap_or_else(|e| panic!("expected official model `{model_id}` valid: {e}"));
            assert_eq!(policy.model_id, model_id);
            assert!(is_official_moderation_model(model_id));

            let entry = lookup_model(model_id).expect("catalog entry must exist");
            assert!(
                entry.included_in_go,
                "`{model_id}` must be included_in_go"
            );
            assert!(!entry.is_free, "`{model_id}` must not be free");
            assert!(entry.input_per_million_micros > 0);
            assert!(entry.output_per_million_micros > 0);
        }
    }

    #[test]
    fn every_domain_has_valid_official_primary_and_fallback_chain() {
        assert_eq!(ModerationDomainKind::ALL.len(), 10);
        for domain in ModerationDomainKind::ALL {
            let chain = designated_moderation_models_for_domain(domain);
            assert!(
                chain.len() >= 4,
                "domain {domain:?} must have primary + fallbacks"
            );
            for &model_id in chain {
                assert!(
                    is_official_moderation_model(model_id),
                    "domain {domain:?} fallback `{model_id}` must be an official model"
                );
            }
        }
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::MiniApp),
            "qwen3-coder-plus"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::Game),
            "qwen3-coder-plus"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::CodeScene),
            "qwen3-coder-plus"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::MarketplaceApp),
            "qwen3-coder-plus"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::AutomationApp),
            "qwen3-coder-plus"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::Music),
            "gemini-2.5-flash"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::Book),
            "gemini-2.5-flash"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::Product),
            "deepseek-v3.2"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::Moment),
            "deepseek-v3.2"
        );
        assert_eq!(
            primary_moderation_model_for_domain(ModerationDomainKind::CommunityPost),
            "deepseek-v3.2"
        );
    }

    #[test]
    fn strictly_rejects_free_local_byok_embedding_and_spoofed_models() {
        // Every free model in the subscription catalog must be rejected.
        for entry in model_catalog().into_iter().filter(|e| e.is_free) {
            assert!(
                !is_official_moderation_model(&entry.model_id),
                "free model `{}` must be rejected",
                entry.model_id
            );
        }

        let forbidden = [
            "",
            "   ",
            "fabushi-free-coder",
            "fabushi/free-fast",
            "deepseek-v4.1-flash-free",
            "mimo-v2.6-flash-free",
            "big-pickle",
            "text-embedding-3-large",
            "system-one-decision",
            "local_hermes",
            "local/llama3.2",
            "ollama/llama3.2",
            "ollama/deepseek-v3.2",
            "ollama:qwen2.5:7b",
            "lmstudio/deepseek-v3.2",
            "lm-studio/qwen3-coder-plus",
            "byok/deepseek-v3.2",
            "byok/claude-haiku-4.5",
            "custom/my-weak-model",
            "console-openai/deepseek-v3.2",
            "vllm/deepseek-v3.2",
            "mlx/qwen-3b",
            "http://127.0.0.1:11434/deepseek-v3.2",
            "openai/deepseek-v3.2",
            "qwen3:0.5b",
            "tinyllama",
            "unknown-model-xyz",
        ];
        for model_id in forbidden {
            assert!(
                !is_official_moderation_model(model_id),
                "forbidden model `{model_id}` MUST fail closed"
            );
            assert!(validate_moderation_model_strict(model_id).is_err());
        }

        // Exact official vendor prefix & known canonical aliases for official models succeed.
        assert_eq!(
            validate_moderation_model_strict("deepseek/deepseek-v3.2")
                .unwrap()
                .model_id,
            "deepseek-v3.2"
        );
        assert_eq!(
            validate_moderation_model_strict("anthropic/claude-haiku-4-5")
                .unwrap()
                .model_id,
            "claude-haiku-4.5"
        );
        assert_eq!(
            validate_moderation_model_strict("google/gemini-2.5-flash")
                .unwrap()
                .model_id,
            "gemini-2.5-flash"
        );
    }

    #[test]
    fn estimate_cost_and_models_response_reflect_official_policy() {
        let cost = estimate_moderation_cost_micros("deepseek-v3.2", 4_000, 800)
            .expect("official model cost estimate");
        assert!(cost > 0);
        assert!(estimate_moderation_cost_micros("ollama/llama3", 4_000, 800).is_err());

        let resp = build_official_moderation_models_response();
        assert!(!resp.local_and_byok_allowed);
        assert!(!resp.free_models_allowed);
        assert_eq!(resp.official_models.len(), 8);
        assert_eq!(resp.domain_policies.len(), 10);
        assert_eq!(resp.reviewer_bot_user_id, FABUSHI_MODERATION_BOT_USER_ID);
    }
}
