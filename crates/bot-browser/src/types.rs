use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const HIGH_SENSITIVITY_HOSTS: &[&str] = &[
    "stripe.com",
    "paypal.com",
    "checkout.stripe.com",
    "console.aws.amazon.com",
    "signin.aws.amazon.com",
    "console.cloud.google.com",
    "portal.azure.com",
    "dash.cloudflare.com",
    "namecheap.com",
    "godaddy.com",
    "porkbun.com",
    "vercel.com",
    "alipay.com",
    "pay.weixin.qq.com",
];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BotBrowserError {
    #[error("invalid origin: {0}")]
    InvalidOrigin(String),

    #[error("origin mismatch: expected {expected}, actual {actual}")]
    OriginMismatch { expected: String, actual: String },

    #[error("frame origin mismatch: expected {expected}, actual {actual}")]
    FrameOriginMismatch { expected: String, actual: String },

    #[error("credential not found: {0}")]
    CredentialNotFound(String),

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("storage error: {0}")]
    Storage(String),

    #[error("keyring error: {0}")]
    Keyring(String),

    #[error("totp error: {0}")]
    Totp(String),

    #[error("browser session locked for atomic secret fill")]
    SessionLockedForSecretFill,

    #[error("sidecar start failed: {0}")]
    SidecarStartFailed(String),

    #[error("sidecar timeout calling {method} after {timeout_ms}ms")]
    SidecarTimeout { method: String, timeout_ms: u64 },

    #[error("sidecar checksum mismatch: expected {expected}, actual {actual}")]
    SidecarChecksumMismatch { expected: String, actual: String },

    #[error("cdp error: {0}")]
    Cdp(String),

    #[error("assist card not found: {0}")]
    CardNotFound(String),

    #[error("approval required for credential {credential_id} on {origin} (card {card_id})")]
    ApprovalRequired {
        card_id: String,
        credential_id: String,
        origin: String,
    },

    #[error("approval denied: {0}")]
    ApprovalDenied(String),

    #[error("locator not found: {0}")]
    LocatorNotFound(String),

    #[error("Stale ref {ref_id} (snapshot rev {expected_rev} != {current_rev}); take a fresh snapshot")]
    StaleRef {
        ref_id: String,
        expected_rev: u64,
        current_rev: u64,
    },

    #[error("unsupported backend operation: {0}")]
    Unsupported(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("cookie import error: {0}")]
    CookieImport(String),

    #[error("script compilation error: {0}")]
    ScriptCompilation(String),

    #[error("script validation error: {0}")]
    ScriptValidation(String),

    #[error("script replay error: {0}")]
    ScriptReplay(String),

    #[error("secret leak detected in script manifest: {0}")]
    SecretLeakDetected(String),

    #[error("origin denied ({code}): {reason}")]
    OriginDenied { code: String, reason: String },

    #[error("origin approval required for {origin}")]
    OriginApprovalRequired {
        origin: String,
        host: String,
        is_loopback: bool,
        display_warning: Option<String>,
    },

    #[error("sandbox error: {0}")]
    Sandbox(String),

    #[error("browser automation cancelled by user: {0}")]
    ControlCancelled(String),

    #[error("javascript dialog blocking tab ({dialog_type}): {message}")]
    DialogBlocked {
        dialog_type: String,
        message: String,
    },

    #[error("ambiguous locator ({locator}) matched {match_count} elements")]
    AmbiguousLocator {
        locator: String,
        match_count: usize,
        samples: Vec<String>,
    },

    #[error("browser feature unavailable: {0}")]
    Unavailable(String),

    #[error("io error: {0}")]
    Io(String),
}

impl From<std::io::Error> for BotBrowserError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

impl From<browser_policy::SandboxPathError> for BotBrowserError {
    fn from(err: browser_policy::SandboxPathError) -> Self {
        Self::Sandbox(err.to_string())
    }
}

/// Structured reason for pausing autonomous browser execution and handing control to the human user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TakeoverReason {
    /// First-time navigation to a domain not yet on the allowlist.
    DomainApproval {
        origin: String,
        host: String,
        is_loopback: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_warning: Option<String>,
    },
    /// Login / 2FA / OAuth / Passkey authentication page (mandatory human takeover).
    Login {
        origin: String,
        signal: String,
        vault_available: bool,
    },
    /// Payment / checkout / billing / card-entry page (`PAYMENT_REQUIRED`, mandatory takeover).
    Payment {
        origin: String,
        signal: String,
    },
    /// CAPTCHA / anti-bot verification challenge (never bypassed; mandatory human takeover).
    Captcha {
        origin: String,
        signal: String,
    },
    /// Other high-sensitivity or irreversible action requiring explicit user confirmation.
    SensitiveAction {
        origin: String,
        description: String,
    },
    /// Routine agent-initiated handoff requesting the user's assistance on the page (distinct from
    /// high-risk sensitive action gates or permission denials).
    UserAssist {
        origin: String,
        description: String,
    },
}

impl TakeoverReason {
    /// Builds a structured [`TakeoverReason`] from a [`browser_policy::ProtectedPageMatch`].
    pub fn from_protected_page(
        origin: impl Into<String>,
        matched: &browser_policy::ProtectedPageMatch,
        vault_available: bool,
    ) -> Self {
        let origin = origin.into();
        let signal = matched.signal.clone();
        match matched.kind {
            browser_policy::ProtectedPageKind::PaymentRequired => Self::Payment { origin, signal },
            browser_policy::ProtectedPageKind::AuthRequired => Self::Login {
                origin,
                signal,
                vault_available,
            },
            browser_policy::ProtectedPageKind::CaptchaChallenge => {
                Self::Captcha { origin, signal }
            }
        }
    }

    /// Stable machine-readable takeover code (e.g. `"PAYMENT_REQUIRED"` for payment pages).
    pub const fn code(&self) -> &'static str {
        match self {
            Self::DomainApproval { .. } => "DOMAIN_APPROVAL_REQUIRED",
            Self::Login { .. } => "AUTH_REQUIRED",
            Self::Payment { .. } => "PAYMENT_REQUIRED",
            Self::Captcha { .. } => "CAPTCHA_CHALLENGE",
            Self::SensitiveAction { .. } => "SENSITIVE_ACTION_REQUIRED",
            Self::UserAssist { .. } => "USER_ASSIST_REQUIRED",
        }
    }

    /// Returns the associated page origin for this takeover reason.
    pub fn origin(&self) -> &str {
        match self {
            Self::DomainApproval { origin, .. }
            | Self::Login { origin, .. }
            | Self::Payment { origin, .. }
            | Self::Captcha { origin, .. }
            | Self::SensitiveAction { origin, .. }
            | Self::UserAssist { origin, .. } => origin.as_str(),
        }
    }
}

/// Host-collected DOM & frame signals evaluated by [`browser_policy::classify_protected_page`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageProtectionSignals {
    pub url: String,
    pub origin: String,
    pub title: String,
    pub visible_text_excerpt: String,
    pub has_password_input: bool,
    pub has_otp_input: bool,
    pub has_card_input: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub iframe_origins: Vec<String>,
}

impl PageProtectionSignals {
    /// Derives protection signals from an already-captured [`BrowserSnapshot`].
    pub fn from_snapshot(snapshot: &BrowserSnapshot) -> Self {
        let mut has_password_input = false;
        let mut has_otp_input = false;
        let mut has_card_input = false;
        let mut seen_iframes = std::collections::HashSet::new();
        let mut iframe_origins: Vec<String> = Vec::new();

        for node in &snapshot.interactive_elements {
            if let Some(frame_origin) = node
                .frame_origin
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != snapshot.origin)
            {
                if seen_iframes.insert(frame_origin) {
                    iframe_origins.push(frame_origin.to_string());
                }
            }

            if node
                .input_type
                .as_deref()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
            {
                has_password_input = true;
            }

            let is_input_like =
                node.tag.eq_ignore_ascii_case("input") || node.tag.eq_ignore_ascii_case("textarea");
            if !is_input_like {
                continue;
            }

            for field in [
                node.name.as_deref(),
                node.id.as_deref(),
                node.aria_label.as_deref(),
                node.placeholder.as_deref(),
                node.test_id.as_deref(),
                Some(node.selector.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                if field.is_empty() {
                    continue;
                }
                let lower = field.to_ascii_lowercase();
                if !has_password_input
                    && (lower.contains("password")
                        || lower.contains("passwd")
                        || lower.contains("passcode"))
                {
                    has_password_input = true;
                }
                if !has_otp_input
                    && (lower.contains("one-time-code")
                        || lower.contains("totp")
                        || lower.contains("2fa")
                        || lower.contains("mfa")
                        || contains_ascii_word(&lower, "otp"))
                {
                    has_otp_input = true;
                }
                if !has_card_input
                    && (lower.contains("cc-number")
                        || lower.contains("cc-csc")
                        || lower.contains("cc-exp")
                        || lower.contains("cardnumber")
                        || lower.contains("card-number")
                        || lower.contains("card_number")
                        || lower.contains("credit-card")
                        || lower.contains("credit_card")
                        || lower.contains("creditcard")
                        || contains_ascii_word(&lower, "cvv")
                        || contains_ascii_word(&lower, "cvc"))
                {
                    has_card_input = true;
                }
            }
        }

        let origin = if !snapshot.origin.trim().is_empty() {
            snapshot.origin.clone()
        } else {
            NormalizedOrigin::parse(&snapshot.url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_default()
        };

        Self {
            url: snapshot.url.clone(),
            origin,
            title: snapshot.title.clone(),
            visible_text_excerpt: snapshot.text_excerpt.clone(),
            has_password_input,
            has_otp_input,
            has_card_input,
            iframe_origins,
        }
    }

    /// Evaluates these signals with [`browser_policy::classify_protected_page`].
    pub fn classify(&self) -> Option<browser_policy::ProtectedPageMatch> {
        let input = browser_policy::PageSignalInput {
            url: &self.url,
            title: &self.title,
            visible_text_excerpt: &self.visible_text_excerpt,
            has_password_input: self.has_password_input,
            has_otp_input: self.has_otp_input,
            has_card_input: self.has_card_input,
            iframe_origins: &self.iframe_origins,
        };
        browser_policy::classify_protected_page(&input)
    }

    /// Evaluates these signals and maps any protected-page match into a structured [`TakeoverReason`].
    pub fn detect_takeover_reason(&self, vault_available: bool) -> Option<TakeoverReason> {
        let matched = self.classify()?;
        let origin = if !self.origin.trim().is_empty() {
            self.origin.clone()
        } else {
            NormalizedOrigin::parse(&self.url)
                .map(|o| o.as_str().to_string())
                .unwrap_or_else(|_| self.url.clone())
        };
        Some(TakeoverReason::from_protected_page(
            origin,
            &matched,
            vault_available,
        ))
    }
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == needle)
}

/// Canonical `scheme://host[:port]` origin (only `http` or `https`, no userinfo,
/// lowercased host, default ports `:80`/`:443` and path/query/fragment stripped).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NormalizedOrigin {
    canonical: String,
}

impl NormalizedOrigin {
    pub fn parse(raw: &str) -> Result<Self, BotBrowserError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::InvalidOrigin(
                "origin cannot be empty".to_string(),
            ));
        }

        let after_scheme = trimmed
            .split_once("://")
            .map(|(_, rest)| rest)
            .ok_or_else(|| {
                BotBrowserError::InvalidOrigin(format!("missing scheme:// in `{raw}`"))
            })?;

        let raw_authority = after_scheme
            .split(['/', '\\', '?', '#'])
            .next()
            .unwrap_or("");
        if raw_authority.contains('@') {
            return Err(BotBrowserError::InvalidOrigin(
                "embedded userinfo is not allowed in origin".to_string(),
            ));
        }

        let parsed = Url::parse(trimmed).map_err(|e| {
            BotBrowserError::InvalidOrigin(format!("failed to parse `{raw}`: {e}"))
        })?;

        let scheme = parsed.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(BotBrowserError::InvalidOrigin(format!(
                "unsupported scheme `{scheme}` (only http/https allowed)"
            )));
        }

        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(BotBrowserError::InvalidOrigin(
                "embedded userinfo is not allowed in origin".to_string(),
            ));
        }

        let host = parsed
            .host_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| {
                BotBrowserError::InvalidOrigin(format!("missing host in `{raw}`"))
            })?
            .to_ascii_lowercase();

        let canonical = match parsed.port() {
            Some(port) => format!("{scheme}://{host}:{port}"),
            None => format!("{scheme}://{host}"),
        };

        Ok(Self { canonical })
    }

    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    pub fn host(&self) -> &str {
        let authority = self
            .canonical
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&self.canonical);

        if authority.starts_with('[') {
            if let Some(end_bracket) = authority.find(']') {
                return &authority[..=end_bracket];
            }
            return authority;
        }

        match authority.split_once(':') {
            Some((host, _)) => host,
            None => authority,
        }
    }

    pub fn is_high_sensitivity(&self) -> bool {
        let host = self.host();
        HIGH_SENSITIVITY_HOSTS.iter().any(|domain| {
            host == *domain
                || (host.len() > domain.len()
                    && host.ends_with(domain)
                    && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
        })
    }
}

impl std::fmt::Display for NormalizedOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.canonical)
    }
}

impl AsRef<str> for NormalizedOrigin {
    fn as_ref(&self) -> &str {
        &self.canonical
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReusePolicy {
    AutoReuse,
    ConfirmEveryTime,
}

impl ReusePolicy {
    pub fn default_for_origin(origin: &NormalizedOrigin) -> Self {
        if origin.is_high_sensitivity() {
            Self::ConfirmEveryTime
        } else {
            Self::AutoReuse
        }
    }
}

/// AI-visible credential metadata; intentionally holds zero secret fields.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct CredentialMeta {
    pub credential_id: String,
    pub origin: String,
    pub account_hint: String,
    pub has_totp: bool,
    pub reuse_policy: ReusePolicy,
    pub created_at_ms: i64,
    pub last_used_at_ms: Option<i64>,
}

/// Decrypted secret material strictly scoped in-process; never serializable and
/// redacted in `Debug`.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct DecryptedSecret {
    pub username: Zeroizing<String>,
    pub password: Zeroizing<String>,
    pub totp_secret: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for DecryptedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DecryptedSecret {{ username: [REDACTED], password: [REDACTED], has_totp: {} }}",
            self.totp_secret.is_some()
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ElementRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub device_pixel_ratio: f64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ViewportMetrics {
    pub width: f64,
    pub height: f64,
    pub device_pixel_ratio: f64,
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserTransientEvent {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub ts_ms: i64,
    #[serde(default)]
    pub age_ms: u64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl BrowserTransientEvent {
    pub fn is_error_or_warning(&self) -> bool {
        matches!(
            self.level.as_str(),
            "error" | "warning"
        ) || matches!(
            self.kind.as_str(),
            "alert" | "validation" | "dialog" | "network_error" | "console_error"
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SnapshotScope {
    #[default]
    Viewport,
    FullPage,
    Subtree {
        root_ref: String,
    },
}

impl SnapshotScope {
    pub fn is_viewport(&self) -> bool {
        matches!(self, Self::Viewport)
    }

    pub fn from_str_loose(scope: Option<&str>, root_ref: Option<&str>) -> Self {
        let normalized = scope
            .map(str::trim)
            .unwrap_or("")
            .to_ascii_lowercase();
        match normalized.as_str() {
            "full_page" | "fullpage" | "full" | "document" => Self::FullPage,
            "subtree" => {
                if let Some(root) = root_ref.map(str::trim).filter(|s| !s.is_empty()) {
                    Self::Subtree {
                        root_ref: root.to_string(),
                    }
                } else {
                    Self::Viewport
                }
            }
            "" | "viewport" | "only_within_viewport" => {
                if let Some(root) = root_ref.map(str::trim).filter(|s| !s.is_empty()) {
                    Self::Subtree {
                        root_ref: root.to_string(),
                    }
                } else {
                    Self::Viewport
                }
            }
            _ => Self::Viewport,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct DomNodeSnapshot {
    pub ref_id: String,
    pub tag: String,
    pub input_type: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub aria_label: Option<String>,
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub text: String,
    pub value: Option<String>,
    pub is_password: bool,
    pub selector: String,
    pub frame_origin: Option<String>,
    pub rect: Option<ElementRect>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_overlay: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_viewport: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub readonly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_node_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_locator: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BrowserDownloadedFile {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub state: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserMediaElementInfo {
    #[serde(default)]
    pub ref_id: Option<String>,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub src: String,
    #[serde(default)]
    pub current_src: String,
    #[serde(default)]
    pub ready_state: u8,
    #[serde(default)]
    pub network_state: u8,
    #[serde(default)]
    pub error_code: Option<u8>,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub duration_secs: Option<f64>,
    #[serde(default)]
    pub video_width: u32,
    #[serde(default)]
    pub video_height: u32,
    #[serde(default)]
    pub in_shadow_dom: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserUnsupportedVideoInfo {
    #[serde(default)]
    pub src: String,
    #[serde(default)]
    pub page_url: String,
    #[serde(default)]
    pub codec_hint: String,
    #[serde(default)]
    pub reason: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct BrowserSnapshot {
    pub url: String,
    pub origin: String,
    pub title: String,
    pub text_excerpt: String,
    pub interactive_elements: Vec<DomNodeSnapshot>,
    pub redacted_field_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<ViewportMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_downloads: Vec<BrowserDownloadedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transient_events: Vec<BrowserTransientEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_dialog: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub observer_seq: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub snapshot_rev: u64,
    #[serde(default, skip_serializing_if = "SnapshotScope::is_viewport")]
    pub scope: SnapshotScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport_overflow_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_elements: Vec<BrowserMediaElementInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_video: Option<BrowserUnsupportedVideoInfo>,
}

impl BrowserSnapshot {
    /// Extracts protected-page signals (password/OTP/card inputs and cross-origin iframe origins).
    pub fn extract_protection_signals(&self) -> PageProtectionSignals {
        PageProtectionSignals::from_snapshot(self)
    }

    /// Classifies whether this snapshot represents a protected payment, CAPTCHA, or auth page.
    pub fn classify_protected_page(&self) -> Option<browser_policy::ProtectedPageMatch> {
        self.extract_protection_signals().classify()
    }

    /// Maps any detected protected-page signal on this snapshot into a structured [`TakeoverReason`].
    pub fn detect_takeover_reason(&self, vault_available: bool) -> Option<TakeoverReason> {
        self.extract_protection_signals()
            .detect_takeover_reason(vault_available)
    }

    /// Formats this snapshot as an LLM-safe untrusted payload wrapped in a fresh random-nonce
    /// `<untrusted_browser_data ...>...</untrusted_browser_data>` fence with sensitive URL query
    /// parameters redacted.
    pub fn render_untrusted_fenced_payload(&self) -> String {
        let mut sanitized = self.clone();
        sanitized.url = crate::host_facts::redact_sensitive_url(&self.url);
        for media in &mut sanitized.media_elements {
            if !media.src.is_empty() {
                media.src = crate::host_facts::redact_sensitive_url(&media.src);
            }
            if !media.current_src.is_empty() {
                media.current_src = crate::host_facts::redact_sensitive_url(&media.current_src);
            }
        }
        if let Some(ref mut uv) = sanitized.unsupported_video {
            if !uv.src.is_empty() {
                uv.src = crate::host_facts::redact_sensitive_url(&uv.src);
            }
            if !uv.page_url.is_empty() {
                uv.page_url = crate::host_facts::redact_sensitive_url(&uv.page_url);
            }
        }
        let body = serde_json::to_string_pretty(&sanitized).unwrap_or_else(|_| {
            format!(
                "url={}\ntitle={}\ntext={}",
                sanitized.url, sanitized.title, sanitized.text_excerpt
            )
        });
        crate::host_facts::wrap_untrusted_browser_payload("browser_snapshot", &body)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssistCardStatus {
    AwaitingUser,
    TimedOutResumable,
    SavedAndLoggedIn,
    ApprovedAndFilling,
    Completed,
    Denied,
    Expired,
    Cancelled,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorIssueKind {
    AuthExpired,
    NotConnected,
    MissingScope,
    ConnectionError,
}

impl ConnectorIssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::NotConnected => "not_connected",
            Self::MissingScope => "missing_scope",
            Self::ConnectionError => "connection_error",
        }
    }

    pub fn parse_loose(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auth_expired" | "expired" | "needs_reauth" | "unauthorized" | "401" => {
                Self::AuthExpired
            }
            "not_connected" | "needs_sign_in" | "disconnected" | "missing_credentials" => {
                Self::NotConnected
            }
            "missing_scope" | "needs_scope" | "missing_repo" | "missing_repos" | "403" | "404" => {
                Self::MissingScope
            }
            _ => Self::ConnectionError,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum AssistCardPayload {
    VaultLogin {
        card_id: String,
        task_id: String,
        session_id: String,
        chat_id: Option<i64>,
        origin: String,
        target_url: String,
        site_title: String,
        suggested_reuse_policy: ReusePolicy,
        is_high_sensitivity: bool,
        status: AssistCardStatus,
        status_note: Option<String>,
        saved_credential_id: Option<String>,
        saved_account_hint: Option<String>,
        created_at_ms: i64,
    },
    ReuseConfirm {
        card_id: String,
        task_id: String,
        session_id: String,
        chat_id: Option<i64>,
        credential_id: String,
        origin: String,
        target_url: String,
        account_hint: String,
        has_totp: bool,
        require_biometric_hint: bool,
        status: AssistCardStatus,
        status_note: Option<String>,
        created_at_ms: i64,
    },
    QrLogin {
        card_id: String,
        task_id: String,
        session_id: String,
        chat_id: Option<i64>,
        origin: String,
        target_url: String,
        png_bytes: Vec<u8>,
        countdown_secs: u32,
        refresh_interval_secs: u32,
        poll_attempt: u32,
        status: AssistCardStatus,
        status_note: Option<String>,
        redirected_url: Option<String>,
        created_at_ms: i64,
    },
    ClickCaptcha {
        card_id: String,
        task_id: String,
        session_id: String,
        chat_id: Option<i64>,
        origin: String,
        target_url: String,
        png_bytes: Vec<u8>,
        element_rect: ElementRect,
        instruction: String,
        max_clicks: u8,
        status: AssistCardStatus,
        status_note: Option<String>,
        created_at_ms: i64,
    },
    BrowserLivePreview {
        card_id: String,
        task_id: String,
        session_id: String,
        chat_id: Option<i64>,
        origin: String,
        target_url: String,
        page_title: String,
        status_label: String,
        reason: Option<String>,
        png_bytes: Vec<u8>,
        status: AssistCardStatus,
        status_note: Option<String>,
        created_at_ms: i64,
    },
    ConnectorAction {
        card_id: String,
        session_id: String,
        chat_id: Option<i64>,
        app_id: String,
        connector_id: String,
        connector_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_label: Option<String>,
        issue_kind: ConnectorIssueKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
        reason: String,
        status: AssistCardStatus,
        status_note: Option<String>,
        created_at_ms: i64,
    },
}

impl AssistCardPayload {
    pub fn card_id(&self) -> &str {
        match self {
            Self::VaultLogin { card_id, .. }
            | Self::ReuseConfirm { card_id, .. }
            | Self::QrLogin { card_id, .. }
            | Self::ClickCaptcha { card_id, .. }
            | Self::BrowserLivePreview { card_id, .. }
            | Self::ConnectorAction { card_id, .. } => card_id,
        }
    }

    pub fn session_id(&self) -> &str {
        match self {
            Self::VaultLogin { session_id, .. }
            | Self::ReuseConfirm { session_id, .. }
            | Self::QrLogin { session_id, .. }
            | Self::ClickCaptcha { session_id, .. }
            | Self::BrowserLivePreview { session_id, .. }
            | Self::ConnectorAction { session_id, .. } => session_id,
        }
    }

    pub fn target_url(&self) -> &str {
        match self {
            Self::VaultLogin { target_url, .. }
            | Self::ReuseConfirm { target_url, .. }
            | Self::QrLogin { target_url, .. }
            | Self::ClickCaptcha { target_url, .. }
            | Self::BrowserLivePreview { target_url, .. } => target_url,
            Self::ConnectorAction { app_id, .. } => app_id,
        }
    }

    pub fn chat_id(&self) -> Option<i64> {
        match self {
            Self::VaultLogin { chat_id, .. }
            | Self::ReuseConfirm { chat_id, .. }
            | Self::QrLogin { chat_id, .. }
            | Self::ClickCaptcha { chat_id, .. }
            | Self::BrowserLivePreview { chat_id, .. }
            | Self::ConnectorAction { chat_id, .. } => *chat_id,
        }
    }

    pub fn status(&self) -> AssistCardStatus {
        match self {
            Self::VaultLogin { status, .. }
            | Self::ReuseConfirm { status, .. }
            | Self::QrLogin { status, .. }
            | Self::ClickCaptcha { status, .. }
            | Self::BrowserLivePreview { status, .. }
            | Self::ConnectorAction { status, .. } => *status,
        }
    }

    pub fn set_status(&mut self, new_status: AssistCardStatus, note: Option<String>) {
        match self {
            Self::VaultLogin {
                status,
                status_note,
                ..
            }
            | Self::ReuseConfirm {
                status,
                status_note,
                ..
            }
            | Self::ClickCaptcha {
                status,
                status_note,
                ..
            }
            | Self::BrowserLivePreview {
                status,
                status_note,
                ..
            }
            | Self::ConnectorAction {
                status,
                status_note,
                ..
            } => {
                *status = new_status;
                *status_note = note;
            }
            Self::QrLogin {
                status,
                status_note,
                countdown_secs,
                ..
            } => {
                *status = new_status;
                *status_note = note;
                if matches!(
                    new_status,
                    AssistCardStatus::Expired
                        | AssistCardStatus::Cancelled
                        | AssistCardStatus::Denied
                ) {
                    *countdown_secs = 0;
                }
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct NormalizedClickPoint {
    pub norm_x: f64,
    pub norm_y: f64,
}

impl NormalizedClickPoint {
    pub fn new(norm_x: f64, norm_y: f64) -> Self {
        Self {
            norm_x: if norm_x.is_nan() {
                0.0
            } else {
                norm_x.clamp(0.0, 1.0)
            },
            norm_y: if norm_y.is_nan() {
                0.0
            } else {
                norm_y.clamp(0.0, 1.0)
            },
        }
    }

    pub fn clamped(self) -> Self {
        Self::new(self.norm_x, self.norm_y)
    }
}

/// Local-only in-process login submission from GPUI UI to vault/orchestrator.
/// Never serializable and redacted in `Debug`.
pub struct LocalLoginSubmission {
    pub card_id: String,
    pub username: Zeroizing<String>,
    pub password: Zeroizing<String>,
    pub totp_secret: Option<Zeroizing<String>>,
    pub account_hint: Option<String>,
    pub allow_auto_reuse: bool,
}

impl std::fmt::Debug for LocalLoginSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalLoginSubmission")
            .field("card_id", &self.card_id)
            .field("username", &"[REDACTED]")
            .field("password", &"[REDACTED]")
            .field("has_totp", &self.totp_secret.is_some())
            .field("account_hint", &self.account_hint)
            .field("allow_auto_reuse", &self.allow_auto_reuse)
            .finish()
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct TaskWakeup {
    pub task_id: String,
    pub session_id: String,
    pub chat_id: Option<i64>,
    pub target_url: String,
    pub origin: String,
    pub credential_id: String,
    pub triggered_at_ms: i64,
}

#[derive(Clone, Debug)]
pub enum BotBrowserEvent {
    UpsertCard(AssistCardPayload),
    UpdateCardStatus {
        card_id: String,
        chat_id: Option<i64>,
        status: AssistCardStatus,
        status_note: Option<String>,
        saved_credential_id: Option<String>,
        saved_account_hint: Option<String>,
        redirected_url: Option<String>,
    },
    RefreshQrImage {
        card_id: String,
        chat_id: Option<i64>,
        png_bytes: Vec<u8>,
        countdown_secs: u32,
        poll_attempt: u32,
    },
    TaskWakeupTriggered(TaskWakeup),
    SidecarRestarted {
        session_id: String,
        restart_count: u64,
        restored_url: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserBackendKind {
    CefEngine,
    WkWebView,
    ChromeCdp,
    ChromeExtension,
    MockCdp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SemanticLocator {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aria_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub css_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_attr: Option<String>,
}

impl SemanticLocator {
    pub fn by_ref_id(ref_id: impl Into<String>) -> Self {
        Self {
            ref_id: Some(ref_id.into()),
            ..Default::default()
        }
    }

    pub fn from_test_id(id: impl Into<String>) -> Self {
        Self {
            test_id: Some(id.into()),
            ..Default::default()
        }
    }

    pub fn by_test_id(id: impl Into<String>) -> Self {
        Self::from_test_id(id)
    }

    pub fn from_aria_label(label: impl Into<String>) -> Self {
        Self {
            aria_label: Some(label.into()),
            ..Default::default()
        }
    }

    pub fn by_aria_label(label: impl Into<String>) -> Self {
        Self::from_aria_label(label)
    }

    pub fn by_role_and_text(role: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: Some(role.into()),
            text_anchor: Some(text.into()),
            ..Default::default()
        }
    }

    pub fn by_text(text: impl Into<String>) -> Self {
        Self {
            text_anchor: Some(text.into()),
            ..Default::default()
        }
    }

    pub fn from_css(sel: impl Into<String>) -> Self {
        Self {
            css_selector: Some(sel.into()),
            ..Default::default()
        }
    }

    pub fn by_css(sel: impl Into<String>) -> Self {
        Self::from_css(sel)
    }

    pub fn by_name(name: impl Into<String>) -> Self {
        Self {
            name_attr: Some(name.into()),
            ..Default::default()
        }
    }

    /// Creates a locator targeting an XPath expression (`xpath=...`).
    pub fn by_xpath(expr: impl Into<String>) -> Self {
        let raw = expr.into();
        let trimmed = raw.trim();
        let normalized = if trimmed.starts_with("xpath=") {
            trimmed.to_string()
        } else {
            format!("xpath={trimmed}")
        };
        Self {
            css_selector: Some(normalized),
            ..Default::default()
        }
    }

    /// Creates a locator using Playwright-style `:has-text("...")` matching, optionally scoped
    /// to a base CSS selector.
    pub fn by_has_text(base_css: Option<&str>, text: impl Into<String>) -> Self {
        let quoted = serde_json::to_string(&text.into()).unwrap_or_else(|_| "\"\"".to_string());
        let base = base_css.map(str::trim).unwrap_or("");
        Self::from_css(format!("{base}:has-text({quoted})"))
    }

    /// Creates a locator using exact case-sensitive `:text-is("...")` matching, optionally scoped
    /// to a base CSS selector.
    pub fn by_text_is(base_css: Option<&str>, text: impl Into<String>) -> Self {
        let quoted = serde_json::to_string(&text.into()).unwrap_or_else(|_| "\"\"".to_string());
        let base = base_css.map(str::trim).unwrap_or("");
        Self::from_css(format!("{base}:text-is({quoted})"))
    }

    /// Creates a locator matching ARIA/implicit `role` whose accessible name contains `substring`
    /// (`role:<role>[name*="..."]`).
    pub fn by_role_and_name_substring(
        role: impl Into<String>,
        substring: impl Into<String>,
    ) -> Self {
        let role_str = role.into();
        let quoted =
            serde_json::to_string(&substring.into()).unwrap_or_else(|_| "\"\"".to_string());
        Self::from_css(format!("role:{}[name*={quoted}]", role_str.trim()))
    }

    /// Appends or replaces a `>> nth=<index>` disambiguator (supporting negative indices like `-1`
    /// for the last match).
    pub fn with_nth(mut self, nth: i32) -> Self {
        if let Some(ref mut css) = self.css_selector {
            let (base, _) = Self::parse_nth_suffix(css);
            *css = format!("{base} >> nth={nth}");
            return self;
        }
        if let (Some(role), Some(text)) = (self.role.as_deref(), self.text_anchor.as_deref()) {
            let (base_text, _) = Self::parse_nth_suffix(text);
            let quoted =
                serde_json::to_string(base_text).unwrap_or_else(|_| "\"\"".to_string());
            self.css_selector = Some(format!("role:{}[name={quoted}] >> nth={nth}", role.trim()));
            self.role = None;
            self.text_anchor = None;
            return self;
        }
        for slot in [
            &mut self.text_anchor,
            &mut self.aria_label,
            &mut self.test_id,
            &mut self.name_attr,
            &mut self.role,
        ] {
            if let Some(val) = slot {
                let (base, _) = Self::parse_nth_suffix(val);
                *val = format!("{base} >> nth={nth}");
                break;
            }
        }
        self
    }

    /// Extracts an optional trailing `>> nth=<N>` (including negative indices) from a locator string.
    pub fn parse_nth_suffix(raw: &str) -> (&str, Option<i32>) {
        let trimmed = raw.trim();
        if let Some((head, tail)) = trimmed.rsplit_once(">>") {
            let tail_trim = tail.trim();
            if let Some(num_str) = tail_trim
                .strip_prefix("nth=")
                .or_else(|| tail_trim.strip_prefix("NTH="))
            {
                if let Ok(n) = num_str.trim().parse::<i32>() {
                    return (head.trim(), Some(n));
                }
            }
        }
        (trimmed, None)
    }

    /// Returns the XPath expression when this locator encodes an `xpath=...` target.
    pub fn xpath(&self) -> Option<&str> {
        let raw = self.css_selector.as_deref()?.trim();
        let (base, _) = Self::parse_nth_suffix(raw);
        base.strip_prefix("xpath=")
            .or_else(|| base.strip_prefix("xpath:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Pins a `ref_id`-based locator to an expected snapshot revision (`el_N@rev=R`) so stale
    /// cross-snapshot references fail closed with [`BotBrowserError::StaleRef`].
    pub fn with_expected_rev(mut self, rev: u64) -> Self {
        if rev > 0 {
            if let Some(ref raw) = self.ref_id {
                let base = raw.split("@rev=").next().unwrap_or(raw).trim();
                if !base.is_empty() {
                    self.ref_id = Some(format!("{base}@rev={rev}"));
                }
            }
        }
        self
    }

    /// Parses a validated `stable_locator` or extended locator string (`loc=css:...`,
    /// `loc=role:button[name="..."]`, `loc=role:button[name*="..."]`, `loc=href:...`,
    /// `xpath=...`, `:has-text("...")`, `:text-is("...")`, `text="..."`, `... >> nth=N`)
    /// into a [`SemanticLocator`].
    pub fn from_stable_locator(raw: &str) -> Self {
        let trimmed = raw.trim();
        let (without_nth, nth_opt) = Self::parse_nth_suffix(trimmed);
        let body = without_nth.strip_prefix("loc=").unwrap_or(without_nth).trim();

        let base_loc = if let Some(xpath_expr) = body
            .strip_prefix("xpath=")
            .or_else(|| body.strip_prefix("xpath:"))
        {
            Self::by_xpath(xpath_expr.trim())
        } else if let Some(css) = body.strip_prefix("css:") {
            Self::from_css(css.trim())
        } else if let Some(href) = body.strip_prefix("href:") {
            let escaped = escape_css_attr(href.trim());
            Self::from_css(format!(r#"a[href="{escaped}"]"#))
        } else if let Some(role_spec) = body.strip_prefix("role:") {
            let spec = role_spec.trim();
            if let Some((role_part, rest)) = spec.split_once("[name*=") {
                let role = role_part.trim();
                let name_raw = rest.trim().trim_end_matches(']').trim();
                let unquoted = serde_json::from_str::<String>(name_raw)
                    .unwrap_or_else(|_| name_raw.trim_matches('"').to_string());
                if !role.is_empty() && !unquoted.is_empty() {
                    Self::by_role_and_name_substring(role, unquoted)
                } else {
                    Self::from_css(body)
                }
            } else if let Some((role_part, rest)) = spec.split_once("[name=") {
                let role = role_part.trim();
                let name_raw = rest.trim().trim_end_matches(']').trim();
                let unquoted = serde_json::from_str::<String>(name_raw)
                    .unwrap_or_else(|_| name_raw.trim_matches('"').to_string());
                if !role.is_empty() && !unquoted.is_empty() {
                    Self::by_role_and_text(role, unquoted)
                } else {
                    Self::from_css(body)
                }
            } else if !spec.is_empty() {
                Self {
                    role: Some(spec.to_string()),
                    ..Default::default()
                }
            } else {
                Self::default()
            }
        } else if let Some(text_spec) = body.strip_prefix("text=") {
            let t = text_spec.trim();
            if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                let unquoted = serde_json::from_str::<String>(t)
                    .unwrap_or_else(|_| t[1..t.len() - 1].to_string());
                Self::by_text_is(None, unquoted)
            } else {
                Self::by_text(t)
            }
        } else if body.starts_with('@') || body.starts_with("el_") {
            Self::by_ref_id(body)
        } else {
            Self::from_css(body)
        };

        match nth_opt {
            Some(n) => base_loc.with_nth(n),
            None => base_loc,
        }
    }

    pub fn is_empty(&self) -> bool {
        [
            &self.ref_id,
            &self.test_id,
            &self.aria_label,
            &self.role,
            &self.text_anchor,
            &self.css_selector,
            &self.name_attr,
        ]
        .iter()
        .all(|opt| opt.as_deref().is_none_or(|s| s.trim().is_empty()))
    }

    pub fn display_label(&self) -> String {
        if let Some(rid) = self.ref_id.as_deref().filter(|s| !s.trim().is_empty()) {
            return format!("ref_id={rid}");
        }
        if let Some(tid) = self.test_id.as_deref().filter(|s| !s.trim().is_empty()) {
            return format!("test_id={tid}");
        }
        if let Some(aria) = self.aria_label.as_deref().filter(|s| !s.trim().is_empty()) {
            return format!("aria_label={aria}");
        }
        if let Some(txt) = self.text_anchor.as_deref().filter(|s| !s.trim().is_empty()) {
            if let Some(role) = self.role.as_deref().filter(|s| !s.trim().is_empty()) {
                return format!("role={role}:text={txt}");
            }
            return format!("text={txt}");
        }
        if let Some(nm) = self.name_attr.as_deref().filter(|s| !s.trim().is_empty()) {
            return format!("name={nm}");
        }
        if let Some(css) = self.css_selector.as_deref().filter(|s| !s.trim().is_empty()) {
            let trimmed = css.trim();
            if trimmed.starts_with("xpath=") || trimmed.starts_with("role:") {
                return trimmed.to_string();
            }
            return format!("css={trimmed}");
        }
        if let Some(role) = self.role.as_deref().filter(|s| !s.trim().is_empty()) {
            return format!("role={role}");
        }
        "empty".to_string()
    }

    pub fn describe(&self) -> String {
        self.display_label()
    }

    pub fn to_css_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tid) = self.test_id.as_deref().filter(|s| !s.trim().is_empty()) {
            let (base, _) = Self::parse_nth_suffix(tid);
            out.push(format!(r#"[data-testid="{}"]"#, escape_css_attr(base)));
        }
        if let Some(aria) = self.aria_label.as_deref().filter(|s| !s.trim().is_empty()) {
            let (base, _) = Self::parse_nth_suffix(aria);
            out.push(format!(r#"[aria-label="{}"]"#, escape_css_attr(base)));
        }
        if let Some(nm) = self.name_attr.as_deref().filter(|s| !s.trim().is_empty()) {
            let (base, _) = Self::parse_nth_suffix(nm);
            out.push(format!(r#"[name="{}"]"#, escape_css_attr(base)));
        }
        if let Some(css) = self.css_selector.as_deref().filter(|s| !s.trim().is_empty()) {
            let (base, _) = Self::parse_nth_suffix(css);
            let is_extended = base.starts_with("xpath=")
                || base.starts_with("xpath:")
                || base.starts_with("role:")
                || base.contains(":has-text(")
                || base.contains(":text-is(");
            if !is_extended && !base.is_empty() {
                out.push(base.to_string());
            }
        }
        if let Some(role) = self.role.as_deref().filter(|s| !s.trim().is_empty()) {
            let (base, _) = Self::parse_nth_suffix(role);
            out.push(format!(r#"[role="{}"]"#, escape_css_attr(base)));
        }
        out
    }

    pub fn is_sensitive_hint(&self) -> bool {
        const MARKERS: &[&str] = &[
            "password",
            "passwd",
            "passcode",
            "pwd",
            "one-time-code",
            "totp",
            "secret",
            "api_key",
            "apikey",
            "auth_token",
            "access_token",
            "ct0",
        ];
        for candidate in [
            self.test_id.as_deref(),
            self.aria_label.as_deref(),
            self.css_selector.as_deref(),
            self.name_attr.as_deref(),
            self.text_anchor.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let lower = candidate.to_ascii_lowercase();
            if MARKERS.iter().any(|m| lower.contains(m)) {
                return true;
            }
            if lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| tok == "otp" || tok == "token" || tok == "pin")
            {
                return true;
            }
        }
        false
    }
}

fn escape_css_attr(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SameSitePolicy {
    Strict,
    Lax,
    None,
}

impl<'de> Deserialize<'de> for SameSitePolicy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" => Ok(Self::Strict),
            "lax" => Ok(Self::Lax),
            "none" | "no_restriction" => Ok(Self::None),
            other => Err(serde::de::Error::custom(format!(
                "unsupported sameSite value: {other}"
            ))),
        }
    }
}

fn default_cookie_path() -> String {
    "/".to_string()
}

fn deserialize_same_site_opt<'de, D>(deserializer: D) -> Result<Option<SameSitePolicy>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    let Some(raw) = val.as_str() else {
        return Ok(None);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "unspecified" | "default" => Ok(None),
        "strict" => Ok(Some(SameSitePolicy::Strict)),
        "lax" => Ok(Some(SameSitePolicy::Lax)),
        "none" | "no_restriction" => Ok(Some(SameSitePolicy::None)),
        other => Err(serde::de::Error::custom(format!(
            "unsupported sameSite value: {other}"
        ))),
    }
}

fn deserialize_cookie_expires_opt<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    match val {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                if i <= 0 {
                    Ok(None)
                } else {
                    Ok(Some(i))
                }
            } else if let Some(u) = num.as_u64() {
                if u == 0 {
                    Ok(None)
                } else {
                    Ok(Some(i64::try_from(u).unwrap_or(i64::MAX)))
                }
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() || f <= 0.0 {
                    Ok(None)
                } else {
                    Ok(Some(f.round() as i64))
                }
            } else {
                Ok(None)
            }
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let parsed = trimmed
                .parse::<f64>()
                .map_err(|_| serde::de::Error::custom("invalid cookie expiration string"))?;
            if !parsed.is_finite() || parsed <= 0.0 {
                Ok(None)
            } else {
                Ok(Some(parsed.round() as i64))
            }
        }
        _ => Err(serde::de::Error::custom("invalid cookie expiration type")),
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    #[serde(default = "default_cookie_path")]
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default, rename = "httpOnly", alias = "http_only")]
    pub http_only: bool,
    #[serde(
        default,
        rename = "sameSite",
        alias = "same_site",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_same_site_opt"
    )]
    #[zeroize(skip)]
    pub same_site: Option<SameSitePolicy>,
    #[serde(
        default,
        alias = "expires_unix_secs",
        alias = "expirationDate",
        alias = "expiry",
        alias = "expires_epoch_secs",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_cookie_expires_opt"
    )]
    pub expires: Option<i64>,
    #[serde(default, rename = "hostOnly", alias = "host_only")]
    pub host_only: bool,
    #[serde(default)]
    pub session: bool,
}

impl std::fmt::Debug for BrowserCookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserCookie")
            .field("name", &self.name)
            .field("value", &"[REDACTED]")
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("secure", &self.secure)
            .field("http_only", &self.http_only)
            .field("same_site", &self.same_site)
            .field("expires", &self.expires)
            .field("host_only", &self.host_only)
            .field("session", &self.session)
            .finish()
    }
}

impl BrowserCookie {
    pub fn new(
        name: impl Into<String>,
        value: impl Into<String>,
        domain: impl Into<String>,
    ) -> Self {
        let name = name.into();
        let domain = domain.into();
        let host_only = name.starts_with("__Host-") || !domain.trim().starts_with('.');
        Self {
            name,
            value: value.into(),
            domain,
            path: "/".to_string(),
            secure: false,
            http_only: false,
            same_site: None,
            expires: None,
            host_only,
            session: true,
        }
    }

    pub fn is_expired_at(&self, now_unix_secs: i64) -> bool {
        self.expires.is_some_and(|exp| exp <= now_unix_secs)
    }

    pub fn matches_host(&self, host: &str) -> bool {
        let host_norm = host.trim().trim_start_matches('.').to_ascii_lowercase();
        let domain_norm = self.domain.trim().trim_start_matches('.').to_ascii_lowercase();
        if host_norm.is_empty() || domain_norm.is_empty() {
            return false;
        }
        if self.host_only {
            host_norm == domain_norm
        } else {
            host_norm == domain_norm || host_norm.ends_with(&format!(".{domain_norm}"))
        }
    }

    pub fn to_cdp_cookie_param(&self) -> serde_json::Value {
        let path = if self.path.trim().is_empty() {
            "/"
        } else if self.path.starts_with('/') {
            self.path.as_str()
        } else {
            "/"
        };
        let mut obj = serde_json::Map::new();
        obj.insert("name".to_string(), serde_json::Value::String(self.name.clone()));
        obj.insert("value".to_string(), serde_json::Value::String(self.value.clone()));
        let clean_domain = self.domain.trim().trim_start_matches('.');
        let is_host_only = self.host_only || self.name.starts_with("__Host-");
        // In Chromium CDP `Network.setCookie` / `Network.setCookies`, supplying `domain` (even
        // without a leading dot) creates a domain cookie (`.example.com`), which shadows real
        // host-only cookies from the server. Omit `domain` and rely on `url` for host-only cookies.
        if !is_host_only && !clean_domain.is_empty() {
            let domain_value = if self.domain.trim().starts_with('.') {
                self.domain.trim().to_string()
            } else {
                format!(".{clean_domain}")
            };
            obj.insert("domain".to_string(), serde_json::Value::String(domain_value));
        }
        obj.insert("path".to_string(), serde_json::Value::String(path.to_string()));
        obj.insert("secure".to_string(), serde_json::Value::Bool(self.secure));
        obj.insert("httpOnly".to_string(), serde_json::Value::Bool(self.http_only));
        if let Some(ss) = self.same_site {
            let ss_str = match ss {
                SameSitePolicy::Strict => "Strict",
                SameSitePolicy::Lax => "Lax",
                SameSitePolicy::None => "None",
            };
            obj.insert("sameSite".to_string(), serde_json::Value::String(ss_str.to_string()));
        }
        if !self.session {
            if let Some(exp) = self.expires.filter(|&e| e > 0) {
                obj.insert("expires".to_string(), serde_json::json!(exp));
            }
        }
        if !clean_domain.is_empty() {
            let scheme = if self.secure { "https" } else { "http" };
            let host_for_url = if clean_domain.contains(':') && !clean_domain.starts_with('[') {
                format!("[{clean_domain}]")
            } else {
                clean_domain.to_string()
            };
            obj.insert(
                "url".to_string(),
                serde_json::Value::String(format!("{scheme}://{host_for_url}{path}")),
            );
        }
        serde_json::Value::Object(obj)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTimingMetric {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_index: Option<usize>,
    pub operation: String,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<BrowserBackendKind>,
    pub duration_ms: u64,
    pub success: bool,
    #[serde(default)]
    pub timestamp_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 5-state post-fill verification outcome for non-secret text inputs.
///
/// Secret fields are NEVER read back from the DOM and skip value verification completely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FillOutcome {
    Exact,
    Equivalent,
    Transformed,
    Appended,
    Unchanged,
}

impl FillOutcome {
    /// Returns `true` when the fill produced an accepted change (`Exact`, `Equivalent`, or
    /// `Transformed`); returns `false` for `Appended` or `Unchanged` so the caller may perform
    /// one real-pointer activation retry without double-typing formatted values.
    pub const fn is_accepted(self) -> bool {
        matches!(self, Self::Exact | Self::Equivalent | Self::Transformed)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Equivalent => "equivalent",
            Self::Transformed => "transformed",
            Self::Appended => "appended",
            Self::Unchanged => "unchanged",
        }
    }
}

fn normalize_fill_text(raw: &str) -> String {
    raw.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\u{200B}', "")
}

fn fold_fullwidth_digits(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '\u{FF10}'..='\u{FF19}' => char::from(b'0' + ((c as u32 - 0xFF10) as u8)),
            other => other,
        })
        .collect()
}

fn extract_ascii_digits(raw: &str) -> String {
    fold_fullwidth_digits(raw)
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect()
}

/// Classifies the observed DOM value of a non-secret input/editor after a fill attempt.
pub fn classify_fill_outcome(
    before_value: &str,
    expected_value: &str,
    actual_value: &str,
    clear_first: bool,
    input_type: &str,
) -> FillOutcome {
    let before = normalize_fill_text(before_value);
    let expected = normalize_fill_text(expected_value);
    let actual = normalize_fill_text(actual_value);

    if clear_first {
        if actual == expected {
            return FillOutcome::Exact;
        }
    } else if actual.contains(expected.as_str()) {
        return FillOutcome::Exact;
    }

    if input_type.eq_ignore_ascii_case("number")
        && !expected.trim().is_empty()
        && !actual.trim().is_empty()
    {
        if let (Ok(exp_num), Ok(act_num)) = (
            fold_fullwidth_digits(expected.trim()).parse::<f64>(),
            fold_fullwidth_digits(actual.trim()).parse::<f64>(),
        ) {
            if exp_num.is_finite() && act_num.is_finite() && exp_num == act_num {
                return FillOutcome::Equivalent;
            }
        }
    }

    let expected_folded = fold_fullwidth_digits(&expected);
    let integer_expected = expected_folded.trim();
    if !integer_expected.is_empty() && integer_expected.bytes().all(|b| b.is_ascii_digit()) {
        let actual_digits = extract_ascii_digits(&actual);
        if actual_digits == integer_expected {
            return FillOutcome::Equivalent;
        }
        let before_digits = extract_ascii_digits(&before);
        if clear_first
            && !before_digits.is_empty()
            && actual_digits == format!("{before_digits}{integer_expected}")
        {
            return FillOutcome::Appended;
        }
    }

    if clear_first && !before.is_empty() && actual == format!("{before}{expected}") {
        return FillOutcome::Appended;
    }

    if actual == before {
        FillOutcome::Unchanged
    } else {
        FillOutcome::Transformed
    }
}

/// Result of attempting `Page.stopLoading` + `Page.getFrameTree` responsiveness probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NavigationRecoveryReport {
    pub committed: bool,
    pub stopped: bool,
    pub current_url: String,
}

/// Sanitized, bounded response from an in-page policy-guarded [`BrowserSessionBackend::page_fetch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageFetchResponse {
    pub status: u16,
    pub ok: bool,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub headers: std::collections::HashMap<String, String>,
    pub body: String,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    None,
    #[default]
    Left,
    Middle,
    Right,
}

impl PointerButton {
    pub fn as_cdp_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Left => "left",
            Self::Middle => "middle",
            Self::Right => "right",
        }
    }

    pub fn as_cdp_buttons_mask(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 4,
        }
    }
}

/// Optional offset `(x, y)` relative to the target element's top-left corner for clicks.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClickPosition {
    pub x: f64,
    pub y: f64,
}

fn default_click_count() -> u8 {
    1
}

/// Fine-grained options for clicking locators or coordinates (supports double-click, right-click,
/// hold delay, element-relative offset, and forced click bypassing obstruction checks).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClickOptions {
    #[serde(default)]
    pub button: PointerButton,
    #[serde(default = "default_click_count")]
    pub click_count: u8,
    #[serde(default)]
    pub delay_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<ClickPosition>,
    #[serde(default)]
    pub force: bool,
}

impl Default for ClickOptions {
    fn default() -> Self {
        Self {
            button: PointerButton::Left,
            click_count: 1,
            delay_ms: 0,
            position: None,
            force: false,
        }
    }
}

impl ClickOptions {
    pub fn left() -> Self {
        Self::default()
    }

    pub fn double_click() -> Self {
        Self {
            click_count: 2,
            ..Self::default()
        }
    }

    pub fn right_click() -> Self {
        Self {
            button: PointerButton::Right,
            ..Self::default()
        }
    }

    pub fn with_force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    pub fn with_position(mut self, x: f64, y: f64) -> Self {
        self.position = Some(ClickPosition { x, y });
        self
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
}

fn default_true_bool() -> bool {
    true
}

/// Options controlling [`BrowserSessionBackend::fill_locator_with_options`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FillOptions {
    #[serde(default)]
    pub is_secret: bool,
    #[serde(default = "default_true_bool")]
    pub clear_first: bool,
}

impl Default for FillOptions {
    fn default() -> Self {
        Self {
            is_secret: false,
            clear_first: true,
        }
    }
}

/// Option selection descriptor for multi-select and native `<select>` controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectChoice {
    Value(String),
    Label(String),
    Index(usize),
}

/// Target DOM/visibility state awaited by [`BrowserSessionBackend::wait_for_locator_state`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitElementState {
    Attached,
    Detached,
    #[default]
    Visible,
    Hidden,
}

/// Active page-authored JavaScript dialog (`alert`, `confirm`, `prompt`, `beforeunload`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsDialogState {
    pub dialog_type: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_prompt: Option<String>,
    #[serde(default)]
    pub has_browser_handler: bool,
    #[serde(default)]
    pub opened_at_ms: i64,
}

impl JsDialogState {
    /// Formats a compact human/LLM-readable dialog summary (e.g. `"alert: Continue?"`).
    pub fn summary(&self) -> String {
        if self.message.trim().is_empty() {
            self.dialog_type.clone()
        } else {
            format!("{}: {}", self.dialog_type, self.message)
        }
    }
}

/// Host-observed popup or newly opened child page target event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopupEvent {
    pub target_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener_target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opener_frame_id: Option<String>,
    #[serde(default)]
    pub opened_at_ms: i64,
}

/// Host-intercepted `Page.fileChooserOpened` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChooserEvent {
    #[serde(default)]
    pub frame_id: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_node_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub opened_at_ms: i64,
}

/// Host-observed CDP download lifecycle event (`Page.downloadWillBegin` / `Page.downloadProgress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpDownloadEvent {
    pub guid: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub suggested_filename: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub received_bytes: u64,
    #[serde(default)]
    pub updated_at_ms: i64,
}


