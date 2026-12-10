//! Shared wire protocol (`fabushi-client-browser-v1`) between Fabushi host runtimes
//! (Desktop loopback bridge & Server relay) and the Fabushi Chrome MV3 extension.
//!
//! Invariants:
//! - Strictly 12 safe atomic commands (`ExtBrowserCommand`) — zero `eval_js`, zero `cookies`.
//! - Zero query-string tokens on WebSocket URIs; first-frame `AuthChallenge`/`AuthHello`/`AuthOk`.
//! - Constant-time `HMAC-SHA256(secret, "{nonce}:{extension_id}:{device_id}")` for local loopback.
//! - Presence/result URLs: `http:`/`https:` only, query/fragment/userinfo stripped, <= 8192 bytes.
//! - Sensitive approvals (`password`, `payment`, `sign_in`, `download`, `prompt_injection`) forbid `"always"`.

use std::fmt;

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::types::{BotBrowserError, NormalizedOrigin};

type HmacSha256 = Hmac<Sha256>;

pub const EXTENSION_PROTOCOL_NAME: &str = "fabushi-client-browser-v1";
pub const EXTENSION_PROTOCOL_VERSION: u32 = 1;
pub const EXTENSION_LOOPBACK_WS_PATH: &str = "/v1/fabushi/ext";
pub const EXTENSION_SERVER_WS_PATH: &str = "/api/v1/fabushi/browser/bridge";
pub const EXTENSION_NATIVE_HOST_NAME: &str = "com.fabushi.extension_host";
pub const EXTENSION_CLIENT_KIND: &str = "extension";
pub const EXTENSION_DEFAULT_HEARTBEAT_MS: u64 = 25_000;
pub const EXTENSION_DEFAULT_PRESENCE_TTL_MS: u64 = 75_000;
pub const EXTENSION_DEFAULT_COMMAND_TIMEOUT_MS: u64 = 120_000;
pub const EXTENSION_MAX_WIRE_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub const EXTENSION_MAX_PRESENCE_URL_BYTES: usize = 8192;
pub const EXTENSION_MAX_PRESENCE_TABS: usize = 256;
pub const EXTENSION_DEFAULT_POLICY: &str = "ask_on_new_site";

pub const EXTENSION_HOST_CAPABILITIES: &[&str] = &[
    "atomic_commands_v1",
    "atomic_commands_v1_1",
    "approval_sync_v1",
    "policy_sync_v1",
    "emergency_stop_v1",
];

fn is_false(v: &bool) -> bool { !*v }
fn default_true() -> bool { true }
fn is_true(v: &bool) -> bool { *v }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavDirection { Back, Forward, Reload }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtTarget {
    Ref { r#ref: String },
    Css { css: String },
    Text { text: String },
    Point { x: f64, y: f64 },
}

/// Strictly bounded atomic command surface (v1 + v1.1; zero `eval_js`, zero `cookies`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ExtBrowserCommand {
    ListTabs,
    Health,
    Open { url: String },
    Navigate {
        tab_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<NavDirection>,
    },
    Snapshot {
        tab_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        all_frames: bool,
    },
    Screenshot { tab_id: u64, #[serde(default)] full_page: bool },
    Click { tab_id: u64, target: ExtTarget },
    #[serde(rename = "dblclick", alias = "dbl_click")]
    DblClick { tab_id: u64, target: ExtTarget },
    RightClick { tab_id: u64, target: ExtTarget },
    Hover { tab_id: u64, target: ExtTarget },
    Type {
        tab_id: u64,
        target: ExtTarget,
        text: String,
        #[serde(default)]
        submit: bool,
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        clear_first: bool,
    },
    #[serde(alias = "select")]
    SelectOption {
        tab_id: u64,
        target: ExtTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<usize>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<String>,
    },
    Drag { tab_id: u64, source: ExtTarget, target: ExtTarget },
    HandleDialog {
        tab_id: u64,
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_text: Option<String>,
    },
    PasteRich {
        tab_id: u64,
        target: ExtTarget,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        html: Option<String>,
    },
    WaitForSelector {
        tab_id: u64,
        target: ExtTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
    Press { tab_id: u64, key: String },
    Scroll { tab_id: u64, delta_x: f64, delta_y: f64 },
    WaitFor {
        tab_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ms: Option<u64>,
    },
    CloseTab { tab_id: u64 },
}

impl ExtBrowserCommand {
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::ListTabs => "list_tabs",
            Self::Health => "health",
            Self::Open { .. } => "open",
            Self::Navigate { .. } => "navigate",
            Self::Snapshot { .. } => "snapshot",
            Self::Screenshot { .. } => "screenshot",
            Self::Click { .. } => "click",
            Self::DblClick { .. } => "dblclick",
            Self::RightClick { .. } => "right_click",
            Self::Hover { .. } => "hover",
            Self::Type { .. } => "type",
            Self::SelectOption { .. } => "select_option",
            Self::Drag { .. } => "drag",
            Self::HandleDialog { .. } => "handle_dialog",
            Self::PasteRich { .. } => "paste_rich",
            Self::WaitForSelector { .. } => "wait_for_selector",
            Self::Press { .. } => "press",
            Self::Scroll { .. } => "scroll",
            Self::WaitFor { .. } => "wait_for",
            Self::CloseTab { .. } => "close_tab",
        }
    }

    pub const fn tab_id(&self) -> Option<u64> {
        match self {
            Self::ListTabs | Self::Health | Self::Open { .. } => None,
            Self::Navigate { tab_id, .. }
            | Self::Snapshot { tab_id, .. }
            | Self::Screenshot { tab_id, .. }
            | Self::Click { tab_id, .. }
            | Self::DblClick { tab_id, .. }
            | Self::RightClick { tab_id, .. }
            | Self::Hover { tab_id, .. }
            | Self::Type { tab_id, .. }
            | Self::SelectOption { tab_id, .. }
            | Self::Drag { tab_id, .. }
            | Self::HandleDialog { tab_id, .. }
            | Self::PasteRich { tab_id, .. }
            | Self::WaitForSelector { tab_id, .. }
            | Self::Press { tab_id, .. }
            | Self::Scroll { tab_id, .. }
            | Self::WaitFor { tab_id, .. }
            | Self::CloseTab { tab_id } => Some(*tab_id),
        }
    }

    pub fn navigation_url(&self) -> Option<&str> {
        match self {
            Self::Open { url } => Some(url.as_str()),
            Self::Navigate { url, .. } => url.as_deref(),
            _ => None,
        }
    }

    pub fn with_tab_id(&self, tab_id: u64) -> Self {
        match self.clone() {
            Self::Navigate { url, direction, .. } => Self::Navigate { tab_id, url, direction },
            Self::Snapshot { scope, all_frames, .. } => Self::Snapshot { tab_id, scope, all_frames },
            Self::Screenshot { full_page, .. } => Self::Screenshot { tab_id, full_page },
            Self::Click { target, .. } => Self::Click { tab_id, target },
            Self::DblClick { target, .. } => Self::DblClick { tab_id, target },
            Self::RightClick { target, .. } => Self::RightClick { tab_id, target },
            Self::Hover { target, .. } => Self::Hover { tab_id, target },
            Self::Type { target, text, submit, clear_first, .. } => {
                Self::Type { tab_id, target, text, submit, clear_first }
            }
            Self::SelectOption { target, value, label, index, values, .. } => {
                Self::SelectOption { tab_id, target, value, label, index, values }
            }
            Self::Drag { source, target, .. } => Self::Drag { tab_id, source, target },
            Self::HandleDialog { accept, prompt_text, .. } => {
                Self::HandleDialog { tab_id, accept, prompt_text }
            }
            Self::PasteRich { target, text, html, .. } => {
                Self::PasteRich { tab_id, target, text, html }
            }
            Self::WaitForSelector { target, state, timeout_ms, .. } => {
                Self::WaitForSelector { tab_id, target, state, timeout_ms }
            }
            Self::Press { key, .. } => Self::Press { tab_id, key },
            Self::Scroll { delta_x, delta_y, .. } => Self::Scroll { tab_id, delta_x, delta_y },
            Self::WaitFor { text, ms, .. } => Self::WaitFor { tab_id, text, ms },
            Self::CloseTab { .. } => Self::CloseTab { tab_id },
            other => other,
        }
    }
}

/// First-frame authentication proof inside [`ExtWireFrame::AuthHello`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtAuthProof {
    HmacSha256 { mac: String },
    Bearer { token: String },
}

impl fmt::Debug for ExtAuthProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HmacSha256 { .. } => f.debug_struct("HmacSha256").field("mac", &"[REDACTED]").finish(),
            Self::Bearer { .. } => f.debug_struct("Bearer").field("token", &"[REDACTED]").finish(),
        }
    }
}

/// 5+1 approval categories enforced across extension SidePanel and Desktop/Server host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtApprovalKind { Site, Password, Payment, SignIn, Download, PromptInjection }

impl ExtApprovalKind {
    pub const fn is_sensitive(self) -> bool { !matches!(self, Self::Site) }
    pub const fn allows_always_decision(self) -> bool { matches!(self, Self::Site) }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Site => "site",
            Self::Password => "password",
            Self::Payment => "payment",
            Self::SignIn => "sign_in",
            Self::Download => "download",
            Self::PromptInjection => "prompt_injection",
        }
    }

    pub fn validate_decision(self, decision: ExtApprovalDecision) -> Result<(), BotBrowserError> {
        if decision == ExtApprovalDecision::Always && !self.allows_always_decision() {
            return Err(BotBrowserError::PermissionDenied(format!(
                "approval decision 'always' is strictly forbidden for sensitive kind '{}'",
                self.as_str()
            )));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtApprovalDecision { Once, Always, Deny }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtDialogBlocked {
    pub dialog_type: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtUserDenied {
    pub kind: ExtApprovalKind,
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtDownloadFact {
    pub download_id: String,
    pub filename: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtInjectionFact {
    pub score: u32,
    #[serde(default)]
    pub signals: Vec<String>,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// Host-authoritative facts carried on every [`ExtWireFrame::Result`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtResultFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub true_origin: Option<String>,
    #[serde(default)]
    pub sanitized_url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog_blocked: Option<ExtDialogBlocked>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_denied: Option<ExtUserDenied>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub downloads: Vec<ExtDownloadFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub injection_detected: Option<ExtInjectionFact>,
}

impl ExtResultFacts {
    /// Defensively re-sanitizes extension-supplied URLs, origins, and strings before host ingestion.
    pub fn sanitized(&self) -> Self {
        let sanitized_url = sanitize_presence_url(&self.sanitized_url).unwrap_or_default();
        let true_origin = self
            .true_origin
            .as_deref()
            .and_then(|raw| NormalizedOrigin::parse(raw).ok())
            .or_else(|| (!sanitized_url.is_empty()).then(|| NormalizedOrigin::parse(&sanitized_url).ok()).flatten())
            .map(|o| o.as_str().to_string());

        let dialog_blocked = self.dialog_blocked.as_ref().map(|d| ExtDialogBlocked {
            dialog_type: sanitize_short_text(&d.dialog_type, 64),
            message: sanitize_short_text(&d.message, 512),
            url: d.url.as_deref().and_then(sanitize_presence_url),
        });
        let user_denied = self.user_denied.as_ref().map(|u| {
            let origin = NormalizedOrigin::parse(&u.origin)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| sanitize_short_text(&u.origin, 256));
            let host = if u.host.trim().is_empty() {
                NormalizedOrigin::parse(&origin).map(|o| o.host().to_string()).unwrap_or_default()
            } else {
                sanitize_short_text(&u.host, 256)
            };
            ExtUserDenied { kind: u.kind, origin, host, reason: opt_short_text(u.reason.as_deref(), 512) }
        });
        let downloads = self
            .downloads
            .iter()
            .take(64)
            .map(|dl| ExtDownloadFact {
                download_id: sanitize_short_text(&dl.download_id, 128),
                filename: sanitize_short_text(&dl.filename, 256),
                mime: sanitize_short_text(&dl.mime, 128),
                size_bytes: dl.size_bytes,
                sha256: opt_short_text(dl.sha256.as_deref(), 128),
                source_origin: dl.source_origin.as_deref().and_then(|o| NormalizedOrigin::parse(o).ok()).map(|o| o.as_str().to_string()),
                state: sanitize_short_text(&dl.state, 64),
                saved_path: opt_short_text(dl.saved_path.as_deref(), 512),
            })
            .collect();
        let injection_detected = self.injection_detected.as_ref().map(|inj| ExtInjectionFact {
            score: inj.score,
            signals: inj.signals.iter().take(32).map(|s| sanitize_short_text(s, 128)).filter(|s| !s.is_empty()).collect(),
            blocked: inj.blocked,
            excerpt: opt_short_text(inj.excerpt.as_deref(), 512),
        });

        Self {
            true_origin,
            sanitized_url,
            title: sanitize_short_text(&self.title, 512),
            dialog_blocked,
            user_denied,
            downloads,
            injection_detected,
        }
    }
}

/// Sanitized Chrome tab metadata carried in [`ExtWireFrame::Presence`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtTabInfo {
    pub tab_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub incognito: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<i64>,
}

impl ExtTabInfo {
    pub fn sanitized(&self) -> Option<Self> {
        let url = sanitize_presence_url(&self.url)?;
        Some(Self {
            tab_id: self.tab_id,
            window_id: self.window_id,
            url,
            title: sanitize_short_text(&self.title, 512),
            active: self.active,
            pinned: self.pinned,
            incognito: self.incognito,
            group_id: self.group_id,
        })
    }
}

/// Tagged WebSocket wire envelope for `fabushi-client-browser-v1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtWireFrame {
    AuthChallenge { nonce: String, protocol_version: u32, host_id: String },
    AuthHello {
        extension_id: String,
        extension_version: String,
        device_id: String,
        protocol_version: u32,
        #[serde(default)]
        capabilities: Vec<String>,
        client_kind: String,
        auth: ExtAuthProof,
    },
    AuthOk {
        session_id: String,
        #[serde(default)]
        host_capabilities: Vec<String>,
        heartbeat_ms: u64,
        presence_ttl_ms: u64,
    },
    AuthError { code: String, message: String },
    Presence {
        #[serde(default)]
        share_enabled: bool,
        #[serde(default)]
        tabs: Vec<ExtTabInfo>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_tab_id: Option<u64>,
        #[serde(default)]
        timestamp_ms: i64,
    },
    Command {
        request_id: String,
        command: ExtBrowserCommand,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requester_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    Result {
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        #[serde(default)]
        facts: ExtResultFacts,
    },
    ApprovalRequested {
        approval_id: String,
        kind: ExtApprovalKind,
        origin: String,
        #[serde(default)]
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tab_id: Option<u64>,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        args_hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default)]
        created_at_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at_ms: Option<i64>,
    },
    ApprovalResolved {
        approval_id: String,
        decision: ExtApprovalDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved_by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default)]
        resolved_at_ms: i64,
    },
    PolicySync {
        #[serde(default)]
        default_policy: String,
        #[serde(default)]
        allowed_origins: Vec<String>,
        #[serde(default)]
        blocked_origins: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        share_enabled: Option<bool>,
        #[serde(default)]
        revision: u64,
    },
    EmergencyStop {
        #[serde(default)]
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initiated_by: Option<String>,
        #[serde(default)]
        timestamp_ms: i64,
    },
    Ping { #[serde(default)] timestamp_ms: i64 },
    Pong { #[serde(default)] timestamp_ms: i64 },
}

impl ExtWireFrame {
    pub fn parse_bounded(raw: &str) -> Result<Self, BotBrowserError> {
        if raw.len() > EXTENSION_MAX_WIRE_FRAME_BYTES {
            return Err(BotBrowserError::PermissionDenied(format!(
                "extension wire frame exceeds {EXTENSION_MAX_WIRE_FRAME_BYTES} bytes"
            )));
        }
        serde_json::from_str(raw)
            .map_err(|e| BotBrowserError::Cdp(format!("invalid extension wire frame JSON: {e}")))
    }

    pub fn to_json_bounded(&self) -> Result<String, BotBrowserError> {
        let encoded = serde_json::to_string(self)
            .map_err(|e| BotBrowserError::Cdp(format!("serialize wire frame failed: {e}")))?;
        if encoded.len() > EXTENSION_MAX_WIRE_FRAME_BYTES {
            return Err(BotBrowserError::PermissionDenied(format!(
                "serialized wire frame exceeds {EXTENSION_MAX_WIRE_FRAME_BYTES} bytes"
            )));
        }
        Ok(encoded)
    }
}

/// Namespaced Chrome extension tab ID: `chrome:<member_hash8>:<device_hash6>:<tab_id>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NamespacedTabId {
    pub member_hash: String,
    pub device_hash: String,
    pub tab_id: u64,
}

impl NamespacedTabId {
    pub fn from_ids(member_id: &str, device_id: &str, tab_id: u64) -> Self {
        Self { member_hash: member_hash8(member_id), device_hash: device_hash6(device_id), tab_id }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.trim().split(':');
        let (prefix, mh, dh, tid_raw) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || prefix != "chrome" || !is_lower_hex_len(mh, 8) || !is_lower_hex_len(dh, 6) {
            return None;
        }
        Some(Self { member_hash: mh.to_string(), device_hash: dh.to_string(), tab_id: tid_raw.parse().ok()? })
    }

    pub fn format_id(&self) -> String {
        format!("chrome:{}:{}:{}", self.member_hash, self.device_hash, self.tab_id)
    }
}

impl fmt::Display for NamespacedTabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "chrome:{}:{}:{}", self.member_hash, self.device_hash, self.tab_id)
    }
}

pub fn is_chrome_tab_id(raw: &str) -> bool { NamespacedTabId::parse(raw).is_some() }
pub fn member_hash8(member_id: &str) -> String { sha256_hex_prefix(member_id, 8) }
pub fn device_hash6(device_id: &str) -> String { sha256_hex_prefix(device_id, 6) }

fn sha256_hex_prefix(input: &str, hex_chars: usize) -> String {
    let encoded = hex::encode(Sha256::digest(input.as_bytes()));
    encoded[..hex_chars.min(encoded.len())].to_string()
}

fn is_lower_hex_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Sanitizes a URL for presence/facts sharing: `http:`/`https:` only, strips
/// username/password/query/fragment, rejects control chars, caps length <= 8192 bytes.
pub fn sanitize_presence_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    parsed.set_username("").ok()?;
    parsed.set_password(None).ok()?;
    parsed.set_query(None);
    parsed.set_fragment(None);
    let full = parsed.to_string();
    if full.len() <= EXTENSION_MAX_PRESENCE_URL_BYTES {
        return Some(full);
    }
    if NormalizedOrigin::parse(&full).ok()?.as_str().len() > EXTENSION_MAX_PRESENCE_URL_BYTES {
        return None;
    }
    let mut cut = EXTENSION_MAX_PRESENCE_URL_BYTES;
    while cut > 0 && !full.is_char_boundary(cut) { cut -= 1; }
    Some(full[..cut].to_string())
}

pub fn generate_random_hex_bytes(num_bytes: usize) -> Result<String, BotBrowserError> {
    if num_bytes == 0 || num_bytes > 1024 {
        return Err(BotBrowserError::Crypto(format!("invalid random byte length: {num_bytes}")));
    }
    let mut buf = vec![0u8; num_bytes];
    getrandom::getrandom(&mut buf).map_err(|e| BotBrowserError::Crypto(format!("CSPRNG failure: {e}")))?;
    Ok(hex::encode(buf))
}

/// Computes lowercase hex `HMAC-SHA256(secret, "{nonce}:{extension_id}:{device_id}")`.
pub fn compute_extension_hmac_hex(
    secret: &str,
    nonce: &str,
    extension_id: &str,
    device_id: &str,
) -> Result<String, BotBrowserError> {
    if secret.is_empty() {
        return Err(BotBrowserError::Crypto("extension bridge secret cannot be empty".into()));
    }
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|e| BotBrowserError::Crypto(format!("HMAC init failed: {e}")))?;
    mac.update(format!("{nonce}:{extension_id}:{device_id}").as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Verifies `HMAC-SHA256(secret, "{nonce}:{extension_id}:{device_id}")` in constant time.
pub fn verify_extension_hmac_hex(
    secret: &str,
    nonce: &str,
    extension_id: &str,
    device_id: &str,
    provided_mac_hex: &str,
) -> bool {
    if secret.is_empty() || nonce.is_empty() || extension_id.is_empty() || device_id.is_empty() {
        return false;
    }
    let Ok(provided) = hex::decode(provided_mac_hex.trim()) else { return false; };
    if provided.len() != 32 { return false; }
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else { return false; };
    mac.update(format!("{nonce}:{extension_id}:{device_id}").as_bytes());
    mac.verify_slice(&provided).is_ok()
}

pub fn compute_approval_args_hash(
    kind: ExtApprovalKind,
    origin: &str,
    command: Option<&ExtBrowserCommand>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update(b"\x1f");
    let canonical = NormalizedOrigin::parse(origin)
        .map(|o| o.as_str().to_string())
        .unwrap_or_else(|_| origin.trim().to_ascii_lowercase());
    hasher.update(canonical.as_bytes());
    hasher.update(b"\x1f");
    if let Some(cmd) = command {
        if let Ok(json) = serde_json::to_string(cmd) {
            hasher.update(json.as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

pub fn is_valid_extension_id(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginValidationPolicy {
    pub allowed_extension_ids: Vec<String>,
    pub allow_loopback_or_empty_for_tests: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedWsOrigin { ChromeExtension(String), TestLoopbackOrEmpty }

pub fn validate_extension_ws_origin(
    origin_header: Option<&str>,
    policy: &OriginValidationPolicy,
) -> Result<ValidatedWsOrigin, BotBrowserError> {
    let trimmed = origin_header.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return if policy.allow_loopback_or_empty_for_tests {
            Ok(ValidatedWsOrigin::TestLoopbackOrEmpty)
        } else {
            Err(BotBrowserError::PermissionDenied("missing Origin header on extension WebSocket upgrade".into()))
        };
    }
    if let Some(ext_id) = trimmed.strip_prefix("chrome-extension://") {
        if !is_valid_extension_id(ext_id) {
            return Err(BotBrowserError::PermissionDenied(format!("invalid chrome-extension Origin: '{trimmed}'")));
        }
        if !policy.allowed_extension_ids.is_empty() && !policy.allowed_extension_ids.iter().any(|id| id == ext_id) {
            return Err(BotBrowserError::PermissionDenied(format!("extension id '{ext_id}' not allowlisted")));
        }
        return Ok(ValidatedWsOrigin::ChromeExtension(ext_id.to_string()));
    }
    if policy.allow_loopback_or_empty_for_tests && is_loopback_http_origin(trimmed) {
        return Ok(ValidatedWsOrigin::TestLoopbackOrEmpty);
    }
    Err(BotBrowserError::PermissionDenied(format!(
        "disallowed WebSocket Origin '{trimmed}' (expected chrome-extension://<id>)"
    )))
}

pub fn validate_ws_request_no_query_tokens(uri_query: Option<&str>) -> Result<(), BotBrowserError> {
    if uri_query.is_some_and(|q| !q.trim().is_empty()) {
        return Err(BotBrowserError::PermissionDenied(
            "query parameters are forbidden on extension WebSocket endpoints; use first-frame auth_hello".into(),
        ));
    }
    Ok(())
}

fn is_loopback_http_origin(origin: &str) -> bool {
    let Ok(p) = Url::parse(origin) else { return false; };
    matches!(p.scheme(), "http" | "https")
        && matches!(p.path(), "" | "/")
        && p.query().is_none() && p.fragment().is_none()
        && p.username().is_empty() && p.password().is_none()
        && matches!(p.host_str(), Some("127.0.0.1" | "localhost" | "[::1]" | "::1"))
}

fn opt_short_text(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    raw.map(|s| sanitize_short_text(s, max_bytes)).filter(|s| !s.is_empty())
}

fn sanitize_short_text(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if matches!(c, '\r' | '\n' | '\t') || c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes { return trimmed.to_string(); }
    let mut cut = max_bytes;
    while cut > 0 && !trimmed.is_char_boundary(cut) { cut -= 1; }
    trimmed[..cut].to_string()
}
