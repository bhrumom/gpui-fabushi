//! Native in-app Provider Re-Authentication via `IntegrationsClient` and direct OAuth2 PKCE /
//! RFC 8628 Device Code / RFC 9449 DPoP flows (`OC-F28`), with zero forced external CLI shell-outs.
//!
//! Covers every provider category natively:
//! - **Codex / ChatGPT (`codex_chatgpt`)**: Native in-app OAuth2 PKCE S256 loopback callback server
//!   on `127.0.0.1:1455` (fallback `1457`), opening the system browser directly and persisting
//!   refreshed tokens atomically to `~/.codex/auth.json` (`0600`).
//! - **Anthropic Claude (`claude_code`)**: Native in-app OAuth2 PKCE S256 loopback flow via
//!   `fabushi_harness::gateway::oauth::build_anthropic_oauth_authorize_url` or `IntegrationsClient::start_oauth`.
//! - **GitHub Copilot (`github_copilot`)**: Native in-app RFC 8628 Device Flow via
//!   `fabushi_harness::gateway::oauth::{start_device_authorization, poll_device_token_once, verify_copilot_entitlement}`.
//! - **Google AI Ultra / Vertex / Gemini**: Native in-app OAuth2 PKCE S256 + RFC 9449 ES256 DPoP
//!   loopback flow (or `IntegrationsClient` `google-ai-plan`).
//! - **Fabushi Cloud / Go (`fabushi_cloud`)**: First-party zero-config authenticated session
//!   (no broken external device flow) routed directly to `{server_base_url}/api/v1/inference/*`.
//! - **xAI SuperGrok / OpenCode Go**: Native RFC 8628 Device Flow via
//!   `IntegrationsClient` or direct device authorization endpoints.
//! - **API Key / Local Providers**: Semantic recovery classification (`更新密钥` / `重试激活` / `刷新激活`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fabushi_harness::gateway::oauth::{
    ANTHROPIC_OAUTH_TOKEN_URL, DeviceAuthRequest, DeviceCodeResponse, DeviceTokenPollOutcome,
    DpopKeyPair, GITHUB_ACCESS_TOKEN_URL, GITHUB_API_BASE_URL, GITHUB_COPILOT_CLIENT_ID,
    GITHUB_DEVICE_CODE_URL, GOOGLE_OAUTH_TOKEN_URL, LoopbackBindOptions, OPENCODE_CLI_CLIENT_ID,
    OPENCODE_CONSOLE_DEFAULT_URL, PastedRedirectOutcome, PkceChallenge, XAI_DEVICE_CODE_URL,
    XAI_DEVICE_SCOPE, XAI_TOKEN_URL, build_anthropic_oauth_authorize_url,
    build_google_ai_plan_authorize_url, generate_oauth_state as generate_gateway_oauth_state,
    poll_device_token_once, start_device_authorization, start_loopback_listener,
    verify_copilot_entitlement,
};
use fabushi_harness::gateway::{
    DEFAULT_CODEX_CLIENT_ID, SubscriptionKind, persist_codex_auth_json,
};
use gpui_telegram_client::{
    AttemptStateDto, IntegrationsClient, StartOAuthRequest, StartOAuthResponse,
};
use opencode_core::enforce_owner_only_0600;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use uuid::Uuid;

pub const DEFAULT_CODEX_ISSUER: &str = "https://auth.openai.com";
pub const CODEX_DEFAULT_CALLBACK_PORT: u16 = 1455;
pub const CODEX_FALLBACK_CALLBACK_PORT: u16 = 1457;
const DEFAULT_REAUTH_TIMEOUT_SECS: u64 = 300;
const DEFAULT_CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const DEFAULT_GOOGLE_OAUTH_CLIENT_ID: &str = "fabushi-opencode-desktop";
const DEFAULT_XAI_DEVICE_CLIENT_ID: &str = "fabushi-opencode-cli";

/// Visual tone for an unavailable/expired provider status badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableBadgeTone {
    /// OAuth token expired, revoked (`invalid_grant`), or refresh failed.
    Expired,
    /// Invalid API key (`401`/`403`) or missing credentials.
    AuthError,
    /// Upstream network unreachable, timeout, or local service stopped.
    Network,
    /// Explicitly disabled by the user.
    Disabled,
}

/// Recovery strategy & localized UI copy for an unavailable provider or subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRecoveryPresentation {
    pub tone: UnavailableBadgeTone,
    pub badge_zh: &'static str,
    pub badge_en: &'static str,
    pub supports_browser_relogin: bool,
    pub primary_cta_zh: &'static str,
    pub primary_cta_en: &'static str,
    pub cli_command_hint: Option<&'static str>,
    pub prefer_open_editor: bool,
    pub subscription_kind: Option<SubscriptionKind>,
}

/// Infers `SubscriptionKind` from a provider/subscription/integration ID or kind/icon hint.
pub fn infer_subscription_kind(
    provider_id: &str,
    kind_or_icon: Option<&str>,
) -> Option<SubscriptionKind> {
    for raw in [kind_or_icon.unwrap_or(""), provider_id] {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        if lower == "fabushi"
            || lower.starts_with("fabushi:")
            || lower.contains("fabushi_cloud")
            || lower.contains("fabushi-cloud")
            || lower.contains("fabushi_go")
            || lower.contains("fabushi-go")
        {
            return Some(SubscriptionKind::FabushiCloud);
        }
        if lower == "opencode-go"
            || lower == "opencode_go"
            || lower.starts_with("opencode-go:")
            || lower.starts_with("opencode_go:")
        {
            return Some(SubscriptionKind::OpenCodeGo);
        }
        if lower.contains("google_vertex")
            || lower.contains("google-vertex")
            || lower.contains("vertex")
        {
            return Some(SubscriptionKind::GoogleVertex);
        }
        if lower.contains("codex") || lower == "chatgpt" || lower == "openai" {
            return Some(SubscriptionKind::CodexChatGpt);
        }
        if lower.contains("claude_code")
            || lower == "claude"
            || lower == "claude-agent"
            || lower == "anthropic"
            || lower.starts_with("claude:")
            || lower.starts_with("claude_acct:")
        {
            return Some(SubscriptionKind::ClaudeCode);
        }
        if lower.contains("github_copilot") || lower.contains("copilot") {
            return Some(SubscriptionKind::GitHubCopilot);
        }
        if lower.contains("gemini_code_assist")
            || lower.contains("gemini_jetski")
            || lower.contains("magpie_gemini")
            || lower.starts_with("gemini_acct:")
        {
            return Some(SubscriptionKind::GeminiCodeAssist);
        }
        if lower.contains("antigravity") || lower == "google-ai-plan" || lower == "google_ai_plan" {
            return Some(SubscriptionKind::Antigravity);
        }
        if lower.contains("grok_supergrok")
            || lower.contains("supergrok")
            || lower == "grok"
            || lower == "xai"
            || lower.starts_with("grok:")
            || lower.starts_with("grok_acct:")
        {
            return Some(SubscriptionKind::GrokSuperGrok);
        }
    }
    None
}

/// Returns a copyable CLI command hint for re-authenticating a subscription kind manually if needed.
pub fn cli_relogin_command_for_kind(kind: SubscriptionKind) -> Option<&'static str> {
    match kind {
        SubscriptionKind::GoogleVertex => Some("gcloud auth application-default login"),
        SubscriptionKind::CodexChatGpt => Some("codex login"),
        SubscriptionKind::ClaudeCode => Some("claude auth login"),
        SubscriptionKind::GitHubCopilot => Some("gh auth login --web"),
        SubscriptionKind::GeminiCodeAssist | SubscriptionKind::Antigravity => {
            Some("gcloud auth application-default login")
        }
        SubscriptionKind::GrokSuperGrok
        | SubscriptionKind::FabushiCloud
        | SubscriptionKind::OpenCodeGo => None,
    }
}

/// Classifies an unavailable provider/subscription into consistent OpenBot badges and primary actions.
pub fn classify_provider_recovery(
    provider_id: &str,
    kind_or_icon: Option<&str>,
    is_subscription: bool,
    unavailable_code: Option<&str>,
    unavailable_reason: Option<&str>,
) -> ProviderRecoveryPresentation {
    let sub_kind = infer_subscription_kind(provider_id, kind_or_icon);
    let code = unavailable_code
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();
    let reason_lower = unavailable_reason
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_expired = matches!(
        code.as_str(),
        "oauth_invalid_grant" | "token_expired" | "oauth_refresh_failed"
    ) || reason_lower.contains("invalid_grant")
        || reason_lower.contains("已过期")
        || reason_lower.contains("expired")
        || reason_lower.contains("被撤销");
    let is_auth_err = matches!(
        code.as_str(),
        "auth_401" | "auth_403" | "oauth_invalid_client" | "missing_credentials" | "auth_failed"
    ) || reason_lower.contains("401")
        || reason_lower.contains("403")
        || reason_lower.contains("api key")
        || reason_lower.contains("未配置")
        || reason_lower.contains("未检测到有效凭据");
    let is_network = code == "unreachable"
        || reason_lower.contains("超时")
        || reason_lower.contains("无法连接")
        || reason_lower.contains("未启动")
        || reason_lower.contains("未运行")
        || reason_lower.contains("timed out")
        || reason_lower.contains("unreachable");
    let is_disabled = code == "disabled";

    let supports_browser_relogin = matches!(
        sub_kind,
        Some(
            SubscriptionKind::CodexChatGpt
                | SubscriptionKind::GoogleVertex
                | SubscriptionKind::ClaudeCode
                | SubscriptionKind::GitHubCopilot
                | SubscriptionKind::GeminiCodeAssist
                | SubscriptionKind::Antigravity
                | SubscriptionKind::GrokSuperGrok
                | SubscriptionKind::OpenCodeGo
        )
    );
    let cli_command_hint = sub_kind.and_then(cli_relogin_command_for_kind);

    if is_disabled {
        return ProviderRecoveryPresentation {
            tone: UnavailableBadgeTone::Disabled,
            badge_zh: "已禁用",
            badge_en: "Disabled",
            supports_browser_relogin: false,
            primary_cta_zh: "重新启用",
            primary_cta_en: "Enable",
            cli_command_hint,
            prefer_open_editor: !is_subscription,
            subscription_kind: sub_kind,
        };
    }

    if sub_kind == Some(SubscriptionKind::FabushiCloud) {
        if matches!(
            code.as_str(),
            "provider_not_configured" | "hosted_gateway_unconfigured"
        ) || reason_lower.contains("hosted")
            || reason_lower.contains("托管")
            || reason_lower.contains("upstream")
        {
            return ProviderRecoveryPresentation {
                tone: UnavailableBadgeTone::AuthError,
                badge_zh: "未配置",
                badge_en: "Not Configured",
                supports_browser_relogin: false,
                primary_cta_zh: "刷新状态",
                primary_cta_en: "Refresh",
                cli_command_hint: None,
                prefer_open_editor: false,
                subscription_kind: sub_kind,
            };
        }
        if is_network {
            return ProviderRecoveryPresentation {
                tone: UnavailableBadgeTone::Network,
                badge_zh: "无法连接",
                badge_en: "Unreachable",
                supports_browser_relogin: false,
                primary_cta_zh: "重试激活",
                primary_cta_en: "Retry",
                cli_command_hint: None,
                prefer_open_editor: false,
                subscription_kind: sub_kind,
            };
        }
        return ProviderRecoveryPresentation {
            tone: if is_expired {
                UnavailableBadgeTone::Expired
            } else {
                UnavailableBadgeTone::AuthError
            },
            badge_zh: if is_expired { "会话已过期" } else { "待激活" },
            badge_en: if is_expired { "Session Expired" } else { "Inactive" },
            supports_browser_relogin: false,
            primary_cta_zh: "激活云端会话",
            primary_cta_en: "Activate Cloud",
            cli_command_hint: None,
            prefer_open_editor: false,
            subscription_kind: sub_kind,
        };
    }

    if is_network {
        return ProviderRecoveryPresentation {
            tone: UnavailableBadgeTone::Network,
            badge_zh: "无法连接",
            badge_en: "Unreachable",
            supports_browser_relogin,
            primary_cta_zh: "重试激活",
            primary_cta_en: "Retry",
            cli_command_hint,
            prefer_open_editor: false,
            subscription_kind: sub_kind,
        };
    }

    if is_expired || (supports_browser_relogin && (is_auth_err || is_subscription)) {
        let (badge_zh, badge_en, tone) = if is_expired {
            ("已过期", "Expired", UnavailableBadgeTone::Expired)
        } else {
            ("认证失败", "Auth Failed", UnavailableBadgeTone::AuthError)
        };
        if supports_browser_relogin {
            return ProviderRecoveryPresentation {
                tone,
                badge_zh,
                badge_en,
                supports_browser_relogin: true,
                primary_cta_zh: "重新登录",
                primary_cta_en: "Re-login",
                cli_command_hint,
                prefer_open_editor: false,
                subscription_kind: sub_kind,
            };
        }
        return ProviderRecoveryPresentation {
            tone,
            badge_zh,
            badge_en,
            supports_browser_relogin: false,
            primary_cta_zh: "更新密钥",
            primary_cta_en: "Update Key",
            cli_command_hint,
            prefer_open_editor: !is_subscription,
            subscription_kind: sub_kind,
        };
    }

    if is_auth_err {
        return ProviderRecoveryPresentation {
            tone: UnavailableBadgeTone::AuthError,
            badge_zh: "认证失败",
            badge_en: "Auth Failed",
            supports_browser_relogin: false,
            primary_cta_zh: "更新密钥",
            primary_cta_en: "Update Key",
            cli_command_hint,
            prefer_open_editor: !is_subscription,
            subscription_kind: sub_kind,
        };
    }

    ProviderRecoveryPresentation {
        tone: UnavailableBadgeTone::AuthError,
        badge_zh: "不可用",
        badge_en: "Unavailable",
        supports_browser_relogin,
        primary_cta_zh: if supports_browser_relogin {
            "重新登录"
        } else {
            "刷新激活"
        },
        primary_cta_en: if supports_browser_relogin {
            "Re-login"
        } else {
            "Refresh"
        },
        cli_command_hint,
        prefer_open_editor: false,
        subscription_kind: sub_kind,
    }
}

/// Validates an external browser URL (`http://` or `https://`), rejecting control characters,
/// whitespace, dangerous raw characters, and (on Windows `cmd /C start`) shell metacharacters.
pub fn validate_external_browser_url_for_os(
    url: &str,
    windows_cmd_strict: bool,
) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Empty external URL".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("External URL contains forbidden control or whitespace characters".to_string());
    }
    if trimmed
        .chars()
        .any(|c| matches!(c, '"' | '\'' | '<' | '>' | '|' | '^' | '`' | '\\'))
    {
        return Err("External URL contains unsafe characters".to_string());
    }
    if windows_cmd_strict && trimmed.chars().any(|c| matches!(c, '&' | '%')) {
        return Err("External URL contains unsafe Windows shell metacharacters".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("Invalid external URL: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(
            "Only http:// and https:// URLs with a valid host can be opened externally".to_string(),
        );
    }
    Ok(parsed.to_string())
}

/// Validates an external browser URL for the current target OS.
pub fn validate_external_browser_url(url: &str) -> Result<String, String> {
    validate_external_browser_url_for_os(url, cfg!(target_os = "windows"))
}

/// Opens an `http://` or `https://` URL in the user's default system browser.
pub fn open_external_url_in_system_browser(url: &str) -> Result<(), String> {
    let validated = validate_external_browser_url(url)?;
    #[cfg(target_os = "macos")]
    let spawn_res = std::process::Command::new("open").arg(&validated).spawn();
    #[cfg(target_os = "linux")]
    let spawn_res = std::process::Command::new("xdg-open")
        .arg(&validated)
        .spawn();
    #[cfg(target_os = "windows")]
    let spawn_res = std::process::Command::new("cmd")
        .args(["/C", "start", "", &validated])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let spawn_res: std::io::Result<std::process::Child> = Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "Unsupported OS for external browser launch",
    ));

    spawn_res
        .map(|_| ())
        .map_err(|e| format!("无法打开系统浏览器: {e}"))
}

/// Resolves a CLI binary across `$PATH` plus standard macOS / Linux / Windows SDK locations
/// (important when the GUI desktop app is launched from Finder/Dock with a minimal `$PATH`).
pub fn resolve_cli_binary(program: &str) -> Option<PathBuf> {
    gpui_telegram_core::shell_env::resolve_executable(program)
}

/// Generated OAuth2 PKCE (S256) pair.
#[derive(Debug, Clone)]
pub struct PkcePair {
    pub code_verifier: String,
    pub code_challenge: String,
}

/// Generates a cryptographically random PKCE S256 verifier & challenge pair.
pub fn generate_pkce_pair() -> PkcePair {
    let mut raw = [0u8; 64];
    for chunk in raw.chunks_exact_mut(16) {
        chunk.copy_from_slice(Uuid::new_v4().as_bytes());
    }
    let code_verifier = URL_SAFE_NO_PAD.encode(raw);
    let digest = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = URL_SAFE_NO_PAD.encode(digest);
    PkcePair {
        code_verifier,
        code_challenge,
    }
}

fn generate_oauth_state() -> String {
    let mut raw = [0u8; 32];
    for chunk in raw.chunks_exact_mut(16) {
        chunk.copy_from_slice(Uuid::new_v4().as_bytes());
    }
    URL_SAFE_NO_PAD.encode(raw)
}

fn url_encode_query_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn url_decode_query_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn parse_request_path_and_query(raw_http: &str) -> Option<(String, HashMap<String, String>)> {
    let first_line = raw_http.lines().next()?.trim();
    let mut parts = first_line.split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?;
    let (path, query_str) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q),
        None => (target.to_string(), ""),
    };
    let mut params = HashMap::new();
    for pair in query_str.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (url_decode_query_component(k), url_decode_query_component(v)),
            None => (url_decode_query_component(pair), String::new()),
        };
        params.insert(k, v);
    }
    Some((path, params))
}

/// Builds the exact Codex / ChatGPT OAuth2 PKCE authorization URL matching `codex login`.
pub fn build_codex_authorize_url(
    issuer: &str,
    client_id: &str,
    redirect_uri: &str,
    pkce: &PkcePair,
    state: &str,
) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("scope", "openid profile email offline_access"),
        ("code_challenge", pkce.code_challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("state", state),
        ("originator", "codex_cli_rs"),
    ];
    let qs = params
        .iter()
        .map(|(k, v)| format!("{k}={}", url_encode_query_component(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}/oauth/authorize?{qs}", issuer.trim_end_matches('/'))
}

/// Options for running the native in-app Codex OAuth2 PKCE loopback login flow.
#[derive(Debug, Clone)]
pub struct CodexOAuthLoginOptions {
    pub codex_home: PathBuf,
    pub issuer: String,
    pub client_id: String,
    pub candidate_ports: Vec<u16>,
    pub open_browser: bool,
    pub timeout: Duration,
}

impl CodexOAuthLoginOptions {
    pub fn default_for_home(home: &Path) -> Self {
        let codex_home = std::env::var_os("CODEX_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        let issuer = std::env::var("CODEX_OAUTH_ISSUER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CODEX_ISSUER.to_string());
        Self {
            codex_home,
            issuer,
            client_id: DEFAULT_CODEX_CLIENT_ID.to_string(),
            candidate_ports: vec![CODEX_DEFAULT_CALLBACK_PORT, CODEX_FALLBACK_CALLBACK_PORT],
            open_browser: true,
            timeout: Duration::from_secs(DEFAULT_REAUTH_TIMEOUT_SECS),
        }
    }
}

/// Result of a completed interactive re-authentication flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReauthSuccess {
    pub kind: SubscriptionKind,
    pub auth_file_path: Option<PathBuf>,
    pub detail_zh: String,
    pub detail_en: String,
}

/// Structured failure from interactive re-authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReauthError {
    Cancelled,
    TimedOut,
    CliNotInstalled {
        binary: String,
        command_hint: String,
    },
    Failed(String),
}

impl std::fmt::Display for ReauthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "已取消重新登录"),
            Self::TimedOut => write!(f, "浏览器登录超时，请重试"),
            Self::CliNotInstalled {
                binary,
                command_hint,
            } => write!(
                f,
                "未检测到 `{binary}` CLI，请先安装或在终端运行 `{command_hint}` 后点击「刷新激活」"
            ),
            Self::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

async fn send_http_html(stream: &mut tokio::net::TcpStream, status_line: &str, body_html: &str) {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_html}",
        body_html.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

fn render_callback_html(ok: bool, title: &str, subtitle: &str) -> String {
    let accent = if ok { "#10B981" } else { "#EF4444" };
    let icon = if ok { "✓" } else { "!" };
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>{title}</title>
<style>
  body {{ margin:0; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; background:#0F1115; color:#F3F4F6; display:flex; align-items:center; justify-content:center; min-height:100vh; }}
  .card {{ background:#171A21; border:1px solid #262B36; border-radius:16px; padding:32px 36px; max-width:420px; text-align:center; box-shadow:0 16px 40px rgba(0,0,0,.45); }}
  .badge {{ width:48px; height:48px; border-radius:999px; margin:0 auto 16px; display:flex; align-items:center; justify-content:center; font-size:22px; font-weight:700; color:#fff; background:{accent}; }}
  h1 {{ margin:0 0 10px; font-size:19px; font-weight:600; }}
  p {{ margin:0; font-size:13.5px; line-height:1.55; color:#9CA3AF; }}
</style>
</head>
<body>
  <div class="card">
    <div class="badge">{icon}</div>
    <h1>{title}</h1>
    <p>{subtitle}</p>
  </div>
</body>
</html>"#
    )
}

async fn try_cancel_existing_loopback(port: u16) {
    if let Ok(Ok(mut stream)) = tokio::time::timeout(
        Duration::from_millis(600),
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    {
        let req =
            format!("GET /cancel HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(req.as_bytes()).await;
        let _ = stream.flush().await;
    }
}

async fn bind_codex_callback_listener(
    candidate_ports: &[u16],
) -> Result<(TcpListener, u16), String> {
    let ports: Vec<u16> = if candidate_ports.is_empty() {
        vec![CODEX_DEFAULT_CALLBACK_PORT, CODEX_FALLBACK_CALLBACK_PORT]
    } else {
        candidate_ports.to_vec()
    };

    for (idx, port) in ports.iter().copied().enumerate() {
        let addr = format!("127.0.0.1:{port}");
        match TcpListener::bind(&addr).await {
            Ok(listener) => {
                let actual = listener
                    .local_addr()
                    .map_err(|e| format!("Failed reading bound OAuth callback port: {e}"))?
                    .port();
                return Ok((listener, actual));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse && port != 0 => {
                if idx == 0 {
                    try_cancel_existing_loopback(port).await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    if let Ok(listener) = TcpListener::bind(&addr).await {
                        let actual = listener
                            .local_addr()
                            .map_err(|e| format!("Failed reading bound OAuth callback port: {e}"))?
                            .port();
                        return Ok((listener, actual));
                    }
                }
            }
            Err(err) => {
                return Err(format!("无法启动本地 OAuth 回调端口 {addr}: {err}"));
            }
        }
    }

    Err("本地 OAuth 回调端口 1455/1457 已被占用".to_string())
}

/// Runs the full Codex / ChatGPT browser OAuth2 PKCE loopback login flow and atomically persists
/// fresh credentials into `opts.codex_home/auth.json`.
///
/// The optional `on_authorize_url` hook receives `(actual_port, authorize_url)` as soon as the
/// loopback listener is bound (used by tests and optional UI status display).
pub async fn run_codex_pkce_oauth_login(
    opts: CodexOAuthLoginOptions,
    mut cancel_rx: watch::Receiver<bool>,
    on_authorize_url: Option<Box<dyn FnOnce(u16, String) + Send>>,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    let pkce = generate_pkce_pair();
    let state = generate_oauth_state();
    let (listener, actual_port) = bind_codex_callback_listener(&opts.candidate_ports)
        .await
        .map_err(ReauthError::Failed)?;
    let redirect_uri = format!("http://localhost:{actual_port}/auth/callback");
    let auth_url =
        build_codex_authorize_url(&opts.issuer, &opts.client_id, &redirect_uri, &pkce, &state);

    if let Some(cb) = on_authorize_url {
        cb(actual_port, auth_url.clone());
    }
    if opts.open_browser {
        open_external_url_in_system_browser(&auth_url).map_err(ReauthError::Failed)?;
    }

    fabushi_harness::gateway::invalidate_system_proxy_cache();
    let deadline = tokio::time::Instant::now() + opts.timeout;
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );

    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(ReauthError::TimedOut);
        }
        let remaining = deadline.saturating_duration_since(now);
        let accept_res = tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(ReauthError::Cancelled);
                }
                continue;
            }
            _ = tokio::time::sleep(remaining) => {
                return Err(ReauthError::TimedOut);
            }
            accepted = listener.accept() => accepted,
        };

        let Ok((mut stream, _peer)) = accept_res else {
            continue;
        };

        let mut buf = vec![0u8; 8192];
        let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let raw_http = String::from_utf8_lossy(&buf[..n]);
        let Some((path, params)) = parse_request_path_and_query(&raw_http) else {
            send_http_html(
                &mut stream,
                "400 Bad Request",
                &render_callback_html(false, "请求无效", "无法解析浏览器回调参数。"),
            )
            .await;
            continue;
        };

        match path.as_str() {
            "/favicon.ico" => {
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            "/cancel" => {
                send_http_html(
                    &mut stream,
                    "200 OK",
                    &render_callback_html(false, "登录已取消", "您可以关闭此标签页并返回应用。"),
                )
                .await;
                return Err(ReauthError::Cancelled);
            }
            "/auth/callback" => {
                let got_state = params.get("state").map(String::as_str);
                if got_state != Some(state.as_str()) {
                    send_http_html(
                        &mut stream,
                        "400 Bad Request",
                        &render_callback_html(
                            false,
                            "登录状态校验失败",
                            "OAuth state 不匹配，请返回应用重新点击「重新登录」。",
                        ),
                    )
                    .await;
                    continue;
                }
                if let Some(err_code) = params.get("error").filter(|s| !s.trim().is_empty()) {
                    let desc = params
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or(err_code.as_str());
                    let msg = format!("ChatGPT / Codex 授权失败: {desc}");
                    send_http_html(
                        &mut stream,
                        "200 OK",
                        &render_callback_html(false, "授权未完成", &msg),
                    )
                    .await;
                    return Err(ReauthError::Failed(msg));
                }
                let Some(code) = params.get("code").filter(|s| !s.trim().is_empty()) else {
                    send_http_html(
                        &mut stream,
                        "400 Bad Request",
                        &render_callback_html(
                            false,
                            "缺少授权码",
                            "浏览器回调缺少 authorization code，请返回应用重试。",
                        ),
                    )
                    .await;
                    return Err(ReauthError::Failed(
                        "OAuth callback missing code".to_string(),
                    ));
                };

                let token_endpoint = format!("{}/oauth/token", opts.issuer.trim_end_matches('/'));
                let body = format!(
                    "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
                    url_encode_query_component(code),
                    url_encode_query_component(&redirect_uri),
                    url_encode_query_component(&opts.client_id),
                    url_encode_query_component(&pkce.code_verifier),
                );
                let resp = http
                    .post(&token_endpoint)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(body)
                    .send()
                    .await
                    .map_err(|e| ReauthError::Failed(format!("令牌交换网络错误: {e}")))?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let raw_err = resp.text().await.unwrap_or_default();
                    let clean = fabushi_harness::gateway::redact_oauth_error_body(&raw_err);
                    let msg = format!("令牌交换失败 ({status}): {clean}");
                    send_http_html(
                        &mut stream,
                        "200 OK",
                        &render_callback_html(false, "登录失败", &msg),
                    )
                    .await;
                    return Err(ReauthError::Failed(msg));
                }

                let val: serde_json::Value = resp
                    .json()
                    .await
                    .map_err(|e| ReauthError::Failed(format!("解析登录令牌失败: {e}")))?;
                let access_token = val
                    .get("access_token")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| ReauthError::Failed("登录响应缺少 access_token".to_string()))?;
                let refresh_token = val
                    .get("refresh_token")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| ReauthError::Failed("登录响应缺少 refresh_token".to_string()))?;
                let id_token = val
                    .get("id_token")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(access_token);

                let auth_path = persist_codex_auth_json(
                    &opts.codex_home,
                    id_token,
                    access_token,
                    refresh_token,
                    None,
                )
                .map_err(|e| ReauthError::Failed(format!("保存 Codex 凭据失败: {e}")))?;

                send_http_html(
                    &mut stream,
                    "200 OK",
                    &render_callback_html(
                        true,
                        "ChatGPT / Codex 登录成功",
                        "凭据已安全保存并正在自动重新激活，您可以关闭此页面返回应用。",
                    ),
                )
                .await;

                return Ok(ReauthSuccess {
                    kind: SubscriptionKind::CodexChatGpt,
                    auth_file_path: Some(auth_path),
                    detail_zh: "ChatGPT / Codex 登录成功".to_string(),
                    detail_en: "ChatGPT / Codex sign-in completed".to_string(),
                });
            }
            _ => {
                send_http_html(
                    &mut stream,
                    "404 Not Found",
                    &render_callback_html(false, "页面不存在", "请返回应用完成登录流程。"),
                )
                .await;
            }
        }
    }
}

/// Resolves the canonical first-party Fabushi Cloud inference base URL from the active server URL.
///
/// Uses `/api/v1/inference/go/v1` when `use_go_endpoint` is true (active Go / Go Plus / Go Teams
/// plans targeting Go-pool models) and `/api/v1/inference/openai/v1` otherwise.
pub fn fabushi_cloud_inference_base_url(server_base_url: &str, use_go_endpoint: bool) -> String {
    let raw = server_base_url.trim().trim_end_matches('/');
    let base = if raw.is_empty() {
        gpui_telegram_client::config::DEFAULT_SERVER_URL.trim_end_matches('/')
    } else {
        raw
    };
    if use_go_endpoint {
        format!("{base}/api/v1/inference/go/v1")
    } else {
        format!("{base}/api/v1/inference/openai/v1")
    }
}

/// Returns the canonical `x-fabushi-client` header value (`desktop/<version>`) sent on first-party
/// Fabushi Cloud inference requests for free-tier attestation and telemetry.
pub fn fabushi_desktop_client_header() -> String {
    format!("desktop/{}", env!("CARGO_PKG_VERSION"))
}

/// Maps a [`SubscriptionKind`] to its canonical OpenCode v2 `(integration_id, method_id)` pair
/// for [`IntegrationsClient`] OAuth / Device Flow initiation.
pub fn native_integration_for_subscription_kind(
    kind: SubscriptionKind,
) -> (&'static str, &'static str) {
    match kind {
        SubscriptionKind::CodexChatGpt => ("openai", "chatgpt-browser"),
        SubscriptionKind::ClaudeCode => ("anthropic", "claude-oauth"),
        SubscriptionKind::GitHubCopilot => ("github-copilot", "device"),
        SubscriptionKind::GoogleVertex
        | SubscriptionKind::GeminiCodeAssist
        | SubscriptionKind::Antigravity => ("google-ai-plan", "google"),
        SubscriptionKind::GrokSuperGrok => ("xai", "device"),
        SubscriptionKind::FabushiCloud => ("fabushi", "session"),
        SubscriptionKind::OpenCodeGo => ("opencode-go", "device"),
    }
}

/// Returns `true` for personal consumer OAuth subscription kinds whose tokens belong strictly
/// on this desktop machine unless the user explicitly opts in to cloud OAuth sync.
pub fn is_personal_consumer_oauth_kind(kind: SubscriptionKind) -> bool {
    matches!(
        kind,
        SubscriptionKind::CodexChatGpt
            | SubscriptionKind::ClaudeCode
            | SubscriptionKind::GeminiCodeAssist
            | SubscriptionKind::Antigravity
            | SubscriptionKind::GrokSuperGrok
            | SubscriptionKind::GitHubCopilot
    )
}

/// Runs native in-app OAuth / Device Flow re-authentication through [`IntegrationsClient`]
/// (`/api/v1/integrations/{id}/connect/oauth`), refusing remote cloud OAuth for personal consumer
/// OAuth subscriptions (ChatGPT/Codex, Claude, Gemini, Antigravity, Grok, Copilot) by default.
pub async fn run_integrations_client_oauth_reauth(
    client: &IntegrationsClient,
    kind: SubscriptionKind,
    method_override: Option<&str>,
    cancel_rx: watch::Receiver<bool>,
    on_oauth_started: Option<Box<dyn FnOnce(StartOAuthResponse) + Send>>,
) -> Result<ReauthSuccess, ReauthError> {
    run_integrations_client_oauth_reauth_with_policy(
        client,
        kind,
        method_override,
        cancel_rx,
        on_oauth_started,
        false,
    )
    .await
}

/// Policy-aware variant of [`run_integrations_client_oauth_reauth`] requiring explicit
/// `allow_cloud_oauth_sync == true` before initiating personal consumer OAuth on a remote server.
pub async fn run_integrations_client_oauth_reauth_with_policy(
    client: &IntegrationsClient,
    kind: SubscriptionKind,
    method_override: Option<&str>,
    mut cancel_rx: watch::Receiver<bool>,
    on_oauth_started: Option<Box<dyn FnOnce(StartOAuthResponse) + Send>>,
    allow_cloud_oauth_sync: bool,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    if kind == SubscriptionKind::FabushiCloud {
        return Ok(ReauthSuccess {
            kind: SubscriptionKind::FabushiCloud,
            auth_file_path: None,
            detail_zh: "已启用 Fabushi Cloud 官方云端会话（免配置）".to_string(),
            detail_en: "Fabushi Cloud first-party session activated (zero-setup)".to_string(),
        });
    }
    let is_remote = !fabushi_harness::gateway::is_loopback_server_url(&client.http().base_url);
    if is_remote && is_personal_consumer_oauth_kind(kind) && !allow_cloud_oauth_sync {
        return Err(ReauthError::Failed(
            "本机个人 OAuth 凭证默认仅保存在本机，已阻止通过远程云端发起 OAuth 同步（可在「设置 → AI 供应商」显式开启）".to_string(),
        ));
    }
    let (integration_id, default_method) = native_integration_for_subscription_kind(kind);
    let method_id = method_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_method);

    let scoped_client = client.clone().with_cloud_oauth_sync(allow_cloud_oauth_sync);
    let started = scoped_client
        .start_oauth(
            integration_id,
            &StartOAuthRequest {
                method_id: Some(method_id.to_string()),
                activate: Some(true),
                start_loopback: Some(!is_remote),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| ReauthError::Failed(format!("发起 {integration_id} OAuth 失败: {e}")))?;

    let attempt_id = started.attempt_id.clone();
    let launch_url = if !started.authorize_url.is_empty() {
        started.authorize_url.clone()
    } else if !started.url.is_empty() {
        started.url.clone()
    } else {
        started.verification_uri.clone().unwrap_or_default()
    };

    if let Some(cb) = on_oauth_started {
        cb(started.clone());
    }
    if !launch_url.is_empty() {
        let _ = open_external_url_in_system_browser(&launch_url);
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(DEFAULT_REAUTH_TIMEOUT_SECS);
    loop {
        if tokio::time::Instant::now() >= deadline {
            let _ = client.cancel_oauth(integration_id, &attempt_id).await;
            return Err(ReauthError::TimedOut);
        }
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    let _ = client.cancel_oauth(integration_id, &attempt_id).await;
                    return Err(ReauthError::Cancelled);
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
        }

        let polled = client
            .poll_oauth(integration_id, &attempt_id)
            .await
            .map_err(|e| {
                ReauthError::Failed(format!("轮询 {integration_id} OAuth 状态失败: {e}"))
            })?;
        match polled.status {
            AttemptStateDto::Pending => continue,
            AttemptStateDto::Complete => {
                return Ok(ReauthSuccess {
                    kind,
                    auth_file_path: None,
                    detail_zh: format!("{} 原生 OAuth 登录成功", kind.display_name()),
                    detail_en: format!("{} native OAuth sign-in completed", kind.display_name()),
                });
            }
            AttemptStateDto::Expired => return Err(ReauthError::TimedOut),
            AttemptStateDto::Failed => {
                return Err(ReauthError::Failed(polled.message.unwrap_or_else(|| {
                    format!("{} OAuth 授权失败", kind.display_name())
                })));
            }
        }
    }
}

fn persist_private_oauth_json(
    path: &Path,
    payload: &serde_json::Value,
) -> Result<PathBuf, ReauthError> {
    use std::io::Write as _;

    let parent = path.parent().ok_or_else(|| {
        ReauthError::Failed(format!("凭据路径缺少父目录: {}", path.display()))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| {
                eprintln!(
                    "[FabushiDesktop][ERROR][provider_reauth] P0: failed to create OAuth credential parent directory path={} error={e}",
                    parent.display()
                );
                ReauthError::Failed(format!("创建凭据目录失败 ({}): {e}", parent.display()))
            })?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            eprintln!(
                "[FabushiDesktop][ERROR][provider_reauth] P0: failed to create OAuth credential parent directory path={} error={e}",
                parent.display()
            );
            ReauthError::Failed(format!("创建凭据目录失败 ({}): {e}", parent.display()))
        })?;
    }
    let body = serde_json::to_string_pretty(payload)
        .map_err(|e| ReauthError::Failed(format!("序列化凭据失败: {e}")))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("oauth.json");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        Uuid::new_v4().simple()
    ));

    let write_res = (|| -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("创建临时凭据文件失败 ({}): {e}", tmp_path.display()))?;
        file.write_all(body.as_bytes())
            .map_err(|e| format!("写入凭据内容失败 ({}): {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("落盘凭据文件失败 ({}): {e}", tmp_path.display()))?;
        drop(file);
        enforce_owner_only_0600(&tmp_path)
            .map_err(|e| format!("无法将凭据文件权限设为 0600 ({}): {e}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, path).map_err(|e| {
            format!(
                "原子替换凭据文件失败 ('{}' -> '{}'): {e}",
                tmp_path.display(),
                path.display()
            )
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        eprintln!(
            "[FabushiDesktop][ERROR][provider_reauth] P0: failed to persist private OAuth credential file with 0600 permissions path={} error={err}",
            path.display()
        );
        return Err(ReauthError::Failed(err));
    }
    Ok(path.to_path_buf())
}

/// Options for native in-app Claude OAuth2 PKCE loopback login (zero external `claude` CLI spawn).
#[derive(Debug, Clone)]
pub struct ClaudePkceLoginOptions {
    pub config_dir: PathBuf,
    pub client_id: String,
    pub token_endpoint: String,
    pub open_browser: bool,
    pub timeout: Duration,
}

impl ClaudePkceLoginOptions {
    pub fn default_for_dir(dir: &Path) -> Self {
        Self {
            config_dir: dir.to_path_buf(),
            client_id: std::env::var("ANTHROPIC_OAUTH_CLIENT_ID")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_CLAUDE_OAUTH_CLIENT_ID.to_string()),
            token_endpoint: ANTHROPIC_OAUTH_TOKEN_URL.to_string(),
            open_browser: true,
            timeout: Duration::from_secs(DEFAULT_REAUTH_TIMEOUT_SECS),
        }
    }
}

/// Runs native in-app Claude OAuth2 PKCE S256 loopback authentication without spawning `claude` CLI.
pub async fn run_claude_pkce_oauth_login(
    opts: ClaudePkceLoginOptions,
    mut cancel_rx: watch::Receiver<bool>,
    on_authorize_url: Option<Box<dyn FnOnce(u16, String) + Send>>,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    let pkce = PkceChallenge::generate()
        .map_err(|e| ReauthError::Failed(format!("生成 Claude PKCE 失败: {e}")))?;
    let state = generate_gateway_oauth_state()
        .map_err(|e| ReauthError::Failed(format!("生成 Claude OAuth state 失败: {e}")))?;

    let mut loopback = start_loopback_listener(
        state.clone(),
        LoopbackBindOptions {
            preferred_port: Some(0),
            fallback_port: None,
            callback_path: "/callback".to_string(),
            cancel_existing_on_busy: false,
            max_retries: 1,
            retry_delay_ms: 100,
            enable_fragment_bootstrap: false,
        },
    )
    .await
    .map_err(|e| ReauthError::Failed(format!("启动 Claude OAuth 本地回调服务失败: {e}")))?;

    let auth_url =
        build_anthropic_oauth_authorize_url(&opts.client_id, &loopback.redirect_uri, &pkce, &state)
            .map_err(|e| ReauthError::Failed(format!("构造 Claude OAuth 授权地址失败: {e}")))?;

    if let Some(cb) = on_authorize_url {
        cb(loopback.local_addr.port(), auth_url.clone());
    }
    if opts.open_browser {
        open_external_url_in_system_browser(&auth_url).map_err(ReauthError::Failed)?;
    }

    let Some(cb_rx) = loopback.callback_rx.take() else {
        loopback.cancel();
        return Err(ReauthError::Failed(
            "Claude OAuth 回调通道不可用".to_string(),
        ));
    };

    let payload = tokio::select! {
        _ = cancel_rx.changed() => {
            loopback.cancel();
            return Err(ReauthError::Cancelled);
        }
        _ = tokio::time::sleep(opts.timeout) => {
            loopback.cancel();
            return Err(ReauthError::TimedOut);
        }
        res = cb_rx => {
            res.map_err(|_| ReauthError::Cancelled)?
        }
    };

    let code = match payload.outcome {
        PastedRedirectOutcome::Code(c) => c,
        PastedRedirectOutcome::ProviderError { error, description } => {
            return Err(ReauthError::Failed(format!(
                "Claude OAuth 授权失败: {}",
                description.unwrap_or(error)
            )));
        }
        PastedRedirectOutcome::ImplicitToken { .. } => {
            return Err(ReauthError::Failed(
                "Claude OAuth 回调未返回授权码".to_string(),
            ));
        }
    };

    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let body = serde_json::json!({
        "grant_type": "authorization_code",
        "code": code,
        "state": state,
        "client_id": opts.client_id,
        "redirect_uri": loopback.redirect_uri,
        "code_verifier": pkce.verifier,
    });
    let resp = http
        .post(&opts.token_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| ReauthError::Failed(format!("Claude 令牌交换网络错误: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let raw = resp.text().await.unwrap_or_default();
        return Err(ReauthError::Failed(format!(
            "Claude 令牌交换失败 ({status}): {}",
            fabushi_harness::gateway::redact_oauth_error_body(&raw)
        )));
    }
    let tok: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| ReauthError::Failed(format!("解析 Claude OAuth 令牌失败: {e}")))?;
    let access_token = tok
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ReauthError::Failed("Claude OAuth 响应缺少 access_token".to_string()))?;
    let refresh_token = tok
        .get("refresh_token")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let expires_in = tok
        .get("expires_in")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(3600);
    let expires_at_ms = (chrono::Utc::now().timestamp() + expires_in) * 1000;

    let cred_path = opts.config_dir.join(".credentials.json");
    let saved = persist_private_oauth_json(
        &cred_path,
        &serde_json::json!({
            "claudeAiOauth": {
                "accessToken": access_token,
                "refreshToken": refresh_token,
                "expiresAt": expires_at_ms,
                "scopes": ["user:inference", "user:profile"],
            }
        }),
    )?;

    Ok(ReauthSuccess {
        kind: SubscriptionKind::ClaudeCode,
        auth_file_path: Some(saved),
        detail_zh: "Claude 原生 OAuth PKCE 登录成功".to_string(),
        detail_en: "Claude native OAuth PKCE sign-in completed".to_string(),
    })
}

/// Options for native in-app GitHub Copilot RFC 8628 Device Flow login (zero external `gh` CLI spawn).
#[derive(Debug, Clone)]
pub struct CopilotDeviceLoginOptions {
    pub config_dir: PathBuf,
    pub device_code_url: String,
    pub token_url: String,
    pub api_base_url: String,
    pub client_id: String,
    pub open_browser: bool,
    pub timeout: Duration,
}

impl CopilotDeviceLoginOptions {
    pub fn default_for_dir(dir: &Path) -> Self {
        Self {
            config_dir: dir.to_path_buf(),
            device_code_url: GITHUB_DEVICE_CODE_URL.to_string(),
            token_url: GITHUB_ACCESS_TOKEN_URL.to_string(),
            api_base_url: GITHUB_API_BASE_URL.to_string(),
            client_id: GITHUB_COPILOT_CLIENT_ID.to_string(),
            open_browser: true,
            timeout: Duration::from_secs(DEFAULT_REAUTH_TIMEOUT_SECS),
        }
    }
}

/// Runs native in-app GitHub Copilot RFC 8628 Device Code authorization + `/copilot_internal/user`
/// entitlement verification without spawning `gh` or `copilot` CLI binaries.
pub async fn run_copilot_device_oauth_login(
    opts: CopilotDeviceLoginOptions,
    mut cancel_rx: watch::Receiver<bool>,
    on_device_code: Option<Box<dyn FnOnce(DeviceCodeResponse) + Send>>,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let device_resp = start_device_authorization(
        &http,
        &DeviceAuthRequest {
            device_code_url: opts.device_code_url.clone(),
            client_id: opts.client_id.clone(),
            scope: Some("read:user".to_string()),
            supports_org_scope: false,
            extra_params: BTreeMap::new(),
        },
    )
    .await
    .map_err(|e| ReauthError::Failed(format!("发起 GitHub Copilot 设备码授权失败: {e}")))?;

    let verify_url = device_resp
        .verification_uri_complete
        .clone()
        .unwrap_or_else(|| device_resp.verification_uri.clone());
    if let Some(cb) = on_device_code {
        cb(device_resp.clone());
    }
    if opts.open_browser && !verify_url.is_empty() {
        let _ = open_external_url_in_system_browser(&verify_url);
    }

    let mut poll_secs = device_resp.interval.max(1);
    let deadline = tokio::time::Instant::now()
        + opts
            .timeout
            .min(Duration::from_secs(device_resp.expires_in.max(30)));

    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(ReauthError::TimedOut);
        }
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(ReauthError::Cancelled);
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(poll_secs)) => {}
        }

        match poll_device_token_once(
            &http,
            &opts.token_url,
            &opts.client_id,
            &device_resp.device_code,
        )
        .await
        .map_err(|e| ReauthError::Failed(format!("GitHub Copilot 设备码轮询失败: {e}")))?
        {
            DeviceTokenPollOutcome::Pending => continue,
            DeviceTokenPollOutcome::SlowDown { extra_secs } => {
                poll_secs = poll_secs.saturating_add(extra_secs.max(1));
                continue;
            }
            DeviceTokenPollOutcome::AccessDenied => {
                return Err(ReauthError::Failed("GitHub Copilot 授权被拒绝".to_string()));
            }
            DeviceTokenPollOutcome::ExpiredToken => return Err(ReauthError::TimedOut),
            DeviceTokenPollOutcome::SsoRequired { sso_url } => {
                return Err(ReauthError::Failed(format!(
                    "GitHub Copilot 需要组织 SSO 授权: {}",
                    sso_url.unwrap_or_default()
                )));
            }
            DeviceTokenPollOutcome::SignedOut(msg) => return Err(ReauthError::Failed(msg)),
            DeviceTokenPollOutcome::Authorized(token) => {
                let entitlement =
                    verify_copilot_entitlement(&http, &opts.api_base_url, &token.access_token)
                        .await
                        .ok();
                let apps_path = opts.config_dir.join("apps.json");
                let key = format!("github.com:{}", opts.client_id);
                let saved = persist_private_oauth_json(
                    &apps_path,
                    &serde_json::json!({
                        key: {
                            "oauth_token": token.access_token,
                            "chat_enabled": entitlement.as_ref().map(|e| e.chat_enabled).unwrap_or(true),
                            "sku": entitlement.and_then(|e| e.sku),
                        }
                    }),
                )?;
                return Ok(ReauthSuccess {
                    kind: SubscriptionKind::GitHubCopilot,
                    auth_file_path: Some(saved),
                    detail_zh: "GitHub Copilot 原生设备码登录成功".to_string(),
                    detail_en: "GitHub Copilot native Device Flow sign-in completed".to_string(),
                });
            }
        }
    }
}

async fn run_google_ai_plan_dpop_oauth_login(
    kind: SubscriptionKind,
    target_dir: &Path,
    mut cancel_rx: watch::Receiver<bool>,
    timeout: Duration,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    let pkce = PkceChallenge::generate()
        .map_err(|e| ReauthError::Failed(format!("生成 Google PKCE 失败: {e}")))?;
    let state = generate_gateway_oauth_state()
        .map_err(|e| ReauthError::Failed(format!("生成 Google OAuth state 失败: {e}")))?;
    let dpop_key = DpopKeyPair::generate()
        .map_err(|e| ReauthError::Failed(format!("生成 RFC 9449 DPoP 密钥失败: {e}")))?;
    let client_id = std::env::var("GOOGLE_AI_PLAN_CLIENT_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_GOOGLE_OAUTH_CLIENT_ID.to_string());

    let mut loopback = start_loopback_listener(
        state.clone(),
        LoopbackBindOptions {
            preferred_port: Some(0),
            fallback_port: None,
            callback_path: "/oauth2callback".to_string(),
            cancel_existing_on_busy: false,
            max_retries: 1,
            retry_delay_ms: 100,
            enable_fragment_bootstrap: false,
        },
    )
    .await
    .map_err(|e| ReauthError::Failed(format!("启动 Google OAuth 本地回调失败: {e}")))?;

    let auth_url = build_google_ai_plan_authorize_url(
        &client_id,
        &loopback.redirect_uri,
        &pkce,
        &state,
        false,
    )
    .map_err(|e| ReauthError::Failed(format!("构造 Google OAuth 授权地址失败: {e}")))?;
    open_external_url_in_system_browser(&auth_url).map_err(ReauthError::Failed)?;

    let Some(cb_rx) = loopback.callback_rx.take() else {
        loopback.cancel();
        return Err(ReauthError::Failed(
            "Google OAuth 回调通道不可用".to_string(),
        ));
    };

    let payload = tokio::select! {
        _ = cancel_rx.changed() => {
            loopback.cancel();
            return Err(ReauthError::Cancelled);
        }
        _ = tokio::time::sleep(timeout) => {
            loopback.cancel();
            return Err(ReauthError::TimedOut);
        }
        res = cb_rx => res.map_err(|_| ReauthError::Cancelled)?,
    };

    let code = match payload.outcome {
        PastedRedirectOutcome::Code(c) => c,
        PastedRedirectOutcome::ProviderError { error, description } => {
            return Err(ReauthError::Failed(format!(
                "Google OAuth 授权失败: {}",
                description.unwrap_or(error)
            )));
        }
        PastedRedirectOutcome::ImplicitToken { .. } => {
            return Err(ReauthError::Failed("Google OAuth 缺少授权码".to_string()));
        }
    };

    let dpop_proof = dpop_key
        .create_proof("POST", GOOGLE_OAUTH_TOKEN_URL, None, None, None)
        .map_err(|e| ReauthError::Failed(format!("生成 DPoP Proof 失败: {e}")))?;
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let resp = http
        .post(GOOGLE_OAUTH_TOKEN_URL)
        .header("DPoP", dpop_proof)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", loopback.redirect_uri.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", pkce.verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| ReauthError::Failed(format!("Google OAuth 令牌交换失败: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let raw = resp.text().await.unwrap_or_default();
        return Err(ReauthError::Failed(format!(
            "Google OAuth 令牌交换失败 ({status}): {}",
            fabushi_harness::gateway::redact_oauth_error_body(&raw)
        )));
    }
    let tok: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| ReauthError::Failed(format!("解析 Google OAuth 令牌失败: {e}")))?;
    let dpop_b64 = dpop_key
        .to_pkcs8_b64()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let cred_path = target_dir.join("google_ai_plan_oauth.json");
    let saved = persist_private_oauth_json(
        &cred_path,
        &serde_json::json!({
            "access_token": tok.get("access_token"),
            "refresh_token": tok.get("refresh_token"),
            "expires_in": tok.get("expires_in"),
            "dpop_key_pkcs8_b64": dpop_b64,
            "dpop_thumbprint": dpop_key.jwk_thumbprint().unwrap_or_default(),
        }),
    )?;

    Ok(ReauthSuccess {
        kind,
        auth_file_path: Some(saved),
        detail_zh: format!("{} 原生 OAuth + DPoP 登录成功", kind.display_name()),
        detail_en: format!(
            "{} native OAuth + DPoP sign-in completed",
            kind.display_name()
        ),
    })
}

async fn run_generic_device_flow_login(
    kind: SubscriptionKind,
    device_code_url: &str,
    token_url: &str,
    client_id: &str,
    scope: Option<&str>,
    supports_org_scope: bool,
    save_path: &Path,
    mut cancel_rx: watch::Receiver<bool>,
    timeout: Duration,
) -> Result<ReauthSuccess, ReauthError> {
    if *cancel_rx.borrow() {
        return Err(ReauthError::Cancelled);
    }
    let http = fabushi_harness::gateway::build_proxy_aware_http_client(
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(20)),
    );
    let device_resp = start_device_authorization(
        &http,
        &DeviceAuthRequest {
            device_code_url: device_code_url.to_string(),
            client_id: client_id.to_string(),
            scope: scope.map(ToOwned::to_owned),
            supports_org_scope,
            extra_params: BTreeMap::new(),
        },
    )
    .await
    .map_err(|e| {
        ReauthError::Failed(format!("发起 {} 设备码授权失败: {e}", kind.display_name()))
    })?;

    let verify_url = device_resp
        .verification_uri_complete
        .clone()
        .unwrap_or_else(|| device_resp.verification_uri.clone());
    if !verify_url.is_empty() {
        let _ = open_external_url_in_system_browser(&verify_url);
    }

    let mut poll_secs = device_resp.interval.max(1);
    let deadline = tokio::time::Instant::now()
        + timeout.min(Duration::from_secs(device_resp.expires_in.max(30)));
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(ReauthError::TimedOut);
        }
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err(ReauthError::Cancelled);
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(poll_secs)) => {}
        }
        match poll_device_token_once(&http, token_url, client_id, &device_resp.device_code)
            .await
            .map_err(|e| {
                ReauthError::Failed(format!("{} 设备码轮询失败: {e}", kind.display_name()))
            })? {
            DeviceTokenPollOutcome::Pending => continue,
            DeviceTokenPollOutcome::SlowDown { extra_secs } => {
                poll_secs = poll_secs.saturating_add(extra_secs.max(1));
                continue;
            }
            DeviceTokenPollOutcome::AccessDenied => {
                return Err(ReauthError::Failed(format!(
                    "{} 授权被拒绝",
                    kind.display_name()
                )));
            }
            DeviceTokenPollOutcome::ExpiredToken => return Err(ReauthError::TimedOut),
            DeviceTokenPollOutcome::SsoRequired { sso_url } => {
                return Err(ReauthError::Failed(format!(
                    "{} 需要完成 SSO 认证: {}",
                    kind.display_name(),
                    sso_url.unwrap_or_default()
                )));
            }
            DeviceTokenPollOutcome::SignedOut(msg) => return Err(ReauthError::Failed(msg)),
            DeviceTokenPollOutcome::Authorized(tok) => {
                let saved = persist_private_oauth_json(
                    save_path,
                    &serde_json::json!({
                        "access_token": tok.access_token,
                        "refresh_token": tok.refresh_token,
                        "expires_in": tok.expires_in,
                        "org_id": tok.org_id,
                    }),
                )?;
                return Ok(ReauthSuccess {
                    kind,
                    auth_file_path: Some(saved),
                    detail_zh: format!("{} 原生设备码登录成功", kind.display_name()),
                    detail_en: format!(
                        "{} native Device Flow sign-in completed",
                        kind.display_name()
                    ),
                });
            }
        }
    }
}

/// Runs the native in-app OAuth2 PKCE / RFC 8628 Device Flow / RFC 9449 DPoP re-authentication
/// flow for `kind` with zero external CLI shell-outs, optionally persisting into an isolated
/// multi-account directory.
pub async fn run_interactive_subscription_reauth_in_dir(
    kind: SubscriptionKind,
    home: &Path,
    isolated_dir: Option<&Path>,
    _data_dir: Option<&Path>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<ReauthSuccess, ReauthError> {
    let timeout = Duration::from_secs(DEFAULT_REAUTH_TIMEOUT_SECS);
    match kind {
        SubscriptionKind::CodexChatGpt => {
            let mut opts = CodexOAuthLoginOptions::default_for_home(home);
            if let Some(dir) = isolated_dir {
                opts.codex_home = dir.to_path_buf();
            }
            run_codex_pkce_oauth_login(opts, cancel_rx, None).await
        }
        SubscriptionKind::GoogleVertex
        | SubscriptionKind::GeminiCodeAssist
        | SubscriptionKind::Antigravity => {
            let target_dir = isolated_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".config").join("fabushi").join("google"));
            run_google_ai_plan_dpop_oauth_login(kind, &target_dir, cancel_rx, timeout).await
        }
        SubscriptionKind::ClaudeCode => {
            let config_dir = isolated_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".claude"));
            let opts = ClaudePkceLoginOptions::default_for_dir(&config_dir);
            run_claude_pkce_oauth_login(opts, cancel_rx, None).await
        }
        SubscriptionKind::GitHubCopilot => {
            let config_dir = isolated_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".config").join("github-copilot"));
            let opts = CopilotDeviceLoginOptions::default_for_dir(&config_dir);
            run_copilot_device_oauth_login(opts, cancel_rx, None).await
        }
        SubscriptionKind::GrokSuperGrok => {
            let save_path = isolated_dir
                .map(|d| d.join("grok_oauth.json"))
                .unwrap_or_else(|| home.join(".config").join("fabushi").join("grok_oauth.json"));
            run_generic_device_flow_login(
                SubscriptionKind::GrokSuperGrok,
                XAI_DEVICE_CODE_URL,
                XAI_TOKEN_URL,
                DEFAULT_XAI_DEVICE_CLIENT_ID,
                Some(XAI_DEVICE_SCOPE),
                false,
                &save_path,
                cancel_rx,
                timeout,
            )
            .await
        }
        SubscriptionKind::FabushiCloud => {
            if *cancel_rx.borrow() {
                return Err(ReauthError::Cancelled);
            }
            // First-party Fabushi Cloud reuses the user's authenticated Fabushi session token
            // directly against `{server_base_url}/api/v1/inference/openai/v1` (or `/go/v1`).
            // Never call a nonexistent `/oauth/device/code` endpoint.
            Ok(ReauthSuccess {
                kind: SubscriptionKind::FabushiCloud,
                auth_file_path: None,
                detail_zh: "已启用 Fabushi Cloud 官方云端会话（免配置）".to_string(),
                detail_en: "Fabushi Cloud first-party session activated (zero-setup)".to_string(),
            })
        }
        SubscriptionKind::OpenCodeGo => {
            let base = OPENCODE_CONSOLE_DEFAULT_URL.trim_end_matches('/');
            let save_path = isolated_dir
                .map(|d| d.join("opencode_go_oauth.json"))
                .unwrap_or_else(|| {
                    home.join(".config")
                        .join("fabushi")
                        .join("opencode_go_oauth.json")
                });
            run_generic_device_flow_login(
                SubscriptionKind::OpenCodeGo,
                &format!("{base}/oauth/device/code"),
                &format!("{base}/oauth/token"),
                OPENCODE_CLI_CLIENT_ID,
                Some("openid profile email"),
                true,
                &save_path,
                cancel_rx,
                timeout,
            )
            .await
        }
    }
}

/// Runs the native in-app OAuth/Device Flow re-authentication for `kind` in the default home directory.
pub async fn run_interactive_subscription_reauth(
    kind: SubscriptionKind,
    home: &Path,
    cancel_rx: watch::Receiver<bool>,
) -> Result<ReauthSuccess, ReauthError> {
    run_interactive_subscription_reauth_in_dir(kind, home, None, None, cancel_rx).await
}

#[cfg(test)]
mod fabushi_zero_setup_tests {
    use super::*;

    #[test]
    fn fabushi_cloud_maps_to_session_and_builds_inference_urls() {
        assert_eq!(
            native_integration_for_subscription_kind(SubscriptionKind::FabushiCloud),
            ("fabushi", "session")
        );
        assert_eq!(
            fabushi_cloud_inference_base_url("https://api.fabushi.ai/", false),
            "https://api.fabushi.ai/api/v1/inference/openai/v1"
        );
        assert_eq!(
            fabushi_cloud_inference_base_url("https://api.fabushi.ai", true),
            "https://api.fabushi.ai/api/v1/inference/go/v1"
        );
        assert!(fabushi_desktop_client_header().starts_with("desktop/"));

        let rec = classify_provider_recovery(
            "fabushi",
            Some("fabushi_cloud"),
            true,
            Some("provider_not_configured"),
            Some("Hosted upstream API keys not configured"),
        );
        assert!(!rec.supports_browser_relogin);
        assert_eq!(rec.badge_en, "Not Configured");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_tx, rx) = watch::channel(false);
        let res = rt.block_on(run_interactive_subscription_reauth_in_dir(
            SubscriptionKind::FabushiCloud,
            Path::new("/tmp"),
            None,
            None,
            rx,
        ));
        assert!(
            res.is_ok(),
            "FabushiCloud must activate zero-setup session immediately without device flow"
        );
    }
}
