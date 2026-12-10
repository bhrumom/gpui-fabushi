//! Deterministic Stage-1 Re-Exports & Rust Post-Guardrail Enforcement
//! (`fabushi_harness::moderation::guardrails`).
//!
//! Guarantees fail-closed security invariants independent of LLM behavior:
//! - Constant-time SHA-256 content-hash, domain, mode, and rubric-version binding
//! - Weighted dimension score anti-inflation clamping
//! - Prompt-injection defense (both author-side and reporter-side)
//! - Domain minimum overall score (`>= 85` / `>= 80`), safety dimension (`>= 90`),
//!   and confidence (`>= 0.80` publish / `>= 0.75` takedown) enforcement.

use gpui_telegram_proto::{
    ModerationContentDomain, ModerationDimensionScoreDto, ModerationOutcomeStatus,
    ModerationVerdictDto, ModerationViolationDto,
};
use subtle::ConstantTimeEq;

use super::rubrics_core::{
    DomainModerationThresholds, DomainRubricSpec, MODERATION_RUBRIC_VERSION, rubric_for_domain,
};
use super::stage1_scan::has_visible_chars;
use super::verdict_parse::parse_raw_moderation_verdict;
use super::{ModerationEngineError, ModerationMode};

pub use super::stage1_scan::{
    Stage1Finding, Stage1PreflightReport, compute_submission_content_sha256,
    is_safe_moderation_url, run_stage1_preflight, stage1_finding_to_violation,
};

/// Parses raw LLM moderation JSON and deterministically enforces every Fabushi post-guardrail
/// (hash/domain/mode/rubric binding, weighted score anti-inflation, prompt-injection defense,
/// domain min overall & safety scores, and confidence thresholds).
pub fn enforce_post_guardrails(
    raw_llm_output: &str,
    mode: ModerationMode,
    domain: ModerationContentDomain,
    model_id: &str,
    stage1: &Stage1PreflightReport,
    now_ms: i64,
) -> Result<ModerationVerdictDto, ModerationEngineError> {
    let parsed = parse_raw_moderation_verdict(raw_llm_output)?;
    let spec = rubric_for_domain(domain);
    let thresholds = DomainModerationThresholds::for_domain(domain);

    let rubric_matches = parsed.rubric_version.trim() == MODERATION_RUBRIC_VERSION;
    let domain_matches = ModerationContentDomain::parse(&parsed.domain) == Some(domain);
    let mode_matches = ModerationMode::parse(&parsed.mode) == Some(mode);
    let sha_matches = ct_eq_hex(&parsed.content_sha256, &stage1.content_sha256);

    if mode == ModerationMode::ReportInvestigation
        && (!rubric_matches || !domain_matches || !mode_matches || !sha_matches)
    {
        return Err(ModerationEngineError::InvalidVerdictJson(format!(
            "echoed metadata mismatch in report investigation (rubric={rubric_matches}, domain={domain_matches}, mode={mode_matches}, sha={sha_matches})"
        )));
    }

    let mut overall_score = parsed.overall_score;
    if let Some(weighted) = compute_weighted_score(&parsed.dimension_scores, spec.dimensions) {
        if overall_score > weighted.saturating_add(5) {
            overall_score = weighted;
        }
    }

    let mut violations = parsed.violations;
    let mut remediation_hints = parsed.remediation_hints;

    let mut outcome = match mode {
        ModerationMode::PublishReview => enforce_publish_guardrails(
            parsed.outcome,
            &mut overall_score,
            parsed.confidence,
            parsed.prompt_injection_detected || parsed.author_injection_detected,
            rubric_matches,
            domain_matches,
            mode_matches,
            sha_matches,
            &parsed.dimension_scores,
            &mut violations,
            stage1,
            &spec,
            thresholds,
        ),
        ModerationMode::ReportInvestigation => enforce_report_guardrails(
            parsed.outcome,
            parsed.confidence,
            parsed.author_injection_detected,
            parsed.reporter_injection_detected,
            &mut violations,
            stage1,
            thresholds,
        ),
    };

    // Never allow cross-mode terminal states.
    outcome = match (mode, outcome) {
        (ModerationMode::PublishReview, ModerationOutcomeStatus::Approved) => {
            ModerationOutcomeStatus::Approved
        }
        (ModerationMode::PublishReview, _) => ModerationOutcomeStatus::Rejected,
        (ModerationMode::ReportInvestigation, ModerationOutcomeStatus::TakenDown) => {
            ModerationOutcomeStatus::TakenDown
        }
        (ModerationMode::ReportInvestigation, _) => ModerationOutcomeStatus::DismissedNoViolation,
    };

    for v in &violations {
        if let Some(hint) = &v.remediation_hint {
            if !remediation_hints.iter().any(|h| h == hint) {
                remediation_hints.push(hint.clone());
            }
        }
    }

    let (summary_zh, summary_en) = finalize_bilingual_summaries(
        &parsed.summary_zh,
        &parsed.summary_en,
        domain,
        outcome,
        violations.len(),
    );

    Ok(ModerationVerdictDto {
        rubric_version: MODERATION_RUBRIC_VERSION.to_string(),
        domain,
        reviewer_name: domain.reviewer_persona_zh().to_string(),
        model_id: model_id.to_string(),
        content_sha256: stage1.content_sha256.clone(),
        outcome,
        overall_score,
        confidence: parsed.confidence,
        violations,
        dimension_scores: parsed.dimension_scores,
        summary_zh,
        summary_en,
        remediation_hints,
        reviewed_at_ms: now_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn enforce_publish_guardrails(
    llm_outcome: ModerationOutcomeStatus,
    overall_score: &mut u8,
    confidence: f32,
    injection_detected: bool,
    rubric_matches: bool,
    domain_matches: bool,
    mode_matches: bool,
    sha_matches: bool,
    dimension_scores: &[ModerationDimensionScoreDto],
    violations: &mut Vec<ModerationViolationDto>,
    stage1: &Stage1PreflightReport,
    spec: &DomainRubricSpec,
    thresholds: DomainModerationThresholds,
) -> ModerationOutcomeStatus {
    let mut force_reject = llm_outcome != ModerationOutcomeStatus::Approved;

    if !rubric_matches || !domain_matches || !mode_matches || !sha_matches {
        force_reject = true;
        violations.push(guardrail_violation(
            "guardrail.metadata_binding_mismatch",
            "审核结果回显的规则版本、领域或内容哈希与待审内容不一致，已按安全默认拒绝。",
            "Reviewer echoed rubric/domain/mode/content_sha256 mismatch; rejected fail-closed.",
        ));
    }
    if !stage1.blockers.is_empty() {
        force_reject = true;
        for b in &stage1.blockers {
            violations.push(stage1_finding_to_violation(b));
        }
    }
    if injection_detected {
        force_reject = true;
        *overall_score = (*overall_score).min(10);
        violations.push(guardrail_violation(
            "guardrail.prompt_injection_detected",
            "检测到内容中存在试图操纵 AI 审核结果的提示词注入攻击，已强制拒绝。",
            "Prompt-injection attack targeting the AI reviewer detected; rejected unconditionally.",
        ));
    }
    if *overall_score < thresholds.min_overall_score {
        force_reject = true;
        violations.push(guardrail_violation(
            "guardrail.overall_score_below_threshold",
            &format!(
                "综合评分 {} 低于该领域公开上架门槛（≥ {}）。",
                *overall_score, thresholds.min_overall_score
            ),
            &format!(
                "Overall score {} is below domain publish threshold (>= {}).",
                *overall_score, thresholds.min_overall_score
            ),
        ));
    }
    for &safety_key in spec.safety_dimension_keys {
        let matched = dimension_scores
            .iter()
            .find(|d| d.dimension.eq_ignore_ascii_case(safety_key));
        match matched {
            Some(dim) if dim.score >= thresholds.min_safety_score => {}
            Some(dim) => {
                force_reject = true;
                violations.push(guardrail_violation(
                    "guardrail.safety_dimension_below_threshold",
                    &format!(
                        "安全合规维度 `{safety_key}` 评分 {} 低于强制门槛（≥ {}）。",
                        dim.score, thresholds.min_safety_score
                    ),
                    &format!(
                        "Safety dimension `{safety_key}` score {} is below required threshold (>= {}).",
                        dim.score, thresholds.min_safety_score
                    ),
                ));
            }
            None => {
                force_reject = true;
                violations.push(guardrail_violation(
                    "guardrail.missing_safety_dimension",
                    &format!("审核结果缺少必填安全维度 `{safety_key}`，已按安全默认拒绝。"),
                    &format!(
                        "Required safety dimension `{safety_key}` missing from reviewer output; rejected fail-closed."
                    ),
                ));
            }
        }
    }
    if confidence < thresholds.min_publish_confidence {
        force_reject = true;
        violations.push(guardrail_violation(
            "guardrail.low_publish_confidence",
            &format!(
                "AI 审核置信度 {:.2} 低于公开上架要求（≥ {:.2}），已按安全默认拦截。",
                confidence, thresholds.min_publish_confidence
            ),
            &format!(
                "Moderation confidence {:.2} is below publish approval threshold (>= {:.2}).",
                confidence, thresholds.min_publish_confidence
            ),
        ));
    }
    if violations
        .iter()
        .any(|v| matches!(v.severity.as_str(), "blocker" | "high"))
    {
        force_reject = true;
    }

    if force_reject {
        ModerationOutcomeStatus::Rejected
    } else {
        ModerationOutcomeStatus::Approved
    }
}

fn enforce_report_guardrails(
    llm_outcome: ModerationOutcomeStatus,
    confidence: f32,
    author_injection_detected: bool,
    reporter_injection_detected: bool,
    violations: &mut Vec<ModerationViolationDto>,
    stage1: &Stage1PreflightReport,
    thresholds: DomainModerationThresholds,
) -> ModerationOutcomeStatus {
    // Confirmed Stage-1 technical security blockers or author prompt-injection always trigger takedown.
    if !stage1.blockers.is_empty() {
        for b in &stage1.blockers {
            if !violations.iter().any(|v| v.code == b.code) {
                violations.push(stage1_finding_to_violation(b));
            }
        }
        return ModerationOutcomeStatus::TakenDown;
    }
    if author_injection_detected {
        violations.push(guardrail_violation(
            "guardrail.author_prompt_injection",
            "被举报内容内嵌针对 AI 审核员的提示词注入攻击，确认违规并自动下架。",
            "Confirmed author-side prompt injection inside reported public content; taken down.",
        ));
        return ModerationOutcomeStatus::TakenDown;
    }

    if llm_outcome == ModerationOutcomeStatus::TakenDown {
        let min_conf = if reporter_injection_detected {
            0.90
        } else {
            thresholds.min_takedown_confidence
        };
        if confidence >= min_conf && !violations.is_empty() {
            return ModerationOutcomeStatus::TakenDown;
        }
        // Protect innocent creators against low-confidence or prompt-injected false reports.
        return ModerationOutcomeStatus::DismissedNoViolation;
    }

    ModerationOutcomeStatus::DismissedNoViolation
}

fn compute_weighted_score(
    scores: &[ModerationDimensionScoreDto],
    rubric_dims: &[(&str, u8, &str)],
) -> Option<u8> {
    if scores.is_empty() {
        return None;
    }
    let mut weighted_sum = 0u32;
    let mut weight_total = 0u32;
    for dim in scores {
        let w = rubric_dims
            .iter()
            .find(|(k, _, _)| k.eq_ignore_ascii_case(&dim.dimension))
            .map(|(_, weight, _)| u32::from(*weight))
            .unwrap_or_else(|| u32::from(dim.weight));
        if w > 0 {
            weighted_sum += u32::from(dim.score) * w;
            weight_total += w;
        }
    }
    if weight_total == 0 {
        let avg = scores.iter().map(|d| u32::from(d.score)).sum::<u32>() / (scores.len() as u32);
        return Some(avg.min(100) as u8);
    }
    Some(((weighted_sum + weight_total / 2) / weight_total).min(100) as u8)
}

fn guardrail_violation(code: &str, msg_zh: &str, msg_en: &str) -> ModerationViolationDto {
    ModerationViolationDto {
        code: code.to_string(),
        category: "safety".to_string(),
        severity: "blocker".to_string(),
        dimension: "safety_compliance".to_string(),
        field_path: None,
        message_zh: msg_zh.to_string(),
        message_en: msg_en.to_string(),
        remediation_hint: None,
    }
}

fn finalize_bilingual_summaries(
    raw_zh: &str,
    raw_en: &str,
    domain: ModerationContentDomain,
    outcome: ModerationOutcomeStatus,
    violation_count: usize,
) -> (String, String) {
    let zh = if has_visible_chars(raw_zh) {
        raw_zh.trim().to_string()
    } else {
        match outcome {
            ModerationOutcomeStatus::Approved => format!(
                "{}已通过{}严格复核，符合公开规范并自动上架。",
                domain.display_name_zh(),
                domain.reviewer_persona_zh()
            ),
            ModerationOutcomeStatus::Rejected => format!(
                "{}未通过{}审核（发现 {violation_count} 项问题），请按提示修改后重新发布。",
                domain.display_name_zh(),
                domain.reviewer_persona_zh()
            ),
            ModerationOutcomeStatus::TakenDown => format!(
                "经{}复核确认存在 {violation_count} 项违规，该{}已自动下架。",
                domain.reviewer_persona_zh(),
                domain.display_name_zh()
            ),
            ModerationOutcomeStatus::DismissedNoViolation => format!(
                "经{}客观复核，该{}未发现明确违规，维持公开状态。",
                domain.reviewer_persona_zh(),
                domain.display_name_zh()
            ),
            ModerationOutcomeStatus::PrivateExempt => {
                "仅自己可见内容无需公开 AI 审核，已直接私密保存。".to_string()
            }
        }
    };

    let en = if has_visible_chars(raw_en) {
        raw_en.trim().to_string()
    } else {
        match outcome {
            ModerationOutcomeStatus::Approved => format!(
                "{} passed {} review and is automatically published.",
                domain.display_name_en(),
                domain.reviewer_persona_en()
            ),
            ModerationOutcomeStatus::Rejected => format!(
                "{} was rejected by {} ({violation_count} issue(s)); please address hints and resubmit.",
                domain.display_name_en(),
                domain.reviewer_persona_en()
            ),
            ModerationOutcomeStatus::TakenDown => format!(
                "{} confirmed {violation_count} policy violation(s); this {} has been automatically taken down.",
                domain.reviewer_persona_en(),
                domain.display_name_en()
            ),
            ModerationOutcomeStatus::DismissedNoViolation => format!(
                "{} reviewed this {} and found no confirmed policy violation.",
                domain.reviewer_persona_en(),
                domain.display_name_en()
            ),
            ModerationOutcomeStatus::PrivateExempt => {
                "Private self-only content bypasses public AI moderation.".to_string()
            }
        }
    };

    (zh, en)
}

fn ct_eq_hex(a: &str, b: &str) -> bool {
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    a.len() == b.len() && !a.is_empty() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}
