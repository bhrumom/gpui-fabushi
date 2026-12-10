//! Canonical MiniApp Store Review State Machine & Fail-Closed Submission Gate
//! (`fabushi_harness::apps::review_policy`).
//!
//! Single Layer-1 policy authority ensuring:
//! - Private submissions (`ContentVisibility::Private`) bypass public AI review and public domain
//!   verification for owner-only access with zero quota cost.
//! - Public third-party `hostedUrl` submissions MUST hold active, unexpired cryptographic domain
//!   ownership verification (fail-closed).
//! - Public submissions are governed by server-authoritative official AI moderation (zero human
//!   review queue): passing official AI moderation automatically publishes to `published`, while
//!   unapproved public submissions fail closed (`AiModerationRequired`).
//! - `APP_STATUS_PENDING_ADMIN_REVIEW` is retained strictly for backward-compatible deserialization
//!   of legacy database rows and is NEVER emitted for new submissions.
//! - Publisher display labels are sanitized server-side and never emit malformed `@.` or `@`.

use gpui_telegram_proto::ContentVisibility;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::domain_verify::canonicalize_verifiable_domain;
use super::manifest::AppDistributionKind;

/// Canonical store package / submission lifecycle statuses.
pub const APP_STATUS_DRAFT: &str = "draft";
pub const APP_STATUS_PENDING_DOMAIN_VERIFICATION: &str = "pending_domain_verification";
/// Legacy status retained solely for backward-compatible deserialization of historical rows.
pub const APP_STATUS_PENDING_ADMIN_REVIEW: &str = "pending_admin_review";
pub const APP_STATUS_CHANGES_REQUESTED: &str = "changes_requested";
pub const APP_STATUS_PUBLISHED: &str = "published";
pub const APP_STATUS_REJECTED: &str = "rejected";
pub const APP_STATUS_SUSPENDED: &str = "suspended";
pub const APP_STATUS_REVOKED: &str = "revoked";
pub const APP_STATUS_UNPUBLISHED: &str = "unpublished";
pub const APP_STATUS_QUARANTINED: &str = "quarantined";

/// Returns `true` iff `status` is one of the canonical Fabushi App Store lifecycle statuses.
pub fn is_valid_canonical_app_status(status: &str) -> bool {
    matches!(
        status.trim(),
        APP_STATUS_DRAFT
            | APP_STATUS_PENDING_DOMAIN_VERIFICATION
            | APP_STATUS_PENDING_ADMIN_REVIEW
            | APP_STATUS_CHANGES_REQUESTED
            | APP_STATUS_PUBLISHED
            | APP_STATUS_REJECTED
            | APP_STATUS_SUSPENDED
            | APP_STATUS_REVOKED
            | APP_STATUS_UNPUBLISHED
            | APP_STATUS_QUARANTINED
    )
}

/// Validates whether transitioning a store app from `from` to `to` is allowed by the canonical FSM.
///
/// `revoked` is permanently terminal; transitions out of `revoked` are unconditionally denied.
pub fn can_transition_app_status(from: &str, to: &str) -> bool {
    let from = from.trim();
    let to = to.trim();
    if !is_valid_canonical_app_status(from) || !is_valid_canonical_app_status(to) {
        return false;
    }
    match from {
        APP_STATUS_DRAFT => matches!(
            to,
            APP_STATUS_PENDING_DOMAIN_VERIFICATION
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_PUBLISHED
                | APP_STATUS_REJECTED
                | APP_STATUS_UNPUBLISHED
        ),
        APP_STATUS_PENDING_DOMAIN_VERIFICATION => matches!(
            to,
            APP_STATUS_DRAFT
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_PUBLISHED
                | APP_STATUS_UNPUBLISHED
                | APP_STATUS_REJECTED
        ),
        APP_STATUS_PENDING_ADMIN_REVIEW => matches!(
            to,
            APP_STATUS_PUBLISHED
                | APP_STATUS_CHANGES_REQUESTED
                | APP_STATUS_REJECTED
                | APP_STATUS_SUSPENDED
                | APP_STATUS_REVOKED
                | APP_STATUS_UNPUBLISHED
        ),
        APP_STATUS_CHANGES_REQUESTED => matches!(
            to,
            APP_STATUS_PENDING_DOMAIN_VERIFICATION
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_PUBLISHED
                | APP_STATUS_REJECTED
                | APP_STATUS_UNPUBLISHED
                | APP_STATUS_REVOKED
        ),
        APP_STATUS_REJECTED => matches!(
            to,
            APP_STATUS_PENDING_DOMAIN_VERIFICATION
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_PUBLISHED
                | APP_STATUS_UNPUBLISHED
                | APP_STATUS_REVOKED
        ),
        APP_STATUS_PUBLISHED => matches!(
            to,
            APP_STATUS_PENDING_DOMAIN_VERIFICATION
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_SUSPENDED
                | APP_STATUS_QUARANTINED
                | APP_STATUS_REVOKED
                | APP_STATUS_UNPUBLISHED
        ),
        APP_STATUS_SUSPENDED => matches!(
            to,
            APP_STATUS_PUBLISHED
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_REVOKED
                | APP_STATUS_UNPUBLISHED
        ),
        APP_STATUS_QUARANTINED => matches!(
            to,
            APP_STATUS_PUBLISHED
                | APP_STATUS_SUSPENDED
                | APP_STATUS_REVOKED
                | APP_STATUS_UNPUBLISHED
        ),
        APP_STATUS_UNPUBLISHED => matches!(
            to,
            APP_STATUS_PUBLISHED
                | APP_STATUS_PENDING_DOMAIN_VERIFICATION
                | APP_STATUS_PENDING_ADMIN_REVIEW
                | APP_STATUS_REVOKED
        ),
        APP_STATUS_REVOKED => false,
        _ => false,
    }
}

/// Governance decision actions applied for automated AI moderation or post-publish enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeratorDecisionAction {
    Approve,
    RequestChanges,
    Reject,
    Suspend,
    Revoke,
}

impl ModeratorDecisionAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "approve" | "approved" | "publish" => Some(Self::Approve),
            "request_changes" | "requestchanges" | "changes_requested" => {
                Some(Self::RequestChanges)
            }
            "reject" | "rejected" => Some(Self::Reject),
            "suspend" | "suspended" | "freeze" => Some(Self::Suspend),
            "revoke" | "revoked" | "takedown" => Some(Self::Revoke),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
            Self::Reject => "reject",
            Self::Suspend => "suspend",
            Self::Revoke => "revoke",
        }
    }

    pub fn target_status(self) -> &'static str {
        match self {
            Self::Approve => APP_STATUS_PUBLISHED,
            Self::RequestChanges => APP_STATUS_CHANGES_REQUESTED,
            Self::Reject => APP_STATUS_REJECTED,
            Self::Suspend => APP_STATUS_SUSPENDED,
            Self::Revoke => APP_STATUS_REVOKED,
        }
    }

    pub fn requires_reason(self) -> bool {
        !matches!(self, Self::Approve)
    }
}

/// Structured, machine-readable moderation and rejection reason codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewReasonCode {
    DomainUnverified,
    ImpersonationOrTrademark,
    ThirdPartyUnauthorizedWrapper,
    MaliciousOrPhishing,
    PrivacyPolicyMissing,
    BrokenOrUnreachable,
    UnsafeCapabilities,
    MetadataIncomplete,
    PolicyViolation,
    OwnerDispute,
    VerificationExpired,
    Other,
}

impl ReviewReasonCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DomainUnverified => "domain_unverified",
            Self::ImpersonationOrTrademark => "impersonation_or_trademark",
            Self::ThirdPartyUnauthorizedWrapper => "third_party_unauthorized_wrapper",
            Self::MaliciousOrPhishing => "malicious_or_phishing",
            Self::PrivacyPolicyMissing => "privacy_policy_missing",
            Self::BrokenOrUnreachable => "broken_or_unreachable",
            Self::UnsafeCapabilities => "unsafe_capabilities",
            Self::MetadataIncomplete => "metadata_incomplete",
            Self::PolicyViolation => "policy_violation",
            Self::OwnerDispute => "owner_dispute",
            Self::VerificationExpired => "verification_expired",
            Self::Other => "other",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "domain_unverified" => Some(Self::DomainUnverified),
            "impersonation_or_trademark" => Some(Self::ImpersonationOrTrademark),
            "third_party_unauthorized_wrapper" => Some(Self::ThirdPartyUnauthorizedWrapper),
            "malicious_or_phishing" => Some(Self::MaliciousOrPhishing),
            "privacy_policy_missing" => Some(Self::PrivacyPolicyMissing),
            "broken_or_unreachable" => Some(Self::BrokenOrUnreachable),
            "unsafe_capabilities" => Some(Self::UnsafeCapabilities),
            "metadata_incomplete" => Some(Self::MetadataIncomplete),
            "policy_violation" => Some(Self::PolicyViolation),
            "owner_dispute" => Some(Self::OwnerDispute),
            "verification_expired" => Some(Self::VerificationExpired),
            "other" => Some(Self::Other),
            _ => None,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::DomainUnverified => "域名所有权未验证",
            Self::ImpersonationOrTrademark => "品牌冒充或商标侵权",
            Self::ThirdPartyUnauthorizedWrapper => "未经授权封装第三方网站",
            Self::MaliciousOrPhishing => "恶意代码或钓鱼风险",
            Self::PrivacyPolicyMissing => "缺少隐私政策或合规披露",
            Self::BrokenOrUnreachable => "目标页面不可达或功能异常",
            Self::UnsafeCapabilities => "申请权限超出最小必要范围",
            Self::MetadataIncomplete => "应用名称、简介或图标信息不完整",
            Self::PolicyViolation => "违反 Fabushi 商店规范",
            Self::OwnerDispute => "收到域名真实所有者权属申诉",
            Self::VerificationExpired => "域名所有权定期复验已过期",
            Self::Other => "其他审核原因",
        }
    }

    pub fn label_en(self) -> &'static str {
        match self {
            Self::DomainUnverified => "Domain ownership not verified",
            Self::ImpersonationOrTrademark => "Brand impersonation or trademark infringement",
            Self::ThirdPartyUnauthorizedWrapper => "Unauthorized wrapper of a third-party website",
            Self::MaliciousOrPhishing => "Malicious behavior or phishing risk",
            Self::PrivacyPolicyMissing => "Missing privacy policy or disclosure",
            Self::BrokenOrUnreachable => "Target app or website is broken or unreachable",
            Self::UnsafeCapabilities => "Requested capabilities exceed least privilege",
            Self::MetadataIncomplete => "Incomplete app metadata (title, description, or icon)",
            Self::PolicyViolation => "Violates Fabushi Store guidelines",
            Self::OwnerDispute => "Ownership dispute filed by verified domain owner",
            Self::VerificationExpired => "Periodic domain ownership re-verification expired",
            Self::Other => "Other moderation reason",
        }
    }

    pub fn label(self, lang: &str) -> &'static str {
        if lang.trim().to_ascii_lowercase().starts_with("zh") {
            self.label_zh()
        } else {
            self.label_en()
        }
    }
}

/// Inputs evaluated by the fail-closed submission gate before persisting a store submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionGateInput {
    pub distribution_kind: AppDistributionKind,
    pub visibility: ContentVisibility,
    pub is_admin: bool,
    pub canonical_host: Option<String>,
    pub verified_domain_host: Option<String>,
    pub domain_verified_at_ms: Option<i64>,
    pub reverify_due_at_ms: Option<i64>,
    pub now_ms: i64,
    pub ai_review_passed: bool,
    pub has_high_risk_capabilities: bool,
}

impl Default for SubmissionGateInput {
    fn default() -> Self {
        Self {
            distribution_kind: AppDistributionKind::FappBundle,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: None,
            verified_domain_host: None,
            domain_verified_at_ms: None,
            reverify_due_at_ms: None,
            now_ms: 0,
            ai_review_passed: false,
            has_high_risk_capabilities: false,
        }
    }
}

/// Deterministic authorization and status-routing decision from [`evaluate_submission_gate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionGateOutcome {
    pub status: &'static str,
    pub domain_verified: bool,
    pub ai_advisory_only: bool,
    pub requires_human_review: bool,
    pub private_exempt: bool,
    pub reason: String,
}

/// Fail-closed gate rejections blocking unverified or unapproved public store submissions.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SubmissionGateError {
    #[error("hostedUrl submission is missing a canonical HTTPS domain host")]
    MissingCanonicalHost,
    #[error("canonical host `{host}` is invalid: {reason}")]
    InvalidCanonicalHost { host: String, reason: String },
    #[error("domain ownership for `{host}` must be cryptographically verified by your account before submitting to the public Fabushi App Store")]
    DomainOwnershipUnverified { host: String },
    #[error("domain ownership verification for `{host}` has expired and must be re-verified before submitting")]
    DomainVerificationExpired { host: String },
    #[error("public Fabushi App Store listing requires passing official server-side AI moderation")]
    AiModerationRequired,
}

/// Evaluates fail-closed store submission gates (zero human-review queue):
/// 1. `ContentVisibility::Private` submissions bypass public domain verification and public AI
///    moderation and are published immediately for owner-only private access.
/// 2. Public non-admin `hostedUrl` submissions MUST hold an active, unexpired cryptographic
///    domain-ownership verification matching `canonical_host`.
/// 3. Public non-admin submissions MUST pass server-authoritative official AI moderation
///    (`ai_review_passed == true`); passing automatically publishes directly to `published`,
///    while unapproved submissions fail closed with [`SubmissionGateError::AiModerationRequired`].
/// 4. Platform administrators (`is_admin == true`) may publish directly to `published`.
pub fn evaluate_submission_gate(
    input: &SubmissionGateInput,
) -> Result<SubmissionGateOutcome, SubmissionGateError> {
    if input.visibility == ContentVisibility::Private {
        return Ok(SubmissionGateOutcome {
            status: APP_STATUS_PUBLISHED,
            domain_verified: false,
            ai_advisory_only: false,
            requires_human_review: false,
            private_exempt: true,
            reason: "Private visibility submission published for owner-only access without public AI moderation"
                .to_string(),
        });
    }

    let mut domain_verified = false;

    if input.distribution_kind == AppDistributionKind::HostedUrl {
        let raw_host = input
            .canonical_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(SubmissionGateError::MissingCanonicalHost)?;
        let canonical_host = canonicalize_verifiable_domain(raw_host).map_err(|e| {
            SubmissionGateError::InvalidCanonicalHost {
                host: raw_host.to_string(),
                reason: e.to_string(),
            }
        })?;

        let host_matches = input
            .verified_domain_host
            .as_deref()
            .and_then(|v| canonicalize_verifiable_domain(v).ok())
            .is_some_and(|v| v.eq_ignore_ascii_case(&canonical_host));
        let has_verified_ts = input.domain_verified_at_ms.is_some_and(|ts| ts > 0);
        let is_expired = input
            .reverify_due_at_ms
            .is_some_and(|due| due > 0 && input.now_ms > due);

        if host_matches && has_verified_ts && !is_expired {
            domain_verified = true;
        } else if !input.is_admin {
            if host_matches && has_verified_ts && is_expired {
                return Err(SubmissionGateError::DomainVerificationExpired {
                    host: canonical_host,
                });
            }
            return Err(SubmissionGateError::DomainOwnershipUnverified {
                host: canonical_host,
            });
        }
    }

    if input.is_admin {
        return Ok(SubmissionGateOutcome {
            status: APP_STATUS_PUBLISHED,
            domain_verified,
            ai_advisory_only: false,
            requires_human_review: false,
            private_exempt: false,
            reason: "Administrator submission published directly to the Fabushi App Store"
                .to_string(),
        });
    }

    if !input.ai_review_passed {
        return Err(SubmissionGateError::AiModerationRequired);
    }

    let reason = match (input.distribution_kind, input.has_high_risk_capabilities) {
        (AppDistributionKind::HostedUrl, _) => {
            "Domain ownership verified and official Fabushi AI moderation passed; automatically published to the Fabushi App Store"
                .to_string()
        }
        (AppDistributionKind::FappBundle, true) => {
            "High-risk capabilities audited and approved by official Fabushi AI moderation; automatically published to the Fabushi App Store"
                .to_string()
        }
        (AppDistributionKind::FappBundle, false) => {
            "Official Fabushi AI moderation passed; automatically published to the Fabushi App Store"
                .to_string()
        }
    };

    Ok(SubmissionGateOutcome {
        status: APP_STATUS_PUBLISHED,
        domain_verified,
        ai_advisory_only: false,
        requires_human_review: false,
        private_exempt: false,
        reason,
    })
}

/// Sanitizes an account or bot handle, returning `None` for empty, dot-only (`"."`, `".."`),
/// control-char, or punctuation-only values that would render as malformed `@.` or `@`.
pub fn sanitize_publisher_username(raw: Option<&str>) -> Option<String> {
    let cleaned = raw?.trim().trim_start_matches('@').trim();
    if cleaned.is_empty()
        || cleaned == "."
        || cleaned == ".."
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
        || !cleaned.chars().any(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(cleaned.to_string())
}

fn sanitize_domain_display(raw: Option<&str>) -> Option<String> {
    let cleaned = raw?
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("")
        .trim_matches('.');
    if cleaned.is_empty()
        || cleaned.chars().any(|c| c.is_control() || c.is_whitespace())
        || !cleaned.chars().any(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(cleaned.to_ascii_lowercase())
}

/// Formats a canonical, non-empty publisher attribution label for App Store cards and headers.
/// Guaranteed NEVER to output `@.` or bare `@`.
pub fn format_publisher_label(
    username: Option<&str>,
    verified_domain: Option<&str>,
    fallback_host: Option<&str>,
) -> String {
    if let Some(handle) = sanitize_publisher_username(username) {
        return format!("@{handle}");
    }
    if let Some(domain) = sanitize_domain_display(verified_domain) {
        return domain;
    }
    if let Some(host) = sanitize_domain_display(fallback_host) {
        return host;
    }
    "Fabushi Community".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_fsm_enforces_valid_transitions_and_terminal_revoked() {
        assert!(can_transition_app_status(
            APP_STATUS_DRAFT,
            APP_STATUS_PENDING_DOMAIN_VERIFICATION
        ));
        assert!(can_transition_app_status(
            APP_STATUS_PENDING_DOMAIN_VERIFICATION,
            APP_STATUS_PUBLISHED
        ));
        assert!(can_transition_app_status(
            APP_STATUS_REJECTED,
            APP_STATUS_PUBLISHED
        ));
        assert!(can_transition_app_status(
            APP_STATUS_PENDING_ADMIN_REVIEW,
            APP_STATUS_PUBLISHED
        ));
        assert!(can_transition_app_status(
            APP_STATUS_PUBLISHED,
            APP_STATUS_SUSPENDED
        ));
        assert!(can_transition_app_status(
            APP_STATUS_SUSPENDED,
            APP_STATUS_PUBLISHED
        ));
        assert!(can_transition_app_status(
            APP_STATUS_PUBLISHED,
            APP_STATUS_REVOKED
        ));

        // Revoked is permanently terminal.
        for next in [
            APP_STATUS_DRAFT,
            APP_STATUS_PENDING_ADMIN_REVIEW,
            APP_STATUS_PUBLISHED,
            APP_STATUS_SUSPENDED,
            APP_STATUS_UNPUBLISHED,
            APP_STATUS_REVOKED,
        ] {
            assert!(!can_transition_app_status(APP_STATUS_REVOKED, next));
        }
        assert!(!can_transition_app_status("unknown_state", APP_STATUS_PUBLISHED));
    }

    #[test]
    fn submission_gate_enforces_domain_verify_ai_approval_and_private_bypass() {
        let now = 1_700_000_000_000i64;

        // 1. Private visibility bypasses domain verification and AI review completely.
        let private_hosted = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::HostedUrl,
            visibility: ContentVisibility::Private,
            is_admin: false,
            canonical_host: Some("sarvakosa.com".to_string()),
            verified_domain_host: None,
            domain_verified_at_ms: None,
            reverify_due_at_ms: None,
            now_ms: now,
            ai_review_passed: false,
            has_high_risk_capabilities: false,
        })
        .expect("private visibility bypasses public gates");
        assert_eq!(private_hosted.status, APP_STATUS_PUBLISHED);
        assert!(private_hosted.private_exempt);
        assert!(!private_hosted.requires_human_review);
        assert!(!private_hosted.ai_advisory_only);

        // 2. Public non-admin hostedUrl without verification MUST fail closed.
        let unverified = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::HostedUrl,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: Some("sarvakosa.com".to_string()),
            verified_domain_host: None,
            domain_verified_at_ms: None,
            reverify_due_at_ms: None,
            now_ms: now,
            ai_review_passed: true,
            has_high_risk_capabilities: false,
        });
        assert!(matches!(
            unverified,
            Err(SubmissionGateError::DomainOwnershipUnverified { ref host }) if host == "sarvakosa.com"
        ));

        // 3. Expired verification fails closed for public non-admin.
        let expired = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::HostedUrl,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: Some("sarvakosa.com".to_string()),
            verified_domain_host: Some("sarvakosa.com".to_string()),
            domain_verified_at_ms: Some(now - 10_000),
            reverify_due_at_ms: Some(now - 1),
            now_ms: now,
            ai_review_passed: true,
            has_high_risk_capabilities: false,
        });
        assert!(matches!(
            expired,
            Err(SubmissionGateError::DomainVerificationExpired { ref host }) if host == "sarvakosa.com"
        ));

        // 4. Verified public hostedUrl with AI approval auto-publishes (zero human review!).
        let verified_community = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::HostedUrl,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: Some("sarvakosa.com".to_string()),
            verified_domain_host: Some("sarvakosa.com".to_string()),
            domain_verified_at_ms: Some(now - 1000),
            reverify_due_at_ms: Some(now + 86_400_000),
            now_ms: now,
            ai_review_passed: true,
            has_high_risk_capabilities: false,
        })
        .expect("verified + AI-approved non-admin submission auto-publishes");
        assert_eq!(verified_community.status, APP_STATUS_PUBLISHED);
        assert!(verified_community.domain_verified);
        assert!(!verified_community.ai_advisory_only);
        assert!(!verified_community.requires_human_review);
        assert!(!verified_community.private_exempt);

        // 5. Public community .fapp bundle without AI approval fails closed (never queues for human review).
        let unreviewed_fapp = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::FappBundle,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: None,
            verified_domain_host: None,
            domain_verified_at_ms: None,
            reverify_due_at_ms: None,
            now_ms: now,
            ai_review_passed: false,
            has_high_risk_capabilities: false,
        });
        assert_eq!(unreviewed_fapp, Err(SubmissionGateError::AiModerationRequired));

        // 6. Public community .fapp bundle with AI approval auto-publishes directly.
        let community_fapp = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::FappBundle,
            visibility: ContentVisibility::Public,
            is_admin: false,
            canonical_host: None,
            verified_domain_host: None,
            domain_verified_at_ms: None,
            reverify_due_at_ms: None,
            now_ms: now,
            ai_review_passed: true,
            has_high_risk_capabilities: true,
        })
        .expect("AI-approved community fapp auto-publishes");
        assert_eq!(community_fapp.status, APP_STATUS_PUBLISHED);
        assert!(!community_fapp.requires_human_review);
        assert!(!community_fapp.ai_advisory_only);

        // 7. Platform admin may publish directly.
        let admin_pub = evaluate_submission_gate(&SubmissionGateInput {
            distribution_kind: AppDistributionKind::HostedUrl,
            visibility: ContentVisibility::Public,
            is_admin: true,
            canonical_host: Some("sarvakosa.com".to_string()),
            verified_domain_host: Some("sarvakosa.com".to_string()),
            domain_verified_at_ms: Some(now),
            reverify_due_at_ms: Some(now + 86_400_000),
            now_ms: now,
            ai_review_passed: true,
            has_high_risk_capabilities: false,
        })
        .expect("admin publish");
        assert_eq!(admin_pub.status, APP_STATUS_PUBLISHED);
        assert!(admin_pub.domain_verified);
        assert!(!admin_pub.requires_human_review);
    }

    #[test]
    fn publisher_label_never_renders_malformed_at_dot() {
        assert_eq!(
            format_publisher_label(Some("@fabushi_bot"), None, None),
            "@fabushi_bot"
        );
        assert_eq!(
            format_publisher_label(Some("."), Some("sarvakosa.com"), None),
            "sarvakosa.com"
        );
        assert_eq!(
            format_publisher_label(Some(""), None, Some("https://sarvakosa.com/path")),
            "sarvakosa.com"
        );
        assert_eq!(
            format_publisher_label(Some("@."), Some(""), Some("..")),
            "Fabushi Community"
        );
        for bad in ["", ".", "..", "@", "@.", "   ", "---"] {
            let label = format_publisher_label(Some(bad), None, None);
            assert_ne!(label, "@.");
            assert_ne!(label, "@");
            assert!(!label.is_empty());
        }
    }

    #[test]
    fn reason_codes_and_moderator_actions_roundtrip() {
        assert_eq!(
            ReviewReasonCode::parse("domain_unverified"),
            Some(ReviewReasonCode::DomainUnverified)
        );
        assert_eq!(
            ReviewReasonCode::DomainUnverified.label("zh-CN"),
            "域名所有权未验证"
        );
        assert_eq!(
            ReviewReasonCode::DomainUnverified.label("en"),
            "Domain ownership not verified"
        );
        assert_eq!(
            ModeratorDecisionAction::parse("request_changes")
                .unwrap()
                .target_status(),
            APP_STATUS_CHANGES_REQUESTED
        );
        assert!(!ModeratorDecisionAction::Approve.requires_reason());
        assert!(ModeratorDecisionAction::Reject.requires_reason());
    }
}

