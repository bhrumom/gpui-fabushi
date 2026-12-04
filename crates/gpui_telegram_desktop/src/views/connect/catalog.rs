//! Provider catalog filtering, Popular/All tabs, search matching, remote-server detection,
//! and display metadata for the GPUI Connect Provider Modal (`OC-F28`).

use gpui_telegram_client::{IntegrationConnectMethodKind, IntegrationViewDto};

/// Top-level tab inside the unified Connect Provider modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectModalTab {
    #[default]
    Providers,
    Accounts,
    Import,
}

/// Filter tab inside the Providers catalog list (`Popular` vs `All`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectCatalogTab {
    #[default]
    Popular,
    All,
}

/// Static display & search metadata for canonical OpenCode v2 integration IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCatalogHints {
    pub id: &'static str,
    pub icon_key: &'static str,
    pub badge_zh: &'static str,
    pub badge_en: &'static str,
    pub aliases: &'static str,
    pub popular_default: bool,
    pub sort_rank: u16,
}

/// Canonical display metadata covering all Popular & Extended providers surfaced by
/// `/api/v1/integrations`: Fabushi Cloud / Go, OpenCode, ChatGPT, Codex, Claude,
/// GitHub Copilot, Google AI Ultra, SuperGrok, OpenRouter, GitLab, Azure/Bedrock/Vertex,
/// and Ollama/LM Studio/vLLM.
pub const PROVIDER_CATALOG_HINTS: &[ProviderCatalogHints] = &[
    ProviderCatalogHints {
        id: "fabushi",
        icon_key: "opencode",
        badge_zh: "官方托管",
        badge_en: "Hosted",
        aliases: "fabushi cloud go credits fb_sk free subscription",
        popular_default: true,
        sort_rank: 10,
    },
    ProviderCatalogHints {
        id: "opencode-go",
        icon_key: "opencode",
        badge_zh: "Go 订阅",
        badge_en: "Go Plan",
        aliases: "opencode go fabushi flat-rate coding",
        popular_default: true,
        sort_rank: 15,
    },
    ProviderCatalogHints {
        id: "opencode",
        icon_key: "opencode",
        badge_zh: "OpenCode",
        badge_en: "Console",
        aliases: "opencode console go oc_sk free",
        popular_default: true,
        sort_rank: 20,
    },
    ProviderCatalogHints {
        id: "chatgpt",
        icon_key: "codex",
        badge_zh: "ChatGPT",
        badge_en: "Subscription",
        aliases: "chatgpt plus pro business openai token sharing sign in",
        popular_default: true,
        sort_rank: 30,
    },
    ProviderCatalogHints {
        id: "openai",
        icon_key: "codex",
        badge_zh: "Codex / OpenAI",
        badge_en: "Codex",
        aliases: "openai codex chatgpt browser headless device api key",
        popular_default: true,
        sort_rank: 35,
    },
    ProviderCatalogHints {
        id: "anthropic",
        icon_key: "claude",
        badge_zh: "Claude",
        badge_en: "OAuth / Key",
        aliases: "anthropic claude pro max oauth pkce sonnet opus",
        popular_default: true,
        sort_rank: 40,
    },
    ProviderCatalogHints {
        id: "claude-agent",
        icon_key: "claude",
        badge_zh: "Claude Pro/Max",
        badge_en: "Multi-Dir",
        aliases: "claude agent code pro max configdir rotation",
        popular_default: true,
        sort_rank: 45,
    },
    ProviderCatalogHints {
        id: "github-copilot",
        icon_key: "copilot",
        badge_zh: "Copilot",
        badge_en: "Device Flow",
        aliases: "github copilot enterprise device code chat_enabled",
        popular_default: true,
        sort_rank: 50,
    },
    ProviderCatalogHints {
        id: "google-ai-plan",
        icon_key: "gemini",
        badge_zh: "Google AI Ultra",
        badge_en: "DPoP OAuth",
        aliases: "google ai ultra plan gemini dpop rfc9449",
        popular_default: true,
        sort_rank: 60,
    },
    ProviderCatalogHints {
        id: "openrouter",
        icon_key: "openrouter",
        badge_zh: "多模型路由",
        badge_en: "Router",
        aliases: "openrouter pkce multi-model relay",
        popular_default: true,
        sort_rank: 70,
    },
    ProviderCatalogHints {
        id: "xai",
        icon_key: "grok",
        badge_zh: "SuperGrok",
        badge_en: "Device Flow",
        aliases: "xai supergrok grok device flow",
        popular_default: false,
        sort_rank: 80,
    },
    ProviderCatalogHints {
        id: "gitlab",
        icon_key: "generic",
        badge_zh: "GitLab Duo",
        badge_en: "Self-Managed",
        aliases: "gitlab duo pkce self-managed enterprise",
        popular_default: false,
        sort_rank: 90,
    },
    ProviderCatalogHints {
        id: "azure",
        icon_key: "generic",
        badge_zh: "Azure Entra",
        badge_en: "Cloud Chain",
        aliases: "azure openai foundry entra id cli resource",
        popular_default: false,
        sort_rank: 100,
    },
    ProviderCatalogHints {
        id: "amazon-bedrock",
        icon_key: "generic",
        badge_zh: "AWS Bedrock",
        badge_en: "Cloud Chain",
        aliases: "aws amazon bedrock iam sso profile region",
        popular_default: false,
        sort_rank: 110,
    },
    ProviderCatalogHints {
        id: "google-vertex",
        icon_key: "gemini",
        badge_zh: "Google Vertex",
        badge_en: "Cloud Chain",
        aliases: "google vertex ai adc gcp project location",
        popular_default: false,
        sort_rank: 120,
    },
    ProviderCatalogHints {
        id: "ollama",
        icon_key: "ollama",
        badge_zh: "本地零配置",
        badge_en: "Local",
        aliases: "ollama local 11434 zero-auth",
        popular_default: false,
        sort_rank: 130,
    },
    ProviderCatalogHints {
        id: "lmstudio",
        icon_key: "lmstudio",
        badge_zh: "本地零配置",
        badge_en: "Local",
        aliases: "lm studio lmstudio local 1234 zero-auth",
        popular_default: false,
        sort_rank: 140,
    },
    ProviderCatalogHints {
        id: "vllm",
        icon_key: "generic",
        badge_zh: "本地推理",
        badge_en: "Local",
        aliases: "vllm local 8000 openai compatible",
        popular_default: false,
        sort_rank: 150,
    },
    ProviderCatalogHints {
        id: "poe",
        icon_key: "generic",
        badge_zh: "Poe",
        badge_en: "OAuth / Key",
        aliases: "poe quora oauth apikey",
        popular_default: false,
        sort_rank: 160,
    },
    ProviderCatalogHints {
        id: "digitalocean",
        icon_key: "generic",
        badge_zh: "Gradient AI",
        badge_en: "OAuth / Key",
        aliases: "digitalocean gradient ai oauth",
        popular_default: false,
        sort_rank: 170,
    },
    ProviderCatalogHints {
        id: "snowflake-cortex",
        icon_key: "generic",
        badge_zh: "Snowflake",
        badge_en: "Enterprise",
        aliases: "snowflake cortex account role oauth",
        popular_default: false,
        sort_rank: 180,
    },
];

/// Looks up static UI hints for a canonical integration ID.
pub fn catalog_hints_for(integration_id: &str) -> Option<&'static ProviderCatalogHints> {
    let lower = integration_id.trim().to_ascii_lowercase();
    PROVIDER_CATALOG_HINTS
        .iter()
        .find(|h| h.id == lower.as_str())
}

/// Returns the OpenBot icon key to render for `integration_id`.
pub fn provider_icon_key(integration_id: &str) -> &'static str {
    if let Some(h) = catalog_hints_for(integration_id) {
        return h.icon_key;
    }
    let lower = integration_id.trim().to_ascii_lowercase();
    if lower.contains("claude") || lower.contains("anthropic") {
        "claude"
    } else if lower.contains("openai") || lower.contains("codex") || lower.contains("chatgpt") {
        "codex"
    } else if lower.contains("copilot") {
        "copilot"
    } else if lower.contains("google") || lower.contains("gemini") || lower.contains("vertex") {
        "gemini"
    } else if lower.contains("grok") || lower.contains("xai") {
        "grok"
    } else if lower.contains("openrouter") {
        "openrouter"
    } else if lower.contains("ollama") {
        "ollama"
    } else if lower.contains("lmstudio") {
        "lmstudio"
    } else if lower.contains("opencode") || lower.contains("fabushi") {
        "opencode"
    } else {
        "generic"
    }
}

/// Returns searchable alias keywords for `integration_id`.
pub fn provider_search_aliases(integration_id: &str) -> &'static str {
    catalog_hints_for(integration_id)
        .map(|h| h.aliases)
        .unwrap_or("")
}

/// Returns `true` when `dto` belongs in the `Popular` catalog tab.
pub fn is_popular_integration(dto: &IntegrationViewDto) -> bool {
    dto.popular
        || catalog_hints_for(&dto.id).is_some_and(|h| h.popular_default)
}

/// Sorts a live backend integration catalog: Popular first, then rank/name, keeping custom
/// well-known organizations cleanly grouped at the end of All.
pub fn normalize_integration_view_list(
    mut list: Vec<IntegrationViewDto>,
) -> Vec<IntegrationViewDto> {
    list.sort_by(|a, b| {
        let a_pop = is_popular_integration(a);
        let b_pop = is_popular_integration(b);
        b_pop
            .cmp(&a_pop)
            .then_with(|| {
                let ra = catalog_hints_for(&a.id).map(|h| h.sort_rank).unwrap_or(500);
                let rb = catalog_hints_for(&b.id).map(|h| h.sort_rank).unwrap_or(500);
                ra.cmp(&rb)
            })
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    list
}

/// Filters `integrations` by `ConnectCatalogTab` (`Popular` / `All`) and free-text search `query`.
///
/// When `query` is non-empty, searches across all providers (even if `Popular` tab is selected)
/// so searching for e.g. `SuperGrok`, `GitLab`, `Bedrock`, `Vertex`, `Ollama`, or `LM Studio`
/// immediately surfaces matches without forcing an extra tab switch.
pub fn filter_integrations<'a>(
    integrations: &'a [IntegrationViewDto],
    tab: ConnectCatalogTab,
    query: &str,
) -> Vec<&'a IntegrationViewDto> {
    let q = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = q.split_whitespace().collect();

    integrations
        .iter()
        .filter(|item| {
            if tokens.is_empty() && tab == ConnectCatalogTab::Popular && !is_popular_integration(item)
            {
                return false;
            }
            if tokens.is_empty() {
                return true;
            }
            let aliases = provider_search_aliases(&item.id);
            let desc = item.description.as_deref().unwrap_or("");
            let method_labels: String = item
                .methods
                .iter()
                .map(|m| format!("{} {}", m.id, m.label))
                .collect::<Vec<_>>()
                .join(" ");
            let haystack = format!(
                "{} {} {} {} {}",
                item.id, item.name, desc, aliases, method_labels
            )
            .to_ascii_lowercase();
            tokens.iter().all(|tok| haystack.contains(tok))
        })
        .collect()
}

/// Returns a concise localized label for an `IntegrationConnectMethodKind`.
pub fn method_kind_badge(kind: IntegrationConnectMethodKind, lang: &str) -> &'static str {
    let is_zh = lang.starts_with("zh");
    match kind {
        IntegrationConnectMethodKind::OAuth => "OAuth",
        IntegrationConnectMethodKind::Key => {
            if is_zh {
                "API 密钥"
            } else {
                "API Key"
            }
        }
        IntegrationConnectMethodKind::External => {
            if is_zh {
                "外部凭据"
            } else {
                "External"
            }
        }
        IntegrationConnectMethodKind::Command => {
            if is_zh {
                "命令认证"
            } else {
                "Command"
            }
        }
        IntegrationConnectMethodKind::Env => {
            if is_zh {
                "环境变量"
            } else {
                "Env"
            }
        }
    }
}

/// Purely detects whether `server_url` points to a non-loopback remote host.
pub fn is_remote_server_url(server_url: &str) -> bool {
    let trimmed = server_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    !matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
}

/// Detects whether the desktop runtime is connecting to a remote/SSH backend where local loopback
/// OAuth callbacks cannot reach the server directly and the Paste Redirect URL drawer should
/// auto-expand (`ConnectMachine::should_auto_expand_paste()`).
pub fn is_remote_environment(server_url: &str) -> bool {
    let in_ssh_session = std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some()
        || std::env::var_os("SSH_TTY").is_some();
    in_ssh_session || is_remote_server_url(server_url)
}
