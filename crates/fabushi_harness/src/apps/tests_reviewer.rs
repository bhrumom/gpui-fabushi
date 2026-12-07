use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::security::approval::ApprovalLedger;
use crate::storage::FabushiStateDb;

struct SequenceReviewDriver {
    responses: Vec<String>,
    calls: AtomicUsize,
    prompts: Mutex<Vec<String>>,
}

impl SequenceReviewDriver {
    fn new(responses: Vec<String>) -> Self {
        Self {
            responses,
            calls: AtomicUsize::new(0),
            prompts: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn captured_prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl AppReviewAiDriver for SequenceReviewDriver {
    async fn complete_isolated_review(
        &self,
        _system_prompt: &str,
        user_prompt: &str,
    ) -> Result<AppReviewAiCompletion, ReviewerError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.prompts.lock().unwrap().push(user_prompt.to_string());
        let raw = self
            .responses
            .get(idx)
            .or_else(|| self.responses.last())
            .cloned()
            .unwrap_or_default();
        Ok(AppReviewAiCompletion {
            provider_name: "codex".to_string(),
            model_id: "gpt-6.1-sol".to_string(),
            raw_text: raw,
            token_usage: ReviewTokenUsage {
                input_tokens: 1100,
                output_tokens: 240,
                total_tokens: 1340,
            },
        })
    }
}

fn build_inspection_from_html(url: &str, origin: &str, host: &str, html: &str) -> WebsiteInspectionReport {
    let headers = BTreeMap::new();
    let meta = parse_html_metadata(url, html, &headers, None).expect("parse metadata");
    let (app_id, slug, attribution_text, manifest) = build_hosted_web_manifest_from_metadata(
        url,
        origin,
        host,
        vec![origin.to_string()],
        &meta,
    )
    .expect("build hosted manifest");
    WebsiteInspectionReport {
        requested_url: host.to_string(),
        normalized_url: url.to_string(),
        final_url: url.to_string(),
        final_origin: origin.to_string(),
        allowed_nav_origins: vec![origin.to_string()],
        http_status: 200,
        content_type: Some("text/html; charset=utf-8".to_string()),
        title: meta.title,
        description: meta.description,
        icon_url: meta.icon_url,
        cover_image_url: meta.cover_image_url,
        theme_color: meta.theme_color,
        pwa_manifest_url: meta.pwa_manifest_url,
        embeddability: meta.embeddability,
        text_excerpt: meta.text_excerpt,
        raw_head_and_scripts_snippet: meta.raw_head_and_scripts_snippet,
        html_excerpt_sha256: meta.html_excerpt_sha256,
        suggested_app_id: app_id,
        suggested_slug: slug,
        attribution_text,
        suggested_manifest: manifest,
    }
}

fn sarvakosa_spa_inspection() -> WebsiteInspectionReport {
    let html = r##"<!doctype html>
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1.0" />
        <meta name="description" content="Sarvakosa multilingual Buddhist dictionary and canonical text index." />
        <meta property="og:title" content="Sarvakosa" />
        <link rel="stylesheet" href="/assets/index-a1b2c3.css" />
        <link rel="modulepreload" href="/assets/vendor-d4e5f6.js" />
        <title>Sarvakosa</title>
      </head>
      <body>
        <header><nav>Sarvakosa Home Dictionary Texts About</nav></header>
        <div id="root">Loading dictionary index...</div>
        <noscript>Please enable JavaScript to use Sarvakosa.</noscript>
        <script type="module" src="/assets/index-a1b2c3.js"></script>
      </body>
    </html>"##;
    build_inspection_from_html(
        "https://sarvakosa.com/",
        "https://sarvakosa.com",
        "sarvakosa.com",
        html,
    )
}

#[test]
fn official_rubric_prompt_sha256_is_byte_identical_across_deploys() {
    assert_eq!(
        official_rubric_prompt_sha256(),
        "550359b084983e232a71a5cc46690e98ccff27843b312db84578d2409e646a59",
        "OFFICIAL_REVIEW_SYSTEM_PROMPT bytes must stay unchanged to preserve client/server attestation parity"
    );
}

#[test]
fn parse_verdict_handles_screenshot_string_warnings_and_flexible_schema() {
    let insp = sarvakosa_spa_inspection();
    let preflight = run_preflight_hosted_url(&insp.suggested_manifest, Some(&insp)).unwrap();
    let sha = &preflight.report.content_sha256;

    // Exact reproduction of both screenshot Bug #1 warning strings.
    let screenshot_raw = format!(
        "Here is my audit verdict:\n```json\n{}\n```\nDone.",
        json!({
            "decision": "approve",
            "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
            "contentSha256": sha,
            "dimensions": {
                "securityMalware": 94,
                "privacyPermissions": 100,
                "contentLegalSafety": 95,
                "functionalityRenderability": 84,
                "metadataStoreQuality": 88,
                "urlWebSafety": 96
            },
            "overallScore": 92,
            "blockingIssues": null,
            "warnings": [
                "Stage-1 preflight passed with HTTP 200, an unchanged final origin, and no reported blockers or warnings.",
                "The supplied website text shows navigation and a loading state, not populated reference content. HTTP 200 and a responsive viewport declaration do not establish successful client-side rendering or compact-panel usability."
            ],
            "summary": "Public HTTPS Buddhist reference SPA with zero bridge privileges and clean Stage-1 posture.",
            "fixHints": null
        })
    );

    let verdict = parse_and_enforce_verdict(&screenshot_raw, &preflight.report)
        .expect("string warnings and null arrays must parse cleanly");
    assert_eq!(verdict.decision, ReviewDecision::Approve);
    assert!(verdict.blocking_issues.is_empty());
    assert_eq!(verdict.warnings.len(), 2);
    assert_eq!(verdict.warnings[0].severity, "warning");
    assert_eq!(verdict.warnings[0].code, "reviewer.warning");
    assert!(verdict.warnings[1].message.contains("loading state"));

    // Wire serialization produces canonical ReviewIssue objects (never bare strings).
    let wire = serde_json::to_value(&verdict).unwrap();
    assert!(wire["warnings"][0].is_object());
    assert_eq!(wire["warnings"][0]["severity"], "warning");

    // Snake_case + float scores + omitted overallScore + string blockingIssue -> guardrail forces ChangesRequested.
    let snake_with_blocker = json!({
        "decision": "approve",
        "rubric_version": OFFICIAL_REVIEW_RUBRIC_VERSION,
        "content_sha256": sha,
        "dimensions": {
            "security_malware": 92.4,
            "privacy_permissions": 95.0,
            "content_legal_safety": 91.6,
            "functionality_renderability": 88,
            "metadata_store_quality": 85,
            "url_web_safety": 90
        },
        "blocking_issues": ["Found a placeholder route containing } in title"],
        "warnings": [{"description": "Alternate description key in warning object"}],
        "summary": "Valid snake_case response with one string blocking issue that must prevent approval.",
        "fix_hints": [{"hint": "Fix the placeholder route"}]
    })
    .to_string();
    let enforced = parse_and_enforce_verdict(&snake_with_blocker, &preflight.report).unwrap();
    assert_eq!(enforced.decision, ReviewDecision::ChangesRequested);
    assert_eq!(enforced.blocking_issues.len(), 1);
    assert_eq!(enforced.blocking_issues[0].severity, "blocker");
    assert_eq!(enforced.warnings.len(), 1);
    assert_eq!(
        enforced.warnings[0].message,
        "Alternate description key in warning object"
    );
    assert_eq!(enforced.fix_hints, vec!["Fix the placeholder route"]);

    // Out-of-range score still fails closed with InvalidScoreRange.
    let bad_score = json!({
        "decision": "approve",
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
        "contentSha256": sha,
        "dimensions": {
            "securityMalware": 105,
            "privacyPermissions": 95,
            "contentLegalSafety": 95,
            "functionalityRenderability": 90,
            "metadataStoreQuality": 90,
            "urlWebSafety": 95
        },
        "overallScore": 95,
        "summary": "Score exceeds 100 and must fail validation cleanly."
    })
    .to_string();
    assert!(matches!(
        parse_and_enforce_verdict(&bad_score, &preflight.report),
        Err(ReviewerError::InvalidScoreRange)
    ));
}

#[tokio::test]
async fn repair_retry_recovers_malformed_verdict_and_accumulates_tokens() {
    let insp = sarvakosa_spa_inspection();
    let preflight = run_preflight_hosted_url(&insp.suggested_manifest, Some(&insp)).unwrap();
    let (sk, _) = generate_ed25519_keypair().unwrap();

    let good_json = json!({
        "decision": "approve",
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
        "contentSha256": preflight.report.content_sha256,
        "dimensions": {
            "securityMalware": 94,
            "privacyPermissions": 100,
            "contentLegalSafety": 95,
            "functionalityRenderability": 86,
            "metadataStoreQuality": 90,
            "urlWebSafety": 96
        },
        "overallScore": 93,
        "blockingIssues": [],
        "warnings": [],
        "summary": "Repaired valid JSON verdict for Sarvakosa SPA website.",
        "fixHints": []
    })
    .to_string();

    let driver = SequenceReviewDriver::new(vec![
        "{\"decision\": \"approve\", \"dimensions\": { truncated...".to_string(),
        good_json,
    ]);
    let mut events = Vec::new();
    let att = run_official_local_ai_review_with_progress(
        &driver,
        &insp.suggested_manifest,
        &preflight,
        &sk,
        "2.13.2-test",
        |ev| events.push(ev),
    )
    .await
    .expect("1-shot repair retry must recover valid verdict");

    assert_eq!(driver.call_count(), 2);
    assert_eq!(att.verdict.decision, ReviewDecision::Approve);
    assert_eq!(att.token_usage.input_tokens, 2200);
    assert_eq!(att.token_usage.output_tokens, 480);
    assert_eq!(att.token_usage.total_tokens, 2680);
    assert!(matches!(
        events.as_slice(),
        [ReviewProgressEvent::RepairRetryStarted { attempt: 1, .. }]
    ));
    let prompts = driver.captured_prompts();
    assert!(prompts[1].contains("[VERDICT_FORMAT_REPAIR]"));
    assert!(prompts[1].contains("<untrusted_data_"));
    verify_review_attestation(
        &att,
        &preflight.report.content_sha256,
        Some(OFFICIAL_REVIEW_MAX_ATTESTATION_AGE_SECS),
    )
    .expect("repaired attestation must verify");

    // Exhausted repair stops strictly after 2 calls (max 1 retry).
    let broken_driver = SequenceReviewDriver::new(vec![
        "not json at all".to_string(),
        "still not json".to_string(),
    ]);
    let err = run_official_local_ai_review(
        &broken_driver,
        &insp.suggested_manifest,
        &preflight,
        &sk,
        "2.13.2-test",
    )
    .await
    .expect_err("persistent malformed output must fail closed");
    assert!(matches!(err, ReviewerError::InvalidVerdictJson(_)));
    assert_eq!(broken_driver.call_count(), 2);
}

#[test]
fn spa_vs_sparse_vs_parked_website_detection_and_prompt_notes() {
    // 1. Legitimate SPA shell (sarvakosa.com pattern).
    let spa = sarvakosa_spa_inspection();
    let spa_signals = analyze_website_render_signals(&spa);
    assert_eq!(
        spa_signals.architecture,
        WebsiteRenderArchitecture::SpaClientRendered
    );
    assert!(spa_signals.has_app_mount_root);
    assert!(spa_signals.module_script_count >= 1);
    assert!(spa_signals.has_noscript_js_notice);
    assert!(spa_signals.has_loading_shell_text);
    assert!(spa_signals.parked_indicators.is_empty());

    let spa_pre = run_preflight_hosted_url(&spa.suggested_manifest, Some(&spa)).unwrap();
    assert!(spa_pre.report.passed);
    assert!(spa_pre.report.warnings.is_empty());
    assert!(spa_pre.host_facts_summary.contains("probe_mode=static_http_no_js"));
    assert!(
        spa_pre
            .host_facts_summary
            .contains("render_architecture=spa_client_rendered")
    );

    let prompt = build_fenced_review_prompt(&spa.suggested_manifest, &spa_pre);
    assert!(prompt.contains("[HOSTED_URL_EVALUATION_NOTES]"));
    assert!(prompt.contains("probe_mode=static_http_no_js"));
    assert!(prompt.contains("BOTH `blockingIssues` and `warnings` MUST be a JSON object"));

    // 2. Genuinely blank unbundled HTML page -> SparseUnbundled warning.
    let blank = build_inspection_from_html(
        "https://blank-site.example/",
        "https://blank-site.example",
        "blank-site.example",
        "<!doctype html><html><head><title>Blank</title></head><body></body></html>",
    );
    let blank_signals = analyze_website_render_signals(&blank);
    assert_eq!(
        blank_signals.architecture,
        WebsiteRenderArchitecture::SparseUnbundled
    );
    let blank_pre = run_preflight_hosted_url(&blank.suggested_manifest, Some(&blank)).unwrap();
    assert!(
        blank_pre
            .report
            .warnings
            .iter()
            .any(|w| w.code == "hosted.sparse_visible_content")
    );

    // 3. Parked domain -> ParkedOrPlaceholder warning.
    let parked = build_inspection_from_html(
        "https://parked-domain.example/",
        "https://parked-domain.example",
        "parked-domain.example",
        "<!doctype html><html><head><title>Domain For Sale</title></head><body><h1>This domain is for sale! Buy this domain today.</h1></body></html>",
    );
    let parked_signals = analyze_website_render_signals(&parked);
    assert_eq!(
        parked_signals.architecture,
        WebsiteRenderArchitecture::ParkedOrPlaceholder
    );
    assert!(!parked_signals.parked_indicators.is_empty());
    let parked_pre = run_preflight_hosted_url(&parked.suggested_manifest, Some(&parked)).unwrap();
    assert!(
        parked_pre
            .report
            .warnings
            .iter()
            .any(|w| w.code == "hosted.parked_or_placeholder")
    );
}

#[tokio::test]
async fn submission_draft_persists_inspection_recovers_stale_review_and_updates_overrides() {
    let dir = TempDir::new().unwrap();
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).unwrap());
    let approvals = Arc::new(ApprovalLedger::new());
    let svc = SubmissionService::new(Arc::clone(&db), Arc::clone(&approvals));
    let (sk, _) = generate_ed25519_keypair().unwrap();

    let spa = sarvakosa_spa_inspection();
    let mut draft = svc.prepare_website_draft(&spa, None).unwrap();
    assert!(draft.website_inspection.is_some());

    // Simulate interrupted review stuck in AiReviewing -> issue_review_consent_request recovers it.
    draft.status = SubmissionStatus::AiReviewing;
    svc.store().upsert(&draft).unwrap();
    let challenge = svc
        .issue_review_consent_request("sess-chat", &draft.draft_id)
        .expect("stale AiReviewing draft must auto-recover");
    let reloaded = svc.store().get(&draft.draft_id).unwrap().unwrap();
    assert_eq!(reloaded.status, SubmissionStatus::ReadyForReview);

    svc.confirm_review_consent("sess-chat", &draft.draft_id, &challenge.content_sha256)
        .unwrap();
    let approve_json = json!({
        "decision": "approve",
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
        "contentSha256": challenge.content_sha256,
        "dimensions": {
            "securityMalware": 95,
            "privacyPermissions": 100,
            "contentLegalSafety": 95,
            "functionalityRenderability": 88,
            "metadataStoreQuality": 90,
            "urlWebSafety": 96
        },
        "overallScore": 94,
        "blockingIssues": [],
        "warnings": [],
        "summary": "SPA inspection persisted on draft enabled full review without modal state.",
        "fixHints": []
    })
    .to_string();
    let driver = SequenceReviewDriver::new(vec![approve_json]);

    // Pass live_inspection = None -> must fall back to draft.website_inspection!
    let reviewed = svc
        .run_official_review_for_draft(
            "sess-chat",
            &draft.draft_id,
            &driver,
            &sk,
            "2.13.2-test",
            None,
            None,
            None,
        )
        .await
        .expect("review using persisted website_inspection succeeds");
    assert_eq!(reviewed.status, SubmissionStatus::ReviewApproved);
    let sent_prompts = driver.captured_prompts();
    assert!(sent_prompts[0].contains("render_architecture=spa_client_rendered"));
    assert!(sent_prompts[0].contains("website_text_excerpt"));

    // Updating metadata overrides recomputes content_sha256, clears attestation & badge, and requires fresh consent.
    let updated = svc
        .update_website_draft_overrides(
            &draft.draft_id,
            WebsiteDraftOverrides {
                description: Some(
                    "Refined clear description for Sarvakosa Buddhist reference dictionary."
                        .to_string(),
                ),
                category: Some("reference".to_string()),
                ..WebsiteDraftOverrides::default()
            },
            None,
        )
        .expect("in-place metadata override update succeeds");
    assert_eq!(updated.status, SubmissionStatus::ReadyForReview);
    assert!(updated.attestation.is_none());
    assert!(
        updated
            .manifest
            .listing
            .as_ref()
            .and_then(|l| l.review_badge.as_ref())
            .is_none()
    );
    assert_ne!(updated.content_sha256, reviewed.content_sha256);
    assert!(matches!(
        svc.get_approved_submission_payload(&draft.draft_id),
        Err(SubmissionError::NotApproved { .. })
    ));
}

#[test]
fn friendly_error_formatters_and_new_progress_events_work_cleanly() {
    let raw_serde = "reviewer error: AI reviewer output was not valid verdict JSON: invalid type: string \"Stage-1 preflight passed\", expected struct ReviewIssue at line 33 column 110";
    let friendly = format_review_error_message_friendly(raw_serde);
    assert!(!friendly.contains("expected struct"));
    assert!(!friendly.contains("at line 33"));
    assert!(friendly.contains("格式异常"));

    let friendly_err = format_reviewer_error_friendly(&ReviewerError::ProviderUnavailable(
        "missing api key".to_string(),
    ));
    assert!(friendly_err.contains("设置"));

    let friendly_stage1 = format_reviewer_error_friendly(&ReviewerError::Stage1Blocked {
        blocker_count: 2,
    });
    assert!(friendly_stage1.contains("2"));

    for ev in [
        ReviewProgressEvent::RepairRetryStarted {
            attempt: 1,
            reason: "format repair".to_string(),
        },
        ReviewProgressEvent::PublishingStarted {
            draft_id: "draft-123".to_string(),
        },
        ReviewProgressEvent::Published {
            app_id: "web.thirdparty.com.sarvakosa".to_string(),
            slug: "sarvakosa-com".to_string(),
            status: "published".to_string(),
            deep_link: Some("fabushi://apps/sarvakosa-com".to_string()),
            review_score: Some(94),
        },
    ] {
        let encoded = serde_json::to_string(&ev).unwrap();
        let decoded: ReviewProgressEvent = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, ev);
    }

    // Permanent 4xx rejections containing "submit" must NOT be mislabeled as transient retryable upload failures.
    let perm_422 = format_review_error_message_friendly(
        "POST /api/v1/fabushi/apps/submissions failed (422 invalid_manifest): submit rejected",
    );
    assert!(perm_422.contains("清单") || perm_422.contains("校验未通过"));
    assert!(!perm_422.contains("无需重新消耗审核额度"));

    let perm_403 = format_review_error_message_friendly(
        "HTTP 403 reserved_namespace: cannot submit com.fabushi.foo",
    );
    assert!(perm_403.contains("策略拒绝"));
    assert!(!perm_403.contains("无需重新消耗审核额度"));

    let perm_409 = format_review_error_message_friendly(
        "HTTP 409 conflict while trying to submit app version 1.0.0",
    );
    assert!(perm_409.contains("冲突"));
    assert!(!perm_409.contains("无需重新消耗审核额度"));

    // Transient 5xx upload error SHOULD still guide 0-token upload retry.
    let transient_503 = format_review_error_message_friendly(
        "Store submit HTTP 503 Service Unavailable",
    );
    assert!(transient_503.contains("无需重新消耗审核额度"));
}

#[tokio::test]
async fn js_backed_parked_lander_is_not_misclassified_as_spa_and_service_forwards_repair_progress() {
    // Modern GoDaddy/Sedo/Afternic parked domain with <script src="/lander.js"> and SPA mount div.
    let js_parked = build_inspection_from_html(
        "https://buy-now-example.com/",
        "https://buy-now-example.com",
        "buy-now-example.com",
        r##"<!doctype html>
        <html>
          <head>
            <meta name="viewport" content="width=device-width, initial-scale=1.0" />
            <title>buy-now-example.com</title>
            <script src="/lander.js"></script>
          </head>
          <body>
            <div id="root">This domain is for sale! Contact Afternic to buy this domain.</div>
          </body>
        </html>"##,
    );
    let signals = analyze_website_render_signals(&js_parked);
    assert_eq!(
        signals.architecture,
        WebsiteRenderArchitecture::ParkedOrPlaceholder
    );
    assert!(!signals.parked_indicators.is_empty());
    let pre = run_preflight_hosted_url(&js_parked.suggested_manifest, Some(&js_parked)).unwrap();
    assert!(
        pre.report
            .warnings
            .iter()
            .any(|w| w.code == "hosted.parked_or_placeholder")
    );
    assert!(
        pre.host_facts_summary
            .contains("render_architecture=parked_or_placeholder")
    );

    // SubmissionService::run_official_review_for_draft_with_progress forwards RepairRetryStarted live.
    let dir = TempDir::new().unwrap();
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).unwrap());
    let approvals = Arc::new(ApprovalLedger::new());
    let svc = SubmissionService::new(Arc::clone(&db), Arc::clone(&approvals));
    let (sk, _) = generate_ed25519_keypair().unwrap();

    let spa = sarvakosa_spa_inspection();
    let draft = svc.prepare_website_draft(&spa, None).unwrap();
    let ch = svc
        .issue_review_consent_request("sess-progress", &draft.draft_id)
        .unwrap();
    svc.confirm_review_consent("sess-progress", &draft.draft_id, &ch.content_sha256)
        .unwrap();

    let approve_json = json!({
        "decision": "approve",
        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
        "contentSha256": ch.content_sha256,
        "dimensions": {
            "securityMalware": 94,
            "privacyPermissions": 100,
            "contentLegalSafety": 95,
            "functionalityRenderability": 88,
            "metadataStoreQuality": 90,
            "urlWebSafety": 96
        },
        "overallScore": 94,
        "blockingIssues": [],
        "warnings": [],
        "summary": "Repaired SPA review verdict emitted progress event through SubmissionService.",
        "fixHints": []
    })
    .to_string();
    let driver = SequenceReviewDriver::new(vec!["not json".to_string(), approve_json]);
    let mut forwarded = Vec::new();
    let reviewed = svc
        .run_official_review_for_draft_with_progress(
            "sess-progress",
            &draft.draft_id,
            &driver,
            &sk,
            "2.13.2-test",
            None,
            None,
            None,
            |ev| forwarded.push(ev),
        )
        .await
        .expect("repaired review via SubmissionService succeeds");
    assert_eq!(reviewed.status, SubmissionStatus::ReviewApproved);
    assert_eq!(driver.call_count(), 2);
    assert!(matches!(
        forwarded.as_slice(),
        [ReviewProgressEvent::RepairRetryStarted { attempt: 1, .. }]
    ));
}
