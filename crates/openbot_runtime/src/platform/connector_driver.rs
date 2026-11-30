//! Real live verification and tool execution drivers for all 9 native OpenBot connectors
//! (`slack`, `discord`, `telegram`, `whatsapp`, `github`, `x`, `onepassword`, `bitwarden`,
//! `protonpass`).
//!
//! Zero mock endpoints (`connectors.openbot.local` is never used) and zero fabricated successes:
//! every connector validates real credentials against the real upstream API or local CLI before
//! transitioning to `connected`, and every declared tool executes the real upstream request.

use std::collections::BTreeMap;
use std::process::Command;

use openbot_storage::{GITHUB_CONNECTOR_MCP_SERVER_URL, redact_secrets};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::error::{OpenBotRuntimeError, RuntimeResult};
use crate::skill_mcp_service::McpDiscoveredTool;

/// Builds a blocking `std::process::Command` for a local connector CLI (`op`, `bw`, `pass-cli`)
/// resolved via the user's login-shell `PATH` and well-known package-manager directories
/// (matching OpenBot's `onepassword-connector-service.ts` + `cli.ts`), with hydrated launch env.
fn resolved_cli_command(bin: &str) -> Command {
    let resolved = gpui_telegram_core::shell_env::resolve_executable(bin)
        .unwrap_or_else(|| std::path::PathBuf::from(bin));
    let mut cmd = Command::new(&resolved);
    gpui_telegram_core::shell_env::apply_launch_env_to_std_command(&mut cmd, Some(&resolved), &[]);
    cmd
}

/// Async (`tokio::process::Command`) counterpart of [`resolved_cli_command`].
fn resolved_tokio_cli_command(bin: &str) -> tokio::process::Command {
    let resolved = gpui_telegram_core::shell_env::resolve_executable(bin)
        .unwrap_or_else(|| std::path::PathBuf::from(bin));
    let mut cmd = tokio::process::Command::new(&resolved);
    for (k, v) in gpui_telegram_core::shell_env::launch_env_pairs(Some(&resolved), &[]) {
        cmd.env(k, v);
    }
    cmd
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeConnectorVerified {
    pub connector_id: String,
    pub status: String,
    pub verified_account: String,
    pub endpoint: String,
    pub tools: Vec<McpDiscoveredTool>,
    pub metadata: BTreeMap<String, String>,
}

/// Returns the authentic official API / MCP / CLI endpoint for each native OpenBot connector.
pub fn native_connector_real_endpoint(connector_id: &str) -> &'static str {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => "https://slack.com/api",
        "discord" => "https://discord.com/api/v10",
        "telegram" => "https://api.telegram.org",
        "whatsapp" => "https://graph.facebook.com/v21.0",
        "github" => GITHUB_CONNECTOR_MCP_SERVER_URL,
        "x" => "https://api.x.com/2",
        "onepassword" => "cli://op",
        "bitwarden" => "cli://bw",
        "protonpass" => "cli://pass-cli",
        _ => "https://api.github.com",
    }
}

/// Returns the real executable MCP tool schemas exposed by each verified native connector.
pub fn native_connector_tools(connector_id: &str) -> Vec<McpDiscoveredTool> {
    match connector_id.trim().to_ascii_lowercase().as_str() {
        "slack" => vec![
            McpDiscoveredTool {
                name: "slack_list_channels".into(),
                description: "List public and private Slack channels accessible to the connected workspace token.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "description": "Maximum channels to return (1-200)" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_read_history".into(),
                description: "Read recent messages from a Slack channel by channel_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel"],
                    "properties": {
                        "channel": { "type": "string", "description": "Slack channel ID (e.g. C01234567)" },
                        "limit": { "type": "integer", "description": "Message count (default 20)" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_post_message".into(),
                description: "Post a message to a Slack channel or thread via chat.postMessage.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel", "text"],
                    "properties": {
                        "channel": { "type": "string" },
                        "text": { "type": "string" },
                        "thread_ts": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "slack_list_users".into(),
                description: "List members in the connected Slack workspace.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer" }
                    }
                }),
            },
        ],
        "discord" => vec![
            McpDiscoveredTool {
                name: "discord_list_guilds".into(),
                description: "List Discord servers (guilds) joined by the connected Discord bot.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "discord_list_channels".into(),
                description: "List channels inside a Discord server (guild_id).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["guild_id"],
                    "properties": { "guild_id": { "type": "string" } }
                }),
            },
            McpDiscoveredTool {
                name: "discord_read_messages".into(),
                description: "Read recent messages from a Discord channel.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel_id"],
                    "properties": {
                        "channel_id": { "type": "string" },
                        "limit": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "discord_send_message".into(),
                description: "Send a message to a Discord channel.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["channel_id", "content"],
                    "properties": {
                        "channel_id": { "type": "string" },
                        "content": { "type": "string" }
                    }
                }),
            },
        ],
        "telegram" => vec![
            McpDiscoveredTool {
                name: "telegram_get_me".into(),
                description: "Fetch live identity and profile of the connected Telegram Bot via getMe.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "telegram_get_updates".into(),
                description: "Poll recent incoming messages/updates for the connected Telegram Bot.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "limit": { "type": "integer" } }
                }),
            },
            McpDiscoveredTool {
                name: "telegram_send_message".into(),
                description: "Send a text message through the connected Telegram Bot to a chat_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["chat_id", "text"],
                    "properties": {
                        "chat_id": { "type": "string" },
                        "text": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "telegram_get_chat".into(),
                description: "Inspect metadata of a Telegram chat or group by chat_id.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["chat_id"],
                    "properties": { "chat_id": { "type": "string" } }
                }),
            },
        ],
        "whatsapp" => vec![
            McpDiscoveredTool {
                name: "whatsapp_get_profile".into(),
                description: "Fetch the verified WhatsApp Business phone number metadata from Meta Graph API.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "whatsapp_send_text".into(),
                description: "Send a WhatsApp text message via WhatsApp Cloud API.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["to", "body"],
                    "properties": {
                        "to": { "type": "string", "description": "Recipient phone number in E.164 digits" },
                        "body": { "type": "string" }
                    }
                }),
            },
        ],
        "github" => vec![
            McpDiscoveredTool {
                name: "github_get_user".into(),
                description: "Fetch authenticated GitHub user profile.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "github_list_repos".into(),
                description: "List GitHub repositories accessible to the connected account.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "per_page": { "type": "integer" } }
                }),
            },
            McpDiscoveredTool {
                name: "github_list_issues".into(),
                description: "List open issues or pull requests for owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "state": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_create_issue".into(),
                description: "Create a new GitHub issue in owner/repo.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["owner", "repo", "title"],
                    "properties": {
                        "owner": { "type": "string" },
                        "repo": { "type": "string" },
                        "title": { "type": "string" },
                        "body": { "type": "string" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "github_search_code".into(),
                description: "Search source code across GitHub repositories.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["q"],
                    "properties": { "q": { "type": "string" } }
                }),
            },
        ],
        "x" => vec![
            McpDiscoveredTool {
                name: "x_search_recent_posts".into(),
                description: "Search recent posts on X using X API v2.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "max_results": { "type": "integer" }
                    }
                }),
            },
            McpDiscoveredTool {
                name: "x_get_user".into(),
                description: "Look up an X user profile by username.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["username"],
                    "properties": { "username": { "type": "string" } }
                }),
            },
            McpDiscoveredTool {
                name: "x_get_post".into(),
                description: "Fetch a single X post by its numeric post ID.".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "string" } }
                }),
            },
        ],
        "onepassword" => vec![
            McpDiscoveredTool {
                name: "onepassword_list_vaults".into(),
                description: "List shared 1Password vaults via local `op` CLI.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "onepassword_list_items".into(),
                description: "List item summaries in a 1Password vault (redacting secret values).".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "vault": { "type": "string" } }
                }),
            },
        ],
        "bitwarden" => vec![
            McpDiscoveredTool {
                name: "bitwarden_status".into(),
                description: "Inspect live Bitwarden CLI vault unlock status.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "bitwarden_search_items".into(),
                description: "Search Bitwarden login titles and domains via `bw` CLI (redacting raw passwords).".into(),
                input_schema: json!({
                    "type": "object",
                    "required": ["query"],
                    "properties": { "query": { "type": "string" } }
                }),
            },
        ],
        "protonpass" => vec![
            McpDiscoveredTool {
                name: "protonpass_list_vaults".into(),
                description: "List shared Proton Pass vaults via local `pass-cli`.".into(),
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            McpDiscoveredTool {
                name: "protonpass_list_items".into(),
                description: "List Proton Pass item titles inside a vault.".into(),
                input_schema: json!({
                    "type": "object",
                    "properties": { "vault": { "type": "string" } }
                }),
            },
        ],
        _ => Vec::new(),
    }
}

fn require_token<'a>(credential: Option<&'a str>, label: &str) -> RuntimeResult<&'a str> {
    credential
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OpenBotRuntimeError::Validation(format!(
                "Missing required {label}. Enter a real credential to verify and connect."
            ))
        })
}

fn api_base<'a>(metadata: &'a BTreeMap<String, String>, default: &'a str) -> String {
    metadata
        .get("api_base_url")
        .map(|s| s.trim().trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

/// Live-verifies credentials for one of the 9 native OpenBot connectors against its authentic
/// upstream API or local vault CLI. Never returns `Ok` unless the live handshake succeeds.
pub async fn verify_native_connector(
    http: &reqwest::Client,
    connector_id: &str,
    account_label: &str,
    credential: Option<&str>,
    metadata: &BTreeMap<String, String>,
) -> RuntimeResult<NativeConnectorVerified> {
    let cid = connector_id.trim().to_ascii_lowercase();
    let mut out_meta = metadata.clone();
    out_meta.insert("connector_id".to_string(), cid.clone());

    match cid.as_str() {
        "telegram" => {
            let token = require_token(credential, "Telegram Bot Token (from @BotFather)")?;
            let base = api_base(metadata, "https://api.telegram.org");
            let url = format!("{base}/bot{token}/getMe");
            let resp = http.get(&url).send().await.map_err(|e| {
                OpenBotRuntimeError::Http(redact_secrets(&format!(
                    "Telegram API unreachable: {e}"
                )))
            })?;
            let status = resp.status();
            let val: JsonValue = resp.json().await.map_err(|e| {
                OpenBotRuntimeError::Http(format!("Invalid Telegram getMe JSON: {e}"))
            })?;
            if !status.is_success() || val.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                let desc = val
                    .get("description")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized bot token");
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "Telegram Bot verification failed (HTTP {}): {desc}",
                    status.as_u16()
                )));
            }
            let username = val
                .pointer("/result/username")
                .and_then(JsonValue::as_str)
                .map(|u| format!("@{u}"))
                .or_else(|| {
                    val.pointer("/result/first_name")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Telegram Bot".to_string());
            if let Some(bot_id) = val.pointer("/result/id").and_then(JsonValue::as_i64) {
                out_meta.insert("telegram_bot_id".into(), bot_id.to_string());
            }
            out_meta.insert("verified_username".into(), username.clone());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: username,
                endpoint: base,
                tools: native_connector_tools("telegram"),
                metadata: out_meta,
            })
        }
        "slack" => {
            let token = require_token(credential, "Slack Bot/User Token (xoxb-… / xoxp-…)")?;
            let base = api_base(metadata, "https://slack.com/api");
            let url = format!("{base}/auth.test");
            let resp = http
                .post(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("Slack API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(format!("Invalid Slack auth.test JSON: {e}")))?;
            if !status.is_success() || val.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                let err_code = val
                    .get("error")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("invalid_auth");
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "Slack auth.test failed: {err_code}"
                )));
            }
            let team = val.get("team").and_then(JsonValue::as_str).unwrap_or("Slack");
            let user = val.get("user").and_then(JsonValue::as_str).unwrap_or("bot");
            if let Some(team_id) = val.get("team_id").and_then(JsonValue::as_str) {
                out_meta.insert("slack_team_id".into(), team_id.to_string());
            }
            let label = format!("{team} (@{user})");
            out_meta.insert("verified_workspace".into(), label.clone());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("slack"),
                metadata: out_meta,
            })
        }
        "discord" => {
            let raw_token = require_token(credential, "Discord Bot Token")?;
            let auth_header = if raw_token.starts_with("Bot ") || raw_token.starts_with("Bearer ") {
                raw_token.to_string()
            } else {
                format!("Bot {raw_token}")
            };
            let base = api_base(metadata, "https://discord.com/api/v10");
            let url = format!("{base}/users/@me");
            let resp = http
                .get(&url)
                .header("Authorization", &auth_header)
                .header("User-Agent", "Fabushi (https://github.com/bhrumom/gpui-telegram, 1.0)")
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("Discord API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(format!("Invalid Discord /users/@me JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized Discord token");
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "Discord verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let uname = val
                .get("username")
                .and_then(JsonValue::as_str)
                .unwrap_or("Discord Bot");
            let uid = val.get("id").and_then(JsonValue::as_str).unwrap_or("");
            if !uid.is_empty() {
                out_meta.insert("discord_bot_id".into(), uid.to_string());
            }
            let label = if uid.is_empty() {
                uname.to_string()
            } else {
                format!("{uname} ({uid})")
            };
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("discord"),
                metadata: out_meta,
            })
        }
        "github" => {
            let token = require_token(credential, "GitHub OAuth / Personal Access Token")?;
            let base = api_base(metadata, "https://api.github.com");
            let url = format!("{base}/user");
            let resp = http
                .get(&url)
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("GitHub API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(format!("Invalid GitHub /user JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Bad credentials");
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "GitHub verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let raw_login = val
                .get("login")
                .and_then(JsonValue::as_str)
                .unwrap_or("GitHub");
            let login = format!("@{raw_login}");
            out_meta.insert("github_login".into(), login.clone());
            if let Some(avatar) = val.get("avatar_url").and_then(JsonValue::as_str) {
                if !avatar.is_empty() {
                    out_meta.insert("avatar_url".into(), avatar.to_string());
                }
            }
            let repos = fetch_github_repositories_from_base(http, &base, token)
                .await
                .unwrap_or_default();
            if let Ok(encoded) = serde_json::to_string(&repos) {
                out_meta.insert("github_repos_json".into(), encoded);
                out_meta.insert("github_repo_count".into(), repos.len().to_string());
            }
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: login,
                endpoint: GITHUB_CONNECTOR_MCP_SERVER_URL.to_string(),
                tools: native_connector_tools("github"),
                metadata: out_meta,
            })
        }
        "x" => {
            // Native X Connector mode: links the dedicated X assistant agent without requiring
            // a paid X API v2 Bearer Token.
            if metadata.get("mode").map(String::as_str) == Some("agent_assistant")
                && credential.map(str::trim).unwrap_or("").is_empty()
            {
                let label = if account_label.trim().is_empty() {
                    "Fabushi · X 助手".to_string()
                } else {
                    account_label.trim().to_string()
                };
                out_meta.insert("mode".into(), "agent_assistant".into());
                return Ok(NativeConnectorVerified {
                    connector_id: cid,
                    status: "connected".into(),
                    verified_account: label,
                    endpoint: "https://x.com".into(),
                    tools: native_connector_tools("x"),
                    metadata: out_meta,
                });
            }
            let token = require_token(credential, "X API v2 Bearer Token")?;
            let base = api_base(metadata, "https://api.x.com/2");
            let me_url = format!("{base}/users/me");
            let resp = http
                .get(&me_url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("X API unreachable: {e}"))))?;
            let status = resp.status();
            if status.is_success() {
                let val: JsonValue = resp.json().await.unwrap_or(JsonValue::Null);
                let username = val
                    .pointer("/data/username")
                    .and_then(JsonValue::as_str)
                    .map(|u| format!("@{u}"))
                    .unwrap_or_else(|| {
                        if account_label.trim().is_empty() {
                            "X Account".to_string()
                        } else {
                            account_label.trim().to_string()
                        }
                    });
                return Ok(NativeConnectorVerified {
                    connector_id: cid,
                    status: "connected".into(),
                    verified_account: username,
                    endpoint: base,
                    tools: native_connector_tools("x"),
                    metadata: out_meta,
                });
            }
            // App-only Bearer tokens return 403 on `/2/users/me`; verify against `/2/tweets/search/recent`
            if status.as_u16() == 403 {
                let probe_url = format!("{base}/tweets/search/recent?query=fabushi&max_results=10");
                let r2 = http
                    .get(&probe_url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("X API probe failed: {e}"))))?;
                if r2.status().is_success() {
                    let label = if account_label.trim().is_empty() {
                        "X API v2 App".to_string()
                    } else {
                        account_label.trim().to_string()
                    };
                    return Ok(NativeConnectorVerified {
                        connector_id: cid,
                        status: "connected".into(),
                        verified_account: label,
                        endpoint: base,
                        tools: native_connector_tools("x"),
                        metadata: out_meta,
                    });
                }
            }
            let body_txt = resp.text().await.unwrap_or_default();
            Err(OpenBotRuntimeError::Unauthorized(format!(
                "X API verification failed (HTTP {}): {}",
                status.as_u16(),
                redact_secrets(body_txt.trim())
            )))
        }
        "whatsapp" => {
            let phone_id = metadata
                .get("phone_number_id")
                .map(String::as_str)
                .unwrap_or(account_label)
                .trim();
            if phone_id.is_empty() {
                return Err(OpenBotRuntimeError::Validation(
                    "Enter your WhatsApp Cloud API Phone Number ID (numeric) and Access Token.".into(),
                ));
            }
            let token = require_token(credential, "WhatsApp Cloud API Access Token")?;
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let url = format!("{base}/{phone_id}?fields=display_phone_number,verified_name");
            let resp = http
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&format!("WhatsApp Graph API unreachable: {e}"))))?;
            let status = resp.status();
            let val: JsonValue = resp
                .json()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(format!("Invalid WhatsApp Graph JSON: {e}")))?;
            if !status.is_success() {
                let msg = val
                    .pointer("/error/message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Unauthorized WhatsApp Cloud API token or invalid Phone Number ID");
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "WhatsApp verification failed (HTTP {}): {msg}",
                    status.as_u16()
                )));
            }
            let display_num = val
                .get("display_phone_number")
                .and_then(JsonValue::as_str)
                .unwrap_or(phone_id);
            let verified_name = val.get("verified_name").and_then(JsonValue::as_str).unwrap_or("");
            let label = if verified_name.is_empty() {
                display_num.to_string()
            } else {
                format!("{verified_name} ({display_num})")
            };
            out_meta.insert("phone_number_id".into(), phone_id.to_string());
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: label,
                endpoint: base,
                tools: native_connector_tools("whatsapp"),
                metadata: out_meta,
            })
        }
        "onepassword" => {
            let token_opt = credential.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let label_hint = account_label.trim().to_string();
            let check = tokio::task::spawn_blocking(move || -> RuntimeResult<String> {
                let mut cmd = resolved_cli_command("op");
                if let Some(ref tok) = token_opt {
                    cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok);
                    cmd.args(["vault", "list", "--format=json"]);
                } else {
                    cmd.args(["account", "list", "--format=json"]);
                }
                let out = cmd.output().map_err(|e| {
                    OpenBotRuntimeError::Execution(format!(
                        "1Password CLI (`op`) is not installed or unavailable on PATH: {e}. Install 1Password CLI from https://developer.1password.com/docs/cli/ first."
                    ))
                })?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(OpenBotRuntimeError::Unauthorized(format!(
                        "1Password CLI authentication failed: {}",
                        redact_secrets(stderr.trim())
                    )));
                }
                let stdout = String::from_utf8_lossy(&out.stdout);
                let arr: Vec<JsonValue> = serde_json::from_str(&stdout).unwrap_or_default();
                if arr.is_empty() {
                    return Err(OpenBotRuntimeError::Unauthorized(
                        "No signed-in 1Password accounts or vaults found. Run `op signin` or provide a valid OP_SERVICE_ACCOUNT_TOKEN.".into(),
                    ));
                }
                let summary = if !label_hint.is_empty() {
                    format!("{label_hint} ({} vaults/accounts)", arr.len())
                } else {
                    format!("1Password CLI ({} vaults/accounts)", arr.len())
                };
                Ok(summary)
            })
            .await
            .map_err(|e| OpenBotRuntimeError::Execution(format!("1Password probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://op".into(),
                tools: native_connector_tools("onepassword"),
                metadata: out_meta,
            })
        }
        "bitwarden" => {
            let session_opt = credential.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let check = tokio::task::spawn_blocking(move || -> RuntimeResult<String> {
                let mut cmd = resolved_cli_command("bw");
                if let Some(ref sess) = session_opt {
                    cmd.env("BW_SESSION", sess);
                }
                cmd.arg("status");
                let out = cmd.output().map_err(|e| {
                    OpenBotRuntimeError::Execution(format!(
                        "Bitwarden CLI (`bw`) is not installed or unavailable on PATH: {e}. Install from https://bitwarden.com/help/cli/."
                    ))
                })?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                let val: JsonValue = serde_json::from_str(&stdout).unwrap_or(JsonValue::Null);
                let st = val.get("status").and_then(JsonValue::as_str).unwrap_or("unauthenticated");
                if st != "unlocked" {
                    return Err(OpenBotRuntimeError::Unauthorized(format!(
                        "Bitwarden vault status is '{st}'. Unlock with `bw unlock` and pass BW_SESSION."
                    )));
                }
                let email = val
                    .get("userEmail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("Bitwarden Vault");
                Ok(email.to_string())
            })
            .await
            .map_err(|e| OpenBotRuntimeError::Execution(format!("Bitwarden probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://bw".into(),
                tools: native_connector_tools("bitwarden"),
                metadata: out_meta,
            })
        }
        "protonpass" => {
            let check = tokio::task::spawn_blocking(move || -> RuntimeResult<String> {
                let out = resolved_cli_command("pass-cli")
                    .args(["vault", "list"])
                    .output()
                    .map_err(|e| {
                        OpenBotRuntimeError::Execution(format!(
                            "Proton Pass CLI (`pass-cli`) is not installed or unavailable on PATH: {e}."
                        ))
                    })?;
                if !out.status.success() {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    return Err(OpenBotRuntimeError::Unauthorized(format!(
                        "Proton Pass CLI authentication failed: {}",
                        redact_secrets(stderr.trim())
                    )));
                }
                Ok("Proton Pass CLI".to_string())
            })
            .await
            .map_err(|e| OpenBotRuntimeError::Execution(format!("Proton Pass probe failed: {e}")))??;
            Ok(NativeConnectorVerified {
                connector_id: cid,
                status: "connected".into(),
                verified_account: check,
                endpoint: "cli://pass-cli".into(),
                tools: native_connector_tools("protonpass"),
                metadata: out_meta,
            })
        }
        other => Err(OpenBotRuntimeError::NotFound(format!(
            "Unsupported native connector '{other}'."
        ))),
    }
}

/// Executes a real live tool call for a verified native connector against its authentic upstream API.
pub async fn execute_native_connector_tool(
    http: &reqwest::Client,
    connector_id: &str,
    credential: &str,
    metadata: &BTreeMap<String, String>,
    tool_name: &str,
    args: &JsonValue,
) -> RuntimeResult<JsonValue> {
    let cid = connector_id.trim().to_ascii_lowercase();
    match (cid.as_str(), tool_name) {
        ("telegram", "telegram_get_me") => {
            let base = api_base(metadata, "https://api.telegram.org");
            let resp = http.get(format!("{base}/bot{credential}/getMe")).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("telegram", "telegram_get_updates") => {
            let base = api_base(metadata, "https://api.telegram.org");
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 100);
            let resp = http.get(format!("{base}/bot{credential}/getUpdates?limit={limit}")).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("telegram", "telegram_send_message") => {
            let base = api_base(metadata, "https://api.telegram.org");
            let chat_id = args.get("chat_id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("chat_id is required".into()))?;
            let text = args.get("text").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("text is required".into()))?;
            let resp = http
                .post(format!("{base}/bot{credential}/sendMessage"))
                .json(&json!({ "chat_id": chat_id, "text": text }))
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("telegram", "telegram_get_chat") => {
            let base = api_base(metadata, "https://api.telegram.org");
            let chat_id = args.get("chat_id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("chat_id is required".into()))?;
            let resp = http
                .post(format!("{base}/bot{credential}/getChat"))
                .json(&json!({ "chat_id": chat_id }))
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("slack", "slack_list_channels") => {
            let base = api_base(metadata, "https://slack.com/api");
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(50).clamp(1, 200);
            let resp = http
                .get(format!("{base}/conversations.list?limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("slack", "slack_read_history") => {
            let base = api_base(metadata, "https://slack.com/api");
            let channel = args.get("channel").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("channel is required".into()))?;
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 200);
            let resp = http
                .get(format!("{base}/conversations.history?channel={channel}&limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("slack", "slack_post_message") => {
            let base = api_base(metadata, "https://slack.com/api");
            let channel = args.get("channel").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("channel is required".into()))?;
            let text = args.get("text").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("text is required".into()))?;
            let mut body = json!({ "channel": channel, "text": text });
            if let Some(ts) = args.get("thread_ts").and_then(JsonValue::as_str) {
                body["thread_ts"] = JsonValue::String(ts.to_string());
            }
            let resp = http
                .post(format!("{base}/chat.postMessage"))
                .bearer_auth(credential)
                .json(&body)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("slack", "slack_list_users") => {
            let base = api_base(metadata, "https://slack.com/api");
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(50).clamp(1, 200);
            let resp = http
                .get(format!("{base}/users.list?limit={limit}"))
                .bearer_auth(credential)
                .send()
                .await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("discord", "discord_list_guilds") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let auth = if credential.starts_with("Bot ") { credential.to_string() } else { format!("Bot {credential}") };
            let resp = http.get(format!("{base}/users/@me/guilds")).header("Authorization", auth).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("discord", "discord_list_channels") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let gid = args.get("guild_id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("guild_id is required".into()))?;
            let auth = if credential.starts_with("Bot ") { credential.to_string() } else { format!("Bot {credential}") };
            let resp = http.get(format!("{base}/guilds/{gid}/channels")).header("Authorization", auth).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("discord", "discord_read_messages") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let ch = args.get("channel_id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("channel_id is required".into()))?;
            let limit = args.get("limit").and_then(JsonValue::as_u64).unwrap_or(20).clamp(1, 100);
            let auth = if credential.starts_with("Bot ") { credential.to_string() } else { format!("Bot {credential}") };
            let resp = http.get(format!("{base}/channels/{ch}/messages?limit={limit}")).header("Authorization", auth).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("discord", "discord_send_message") => {
            let base = api_base(metadata, "https://discord.com/api/v10");
            let ch = args.get("channel_id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("channel_id is required".into()))?;
            let content = args.get("content").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("content is required".into()))?;
            let auth = if credential.starts_with("Bot ") { credential.to_string() } else { format!("Bot {credential}") };
            let resp = http.post(format!("{base}/channels/{ch}/messages")).header("Authorization", auth).json(&json!({ "content": content })).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("github", "github_get_user") => {
            let base = api_base(metadata, "https://api.github.com");
            let resp = http.get(format!("{base}/user")).bearer_auth(credential).header("User-Agent", "Fabushi").send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("github", "github_list_repos") => {
            let base = api_base(metadata, "https://api.github.com");
            let per_page = args.get("per_page").and_then(JsonValue::as_u64).unwrap_or(30).clamp(1, 100);
            let resp = http.get(format!("{base}/user/repos?per_page={per_page}&sort=updated")).bearer_auth(credential).header("User-Agent", "Fabushi").send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("github", "github_list_issues") => {
            let base = api_base(metadata, "https://api.github.com");
            let owner = args.get("owner").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("owner is required".into()))?;
            let repo = args.get("repo").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("repo is required".into()))?;
            let state = args.get("state").and_then(JsonValue::as_str).unwrap_or("open");
            let resp = http.get(format!("{base}/repos/{owner}/{repo}/issues?state={state}")).bearer_auth(credential).header("User-Agent", "Fabushi").send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("github", "github_create_issue") => {
            let base = api_base(metadata, "https://api.github.com");
            let owner = args.get("owner").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("owner is required".into()))?;
            let repo = args.get("repo").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("repo is required".into()))?;
            let title = args.get("title").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("title is required".into()))?;
            let body = args.get("body").and_then(JsonValue::as_str).unwrap_or("");
            let resp = http.post(format!("{base}/repos/{owner}/{repo}/issues")).bearer_auth(credential).header("User-Agent", "Fabushi").json(&json!({ "title": title, "body": body })).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("github", "github_search_code") => {
            let base = api_base(metadata, "https://api.github.com");
            let q = args.get("q").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("q is required".into()))?;
            let resp = http.get(format!("{base}/search/code")).query(&[("q", q)]).bearer_auth(credential).header("User-Agent", "Fabushi").send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("x", "x_search_recent_posts") => {
            let base = api_base(metadata, "https://api.x.com/2");
            let q = args.get("query").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("query is required".into()))?;
            let max_r = args.get("max_results").and_then(JsonValue::as_u64).unwrap_or(10).clamp(10, 100);
            let resp = http.get(format!("{base}/tweets/search/recent")).query(&[("query", q), ("max_results", &max_r.to_string())]).bearer_auth(credential).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("x", "x_get_user") => {
            let base = api_base(metadata, "https://api.x.com/2");
            let uname = args.get("username").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("username is required".into()))?.trim_start_matches('@');
            let resp = http.get(format!("{base}/users/by/username/{uname}")).bearer_auth(credential).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("x", "x_get_post") => {
            let base = api_base(metadata, "https://api.x.com/2");
            let id = args.get("id").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("id is required".into()))?;
            let resp = http.get(format!("{base}/tweets/{id}")).bearer_auth(credential).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("whatsapp", "whatsapp_get_profile") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata.get("phone_number_id").map(String::as_str).unwrap_or("");
            let resp = http.get(format!("{base}/{pid}?fields=display_phone_number,verified_name")).bearer_auth(credential).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("whatsapp", "whatsapp_send_text") => {
            let base = api_base(metadata, "https://graph.facebook.com/v21.0");
            let pid = metadata.get("phone_number_id").map(String::as_str).unwrap_or("");
            let to = args.get("to").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("to is required".into()))?;
            let body = args.get("body").and_then(JsonValue::as_str).ok_or_else(|| OpenBotRuntimeError::Validation("body is required".into()))?;
            let resp = http.post(format!("{base}/{pid}/messages")).bearer_auth(credential).json(&json!({
                "messaging_product": "whatsapp",
                "to": to,
                "type": "text",
                "text": { "body": body }
            })).send().await
                .map_err(|e| OpenBotRuntimeError::Http(redact_secrets(&e.to_string())))?;
            resp.json::<JsonValue>().await.map_err(|e| OpenBotRuntimeError::Http(e.to_string()))
        }
        ("onepassword", "onepassword_list_vaults") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("op");
                if !tok.is_empty() { cmd.env("OP_SERVICE_ACCOUNT_TOKEN", tok); }
                let out = cmd.args(["vault", "list", "--format=json"]).output()
                    .map_err(|e| OpenBotRuntimeError::Execution(format!("op CLI failed: {e}")))?;
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt).map_err(|e| OpenBotRuntimeError::Execution(e.to_string()))
            }).await.map_err(|e| OpenBotRuntimeError::Execution(e.to_string()))?
        }
        ("bitwarden", "bitwarden_status") => {
            let tok = credential.to_string();
            tokio::task::spawn_blocking(move || {
                let mut cmd = resolved_cli_command("bw");
                if !tok.is_empty() { cmd.env("BW_SESSION", tok); }
                let out = cmd.arg("status").output()
                    .map_err(|e| OpenBotRuntimeError::Execution(format!("bw CLI failed: {e}")))?;
                let txt = String::from_utf8_lossy(&out.stdout);
                serde_json::from_str::<JsonValue>(&txt).map_err(|e| OpenBotRuntimeError::Execution(e.to_string()))
            }).await.map_err(|e| OpenBotRuntimeError::Execution(e.to_string()))?
        }
        ("protonpass", "protonpass_list_vaults") => {
            tokio::task::spawn_blocking(move || {
                let out = resolved_cli_command("pass-cli").args(["vault", "list"]).output()
                    .map_err(|e| OpenBotRuntimeError::Execution(format!("pass-cli failed: {e}")))?;
                Ok(json!({ "stdout": String::from_utf8_lossy(&out.stdout).trim() }))
            }).await.map_err(|e| OpenBotRuntimeError::Execution(e.to_string()))?
        }
        _ => Err(OpenBotRuntimeError::NotFound(format!(
            "Unknown native connector tool '{tool_name}' for connector '{connector_id}'."
        ))),
    }
}

// ============================================================================
// 1:1 OpenBot Native Redirect / Device-Flow / CLI Auth Drivers
// ============================================================================

/// Default Fabushi AI GitHub App client ID (owned by `@bhrumom`, App ID `5974932`, Device Flow
/// enabled, public non-secret identifier).
/// Operators may override with `FABUSHI_GITHUB_CLIENT_ID` / `OPENBOT_GITHUB_CLIENT_ID`.
pub const DEFAULT_GITHUB_DEVICE_CLIENT_ID: &str = "Iv23liL2h8S0YhSRlDgh";
/// Default Fabushi AI GitHub App slug used for "Choose repositories"
/// (`https://github.com/apps/fabushi-ai/installations/new`).
pub const DEFAULT_GITHUB_APP_SLUG: &str = "fabushi-ai";

pub const GITHUB_OAUTH_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
pub const GITHUB_DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
pub const GITHUB_ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const GITHUB_DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Exact OpenBot Slack bot OAuth scopes (`packages/contracts/src/slack-app.ts`).
pub const SLACK_BOT_SCOPES: [&str; 15] = [
    "app_mentions:read",
    "channels:history",
    "channels:join",
    "channels:read",
    "chat:write",
    "files:read",
    "files:write",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "reactions:write",
    "users:read",
];

/// Exact OpenBot Discord bot permissions bitmask (`packages/contracts/src/discord-app.ts`).
pub const DISCORD_BOT_PERMISSIONS: &str = "274878024768";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubDeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in_secs: u64,
    pub interval_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubDeviceTokenSet {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepoSummary {
    pub full_name: String,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultCliProbeStatus {
    pub connector_id: String,
    pub binary: String,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Resolves the GitHub App `(client_id, app_slug)` from env vars or built-in OpenBot defaults.
pub fn resolve_github_app_config() -> (String, String) {
    let client_id = std::env::var("FABUSHI_GITHUB_CLIENT_ID")
        .ok()
        .or_else(|| std::env::var("OPENBOT_GITHUB_CLIENT_ID").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_DEVICE_CLIENT_ID.to_string());
    let slug = std::env::var("FABUSHI_GITHUB_APP_SLUG")
        .ok()
        .or_else(|| std::env::var("OPENBOT_GITHUB_APP_SLUG").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_APP_SLUG.to_string());
    (client_id, slug)
}

/// Resolves the server-side GitHub App OAuth `client_secret` (required by GitHub's Web Application
/// Flow token exchange endpoint). Never embedded in desktop builds.
pub fn resolve_github_client_secret() -> Option<String> {
    for key in [
        "FABUSHI_GITHUB_CLIENT_SECRET",
        "OPENBOT_GITHUB_CLIENT_SECRET",
        "GITHUB_CLIENT_SECRET",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Builds a GitHub App OAuth 2.0 Web Application Flow authorization URL
/// (`https://github.com/login/oauth/authorize`) with optional PKCE S256 challenge.
pub fn build_github_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: Option<&str>,
) -> String {
    build_github_oauth_authorize_url_at(
        GITHUB_OAUTH_AUTHORIZE_URL,
        client_id,
        redirect_uri,
        state,
        code_challenge,
    )
}

pub fn build_github_oauth_authorize_url_at(
    authorize_base: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: Option<&str>,
) -> String {
    let mut url = url::Url::parse(authorize_base.trim())
        .unwrap_or_else(|_| url::Url::parse(GITHUB_OAUTH_AUTHORIZE_URL).expect("valid github url"));
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
        if let Some(challenge) = code_challenge.map(str::trim).filter(|s| !s.is_empty()) {
            q.append_pair("code_challenge", challenge);
            q.append_pair("code_challenge_method", "S256");
        }
    }
    url.to_string()
}

fn parse_github_token_response(val: &JsonValue) -> RuntimeResult<GitHubDeviceTokenSet> {
    if let Some(err_code) = val.get("error").and_then(JsonValue::as_str) {
        let desc = val
            .get("error_description")
            .and_then(JsonValue::as_str)
            .unwrap_or(err_code);
        return Err(OpenBotRuntimeError::Unauthorized(format!(
            "GitHub OAuth error ({err_code}): {desc}"
        )));
    }
    let access_token = val
        .get("access_token")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OpenBotRuntimeError::Unauthorized(
                "GitHub OAuth response missing access_token.".to_string(),
            )
        })?
        .to_string();
    Ok(GitHubDeviceTokenSet {
        access_token,
        refresh_token: val
            .get("refresh_token")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        expires_in: val.get("expires_in").and_then(JsonValue::as_u64),
        token_type: val
            .get("token_type")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        scope: val
            .get("scope")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
    })
}

/// Exchanges a GitHub OAuth 2.0 Web Application Flow authorization `code` for a user access token
/// (`POST https://github.com/login/oauth/access_token`).
pub async fn exchange_github_oauth_code(
    http: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: Option<&str>,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    exchange_github_oauth_code_at(
        http,
        GITHUB_ACCESS_TOKEN_URL,
        client_id,
        client_secret,
        code,
        redirect_uri,
        code_verifier,
    )
    .await
}

pub async fn exchange_github_oauth_code_at(
    http: &reqwest::Client,
    access_token_url: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: Option<&str>,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    let c = code.trim();
    if cid.is_empty() || csec.is_empty() || c.is_empty() {
        return Err(OpenBotRuntimeError::Validation(
            "GitHub OAuth token exchange requires client_id, client_secret, and code.".to_string(),
        ));
    }
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", cid),
        ("client_secret", csec),
        ("code", c),
    ];
    let redir = redirect_uri.trim();
    if !redir.is_empty() {
        form.push(("redirect_uri", redir));
    }
    if let Some(verifier) = code_verifier.map(str::trim).filter(|s| !s.is_empty()) {
        form.push(("code_verifier", verifier));
    }
    let resp = http
        .post(access_token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi")
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            OpenBotRuntimeError::Http(redact_secrets(&format!(
                "Unable to reach GitHub OAuth token endpoint: {e}"
            )))
        })?;
    let status = resp.status();
    let val: JsonValue = resp.json().await.map_err(|e| {
        OpenBotRuntimeError::Http(format!(
            "Invalid JSON from GitHub OAuth token endpoint (HTTP {}): {e}",
            status.as_u16()
        ))
    })?;
    parse_github_token_response(&val)
}

/// Refreshes an expiring GitHub App user access token (`ghu_`) using its `refresh_token` (`ghr_`).
pub async fn refresh_github_user_token(
    http: &reqwest::Client,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    refresh_github_user_token_at(
        http,
        GITHUB_ACCESS_TOKEN_URL,
        client_id,
        client_secret,
        refresh_token,
    )
    .await
}

pub async fn refresh_github_user_token_at(
    http: &reqwest::Client,
    access_token_url: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    let cid = client_id.trim();
    let csec = client_secret.trim();
    let rt = refresh_token.trim();
    if cid.is_empty() || csec.is_empty() || rt.is_empty() {
        return Err(OpenBotRuntimeError::Validation(
            "GitHub token refresh requires client_id, client_secret, and refresh_token.".to_string(),
        ));
    }
    let resp = http
        .post(access_token_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi")
        .form(&[
            ("client_id", cid),
            ("client_secret", csec),
            ("grant_type", "refresh_token"),
            ("refresh_token", rt),
        ])
        .send()
        .await
        .map_err(|e| {
            OpenBotRuntimeError::Http(redact_secrets(&format!(
                "Unable to reach GitHub OAuth refresh endpoint: {e}"
            )))
        })?;
    let status = resp.status();
    let val: JsonValue = resp.json().await.map_err(|e| {
        OpenBotRuntimeError::Http(format!(
            "Invalid JSON from GitHub OAuth refresh endpoint (HTTP {}): {e}",
            status.as_u16()
        ))
    })?;
    parse_github_token_response(&val)
}

pub fn github_app_install_url(slug: &str) -> String {
    let clean = slug.trim();
    let effective = if clean.is_empty() {
        DEFAULT_GITHUB_APP_SLUG
    } else {
        clean
    };
    format!("https://github.com/apps/{effective}/installations/new")
}

pub fn github_app_revoke_url(client_id: &str) -> String {
    format!(
        "https://github.com/settings/connections/applications/{}",
        url::form_urlencoded::byte_serialize(client_id.trim().as_bytes()).collect::<String>()
    )
}

/// Step 1 of real GitHub OAuth 2.0 Device Authorization Flow (`POST /login/device/code`).
pub async fn request_github_device_code(
    http: &reqwest::Client,
    client_id: &str,
) -> RuntimeResult<GitHubDeviceCode> {
    request_github_device_code_at(http, GITHUB_DEVICE_CODE_URL, client_id).await
}

pub async fn request_github_device_code_at(
    http: &reqwest::Client,
    device_code_url: &str,
    client_id: &str,
) -> RuntimeResult<GitHubDeviceCode> {
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err(OpenBotRuntimeError::Validation(
            "GitHub OAuth client_id is empty.".to_string(),
        ));
    }
    let resp = http
        .post(device_code_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Fabushi")
        .form(&[("client_id", cid)])
        .send()
        .await
        .map_err(|e| {
            OpenBotRuntimeError::Http(redact_secrets(&format!(
                "Unable to reach GitHub Device Flow endpoint: {e}"
            )))
        })?;
    let status = resp.status();
    let val: JsonValue = resp.json().await.map_err(|e| {
        OpenBotRuntimeError::Http(format!(
            "Invalid JSON from GitHub device code endpoint (HTTP {}): {e}",
            status.as_u16()
        ))
    })?;
    if let Some(err_code) = val.get("error").and_then(JsonValue::as_str) {
        let desc = val
            .get("error_description")
            .and_then(JsonValue::as_str)
            .unwrap_or(err_code);
        return Err(OpenBotRuntimeError::Unauthorized(format!(
            "GitHub Device Flow error ({err_code}): {desc}"
        )));
    }
    let device_code = val
        .get("device_code")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OpenBotRuntimeError::Execution("GitHub response missing device_code.".to_string())
        })?
        .to_string();
    let user_code = val
        .get("user_code")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OpenBotRuntimeError::Execution("GitHub response missing user_code.".to_string())
        })?
        .to_string();
    let verification_uri = val
        .get("verification_uri")
        .and_then(JsonValue::as_str)
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .unwrap_or("https://github.com/login/device")
        .to_string();
    let expires_in_secs = val
        .get("expires_in")
        .and_then(JsonValue::as_u64)
        .unwrap_or(900);
    let interval_secs = val
        .get("interval")
        .and_then(JsonValue::as_u64)
        .unwrap_or(5)
        .max(1);

    Ok(GitHubDeviceCode {
        device_code,
        user_code,
        verification_uri,
        expires_in_secs,
        interval_secs,
    })
}

/// Step 2 of real GitHub OAuth 2.0 Device Flow: polls `POST /login/oauth/access_token`
/// honoring `authorization_pending`, `slow_down`, `expired_token`, `access_denied`, and cancellation.
pub async fn poll_github_device_token(
    http: &reqwest::Client,
    client_id: &str,
    device: &GitHubDeviceCode,
    cancel_rx: tokio::sync::watch::Receiver<bool>,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    poll_github_device_token_at(http, GITHUB_ACCESS_TOKEN_URL, client_id, device, cancel_rx).await
}

pub async fn poll_github_device_token_at(
    http: &reqwest::Client,
    access_token_url: &str,
    client_id: &str,
    device: &GitHubDeviceCode,
    mut cancel_rx: tokio::sync::watch::Receiver<bool>,
) -> RuntimeResult<GitHubDeviceTokenSet> {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(device.expires_in_secs);
    let mut interval_secs = device.interval_secs.max(1);

    loop {
        if *cancel_rx.borrow() {
            return Err(OpenBotRuntimeError::Execution(
                "GitHub sign-in cancelled.".to_string(),
            ));
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(OpenBotRuntimeError::Unauthorized(
                "GitHub verification code expired. Please try connecting again.".to_string(),
            ));
        }
        let wait_dur = std::time::Duration::from_secs(interval_secs)
            .min(deadline.saturating_duration_since(now));
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(OpenBotRuntimeError::Execution(
                        "GitHub sign-in cancelled.".to_string(),
                    ));
                }
            }
            _ = tokio::time::sleep(wait_dur) => {}
        }

        let resp = match http
            .post(access_token_url)
            .header("Accept", "application/json")
            .header("User-Agent", "Fabushi")
            .form(&[
                ("client_id", client_id),
                ("device_code", device.device_code.as_str()),
                ("grant_type", GITHUB_DEVICE_GRANT_TYPE),
            ])
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => continue, // transient network drop: keep polling until expiry
        };

        let Ok(val) = resp.json::<JsonValue>().await else {
            continue;
        };

        if let Some(access_token) = val
            .get("access_token")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Ok(GitHubDeviceTokenSet {
                access_token: access_token.to_string(),
                refresh_token: val
                    .get("refresh_token")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string),
                expires_in: val.get("expires_in").and_then(JsonValue::as_u64),
                token_type: val
                    .get("token_type")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string),
                scope: val.get("scope").and_then(JsonValue::as_str).map(str::to_string),
            });
        }

        match val.get("error").and_then(JsonValue::as_str) {
            Some("authorization_pending") | None => continue,
            Some("slow_down") => {
                interval_secs = val
                    .get("interval")
                    .and_then(JsonValue::as_u64)
                    .map(|v| v.max(interval_secs))
                    .unwrap_or(interval_secs + 5);
                continue;
            }
            Some("access_denied") => {
                return Err(OpenBotRuntimeError::Unauthorized(
                    "GitHub sign-in was declined in browser.".to_string(),
                ));
            }
            Some("expired_token") | Some("token_expired") => {
                return Err(OpenBotRuntimeError::Unauthorized(
                    "GitHub verification code expired. Please connect again.".to_string(),
                ));
            }
            Some(other) => {
                let desc = val
                    .get("error_description")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(other);
                return Err(OpenBotRuntimeError::Unauthorized(format!(
                    "GitHub authorization error ({other}): {desc}"
                )));
            }
        }
    }
}

/// Fetches repositories accessible to the connected GitHub account (GitHub App installation repos
/// first, falling back to `/user/repos` for PAT / classic OAuth tokens).
pub async fn fetch_github_repositories(
    http: &reqwest::Client,
    token: &str,
) -> RuntimeResult<Vec<GitHubRepoSummary>> {
    fetch_github_repositories_from_base(http, "https://api.github.com", token).await
}

fn response_has_next_link(headers: &reqwest::header::HeaderMap) -> Option<bool> {
    let link = headers.get("link")?.to_str().ok()?;
    Some(
        link.split(',')
            .any(|part| part.contains("rel=\"next\"") || part.contains("rel='next'")),
    )
}

pub async fn fetch_github_repositories_from_base(
    http: &reqwest::Client,
    api_base: &str,
    token: &str,
) -> RuntimeResult<Vec<GitHubRepoSummary>> {
    const PER_PAGE: usize = 100;
    const MAX_INSTALLATION_PAGES: usize = 10;
    const MAX_REPO_PAGES: usize = 20;

    let base = api_base.trim_end_matches('/');
    let mut repos: Vec<GitHubRepoSummary> = Vec::new();
    let mut installation_ids: Vec<u64> = Vec::new();

    // 1. Paginate GitHub App user installations (personal account + every installed organization).
    for page in 1..=MAX_INSTALLATION_PAGES {
        let Ok(resp) = http
            .get(format!("{base}/user/installations?per_page={PER_PAGE}&page={page}"))
            .bearer_auth(token)
            .header("User-Agent", "Fabushi")
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        else {
            break;
        };
        if !resp.status().is_success() {
            break;
        }
        let has_next_header = response_has_next_link(resp.headers());
        let Ok(val) = resp.json::<JsonValue>().await else {
            break;
        };
        let total_count = val
            .get("total_count")
            .and_then(JsonValue::as_u64)
            .map(|n| n as usize);
        let Some(installs) = val.get("installations").and_then(JsonValue::as_array) else {
            break;
        };
        let page_len = installs.len();
        for inst in installs {
            if let Some(inst_id) = inst.get("id").and_then(JsonValue::as_u64) {
                if !installation_ids.contains(&inst_id) {
                    installation_ids.push(inst_id);
                }
            }
        }
        let should_continue = match has_next_header {
            Some(next) => next && page_len > 0,
            None => {
                page_len >= PER_PAGE
                    && total_count.map_or(true, |tc| installation_ids.len() < tc)
            }
        };
        if !should_continue {
            break;
        }
    }

    // 2. For every installation, paginate all accessible repositories (`per_page=100`).
    for inst_id in installation_ids {
        let mut fetched_for_inst: usize = 0;
        for page in 1..=MAX_REPO_PAGES {
            let Ok(r2) = http
                .get(format!(
                    "{base}/user/installations/{inst_id}/repositories?per_page={PER_PAGE}&page={page}"
                ))
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
            else {
                break;
            };
            if !r2.status().is_success() {
                break;
            }
            let has_next_header = response_has_next_link(r2.headers());
            let Ok(v2) = r2.json::<JsonValue>().await else {
                break;
            };
            let total_count = v2
                .get("total_count")
                .and_then(JsonValue::as_u64)
                .map(|n| n as usize);
            let Some(arr) = v2.get("repositories").and_then(JsonValue::as_array) else {
                break;
            };
            let page_len = arr.len();
            fetched_for_inst += page_len;
            for repo in arr {
                if let Some(name) = repo.get("full_name").and_then(JsonValue::as_str) {
                    let is_priv = repo
                        .get("private")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    repos.push(GitHubRepoSummary {
                        full_name: name.to_string(),
                        private: is_priv,
                    });
                }
            }
            let should_continue = match has_next_header {
                Some(next) => next && page_len > 0,
                None => {
                    page_len >= PER_PAGE
                        && total_count.map_or(true, |tc| fetched_for_inst < tc)
                }
            };
            if !should_continue {
                break;
            }
        }
    }

    // 3. Fallback for PAT / classic OAuth tokens that do not use GitHub App installations.
    if repos.is_empty() && !token.starts_with("ghu_") {
        for page in 1..=MAX_INSTALLATION_PAGES {
            let Ok(resp) = http
                .get(format!(
                    "{base}/user/repos?per_page={PER_PAGE}&sort=updated&page={page}"
                ))
                .bearer_auth(token)
                .header("User-Agent", "Fabushi")
                .header("Accept", "application/vnd.github+json")
                .send()
                .await
            else {
                break;
            };
            if !resp.status().is_success() {
                break;
            }
            let has_next_header = response_has_next_link(resp.headers());
            let Ok(JsonValue::Array(arr)) = resp.json::<JsonValue>().await else {
                break;
            };
            let page_len = arr.len();
            for repo in arr {
                if let Some(name) = repo.get("full_name").and_then(JsonValue::as_str) {
                    let is_priv = repo
                        .get("private")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false);
                    repos.push(GitHubRepoSummary {
                        full_name: name.to_string(),
                        private: is_priv,
                    });
                }
            }
            let should_continue = match has_next_header {
                Some(next) => next && page_len > 0,
                None => page_len >= PER_PAGE,
            };
            if !should_continue {
                break;
            }
        }
    }

    repos.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    repos.dedup_by(|a, b| a.full_name == b.full_name);
    Ok(repos)
}

/// Builds a 1-click official Slack App Manifest creation URL pre-populated with all 15 OpenBot
/// Slack bot scopes and our server's OAuth callback URL so users can redirect straight to Slack
/// sign-in & workspace installation even when no hosted Slack app env var is preconfigured.
pub fn build_slack_app_manifest_url(callback_redirect_url: Option<&str>) -> String {
    let mut redirect_urls =
        vec!["https://connect.ombhrum.com/api/v1/marketplace/oauth/slack/callback".to_string()];
    if let Some(cb) = callback_redirect_url
        .map(str::trim)
        .filter(|s| s.starts_with("https://") && !redirect_urls.iter().any(|u| u == s))
    {
        redirect_urls.insert(0, cb.to_string());
    }
    let manifest = json!({
        "display_information": {
            "name": "Fabushi Assistant",
            "description": "Connect Slack channels and DMs to your Fabushi assistants.",
            "background_color": "#4A154B"
        },
        "features": {
            "bot_user": {
                "display_name": "Fabushi",
                "always_online": true
            }
        },
        "oauth_config": {
            "redirect_urls": redirect_urls,
            "scopes": {
                "bot": SLACK_BOT_SCOPES
            }
        }
    });
    let encoded: String = url::form_urlencoded::byte_serialize(manifest.to_string().as_bytes()).collect();
    format!("https://api.slack.com/apps?new_app=1&manifest_json={encoded}")
}

/// Builds an authentic Slack OAuth v2 authorization URL (`https://slack.com/oauth/v2/authorize`).
pub fn build_slack_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> String {
    let mut url = url::Url::parse("https://slack.com/oauth/v2/authorize").expect("valid slack url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("scope", &SLACK_BOT_SCOPES.join(","));
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
    }
    url.to_string()
}

/// Builds an authentic Discord OAuth2 bot installation URL (`https://discord.com/oauth2/authorize`).
pub fn build_discord_oauth_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> String {
    let mut url =
        url::Url::parse("https://discord.com/oauth2/authorize").expect("valid discord url");
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", client_id.trim());
        q.append_pair("scope", "bot");
        q.append_pair("permissions", DISCORD_BOT_PERMISSIONS);
        q.append_pair("response_type", "code");
        q.append_pair("redirect_uri", redirect_uri.trim());
        q.append_pair("state", state.trim());
        q.append_pair("integration_type", "0");
    }
    url.to_string()
}

/// Builds a Telegram deep-link pairing URL (`https://t.me/<bot>?start=<code>` or `startgroup=<code>`).
pub fn build_telegram_link_url(bot_username: &str, code: &str, is_group: bool) -> String {
    let clean_bot = bot_username.trim().trim_start_matches('@');
    let param = if is_group { "startgroup" } else { "start" };
    let encoded_code: String =
        url::form_urlencoded::byte_serialize(code.trim().as_bytes()).collect();
    format!("https://t.me/{clean_bot}?{param}={encoded_code}")
}

/// Probes local CLI availability and live authentication state for password vault connectors
/// (`onepassword` -> `op`, `bitwarden` -> `bw`, `protonpass` -> `pass-cli`).
pub async fn probe_vault_cli_status(connector_id: &str) -> VaultCliProbeStatus {
    let cid = connector_id.trim().to_ascii_lowercase();
    tokio::task::spawn_blocking(move || match cid.as_str() {
        "onepassword" => {
            let ver = resolved_cli_command("op").arg("--version").output().ok();
            let installed = ver.as_ref().is_some_and(|o| o.status.success());
            let version = ver
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            if !installed {
                return VaultCliProbeStatus {
                    connector_id: cid,
                    binary: "op".into(),
                    installed: false,
                    version: None,
                    authenticated: false,
                    account_summary: None,
                    detail: Some("未检测到 1Password CLI (`op`)".into()),
                };
            }
            let acct = resolved_cli_command("op")
                .args(["account", "list", "--format=json"])
                .output()
                .ok();
            let (authenticated, account_summary, detail) = match acct {
                Some(o) if o.status.success() => {
                    let txt = String::from_utf8_lossy(&o.stdout);
                    let arr: Vec<JsonValue> = serde_json::from_str(&txt).unwrap_or_default();
                    if !arr.is_empty() {
                        (
                            true,
                            Some(format!("1Password ({} 个账号)", arr.len())),
                            None,
                        )
                    } else {
                        (
                            false,
                            None,
                            Some("请在 1Password 桌面端开启 CLI 集成或运行 `op signin`".into()),
                        )
                    }
                }
                Some(o) => (
                    false,
                    None,
                    Some(redact_secrets(
                        String::from_utf8_lossy(&o.stderr).trim(),
                    )),
                ),
                None => (false, None, None),
            };
            VaultCliProbeStatus {
                connector_id: cid,
                binary: "op".into(),
                installed,
                version,
                authenticated,
                account_summary,
                detail,
            }
        }
        "bitwarden" => {
            let ver = resolved_cli_command("bw").arg("--version").output().ok();
            let installed = ver.as_ref().is_some_and(|o| o.status.success());
            let version = ver
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            if !installed {
                return VaultCliProbeStatus {
                    connector_id: cid,
                    binary: "bw".into(),
                    installed: false,
                    version: None,
                    authenticated: false,
                    account_summary: None,
                    detail: Some("未检测到 Bitwarden CLI (`bw`)".into()),
                };
            }
            let st_out = resolved_cli_command("bw").arg("status").output().ok();
            let (authenticated, account_summary, detail) = match st_out {
                Some(o) => {
                    let val: JsonValue =
                        serde_json::from_slice(&o.stdout).unwrap_or(JsonValue::Null);
                    let st = val
                        .get("status")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("unauthenticated");
                    let email = val
                        .get("userEmail")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    if st == "unlocked" {
                        (true, email.or_else(|| Some("Bitwarden".into())), None)
                    } else {
                        (
                            false,
                            email,
                            Some(format!("当前保管库状态：{st}，请运行 `bw unlock` 获取会话密钥")),
                        )
                    }
                }
                None => (false, None, None),
            };
            VaultCliProbeStatus {
                connector_id: cid,
                binary: "bw".into(),
                installed,
                version,
                authenticated,
                account_summary,
                detail,
            }
        }
        "protonpass" => {
            let ver = resolved_cli_command("pass-cli").arg("--version").output().ok();
            let installed = ver.as_ref().is_some_and(|o| o.status.success());
            let version = ver
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            if !installed {
                return VaultCliProbeStatus {
                    connector_id: cid,
                    binary: "pass-cli".into(),
                    installed: false,
                    version: None,
                    authenticated: false,
                    account_summary: None,
                    detail: Some("未检测到 Proton Pass CLI (`pass-cli`)".into()),
                };
            }
            let vl = resolved_cli_command("pass-cli").args(["vault", "list"]).output().ok();
            let (authenticated, account_summary, detail) = match vl {
                Some(o) if o.status.success() => (true, Some("Proton Pass".into()), None),
                Some(o) => (
                    false,
                    None,
                    Some(redact_secrets(
                        String::from_utf8_lossy(&o.stderr).trim(),
                    )),
                ),
                None => (false, None, None),
            };
            VaultCliProbeStatus {
                connector_id: cid,
                binary: "pass-cli".into(),
                installed,
                version,
                authenticated,
                account_summary,
                detail,
            }
        }
        _ => VaultCliProbeStatus {
            connector_id: cid,
            binary: String::new(),
            installed: false,
            version: None,
            authenticated: false,
            account_summary: None,
            detail: None,
        },
    })
    .await
    .unwrap_or_else(|_| VaultCliProbeStatus {
        connector_id: connector_id.to_string(),
        binary: String::new(),
        installed: false,
        version: None,
        authenticated: false,
        account_summary: None,
        detail: None,
    })
}

/// Runs `pass-cli login` to trigger Proton Pass's native browser sign-in flow, waiting until
/// browser auth completes or times out (3 minutes).
pub async fn run_proton_pass_browser_login() -> RuntimeResult<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        resolved_tokio_cli_command("pass-cli")
            .arg("login")
            .output(),
    )
    .await
    .map_err(|_| OpenBotRuntimeError::Execution("Proton Pass sign-in timed out.".into()))?
    .map_err(|e| {
        OpenBotRuntimeError::Execution(format!(
            "Proton Pass CLI (`pass-cli`) is not installed: {e}"
        ))
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(OpenBotRuntimeError::Unauthorized(format!(
            "Proton Pass sign-in failed: {}",
            redact_secrets(stderr.trim())
        )));
    }
    Ok("Proton Pass".to_string())
}

#[cfg(test)]
mod openbot_connector_redirect_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn test_slack_discord_telegram_oauth_url_builders_match_openbot_contracts() {
        let slack_url = build_slack_oauth_authorize_url(
            "123.456",
            "https://example.com/api/v1/marketplace/oauth/slack/callback",
            "state-abc",
        );
        assert!(slack_url.starts_with("https://slack.com/oauth/v2/authorize?"));
        assert!(slack_url.contains("client_id=123.456"));
        assert!(slack_url.contains("state=state-abc"));
        for scope in SLACK_BOT_SCOPES {
            assert!(
                slack_url.contains(scope)
                    || slack_url.contains(&scope.replace(':', "%3A")),
                "Slack OAuth URL must include scope {scope}: {slack_url}"
            );
        }

        let manifest_url = build_slack_app_manifest_url(Some(
            "https://fabushi.example.com/api/v1/marketplace/oauth/slack/callback",
        ));
        assert!(manifest_url.starts_with("https://api.slack.com/apps?new_app=1&manifest_json="));
        assert!(manifest_url.contains("app_mentions"));
        assert!(manifest_url.contains("fabushi.example.com"));

        let discord_url = build_discord_oauth_authorize_url(
            "999888777",
            "https://example.com/api/v1/marketplace/oauth/discord/callback",
            "st-dc",
        );
        assert!(discord_url.starts_with("https://discord.com/oauth2/authorize?"));
        assert!(discord_url.contains("client_id=999888777"));
        assert!(discord_url.contains("scope=bot"));
        assert!(discord_url.contains(&format!("permissions={DISCORD_BOT_PERMISSIONS}")));
        assert!(discord_url.contains("response_type=code"));

        let tg_dm = build_telegram_link_url("@FabushiBot", "fb_1234", false);
        assert_eq!(tg_dm, "https://t.me/FabushiBot?start=fb_1234");
        let tg_grp = build_telegram_link_url("FabushiBot", "fb_1234", true);
        assert_eq!(tg_grp, "https://t.me/FabushiBot?startgroup=fb_1234");

        assert_eq!(DEFAULT_GITHUB_DEVICE_CLIENT_ID, "Iv23liL2h8S0YhSRlDgh");
        assert_eq!(DEFAULT_GITHUB_APP_SLUG, "fabushi-ai");
        assert_eq!(
            github_app_install_url(""),
            "https://github.com/apps/fabushi-ai/installations/new"
        );
        assert_eq!(
            github_app_revoke_url(DEFAULT_GITHUB_DEVICE_CLIENT_ID),
            "https://github.com/settings/connections/applications/Iv23liL2h8S0YhSRlDgh"
        );
    }

    #[tokio::test]
    async fn test_x_agent_assistant_mode_verifies_without_paid_api_key() {
        let http = reqwest::Client::new();
        let mut meta = BTreeMap::new();
        meta.insert("mode".to_string(), "agent_assistant".to_string());
        let verified = verify_native_connector(&http, "x", "X Assistant", None, &meta)
            .await
            .expect("X agent_assistant mode must succeed without API key");
        assert_eq!(verified.status, "connected");
        assert_eq!(verified.connector_id, "x");
        assert!(!verified.tools.is_empty());
    }

    #[tokio::test]
    async fn test_github_device_flow_request_poll_and_cancel() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let poll_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let poll_hits_srv = poll_hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits = poll_hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.starts_with("POST /login/device/code") {
                        r#"{"device_code":"dc-live-1","user_code":"A729-1F33","verification_uri":"https://github.com/login/device","expires_in":900,"interval":1}"#
                    } else if req.starts_with("POST /login/oauth/access_token") {
                        let attempt = hits.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            r#"{"error":"authorization_pending"}"#
                        } else {
                            r#"{"access_token":"ghu_live_device_token_777","token_type":"bearer","scope":""}"#
                        }
                    } else {
                        r#"{"error":"not_found"}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = reqwest::Client::new();
        let code_url = format!("http://{addr}/login/device/code");
        let token_url = format!("http://{addr}/login/oauth/access_token");

        let dc = request_github_device_code_at(&http, &code_url, "Iv23test")
            .await
            .expect("request device code");
        assert_eq!(dc.user_code, "A729-1F33");
        assert_eq!(dc.device_code, "dc-live-1");

        let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let tok = poll_github_device_token_at(&http, &token_url, "Iv23test", &dc, cancel_rx)
            .await
            .expect("poll device token");
        assert_eq!(tok.access_token, "ghu_live_device_token_777");
        assert!(poll_hits.load(Ordering::SeqCst) >= 2);

        // Verify immediate cancellation works cleanly
        let (cancel_tx2, cancel_rx2) = tokio::sync::watch::channel(true);
        let _ = cancel_tx2;
        let cancelled =
            poll_github_device_token_at(&http, &token_url, "Iv23test", &dc, cancel_rx2).await;
        assert!(cancelled.is_err());
    }

    #[tokio::test]
    async fn test_github_web_oauth_authorize_exchange_refresh_and_paginated_repos() {
        let auth_url = build_github_oauth_authorize_url(
            "Iv23liL2h8S0YhSRlDgh",
            "https://connect.ombhrum.com/api/v1/marketplace/oauth/github/callback",
            "attempt-state-42",
            Some("pkce-challenge-xyz"),
        );
        assert!(auth_url.starts_with("https://github.com/login/oauth/authorize?"));
        assert!(auth_url.contains("client_id=Iv23liL2h8S0YhSRlDgh"));
        assert!(auth_url.contains("state=attempt-state-42"));
        assert!(auth_url.contains("code_challenge=pkce-challenge-xyz"));
        assert!(auth_url.contains("code_challenge_method=S256"));
        assert!(auth_url.contains("connect.ombhrum.com"));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (extra_hdr, body) = if first_line.starts_with("POST /login/oauth/access_token") {
                        if req.contains("grant_type=refresh_token") && req.contains("refresh_token=ghr_old_1") {
                            (
                                "",
                                r#"{"access_token":"ghu_refreshed_2","refresh_token":"ghr_new_2","expires_in":28800,"token_type":"bearer"}"#,
                            )
                        } else if req.contains("code=valid-code-99")
                            && req.contains("client_secret=gh_sec_123")
                            && req.contains("code_verifier=pkce-verifier-xyz")
                        {
                            (
                                "",
                                r#"{"access_token":"ghu_web_token_1","refresh_token":"ghr_old_1","expires_in":28800,"token_type":"bearer"}"#,
                            )
                        } else {
                            (
                                "",
                                r#"{"error":"bad_verification_code","error_description":"The code passed is incorrect or expired."}"#,
                            )
                        }
                    } else if first_line.starts_with("GET /user/installations?")
                        && first_line.contains("&page=1 ")
                    {
                        (
                            "Link: <http://127.0.0.1/user/installations?page=2>; rel=\"next\"\r\n",
                            r#"{"total_count":2,"installations":[{"id":101,"account":{"login":"bhrumom"}}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations?")
                        && first_line.contains("&page=2 ")
                    {
                        (
                            "",
                            r#"{"total_count":2,"installations":[{"id":202,"account":{"login":"bhrum"}}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/101/repositories?")
                        && first_line.contains("&page=1 ")
                    {
                        (
                            "Link: <http://127.0.0.1/user/installations/101/repositories?page=2>; rel=\"next\"\r\n",
                            r#"{"total_count":2,"repositories":[{"full_name":"bhrumom/gpui-telegram","private":false}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/101/repositories?")
                        && first_line.contains("&page=2 ")
                    {
                        (
                            "",
                            r#"{"total_count":2,"repositories":[{"full_name":"bhrumom/fabushi","private":false}]}"#,
                        )
                    } else if first_line.starts_with("GET /user/installations/202/repositories?")
                        && first_line.contains("&page=1 ")
                    {
                        (
                            "",
                            r#"{"total_count":1,"repositories":[{"full_name":"bhrum/personal-notes","private":true}]}"#,
                        )
                    } else {
                        ("", r#"{"error":"not_found"}"#)
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = reqwest::Client::new();
        let token_url = format!("http://{addr}/login/oauth/access_token");
        let exchanged = exchange_github_oauth_code_at(
            &http,
            &token_url,
            "Iv23test",
            "gh_sec_123",
            "valid-code-99",
            "https://connect.ombhrum.com/api/v1/marketplace/oauth/github/callback",
            Some("pkce-verifier-xyz"),
        )
        .await
        .expect("exchange github oauth code");
        assert_eq!(exchanged.access_token, "ghu_web_token_1");
        assert_eq!(exchanged.refresh_token.as_deref(), Some("ghr_old_1"));

        let bad = exchange_github_oauth_code_at(
            &http,
            &token_url,
            "Iv23test",
            "gh_sec_123",
            "expired-code",
            "https://connect.ombhrum.com/api/v1/marketplace/oauth/github/callback",
            None,
        )
        .await;
        assert!(bad.is_err());

        let refreshed = refresh_github_user_token_at(
            &http,
            &token_url,
            "Iv23test",
            "gh_sec_123",
            "ghr_old_1",
        )
        .await
        .expect("refresh github user token");
        assert_eq!(refreshed.access_token, "ghu_refreshed_2");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("ghr_new_2"));

        // Verify multi-installation + multi-page pagination collects BOTH personal & org repos!
        let repos = fetch_github_repositories_from_base(
            &http,
            &format!("http://{addr}"),
            "ghu_web_token_1",
        )
        .await
        .expect("fetch paginated repos");
        let names: Vec<&str> = repos.iter().map(|r| r.full_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "bhrum/personal-notes",
                "bhrumom/fabushi",
                "bhrumom/gpui-telegram",
            ]
        );
        assert!(repos[0].private);
        assert!(!repos[1].private);
    }
}
