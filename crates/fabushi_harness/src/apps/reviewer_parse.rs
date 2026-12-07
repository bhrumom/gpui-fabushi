//! Resilient JSON extraction, flexible LLM verdict deserialization, 1-shot repair prompt
//! construction, and human-friendly error formatting for [`super::reviewer`].
//!
//! Accepts common non-fatal LLM formatting drift (string items in `warnings` / `blockingIssues`,
//! `null` arrays, snake_case aliases, leading/trailing prose around fenced JSON, finite float
//! scores) while normalizing strictly into canonical [`ReviewVerdict`] before deterministic
//! Rust post-guardrails and Ed25519 signing.

use serde_json::{Map, Value};

use super::reviewer::{
    ReviewDecision, ReviewDimensionScores, ReviewIssue, ReviewVerdict, ReviewerError,
};

const MAX_FRIENDLY_RAW_FALLBACK_CHARS: usize = 160;

/// Extracts candidate JSON objects from raw LLM output (checking fenced blocks first, then
/// brace-balanced top-level objects) and parses the first valid [`ReviewVerdict`].
pub(super) fn parse_verdict_from_raw_llm_output(raw: &str) -> Result<ReviewVerdict, ReviewerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ReviewerError::InvalidVerdictJson(
            "empty reviewer response".to_string(),
        ));
    }

    let candidates = extract_json_object_candidates(trimmed);
    if candidates.is_empty() {
        return Err(ReviewerError::InvalidVerdictJson(
            "no balanced JSON object found in reviewer response".to_string(),
        ));
    }

    let mut first_range_err: Option<ReviewerError> = None;
    let mut first_parse_err: Option<ReviewerError> = None;

    for candidate in candidates {
        let value: Value = match serde_json::from_str(candidate) {
            Ok(v) => v,
            Err(err) => {
                if first_parse_err.is_none() {
                    first_parse_err = Some(ReviewerError::InvalidVerdictJson(err.to_string()));
                }
                continue;
            }
        };
        match parse_verdict_value(&value) {
            Ok(verdict) => return Ok(verdict),
            Err(err @ ReviewerError::InvalidScoreRange) => {
                if first_range_err.is_none() {
                    first_range_err = Some(err);
                }
            }
            Err(err) => {
                if first_parse_err.is_none() {
                    first_parse_err = Some(err);
                }
            }
        }
    }

    if let Some(err) = first_range_err {
        return Err(err);
    }
    Err(first_parse_err.unwrap_or_else(|| {
        ReviewerError::InvalidVerdictJson("unable to parse JSON verdict object".to_string())
    }))
}

/// Converts a structured [`ReviewerError`] into a concise, plain-language message safe to show
/// directly inside the chat authorization card (never exposing raw serde line/column traces).
pub fn format_reviewer_error_friendly(err: &ReviewerError) -> String {
    match err {
        ReviewerError::Stage1Blocked { blocker_count } => format!(
            "安全预检发现 {blocker_count} 项阻断问题，未消耗本机 AI 额度，请先修复后再重试。"
        ),
        ReviewerError::ProviderUnavailable(_) => {
            "未检测到可用的本机 AI 模型或凭证已失效，请先前往「设置 → AI 模型」检查配置后再重试。"
                .to_string()
        }
        ReviewerError::InvalidVerdictJson(_) | ReviewerError::InvalidScoreRange => {
            "AI 审核模型返回的结果格式异常（已自动尝试修复仍未通过），请点击重试或切换其他模型后再试。"
                .to_string()
        }
        ReviewerError::SigningKeyUnavailable(_) => {
            "本机开发者签名密钥不可用，请检查系统钥匙串或 ~/.fabushi/keys 目录权限后重试。"
                .to_string()
        }
        ReviewerError::InvalidAttestation(_) => {
            "审核凭证已过期或签名校验未通过，请重新发起官方 AI 审核。".to_string()
        }
        ReviewerError::DriverFailed(msg) => format_review_error_message_friendly(msg),
        ReviewerError::Serde(_) => {
            "审核结果数据序列化异常，请点击重试。".to_string()
        }
    }
}

/// Converts an arbitrary raw review/submission error string into a concise, user-friendly message
/// suitable for inline chat cards and notifications.
pub fn format_review_error_message_friendly(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "审核流程遇到临时异常，请点击重试。".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();

    if lower.contains("not valid verdict json")
        || lower.contains("expected struct")
        || lower.contains("invalid type:")
        || lower.contains("out-of-range score")
        || lower.contains("eof while parsing")
        || lower.contains("missing field")
        || lower.contains("no balanced json object")
        || lower.contains("empty reviewer response")
    {
        return "AI 审核模型返回的结果格式异常（已自动尝试修复仍未通过），请点击重试或切换其他模型后再试。"
            .to_string();
    }
    if lower.contains("local_hermes")
        || lower.contains("no usable")
        || lower.contains("no configured llm")
        || lower.contains("provider is unavailable")
        || lower.contains("provider unavailable")
        || lower.contains("api key")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("authentication")
        || lower.contains("not initialized yet")
    {
        return "未检测到可用的本机 AI 模型或凭证已失效，请先前往「设置 → AI 模型」检查配置后再重试。"
            .to_string();
    }
    if lower.contains("rate limit")
        || lower.contains("429")
        || lower.contains("insufficient_quota")
        || lower.contains("quota exceeded")
        || lower.contains("insufficient balance")
        || lower.contains("billing")
    {
        return "本机 AI 模型额度不足或触发限流，请稍后重试或在设置中切换其他模型。".to_string();
    }
    if lower.contains("timed out confirming")
        || lower.contains("declined or timed out")
        || lower.contains("cancelled_by_user")
        || lower.contains("consentrequired")
        || lower.contains("approveonce consent is required")
    {
        return "已取消本次审核授权或等待确认超时，未消耗任何本机 AI 额度。".to_string();
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        return "连接 AI 审核模型或网络探测超时，请检查网络后点击重试。".to_string();
    }
    if lower.contains("duplicate_hosted_origin") || lower.contains("already listed") {
        return "该网站已在 Fabushi 应用商店上架，无需重复提交。".to_string();
    }
    if lower.contains("redirect_cloaking") || lower.contains("canonicalorigin") {
        return "网站发生了跨域名跳转，与提交的规范域名不一致，请确认最终网址后重试。".to_string();
    }
    if lower.contains("signing key") || lower.contains("keyfile") || lower.contains("keyring") {
        return "本机开发者签名密钥不可用，请检查系统钥匙串或 ~/.fabushi/keys 目录权限后重试。"
            .to_string();
    }
    if lower.contains("attestation") {
        return "审核凭证已过期或校验未通过，请重新发起官方 AI 审核。".to_string();
    }
    if lower.contains("stage-1 preflight") || lower.contains("preflight") {
        return "安全预检发现阻断问题，未消耗本机 AI 额度，请先修复后再重试。".to_string();
    }
    if lower.contains("empty content") {
        return "AI 审核模型返回了空内容，请点击重试或切换其他模型后再试。".to_string();
    }
    if lower.contains("reserved_namespace")
        || lower.contains("unverified_domain_ownership")
        || lower.contains("untrusted_publisher_key")
        || lower.contains("third_party_policy_violation")
        || lower.contains("403")
        || lower.contains("forbidden")
    {
        return "提交被应用商店策略拒绝（权限、命名空间或签名校验不符），请根据提示修改后再重新提交。"
            .to_string();
    }
    if lower.contains("archive_too_large") || lower.contains("413") {
        return "应用安装包体积超出商店限制，请精简资源后重新打包提交。".to_string();
    }
    if lower.contains("invalid_manifest")
        || lower.contains("manifest_archive_mismatch")
        || lower.contains("distribution_kind_mismatch")
        || lower.contains("empty_package")
        || lower.contains("400")
        || lower.contains("422")
    {
        return "提交的应用清单或安装包校验未通过，请让 AI 检查并修复问题后重新提交。".to_string();
    }
    if lower.contains("409") || lower.contains("conflict") {
        return "应用标识或版本与商店已有记录冲突，请调整标识或版本号后重新提交。".to_string();
    }
    if lower.contains("dns")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("network")
        || lower.contains("tls")
        || lower.contains("error sending request")
    {
        return "网络连接异常，暂时无法完成审核或上架请求，请检查网络或代理设置后重试。".to_string();
    }
    if lower.contains("500")
        || lower.contains("502")
        || lower.contains("503")
        || lower.contains("504")
        || lower.contains("upload")
        || lower.contains("submit")
    {
        return "提交至应用商店服务器失败，请稍后点击重试上架（无需重新消耗审核额度）。".to_string();
    }
    if lower.contains("at line ")
        || lower.contains("column ")
        || lower.contains("panicked")
        || lower.contains("serde")
    {
        return "审核流程遇到临时异常，请点击重试。".to_string();
    }

    let cleaned = trimmed
        .strip_prefix("reviewer error:")
        .or_else(|| trimmed.strip_prefix("AI review turn failed:"))
        .or_else(|| trimmed.strip_prefix("preflight error:"))
        .unwrap_or(trimmed)
        .trim();
    if cleaned.chars().count() <= MAX_FRIENDLY_RAW_FALLBACK_CHARS {
        cleaned.to_string()
    } else {
        let short: String = cleaned.chars().take(MAX_FRIENDLY_RAW_FALLBACK_CHARS).collect();
        format!("{short}…")
    }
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
        let Some(close_rel) = raw[body_start..].find("```") else {
            let body = raw[body_start..].trim();
            collect_balanced_objects(
                body,
                if lang == "json" {
                    &mut fenced_json
                } else {
                    &mut fenced_other
                },
            );
            break;
        };
        let body = raw[body_start..body_start + close_rel].trim();
        collect_balanced_objects(
            body,
            if lang == "json" {
                &mut fenced_json
            } else {
                &mut fenced_other
            },
        );
        pos = body_start + close_rel + 3;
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
        let has_decision = s.contains("\"decision\"") || s.contains("\"dimensions\"");
        if has_decision { 0u8 } else { 1u8 }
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
            b'"' => {
                if depth > 0 {
                    in_string = true;
                }
            }
            b'{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(s) = start.take() {
                            out.push(&input[s..=i]);
                        }
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn parse_verdict_value(value: &Value) -> Result<ReviewVerdict, ReviewerError> {
    let obj = value.as_object().ok_or_else(|| {
        ReviewerError::InvalidVerdictJson("expected top-level JSON object".to_string())
    })?;

    let decision_raw = lookup_str(obj, &["decision", "verdict", "result"]).ok_or_else(|| {
        ReviewerError::InvalidVerdictJson("missing string field `decision`".to_string())
    })?;
    let decision = parse_decision(&decision_raw)?;

    let rubric_version =
        lookup_str(obj, &["rubricVersion", "rubric_version"]).unwrap_or_default();
    let content_sha256 =
        lookup_str(obj, &["contentSha256", "content_sha256"]).unwrap_or_default();

    let dims_obj = lookup_value(
        obj,
        &["dimensions", "dimensionScores", "dimension_scores", "scores"],
    )
    .and_then(Value::as_object)
    .ok_or_else(|| {
        ReviewerError::InvalidVerdictJson("missing JSON object field `dimensions`".to_string())
    })?;
    let dimensions = parse_dimensions(dims_obj)?;

    let overall_score = match lookup_value(obj, &["overallScore", "overall_score", "overall"]) {
        Some(v) if !v.is_null() => parse_score_u8("overallScore", v)?,
        _ => dimensions.weighted_overall(),
    };

    let blocking_issues = match lookup_value(
        obj,
        &["blockingIssues", "blocking_issues", "blockers"],
    ) {
        Some(v) => parse_issue_list(v, "blocker", "reviewer.blocker")?,
        None => Vec::new(),
    };

    let warnings = match lookup_value(obj, &["warnings", "advisories", "notes"]) {
        Some(v) => parse_issue_list(v, "warning", "reviewer.warning")?,
        None => Vec::new(),
    };

    let summary = lookup_str(
        obj,
        &["summary", "auditSummary", "audit_summary", "rationale"],
    )
    .unwrap_or_default();

    let fix_hints = match lookup_value(
        obj,
        &["fixHints", "fix_hints", "recommendations", "suggestions"],
    ) {
        Some(v) => parse_fix_hints(v)?,
        None => Vec::new(),
    };

    Ok(ReviewVerdict {
        decision,
        rubric_version,
        content_sha256,
        dimensions,
        overall_score,
        blocking_issues,
        warnings,
        summary,
        fix_hints,
    })
}

fn parse_decision(raw: &str) -> Result<ReviewDecision, ReviewerError> {
    let normalized: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | ' '))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match normalized.as_str() {
        "approve" | "approved" | "pass" | "passed" => Ok(ReviewDecision::Approve),
        "changesrequested" | "needschanges" | "requestchanges" | "revise" => {
            Ok(ReviewDecision::ChangesRequested)
        }
        "reject" | "rejected" | "deny" | "denied" | "block" | "blocked" => {
            Ok(ReviewDecision::Reject)
        }
        _ => Err(ReviewerError::InvalidVerdictJson(format!(
            "unrecognized decision `{raw}`"
        ))),
    }
}

fn parse_dimensions(obj: &Map<String, Value>) -> Result<ReviewDimensionScores, ReviewerError> {
    Ok(ReviewDimensionScores {
        security_malware: parse_required_dimension(
            obj,
            "securityMalware",
            &["securityMalware", "security_malware", "security"],
        )?,
        privacy_permissions: parse_required_dimension(
            obj,
            "privacyPermissions",
            &["privacyPermissions", "privacy_permissions", "privacy"],
        )?,
        content_legal_safety: parse_required_dimension(
            obj,
            "contentLegalSafety",
            &[
                "contentLegalSafety",
                "content_legal_safety",
                "contentSafety",
                "content_safety",
            ],
        )?,
        functionality_renderability: parse_required_dimension(
            obj,
            "functionalityRenderability",
            &[
                "functionalityRenderability",
                "functionality_renderability",
                "functionality",
                "renderability",
            ],
        )?,
        metadata_store_quality: parse_required_dimension(
            obj,
            "metadataStoreQuality",
            &["metadataStoreQuality", "metadata_store_quality", "metadata"],
        )?,
        url_web_safety: parse_required_dimension(
            obj,
            "urlWebSafety",
            &["urlWebSafety", "url_web_safety", "webSafety", "urlSafety"],
        )?,
    })
}

fn parse_required_dimension(
    obj: &Map<String, Value>,
    canonical_name: &str,
    aliases: &[&str],
) -> Result<u8, ReviewerError> {
    let val = lookup_value(obj, aliases).ok_or_else(|| {
        ReviewerError::InvalidVerdictJson(format!(
            "missing dimension score `{canonical_name}`"
        ))
    })?;
    parse_score_u8(canonical_name, val)
}

fn parse_score_u8(field: &str, val: &Value) -> Result<u8, ReviewerError> {
    if let Some(u) = val.as_u64() {
        return if u <= 100 {
            Ok(u as u8)
        } else {
            Err(ReviewerError::InvalidScoreRange)
        };
    }
    if let Some(i) = val.as_i64() {
        return if (0..=100).contains(&i) {
            Ok(i as u8)
        } else {
            Err(ReviewerError::InvalidScoreRange)
        };
    }
    if let Some(f) = val.as_f64() {
        return if f.is_finite() && (0.0..=100.0).contains(&f) {
            Ok(f.round() as u8)
        } else {
            Err(ReviewerError::InvalidScoreRange)
        };
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            return if f.is_finite() && (0.0..=100.0).contains(&f) {
                Ok(f.round() as u8)
            } else {
                Err(ReviewerError::InvalidScoreRange)
            };
        }
    }
    Err(ReviewerError::InvalidVerdictJson(format!(
        "invalid numeric score for `{field}`"
    )))
}

fn parse_issue_list(
    val: &Value,
    default_severity: &str,
    default_code: &str,
) -> Result<Vec<ReviewIssue>, ReviewerError> {
    match val {
        Value::Null => Ok(Vec::new()),
        Value::String(_) | Value::Object(_) => {
            let mut out = Vec::new();
            if let Some(issue) = parse_single_issue(val, default_severity, default_code)? {
                out.push(issue);
            }
            Ok(out)
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(issue) = parse_single_issue(item, default_severity, default_code)? {
                    out.push(issue);
                }
            }
            Ok(out)
        }
        _ => Err(ReviewerError::InvalidVerdictJson(format!(
            "expected array of issues for `{default_severity}` list"
        ))),
    }
}

fn parse_single_issue(
    val: &Value,
    default_severity: &str,
    default_code: &str,
) -> Result<Option<ReviewIssue>, ReviewerError> {
    match val {
        Value::Null => Ok(None),
        Value::String(s) => {
            let msg = s.trim();
            if msg.is_empty() {
                return Ok(None);
            }
            Ok(Some(ReviewIssue {
                code: default_code.to_string(),
                dimension: "general".to_string(),
                severity: default_severity.to_string(),
                path: None,
                message: msg.to_string(),
                fix_hint: None,
            }))
        }
        Value::Object(map) => {
            let code = lookup_str(map, &["code", "id", "rule"])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_code.to_string());
            let dimension = lookup_str(map, &["dimension", "category", "rubricDimension"])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "general".to_string());
            let severity = lookup_str(map, &["severity", "level"])
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_severity.to_string());
            let path = lookup_str(map, &["path", "file", "location", "field"])
                .filter(|s| !s.is_empty());
            let fix_hint = lookup_str(
                map,
                &["fixHint", "fix_hint", "hint", "remediation", "suggestion"],
            )
            .filter(|s| !s.is_empty());
            let message = lookup_str(
                map,
                &[
                    "message",
                    "description",
                    "reason",
                    "detail",
                    "details",
                    "summary",
                    "title",
                    "issue",
                    "text",
                ],
            )
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if code != default_code {
                    Some(code.clone())
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                ReviewerError::InvalidVerdictJson(
                    "ReviewIssue object is missing `message`".to_string(),
                )
            })?;

            Ok(Some(ReviewIssue {
                code,
                dimension,
                severity,
                path,
                message,
                fix_hint,
            }))
        }
        _ => Err(ReviewerError::InvalidVerdictJson(
            "invalid ReviewIssue item type (expected string or object)".to_string(),
        )),
    }
}

fn parse_fix_hints(val: &Value) -> Result<Vec<String>, ReviewerError> {
    match val {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => {
            let t = s.trim();
            Ok(if t.is_empty() {
                Vec::new()
            } else {
                vec![t.to_string()]
            })
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(s) => {
                        let t = s.trim();
                        if !t.is_empty() {
                            out.push(t.to_string());
                        }
                    }
                    Value::Object(map) => {
                        if let Some(text) = lookup_str(
                            map,
                            &["message", "hint", "fixHint", "fix_hint", "description", "text"],
                        ) {
                            if !text.is_empty() {
                                out.push(text);
                            }
                        }
                    }
                    Value::Null => {}
                    _ => {
                        return Err(ReviewerError::InvalidVerdictJson(
                            "invalid item in `fixHints`".to_string(),
                        ));
                    }
                }
            }
            Ok(out)
        }
        _ => Err(ReviewerError::InvalidVerdictJson(
            "expected array of strings for `fixHints`".to_string(),
        )),
    }
}

fn lookup_value<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(v) = obj.get(*key) {
            return Some(v);
        }
    }
    None
}

fn lookup_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    lookup_value(obj, keys)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
}
