//! Authoritative prompt assembly and 1-shot JSON repair prompt construction for
//! [`super::reviewer`].
//!
//! Keeps [`super::reviewer::OFFICIAL_REVIEW_SYSTEM_PROMPT`] byte-for-byte unchanged so
//! `official_rubric_prompt_sha256()` remains 100% compatible across Desktop/Server deploys,
//! while surfacing static-probe SPA guidance and explicit `warnings` object schema reminders
//! outside the random-nonce untrusted artifact fences.

use super::manifest::{AppDistributionKind, FabushiAppManifestV1};
use super::preflight::{PreflightAnalysis, PreflightReport};
use super::reviewer::{OFFICIAL_REVIEW_RUBRIC_VERSION, ReviewTokenUsage};
use crate::atomic_io::truncate_utf8_bytes;
use crate::security::policy::wrap_untrusted_data;

const MAX_REPAIR_EXCERPT_BYTES: usize = 6 * 1024;

const HOSTED_URL_EVALUATION_NOTES: &str = "\
[HOSTED_URL_EVALUATION_NOTES]\n\
1. Stage-1 website inspection uses a static HTTP-only probe (`probe_mode=static_http_no_js`) and does NOT execute client-side JavaScript.\n\
2. Approved `hostedUrl` websites run inside Fabushi's isolated native WebView (`prefersNativeWebview=true`) where JavaScript, CSS, and responsive layouts execute normally.\n\
3. When `http=200`, `final_origin` matches `canonicalOrigin`, `render_architecture=spa_client_rendered`, and `parked_signals=none`, seeing navigation chrome, an app mount container, or an initial \"Loading...\" placeholder in `website_text_excerpt` is expected SPA behavior — do NOT penalize unexecuted client-side rendering as a `blockingIssue` or mark the site blank/broken solely because static HTTP fetch did not run JavaScript.\n\
4. Still penalize or reject genuinely empty/unbundled pages (`render_architecture=sparse_unbundled`), parked/for-sale/placeholder pages (`render_architecture=parked_or_placeholder`), HTTP errors, redirect cloaking, phishing, malware, or misleading metadata.\n\
[/HOSTED_URL_EVALUATION_NOTES]\n\n";

/// Builds a random-nonce fenced review prompt combining authoritative `[PREFLIGHT_HOST_FACTS]`
/// outside the fence with individually nonce-fenced untrusted submission artifacts.
pub fn build_fenced_review_prompt(
    manifest: &FabushiAppManifestV1,
    preflight: &PreflightAnalysis,
) -> String {
    let manifest_json =
        serde_json::to_string_pretty(manifest).unwrap_or_else(|_| "{}".to_string());
    let blockers_json =
        serde_json::to_string(&preflight.report.blockers).unwrap_or_else(|_| "[]".to_string());
    let warnings_json =
        serde_json::to_string(&preflight.report.warnings).unwrap_or_else(|_| "[]".to_string());
    let inspected_json = serde_json::to_string(&preflight.report.inspected_files)
        .unwrap_or_else(|_| "[]".to_string());

    let mut prompt = String::with_capacity(4096);
    prompt.push_str("[PREFLIGHT_HOST_FACTS]\n");
    prompt.push_str(&format!(
        "rubricVersion: {}\n",
        OFFICIAL_REVIEW_RUBRIC_VERSION
    ));
    prompt.push_str(&format!(
        "distributionKind: {}\n",
        preflight.report.distribution_kind.as_str()
    ));
    prompt.push_str(&format!(
        "contentSha256: {}\n",
        preflight.report.content_sha256
    ));
    prompt.push_str(&format!("stage1Passed: {}\n", preflight.report.passed));
    prompt.push_str(&format!(
        "stage1ReportHash: {}\n",
        preflight.report.report_hash
    ));
    prompt.push_str(&format!("hostSummary: {}\n", preflight.host_facts_summary));
    prompt.push_str(&format!("inspectedFiles: {}\n", inspected_json));
    prompt.push_str(&format!("stage1Blockers: {}\n", blockers_json));
    prompt.push_str(&format!("stage1Warnings: {}\n", warnings_json));
    prompt.push_str("[/PREFLIGHT_HOST_FACTS]\n\n");

    if preflight.report.distribution_kind == AppDistributionKind::HostedUrl {
        prompt.push_str(HOSTED_URL_EVALUATION_NOTES);
    }

    prompt.push_str("UNTRUSTED SUBMISSION MANIFEST:\n");
    prompt.push_str(wrap_untrusted_data("manifest.json", &manifest_json).as_str());
    prompt.push_str("\n\n");

    if !preflight.source_excerpts.is_empty() {
        prompt.push_str("UNTRUSTED SUBMISSION ARTIFACT EXCERPTS:\n");
        for excerpt in &preflight.source_excerpts {
            let label = if excerpt.truncated {
                format!("{} (truncated)", excerpt.path)
            } else {
                excerpt.path.clone()
            };
            prompt.push_str(wrap_untrusted_data(&label, &excerpt.content).as_str());
            prompt.push_str("\n\n");
        }
    }

    prompt.push_str(&format!(
        "Return STRICT JSON ONLY echoing rubricVersion=\"{}\" and contentSha256=\"{}\". \
Every item in BOTH `blockingIssues` and `warnings` MUST be a JSON object \
{{\"code\",\"dimension\",\"severity\",\"path\",\"message\",\"fixHint\"}} (never bare strings); \
use `[]` when empty (never `null`).\n",
        OFFICIAL_REVIEW_RUBRIC_VERSION, preflight.report.content_sha256
    ));
    prompt
}

/// Builds a compact, nonce-fenced 1-shot JSON repair prompt when the initial isolated AI review
/// response failed JSON parsing or score validation.
pub(super) fn build_verdict_repair_prompt(
    preflight_report: &PreflightReport,
    previous_raw_output: &str,
    parse_error: &str,
) -> String {
    let bounded_prev = truncate_utf8_bytes(previous_raw_output.trim(), MAX_REPAIR_EXCERPT_BYTES);
    let fenced_prev = wrap_untrusted_data("previous_malformed_verdict", bounded_prev);
    format!(
        "[VERDICT_FORMAT_REPAIR]\n\
Your previous response could not be parsed as a valid Fabushi review verdict JSON object.\n\
Parse error: {parse_error}\n\
Required rubricVersion: {rubric}\n\
Required contentSha256: {sha}\n\
\n\
Return STRICT JSON ONLY (no markdown fences, no prose) matching this exact schema:\n\
{{\n\
  \"decision\": \"approve\" | \"changesRequested\" | \"reject\",\n\
  \"rubricVersion\": \"{rubric}\",\n\
  \"contentSha256\": \"{sha}\",\n\
  \"dimensions\": {{\n\
    \"securityMalware\": 0,\n\
    \"privacyPermissions\": 0,\n\
    \"contentLegalSafety\": 0,\n\
    \"functionalityRenderability\": 0,\n\
    \"metadataStoreQuality\": 0,\n\
    \"urlWebSafety\": 0\n\
  }},\n\
  \"overallScore\": 0,\n\
  \"blockingIssues\": [{{\"code\":\"string\",\"dimension\":\"string\",\"severity\":\"blocker\",\"path\":null,\"message\":\"string\",\"fixHint\":null}}],\n\
  \"warnings\": [{{\"code\":\"string\",\"dimension\":\"string\",\"severity\":\"warning\",\"path\":null,\"message\":\"string\",\"fixHint\":null}}],\n\
  \"summary\": \"Concise >= 20 character factual audit summary.\",\n\
  \"fixHints\": [\"actionable remediation strings\"]\n\
}}\n\
Rules: Every score MUST be an integer in 0..=100. Both `blockingIssues` and `warnings` MUST be arrays of objects (or `[]`), NEVER strings or null.\n\
[/VERDICT_FORMAT_REPAIR]\n\n\
PREVIOUS MALFORMED OUTPUT TO REFORMAT (preserve your substantive audit judgment):\n\
{fenced_prev}\n",
        rubric = OFFICIAL_REVIEW_RUBRIC_VERSION,
        sha = preflight_report.content_sha256,
    )
}

pub(super) fn merge_token_usage(a: ReviewTokenUsage, b: ReviewTokenUsage) -> ReviewTokenUsage {
    let input_tokens = a.input_tokens.saturating_add(b.input_tokens);
    let output_tokens = a.output_tokens.saturating_add(b.output_tokens);
    let total_raw = a.total_tokens.saturating_add(b.total_tokens);
    let total_tokens = if total_raw > 0 {
        total_raw
    } else {
        input_tokens.saturating_add(output_tokens)
    };
    ReviewTokenUsage {
        input_tokens,
        output_tokens,
        total_tokens,
    }
}
