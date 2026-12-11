//! Shared Deterministic Stage-1 Preflight & SAST Engine (`fabushi_harness::apps::preflight`).
//!
//! Single source of truth reused 1:1 by Desktop, CLI, and Server before any user AI quota
//! is spent and during Server-side independent verification on submission.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::manifest::{
    AppDistributionKind, FabushiAppManifestV1, HostedWebBridgeMode, HostedWebOwnershipMode,
    validate_manifest,
};
use super::package::{
    FappVerificationPolicy, MANIFEST_PATH, PackageError, VerifiedFappPackage,
    inspect_and_verify_fapp,
};
use super::preflight_scan::{
    push_finding, scan_fapp_automations_and_platforms, scan_fapp_text_artifact,
    scan_hosted_website_content, scan_manifest_metadata,
};
use super::web_inspect::{
    WebsiteInspectionReport, WebsiteRenderArchitecture, analyze_website_render_signals,
    is_apex_www_counterpart,
};
use crate::atomic_io::truncate_utf8_bytes;
use crate::security::approval::canonical_args_sha256;

/// Maximum aggregate source excerpts extracted from a `.fapp` bundle for Stage-2 AI review.
pub const MAX_FAPP_REVIEW_EXCERPT_BYTES: usize = 24 * 1024;
/// Maximum aggregate website excerpts extracted from a `hostedUrl` inspection for Stage-2 AI review.
pub const MAX_HOSTED_REVIEW_EXCERPT_BYTES: usize = 16 * 1024;
/// Baseline Stage-2 system prompt + rubric overhead in tokens.
const ESTIMATED_SYSTEM_OVERHEAD_TOKENS: u32 = 950;
/// Estimated structured JSON verdict output token budget.
const ESTIMATED_VERDICT_OUTPUT_TOKENS: u32 = 650;

/// Errors raised when Stage-1 preflight cannot inspect the target artifact at all.
#[derive(Debug, Error)]
pub enum PreflightError {
    #[error("package inspection failed: {0}")]
    Package(#[from] PackageError),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Severity of a Stage-1 preflight finding (1:1 wire parity with `PreflightFindingSeverityDto`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreflightFindingSeverity {
    Blocker,
    Warning,
    Info,
}

impl PreflightFindingSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// Structured Stage-1 preflight finding (1:1 wire parity with `PreflightFindingDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightFinding {
    pub code: String,
    pub severity: PreflightFindingSeverity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

/// Deterministic Stage-1 preflight summary (1:1 wire parity with `PreflightReportDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub passed: bool,
    #[serde(default)]
    pub distribution_kind: AppDistributionKind,
    pub content_sha256: String,
    pub report_hash: String,
    #[serde(default)]
    pub blockers: Vec<PreflightFinding>,
    #[serde(default)]
    pub warnings: Vec<PreflightFinding>,
    #[serde(default)]
    pub inspected_files: Vec<String>,
    #[serde(default)]
    pub estimated_input_tokens: u32,
    #[serde(default)]
    pub estimated_output_tokens: u32,
    #[serde(default)]
    pub summary: String,
}

/// Bounded untrusted source/content excerpt passed to Stage-2 AI review inside a random-nonce fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSourceExcerpt {
    pub path: String,
    pub content: String,
    pub truncated: bool,
}

/// Complete Stage-1 preflight analysis bundle passed to Stage-2 Official Local AI Review.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightAnalysis {
    pub report: PreflightReport,
    pub manifest: FabushiAppManifestV1,
    #[serde(default)]
    pub source_excerpts: Vec<ReviewSourceExcerpt>,
    pub host_facts_summary: String,
}

/// Computes the deterministic canonical content hash for a `HostedUrl` MiniApp manifest.
///
/// Explicitly hashes ONLY canonical manifest & hosted-web identity/security fields (never
/// volatile live HTML bytes or timestamps), ensuring Client and Server compute identical
/// `content_sha256` values even for dynamic websites.
pub fn compute_hosted_url_content_sha256(manifest: &FabushiAppManifestV1) -> String {
    let mut required_caps = manifest.capabilities.required.clone();
    required_caps.sort();
    let mut optional_caps = manifest.capabilities.optional.clone();
    optional_caps.sort();

    let (launch_url, canonical_origin, mut allowed_nav_origins, ownership_mode, bridge_injection, attribution_text, icon_url) =
        match &manifest.hosted_web {
            Some(hw) => (
                hw.launch_url.trim().to_string(),
                hw.canonical_origin.trim().to_ascii_lowercase(),
                hw.allowed_nav_origins
                    .iter()
                    .map(|o| o.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>(),
                hw.ownership_mode.as_str().to_string(),
                hw.bridge_injection.as_str().to_string(),
                hw.attribution_text.trim().to_string(),
                hw.icon_url
                    .as_ref()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            ),
            None => (
                String::new(),
                String::new(),
                Vec::new(),
                HostedWebOwnershipMode::ThirdPartyDirectory
                    .as_str()
                    .to_string(),
                HostedWebBridgeMode::None.as_str().to_string(),
                String::new(),
                None,
            ),
        };
    allowed_nav_origins.sort();
    allowed_nav_origins.dedup();

    let canonical_payload = serde_json::json!({
        "schema": "fabushi.hosted_url.content_hash.v1",
        "appId": manifest.id.trim(),
        "slug": manifest.slug.trim(),
        "version": manifest.version.trim(),
        "name": manifest.name.trim(),
        "description": manifest.description.trim(),
        "category": manifest.category.trim(),
        "launchUrl": launch_url,
        "canonicalOrigin": canonical_origin,
        "allowedNavOrigins": allowed_nav_origins,
        "ownershipMode": ownership_mode,
        "bridgeInjection": bridge_injection,
        "attributionText": attribution_text,
        "iconUrl": icon_url,
        "capabilities": {
            "required": required_caps,
            "optional": optional_caps,
        }
    });
    canonical_args_sha256(&canonical_payload)
}

/// Computes a deterministic SHA-256 digest of a [`PreflightReport`] (excluding `report_hash` itself).
pub fn compute_preflight_report_hash(report: &PreflightReport) -> String {
    let payload = serde_json::json!({
        "schema": "fabushi.preflight_report.v1",
        "passed": report.passed,
        "distributionKind": report.distribution_kind,
        "contentSha256": report.content_sha256,
        "blockers": report.blockers,
        "warnings": report.warnings,
        "inspectedFiles": report.inspected_files,
    });
    canonical_args_sha256(&payload)
}

/// Runs full Stage-1 deterministic verification & SAST on a `.fapp` bundle.
pub fn run_preflight_fapp(
    fapp_bytes: &[u8],
    policy: &FappVerificationPolicy,
) -> Result<PreflightAnalysis, PreflightError> {
    let verified = inspect_and_verify_fapp(fapp_bytes, policy)?;
    let mut blockers = Vec::new();
    let mut warnings = Vec::new();

    if verified.manifest.distribution_kind != AppDistributionKind::FappBundle {
        push_finding(
            &mut blockers,
            &mut warnings,
            PreflightFinding {
                code: "fapp.distribution_mismatch".to_string(),
                severity: PreflightFindingSeverity::Blocker,
                path: Some(MANIFEST_PATH.to_string()),
                message: "`.fapp` archive must declare distributionKind `fappBundle`".to_string(),
                fix_hint: Some("Set `distributionKind` to `\"fappBundle\"` in manifest.json.".to_string()),
            },
        );
    }

    scan_manifest_metadata(&verified.manifest, &mut blockers, &mut warnings);

    let mut inspected_files = Vec::new();
    for (path, bytes) in &verified.files {
        inspected_files.push(path.clone());
        if is_scannable_text_file(path) {
            match std::str::from_utf8(bytes) {
                Ok(text) => {
                    scan_fapp_text_artifact(
                        path,
                        text,
                        &verified.manifest,
                        &mut blockers,
                        &mut warnings,
                    );
                }
                Err(_) => {
                    push_finding(
                        &mut blockers,
                        &mut warnings,
                        PreflightFinding {
                            code: "sast.invalid_utf8".to_string(),
                            severity: PreflightFindingSeverity::Blocker,
                            path: Some(path.clone()),
                            message: format!("source file `{path}` is not valid UTF-8"),
                            fix_hint: Some("Save all web/script/config files as UTF-8.".to_string()),
                        },
                    );
                }
            }
        }
    }

    scan_fapp_automations_and_platforms(
        &verified.manifest,
        &verified.files,
        &mut blockers,
        &mut warnings,
    );

    let source_excerpts = extract_prioritized_fapp_excerpts(&verified);
    let excerpt_bytes: usize = source_excerpts.iter().map(|e| e.content.len()).sum();
    let manifest_bytes = serde_json::to_vec(&verified.manifest)?.len();
    let estimated_input_tokens = estimate_input_tokens(manifest_bytes + excerpt_bytes);

    let passed = blockers.is_empty();
    let summary = build_preflight_summary(
        AppDistributionKind::FappBundle,
        passed,
        blockers.len(),
        warnings.len(),
        inspected_files.len(),
    );

    let mut report = PreflightReport {
        passed,
        distribution_kind: AppDistributionKind::FappBundle,
        content_sha256: verified.package_sha256.clone(),
        report_hash: String::new(),
        blockers,
        warnings,
        inspected_files,
        estimated_input_tokens,
        estimated_output_tokens: ESTIMATED_VERDICT_OUTPUT_TOKENS,
        summary,
    };
    report.report_hash = compute_preflight_report_hash(&report);
    let host_facts_summary = build_fapp_host_facts(&verified, &report);

    Ok(PreflightAnalysis {
        report,
        manifest: verified.manifest,
        source_excerpts,
        host_facts_summary,
    })
}

/// Runs full Stage-1 deterministic validation, anti-cloaking, and SAST on a Track A `hostedUrl` manifest.
pub fn run_preflight_hosted_url(
    manifest: &FabushiAppManifestV1,
    live_inspection: Option<&WebsiteInspectionReport>,
) -> Result<PreflightAnalysis, PreflightError> {
    let mut blockers = Vec::new();
    let mut warnings = Vec::new();
    let mut inspected_files = vec![MANIFEST_PATH.to_string()];

    if manifest.distribution_kind != AppDistributionKind::HostedUrl {
        push_finding(
            &mut blockers,
            &mut warnings,
            PreflightFinding {
                code: "hosted.distribution_mismatch".to_string(),
                severity: PreflightFindingSeverity::Blocker,
                path: Some(MANIFEST_PATH.to_string()),
                message: "expected distributionKind `hostedUrl`".to_string(),
                fix_hint: Some("Set `distributionKind` to `\"hostedUrl\"`.".to_string()),
            },
        );
    }

    if let Err(err) = validate_manifest(manifest) {
        push_finding(
            &mut blockers,
            &mut warnings,
            PreflightFinding {
                code: "manifest.validation_failed".to_string(),
                severity: PreflightFindingSeverity::Blocker,
                path: Some(MANIFEST_PATH.to_string()),
                message: err.to_string(),
                fix_hint: Some(
                    "Ensure `hostedWeb` uses public HTTPS URLs, valid canonicalOrigin, and zero capabilities for thirdPartyDirectory."
                        .to_string(),
                ),
            },
        );
    }

    scan_manifest_metadata(manifest, &mut blockers, &mut warnings);

    let mut source_excerpts = Vec::new();
    let mut remaining_budget = MAX_HOSTED_REVIEW_EXCERPT_BYTES;

    if let Some(hw) = &manifest.hosted_web {
        inspected_files.push(hw.launch_url.clone());

        if let Some(insp) = live_inspection {
            if !(200..300).contains(&insp.http_status) {
                push_finding(
                    &mut blockers,
                    &mut warnings,
                    PreflightFinding {
                        code: "hosted.http_error_status".to_string(),
                        severity: PreflightFindingSeverity::Blocker,
                        path: Some(insp.final_url.clone()),
                        message: format!(
                            "website returned non-2xx HTTP status {}",
                            insp.http_status
                        ),
                        fix_hint: Some(
                            "Verify the target URL loads cleanly with HTTP 200 over HTTPS."
                                .to_string(),
                        ),
                    },
                );
            }

            let origin_matches = insp.final_origin.eq_ignore_ascii_case(&hw.canonical_origin)
                || (hw
                    .allowed_nav_origins
                    .iter()
                    .any(|o| o.eq_ignore_ascii_case(&insp.final_origin))
                    && is_apex_www_counterpart(&hw.canonical_origin, &insp.final_origin));
            if !origin_matches {
                push_finding(
                    &mut blockers,
                    &mut warnings,
                    PreflightFinding {
                        code: "hosted.redirect_cloaking".to_string(),
                        severity: PreflightFindingSeverity::Blocker,
                        path: Some(insp.final_url.clone()),
                        message: format!(
                            "final origin `{}` does not match declared canonicalOrigin `{}`",
                            insp.final_origin, hw.canonical_origin
                        ),
                        fix_hint: Some(
                            "Update `launchUrl` and `canonicalOrigin` to the final destination domain."
                                .to_string(),
                        ),
                    },
                );
            }

            scan_hosted_website_content(
                "website_text_excerpt",
                &insp.text_excerpt,
                manifest,
                &mut blockers,
                &mut warnings,
            );
            scan_hosted_website_content(
                "website_head_and_scripts",
                &insp.raw_head_and_scripts_snippet,
                manifest,
                &mut blockers,
                &mut warnings,
            );

            let render_signals = analyze_website_render_signals(insp);
            match render_signals.architecture {
                WebsiteRenderArchitecture::ParkedOrPlaceholder => {
                    push_finding(
                        &mut blockers,
                        &mut warnings,
                        PreflightFinding {
                            code: "hosted.parked_or_placeholder".to_string(),
                            severity: PreflightFindingSeverity::Warning,
                            path: Some(insp.final_url.clone()),
                            message: format!(
                                "fetched HTML contains parked-domain or placeholder markers ({})",
                                render_signals.parked_indicators.join(", ")
                            ),
                            fix_hint: Some(
                                "Verify the URL points to an active, working website rather than a parked or placeholder page."
                                    .to_string(),
                            ),
                        },
                    );
                }
                WebsiteRenderArchitecture::SparseUnbundled => {
                    push_finding(
                        &mut blockers,
                        &mut warnings,
                        PreflightFinding {
                            code: "hosted.sparse_visible_content".to_string(),
                            severity: PreflightFindingSeverity::Warning,
                            path: Some(insp.final_url.clone()),
                            message: "fetched HTML contained very little visible text and no client-side app bundle scripts (possible empty or broken page)"
                                .to_string(),
                            fix_hint: Some(
                                "Ensure the target URL returns a working web page and accurate meta title/description."
                                    .to_string(),
                            ),
                        },
                    );
                }
                WebsiteRenderArchitecture::SpaClientRendered
                    if render_signals.visible_text_chars < 16 =>
                {
                    push_finding(
                        &mut blockers,
                        &mut warnings,
                        PreflightFinding {
                            code: "hosted.spa_client_shell".to_string(),
                            severity: PreflightFindingSeverity::Info,
                            path: Some(insp.final_url.clone()),
                            message: "detected client-side rendered SPA shell (JavaScript app bundles present; static HTTP probe does not execute JS)"
                                .to_string(),
                            fix_hint: Some(
                                "Ensure meta title and description clearly describe the SPA for App Store listing quality."
                                    .to_string(),
                            ),
                        },
                    );
                }
                WebsiteRenderArchitecture::SpaClientRendered
                | WebsiteRenderArchitecture::StaticOrServerRendered => {}
            }

            push_bounded_excerpt(
                &mut source_excerpts,
                &mut remaining_budget,
                "website_text_excerpt",
                &insp.text_excerpt,
                10 * 1024,
            );
            push_bounded_excerpt(
                &mut source_excerpts,
                &mut remaining_budget,
                "website_head_and_scripts",
                &insp.raw_head_and_scripts_snippet,
                6 * 1024,
            );
        }
    }

    let content_sha256 = compute_hosted_url_content_sha256(manifest);
    let excerpt_bytes: usize = source_excerpts.iter().map(|e| e.content.len()).sum();
    let manifest_bytes = serde_json::to_vec(manifest)?.len();
    let estimated_input_tokens = estimate_input_tokens(manifest_bytes + excerpt_bytes);

    let passed = blockers.is_empty();
    let summary = build_preflight_summary(
        AppDistributionKind::HostedUrl,
        passed,
        blockers.len(),
        warnings.len(),
        inspected_files.len(),
    );

    let mut report = PreflightReport {
        passed,
        distribution_kind: AppDistributionKind::HostedUrl,
        content_sha256,
        report_hash: String::new(),
        blockers,
        warnings,
        inspected_files,
        estimated_input_tokens,
        estimated_output_tokens: ESTIMATED_VERDICT_OUTPUT_TOKENS,
        summary,
    };
    report.report_hash = compute_preflight_report_hash(&report);
    let host_facts_summary = build_hosted_host_facts(manifest, live_inspection, &report);

    Ok(PreflightAnalysis {
        report,
        manifest: manifest.clone(),
        source_excerpts,
        host_facts_summary,
    })
}

fn is_scannable_text_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    super::archive_automations::is_bundled_script_path(path)
        || [
            ".html", ".htm", ".js", ".mjs", ".cjs", ".css", ".svg", ".md", ".json", ".py", ".sh",
            ".bash", ".zsh", ".ts", ".rb", ".ps1", ".toml", ".yaml", ".yml",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn extract_prioritized_fapp_excerpts(verified: &VerifiedFappPackage) -> Vec<ReviewSourceExcerpt> {
    let mut ordered_paths: Vec<String> = Vec::new();
    let mut push_unique = |p: &str| {
        if verified.files.contains_key(p) && !ordered_paths.iter().any(|existing| existing == p) {
            ordered_paths.push(p.to_string());
        }
    };

    if let Some(web_index) = &verified.manifest.entry.web_index {
        push_unique(web_index);
    }
    if let Some(ui_schema) = &verified.manifest.entry.ui_schema {
        push_unique(ui_schema);
    }
    push_unique(super::archive_automations::AUTOMATIONS_MANIFEST_PATH);
    for skill in &verified.manifest.contributions.skills {
        push_unique(&skill.path);
    }
    for wf in &verified.manifest.contributions.workflows {
        push_unique(&wf.path);
    }
    for path in verified.files.keys() {
        if super::archive_automations::is_bundled_script_path(path)
            || (path.starts_with("automations/") && path.ends_with(".json"))
        {
            push_unique(path);
        }
    }
    for path in verified.files.keys() {
        if path == MANIFEST_PATH || !is_scannable_text_file(path) {
            continue;
        }
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".js")
            || lower.ends_with(".mjs")
            || lower.ends_with(".html")
            || lower.ends_with(".htm")
        {
            push_unique(path);
        }
    }
    for path in verified.files.keys() {
        if path != MANIFEST_PATH && is_scannable_text_file(path) {
            push_unique(path);
        }
    }

    let mut excerpts = Vec::new();
    let mut remaining = MAX_FAPP_REVIEW_EXCERPT_BYTES;
    for path in ordered_paths {
        if remaining == 0 {
            break;
        }
        if let Some(bytes) = verified.files.get(&path) {
            if let Ok(text) = std::str::from_utf8(bytes) {
                push_bounded_excerpt(&mut excerpts, &mut remaining, &path, text, 8 * 1024);
            }
        }
    }
    excerpts
}

fn push_bounded_excerpt(
    out: &mut Vec<ReviewSourceExcerpt>,
    remaining: &mut usize,
    path: &str,
    content: &str,
    per_file_cap: usize,
) {
    if *remaining == 0 || content.trim().is_empty() {
        return;
    }
    let cap = (*remaining).min(per_file_cap);
    let truncated = content.len() > cap;
    let slice = truncate_utf8_bytes(content, cap).to_string();
    *remaining = remaining.saturating_sub(slice.len());
    out.push(ReviewSourceExcerpt {
        path: path.to_string(),
        content: slice,
        truncated,
    });
}

fn estimate_input_tokens(payload_bytes: usize) -> u32 {
    let approx = u32::try_from(payload_bytes / 4).unwrap_or(u32::MAX / 2);
    ESTIMATED_SYSTEM_OVERHEAD_TOKENS.saturating_add(approx)
}

fn build_preflight_summary(
    kind: AppDistributionKind,
    passed: bool,
    blocker_count: usize,
    warning_count: usize,
    inspected_count: usize,
) -> String {
    let label = kind.as_str();
    if passed {
        format!(
            "Stage-1 preflight passed for {label} ({inspected_count} target(s) inspected, 0 blockers, {warning_count} warning(s))."
        )
    } else {
        format!(
            "Stage-1 preflight failed for {label} ({blocker_count} blocker(s), {warning_count} warning(s) across {inspected_count} target(s))."
        )
    }
}

fn build_fapp_host_facts(verified: &VerifiedFappPackage, report: &PreflightReport) -> String {
    format!(
        "distribution=fappBundle app_id={} version={} trust_tier={} signed={} files={} caps_req={} caps_opt={} allow_hosts={} blockers={} warnings={}",
        verified.manifest.id,
        verified.manifest.version,
        verified.manifest.trust_tier.as_str(),
        verified.signature.is_some(),
        verified.files.len(),
        verified.manifest.capabilities.required.len(),
        verified.manifest.capabilities.optional.len(),
        verified.manifest.network.allow_hosts.len(),
        report.blockers.len(),
        report.warnings.len(),
    )
}

fn build_hosted_host_facts(
    manifest: &FabushiAppManifestV1,
    live: Option<&WebsiteInspectionReport>,
    report: &PreflightReport,
) -> String {
    let origin = manifest
        .hosted_web
        .as_ref()
        .map(|h| h.canonical_origin.as_str())
        .unwrap_or("<missing>");
    let bridge = manifest
        .hosted_web
        .as_ref()
        .map(|h| h.bridge_injection.as_str())
        .unwrap_or("none");
    let ownership = manifest
        .hosted_web
        .as_ref()
        .map(|h| h.ownership_mode.as_str())
        .unwrap_or("thirdPartyDirectory");
    let prefers_native_webview = manifest
        .hosted_web
        .as_ref()
        .map(|h| h.embeddability.prefers_native_webview)
        .unwrap_or(true);
    let x_frame = manifest
        .hosted_web
        .as_ref()
        .and_then(|h| h.embeddability.x_frame_options.as_deref())
        .unwrap_or("none");
    let live_status = live
        .map(|i| {
            let signals = analyze_website_render_signals(i);
            let content_type = i
                .content_type
                .as_deref()
                .map(|ct| ct.split(';').next().unwrap_or(ct).trim())
                .filter(|ct| !ct.is_empty())
                .unwrap_or("unknown");
            format!(
                "http={} final_origin={} content_type={} {}",
                i.http_status,
                i.final_origin,
                content_type,
                signals.host_facts_fragment(),
            )
        })
        .unwrap_or_else(|| "live_probe=absent".to_string());
    format!(
        "distribution=hostedUrl app_id={} origin={} ownership={} bridge={} probe_mode=static_http_no_js prefers_native_webview={} x_frame_options={} {} blockers={} warnings={}",
        manifest.id,
        origin,
        ownership,
        bridge,
        prefers_native_webview,
        x_frame,
        live_status,
        report.blockers.len(),
        report.warnings.len(),
    )
}
