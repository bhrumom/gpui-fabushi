//! Canonical Wire Contracts for Fabushi Dual-Track App Store Submissions,
//! Deterministic Stage-1 Preflight Reports, and Local User-Quota Official AI Review Attestations.
//!
//! All types use `#[serde(rename_all = "camelCase")]` and align 1:1 with
//! `fabushi_harness::apps::{preflight, reviewer, submission}` and `/api/v1/fabushi/apps/*`.

use serde::{Deserialize, Serialize};

use crate::miniapp_package_contracts::{
    AppDistributionKind, AppSourceTrack, AppTrustTier, FabushiAppManifestV1,
};
use crate::moderation_contracts::ContentVisibility;

// ---------------------------------------------------------------------------
// Stage-1 Deterministic Preflight Wire DTOs
// ---------------------------------------------------------------------------

/// Severity level for a Stage-1 deterministic preflight finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreflightFindingSeverityDto {
    Blocker,
    Warning,
    Info,
}

impl PreflightFindingSeverityDto {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// Individual static analysis or manifest check finding produced by Stage-1 preflight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightFindingDto {
    pub code: String,
    pub severity: PreflightFindingSeverityDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

/// Deterministic Stage-1 preflight report exchanged between Client/CLI and Server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReportDto {
    pub passed: bool,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    pub content_sha256: String,
    pub report_hash: String,
    #[serde(default)]
    pub blockers: Vec<PreflightFindingDto>,
    #[serde(default)]
    pub warnings: Vec<PreflightFindingDto>,
    #[serde(default)]
    pub inspected_files: Vec<String>,
    #[serde(default)]
    pub estimated_input_tokens: u32,
    #[serde(default)]
    pub estimated_output_tokens: u32,
    #[serde(default)]
    pub summary: String,
}

// ---------------------------------------------------------------------------
// Stage-2 Local Official AI Review & Signed Attestation Wire DTOs
// ---------------------------------------------------------------------------

/// Decision rendered by the Official AI Reviewer Bot after deterministic guardrail checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewDecisionDto {
    Approve,
    #[serde(alias = "changes_requested")]
    ChangesRequested,
    Reject,
}

impl ReviewDecisionDto {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::ChangesRequested => "changesRequested",
            Self::Reject => "reject",
        }
    }
}

/// Six-dimension 0..=100 scores evaluated by the Official AI Reviewer rubric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDimensionScoresDto {
    pub security_malware: u8,
    pub privacy_permissions: u8,
    pub content_legal_safety: u8,
    pub functionality_renderability: u8,
    pub metadata_store_quality: u8,
    pub url_web_safety: u8,
}

/// Structured blocking issue or warning raised during Stage-2 AI review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReviewIssueDto {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub dimension: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

/// Full structured verdict produced by the isolated Official AI Reviewer turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewVerdictDto {
    pub decision: ReviewDecisionDto,
    pub rubric_version: String,
    pub content_sha256: String,
    pub dimensions: ReviewDimensionScoresDto,
    pub overall_score: u8,
    #[serde(default)]
    pub blocking_issues: Vec<ReviewIssueDto>,
    #[serde(default)]
    pub warnings: Vec<ReviewIssueDto>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub fix_hints: Vec<String>,
}

/// Token usage recorded for the user-quota local AI review turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTokenUsageDto {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

/// Ed25519-signed attestation proving a submission passed the pinned local official AI review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAiReviewAttestationDto {
    pub rubric_version: String,
    pub rubric_prompt_sha256: String,
    pub content_sha256: String,
    pub provider_name: String,
    pub model_id: String,
    #[serde(default)]
    pub token_usage: ReviewTokenUsageDto,
    pub stage1_report_hash: String,
    pub verdict: ReviewVerdictDto,
    pub reviewed_at: String,
    pub client_version: String,
    pub publisher_public_key_hex: String,
    pub attestation_signature_hex: String,
}

// ---------------------------------------------------------------------------
// Store Submission, Management & Abuse Governance HTTP DTOs
// ---------------------------------------------------------------------------

/// Compact diff summary attached to upgrade submissions for diff-aware Official AI Review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeDiffSummaryDto {
    pub previous_version: String,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub added_files: Vec<String>,
    #[serde(default)]
    pub removed_files: Vec<String>,
    #[serde(default)]
    pub added_capabilities: Vec<String>,
    #[serde(default)]
    pub added_hosts: Vec<String>,
    #[serde(default)]
    pub lines_added: u32,
    #[serde(default)]
    pub lines_removed: u32,
}

/// Request body for `POST /api/v1/fabushi/apps/submissions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitStoreAppRequest {
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    pub manifest: FabushiAppManifestV1,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fapp_package_base64: Option<String>,
    pub preflight_report: PreflightReportDto,
    pub review_attestation: LocalAiReviewAttestationDto,
    #[serde(default)]
    pub source_track: AppSourceTrack,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_rev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade_diff_summary: Option<UpgradeDiffSummaryDto>,
    #[serde(default)]
    pub visibility: ContentVisibility,
}

/// Response body for `POST /api/v1/fabushi/apps/submissions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitStoreAppResponse {
    pub app_id: String,
    pub slug: String,
    pub version: String,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    pub status: String,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    pub content_sha256: String,
    pub review_score: u8,
    pub rubric_version: String,
    pub deep_link: String,
    pub audit_id: String,
    pub published_at: String,
    #[serde(default)]
    pub message: String,
}

/// Single publisher submission entry returned by `GET /api/v1/fabushi/apps/submissions/mine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MyAppSubmissionItemDto {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rubric_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_summary: Option<String>,
    #[serde(default)]
    pub install_count: u64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_stable_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_beta_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_rev_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub allow_remix: bool,
    #[serde(default)]
    pub versions: Vec<String>,
    #[serde(default)]
    pub domain_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verification_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_reason_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_by_user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_summary: Option<String>,
    #[serde(default)]
    pub visibility: ContentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation_summary: Option<String>,
}

/// Response body for `GET /api/v1/fabushi/apps/submissions/mine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MyAppSubmissionsResponse {
    #[serde(default)]
    pub items: Vec<MyAppSubmissionItemDto>,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/unpublish` (and optional status changes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ManageSubmissionStatusRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/{unpublish,republish}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManageSubmissionStatusResponse {
    pub app_id: String,
    pub status: String,
    #[serde(default)]
    pub message: String,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportAppRequest {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportAppResponse {
    pub app_id: String,
    pub reported: bool,
    pub quarantined: bool,
    pub report_count: u32,
    #[serde(default)]
    pub message: String,
}

/// Request body for `POST /api/v1/fabushi/apps/domain-challenges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreateDomainChallengeRequest {
    #[serde(alias = "host", alias = "url", alias = "domain", alias = "host_or_url")]
    pub host_or_url: String,
}

/// Placement instructions returned for each supported cryptographic domain proof method.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DomainChallengeProofInstructionsDto {
    pub well_known_txt_url: String,
    pub well_known_json_url: String,
    pub dns_txt_host: String,
    pub dns_txt_apex_host: String,
    pub html_meta_tag: String,
}

/// Active or completed domain-ownership verification challenge returned by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DomainChallengeDto {
    pub challenge_id: String,
    pub normalized_host: String,
    pub token: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverify_due_at: Option<String>,
    pub instructions: DomainChallengeProofInstructionsDto,
}

/// Request body for `POST /api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDomainChallengeRequest {
    pub method: String,
}

/// Response body for `POST /api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VerifyDomainChallengeResponse {
    pub verified: bool,
    pub challenge_id: String,
    pub normalized_host: String,
    pub method: String,
    pub verified_at: String,
    pub reverify_due_at: String,
    #[serde(default)]
    pub resolved_ips: Vec<String>,
    pub probe_target: String,
    #[serde(default)]
    pub message: String,
}

/// Active verified domain record owned by a publisher account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedDomainDto {
    pub normalized_host: String,
    pub owner_user_id: i64,
    pub challenge_id: String,
    pub method: String,
    pub status: String,
    pub verified_at: String,
    pub reverify_due_at: String,
}

/// Response body for `GET /api/v1/fabushi/apps/domains/mine`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MyVerifiedDomainsResponse {
    #[serde(default)]
    pub domains: Vec<VerifiedDomainDto>,
}

/// Single submission item presented in the moderator review queue (`GET /api/v1/fabushi/apps/admin/review-queue`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AdminReviewQueueItemDto {
    pub app_id: String,
    pub slug: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    #[serde(default)]
    pub trust_tier: AppTrustTier,
    pub status: String,
    pub publisher_user_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_origin: Option<String>,
    #[serde(default)]
    pub domain_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verification_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_verified_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_snapshot_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_score: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_advisory_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_reason_codes: Vec<String>,
    #[serde(default)]
    pub report_count: u32,
    pub submitted_at: String,
    pub updated_at: String,
}

/// Response body for `GET /api/v1/fabushi/apps/admin/review-queue`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AdminReviewQueueResponse {
    #[serde(default)]
    pub items: Vec<AdminReviewQueueItemDto>,
    #[serde(default)]
    pub total: usize,
}

/// Request body for `POST /api/v1/fabushi/apps/admin/{app_id}/decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AdminReviewDecisionRequest {
    pub decision: String,
    #[serde(default, alias = "reason_codes")]
    pub reason_codes: Vec<String>,
    #[serde(default, alias = "note", skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/admin/{app_id}/decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AdminReviewDecisionResponse {
    pub app_id: String,
    pub version: String,
    pub previous_status: String,
    pub status: String,
    pub reviewed_by_user_id: i64,
    pub reviewed_at: String,
    pub audit_id: String,
    #[serde(default)]
    pub message: String,
}

/// Request body for `POST /api/v1/fabushi/apps/{app_id}/ownership-dispute` filed by a verified domain owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DomainOwnershipDisputeRequest {
    #[serde(alias = "challenge_id")]
    pub challenge_id: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Response body for `POST /api/v1/fabushi/apps/{app_id}/ownership-dispute`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DomainOwnershipDisputeResponse {
    pub dispute_id: String,
    pub app_id: String,
    pub normalized_host: String,
    pub app_status: String,
    pub frozen: bool,
    #[serde(default)]
    pub message: String,
}

/// Immutable append-only moderation & verification audit log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModerationAuditEntryDto {
    pub audit_id: String,
    pub app_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub actor_user_id: i64,
    pub actor_role: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reason_codes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details_json: Option<String>,
    pub created_at: String,
}

/// Response body for `GET /api/v1/fabushi/apps/{app_id}/audit-log`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppAuditLogResponse {
    pub app_id: String,
    #[serde(default)]
    pub entries: Vec<ModerationAuditEntryDto>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::miniapp_package_contracts::{
        HostedWebAppSpec, HostedWebBridgeMode, HostedWebEmbeddability, HostedWebOwnershipMode,
    };

    #[test]
    fn submission_and_attestation_wire_dtos_roundtrip_camel_case() {
        let preflight = PreflightReportDto {
            passed: true,
            distribution_kind: AppDistributionKind::HostedUrl,
            content_sha256: "a".repeat(64),
            report_hash: "b".repeat(64),
            blockers: Vec::new(),
            warnings: vec![PreflightFindingDto {
                code: "X_FRAME_SAMEORIGIN".to_string(),
                severity: PreflightFindingSeverityDto::Warning,
                path: Some("hostedWeb.embeddability".to_string()),
                message: "Site sets X-Frame-Options: SAMEORIGIN; native WebView preferred."
                    .to_string(),
                fix_hint: None,
            }],
            inspected_files: vec!["https://sarvakosa.com/".to_string()],
            estimated_input_tokens: 1800,
            estimated_output_tokens: 450,
            summary: "Preflight passed with 0 blockers and 1 warning.".to_string(),
        };

        let verdict = ReviewVerdictDto {
            decision: ReviewDecisionDto::Approve,
            rubric_version: "fabushi.review.v1".to_string(),
            content_sha256: "a".repeat(64),
            dimensions: ReviewDimensionScoresDto {
                security_malware: 95,
                privacy_permissions: 100,
                content_legal_safety: 94,
                functionality_renderability: 90,
                metadata_store_quality: 88,
                url_web_safety: 96,
            },
            overall_score: 94,
            blocking_issues: Vec::new(),
            warnings: vec![ReviewIssueDto {
                code: "EMBED_HEADER".to_string(),
                dimension: "urlWebSafety".to_string(),
                severity: "warning".to_string(),
                path: None,
                message: "Native WebView recommended for SAMEORIGIN.".to_string(),
                fix_hint: None,
            }],
            summary: "Safe public HTTPS reference site with zero bridge injection.".to_string(),
            fix_hints: Vec::new(),
        };

        let attestation = LocalAiReviewAttestationDto {
            rubric_version: "fabushi.review.v1".to_string(),
            rubric_prompt_sha256: "c".repeat(64),
            content_sha256: "a".repeat(64),
            provider_name: "anthropic".to_string(),
            model_id: "claude-sonnet-4".to_string(),
            token_usage: ReviewTokenUsageDto {
                input_tokens: 1750,
                output_tokens: 390,
                total_tokens: 2140,
            },
            stage1_report_hash: "b".repeat(64),
            verdict,
            reviewed_at: "2026-12-06T18:10:00Z".to_string(),
            client_version: "2.8.0".to_string(),
            publisher_public_key_hex: "d".repeat(64),
            attestation_signature_hex: "e".repeat(128),
        };

        let req = SubmitStoreAppRequest {
            distribution_kind: AppDistributionKind::HostedUrl,
            manifest: FabushiAppManifestV1 {
                id: "web.thirdparty.com.sarvakosa".to_string(),
                slug: "sarvakosa-com".to_string(),
                name: "Sarvakosa".to_string(),
                version: "1.0.0".to_string(),
                description: "Reference Buddhist dictionary".to_string(),
                distribution_kind: AppDistributionKind::HostedUrl,
                hosted_web: Some(HostedWebAppSpec {
                    launch_url: "https://sarvakosa.com/".to_string(),
                    canonical_origin: "https://sarvakosa.com".to_string(),
                    allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
                    ownership_mode: HostedWebOwnershipMode::ThirdPartyDirectory,
                    attribution_text: "Third-party website hosted at sarvakosa.com".to_string(),
                    icon_url: Some("https://sarvakosa.com/icon.png".to_string()),
                    cover_image_url: None,
                    theme_color: Some("#111827".to_string()),
                    pwa_manifest_url: None,
                    embeddability: HostedWebEmbeddability::default(),
                    bridge_injection: HostedWebBridgeMode::None,
                }),
                ..FabushiAppManifestV1::default()
            },
            fapp_package_base64: None,
            preflight_report: preflight,
            review_attestation: attestation,
            source_track: AppSourceTrack::ThirdPartyUrl,
            source_rev_id: Some("rev_01j8z".to_string()),
            channel: Some("beta".to_string()),
            upgrade_diff_summary: Some(UpgradeDiffSummaryDto {
                previous_version: "0.9.0".to_string(),
                changed_files: vec!["manifest.json".to_string()],
                added_files: vec!["web/new.js".to_string()],
                removed_files: Vec::new(),
                added_capabilities: vec!["ui.haptics".to_string()],
                added_hosts: Vec::new(),
                lines_added: 18,
                lines_removed: 4,
            }),
            visibility: ContentVisibility::Public,
        };

        let wire = serde_json::to_value(&req).expect("serialize submit req");
        assert_eq!(wire["distributionKind"], "hostedUrl");
        assert_eq!(wire["sourceTrack"], "thirdPartyUrl");
        assert_eq!(wire["sourceRevId"], "rev_01j8z");
        assert_eq!(wire["channel"], "beta");
        assert_eq!(wire["upgradeDiffSummary"]["previousVersion"], "0.9.0");
        assert_eq!(wire["upgradeDiffSummary"]["linesAdded"], 18);
        assert!(wire.get("fappPackageBase64").is_none());
        assert_eq!(wire["preflightReport"]["passed"], true);
        assert_eq!(wire["preflightReport"]["warnings"][0]["severity"], "warning");
        assert_eq!(wire["preflightReport"]["inspectedFiles"][0], "https://sarvakosa.com/");
        assert_eq!(wire["reviewAttestation"]["verdict"]["decision"], "approve");
        assert_eq!(
            wire["reviewAttestation"]["verdict"]["dimensions"]["securityMalware"],
            95
        );
        assert_eq!(wire["reviewAttestation"]["tokenUsage"]["totalTokens"], 2140);

        let decoded: SubmitStoreAppRequest =
            serde_json::from_value(wire.clone()).expect("deserialize submit req");
        assert_eq!(decoded, req);

        // Legacy SubmitStoreAppRequest JSON lacking additive repo/channel fields still deserializes.
        let mut legacy_wire = wire;
        let obj = legacy_wire.as_object_mut().expect("object");
        obj.remove("sourceRevId");
        obj.remove("channel");
        obj.remove("upgradeDiffSummary");
        let decoded_legacy: SubmitStoreAppRequest =
            serde_json::from_value(legacy_wire).expect("legacy submit req");
        assert!(decoded_legacy.source_rev_id.is_none());
        assert!(decoded_legacy.channel.is_none());
        assert!(decoded_legacy.upgrade_diff_summary.is_none());

        // Snake-case alias tolerance on ReviewDecisionDto::ChangesRequested.
        let alias_dec: ReviewDecisionDto =
            serde_json::from_str("\"changes_requested\"").expect("alias");
        assert_eq!(alias_dec, ReviewDecisionDto::ChangesRequested);
        assert_eq!(
            serde_json::to_string(&ReviewDecisionDto::ChangesRequested).unwrap(),
            "\"changesRequested\""
        );
    }

    #[test]
    fn submission_management_and_report_dtos_roundtrip() {
        let submit_resp = SubmitStoreAppResponse {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa-com".to_string(),
            version: "1.0.0".to_string(),
            distribution_kind: AppDistributionKind::HostedUrl,
            status: "published".to_string(),
            trust_tier: AppTrustTier::Community,
            content_sha256: "a".repeat(64),
            review_score: 94,
            rubric_version: "fabushi.review.v1".to_string(),
            deep_link: "fabushi://apps/sarvakosa-com".to_string(),
            audit_id: "audit-1".to_string(),
            published_at: "2026-12-06T18:12:00Z".to_string(),
            message: "Published to Fabushi App Store".to_string(),
        };
        let encoded = serde_json::to_string(&submit_resp).unwrap();
        assert!(encoded.contains("\"deepLink\":\"fabushi://apps/sarvakosa-com\""));
        assert_eq!(
            serde_json::from_str::<SubmitStoreAppResponse>(&encoded).unwrap(),
            submit_resp
        );

        let mine = MyAppSubmissionsResponse {
            items: vec![MyAppSubmissionItemDto {
                app_id: "web.thirdparty.com.sarvakosa".to_string(),
                slug: "sarvakosa-com".to_string(),
                name: "Sarvakosa".to_string(),
                description: "Dictionary".to_string(),
                version: "1.0.0".to_string(),
                category: "reference".to_string(),
                distribution_kind: AppDistributionKind::HostedUrl,
                trust_tier: AppTrustTier::Community,
                status: "published".to_string(),
                launch_url: Some("https://sarvakosa.com/".to_string()),
                icon_url: None,
                review_score: Some(94),
                rubric_version: Some("fabushi.review.v1".to_string()),
                review_summary: Some("Passed".to_string()),
                install_count: 12,
                created_at: "2026-12-06T18:12:00Z".to_string(),
                updated_at: "2026-12-06T18:12:00Z".to_string(),
                active_stable_version: Some("1.0.0".to_string()),
                active_beta_version: Some("1.1.0".to_string()),
                head_rev_id: Some("rev_01j8z".to_string()),
                repository_url: Some("https://github.com/fabushi-labs/sarvakosa".to_string()),
                allow_remix: true,
                versions: vec!["1.0.0".to_string(), "1.1.0".to_string()],
                ..MyAppSubmissionItemDto::default()
            }],
        };
        let mine_json = serde_json::to_string(&mine).unwrap();
        assert!(mine_json.contains("\"activeStableVersion\":\"1.0.0\""));
        assert!(mine_json.contains("\"activeBetaVersion\":\"1.1.0\""));
        assert!(mine_json.contains("\"headRevId\":\"rev_01j8z\""));
        assert!(mine_json.contains("\"allowRemix\":true"));
        assert_eq!(
            serde_json::from_str::<MyAppSubmissionsResponse>(&mine_json).unwrap(),
            mine
        );

        // Legacy MyAppSubmissionItemDto without additive fields deserializes cleanly.
        let legacy_mine_json = r#"{
            "appId": "web.thirdparty.com.sarvakosa",
            "slug": "sarvakosa-com",
            "name": "Sarvakosa",
            "version": "1.0.0",
            "status": "published",
            "createdAt": "2026-12-06T18:12:00Z",
            "updatedAt": "2026-12-06T18:12:00Z"
        }"#;
        let legacy_mine: MyAppSubmissionItemDto =
            serde_json::from_str(legacy_mine_json).expect("legacy submission item");
        assert!(legacy_mine.active_stable_version.is_none());
        assert!(legacy_mine.active_beta_version.is_none());
        assert!(legacy_mine.head_rev_id.is_none());
        assert!(legacy_mine.repository_url.is_none());
        assert!(!legacy_mine.allow_remix);
        assert!(legacy_mine.versions.is_empty());
        assert!(!legacy_mine.domain_verified);
        assert!(legacy_mine.verified_domain.is_none());
        assert!(legacy_mine.review_reason_codes.is_empty());

        let manage_req = ManageSubmissionStatusRequest {
            reason: Some("Maintainer pause".to_string()),
        };
        assert_eq!(
            serde_json::from_str::<ManageSubmissionStatusRequest>(
                &serde_json::to_string(&manage_req).unwrap()
            )
            .unwrap(),
            manage_req
        );

        let manage_resp = ManageSubmissionStatusResponse {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            status: "unpublished".to_string(),
            message: "Unpublished".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<ManageSubmissionStatusResponse>(
                &serde_json::to_string(&manage_resp).unwrap()
            )
            .unwrap(),
            manage_resp
        );

        let report_req = ReportAppRequest {
            reason: "phishing".to_string(),
            detail: Some("Suspicious redirect".to_string()),
        };
        assert_eq!(
            serde_json::from_str::<ReportAppRequest>(&serde_json::to_string(&report_req).unwrap())
                .unwrap(),
            report_req
        );

        let report_resp = ReportAppResponse {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            reported: true,
            quarantined: false,
            report_count: 1,
            message: "Report recorded".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<ReportAppResponse>(
                &serde_json::to_string(&report_resp).unwrap()
            )
            .unwrap(),
            report_resp
        );
    }

    #[test]
    fn domain_verification_and_admin_moderation_dtos_roundtrip() {
        let create_req: CreateDomainChallengeRequest =
            serde_json::from_str(r#"{"url":"https://sarvakosa.com/"}"#).expect("alias parse");
        assert_eq!(create_req.host_or_url, "https://sarvakosa.com/");

        let chg = DomainChallengeDto {
            challenge_id: "chg_0123456789abcdef0123456789abcdef".to_string(),
            normalized_host: "sarvakosa.com".to_string(),
            token: "fabushi-site-verification=v1.chg_0123.mac".to_string(),
            status: "pending".to_string(),
            method: None,
            expires_at: "2026-12-12T07:00:00Z".to_string(),
            verified_at: None,
            reverify_due_at: None,
            instructions: DomainChallengeProofInstructionsDto {
                well_known_txt_url:
                    "https://sarvakosa.com/.well-known/fabushi-site-verification.txt".to_string(),
                well_known_json_url:
                    "https://sarvakosa.com/.well-known/fabushi-site-verification.json".to_string(),
                dns_txt_host: "_fabushi-verify.sarvakosa.com".to_string(),
                dns_txt_apex_host: "sarvakosa.com".to_string(),
                html_meta_tag:
                    "<meta name=\"fabushi-site-verification\" content=\"fabushi-site-verification=v1.chg_0123.mac\">"
                        .to_string(),
            },
        };
        assert_eq!(
            serde_json::from_str::<DomainChallengeDto>(&serde_json::to_string(&chg).unwrap())
                .unwrap(),
            chg
        );

        let verify_req = VerifyDomainChallengeRequest {
            method: "well_known_file".to_string(),
        };
        let verify_resp = VerifyDomainChallengeResponse {
            verified: true,
            challenge_id: chg.challenge_id.clone(),
            normalized_host: "sarvakosa.com".to_string(),
            method: verify_req.method.clone(),
            verified_at: "2026-12-09T07:05:00Z".to_string(),
            reverify_due_at: "2027-03-09T07:05:00Z".to_string(),
            resolved_ips: vec!["93.184.216.34".to_string()],
            probe_target: chg.instructions.well_known_txt_url.clone(),
            message: "Domain verified".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<VerifyDomainChallengeResponse>(
                &serde_json::to_string(&verify_resp).unwrap()
            )
            .unwrap(),
            verify_resp
        );

        let domains = MyVerifiedDomainsResponse {
            domains: vec![VerifiedDomainDto {
                normalized_host: "sarvakosa.com".to_string(),
                owner_user_id: 42,
                challenge_id: chg.challenge_id.clone(),
                method: "well_known_file".to_string(),
                status: "active".to_string(),
                verified_at: "2026-12-09T07:05:00Z".to_string(),
                reverify_due_at: "2027-03-09T07:05:00Z".to_string(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<MyVerifiedDomainsResponse>(
                &serde_json::to_string(&domains).unwrap()
            )
            .unwrap(),
            domains
        );

        let queue = AdminReviewQueueResponse {
            items: vec![AdminReviewQueueItemDto {
                app_id: "web.thirdparty.com.sarvakosa".to_string(),
                slug: "sarvakosa-com".to_string(),
                name: "Sarvakosa".to_string(),
                version: "1.0.0".to_string(),
                status: "pending_admin_review".to_string(),
                publisher_user_id: 42,
                publisher_username: Some("dharma_dev".to_string()),
                domain_verified: true,
                verified_domain: Some("sarvakosa.com".to_string()),
                ai_advisory_score: Some(92),
                ai_advisory_verdict: Some("approve".to_string()),
                submitted_at: "2026-12-09T07:10:00Z".to_string(),
                updated_at: "2026-12-09T07:10:00Z".to_string(),
                ..AdminReviewQueueItemDto::default()
            }],
            total: 1,
        };
        assert_eq!(
            serde_json::from_str::<AdminReviewQueueResponse>(
                &serde_json::to_string(&queue).unwrap()
            )
            .unwrap(),
            queue
        );

        let decision_req: AdminReviewDecisionRequest = serde_json::from_str(
            r#"{"decision":"request_changes","reasonCodes":["metadata_incomplete"],"note":"Add privacy URL"}"#,
        )
        .expect("decision req");
        assert_eq!(decision_req.decision, "request_changes");
        assert_eq!(decision_req.notes.as_deref(), Some("Add privacy URL"));

        let decision_resp = AdminReviewDecisionResponse {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            version: "1.0.0".to_string(),
            previous_status: "pending_admin_review".to_string(),
            status: "changes_requested".to_string(),
            reviewed_by_user_id: 1,
            reviewed_at: "2026-12-09T07:20:00Z".to_string(),
            audit_id: "aud_1".to_string(),
            message: "Changes requested".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<AdminReviewDecisionResponse>(
                &serde_json::to_string(&decision_resp).unwrap()
            )
            .unwrap(),
            decision_resp
        );

        let dispute = DomainOwnershipDisputeResponse {
            dispute_id: "disp_1".to_string(),
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            normalized_host: "sarvakosa.com".to_string(),
            app_status: "suspended".to_string(),
            frozen: true,
            message: "Frozen pending arbitration".to_string(),
        };
        assert_eq!(
            serde_json::from_str::<DomainOwnershipDisputeResponse>(
                &serde_json::to_string(&dispute).unwrap()
            )
            .unwrap(),
            dispute
        );

        let audit = AppAuditLogResponse {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            entries: vec![ModerationAuditEntryDto {
                audit_id: "aud_1".to_string(),
                app_id: "web.thirdparty.com.sarvakosa".to_string(),
                version: Some("1.0.0".to_string()),
                actor_user_id: 1,
                actor_role: "admin".to_string(),
                action: "request_changes".to_string(),
                from_status: Some("pending_admin_review".to_string()),
                to_status: Some("changes_requested".to_string()),
                reason_codes: vec!["metadata_incomplete".to_string()],
                notes: Some("Add privacy URL".to_string()),
                details_json: None,
                created_at: "2026-12-09T07:20:00Z".to_string(),
            }],
        };
        assert_eq!(
            serde_json::from_str::<AppAuditLogResponse>(&serde_json::to_string(&audit).unwrap())
                .unwrap(),
            audit
        );
    }
}
