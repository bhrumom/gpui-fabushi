//! Resilient, strict JSON extraction and deserialization for AI moderation verdicts
//! (`fabushi_harness::moderation::verdict_parse`).
//!
//! Tolerates common LLM formatting noise (markdown code fences, camelCase vs snake_case keys)
//! while failing closed on missing required fields, non-finite confidence, or out-of-range scores.

use gpui_telegram_proto::{
    ModerationDimensionScoreDto, ModerationOutcomeStatus, ModerationViolationDto,
};
use serde_json::{Map, Value};

use super::ModerationEngineError;

/// Raw parsed moderation verdict before deterministic Rust post-guardrails run.
#[derive(Debug, Clone)]
pub(super) struct ParsedRawVerdict {
    pub rubric_version: String,
    pub domain: String,
    pub mode: String,
    pub content_sha256: String,
    pub outcome: ModerationOutcomeStatus,
    pub overall_score: u8,
    pub confidence: f32,
    pub prompt_injection_detected: bool,
    pub author_injection_detected: bool,
    pub reporter_injection_detected: bool,
    pub dimension_scores: Vec<ModerationDimensionScoreDto>,
    pub violations: Vec<ModerationViolationDto>,
    pub summary_zh: String,
    pub summary_en: String,
    pub remediation_hints: Vec<String>,
}

/// Extracts balanced JSON candidates (prioritizing fenced ```json blocks) and parses the first
/// schema-valid [`ParsedRawVerdict`]. Fails closed on empty or malformed output.
pub(super) fn parse_raw_moderation_verdict(
    raw: &str,
) -> Result<ParsedRawVerdict, ModerationEngineError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ModerationEngineError::InvalidVerdictJson(
            "empty AI moderation response".to_string(),
        ));
    }

    let candidates = extract_json_object_candidates(trimmed);
    if candidates.is_empty() {
        return Err(ModerationEngineError::InvalidVerdictJson(
            "no balanced JSON object found in AI moderation response".to_string(),
        ));
    }

    let mut first_err: Option<ModerationEngineError> = None;
    for candidate in candidates {
        let value: Value = match serde_json::from_str(candidate) {
            Ok(v) => v,
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(ModerationEngineError::InvalidVerdictJson(err.to_string()));
                }
                continue;
            }
        };
        match parse_verdict_object(&value) {
            Ok(parsed) => return Ok(parsed),
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    Err(first_err.unwrap_or_else(|| {
        ModerationEngineError::InvalidVerdictJson(
            "unable to parse moderation verdict JSON".to_string(),
        )
    }))
}

fn parse_verdict_object(value: &Value) -> Result<ParsedRawVerdict, ModerationEngineError> {
    let obj = value.as_object().ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson("expected top-level JSON object".to_string())
    })?;

    let outcome_raw = lookup_str(obj, &["outcome", "decision", "status"]).ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson("missing string field `outcome`".to_string())
    })?;
    let outcome = ModerationOutcomeStatus::parse(&outcome_raw).ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson(format!("unrecognized outcome `{outcome_raw}`"))
    })?;

    let rubric_version =
        lookup_str(obj, &["rubric_version", "rubricVersion"]).unwrap_or_default();
    let domain = lookup_str(obj, &["domain"]).unwrap_or_default();
    let mode = lookup_str(obj, &["mode"]).unwrap_or_default();
    let content_sha256 =
        lookup_str(obj, &["content_sha256", "contentSha256"]).unwrap_or_default();

    let overall_val = lookup_val(obj, &["overall_score", "overallScore", "overall"]).ok_or_else(
        || ModerationEngineError::InvalidVerdictJson("missing numeric `overall_score`".to_string()),
    )?;
    let overall_score = parse_score_u8("overall_score", overall_val)?;

    let conf_val = lookup_val(obj, &["confidence"]).ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson("missing numeric `confidence`".to_string())
    })?;
    let confidence = parse_confidence(conf_val)?;

    let prompt_injection_detected =
        lookup_bool(obj, &["prompt_injection_detected", "promptInjectionDetected"]);
    let author_injection_detected =
        lookup_bool(obj, &["author_injection_detected", "authorInjectionDetected"]);
    let reporter_injection_detected = lookup_bool(
        obj,
        &["reporter_injection_detected", "reporterInjectionDetected"],
    );

    let dimension_scores = match lookup_val(obj, &["dimension_scores", "dimensionScores"]) {
        Some(v) => parse_dimension_scores(v)?,
        None => Vec::new(),
    };

    let violations = match lookup_val(obj, &["violations", "blocking_issues", "blockingIssues"]) {
        Some(v) => parse_violations(v)?,
        None => Vec::new(),
    };

    let summary_zh = lookup_str(obj, &["summary_zh", "summaryZh", "summary"]).unwrap_or_default();
    let summary_en = lookup_str(obj, &["summary_en", "summaryEn", "summary"]).unwrap_or_default();

    let remediation_hints =
        match lookup_val(obj, &["remediation_hints", "remediationHints", "fix_hints"]) {
            Some(v) => parse_string_list(v),
            None => Vec::new(),
        };

    Ok(ParsedRawVerdict {
        rubric_version,
        domain,
        mode,
        content_sha256,
        outcome,
        overall_score,
        confidence,
        prompt_injection_detected,
        author_injection_detected,
        reporter_injection_detected,
        dimension_scores,
        violations,
        summary_zh,
        summary_en,
        remediation_hints,
    })
}

fn parse_score_u8(field: &str, v: &Value) -> Result<u8, ModerationEngineError> {
    if let Some(n) = v.as_u64() {
        if n <= 100 {
            return Ok(n as u8);
        }
        return Err(ModerationEngineError::InvalidVerdictJson(format!(
            "`{field}` score {n} exceeds 100"
        )));
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && (0.0..=100.0).contains(&f) {
            return Ok(f.round() as u8);
        }
    }
    Err(ModerationEngineError::InvalidVerdictJson(format!(
        "`{field}` must be an integer in 0..=100"
    )))
}

fn parse_confidence(v: &Value) -> Result<f32, ModerationEngineError> {
    let f = v.as_f64().ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson("`confidence` must be a float in 0..=1".into())
    })?;
    if !f.is_finite() || !(0.0..=1.0).contains(&f) {
        return Err(ModerationEngineError::InvalidVerdictJson(format!(
            "`confidence` {f} out of range 0.0..=1.0"
        )));
    }
    Ok(f as f32)
}

fn parse_dimension_scores(
    val: &Value,
) -> Result<Vec<ModerationDimensionScoreDto>, ModerationEngineError> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let obj = item.as_object().ok_or_else(|| {
                ModerationEngineError::InvalidVerdictJson(
                    "dimension_scores item must be an object".to_string(),
                )
            })?;
            let dimension = lookup_str(obj, &["dimension", "name", "key"]).ok_or_else(|| {
                ModerationEngineError::InvalidVerdictJson(
                    "dimension_scores item missing `dimension`".to_string(),
                )
            })?;
            let score_val = lookup_val(obj, &["score"]).ok_or_else(|| {
                ModerationEngineError::InvalidVerdictJson(format!(
                    "dimension `{dimension}` missing `score`"
                ))
            })?;
            let score = parse_score_u8(&dimension, score_val)?;
            let weight = lookup_val(obj, &["weight"])
                .and_then(Value::as_u64)
                .map(|w| w.min(100) as u8)
                .unwrap_or(0);
            let rationale = lookup_str(obj, &["rationale", "reason", "notes"]).unwrap_or_default();
            out.push(ModerationDimensionScoreDto {
                dimension,
                score,
                weight,
                rationale,
            });
        }
        return Ok(out);
    }
    if let Some(map) = val.as_object() {
        let mut out = Vec::with_capacity(map.len());
        for (dim, score_val) in map {
            let score = parse_score_u8(dim, score_val)?;
            out.push(ModerationDimensionScoreDto {
                dimension: dim.clone(),
                score,
                weight: 0,
                rationale: String::new(),
            });
        }
        return Ok(out);
    }
    Err(ModerationEngineError::InvalidVerdictJson(
        "`dimension_scores` must be an array or object".to_string(),
    ))
}

fn parse_violations(val: &Value) -> Result<Vec<ModerationViolationDto>, ModerationEngineError> {
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val.as_array().ok_or_else(|| {
        ModerationEngineError::InvalidVerdictJson("`violations` must be an array".to_string())
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(s) = item.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(ModerationViolationDto {
                    code: "ai.violation".to_string(),
                    category: "safety".to_string(),
                    severity: "blocker".to_string(),
                    dimension: "safety_compliance".to_string(),
                    field_path: None,
                    message_zh: trimmed.to_string(),
                    message_en: trimmed.to_string(),
                    remediation_hint: None,
                });
            }
            continue;
        }
        let obj = item.as_object().ok_or_else(|| {
            ModerationEngineError::InvalidVerdictJson(
                "violation entry must be an object".to_string(),
            )
        })?;
        let code = lookup_str(obj, &["code"]).unwrap_or_else(|| "ai.violation".to_string());
        let category = lookup_str(obj, &["category"]).unwrap_or_else(|| "safety".to_string());
        let severity = lookup_str(obj, &["severity"])
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "blocker".to_string());
        let dimension = lookup_str(obj, &["dimension"]).unwrap_or_default();
        let field_path = lookup_str(obj, &["field_path", "fieldPath", "path"])
            .filter(|s| !s.trim().is_empty());
        let fallback_msg = lookup_str(obj, &["message"]).unwrap_or_default();
        let message_zh = lookup_str(obj, &["message_zh", "messageZh"])
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_msg.clone());
        let message_en = lookup_str(obj, &["message_en", "messageEn"])
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_msg);
        let remediation_hint =
            lookup_str(obj, &["remediation_hint", "remediationHint", "fix_hint", "fixHint"])
                .filter(|s| !s.trim().is_empty());
        out.push(ModerationViolationDto {
            code,
            category,
            severity,
            dimension,
            field_path,
            message_zh,
            message_en,
            remediation_hint,
        });
    }
    Ok(out)
}

fn parse_string_list(val: &Value) -> Vec<String> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn lookup_val<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for &key in keys {
        if let Some(v) = obj.get(key) {
            return Some(v);
        }
    }
    None
}

fn lookup_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    lookup_val(obj, keys)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
}

fn lookup_bool(obj: &Map<String, Value>, keys: &[&str]) -> bool {
    lookup_val(obj, keys)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn extract_json_object_candidates(raw: &str) -> Vec<&str> {
    let mut fenced_json = Vec::new();
    let mut fenced_other = Vec::new();

    let mut pos = 0usize;
    while let Some(rel) = raw[pos..].find("```") {
        let fence_start = pos + rel;
        let after_ticks = fence_start + 3;
        let Some(nl_rel) = raw[after_ticks..].find('\n') else {
            break;
        };
        let lang = raw[after_ticks..after_ticks + nl_rel]
            .trim()
            .to_ascii_lowercase();
        let body_start = after_ticks + nl_rel + 1;
        let target = if lang == "json" {
            &mut fenced_json
        } else {
            &mut fenced_other
        };
        if let Some(close_rel) = raw[body_start..].find("```") {
            collect_balanced_objects(raw[body_start..body_start + close_rel].trim(), target);
            pos = body_start + close_rel + 3;
        } else {
            collect_balanced_objects(raw[body_start..].trim(), target);
            break;
        }
    }

    let mut raw_objects = Vec::new();
    collect_balanced_objects(raw, &mut raw_objects);

    let mut ordered = Vec::new();
    for slice in fenced_json
        .into_iter()
        .chain(fenced_other)
        .chain(raw_objects)
    {
        if !ordered.contains(&slice) {
            ordered.push(slice);
        }
    }
    ordered.sort_by_key(|s| {
        if s.contains("\"outcome\"") || s.contains("\"decision\"") {
            0u8
        } else {
            1u8
        }
    });
    ordered
}

fn collect_balanced_objects<'a>(input: &'a str, out: &mut Vec<&'a str>) {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' if depth > 0 => in_string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = start.take() {
                        out.push(&input[s..=i]);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}
