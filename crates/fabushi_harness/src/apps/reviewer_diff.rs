//! Diff-Aware Official Local AI Review (`fabushi_harness::apps::reviewer`).
//!
//! Supplies compact file-level unified diffs and authoritative Permission Diff Gate facts to the
//! exact same isolated zero-tool AI review driver, official compiled rubric, deterministic Rust
//! score thresholds, and Ed25519 attestation signer used by `run_official_local_ai_review`.

use ed25519_dalek::SigningKey;

use super::manifest::FabushiAppManifestV1;
use super::preflight::PreflightAnalysis;
use super::repo::MiniAppUpgradeDiffReport;
use super::reviewer::{
    AppReviewAiDriver, LocalAiReviewAttestation, OFFICIAL_REVIEW_RUBRIC_VERSION,
    OFFICIAL_REVIEW_SYSTEM_PROMPT, ReviewerError, parse_and_enforce_verdict,
    sign_review_attestation,
};
use crate::atomic_io::truncate_utf8_bytes;
use crate::security::policy::wrap_untrusted_data;

/// Aggregate byte budget for untrusted unified diffs embedded in a diff-aware AI review prompt.
const MAX_DIFF_REVIEW_PROMPT_BYTES: usize = 16 * 1024;
/// Per-file cap for a single changed file's unified diff excerpt inside the prompt.
const MAX_PER_FILE_DIFF_PROMPT_BYTES: usize = 6 * 1024;

/// Builds a random-nonce fenced user prompt for Diff-Aware Official AI Review.
///
/// Keeps all authoritative Stage-1 preflight and permission-diff facts outside untrusted fences,
/// while fencing the manifest and bounded changed-file unified diffs with `nonce` (or a fresh
/// 128-bit CSPRNG nonce when `nonce` is empty) so minor updates spend far fewer AI tokens.
pub fn build_diff_aware_review_user_prompt(
    analysis: &PreflightAnalysis,
    diff: &MiniAppUpgradeDiffReport,
    nonce: &str,
) -> String {
    let manifest_json =
        serde_json::to_string_pretty(&analysis.manifest).unwrap_or_else(|_| "{}".to_string());
    let blockers_json =
        serde_json::to_string(&analysis.report.blockers).unwrap_or_else(|_| "[]".to_string());
    let warnings_json =
        serde_json::to_string(&analysis.report.warnings).unwrap_or_else(|_| "[]".to_string());
    let inspected_json = serde_json::to_string(&analysis.report.inspected_files)
        .unwrap_or_else(|_| "[]".to_string());
    let added_json = serde_json::to_string(&diff.added_files).unwrap_or_else(|_| "[]".to_string());
    let modified_json =
        serde_json::to_string(&diff.modified_files).unwrap_or_else(|_| "[]".to_string());
    let removed_json =
        serde_json::to_string(&diff.removed_files).unwrap_or_else(|_| "[]".to_string());
    let perm_diff_json = diff
        .permission_diff
        .as_ref()
        .and_then(|p| serde_json::to_string(p).ok())
        .unwrap_or_else(|| "null".to_string());

    let mut prompt = String::with_capacity(4096);
    prompt.push_str("[PREFLIGHT_HOST_FACTS]\n");
    prompt.push_str("reviewMode: diffAwareUpgrade\n");
    prompt.push_str(&format!("rubricVersion: {OFFICIAL_REVIEW_RUBRIC_VERSION}\n"));
    prompt.push_str(&format!(
        "distributionKind: {}\n",
        analysis.report.distribution_kind.as_str()
    ));
    prompt.push_str(&format!("contentSha256: {}\n", analysis.report.content_sha256));
    prompt.push_str(&format!("stage1Passed: {}\n", analysis.report.passed));
    prompt.push_str(&format!("stage1ReportHash: {}\n", analysis.report.report_hash));
    prompt.push_str(&format!("hostSummary: {}\n", analysis.host_facts_summary));
    prompt.push_str(&format!("inspectedFiles: {inspected_json}\n"));
    prompt.push_str(&format!("stage1Blockers: {blockers_json}\n"));
    prompt.push_str(&format!("stage1Warnings: {warnings_json}\n"));
    prompt.push_str(&format!("oldTreeSha256: {}\n", diff.old_tree_sha256));
    prompt.push_str(&format!("newTreeSha256: {}\n", diff.new_tree_sha256));
    prompt.push_str(&format!("diffAddedFiles: {added_json}\n"));
    prompt.push_str(&format!("diffModifiedFiles: {modified_json}\n"));
    prompt.push_str(&format!("diffRemovedFiles: {removed_json}\n"));
    prompt.push_str(&format!(
        "diffLineDelta: +{} / -{}\n",
        diff.total_lines_added, diff.total_lines_removed
    ));
    prompt.push_str(&format!("permissionDiff: {perm_diff_json}\n"));
    prompt.push_str("[/PREFLIGHT_HOST_FACTS]\n\n");

    prompt.push_str("UNTRUSTED SUBMISSION MANIFEST:\n");
    prompt.push_str(&fence_untrusted_with_optional_nonce(
        "manifest.json",
        &manifest_json,
        nonce,
    ));
    prompt.push_str("\n\n");

    prompt.push_str("UNTRUSTED UPGRADE DIFFS:\n");
    if diff.files.is_empty() {
        prompt.push_str("(no changed files between previous and candidate revision trees)\n\n");
    } else {
        let mut remaining = MAX_DIFF_REVIEW_PROMPT_BYTES;
        for file_diff in &diff.files {
            if remaining == 0 {
                prompt.push_str("... [additional file diffs omitted due to prompt token budget]\n\n");
                break;
            }
            let body = if file_diff.is_binary {
                format!(
                    "[binary {:?} file: oldSha256={:?}, newSha256={:?}]",
                    file_diff.kind, file_diff.old_sha256, file_diff.new_sha256
                )
            } else if let Some(unified) = &file_diff.unified_diff {
                let cap = remaining.min(MAX_PER_FILE_DIFF_PROMPT_BYTES);
                if unified.len() > cap {
                    let mut slice = truncate_utf8_bytes(unified, cap).to_string();
                    slice.push_str("\n... [diff truncated for review budget]");
                    slice
                } else {
                    unified.clone()
                }
            } else {
                format!("[{:?} file with empty diff]", file_diff.kind)
            };
            remaining = remaining.saturating_sub(body.len());
            let source = format!("diff:{}", file_diff.path);
            prompt.push_str(&fence_untrusted_with_optional_nonce(&source, &body, nonce));
            prompt.push_str("\n\n");
        }
    }

    prompt.push_str(&format!(
        "Return STRICT JSON ONLY echoing rubricVersion=\"{}\" and contentSha256=\"{}\".\n",
        OFFICIAL_REVIEW_RUBRIC_VERSION, analysis.report.content_sha256
    ));
    prompt
}

/// Runs the isolated Official Local AI Reviewer Bot in diff-aware mode and returns a canonically
/// signed [`LocalAiReviewAttestation`].
///
/// Enforces the exact same fail-closed Stage-1 preflight gate, zero-tool driver boundary,
/// official compiled rubric, deterministic Rust post-guardrails, and Ed25519 attestation signing
/// as [`super::reviewer::run_official_local_ai_review`].
pub async fn run_official_ai_review_with_diff(
    driver: &dyn AppReviewAiDriver,
    manifest: &FabushiAppManifestV1,
    preflight: &PreflightAnalysis,
    diff: &MiniAppUpgradeDiffReport,
    signing_key: &SigningKey,
    client_version: &str,
) -> Result<LocalAiReviewAttestation, ReviewerError> {
    if !preflight.report.passed || !preflight.report.blockers.is_empty() {
        return Err(ReviewerError::Stage1Blocked {
            blocker_count: preflight.report.blockers.len().max(1),
        });
    }

    let mut nonce_bytes = [0u8; 16];
    getrandom::getrandom(&mut nonce_bytes).unwrap_or_else(|_| {
        let fallback = uuid::Uuid::new_v4();
        nonce_bytes.copy_from_slice(fallback.as_bytes());
    });
    let nonce = hex::encode(nonce_bytes);

    let effective_analysis;
    let analysis_ref = if &preflight.manifest == manifest {
        preflight
    } else {
        effective_analysis = PreflightAnalysis {
            manifest: manifest.clone(),
            ..preflight.clone()
        };
        &effective_analysis
    };

    let user_prompt = build_diff_aware_review_user_prompt(analysis_ref, diff, &nonce);
    let completion = driver
        .complete_isolated_review(OFFICIAL_REVIEW_SYSTEM_PROMPT, &user_prompt)
        .await?;
    let verdict = parse_and_enforce_verdict(&completion.raw_text, &preflight.report)?;

    Ok(sign_review_attestation(
        &preflight.report,
        verdict,
        completion.provider_name,
        completion.model_id,
        completion.token_usage,
        client_version,
        signing_key,
    ))
}

fn fence_untrusted_with_optional_nonce(source: &str, content: &str, raw_nonce: &str) -> String {
    let clean_nonce: String = raw_nonce
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(64)
        .collect();
    if clean_nonce.is_empty() {
        return wrap_untrusted_data(source, content).rendered;
    }

    let clean_source: String = source
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '\'' | '<' | '>') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string();
    let clean_source = if clean_source.is_empty() {
        "external".to_string()
    } else {
        clean_source
    };

    let open_marker = format!("<untrusted_data_{clean_nonce}");
    let close_marker = format!("</untrusted_data_{clean_nonce}");
    let sanitized = escape_marker_ci(
        &escape_marker_ci(content, &close_marker, "&lt;/untrusted_data_escaped"),
        &open_marker,
        "&lt;untrusted_data_escaped",
    );
    format!(
        "<untrusted_data_{clean_nonce} source=\"{clean_source}\" trust=\"untrusted\">\n\
         {sanitized}\n\
         </untrusted_data_{clean_nonce}>"
    )
}

fn escape_marker_ci(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    let lower_input = input.to_ascii_lowercase();
    let lower_needle = needle.to_ascii_lowercase();
    if !lower_input.contains(&lower_needle) {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len() + 16);
    let mut cursor = 0usize;
    while let Some(rel_idx) = lower_input[cursor..].find(&lower_needle) {
        let match_start = cursor + rel_idx;
        out.push_str(&input[cursor..match_start]);
        out.push_str(replacement);
        cursor = match_start + needle.len();
    }
    out.push_str(&input[cursor..]);
    out
}
