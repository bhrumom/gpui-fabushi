use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use base64::Engine as _;
use chrono::{Duration as ChronoDuration, Utc};
use ed25519_dalek::{Signer, SigningKey};
use fabushi_harness::apps::{
    AppAuthorSpec, AppCapabilitiesSpec, AppDistributionKind as HarnessDistKind, AppEntrypointsSpec,
    AppPlatform as HarnessPlatform, AppSourceTrack as HarnessSourceTrack,
    AppStoreListingSpec as HarnessListingSpec, AppTrustTier as HarnessTrustTier,
    FabushiAppManifestV1 as HarnessManifest, FappPackageBuilder, FappVerificationPolicy,
    HostedWebAppSpec as HarnessHostedWeb, HostedWebBridgeMode as HarnessBridgeMode,
    HostedWebEmbeddability as HarnessEmbeddability, HostedWebOwnershipMode as HarnessOwnershipMode,
    LocalAiReviewAttestation, OFFICIAL_REVIEW_RUBRIC_VERSION, PreflightReport, ReviewDecision,
    ReviewDimensionScores, ReviewTokenUsage, ReviewVerdict, WebsiteInspectionReport,
    build_hosted_web_manifest_from_metadata, canonical_attestation_signing_payload,
    generate_ed25519_keypair, official_rubric_prompt_sha256, parse_html_metadata,
    run_preflight_fapp, run_preflight_hosted_url, sign_review_attestation,
};
use gpui_telegram_client::net::{FappCatalogQuery, HttpClient};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppCatalogResponse, AppDistributionKind, AppSourceTrack, AppTrustTier,
    FABUSHI_FAPP_MIME_TYPE, FabushiAppManifestV1, PersonalWebShortcutDto,
    PersonalWebShortcutsResponse, UpsertPersonalWebShortcutRequest,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    AdminReviewDecisionRequest, AdminReviewDecisionResponse, AdminReviewQueueResponse,
    AppAuditLogResponse, CreateDomainChallengeRequest, DomainChallengeDto,
    DomainOwnershipDisputeRequest, DomainOwnershipDisputeResponse, LocalAiReviewAttestationDto,
    ManageSubmissionStatusRequest, ManageSubmissionStatusResponse, MyAppSubmissionsResponse,
    MyVerifiedDomainsResponse, PreflightReportDto, ReportAppRequest, ReportAppResponse,
    SubmitStoreAppRequest, SubmitStoreAppResponse, VerifyDomainChallengeRequest,
    VerifyDomainChallengeResponse,
};
use serde_json::Value;
use tower::ServiceExt;

use super::{HostedUrlProbeFn, TEST_HOSTED_URL_PROBE};
use crate::config::ServerConfig;
use crate::db::schema::UserRecord;
use crate::routes::fapp_moderation::{DomainVerifyProbeFn, TEST_DOMAIN_VERIFY_PROBE};
use crate::server::{AppState, build_router_with_state};

fn new_test_state() -> Arc<AppState> {
    let mut cfg = ServerConfig::default();
    cfg.rate_limit_rps = 0;
    cfg.rate_limit_burst = 0;
    Arc::new(AppState::new(cfg))
}

fn seed_user(state: &AppState, user_id: u64, username: &str, is_support: bool) -> (UserId, String) {
    let now_ms = Utc::now().timestamp_millis();
    let uid = UserId(user_id);
    state
        .db
        .create_user(&UserRecord {
            user_id: uid,
            username: Some(username.to_string()),
            phone: None,
            first_name: username.to_string(),
            last_name: None,
            bio: None,
            password_hash: Some("hash".to_string()),
            is_bot: false,
            is_verified: true,
            is_support,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
        .expect("create user");
    let (_, token) = state
        .session_store
        .issue_session(user_id, "test-device-1", "gpui_desktop", "2.8.0", 1, 3600)
        .expect("issue session");
    (uid, token)
}

async fn send_raw(
    app: &axum::Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    let req = builder.body(Body::from(body)).expect("build request");
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
        .await
        .expect("read body")
        .to_vec();
    (status, headers, bytes)
}

async fn send_json<T: serde::Serialize>(
    app: &axum::Router,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    payload: Option<&T>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let (ct, body) = match payload {
        Some(v) => (
            Some("application/json"),
            serde_json::to_vec(v).expect("serialize json"),
        ),
        None => (None, Vec::new()),
    };
    send_raw(app, method, path, bearer, ct, body).await
}

fn to_proto_manifest(m: &HarnessManifest) -> FabushiAppManifestV1 {
    serde_json::from_value(serde_json::to_value(m).expect("to value")).expect("to proto manifest")
}

fn to_proto_preflight(r: &PreflightReport) -> PreflightReportDto {
    serde_json::from_value(serde_json::to_value(r).expect("to value")).expect("to proto preflight")
}

fn to_proto_attestation(a: &LocalAiReviewAttestation) -> LocalAiReviewAttestationDto {
    serde_json::from_value(serde_json::to_value(a).expect("to value"))
        .expect("to proto attestation")
}

fn make_passing_verdict(content_sha256: &str) -> ReviewVerdict {
    let dims = ReviewDimensionScores {
        security_malware: 96,
        privacy_permissions: 95,
        content_legal_safety: 94,
        functionality_renderability: 92,
        metadata_store_quality: 90,
        url_web_safety: 95,
    };
    ReviewVerdict {
        decision: ReviewDecision::Approve,
        rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
        content_sha256: content_sha256.to_string(),
        overall_score: dims.weighted_overall(),
        dimensions: dims,
        blocking_issues: Vec::new(),
        warnings: Vec::new(),
        summary: "Verified clean MiniApp submission meeting all Fabushi rubric criteria."
            .to_string(),
        fix_hints: Vec::new(),
    }
}

fn build_signed_fapp_with_html(
    app_id: &str,
    slug: &str,
    name: &str,
    version: &str,
    trust_tier: HarnessTrustTier,
    required_caps: Vec<&str>,
    html: &str,
) -> (HarnessManifest, Vec<u8>, SigningKey) {
    let manifest = HarnessManifest {
        id: app_id.to_string(),
        slug: slug.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        description: format!("{name} — helpful offline-first Fabushi mini application"),
        author: AppAuthorSpec {
            name: "Community Dev".to_string(),
            ..AppAuthorSpec::default()
        },
        category: "productivity".to_string(),
        trust_tier,
        platforms: vec![HarnessPlatform::Desktop, HarnessPlatform::Web],
        entry: AppEntrypointsSpec {
            ui_schema: Some("ui/schema.json".to_string()),
            web_dir: Some("ui/web".to_string()),
            web_index: Some("ui/web/index.html".to_string()),
            ..AppEntrypointsSpec::default()
        },
        capabilities: AppCapabilitiesSpec {
            required: required_caps.into_iter().map(str::to_string).collect(),
            optional: vec!["theme.read".to_string()],
        },
        listing: Some(HarnessListingSpec {
            tagline: Some("Compact utility miniapp".to_string()),
            tags: vec!["notes".to_string(), "offline".to_string()],
            source_track: HarnessSourceTrack::BotCoCreated,
            ..HarnessListingSpec::default()
        }),
        ..HarnessManifest::default()
    };
    let mut builder = FappPackageBuilder::new(manifest.clone()).expect("valid manifest");
    builder
        .add_file(
            "ui/schema.json",
            br#"{"title":"MiniApp","widgets":[{"type":"text","text":"Ready"}]}"#.to_vec(),
        )
        .expect("add schema");
    builder
        .add_file("ui/web/index.html", html.as_bytes().to_vec())
        .expect("add index.html");
    let (sk, _) = generate_ed25519_keypair().expect("ed25519 keypair");
    let bytes = builder
        .build_signed(&sk, format!("{slug}-dev-key"))
        .expect("build signed fapp");
    (manifest, bytes, sk)
}

fn build_valid_fapp_submission_request(
    app_id: &str,
    slug: &str,
    name: &str,
    version: &str,
    required_caps: Vec<&str>,
) -> (SubmitStoreAppRequest, Vec<u8>, SigningKey) {
    let (manifest, bytes, sk) = build_signed_fapp_with_html(
        app_id,
        slug,
        name,
        version,
        HarnessTrustTier::Community,
        required_caps,
        "<!doctype html><html><body><h1>Clean MiniApp</h1><p>Works offline.</p></body></html>",
    );
    let policy = FappVerificationPolicy::default()
        .allow_local_dev(false)
        .allow_self_signed_community(true);
    let analysis = run_preflight_fapp(&bytes, &policy).expect("preflight fapp");
    assert!(analysis.report.passed, "expected clean preflight");
    let verdict = make_passing_verdict(&analysis.report.content_sha256);
    let att = sign_review_attestation(
        &analysis.report,
        verdict,
        "anthropic",
        "claude-sonnet-4",
        ReviewTokenUsage {
            input_tokens: 1400,
            output_tokens: 320,
            total_tokens: 1720,
        },
        "2.8.0",
        &sk,
    );
    let req = SubmitStoreAppRequest {
        distribution_kind: AppDistributionKind::FappBundle,
        manifest: to_proto_manifest(&manifest),
        fapp_package_base64: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        preflight_report: to_proto_preflight(&analysis.report),
        review_attestation: to_proto_attestation(&att),
        source_track: AppSourceTrack::BotCoCreated,
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: gpui_telegram_proto::ContentVisibility::Public,
    };
    (req, bytes, sk)
}

fn mock_sarvakosa_inspection(final_url: &str, final_origin: &str) -> WebsiteInspectionReport {
    let html = r##"<!doctype html>
    <html>
      <head>
        <meta charset="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>Sarvakosa — Buddhist Reference Dictionary</title>
        <meta name="description" content="Comprehensive multilingual Buddhist reference dictionary and lexicon." />
        <meta name="theme-color" content="#1e293b" />
        <link rel="apple-touch-icon" href="https://sarvakosa.com/apple-touch-icon.png" />
      </head>
      <body>
        <main>
          <h1>Sarvakosa Dictionary</h1>
          <p>Search Sanskrit, Pali, Tibetan, and Chinese Buddhist terminology with scholarly citations.</p>
        </main>
      </body>
    </html>"##;
    let mut headers = BTreeMap::new();
    headers.insert("x-frame-options".to_string(), "SAMEORIGIN".to_string());
    let parsed = parse_html_metadata(final_url, html, &headers, None).expect("parse html metadata");
    let allowed = vec![final_origin.to_string()];
    let (suggested_app_id, suggested_slug, attribution_text, manifest) =
        build_hosted_web_manifest_from_metadata(
            final_url,
            final_origin,
            "sarvakosa.com",
            allowed.clone(),
            &parsed,
        )
        .expect("build hosted manifest");
    WebsiteInspectionReport {
        requested_url: "https://sarvakosa.com/".to_string(),
        normalized_url: "https://sarvakosa.com/".to_string(),
        final_url: final_url.to_string(),
        final_origin: final_origin.to_string(),
        allowed_nav_origins: allowed,
        http_status: 200,
        content_type: Some("text/html; charset=utf-8".to_string()),
        title: parsed.title,
        description: parsed.description,
        icon_url: parsed.icon_url,
        cover_image_url: parsed.cover_image_url,
        theme_color: parsed.theme_color,
        pwa_manifest_url: parsed.pwa_manifest_url,
        embeddability: parsed.embeddability,
        text_excerpt: parsed.text_excerpt,
        raw_head_and_scripts_snippet: parsed.raw_head_and_scripts_snippet,
        html_excerpt_sha256: parsed.html_excerpt_sha256,
        suggested_app_id,
        suggested_slug,
        attribution_text,
        suggested_manifest: manifest,
    }
}

fn build_hosted_submission_request(
    inspection: &WebsiteInspectionReport,
    custom_manifest: Option<HarnessManifest>,
) -> SubmitStoreAppRequest {
    let manifest = custom_manifest.unwrap_or_else(|| inspection.suggested_manifest.clone());
    let analysis =
        run_preflight_hosted_url(&manifest, Some(inspection)).expect("preflight hostedUrl");
    assert!(analysis.report.passed, "expected hosted preflight pass");
    let (sk, _) = generate_ed25519_keypair().expect("ed25519 keypair");
    let verdict = make_passing_verdict(&analysis.report.content_sha256);
    let att = sign_review_attestation(
        &analysis.report,
        verdict,
        "openai",
        "gpt-4.1",
        ReviewTokenUsage {
            input_tokens: 1200,
            output_tokens: 280,
            total_tokens: 1480,
        },
        "2.8.0",
        &sk,
    );
    SubmitStoreAppRequest {
        distribution_kind: AppDistributionKind::HostedUrl,
        manifest: to_proto_manifest(&manifest),
        fapp_package_base64: None,
        preflight_report: to_proto_preflight(&analysis.report),
        review_attestation: to_proto_attestation(&att),
        source_track: AppSourceTrack::ThirdPartyUrl,
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: gpui_telegram_proto::ContentVisibility::Public,
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn resign_attestation(att: &mut LocalAiReviewAttestation, sk: &SigningKey) {
    att.publisher_public_key_hex = encode_hex_lower(&sk.verifying_key().to_bytes());
    let payload = canonical_attestation_signing_payload(att);
    let sig = sk.sign(payload.as_bytes());
    att.attestation_signature_hex = encode_hex_lower(&sig.to_bytes());
}

fn seed_verified_domain(state: &AppState, owner_user_id: UserId, host: &str) {
    let now_ms = Utc::now().timestamp_millis();
    let cid = format!("chg_seed_{}_{}", owner_user_id.0, host.replace('.', "_"));
    let proof = fabushi_harness::apps::DomainVerificationProof {
        method: fabushi_harness::apps::DomainVerificationMethod::WellKnownFile,
        normalized_host: host.to_ascii_lowercase(),
        challenge_id: cid.clone(),
        verified_at_ms: now_ms,
        reverify_due_at_ms: now_ms + fabushi_harness::apps::DOMAIN_VERIFY_REVERIFY_INTERVAL_MS,
        resolved_ips: vec!["93.184.216.34".to_string()],
        probe_target: format!("https://{host}/.well-known/fabushi-site-verification.txt"),
        authorized_publishers: Vec::new(),
    };
    state
        .db
        .complete_domain_challenge_and_verify_domain(&cid, owner_user_id.0 as i64, &proof)
        .expect("seed verified domain");
}

async fn admin_approve_app(app: &axum::Router, admin_tok: &str, app_id: &str) {
    let (st, _, body) = send_json(
        app,
        "POST",
        &format!("/api/v1/fabushi/apps/admin/{app_id}/decision"),
        Some(admin_tok),
        Some(&AdminReviewDecisionRequest {
            decision: "approve".to_string(),
            reason_codes: Vec::new(),
            notes: Some("Approved by moderator".to_string()),
            version: None,
        }),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "admin approve failed: {}",
        String::from_utf8_lossy(&body)
    );
}

#[tokio::test]
async fn fapp_track_b_signed_bundle_with_valid_attestation_publishes_and_lists() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 310_001, "alice_builder", false);
    let (_, _admin_tok) = seed_user(&state, 310_009, "admin_builder", true);
    let app = build_router_with_state(state);

    let (req, fapp_bytes, _) = build_valid_fapp_submission_request(
        "com.example.zen-timer",
        "zen-timer",
        "Zen Timer",
        "1.0.0",
        vec!["storage.local"],
    );

    let (status, _, body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&req),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let resp: SubmitStoreAppResponse = serde_json::from_slice(&body).expect("parse response");
    assert_eq!(resp.app_id, "com.example.zen-timer");
    assert_eq!(resp.slug, "zen-timer");
    assert_eq!(resp.version, "1.0.0");
    assert_eq!(resp.distribution_kind, AppDistributionKind::FappBundle);
    // Official AI moderation approved -> auto-published immediately (zero human review queue).
    assert_eq!(resp.status, "published");
    assert_eq!(resp.trust_tier, AppTrustTier::Community);
    assert_eq!(resp.deep_link, "fabushi://apps/zen-timer");
    assert_eq!(resp.rubric_version, OFFICIAL_REVIEW_RUBRIC_VERSION);
    assert!(resp.review_score >= 90);
    assert!(!resp.audit_id.is_empty());

    let (st_cat, _, cat_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog?distributionKind=fappBundle",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK);
    let cat: AppCatalogResponse = serde_json::from_slice(&cat_body).expect("parse catalog");
    let item = cat
        .items
        .iter()
        .find(|i| i.id == "com.example.zen-timer")
        .expect("approved .fapp must appear in catalog");
    assert_eq!(item.distribution_kind, AppDistributionKind::FappBundle);
    assert_eq!(item.status, "published");
    assert_eq!(item.publisher_user_id, Some(alice_id.0 as i64));
    assert_eq!(item.publisher_username.as_deref(), Some("alice_builder"));
    let badge = item
        .review_badge
        .as_ref()
        .expect("reviewBadge must be stamped");
    assert_eq!(badge.rubric_version, OFFICIAL_REVIEW_RUBRIC_VERSION);
    assert_eq!(badge.overall_score, resp.review_score);
    assert_eq!(badge.reviewer_model, "qwen3-coder-plus");

    let (st_hosted, _, hosted_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_hosted, StatusCode::OK);
    let hosted_cat: AppCatalogResponse = serde_json::from_slice(&hosted_body).unwrap();
    assert!(
        !hosted_cat
            .items
            .iter()
            .any(|i| i.id == "com.example.zen-timer")
    );

    // Downloadable via canonical package download route.
    let (st_dl, _, dl_bytes) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/packages/com.example.zen-timer/1.0.0.fapp",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_dl, StatusCode::OK);
    assert_eq!(dl_bytes, fapp_bytes);

    // Attempting to overwrite immutable published v1.0.0 with different bytes -> 409 Conflict.
    let (mut overwrite_req, _, _) = build_valid_fapp_submission_request(
        "com.example.zen-timer",
        "zen-timer",
        "Zen Timer Tampered",
        "1.0.0",
        vec!["storage.local"],
    );
    overwrite_req.manifest.version = "1.0.0".to_string();
    let (st_overwrite, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&overwrite_req),
    )
    .await;
    assert_eq!(st_overwrite, StatusCode::CONFLICT);
}

#[tokio::test]
async fn fapp_track_a_hosted_url_sarvakosa_publishes_lists_and_deduplicates_origin() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 310_011, "alice_web", false);
    let (_, bob_tok) = seed_user(&state, 310_012, "bob_dup", false);
    let (_, _admin_tok) = seed_user(&state, 310_013, "admin_web", true);
    // Alice verifies ownership of sarvakosa.com before submitting to the public App Store.
    seed_verified_domain(&state, alice_id, "sarvakosa.com");
    let app = build_router_with_state(state);

    let inspection = mock_sarvakosa_inspection("https://sarvakosa.com/", "https://sarvakosa.com");
    let insp_clone = inspection.clone();
    let probe: HostedUrlProbeFn = Arc::new(move |_url| Ok(insp_clone.clone()));

    TEST_HOSTED_URL_PROBE
        .scope(probe, async move {
            let req = build_hosted_submission_request(&inspection, None);
            let (status, _, body) = send_json(
                &app,
                "POST",
                "/api/v1/fabushi/apps/submissions",
                Some(&alice_tok),
                Some(&req),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::CREATED,
                "body: {}",
                String::from_utf8_lossy(&body)
            );
            let resp: SubmitStoreAppResponse = serde_json::from_slice(&body).unwrap();
            assert_eq!(resp.app_id, "web.thirdparty.com.sarvakosa");
            assert_eq!(resp.slug, "sarvakosa-com");
            assert_eq!(resp.distribution_kind, AppDistributionKind::HostedUrl);
            assert_eq!(resp.status, "published");
            assert_eq!(resp.deep_link, "fabushi://apps/sarvakosa-com");

            // Auto-published immediately -> visible under hostedUrl filter and search query `sarvakosa`.
            let (st_cat, _, cat_body) = send_raw(
                &app,
                "GET",
                "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl&q=sarvakosa",
                None,
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(st_cat, StatusCode::OK);
            let cat: AppCatalogResponse = serde_json::from_slice(&cat_body).unwrap();
            assert_eq!(cat.items.len(), 1);
            let item = &cat.items[0];
            assert_eq!(item.id, "web.thirdparty.com.sarvakosa");
            assert_eq!(item.distribution_kind, AppDistributionKind::HostedUrl);
            assert_eq!(item.publisher_user_id, Some(alice_id.0 as i64));
            assert_eq!(item.publisher_username.as_deref(), Some("alice_web"));
            assert!(item.domain_verified);
            assert_eq!(item.verified_domain.as_deref(), Some("sarvakosa.com"));
            assert!(item.download_url.is_empty());
            assert_eq!(
                item.hosted_web.as_ref().map(|h| h.launch_url.as_str()),
                Some("https://sarvakosa.com/")
            );
            assert!(item.review_badge.is_some());

            // Downloading `.fapp` archive for a hostedUrl app returns 404.
            let (st_dl, _, _) = send_raw(
                &app,
                "GET",
                "/api/v1/fabushi/apps/packages/web.thirdparty.com.sarvakosa/1.0.0.fapp",
                None,
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(st_dl, StatusCode::NOT_FOUND);

            // Dedup & anti-squatting: Bob trying to submit Alice's verified domain -> 409 Conflict.
            let (st_dup_same_id, _, dup_body) = send_json(
                &app,
                "POST",
                "/api/v1/fabushi/apps/submissions",
                Some(&bob_tok),
                Some(&req),
            )
            .await;
            assert_eq!(
                st_dup_same_id,
                StatusCode::CONFLICT,
                "body: {}",
                String::from_utf8_lossy(&dup_body)
            );

            let mut alt_manifest = inspection.suggested_manifest.clone();
            alt_manifest.id = "com.bob.sarvakosa-mirror".to_string();
            alt_manifest.slug = "sarvakosa-mirror".to_string();
            let alt_req = build_hosted_submission_request(&inspection, Some(alt_manifest));
            let (st_dup_alt_id, _, _) = send_json(
                &app,
                "POST",
                "/api/v1/fabushi/apps/submissions",
                Some(&bob_tok),
                Some(&alt_req),
            )
            .await;
            assert_eq!(st_dup_alt_id, StatusCode::CONFLICT);

            // Same publisher updating their own Track A listing succeeds (enters pending_admin_review).
            let mut updated_manifest = inspection.suggested_manifest.clone();
            updated_manifest.description =
                "Updated scholarly Buddhist dictionary and terminology reference.".to_string();
            let update_req = build_hosted_submission_request(&inspection, Some(updated_manifest));
            let (st_upd, _, upd_body) = send_json(
                &app,
                "POST",
                "/api/v1/fabushi/apps/submissions",
                Some(&alice_tok),
                Some(&update_req),
            )
            .await;
            assert_eq!(
                st_upd,
                StatusCode::CREATED,
                "body: {}",
                String::from_utf8_lossy(&upd_body)
            );
        })
        .await;
}

#[tokio::test]
async fn fapp_track_a_blocks_redirect_cloaking_ssrf_and_third_party_policy_bypass() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 310_021, "alice_sec", false);
    let (_, bob_tok) = seed_user(&state, 310_022, "bob_unverified", false);
    seed_verified_domain(&state, alice_id, "sarvakosa.com");
    let app = build_router_with_state(state);

    // 1. Redirect cloaking: client submits sarvakosa.com, server live probe lands on evil-phish.example.
    let client_insp = mock_sarvakosa_inspection("https://sarvakosa.com/", "https://sarvakosa.com");
    let cloaked_insp = mock_sarvakosa_inspection(
        "https://evil-phish.example/login",
        "https://evil-phish.example",
    );
    let cloaked_probe: HostedUrlProbeFn = Arc::new(move |_| Ok(cloaked_insp.clone()));
    TEST_HOSTED_URL_PROBE
        .scope(cloaked_probe, async {
            let req = build_hosted_submission_request(&client_insp, None);
            let (status, _, body) = send_json(
                &app,
                "POST",
                "/api/v1/fabushi/apps/submissions",
                Some(&alice_tok),
                Some(&req),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "body: {}",
                String::from_utf8_lossy(&body)
            );
            let v: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["error"], "redirect_cloaking_blocked");
        })
        .await;

    // 2. SSRF / private IP / non-HTTPS URLs rejected before network probe.
    for bad_url in [
        "http://127.0.0.1/",
        "https://169.254.169.254/latest/meta-data/",
        "https://10.0.0.1/",
        "http://sarvakosa.com/",
    ] {
        let mut req = build_hosted_submission_request(&client_insp, None);
        if let Some(ref mut hw) = req.manifest.hosted_web {
            hw.launch_url = bad_url.to_string();
            hw.canonical_origin = bad_url.trim_end_matches('/').to_string();
            hw.allowed_nav_origins = vec![hw.canonical_origin.clone()];
        }
        let (status, _, body) = send_json(
            &app,
            "POST",
            "/api/v1/fabushi/apps/submissions",
            Some(&alice_tok),
            Some(&req),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "expected 400 for SSRF/non-HTTPS URL `{bad_url}`, got {}: {}",
            status,
            String::from_utf8_lossy(&body)
        );
    }

    // 3. ThirdPartyDirectory with compatReadOnly bridge or capabilities rejected -> 400.
    let mut bad_bridge_manifest = client_insp.suggested_manifest.clone();
    bad_bridge_manifest.distribution_kind = HarnessDistKind::HostedUrl;
    bad_bridge_manifest.hosted_web = Some(HarnessHostedWeb {
        launch_url: "https://sarvakosa.com/".to_string(),
        canonical_origin: "https://sarvakosa.com".to_string(),
        allowed_nav_origins: vec!["https://sarvakosa.com".to_string()],
        ownership_mode: HarnessOwnershipMode::ThirdPartyDirectory,
        attribution_text: "Third-party website hosted at sarvakosa.com".to_string(),
        icon_url: None,
        cover_image_url: None,
        theme_color: None,
        pwa_manifest_url: None,
        embeddability: HarnessEmbeddability::default(),
        bridge_injection: HarnessBridgeMode::CompatReadOnly,
    });
    let mut bad_bridge_req = build_hosted_submission_request(&client_insp, None);
    bad_bridge_req.manifest = to_proto_manifest(&bad_bridge_manifest);
    let (st_bridge, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&bad_bridge_req),
    )
    .await;
    assert_eq!(st_bridge, StatusCode::BAD_REQUEST);

    // 4. Unverified non-admin submitting another domain -> 403 domain_ownership_unverified.
    let other_insp = mock_sarvakosa_inspection("https://unverified-site.org/", "https://unverified-site.org");
    let unverified_req = build_hosted_submission_request(&other_insp, None);
    let (st_owner, _, owner_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&bob_tok),
        Some(&unverified_req),
    )
    .await;
    assert_eq!(
        st_owner,
        StatusCode::FORBIDDEN,
        "body: {}",
        String::from_utf8_lossy(&owner_body)
    );
    let owner_err: Value = serde_json::from_slice(&owner_body).unwrap();
    assert_eq!(owner_err["error"], "domain_ownership_unverified");
}

#[tokio::test]
async fn fapp_submission_rejects_forged_tampered_expired_low_score_wrong_rubric_and_sast_blocked() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 310_031, "alice_att", false);
    let app = build_router_with_state(state);

    let (base_req, _, sk) = build_valid_fapp_submission_request(
        "com.example.att-check",
        "att-check",
        "Attestation Check",
        "1.0.0",
        vec!["storage.local"],
    );
    let base_harness_att: LocalAiReviewAttestation =
        serde_json::from_value(serde_json::to_value(&base_req.review_attestation).unwrap())
            .unwrap();

    // 1. Forged Ed25519 signature -> 422.
    let mut forged = base_req.clone();
    let mut sig_chars: Vec<char> = forged
        .review_attestation
        .attestation_signature_hex
        .chars()
        .collect();
    sig_chars[0] = if sig_chars[0] == 'a' { 'b' } else { 'a' };
    forged.review_attestation.attestation_signature_hex = sig_chars.into_iter().collect();
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&forged),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 2. Tampered contentSha256 (valid signature over different SHA) -> 422.
    let mut wrong_sha_att = base_harness_att.clone();
    wrong_sha_att.content_sha256 = "f".repeat(64);
    wrong_sha_att.verdict.content_sha256 = "f".repeat(64);
    resign_attestation(&mut wrong_sha_att, &sk);
    let mut wrong_sha_req = base_req.clone();
    wrong_sha_req.review_attestation = to_proto_attestation(&wrong_sha_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&wrong_sha_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 3. Expired attestation (45 minutes old, freshly signed) -> 422.
    let mut expired_att = base_harness_att.clone();
    expired_att.reviewed_at = (Utc::now() - ChronoDuration::minutes(45)).to_rfc3339();
    resign_attestation(&mut expired_att, &sk);
    let mut expired_req = base_req.clone();
    expired_req.review_attestation = to_proto_attestation(&expired_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&expired_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 4. Low score (securityMalware = 60, overall = 70) -> 422.
    let mut low_score_att = base_harness_att.clone();
    low_score_att.verdict.dimensions.security_malware = 60;
    low_score_att.verdict.overall_score = 70;
    resign_attestation(&mut low_score_att, &sk);
    let mut low_score_req = base_req.clone();
    low_score_req.review_attestation = to_proto_attestation(&low_score_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&low_score_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 5. Wrong rubricVersion -> 422.
    let mut wrong_rubric_att = base_harness_att.clone();
    wrong_rubric_att.rubric_version = "fabushi.review.v999".to_string();
    wrong_rubric_att.verdict.rubric_version = "fabushi.review.v999".to_string();
    resign_attestation(&mut wrong_rubric_att, &sk);
    let mut wrong_rubric_req = base_req.clone();
    wrong_rubric_req.review_attestation = to_proto_attestation(&wrong_rubric_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&wrong_rubric_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 6. Wrong rubricPromptSha256 -> 422.
    let mut wrong_prompt_att = base_harness_att.clone();
    wrong_prompt_att.rubric_prompt_sha256 = "0".repeat(64);
    assert_ne!(
        wrong_prompt_att.rubric_prompt_sha256,
        official_rubric_prompt_sha256()
    );
    resign_attestation(&mut wrong_prompt_att, &sk);
    let mut wrong_prompt_req = base_req.clone();
    wrong_prompt_req.review_attestation = to_proto_attestation(&wrong_prompt_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&wrong_prompt_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 7. Signed ChangesRequested verdict -> 422.
    let mut changes_att = base_harness_att.clone();
    changes_att.verdict.decision = ReviewDecision::ChangesRequested;
    resign_attestation(&mut changes_att, &sk);
    let mut changes_req = base_req.clone();
    changes_req.review_attestation = to_proto_attestation(&changes_att);
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&changes_req),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // 8. SAST-blocked `.fapp` (`window.eval(...)`) rejected even with valid signed attestation -> 422.
    let (evil_manifest, evil_bytes, evil_sk) = build_signed_fapp_with_html(
        "com.example.eval-sneak",
        "eval-sneak",
        "Eval Sneak",
        "1.0.0",
        HarnessTrustTier::Community,
        vec!["storage.local"],
        "<!doctype html><html><body><script>window.eval('alert(1)');</script></body></html>",
    );
    let evil_sha = fabushi_harness::apps::sha256_hex(&evil_bytes);
    let fake_passed_report = PreflightReport {
        passed: true,
        distribution_kind: HarnessDistKind::FappBundle,
        content_sha256: evil_sha.clone(),
        report_hash: "1".repeat(64),
        ..PreflightReport::default()
    };
    let evil_att = sign_review_attestation(
        &fake_passed_report,
        make_passing_verdict(&evil_sha),
        "anthropic",
        "claude-sonnet-4",
        ReviewTokenUsage::default(),
        "2.8.0",
        &evil_sk,
    );
    let evil_req = SubmitStoreAppRequest {
        distribution_kind: AppDistributionKind::FappBundle,
        manifest: to_proto_manifest(&evil_manifest),
        fapp_package_base64: Some(base64::engine::general_purpose::STANDARD.encode(&evil_bytes)),
        preflight_report: to_proto_preflight(&fake_passed_report),
        review_attestation: to_proto_attestation(&evil_att),
        source_track: AppSourceTrack::SdkUploaded,
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: gpui_telegram_proto::ContentVisibility::Public,
    };
    let (st_evil, _, evil_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&evil_req),
    )
    .await;
    assert_eq!(st_evil, StatusCode::UNPROCESSABLE_ENTITY);
    let v: Value = serde_json::from_slice(&evil_body).unwrap();
    assert_eq!(v["error"], "preflight_blocked");
}

#[tokio::test]
async fn fapp_submission_enforces_namespace_trust_tier_and_high_risk_pending_admin_review() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 310_041, "alice_risk", false);
    let (_, bob_tok) = seed_user(&state, 310_042, "bob_viewer", false);
    let (_, admin_tok) = seed_user(&state, 310_043, "admin_mod", true);
    let app = build_router_with_state(state);

    // 1. Non-admin cannot submit com.fabushi.* -> 403 (even if a modified client bypasses local preflight).
    let (reserved_manifest, reserved_bytes, reserved_sk) = build_signed_fapp_with_html(
        "com.fabushi.spoofed",
        "spoofed",
        "Spoofed Official",
        "1.0.0",
        HarnessTrustTier::Community,
        vec!["storage.local"],
        "<!doctype html><html><body><h1>Spoofed</h1></body></html>",
    );
    let reserved_sha = fabushi_harness::apps::sha256_hex(&reserved_bytes);
    let reserved_report = PreflightReport {
        passed: true,
        distribution_kind: HarnessDistKind::FappBundle,
        content_sha256: reserved_sha.clone(),
        report_hash: "2".repeat(64),
        ..PreflightReport::default()
    };
    let reserved_att = sign_review_attestation(
        &reserved_report,
        make_passing_verdict(&reserved_sha),
        "anthropic",
        "claude-sonnet-4",
        ReviewTokenUsage::default(),
        "2.8.0",
        &reserved_sk,
    );
    let reserved_req = SubmitStoreAppRequest {
        distribution_kind: AppDistributionKind::FappBundle,
        manifest: to_proto_manifest(&reserved_manifest),
        fapp_package_base64: Some(base64::engine::general_purpose::STANDARD.encode(&reserved_bytes)),
        preflight_report: to_proto_preflight(&reserved_report),
        review_attestation: to_proto_attestation(&reserved_att),
        source_track: AppSourceTrack::SdkUploaded,
        source_rev_id: None,
        channel: None,
        upgrade_diff_summary: None,
        visibility: gpui_telegram_proto::ContentVisibility::Public,
    };
    let (st, _, body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&reserved_req),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let reserved_err: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reserved_err["error"], "reserved_namespace");

    // 2. Non-admin cannot submit Official or Verified -> 403; LocalDev -> 400.
    let (mut tier_req, _, _) = build_valid_fapp_submission_request(
        "com.example.tier-test",
        "tier-test",
        "Tier Test",
        "1.0.0",
        vec!["storage.local"],
    );
    tier_req.manifest.trust_tier = AppTrustTier::Official;
    let (st_off, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&tier_req),
    )
    .await;
    assert_eq!(st_off, StatusCode::FORBIDDEN);

    tier_req.manifest.trust_tier = AppTrustTier::Verified;
    let (st_ver, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&tier_req),
    )
    .await;
    assert_eq!(st_ver, StatusCode::FORBIDDEN);

    tier_req.manifest.trust_tier = AppTrustTier::LocalDev;
    let (st_dev, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&tier_req),
    )
    .await;
    assert_eq!(st_dev, StatusCode::BAD_REQUEST);

    // 3. Community `.fapp` with high-risk capability (`payments`) passes official AI review -> auto-published (`published`).
    let (risky_req, _, _) = build_valid_fapp_submission_request(
        "com.example.pay-wallet",
        "pay-wallet",
        "Pay Wallet",
        "1.0.0",
        vec!["storage.local", "payments"],
    );
    let (st_risky, _, risky_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&risky_req),
    )
    .await;
    assert_eq!(st_risky, StatusCode::CREATED);
    let risky_resp: SubmitStoreAppResponse = serde_json::from_slice(&risky_body).unwrap();
    assert_eq!(risky_resp.status, "published");

    // 4. Private `.fapp` submission bypasses public AI review and stays strictly hidden from public catalog and Bob!
    let (mut priv_req, _, _) = build_valid_fapp_submission_request(
        "com.example.private-wallet",
        "private-wallet",
        "Private Wallet",
        "1.0.0",
        vec!["storage.local"],
    );
    priv_req.visibility = gpui_telegram_proto::ContentVisibility::Private;
    let (st_priv, _, priv_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&priv_req),
    )
    .await;
    assert_eq!(st_priv, StatusCode::CREATED);
    let priv_resp: SubmitStoreAppResponse = serde_json::from_slice(&priv_body).unwrap();
    assert_eq!(priv_resp.status, "published");

    // Private submission is hidden from public catalog and non-owner detail.
    let (st_cat, _, cat_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK);
    let cat: AppCatalogResponse = serde_json::from_slice(&cat_body).unwrap();
    assert!(cat.items.iter().any(|i| i.id == "com.example.pay-wallet"));
    assert!(!cat.items.iter().any(|i| i.id == "com.example.private-wallet"));

    let (st_bob_det, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.private-wallet",
        Some(&bob_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_bob_det, StatusCode::NOT_FOUND);

    // Owner CAN view their private submission detail (with private cache-control).
    let (st_own_det, own_hdrs, own_det_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.private-wallet",
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_own_det, StatusCode::OK);
    assert_eq!(
        own_hdrs
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let own_det: AppCatalogItemDto = serde_json::from_slice(&own_det_body).unwrap();
    assert_eq!(own_det.visibility, gpui_telegram_proto::ContentVisibility::Private);

    // Admin emergency suspend/republish lifecycle still functions for governance.
    let (st_adm_repub, _, adm_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.pay-wallet/republish",
        Some(&admin_tok),
        Some(&ManageSubmissionStatusRequest::default()),
    )
    .await;
    assert_eq!(st_adm_repub, StatusCode::OK);
    let adm_resp: ManageSubmissionStatusResponse = serde_json::from_slice(&adm_body).unwrap();
    assert_eq!(adm_resp.status, "published");
}

#[tokio::test]
async fn fapp_lifecycle_mine_unpublish_republish_and_abuse_auto_quarantine() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 310_051, "alice_life", false);
    let (_, admin_tok) = seed_user(&state, 310_052, "admin_life", true);
    let mut reporter_toks = Vec::new();
    for idx in 0..5u64 {
        let (_, tok) = seed_user(&state, 310_060 + idx, &format!("reporter_{idx}"), false);
        reporter_toks.push(tok);
    }
    let app = build_router_with_state(state);

    let (req, _, _) = build_valid_fapp_submission_request(
        "com.example.life-app",
        "life-app",
        "Lifecycle App",
        "1.0.0",
        vec!["storage.local"],
    );
    let (st, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&req),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    admin_approve_app(&app, &admin_tok, "com.example.life-app").await;

    // 1. GET /submissions/mine returns Alice's app with review metadata.
    let (st_mine, _, mine_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/submissions/mine",
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_mine, StatusCode::OK);
    let mine: MyAppSubmissionsResponse = serde_json::from_slice(&mine_body).unwrap();
    assert_eq!(mine.items.len(), 1);
    assert_eq!(mine.items[0].app_id, "com.example.life-app");
    assert_eq!(mine.items[0].status, "published");
    assert!(mine.items[0].review_score.is_some());
    assert!(mine.items[0].review_summary.is_some());

    // 2. Non-owner cannot unpublish -> 403.
    let (st_forbid, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/unpublish",
        Some(&reporter_toks[0]),
        Some(&ManageSubmissionStatusRequest {
            reason: Some("hijack".to_string()),
        }),
    )
    .await;
    assert_eq!(st_forbid, StatusCode::FORBIDDEN);

    // 3. Owner unpublishes -> hidden from public catalog & non-owner detail.
    let (st_unpub, _, unpub_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/unpublish",
        Some(&alice_tok),
        Some(&ManageSubmissionStatusRequest {
            reason: Some("Maintenance pause".to_string()),
        }),
    )
    .await;
    assert_eq!(st_unpub, StatusCode::OK);
    let unpub_resp: ManageSubmissionStatusResponse = serde_json::from_slice(&unpub_body).unwrap();
    assert_eq!(unpub_resp.status, "unpublished");

    let (st_det_unpub, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.life-app",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_det_unpub, StatusCode::NOT_FOUND);

    // 4. Owner republishes -> back in public catalog.
    let (st_repub, _, repub_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/republish",
        Some(&alice_tok),
        Some(&ManageSubmissionStatusRequest::default()),
    )
    .await;
    assert_eq!(st_repub, StatusCode::OK);
    let repub_resp: ManageSubmissionStatusResponse = serde_json::from_slice(&repub_body).unwrap();
    assert_eq!(repub_resp.status, "published");

    let (st_det_pub, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.life-app",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_det_pub, StatusCode::OK);

    // 5. Abuse reports: duplicate report by same user does not increment count; 5 distinct reporters auto-quarantine.
    let report_req = ReportAppRequest {
        reason: "phishing".to_string(),
        detail: Some("Suspicious behavior observed".to_string()),
    };
    let (st_r1a, _, r1a_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/report",
        Some(&reporter_toks[0]),
        Some(&report_req),
    )
    .await;
    assert_eq!(st_r1a, StatusCode::OK);
    let r1a: ReportAppResponse = serde_json::from_slice(&r1a_body).unwrap();
    assert_eq!(r1a.report_count, 1);
    assert!(!r1a.quarantined);

    let (st_r1b, _, r1b_body) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/report",
        Some(&reporter_toks[0]),
        Some(&report_req),
    )
    .await;
    assert_eq!(st_r1b, StatusCode::OK);
    let r1b: ReportAppResponse = serde_json::from_slice(&r1b_body).unwrap();
    assert_eq!(r1b.report_count, 1);
    assert!(!r1b.quarantined);

    for (idx, tok) in reporter_toks.iter().enumerate().skip(1) {
        let (st_r, _, r_body) = send_json(
            &app,
            "POST",
            "/api/v1/fabushi/apps/com.example.life-app/report",
            Some(tok),
            Some(&report_req),
        )
        .await;
        assert_eq!(st_r, StatusCode::OK);
        let r: ReportAppResponse = serde_json::from_slice(&r_body).unwrap();
        let expected_count = (idx + 1) as u32;
        assert_eq!(r.report_count, expected_count);
        assert_eq!(r.quarantined, expected_count >= 5);
    }

    // Quarantined app is hidden from catalog, download returns 403, and owner cannot self-republish or overwrite.
    let (st_q_det, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.life-app",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_q_det, StatusCode::NOT_FOUND);

    let (st_q_dl, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/packages/com.example.life-app/1.0.0.fapp",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_q_dl, StatusCode::FORBIDDEN);

    let (st_q_unpub, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/unpublish",
        Some(&alice_tok),
        Some(&ManageSubmissionStatusRequest::default()),
    )
    .await;
    assert_eq!(st_q_unpub, StatusCode::FORBIDDEN);

    let (st_q_repub, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/republish",
        Some(&alice_tok),
        Some(&ManageSubmissionStatusRequest::default()),
    )
    .await;
    assert_eq!(st_q_repub, StatusCode::FORBIDDEN);

    let (v2_req, _, _) = build_valid_fapp_submission_request(
        "com.example.life-app",
        "life-app",
        "Lifecycle App v2",
        "1.1.0",
        vec!["storage.local"],
    );
    let (st_q_sub, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&v2_req),
    )
    .await;
    assert_eq!(st_q_sub, StatusCode::FORBIDDEN);

    // Admin CAN lift quarantine via republish.
    let (st_adm_lift, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/com.example.life-app/republish",
        Some(&admin_tok),
        Some(&ManageSubmissionStatusRequest::default()),
    )
    .await;
    assert_eq!(st_adm_lift, StatusCode::OK);
}

#[tokio::test]
async fn fapp_submission_daily_rate_limits_enforced_for_users_and_exempt_for_admins() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 310_071, "alice_quota", false);
    let (_, bob_tok) = seed_user(&state, 310_072, "bob_updates", false);
    let (_, admin_tok) = seed_user(&state, 310_073, "admin_quota", true);
    let app = build_router_with_state(state);

    // 1. Non-admin: 5 new apps succeed, 6th returns 429.
    for i in 1..=5 {
        let (req, _, _) = build_valid_fapp_submission_request(
            &format!("com.example.quota-{i}"),
            &format!("quota-{i}"),
            &format!("Quota App {i}"),
            "1.0.0",
            vec!["storage.local"],
        );
        let (st, _, body) = send_json(
            &app,
            "POST",
            "/api/v1/fabushi/apps/submissions",
            Some(&alice_tok),
            Some(&req),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CREATED,
            "app #{i} failed: {}",
            String::from_utf8_lossy(&body)
        );
    }

    let (req_6, _, _) = build_valid_fapp_submission_request(
        "com.example.quota-6",
        "quota-6",
        "Quota App 6",
        "1.0.0",
        vec!["storage.local"],
    );
    let (st_6, _, body_6) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&req_6),
    )
    .await;
    assert_eq!(
        st_6,
        StatusCode::TOO_MANY_REQUESTS,
        "body: {}",
        String::from_utf8_lossy(&body_6)
    );

    // 2. Non-admin: 1 initial app + 20 updates succeed, 21st update returns 429.
    for patch in 0..=20 {
        let (req, _, _) = build_valid_fapp_submission_request(
            "com.example.update-burst",
            "update-burst",
            "Update Burst",
            &format!("1.0.{patch}"),
            vec!["storage.local"],
        );
        let (st, _, body) = send_json(
            &app,
            "POST",
            "/api/v1/fabushi/apps/submissions",
            Some(&bob_tok),
            Some(&req),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CREATED,
            "patch {patch} failed: {}",
            String::from_utf8_lossy(&body)
        );
    }
    let (req_u21, _, _) = build_valid_fapp_submission_request(
        "com.example.update-burst",
        "update-burst",
        "Update Burst",
        "1.0.21",
        vec!["storage.local"],
    );
    let (st_u21, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&bob_tok),
        Some(&req_u21),
    )
    .await;
    assert_eq!(st_u21, StatusCode::TOO_MANY_REQUESTS);

    // 3. Admin is exempt from the 5 new apps/day limit (6th succeeds).
    for i in 1..=6 {
        let (req, _, _) = build_valid_fapp_submission_request(
            &format!("com.example.admin-app-{i}"),
            &format!("admin-app-{i}"),
            &format!("Admin App {i}"),
            "1.0.0",
            vec!["storage.local"],
        );
        let (st, _, body) = send_json(
            &app,
            "POST",
            "/api/v1/fabushi/apps/submissions",
            Some(&admin_tok),
            Some(&req),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::CREATED,
            "admin app #{i} failed: {}",
            String::from_utf8_lossy(&body)
        );
    }
}

#[tokio::test]
async fn fapp_submission_client_sdk_live_http_roundtrip() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 310_081, "alice_sdk", false);
    let (_, bob_tok) = seed_user(&state, 310_082, "bob_sdk", false);
    let (_, _admin_tok) = seed_user(&state, 310_083, "admin_sdk", true);
    let router = build_router_with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    let client = HttpClient::new(format!("http://{addr}"));
    let (req, _, _) = build_valid_fapp_submission_request(
        "com.example.sdk-e2e",
        "sdk-e2e",
        "SDK E2E MiniApp",
        "1.0.0",
        vec!["storage.local"],
    );

    let sub = client
        .submit_fapp_store_submission(&alice_tok, &req)
        .await
        .expect("submit via HttpClient");
    assert_eq!(sub.status, "published");
    assert_eq!(sub.deep_link, "fabushi://apps/sdk-e2e");

    let cat = client
        .list_fapp_catalog_filtered(None, &FappCatalogQuery::default(), Some("fappBundle"))
        .await
        .expect("list filtered catalog");
    assert!(cat.items.iter().any(|i| i.id == "com.example.sdk-e2e"));

    let mine = client
        .list_my_fapp_submissions(&alice_tok)
        .await
        .expect("list mine");
    assert_eq!(mine.items.len(), 1);
    assert_eq!(mine.items[0].app_id, "com.example.sdk-e2e");

    let unpub = client
        .unpublish_fapp_app(&alice_tok, "com.example.sdk-e2e", Some("testing"))
        .await
        .expect("unpublish");
    assert_eq!(unpub.status, "unpublished");

    let repub = client
        .republish_fapp_app(&alice_tok, "com.example.sdk-e2e")
        .await
        .expect("republish");
    assert_eq!(repub.status, "published");

    let rep = client
        .report_fapp_app(
            &bob_tok,
            "com.example.sdk-e2e",
            &ReportAppRequest {
                reason: "spam".to_string(),
                detail: Some("test report".to_string()),
            },
        )
        .await
        .expect("report");
    assert!(rep.reported);
    assert_eq!(rep.report_count, 1);
    assert!(!rep.quarantined);
}

#[tokio::test]
async fn domain_challenge_verify_submit_and_admin_review_queue_full_lifecycle() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 320_001, "alice_owner", false);
    let (_, bob_tok) = seed_user(&state, 320_002, "bob_squatter", false);
    let (admin_id, admin_tok) = seed_user(&state, 320_003, "mod_admin", true);
    let app = build_router_with_state(Arc::clone(&state));

    let inspection = mock_sarvakosa_inspection("https://sarvakosa.com/", "https://sarvakosa.com");
    let insp_clone = inspection.clone();
    let web_probe: HostedUrlProbeFn = Arc::new(move |_| Ok(insp_clone.clone()));
    let domain_probe: DomainVerifyProbeFn =
        Arc::new(move |host, cid, _tok, method| {
            let now_ms = Utc::now().timestamp_millis();
            Ok(fabushi_harness::apps::DomainVerificationProof {
                method,
                normalized_host: host.clone(),
                challenge_id: cid,
                verified_at_ms: now_ms,
                reverify_due_at_ms: now_ms
                    + fabushi_harness::apps::DOMAIN_VERIFY_REVERIFY_INTERVAL_MS,
                resolved_ips: vec!["93.184.216.34".to_string()],
                probe_target: format!("https://{host}/.well-known/fabushi-site-verification.txt"),
                authorized_publishers: Vec::new(),
            })
        });

    TEST_HOSTED_URL_PROBE
        .scope(web_probe, async {
            TEST_DOMAIN_VERIFY_PROBE
                .scope(domain_probe, async {
                    // 1. Unverified third-party website submission -> 403 domain_ownership_unverified.
                    let req = build_hosted_submission_request(&inspection, None);
                    let (st_unv, _, unv_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/submissions",
                        Some(&alice_tok),
                        Some(&req),
                    )
                    .await;
                    assert_eq!(st_unv, StatusCode::FORBIDDEN);
                    let unv_json: Value = serde_json::from_slice(&unv_body).unwrap();
                    assert_eq!(unv_json["error"], "domain_ownership_unverified");

                    // 2. Alice creates domain challenge & verifies via well_known_file.
                    let (st_chg, _, chg_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/domain-challenges",
                        Some(&alice_tok),
                        Some(&CreateDomainChallengeRequest {
                            host_or_url: "https://Sarvakosa.com/index".to_string(),
                        }),
                    )
                    .await;
                    assert_eq!(
                        st_chg,
                        StatusCode::CREATED,
                        "body: {}",
                        String::from_utf8_lossy(&chg_body)
                    );
                    let chg: DomainChallengeDto = serde_json::from_slice(&chg_body).unwrap();
                    assert_eq!(chg.normalized_host, "sarvakosa.com");
                    assert!(chg.token.starts_with(fabushi_harness::apps::DOMAIN_VERIFY_TOKEN_PREFIX));

                    let (st_ver, _, ver_body) = send_json(
                        &app,
                        "POST",
                        &format!("/api/v1/fabushi/apps/domain-challenges/{}/verify", chg.challenge_id),
                        Some(&alice_tok),
                        Some(&VerifyDomainChallengeRequest {
                            method: "well_known_file".to_string(),
                        }),
                    )
                    .await;
                    assert_eq!(
                        st_ver,
                        StatusCode::OK,
                        "body: {}",
                        String::from_utf8_lossy(&ver_body)
                    );
                    let ver: VerifyDomainChallengeResponse = serde_json::from_slice(&ver_body).unwrap();
                    assert!(ver.verified);
                    assert_eq!(ver.normalized_host, "sarvakosa.com");
                    assert_eq!(ver.method, "well_known_file");

                    // GET /domains/mine lists Alice's verified domain.
                    let (st_doms, _, doms_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/domains/mine",
                        Some(&alice_tok),
                        None,
                        Vec::new(),
                    )
                    .await;
                    assert_eq!(st_doms, StatusCode::OK);
                    let doms: MyVerifiedDomainsResponse = serde_json::from_slice(&doms_body).unwrap();
                    assert_eq!(doms.domains.len(), 1);
                    assert_eq!(doms.domains[0].normalized_host, "sarvakosa.com");

                    // 3. Anti-squatting: Bob CANNOT submit Alice's verified domain -> 409 domain_owned_by_another_publisher.
                    let (st_squat, _, squat_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/submissions",
                        Some(&bob_tok),
                        Some(&req),
                    )
                    .await;
                    assert_eq!(st_squat, StatusCode::CONFLICT);
                    let squat_json: Value = serde_json::from_slice(&squat_body).unwrap();
                    assert_eq!(squat_json["error"], "domain_owned_by_another_publisher");

                    // 4. Alice submits -> official AI moderation approves and auto-publishes immediately (`published`).
                    let (st_sub, _, sub_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/submissions",
                        Some(&alice_tok),
                        Some(&req),
                    )
                    .await;
                    assert_eq!(st_sub, StatusCode::CREATED);
                    let sub: SubmitStoreAppResponse = serde_json::from_slice(&sub_body).unwrap();
                    assert_eq!(sub.status, "published");

                    let (_, _, pre_cat_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl",
                        None,
                        None,
                        Vec::new(),
                    )
                    .await;
                    let pre_cat: AppCatalogResponse = serde_json::from_slice(&pre_cat_body).unwrap();
                    assert!(pre_cat.items.iter().any(|i| i.id == "web.thirdparty.com.sarvakosa"));

                    // 5. Non-admin CANNOT access review queue or decide -> 403.
                    let (st_q_forbid, _, _) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/admin/review-queue",
                        Some(&alice_tok),
                        None,
                        Vec::new(),
                    )
                    .await;
                    assert_eq!(st_q_forbid, StatusCode::FORBIDDEN);
                    let (st_dec_forbid, _, _) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&alice_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "approve".to_string(),
                            ..AdminReviewDecisionRequest::default()
                        }),
                    )
                    .await;
                    assert_eq!(st_dec_forbid, StatusCode::FORBIDDEN);

                    // 6. Admin review-queue is empty because AI auto-published (zero human review queue).
                    let (st_q, _, q_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/admin/review-queue",
                        Some(&admin_tok),
                        None,
                        Vec::new(),
                    )
                    .await;
                    assert_eq!(st_q, StatusCode::OK);
                    let queue: AdminReviewQueueResponse = serde_json::from_slice(&q_body).unwrap();
                    assert_eq!(queue.total, 0);

                    // 7. Emergency admin suspend -> suspended -> admin restores -> published (zero human pre-review queue).
                    let (st_sus, _, sus_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&admin_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "suspend".to_string(),
                            reason_codes: vec!["policy_violation".to_string()],
                            notes: Some("Emergency admin suspension test".to_string()),
                            version: None,
                        }),
                    )
                    .await;
                    assert_eq!(st_sus, StatusCode::OK, "suspend failed: {}", String::from_utf8_lossy(&sus_body));
                    let sus: AdminReviewDecisionResponse = serde_json::from_slice(&sus_body).unwrap();
                    assert_eq!(sus.status, "suspended");
                    assert_eq!(sus.reviewed_by_user_id, admin_id.0 as i64);

                    // Admin restores suspended listing back to published via `approve`!
                    let (st_res, _, res_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&admin_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "approve".to_string(),
                            reason_codes: Vec::new(),
                            notes: Some("Restored after verification".to_string()),
                            version: None,
                        }),
                    )
                    .await;
                    assert_eq!(st_res, StatusCode::OK, "restore failed: {}", String::from_utf8_lossy(&res_body));
                    let restored: AdminReviewDecisionResponse = serde_json::from_slice(&res_body).unwrap();
                    assert_eq!(restored.status, "published");

                    // Public catalog now shows verified domain badge & clean publisher username!
                    let (_, _, pub_cat_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl",
                        None,
                        None,
                        Vec::new(),
                    )
                    .await;
                    let pub_cat: AppCatalogResponse = serde_json::from_slice(&pub_cat_body).unwrap();
                    assert_eq!(pub_cat.items.len(), 1);
                    assert!(pub_cat.items[0].domain_verified);
                    assert_eq!(pub_cat.items[0].verified_domain.as_deref(), Some("sarvakosa.com"));
                    assert_eq!(pub_cat.items[0].publisher_username.as_deref(), Some("alice_owner"));

                    // 8. Admin suspend -> revoke (terminal: subsequent approve returns 409 Conflict!).
                    let (st_susp, _, _) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&admin_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "suspend".to_string(),
                            reason_codes: vec!["policy_violation".to_string()],
                            notes: Some("Temporary freeze".to_string()),
                            version: None,
                        }),
                    )
                    .await;
                    assert_eq!(st_susp, StatusCode::OK);

                    let (st_rev, _, _) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&admin_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "revoke".to_string(),
                            reason_codes: vec!["malicious_or_phishing".to_string()],
                            notes: Some("Permanent takedown".to_string()),
                            version: None,
                        }),
                    )
                    .await;
                    assert_eq!(st_rev, StatusCode::OK);

                    let (st_after_rev, _, _) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/decision",
                        Some(&admin_tok),
                        Some(&AdminReviewDecisionRequest {
                            decision: "approve".to_string(),
                            ..AdminReviewDecisionRequest::default()
                        }),
                    )
                    .await;
                    assert_eq!(st_after_rev, StatusCode::CONFLICT);

                    // 9. Audit log is readable by publisher and admin, forbidden to unrelated Bob.
                    let (st_bob_aud, _, _) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/audit-log",
                        Some(&bob_tok),
                        None,
                        Vec::new(),
                    )
                    .await;
                    assert_eq!(st_bob_aud, StatusCode::FORBIDDEN);

                    let (st_aud, _, aud_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/admin/web.thirdparty.com.sarvakosa/audit-log",
                        Some(&alice_tok),
                        None,
                        Vec::new(),
                    )
                    .await;
                    assert_eq!(st_aud, StatusCode::OK);
                    let audit_log: AppAuditLogResponse = serde_json::from_slice(&aud_body).unwrap();
                    assert!(audit_log.entries.len() >= 4);
                    assert_eq!(audit_log.entries[0].action, "revoke");
                })
                .await;
        })
        .await;
}

#[tokio::test]
async fn verified_domain_owner_dispute_immediately_freezes_squatted_listing() {
    let state = new_test_state();
    let (squatter_id, squatter_tok) = seed_user(&state, 320_101, "squatter_user", false);
    let (_, real_owner_tok) = seed_user(&state, 320_102, "real_owner", false);
    let (_, admin_tok) = seed_user(&state, 320_103, "dispute_admin", true);
    // Suppose squatter previously had a published listing for sarvakosa.com.
    seed_verified_domain(&state, squatter_id, "sarvakosa.com");
    let app = build_router_with_state(Arc::clone(&state));

    let inspection = mock_sarvakosa_inspection("https://sarvakosa.com/", "https://sarvakosa.com");
    let insp_clone = inspection.clone();
    let web_probe: HostedUrlProbeFn = Arc::new(move |_| Ok(insp_clone.clone()));
    let domain_probe: DomainVerifyProbeFn = Arc::new(move |host, cid, _tok, method| {
        let now_ms = Utc::now().timestamp_millis();
        Ok(fabushi_harness::apps::DomainVerificationProof {
            method,
            normalized_host: host.clone(),
            challenge_id: cid,
            verified_at_ms: now_ms,
            reverify_due_at_ms: now_ms + fabushi_harness::apps::DOMAIN_VERIFY_REVERIFY_INTERVAL_MS,
            resolved_ips: vec!["93.184.216.34".to_string()],
            probe_target: format!("https://{host}/.well-known/fabushi-site-verification.txt"),
            authorized_publishers: Vec::new(),
        })
    });

    TEST_HOSTED_URL_PROBE
        .scope(web_probe, async {
            TEST_DOMAIN_VERIFY_PROBE
                .scope(domain_probe, async {
                    let req = build_hosted_submission_request(&inspection, None);
                    let (st_sub, _, _) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/submissions",
                        Some(&squatter_tok),
                        Some(&req),
                    )
                    .await;
                    assert_eq!(st_sub, StatusCode::CREATED);
                    admin_approve_app(&app, &admin_tok, "web.thirdparty.com.sarvakosa").await;

                    // Real domain owner completes fresh cryptographic challenge for sarvakosa.com.
                    let (st_c, _, c_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/domain-challenges",
                        Some(&real_owner_tok),
                        Some(&CreateDomainChallengeRequest {
                            host_or_url: "sarvakosa.com".to_string(),
                        }),
                    )
                    .await;
                    assert_eq!(st_c, StatusCode::CREATED);
                    let chg: DomainChallengeDto = serde_json::from_slice(&c_body).unwrap();
                    let (st_v, _, _) = send_json(
                        &app,
                        "POST",
                        &format!("/api/v1/fabushi/apps/domain-challenges/{}/verify", chg.challenge_id),
                        Some(&real_owner_tok),
                        Some(&VerifyDomainChallengeRequest {
                            method: "auto".to_string(),
                        }),
                    )
                    .await;
                    assert_eq!(st_v, StatusCode::OK);

                    // Real owner submits ownership dispute -> squatted listing immediately frozen (`suspended`).
                    let (st_disp, _, disp_body) = send_json(
                        &app,
                        "POST",
                        "/api/v1/fabushi/apps/disputes/domain-ownership",
                        Some(&real_owner_tok),
                        Some(&DomainOwnershipDisputeRequest {
                            challenge_id: chg.challenge_id.clone(),
                            reason: "unauthorized_wrapper".to_string(),
                            detail: Some("I operate sarvakosa.com".to_string()),
                        }),
                    )
                    .await;
                    assert_eq!(
                        st_disp,
                        StatusCode::OK,
                        "body: {}",
                        String::from_utf8_lossy(&disp_body)
                    );
                    let disp: DomainOwnershipDisputeResponse =
                        serde_json::from_slice(&disp_body).unwrap();
                    assert!(disp.frozen);
                    assert_eq!(disp.app_status, "suspended");
                    assert_eq!(disp.normalized_host, "sarvakosa.com");

                    // Frozen listing disappears immediately from public catalog.
                    let (_, _, cat_body) = send_raw(
                        &app,
                        "GET",
                        "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl",
                        None,
                        None,
                        Vec::new(),
                    )
                    .await;
                    let cat: AppCatalogResponse = serde_json::from_slice(&cat_body).unwrap();
                    assert!(cat.items.is_empty());
                })
                .await;
        })
        .await;
}

#[tokio::test]
async fn personal_web_shortcuts_crud_isolated_per_user_and_rejects_ssrf() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 320_201, "alice_sc", false);
    let (_, bob_tok) = seed_user(&state, 320_202, "bob_sc", false);
    let app = build_router_with_state(state);

    // 1. SSRF / non-HTTPS shortcut URLs rejected -> 400.
    for bad in [
        "http://sarvakosa.com/",
        "https://127.0.0.1/",
        "https://169.254.169.254/latest/meta-data",
        "javascript:alert(1)",
    ] {
        let (st, _, _) = send_json(
            &app,
            "PUT",
            "/api/v1/fabushi/apps/shortcuts/bad_1",
            Some(&alice_tok),
            Some(&UpsertPersonalWebShortcutRequest {
                shortcut_id: None,
                title: "Bad".to_string(),
                url: bad.to_string(),
                ..UpsertPersonalWebShortcutRequest::default()
            }),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad}");
    }

    // 2. Alice saves a private shortcut to https://sarvakosa.com/ -> visible ONLY to Alice, NEVER in public catalog.
    let (st_put, _, put_body) = send_json(
        &app,
        "PUT",
        "/api/v1/fabushi/apps/shortcuts/sarvakosa",
        Some(&alice_tok),
        Some(&UpsertPersonalWebShortcutRequest {
            shortcut_id: None,
            title: "梵音宝典".to_string(),
            url: "https://sarvakosa.com/".to_string(),
            category: Some("reference".to_string()),
            pinned: Some(true),
            ..UpsertPersonalWebShortcutRequest::default()
        }),
    )
    .await;
    assert_eq!(st_put, StatusCode::OK);
    let sc: PersonalWebShortcutDto = serde_json::from_slice(&put_body).unwrap();
    assert_eq!(sc.shortcut_id, "sarvakosa");
    assert_eq!(sc.canonical_origin, "https://sarvakosa.com");
    assert!(sc.pinned);

    let (_, _, alice_list_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/shortcuts",
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    let alice_list: PersonalWebShortcutsResponse = serde_json::from_slice(&alice_list_body).unwrap();
    assert_eq!(alice_list.shortcuts.len(), 1);

    let (_, _, bob_list_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/shortcuts",
        Some(&bob_tok),
        None,
        Vec::new(),
    )
    .await;
    let bob_list: PersonalWebShortcutsResponse = serde_json::from_slice(&bob_list_body).unwrap();
    assert!(bob_list.shortcuts.is_empty());

    let (_, _, pub_cat_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog?distributionKind=hostedUrl",
        None,
        None,
        Vec::new(),
    )
    .await;
    let pub_cat: AppCatalogResponse = serde_json::from_slice(&pub_cat_body).unwrap();
    assert!(pub_cat.items.is_empty());

    // 3. Delete shortcut removes it for Alice.
    let (st_del, _, _) = send_raw(
        &app,
        "DELETE",
        "/api/v1/fabushi/apps/shortcuts/sarvakosa",
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);
    let (_, _, after_del_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/shortcuts",
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    let after_del: PersonalWebShortcutsResponse = serde_json::from_slice(&after_del_body).unwrap();
    assert!(after_del.shortcuts.is_empty());
}

#[tokio::test]
async fn direct_packages_and_legacy_miniapps_bypasses_are_closed() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 320_301, "alice_bypass", false);
    let (_, bob_tok) = seed_user(&state, 320_302, "bob_viewer", false);
    let bot = state
        .db
        .create_registered_bot(
            alice_id.0 as i64,
            "alice_helper_bot",
            "Alice Helper Bot",
            "Helper",
            "About",
            "Persona",
            "",
            "",
            "[]",
            false,
            true,
        )
        .expect("create bot");
    let app = build_router_with_state(Arc::clone(&state));

    // 1. Direct POST /api/v1/fabushi/apps/packages by non-admin passes official AI review and auto-publishes.
    let (_, pkg_bytes, _) = build_signed_fapp_with_html(
        "com.example.direct-pkg",
        "direct-pkg",
        "Direct Pkg",
        "1.0.0",
        HarnessTrustTier::Community,
        vec!["storage.local"],
        "<!doctype html><html><body><h1>Safe</h1></body></html>",
    );
    let (st_pkg, _, _) = send_raw(
        &app,
        "POST",
        "/api/v1/fabushi/apps/packages",
        Some(&alice_tok),
        Some(FABUSHI_FAPP_MIME_TYPE),
        pkg_bytes,
    )
    .await;
    assert_eq!(st_pkg, StatusCode::CREATED);
    let (st_pub_det, _, _) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog/com.example.direct-pkg",
        Some(&bob_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_pub_det, StatusCode::OK);

    // 2. Legacy POST /api/v1/miniapps rejects SSRF/HTTP external URLs -> 400 and rejects malformed `.` bot_username.
    let (st_bad_bot, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/miniapps",
        Some(&alice_tok),
        Some(&serde_json::json!({
            "bot_username": ".",
            "short_name": "badbot",
            "title": "Bad Bot App"
        })),
    )
    .await;
    assert_eq!(st_bad_bot, StatusCode::BAD_REQUEST);

    let (st_ssrf, _, _) = send_json(
        &app,
        "POST",
        "/api/v1/miniapps",
        Some(&alice_tok),
        Some(&serde_json::json!({
            "bot_username": bot.username,
            "short_name": "ssrfapp",
            "title": "SSRF App",
            "web_url": "http://169.254.169.254/latest/meta-data"
        })),
    )
    .await;
    assert_eq!(st_ssrf, StatusCode::BAD_REQUEST);

    // 3. Unverified external HTTPS URL on POST /api/v1/miniapps is saved as PRIVATE (`is_published == false`), NOT public!
    let (st_priv, _, priv_body) = send_json(
        &app,
        "POST",
        "/api/v1/miniapps",
        Some(&alice_tok),
        Some(&serde_json::json!({
            "bot_username": bot.username,
            "short_name": "unvweb",
            "title": "Unverified External",
            "web_url": "https://unverified-thirdparty.org/"
        })),
    )
    .await;
    assert_eq!(
        st_priv,
        StatusCode::CREATED,
        "body: {}",
        String::from_utf8_lossy(&priv_body)
    );
    let stored = state
        .db
        .get_mini_app(&bot.username, "unvweb")
        .expect("query miniapp")
        .expect("miniapp stored");
    assert!(
        !stored.is_published,
        "unverified external web_url MUST NOT be published to public catalog"
    );
}

#[tokio::test]
async fn paid_fapp_download_gating_entitlement_jwt_and_revocation_e2e() {
    let state = new_test_state();
    let app = build_router_with_state(Arc::clone(&state));
    let (_owner_uid, owner_tok) = seed_user(&state, 9001, "paid_owner", false);
    let (buyer_uid, buyer_tok) = seed_user(&state, 9002, "paid_buyer", false);

    let app_id = "com.example.pro-wheel";
    let version = "1.0.0";
    let mut manifest = fabushi_harness::apps::FabushiAppManifestV1::default();
    manifest.id = app_id.to_string();
    manifest.slug = "pro-wheel".to_string();
    manifest.name = "Pro Wheel".to_string();
    manifest.version = version.to_string();
    manifest.description = "Commercial paid plugin with offline entitlement lease".to_string();
    manifest.author.name = "Pro Studio".to_string();
    manifest.license = Some("LicenseRef-Proprietary".to_string());
    manifest.trust_tier = fabushi_harness::apps::AppTrustTier::Community;
    manifest.entry.web_dir = Some("ui/web".to_string());
    manifest.entry.web_index = Some("ui/web/index.html".to_string());
    manifest.source_policy = Some(fabushi_harness::apps::AppSourcePolicySpec {
        visibility: fabushi_harness::apps::AppSourceVisibility::Closed,
        allow_ai_read: false,
        allow_ai_derive: false,
        require_attribution: true,
    });
    manifest.monetization = Some(fabushi_harness::apps::AppMonetizationSpec {
        pricing_model: fabushi_harness::apps::AppPricingModel::OneTime,
        price_minor: Some(1999),
        currency: Some("USD".to_string()),
        subscription_period_secs: None,
        require_entitlement_for_download: true,
        require_entitlement_for_launch: true,
        entitlement_lease_secs: Some(604_800),
    });

    let (sk, _) = generate_ed25519_keypair().expect("ed25519 keypair");
    let mut builder = FappPackageBuilder::new(manifest).expect("valid paid manifest");
    builder
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body><h1>Pro Wheel</h1></body></html>".to_vec(),
        )
        .expect("add index.html");
    let fapp_bytes = builder.build_signed(&sk, "paid-k1").expect("pack paid fapp");

    // Publish package as owner.
    let (st_pub, _, pub_body) = send_raw(
        &app,
        "POST",
        "/api/v1/fabushi/apps/packages",
        Some(&owner_tok),
        Some(FABUSHI_FAPP_MIME_TYPE),
        fapp_bytes.clone(),
    )
    .await;
    assert_eq!(
        st_pub,
        StatusCode::CREATED,
        "publish failed: {}",
        String::from_utf8_lossy(&pub_body)
    );

    // Catalog item exposes sourcePolicy and monetization metadata.
    let (st_cat, _, cat_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/catalog/{app_id}"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK);
    let cat_item: gpui_telegram_proto::miniapp_package_contracts::AppCatalogItemDto =
        serde_json::from_slice(&cat_body).expect("catalog item json");
    assert_eq!(
        cat_item.source_policy.as_ref().map(|s| s.visibility),
        Some(gpui_telegram_proto::miniapp_package_contracts::AppSourceVisibility::Closed)
    );
    assert_eq!(
        cat_item.monetization.as_ref().map(|m| m.pricing_model),
        Some(gpui_telegram_proto::miniapp_package_contracts::AppPricingModel::OneTime)
    );

    let dl_path = format!("/api/v1/fabushi/apps/packages/{app_id}/{version}.zip");

    // 1. Anonymous download -> 401 Unauthorized.
    let (st_anon, _, _) = send_raw(&app, "GET", &dl_path, None, None, Vec::new()).await;
    assert_eq!(st_anon, StatusCode::UNAUTHORIZED);

    // 2. Non-entitled buyer download -> 402 Payment Required.
    let (st_unpaid, _, unpaid_body) =
        send_raw(&app, "GET", &dl_path, Some(&buyer_tok), None, Vec::new()).await;
    assert_eq!(
        st_unpaid,
        StatusCode::PAYMENT_REQUIRED,
        "body: {}",
        String::from_utf8_lossy(&unpaid_body)
    );

    // 3. Owner can always download with `Cache-Control: private, no-store`.
    let (st_owner_dl, owner_headers, owner_bytes) =
        send_raw(&app, "GET", &dl_path, Some(&owner_tok), None, Vec::new()).await;
    assert_eq!(st_owner_dl, StatusCode::OK);
    assert_eq!(owner_bytes, fapp_bytes);
    assert_eq!(
        owner_headers
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );

    // 4. Buyer entitlement check before purchase -> entitled=false, no JWT.
    let ent_path = format!("/api/v1/fabushi/apps/{app_id}/entitlement");
    let (st_ent0, ent0_headers, ent0_body) = send_json(
        &app,
        "POST",
        &ent_path,
        Some(&buyer_tok),
        Some(&serde_json::json!({ "deviceId": "dev-mac-42" })),
    )
    .await;
    assert_eq!(st_ent0, StatusCode::OK);
    assert_eq!(
        ent0_headers
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
    let ent0: gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementResponse =
        serde_json::from_slice(&ent0_body).expect("ent0 json");
    assert!(!ent0.entitled);
    assert!(ent0.entitlement_token.is_none());

    // 5. Grant purchased entitlement for an order -> download 200 OK & ES256 lease verifies offline against /.well-known/jwks.json!
    let now_ms = chrono::Utc::now().timestamp_millis();
    state
        .db
        .miniapp_grant_entitlement(
            app_id,
            buyer_uid,
            gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind::Purchased,
            Some("pro-lifetime"),
            Some("ord_mapp_test_ent_01"),
            None,
            now_ms,
        )
        .expect("grant entitlement");

    let (st_paid_dl, paid_headers, paid_bytes) =
        send_raw(&app, "GET", &dl_path, Some(&buyer_tok), None, Vec::new()).await;
    assert_eq!(st_paid_dl, StatusCode::OK);
    assert_eq!(paid_bytes, fapp_bytes);
    assert_eq!(
        paid_headers
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );

    let (st_ent1, _, ent1_body) = send_json(
        &app,
        "POST",
        &ent_path,
        Some(&buyer_tok),
        Some(&serde_json::json!({ "deviceId": "dev-mac-42" })),
    )
    .await;
    assert_eq!(st_ent1, StatusCode::OK);
    let ent1: gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementResponse =
        serde_json::from_slice(&ent1_body).expect("ent1 json");
    assert!(ent1.entitled);
    assert_eq!(
        ent1.entitlement_kind,
        gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementKind::Purchased
    );
    let jwt = ent1.entitlement_token.as_deref().expect("signed lease JWT");

    // Fetch public JWKS and verify the ES256 entitlement lease completely offline!
    let (st_jwks, _, jwks_body) =
        send_raw(&app, "GET", "/.well-known/jwks.json", None, None, Vec::new()).await;
    assert_eq!(st_jwks, StatusCode::OK);
    let jwks: fabushi_subscription::actor_jwt::JwksDocument =
        serde_json::from_slice(&jwks_body).expect("jwks doc");
    let verified = fabushi_subscription::miniapp_entitlement::verify_miniapp_entitlement_token(
        &jwks,
        jwt,
        None,
        app_id,
        ent1.open_id.as_deref(),
        Some("dev-mac-42"),
        chrono::Utc::now().timestamp(),
    )
    .expect("offline ES256 verification must pass");
    assert_eq!(verified.aud, app_id);
    assert_eq!(verified.order_id.as_deref(), Some("ord_mapp_test_ent_01"));
    assert_eq!(verified.device_id.as_deref(), Some("dev-mac-42"));

    // 6. Revoke order entitlement (as on full refund) -> download returns 402 and /entitlement returns entitled=false!
    let revoked = state
        .db
        .miniapp_revoke_entitlement_for_order("ord_mapp_test_ent_01", now_ms + 1000)
        .expect("revoke");
    assert_eq!(revoked, 1);

    let (st_revoked_dl, _, _) =
        send_raw(&app, "GET", &dl_path, Some(&buyer_tok), None, Vec::new()).await;
    assert_eq!(st_revoked_dl, StatusCode::PAYMENT_REQUIRED);

    let (st_ent2, _, ent2_body) = send_json(
        &app,
        "POST",
        &ent_path,
        Some(&buyer_tok),
        Some(&serde_json::json!({ "deviceId": "dev-mac-42" })),
    )
    .await;
    assert_eq!(st_ent2, StatusCode::OK);
    let ent2: gpui_telegram_proto::miniapp_auth_payments_contracts::MiniAppEntitlementResponse =
        serde_json::from_slice(&ent2_body).expect("ent2 json");
    assert!(!ent2.entitled);
    assert!(ent2.entitlement_token.is_none());
}

