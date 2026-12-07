//! Auto-discovered direct vendor upstream presets and canonical model-ID translation tables
//! for [`crate::routing::HostedRoutingPool`].

use std::collections::{BTreeMap, HashSet};

use crate::routing::{
    DEFAULT_COST_MULTIPLIER_BPS, HostedUpstreamKind, HostedUpstreamTarget, PRIORITY_DIRECT_VENDOR,
    PRIORITY_OPENROUTER_FALLBACK,
};

pub(crate) fn env_non_empty<F: Fn(&str) -> Option<String>>(lookup: &F, key: &str) -> Option<String> {
    lookup(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn split_api_keys<F: Fn(&str) -> Option<String>>(lookup: &F, vars: &[&str]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    for var in vars {
        if let Some(raw) = env_non_empty(lookup, var) {
            for part in raw.split(',') {
                let k = part.trim();
                if !k.is_empty() && seen.insert(k.to_string()) {
                    keys.push(k.to_string());
                }
            }
        }
    }
    keys
}

fn map_pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn vendor_target(
    id: &str,
    kind: HostedUpstreamKind,
    api_keys: Vec<String>,
    priority: u32,
    cost_multiplier_bps: u32,
    supports_all_models: bool,
    pairs: &[(&str, &str)],
) -> HostedUpstreamTarget {
    HostedUpstreamTarget {
        id: id.to_string(),
        kind,
        base_url: kind.default_base_url().to_string(),
        api_keys,
        priority,
        weight: 100,
        enabled: true,
        model_map: map_pairs(pairs),
        upstream_cost_multiplier_bps: cost_multiplier_bps,
        supports_all_models,
    }
}

pub(crate) fn discover_vendor_targets<F: Fn(&str) -> Option<String>>(
    lookup: &F,
) -> Vec<HostedUpstreamTarget> {
    let mut out = Vec::new();

    let ds_keys = split_api_keys(lookup, &["DEEPSEEK_API_KEY"]);
    if !ds_keys.is_empty() {
        out.push(vendor_target(
            "deepseek-direct",
            HostedUpstreamKind::DeepSeek,
            ds_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("deepseek-v3.2", "deepseek-chat"),
                ("deepseek-chat", "deepseek-chat"),
                ("deepseek-r1", "deepseek-reasoner"),
                ("deepseek-v4.1-flash-free", "deepseek-chat"),
                ("fabushi-free-coder", "deepseek-chat"),
                ("fabushi/free-fast", "deepseek-chat"),
                ("big-pickle", "deepseek-chat"),
                ("mimo-v2.6-flash-free", "deepseek-chat"),
                ("system-one-decision", "deepseek-chat"),
            ],
        ));
    }

    let oai_keys = split_api_keys(lookup, &["OPENAI_API_KEY"]);
    if !oai_keys.is_empty() {
        out.push(vendor_target(
            "openai-direct",
            HostedUpstreamKind::OpenAi,
            oai_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("gpt-5", "gpt-5"),
                ("gpt-5.4", "gpt-5.4"),
                ("gpt-4.1", "gpt-4.1"),
                ("o3", "o3"),
                ("text-embedding-3-large", "text-embedding-3-large"),
                ("system-one-decision", "gpt-4.1-mini"),
            ],
        ));
    }

    let ant_keys = split_api_keys(lookup, &["ANTHROPIC_API_KEY"]);
    if !ant_keys.is_empty() {
        out.push(vendor_target(
            "anthropic-direct",
            HostedUpstreamKind::Anthropic,
            ant_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("claude-opus-4.5", "claude-opus-4-5"),
                ("claude-sonnet-4.5", "claude-sonnet-4-5"),
                ("claude-sonnet-4-6", "claude-sonnet-4-6"),
                ("claude-haiku-4.5", "claude-haiku-4-5"),
            ],
        ));
    }

    let google_keys = split_api_keys(lookup, &["GEMINI_API_KEY", "GOOGLE_API_KEY"]);
    if !google_keys.is_empty() {
        out.push(vendor_target(
            "google-direct",
            HostedUpstreamKind::Google,
            google_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("gemini-2.5-flash", "gemini-2.5-flash"),
                ("gemini-2.5-pro", "gemini-2.5-pro"),
                ("fabushi-free-coder", "gemini-2.5-flash"),
                ("fabushi/free-fast", "gemini-2.5-flash"),
                ("big-pickle", "gemini-2.5-flash"),
                ("mimo-v2.6-flash-free", "gemini-2.5-flash"),
                ("system-one-decision", "gemini-2.5-flash"),
            ],
        ));
    }

    let qwen_keys = split_api_keys(lookup, &["DASHSCOPE_API_KEY", "QWEN_API_KEY"]);
    if !qwen_keys.is_empty() {
        out.push(vendor_target(
            "dashscope-direct",
            HostedUpstreamKind::DashScope,
            qwen_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("qwen3-coder-plus", "qwen3-coder-plus"),
                ("fabushi-free-coder", "qwen3-coder-plus"),
                ("fabushi/free-fast", "qwen-turbo"),
                ("big-pickle", "qwen-turbo"),
                ("mimo-v2.6-flash-free", "qwen-turbo"),
                ("deepseek-v4.1-flash-free", "deepseek-v3"),
                ("deepseek-v3.2", "deepseek-v3"),
                ("deepseek-r1", "deepseek-r1"),
            ],
        ));
    }

    let zhipu_keys = split_api_keys(lookup, &["ZHIPU_API_KEY"]);
    if !zhipu_keys.is_empty() {
        out.push(vendor_target(
            "zhipu-direct",
            HostedUpstreamKind::Zhipu,
            zhipu_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[
                ("glm-4.5", "glm-4.5"),
                ("fabushi/free-fast", "glm-4.5-air"),
            ],
        ));
    }

    let moonshot_keys = split_api_keys(lookup, &["MOONSHOT_API_KEY"]);
    if !moonshot_keys.is_empty() {
        out.push(vendor_target(
            "moonshot-direct",
            HostedUpstreamKind::Moonshot,
            moonshot_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[("kimi-k2", "kimi-k2")],
        ));
    }

    let minimax_keys = split_api_keys(lookup, &["MINIMAX_API_KEY"]);
    if !minimax_keys.is_empty() {
        out.push(vendor_target(
            "minimax-direct",
            HostedUpstreamKind::MiniMax,
            minimax_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[("minimax-m1", "MiniMax-M1")],
        ));
    }

    let xai_keys = split_api_keys(lookup, &["XAI_API_KEY"]);
    if !xai_keys.is_empty() {
        out.push(vendor_target(
            "xai-direct",
            HostedUpstreamKind::Xai,
            xai_keys,
            PRIORITY_DIRECT_VENDOR,
            DEFAULT_COST_MULTIPLIER_BPS,
            false,
            &[("grok-3", "grok-3")],
        ));
    }

    let or_keys = split_api_keys(lookup, &["OPENROUTER_API_KEY"]);
    if !or_keys.is_empty() {
        out.push(vendor_target(
            "openrouter-fallback",
            HostedUpstreamKind::OpenRouter,
            or_keys,
            PRIORITY_OPENROUTER_FALLBACK,
            10_500,
            true,
            &[
                ("fabushi-free-coder", "deepseek/deepseek-chat-v3-0324:free"),
                ("deepseek-v4.1-flash-free", "deepseek/deepseek-chat-v3-0324:free"),
                ("mimo-v2.6-flash-free", "google/gemini-2.0-flash-exp:free"),
                ("big-pickle", "deepseek/deepseek-chat-v3-0324:free"),
                ("fabushi/free-fast", "deepseek/deepseek-chat-v3-0324:free"),
                ("deepseek-v3.2", "deepseek/deepseek-chat"),
                ("deepseek-chat", "deepseek/deepseek-chat"),
                ("deepseek-r1", "deepseek/deepseek-r1"),
                ("qwen3-coder-plus", "qwen/qwen3-coder"),
                ("glm-4.5", "z-ai/glm-4.5"),
                ("kimi-k2", "moonshotai/kimi-k2"),
                ("minimax-m1", "minimax/minimax-m1"),
                ("claude-haiku-4.5", "anthropic/claude-haiku-4.5"),
                ("claude-sonnet-4.5", "anthropic/claude-sonnet-4.5"),
                ("claude-sonnet-4-6", "anthropic/claude-sonnet-4.6"),
                ("claude-opus-4.5", "anthropic/claude-opus-4.5"),
                ("gemini-2.5-flash", "google/gemini-2.5-flash"),
                ("gemini-2.5-pro", "google/gemini-2.5-pro"),
                ("gpt-5", "openai/gpt-5"),
                ("gpt-5.4", "openai/gpt-5.4"),
                ("gpt-4.1", "openai/gpt-4.1"),
                ("o3", "openai/o3"),
                ("text-embedding-3-large", "openai/text-embedding-3-large"),
                ("grok-3", "x-ai/grok-3"),
                ("system-one-decision", "deepseek/deepseek-chat"),
            ],
        ));
    }

    out
}
