//! Abuse-Resistant Community Reporting Policy & `@FabushiReviewBot` Bilingual Notification Builders
//! (`fabushi_harness::moderation::report_policy`).
//!
//! Enforces pure-Rust anti-abuse guards before spending a reporter's official subscription quota:
//! - Bans self-reporting
//! - Bans reporting private or already-taken-down content
//! - Enforces `(domain, target_id, content_sha256, reporter)` deduplication
//! - Enforces per-reporter cooldown and rolling 24-hour daily caps
//! - Validates optional evidence URLs via `browser_policy` SSRF guards
//! - Formats clear bilingual ZH/EN messages for `@FabushiReviewBot` DM & inbox notifications.

use gpui_telegram_proto::{
    ContentVisibility, FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USERNAME,
    ModerationContentDomain, ModerationVerdictDto,
};
use thiserror::Error;

use super::guardrails::is_safe_moderation_url;

/// Default minimum cooldown between consecutive reports from the same reporter (60 seconds).
pub const DEFAULT_REPORT_COOLDOWN_SECS: i64 = 60;
/// Default maximum reports a single reporter may submit within a 24-hour window.
pub const DEFAULT_REPORT_DAILY_LIMIT: u32 = 20;
/// Maximum allowed Unicode scalar length for `reason_detail`.
pub const MAX_REPORT_REASON_DETAIL_CHARS: usize = 2_000;
/// Maximum allowed optional evidence URLs attached to a report.
pub const MAX_REPORT_EVIDENCE_URLS: usize = 5;

/// Deterministic input evaluated by [`check_report_eligibility`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportEligibilityInput {
    pub domain: ModerationContentDomain,
    pub target_id: String,
    pub target_visibility: ContentVisibility,
    pub target_already_taken_down: bool,
    pub author_user_id: Option<i64>,
    pub reporter_user_id: i64,
    pub content_sha256: String,
    pub reason_detail: String,
    pub evidence_urls: Vec<String>,
    pub duplicate_report_exists: bool,
    pub seconds_since_last_report: Option<i64>,
    pub reports_in_last_24h: u32,
    pub cooldown_secs: i64,
    pub daily_limit: u32,
}

/// Fail-closed report eligibility rejections preventing abuse, brigading, and wasted quota.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReportGuardError {
    #[error("you cannot report your own content; edit, unpublish, or delete it instead")]
    SelfReportForbidden,
    #[error("private self-only content cannot be reported")]
    PrivateContentNotReportable,
    #[error("this content has already been taken down or removed")]
    AlreadyTakenDown,
    #[error("you have already submitted a report for this exact version of {domain}:{target_id}")]
    DuplicateReport {
        domain: ModerationContentDomain,
        target_id: String,
    },
    #[error("reporting cooldown active; please wait {retry_after_secs} second(s) before submitting another report")]
    CooldownActive { retry_after_secs: i64 },
    #[error("daily report limit ({limit} reports per 24h) reached")]
    DailyLimitExceeded { limit: u32 },
    #[error("report reason_detail exceeds maximum length of {max_chars} characters")]
    ReasonDetailTooLong { max_chars: usize },
    #[error("report may include at most {max_urls} evidence URLs")]
    TooManyEvidenceUrls { max_urls: usize },
    #[error("evidence URL `{url}` rejected by public URL / SSRF safety policy")]
    UnsafeEvidenceUrl { url: String },
}

/// Evaluates all pure-Rust community report anti-abuse rules before invoking the AI reviewer.
pub fn check_report_eligibility(input: &ReportEligibilityInput) -> Result<(), ReportGuardError> {
    if input.target_visibility == ContentVisibility::Private {
        return Err(ReportGuardError::PrivateContentNotReportable);
    }
    if input.target_already_taken_down {
        return Err(ReportGuardError::AlreadyTakenDown);
    }
    if input
        .author_user_id
        .is_some_and(|author_id| author_id == input.reporter_user_id)
    {
        return Err(ReportGuardError::SelfReportForbidden);
    }
    if input.duplicate_report_exists {
        return Err(ReportGuardError::DuplicateReport {
            domain: input.domain,
            target_id: input.target_id.clone(),
        });
    }
    let cooldown = input.cooldown_secs.max(0);
    if cooldown > 0 {
        if let Some(elapsed) = input.seconds_since_last_report {
            if elapsed < cooldown {
                return Err(ReportGuardError::CooldownActive {
                    retry_after_secs: (cooldown - elapsed).max(1),
                });
            }
        }
    }
    let daily_limit = input.daily_limit.max(1);
    if input.reports_in_last_24h >= daily_limit {
        return Err(ReportGuardError::DailyLimitExceeded { limit: daily_limit });
    }
    if input.reason_detail.chars().count() > MAX_REPORT_REASON_DETAIL_CHARS {
        return Err(ReportGuardError::ReasonDetailTooLong {
            max_chars: MAX_REPORT_REASON_DETAIL_CHARS,
        });
    }
    if input.evidence_urls.len() > MAX_REPORT_EVIDENCE_URLS {
        return Err(ReportGuardError::TooManyEvidenceUrls {
            max_urls: MAX_REPORT_EVIDENCE_URLS,
        });
    }
    for url in &input.evidence_urls {
        if !url.trim().is_empty() && !is_safe_moderation_url(url) {
            return Err(ReportGuardError::UnsafeEvidenceUrl {
                url: url.trim().to_string(),
            });
        }
    }
    Ok(())
}

/// Structured bilingual notification payload delivered via `@FabushiReviewBot` DM and inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModerationNotificationMessage {
    pub title_zh: String,
    pub title_en: String,
    pub body_zh: String,
    pub body_en: String,
    pub combined_dm_text: String,
}

fn format_violations_zh(verdict: &ModerationVerdictDto) -> String {
    if verdict.violations.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = verdict
        .violations
        .iter()
        .take(5)
        .enumerate()
        .map(|(idx, v)| format!("{}. [{}] {}", idx + 1, v.code, v.message_zh))
        .collect();
    format!("\n主要问题：\n{}", lines.join("\n"))
}

fn format_violations_en(verdict: &ModerationVerdictDto) -> String {
    if verdict.violations.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = verdict
        .violations
        .iter()
        .take(5)
        .enumerate()
        .map(|(idx, v)| format!("{}. [{}] {}", idx + 1, v.code, v.message_en))
        .collect();
    format!("\nFindings:\n{}", lines.join("\n"))
}

fn format_hints_zh(verdict: &ModerationVerdictDto) -> String {
    if verdict.remediation_hints.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = verdict
        .remediation_hints
        .iter()
        .take(4)
        .map(|h| format!("- {h}"))
        .collect();
    format!("\n修改建议：\n{}", lines.join("\n"))
}

fn format_hints_en(verdict: &ModerationVerdictDto) -> String {
    if verdict.remediation_hints.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = verdict
        .remediation_hints
        .iter()
        .take(4)
        .map(|h| format!("- {h}"))
        .collect();
    format!("\nRemediation hints:\n{}", lines.join("\n"))
}

fn safe_title(target_title: &str, domain: ModerationContentDomain) -> String {
    let trimmed = target_title.trim();
    if trimmed.is_empty() {
        domain.display_name_zh().to_string()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// Notification sent to an author when a public publish attempt is rejected by AI moderation.
pub fn build_publish_rejected_notification(
    target_title: &str,
    verdict: &ModerationVerdictDto,
) -> ModerationNotificationMessage {
    let title_label = safe_title(target_title, verdict.domain);
    let title_zh = format!(
        "【{}】{}《{}》未通过公开审核",
        FABUSHI_MODERATION_BOT_DISPLAY_NAME,
        verdict.domain.display_name_zh(),
        title_label
    );
    let title_en = format!(
        "[{FABUSHI_MODERATION_BOT_USERNAME}] Public {} \"{title_label}\" Rejected",
        verdict.domain.display_name_en()
    );
    let body_zh = format!(
        "审核角色：{}\n使用官方模型：{}\n综合评分：{}/100\n结论：{}{}{}\n\n提示：若仅需自己查看，可将可见性切换为「仅自己可见」，无需公开审核。",
        verdict.domain.reviewer_persona_zh(),
        verdict.model_id,
        verdict.overall_score,
        verdict.summary_zh,
        format_violations_zh(verdict),
        format_hints_zh(verdict),
    );
    let body_en = format!(
        "Reviewer: {}\nOfficial model: {}\nScore: {}/100\nSummary: {}{}{}\n\nTip: Switch visibility to Private (Only Me) to keep content privately without public moderation.",
        verdict.domain.reviewer_persona_en(),
        verdict.model_id,
        verdict.overall_score,
        verdict.summary_en,
        format_violations_en(verdict),
        format_hints_en(verdict),
    );
    let combined_dm_text = format!("{title_zh}\n\n{body_zh}\n\n---\n{title_en}\n{body_en}");
    ModerationNotificationMessage {
        title_zh,
        title_en,
        body_zh,
        body_en,
        combined_dm_text,
    }
}

/// Notification sent to the REPORTER when their report results in automatic content takedown.
pub fn build_report_takedown_reporter_notification(
    report_id: &str,
    target_title: &str,
    verdict: &ModerationVerdictDto,
) -> ModerationNotificationMessage {
    let title_label = safe_title(target_title, verdict.domain);
    let title_zh = format!(
        "【举报处理完成 · 已自动下架】{}《{}》",
        verdict.domain.display_name_zh(),
        title_label
    );
    let title_en = format!(
        "[Report Resolved · Taken Down] {} \"{title_label}\"",
        verdict.domain.display_name_en()
    );
    let body_zh = format!(
        "举报单号：{report_id}\n审核角色：{}\n官方模型：{}\n复核结果：确认存在违规，系统已自动下架该公开内容并通知作者。\n审核说明：{}{}",
        verdict.domain.reviewer_persona_zh(),
        verdict.model_id,
        verdict.summary_zh,
        format_violations_zh(verdict),
    );
    let body_en = format!(
        "Report ID: {report_id}\nReviewer: {}\nOfficial model: {}\nResult: Confirmed policy violation — the public item has been automatically taken down and the author has been notified.\nSummary: {}{}",
        verdict.domain.reviewer_persona_en(),
        verdict.model_id,
        verdict.summary_en,
        format_violations_en(verdict),
    );
    let combined_dm_text = format!("{title_zh}\n\n{body_zh}\n\n---\n{title_en}\n{body_en}");
    ModerationNotificationMessage {
        title_zh,
        title_en,
        body_zh,
        body_en,
        combined_dm_text,
    }
}

/// Notification sent to the AUTHOR when a community report confirms a violation and auto-takes down content.
pub fn build_report_takedown_author_notification(
    report_id: &str,
    target_title: &str,
    verdict: &ModerationVerdictDto,
) -> ModerationNotificationMessage {
    let title_label = safe_title(target_title, verdict.domain);
    let title_zh = format!(
        "【公开内容违规下架通知】{}《{}》",
        verdict.domain.display_name_zh(),
        title_label
    );
    let title_en = format!(
        "[Content Taken Down Notice] {} \"{title_label}\"",
        verdict.domain.display_name_en()
    );
    let body_zh = format!(
        "工单号：{report_id}\n审核角色：{}\n官方模型：{}\n您公开的{}经社区举报并由官方 AI 审核员独立复核，确认存在违规，现已自动从公开区域下架。\n原因说明：{}{}{}",
        verdict.domain.reviewer_persona_zh(),
        verdict.model_id,
        verdict.domain.display_name_zh(),
        verdict.summary_zh,
        format_violations_zh(verdict),
        format_hints_zh(verdict),
    );
    let body_en = format!(
        "Case ID: {report_id}\nReviewer: {}\nOfficial model: {}\nYour public {} was reviewed independently after a community report and confirmed to violate policy. It has been automatically removed from public listing.\nReason: {}{}{}",
        verdict.domain.reviewer_persona_en(),
        verdict.model_id,
        verdict.domain.display_name_en(),
        verdict.summary_en,
        format_violations_en(verdict),
        format_hints_en(verdict),
    );
    let combined_dm_text = format!("{title_zh}\n\n{body_zh}\n\n---\n{title_en}\n{body_en}");
    ModerationNotificationMessage {
        title_zh,
        title_en,
        body_zh,
        body_en,
        combined_dm_text,
    }
}

/// Notification sent to the REPORTER ONLY when the AI reviewer finds no violation on reported content.
pub fn build_report_dismissed_reporter_notification(
    report_id: &str,
    target_title: &str,
    verdict: &ModerationVerdictDto,
) -> ModerationNotificationMessage {
    let title_label = safe_title(target_title, verdict.domain);
    let title_zh = format!(
        "【举报复核结果 · 未发现违规】{}《{}》",
        verdict.domain.display_name_zh(),
        title_label
    );
    let title_en = format!(
        "[Report Reviewed · No Violation Found] {} \"{title_label}\"",
        verdict.domain.display_name_en()
    );
    let body_zh = format!(
        "举报单号：{report_id}\n审核角色：{}\n官方模型：{}\n复核结果：经客观核查，该公开{}未发现明确违反 Fabushi 社区与安全规范的情况，已维持公开展示。\n审核说明：{}\n感谢您参与维护 Fabushi 社区治理。",
        verdict.domain.reviewer_persona_zh(),
        verdict.model_id,
        verdict.domain.display_name_zh(),
        verdict.summary_zh,
    );
    let body_en = format!(
        "Report ID: {report_id}\nReviewer: {}\nOfficial model: {}\nResult: Independent review found no confirmed violation of Fabushi guidelines; this public {} remains live.\nSummary: {}\nThank you for helping keep Fabushi safe.",
        verdict.domain.reviewer_persona_en(),
        verdict.model_id,
        verdict.domain.display_name_en(),
        verdict.summary_en,
    );
    let combined_dm_text = format!("{title_zh}\n\n{body_zh}\n\n---\n{title_en}\n{body_en}");
    ModerationNotificationMessage {
        title_zh,
        title_en,
        body_zh,
        body_en,
        combined_dm_text,
    }
}
