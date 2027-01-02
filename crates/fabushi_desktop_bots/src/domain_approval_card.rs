//! Domain approval card models & anti-spoofing presentation lifted from `bot_assist_card.rs`
//! so `fabushi_desktop_browser` depends only on `fabushi_desktop_bots` (not `views::stage`).

use std::time::Instant;

use bot_browser::engine::prompts::{InputGuard, ACTIVATION_DELAY_MS};
use bot_browser::AssistCardStatus;
use fabushi_agent::hermes::browser_session::OriginApprovalDecision;
use serde::{Deserialize, Serialize};

fn default_awaiting_user_status() -> AssistCardStatus {
    AssistCardStatus::AwaitingUser
}

/// First-visit unknown domain approval card (`BotAssistCard::BrowserDomainApproval`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserDomainApprovalCard {
    pub card_id: String,
    pub approval_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_session_id: Option<String>,
    pub browser_session_id: String,
    pub origin: String,
    pub host: String,
    #[serde(default)]
    pub is_loopback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_warning: Option<String>,
    #[serde(default = "default_awaiting_user_status")]
    pub status: AssistCardStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    #[serde(default)]
    pub created_at_ms: i64,
}

impl BrowserDomainApprovalCard {
    pub fn new(
        approval_id: impl Into<String>,
        subagent_session_id: Option<String>,
        browser_session_id: impl Into<String>,
        origin: impl Into<String>,
        host: impl Into<String>,
        is_loopback: bool,
        display_warning: Option<String>,
    ) -> Self {
        let aid = approval_id.into();
        Self {
            card_id: format!("browser_domain_approval_{aid}"),
            approval_id: aid,
            subagent_session_id,
            browser_session_id: browser_session_id.into(),
            origin: origin.into(),
            host: host.into(),
            is_loopback,
            display_warning,
            status: AssistCardStatus::AwaitingUser,
            status_note: None,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    pub fn display_info(&self) -> DomainApprovalDisplayInfo {
        build_domain_approval_display(
            &self.origin,
            &self.host,
            self.display_warning.as_deref(),
        )
    }

    pub fn apply_decision(&mut self, decision: &OriginApprovalDecision) {
        match decision {
            OriginApprovalDecision::AllowOnce => {
                self.status = AssistCardStatus::Completed;
                self.status_note = Some("已允许本次会话访问".to_string());
            }
            OriginApprovalDecision::AllowAlways => {
                self.status = AssistCardStatus::Completed;
                self.status_note = Some("已永久加入域名白名单".to_string());
            }
            OriginApprovalDecision::Deny { note } => {
                self.status = AssistCardStatus::Denied;
                self.status_note = match note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(n) => Some(format!("已拒绝：{n}")),
                    None => Some("已拒绝访问此域名".to_string()),
                };
            }
        }
    }
}

/// Anti-spoofing domain presentation computed via `browser_policy::format_osc8_target`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomainApprovalDisplayInfo {
    pub host_prefix: String,
    pub registrable: String,
    pub host_suffix: String,
    pub punycode_host: String,
    pub url_display: String,
    pub has_idn: bool,
    pub had_unsafe_chars: bool,
    pub has_spoof_warning: bool,
    pub warning_text: Option<String>,
}

/// Builds highlighted registrable domain presentation and IDN/bidi spoofing warnings.
pub fn build_domain_approval_display(
    origin: &str,
    host: &str,
    display_warning: Option<&str>,
) -> DomainApprovalDisplayInfo {
    let target = if origin.contains("://") {
        origin.to_string()
    } else if !host.trim().is_empty() {
        format!("https://{}", host.trim())
    } else {
        origin.to_string()
    };
    let osc8 = browser_policy::format_osc8_target(&target);
    let punycode_host = {
        let joined = format!("{}{}{}", osc8.host_prefix, osc8.registrable, osc8.host_suffix);
        if joined.is_empty() {
            host.trim().to_string()
        } else {
            joined
        }
    };
    let explicit_warning = display_warning
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let has_spoof_warning =
        explicit_warning.is_some() || osc8.has_idn || osc8.had_unsafe_chars || osc8.has_userinfo;
    let warning_text = if has_spoof_warning {
        let mut parts: Vec<String> = Vec::new();
        if let Some(w) = explicit_warning {
            parts.push(w);
        }
        if osc8.has_idn {
            parts.push(format!(
                "检测到国际化域名（IDN / 同形字欺骗风险），Punycode 原文：{punycode_host}"
            ));
        }
        if osc8.had_unsafe_chars {
            parts.push("检测到隐藏双向控制符（Bidi / 零宽字符）欺骗风险".to_string());
        }
        if osc8.has_userinfo {
            parts.push("检测到 URL 内嵌凭据段（userinfo@）伪装风险".to_string());
        }
        Some(parts.join("；"))
    } else {
        None
    };
    let registrable = if osc8.registrable.is_empty() {
        host.trim().to_string()
    } else {
        osc8.registrable
    };
    DomainApprovalDisplayInfo {
        host_prefix: osc8.host_prefix,
        registrable,
        host_suffix: osc8.host_suffix,
        punycode_host,
        url_display: osc8.url_display,
        has_idn: osc8.has_idn,
        had_unsafe_chars: osc8.had_unsafe_chars,
        has_spoof_warning,
        warning_text,
    }
}

/// Interactive runtime state for a pending domain approval prompt with 500ms `InputGuard`
/// clickjacking protection and optional user denial note.
#[derive(Debug, Clone)]
pub struct DomainApprovalPromptState {
    pub approval_id: String,
    pub input_guard: InputGuard,
    pub deny_note: String,
}

impl DomainApprovalPromptState {
    /// Arms a new 500ms anti-misclick `InputGuard` starting at `now`.
    pub fn arm(approval_id: impl Into<String>, now: Instant) -> Self {
        Self {
            approval_id: approval_id.into(),
            input_guard: InputGuard::arm(now),
            deny_note: String::new(),
        }
    }

    pub fn is_unlocked(&self, now: Instant) -> bool {
        self.input_guard.is_live_at(now)
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.input_guard.tick(now)
    }

    pub fn remaining_guard_ms(&self, now: Instant) -> u64 {
        match self.input_guard.wake_at() {
            Some(until) if until > now => until
                .saturating_duration_since(now)
                .as_millis()
                .min(ACTIVATION_DELAY_MS as u128) as u64,
            _ => 0,
        }
    }

    pub fn set_deny_note(&mut self, note: Option<String>) {
        self.deny_note = note.unwrap_or_default().trim().to_string();
    }

    /// Resolves a user click only after the 500ms `InputGuard` has elapsed.
    /// Automatically attaches `self.deny_note` when denying without an explicit note.
    pub fn try_resolve(
        &mut self,
        decision: OriginApprovalDecision,
        now: Instant,
    ) -> Result<OriginApprovalDecision, String> {
        self.input_guard.tick(now);
        if !self.input_guard.is_live_at(now) {
            let rem = self.remaining_guard_ms(now).max(1);
            return Err(format!(
                "防误点安全保护中（剩余 {rem}ms），请稍候再确认"
            ));
        }
        Ok(match decision {
            OriginApprovalDecision::Deny { note: None } => {
                let trimmed = self.deny_note.trim();
                OriginApprovalDecision::Deny {
                    note: (!trimmed.is_empty()).then(|| trimmed.to_string()),
                }
            }
            other => other,
        })
    }
}

/// Fail-closed check for whether a domain approval `InputGuard` is currently unlocked.
/// Returns `false` whenever the prompt guard is absent (`None`).
pub fn is_domain_approval_prompt_unlocked(
    prompt: Option<&DomainApprovalPromptState>,
    now: Instant,
) -> bool {
    prompt.map(|p| p.is_unlocked(now)).unwrap_or(false)
}

/// Fail-closed domain-approval click resolver over a `card_id -> DomainApprovalPromptState` map.
/// If `card_id` has no armed guard yet, arms a fresh 500ms guard on the spot and rejects the click.
pub fn try_resolve_domain_approval_guard_in_map(
    prompts: &mut std::collections::HashMap<String, DomainApprovalPromptState>,
    card_id: &str,
    decision: OriginApprovalDecision,
    now: Instant,
) -> Result<OriginApprovalDecision, String> {
    let prompt = prompts
        .entry(card_id.to_string())
        .or_insert_with(|| DomainApprovalPromptState::arm(card_id, now));
    prompt.try_resolve(decision, now)
}

/// Extracts a clean display host (e.g. `sarvakosa.com`) from a public HTTP(S) web URL.
pub fn extract_web_url_host(web_url: &str) -> Option<String> {
    let origin = browser_policy::destination_origin(web_url.trim())?;
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
        .unwrap_or(&origin);
    let host = if authority.starts_with('[') {
        authority
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
    .trim();
    (!host.is_empty()).then(|| host.to_string())
}
