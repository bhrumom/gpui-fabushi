//! Unified Single-Kernel Fabushi AI Moderation Engine (`fabushi_harness::moderation`).
//!
//! Governs all 10 publishable public content domains with zero human review queue:
//! - Instant `PrivateExempt` shortcut for `ContentVisibility::Private` (0 AI calls, 0 quota)
//! - Strict official Go-subscription model enforcement (`fabushi_subscription::moderation_models`)
//! - Deterministic Stage-1 preflight (BiDi/SSRF/secret/malware/injection screening + SHA-256)
//! - Domain-specialized AI reviewer rubrics + dual 128-bit CSPRNG nonce fencing
//! - 1-shot strict JSON format repair retry + fail-closed Rust post-guardrails
//! - Abuse-resistant community reporting rules + bilingual `@FabushiReviewBot` notifications.

pub mod guardrails;
pub mod report_policy;
pub mod rubrics_apps_commerce;
pub mod rubrics_core;
pub mod rubrics_media;
mod stage1_scan;
mod verdict_parse;

#[cfg(test)]
mod tests;

use std::fmt;

use async_trait::async_trait;
use fabushi_subscription::moderation_models::{
    ModerationDomainKind, designated_moderation_models_for_domain,
    validate_moderation_model_strict,
};
use gpui_telegram_proto::{
    ContentVisibility, ModerationContentDomain, ModerationOutcomeStatus, ModerationVerdictDto,
    ReportReasonCategory,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use guardrails::{
    Stage1Finding, Stage1PreflightReport, compute_submission_content_sha256,
    enforce_post_guardrails, is_safe_moderation_url, run_stage1_preflight,
    stage1_finding_to_violation,
};
pub use report_policy::{
    DEFAULT_REPORT_COOLDOWN_SECS, DEFAULT_REPORT_DAILY_LIMIT, MAX_REPORT_EVIDENCE_URLS,
    MAX_REPORT_REASON_DETAIL_CHARS, ModerationNotificationMessage, ReportEligibilityInput,
    ReportGuardError, build_publish_rejected_notification,
    build_report_dismissed_reporter_notification, build_report_takedown_author_notification,
    build_report_takedown_reporter_notification, check_report_eligibility,
};
pub use rubrics_core::{
    DomainModerationThresholds, DomainRubricSpec, FencedModerationPrompt,
    MODERATION_RUBRIC_VERSION, build_fenced_user_prompt, build_json_repair_prompt,
    build_system_prompt, rubric_for_domain,
};

/// Operating mode of the single-kernel AI moderation engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModerationMode {
    /// Pre-publication public gate (billed to author's official quota).
    PublishReview,
    /// Post-publication community report investigation (billed to reporter's official quota).
    ReportInvestigation,
}

impl ModerationMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PublishReview => "publish_review",
            Self::ReportInvestigation => "report_investigation",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "publish_review" | "publishreview" | "publish" => Some(Self::PublishReview),
            "report_investigation" | "reportinvestigation" | "report" => {
                Some(Self::ReportInvestigation)
            }
            _ => None,
        }
    }
}

impl fmt::Display for ModerationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Labeled domain-specific payload artifact (e.g., `"lyrics"`, `"chapters"`, `"html_bundle"`, `"manifest.json"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationArtifactField {
    pub name: String,
    pub content: String,
}

/// Domain-normalized submission payload evaluated by [`run_domain_moderation`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModerationSubmission {
    pub domain: ModerationContentDomain,
    pub target_id: String,
    #[serde(default)]
    pub visibility: ContentVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_user_id: Option<i64>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub summary_or_body: String,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<ModerationArtifactField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_json: Option<serde_json::Value>,
}

/// Reporter accusation context required when `mode == ModerationMode::ReportInvestigation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationReportContext {
    pub report_id: String,
    pub reporter_user_id: i64,
    pub reason_category: ReportReasonCategory,
    #[serde(default)]
    pub reason_detail: String,
    #[serde(default)]
    pub evidence_urls: Vec<String>,
}

/// Raw JSON completion returned by a [`ModerationAiDriver`] implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModerationRawCompletion {
    pub model_id: String,
    pub raw_text: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

/// Transport/provider/quota failure returned by [`ModerationAiDriver`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ModerationDriverError {
    #[error("official moderation inference provider unavailable: {0}")]
    Unavailable(String),
    #[error("official subscription quota or balance insufficient: {0}")]
    QuotaExceeded(String),
    #[error("official moderation inference call failed: {0}")]
    UpstreamFailed(String),
}

/// Fail-closed errors returned by [`run_domain_moderation`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ModerationEngineError {
    #[error("model `{model_id}` rejected for moderation: {reason}")]
    NonOfficialModelRejected { model_id: String, reason: String },
    #[error("report investigation mode requires ModerationReportContext")]
    MissingReportContext,
    #[error("moderation AI driver error: {0}")]
    Driver(#[from] ModerationDriverError),
    #[error("invalid AI moderation verdict JSON: {0}")]
    InvalidVerdictJson(String),
}

/// Layer-1 isolated zero-tool AI driver boundary implemented by server-side official hosted inference.
#[async_trait]
pub trait ModerationAiDriver: Send + Sync {
    async fn complete_moderation_json(
        &self,
        model_id: &str,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<ModerationRawCompletion, ModerationDriverError>;
}

/// Complete structured output from [`run_domain_moderation`].
#[derive(Debug, Clone, PartialEq)]
pub struct ModerationRunOutput {
    pub verdict: ModerationVerdictDto,
    pub stage1: Stage1PreflightReport,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub repaired_json: bool,
}

/// Returns the ordered official model failover list for a protocol [`ModerationContentDomain`].
pub fn designated_models_for_domain(domain: ModerationContentDomain) -> &'static [&'static str] {
    designated_moderation_models_for_domain(ModerationDomainKind::from(domain))
}

/// Executes the end-to-end single-kernel AI moderation pipeline (fail-closed):
/// 1. Private visibility shortcut (`PublishReview` + `Private` -> immediate `PrivateExempt`, 0 quota)
/// 2. Strict official Go-subscription model check (`validate_moderation_model_strict`)
/// 3. Stage-1 deterministic preflight (hard blockers immediately reject on `PublishReview` with 0 tokens)
/// 4. Specialized domain system prompt + 128-bit random-nonce fenced user prompt (2 nonces in Report mode)
/// 5. Official AI completion with at most 1 strict JSON format-repair retry
/// 6. Deterministic Rust post-guardrails enforcement.
pub async fn run_domain_moderation(
    driver: &dyn ModerationAiDriver,
    model_id: &str,
    mode: ModerationMode,
    submission: &ModerationSubmission,
    report_ctx: Option<&ModerationReportContext>,
    now_ms: i64,
) -> Result<ModerationRunOutput, ModerationEngineError> {
    // 1. Private visibility shortcut: private self-only content never requires AI moderation.
    if mode == ModerationMode::PublishReview && submission.visibility == ContentVisibility::Private {
        let content_sha256 = compute_submission_content_sha256(submission);
        let stage1 = Stage1PreflightReport {
            passed: true,
            content_sha256: content_sha256.clone(),
            blockers: Vec::new(),
            warnings: Vec::new(),
        };
        let verdict = ModerationVerdictDto {
            rubric_version: MODERATION_RUBRIC_VERSION.to_string(),
            domain: submission.domain,
            reviewer_name: submission.domain.reviewer_persona_zh().to_string(),
            model_id: "none:private_exempt".to_string(),
            content_sha256,
            outcome: ModerationOutcomeStatus::PrivateExempt,
            overall_score: 100,
            confidence: 1.0,
            violations: Vec::new(),
            dimension_scores: Vec::new(),
            summary_zh: "仅自己可见内容不进入公开领域，无需 AI 审核且不消耗官方额度。".to_string(),
            summary_en: "Private self-only content does not enter public feeds and bypasses AI moderation with zero quota cost.".to_string(),
            remediation_hints: Vec::new(),
            reviewed_at_ms: now_ms,
        };
        return Ok(ModerationRunOutput {
            verdict,
            stage1,
            input_tokens: 0,
            output_tokens: 0,
            repaired_json: false,
        });
    }

    // 2. Require report context for report investigations.
    if mode == ModerationMode::ReportInvestigation && report_ctx.is_none() {
        return Err(ModerationEngineError::MissingReportContext);
    }

    // 3. Enforce strict official Go-subscription model allowlist (fail-closed!).
    let policy = validate_moderation_model_strict(model_id).map_err(|reason| {
        ModerationEngineError::NonOfficialModelRejected {
            model_id: model_id.to_string(),
            reason,
        }
    })?;

    // 4. Deterministic Stage-1 preflight.
    let stage1 = run_stage1_preflight(submission);
    if mode == ModerationMode::PublishReview && !stage1.blockers.is_empty() {
        let violations: Vec<_> = stage1
            .blockers
            .iter()
            .map(stage1_finding_to_violation)
            .collect();
        let remediation_hints: Vec<String> = stage1
            .blockers
            .iter()
            .filter_map(|b| b.remediation_hint.clone())
            .collect();
        let count = violations.len();
        let verdict = ModerationVerdictDto {
            rubric_version: MODERATION_RUBRIC_VERSION.to_string(),
            domain: submission.domain,
            reviewer_name: submission.domain.reviewer_persona_zh().to_string(),
            model_id: policy.model_id.to_string(),
            content_sha256: stage1.content_sha256.clone(),
            outcome: ModerationOutcomeStatus::Rejected,
            overall_score: 0,
            confidence: 1.0,
            violations,
            dimension_scores: Vec::new(),
            summary_zh: format!(
                "确定性安全预检发现 {count} 项阻断问题，未消耗 AI 额度，请修复后重试。"
            ),
            summary_en: format!(
                "Deterministic Stage-1 security preflight blocked submission with {count} blocker(s); zero AI tokens spent."
            ),
            remediation_hints,
            reviewed_at_ms: now_ms,
        };
        return Ok(ModerationRunOutput {
            verdict,
            stage1,
            input_tokens: 0,
            output_tokens: 0,
            repaired_json: false,
        });
    }

    // 5. Build specialized domain system prompt + 128-bit random-nonce fenced user prompt.
    let system_prompt = build_system_prompt(submission.domain, mode);
    let fenced = build_fenced_user_prompt(mode, submission, &stage1, report_ctx);

    // 6. Execute isolated zero-tool official AI moderation call (+ at most 1 JSON-repair retry).
    let first = driver
        .complete_moderation_json(policy.model_id, &system_prompt, &fenced.user_prompt)
        .await?;
    let mut input_tokens = first.input_tokens;
    let mut output_tokens = first.output_tokens;

    match enforce_post_guardrails(
        &first.raw_text,
        mode,
        submission.domain,
        policy.model_id,
        &stage1,
        now_ms,
    ) {
        Ok(verdict) => Ok(ModerationRunOutput {
            verdict,
            stage1,
            input_tokens,
            output_tokens,
            repaired_json: false,
        }),
        Err(ModerationEngineError::InvalidVerdictJson(parse_err)) => {
            let repair_prompt = build_json_repair_prompt(
                submission.domain,
                mode,
                &stage1.content_sha256,
                &first.raw_text,
                &parse_err,
            );
            let retry = driver
                .complete_moderation_json(policy.model_id, &system_prompt, &repair_prompt)
                .await?;
            input_tokens = input_tokens.saturating_add(retry.input_tokens);
            output_tokens = output_tokens.saturating_add(retry.output_tokens);

            let verdict = enforce_post_guardrails(
                &retry.raw_text,
                mode,
                submission.domain,
                policy.model_id,
                &stage1,
                now_ms,
            )?;
            Ok(ModerationRunOutput {
                verdict,
                stage1,
                input_tokens,
                output_tokens,
                repaired_json: true,
            })
        }
        Err(other) => Err(other),
    }
}
