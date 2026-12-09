use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use fabushi_harness::apps::{
    AppAuthorSpec, AppCapabilitiesSpec, AppDistributionKind as HarnessDistKind, AppEntrypointsSpec,
    AppPlatform as HarnessPlatform, AppSourceTrack as HarnessSourceTrack,
    AppStoreListingSpec as HarnessListingSpec, AppTrustTier as HarnessTrustTier,
    FabushiAppManifestV1 as HarnessManifest, FappPackageBuilder, FappVerificationPolicy,
    OFFICIAL_REVIEW_RUBRIC_VERSION, PreflightReport, ReviewDecision, ReviewDimensionScores,
    ReviewTokenUsage, ReviewVerdict, SubmissionDraft, SubmissionStatus, generate_ed25519_keypair,
    inspect_and_verify_fapp, run_preflight_fapp, sha256_hex, sign_review_attestation,
};
use gpui_telegram_agent::hermes::{MiniAppStudioHostBridge, ReviewQuotaProviderInfo};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::miniapp_package_contracts::{
    AppCatalogItemDto, AppCatalogResponse, AppDistributionKind, AppSourceTrack, AppTrustTier,
    FABUSHI_FAPP_MIME_TYPE, FabushiAppManifestV1,
};
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppBumpVersionResponse, MiniAppChannelUpdateRequest,
    MiniAppChannelUpdateResponse, MiniAppCommitRequest, MiniAppCommitResponse,
    MiniAppDiffResponse, MiniAppFileUpsertDto, MiniAppForkRequest, MiniAppForkResponse,
    MiniAppGitHubLinkRequest, MiniAppReleaseChannel, MiniAppRepoAuthorKind, MiniAppRepoInfoDto,
    MiniAppRepoPreflightResponse, MiniAppRevertRequest, MiniAppRevisionsResponse,
    MiniAppTreeResponse, SemVerBumpKind, USER_VAULT_CATEGORY_DEVELOPER_KEYS,
    USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
};
use gpui_telegram_proto::miniapp_submission_contracts::{
    LocalAiReviewAttestationDto, MyAppSubmissionsResponse, PreflightReportDto,
    SubmitStoreAppRequest, SubmitStoreAppResponse,
};
use gpui_telegram_proto::user_vault::UpsertUserVaultItemRequest;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::fapp_repo_store::MiniAppChannelsResponse;
use gpui_telegram_server::db::fapp_store::NewFappPackage;
use gpui_telegram_server::db::schema::UserRecord;
use gpui_telegram_server::routes::fapp_apps::HEADER_FABUSHI_PACKAGE_SHA256;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use serde_json::Value;
use tower::ServiceExt;

fn new_test_state() -> Arc<AppState> {
    let mut cfg = ServerConfig::default();
    cfg.rate_limit_rps = 0;
    cfg.rate_limit_burst = 0;
    Arc::new(AppState::new(cfg))
}

fn seed_user(state: &AppState, user_id: u64, username: &str, is_support: bool) -> (UserId, String) {
    let now_ms = chrono::Utc::now().timestamp_millis();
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
        .issue_session(user_id, "test-device-repo", "gpui_desktop", "2.19.0", 1, 3600)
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

fn make_manifest(
    app_id: &str,
    slug: &str,
    name: &str,
    version: &str,
    trust_tier: HarnessTrustTier,
    required_caps: Vec<&str>,
) -> HarnessManifest {
    HarnessManifest {
        id: app_id.to_string(),
        slug: slug.to_string(),
        name: name.to_string(),
        version: version.to_string(),
        description: format!("{name} — offline-first cloud-authored Fabushi miniapp"),
        author: AppAuthorSpec {
            name: "Alice Builder".to_string(),
            ..AppAuthorSpec::default()
        },
        category: "productivity".to_string(),
        trust_tier,
        platforms: vec![
            HarnessPlatform::Desktop,
            HarnessPlatform::Ios,
            HarnessPlatform::Android,
            HarnessPlatform::Web,
            HarnessPlatform::Extension,
        ],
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
            tagline: Some("Cloud-synced MiniApp".to_string()),
            tags: vec!["notes".to_string(), "cloud".to_string()],
            release_notes: Some(format!("Release v{version} notes")),
            source_track: HarnessSourceTrack::BotCoCreated,
            ..HarnessListingSpec::default()
        }),
        ..HarnessManifest::default()
    }
}

fn make_passing_verdict(content_sha256: &str) -> ReviewVerdict {
    let dims = ReviewDimensionScores {
        security_malware: 96,
        privacy_permissions: 95,
        content_legal_safety: 95,
        functionality_renderability: 94,
        metadata_store_quality: 92,
        url_web_safety: 96,
    };
    ReviewVerdict {
        decision: ReviewDecision::Approve,
        rubric_version: OFFICIAL_REVIEW_RUBRIC_VERSION.to_string(),
        content_sha256: content_sha256.to_string(),
        overall_score: dims.weighted_overall(),
        dimensions: dims,
        blocking_issues: Vec::new(),
        warnings: Vec::new(),
        summary: "Clean verified MiniApp build.".to_string(),
        fix_hints: Vec::new(),
    }
}

fn build_signed_submission(
    app_id: &str,
    slug: &str,
    name: &str,
    version: &str,
    required_caps: Vec<&str>,
    html: &str,
    channel: Option<&str>,
    sk_opt: Option<&SigningKey>,
) -> (SubmitStoreAppRequest, Vec<u8>, SigningKey) {
    let manifest = make_manifest(
        app_id,
        slug,
        name,
        version,
        HarnessTrustTier::Community,
        required_caps,
    );
    let mut builder = FappPackageBuilder::new(manifest.clone()).expect("valid manifest");
    builder
        .add_file(
            "ui/schema.json",
            br#"{"title":"MiniApp","widgets":[{"type":"text","text":"Hello"}]}"#.to_vec(),
        )
        .expect("add schema");
    builder
        .add_file("ui/web/index.html", html.as_bytes().to_vec())
        .expect("add index.html");
    let sk = match sk_opt {
        Some(existing) => existing.clone(),
        None => generate_ed25519_keypair().expect("keypair").0,
    };
    let bytes = builder
        .build_signed(&sk, format!("{slug}-key"))
        .expect("build signed fapp");
    let policy = FappVerificationPolicy::default()
        .allow_local_dev(false)
        .allow_self_signed_community(true);
    let analysis = run_preflight_fapp(&bytes, &policy).expect("preflight");
    assert!(analysis.report.passed, "expected clean preflight");
    let verdict = make_passing_verdict(&analysis.report.content_sha256);
    let att = sign_review_attestation(
        &analysis.report,
        verdict,
        "anthropic",
        "claude-sonnet-4",
        ReviewTokenUsage {
            input_tokens: 900,
            output_tokens: 240,
            total_tokens: 1140,
        },
        "2.19.0",
        &sk,
    );
    let proto_manifest: FabushiAppManifestV1 =
        serde_json::from_value(serde_json::to_value(&manifest).unwrap()).unwrap();
    let proto_preflight: PreflightReportDto =
        serde_json::from_value(serde_json::to_value(&analysis.report).unwrap()).unwrap();
    let proto_att: LocalAiReviewAttestationDto =
        serde_json::from_value(serde_json::to_value(&att).unwrap()).unwrap();
    let req = SubmitStoreAppRequest {
        distribution_kind: AppDistributionKind::FappBundle,
        manifest: proto_manifest,
        fapp_package_base64: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)),
        preflight_report: proto_preflight,
        review_attestation: proto_att,
        source_track: AppSourceTrack::BotCoCreated,
        source_rev_id: None,
        channel: channel.map(str::to_string),
        upgrade_diff_summary: None,
    };
    (req, bytes, sk)
}

#[test]
fn db_migration_v61_creates_strict_repo_and_channel_tables_idempotently() {
    let state = new_test_state();
    state
        .db
        .pool()
        .with_conn(|conn| {
            gpui_telegram_server::db::run_migrations(conn)?;
            let v61: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM _schema_migrations WHERE version = 61)",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(v61, "migration v61 must be recorded");
            for table in [
                "miniapp_repos",
                "miniapp_blobs",
                "miniapp_revisions",
                "miniapp_channel_pointers",
            ] {
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                        [table],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(exists, "table `{table}` must exist after v61");
            }
            Ok(())
        })
        .expect("verify migration v61");
}

#[tokio::test]
async fn cloud_repo_commit_conflict_diff_revert_preview_bump_and_preflight_e2e() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 410_001, "alice_repo", false);
    let (_, bob_tok) = seed_user(&state, 410_002, "bob_stranger", false);
    let app = build_router_with_state(state);

    let app_id = "com.example.cloud-notes";
    let m1 = make_manifest(
        app_id,
        "cloud-notes",
        "Cloud Notes",
        "1.0.0",
        HarnessTrustTier::LocalDev,
        vec!["storage.local"],
    );
    let commit1 = MiniAppCommitRequest {
        expected_parent_rev_id: None,
        branch: Some("main".to_string()),
        message: "Initial cloud MiniApp commit".to_string(),
        author_kind: MiniAppRepoAuthorKind::User,
        upserts: vec![
            MiniAppFileUpsertDto {
                path: "manifest.json".to_string(),
                text_content: Some(serde_json::to_string_pretty(&m1).unwrap()),
                base64_content: None,
            },
            MiniAppFileUpsertDto {
                path: "ui/schema.json".to_string(),
                text_content: Some(r#"{"title":"Cloud Notes","widgets":[]}"#.to_string()),
                base64_content: None,
            },
            MiniAppFileUpsertDto {
                path: "ui/web/index.html".to_string(),
                text_content: Some("<!doctype html><html><body><h1>Notes v1</h1></body></html>".to_string()),
                base64_content: None,
            },
        ],
        deletes: Vec::new(),
    };

    let (st1, _, b1) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/commits"),
        Some(&alice_tok),
        Some(&commit1),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&b1));
    let c1: MiniAppCommitResponse = serde_json::from_slice(&b1).unwrap();
    assert_eq!(c1.repo.owner_user_id, alice_id.0 as i64);
    assert_eq!(c1.repo.revision_count, 1);
    assert!(c1.preview_url.contains("/repo/preview.fapp?rev_id="));
    let rev1 = c1.revision.rev_id.clone();

    // Private repo access checks: unauthenticated -> 401, Bob -> 403.
    let (st_unauth, _, _) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_unauth, StatusCode::UNAUTHORIZED);

    let (st_bob, _, _) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo"),
        Some(&bob_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_bob, StatusCode::FORBIDDEN);

    // Excluded `.git/config` entry must be rejected -> 400 Bad Request.
    let bad_git_commit = MiniAppCommitRequest {
        expected_parent_rev_id: Some(rev1.clone()),
        branch: None,
        message: "Attempt to smuggle .git/config".to_string(),
        author_kind: MiniAppRepoAuthorKind::User,
        upserts: vec![MiniAppFileUpsertDto {
            path: ".git/config".to_string(),
            text_content: Some("[core]".to_string()),
            base64_content: None,
        }],
        deletes: Vec::new(),
    };
    let (st_bad_git, _, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/commits"),
        Some(&alice_tok),
        Some(&bad_git_commit),
    )
    .await;
    assert_eq!(st_bad_git, StatusCode::BAD_REQUEST);

    // Commit #2 adds `storage.sync` capability and updates HTML.
    let m2 = make_manifest(
        app_id,
        "cloud-notes",
        "Cloud Notes",
        "1.0.0",
        HarnessTrustTier::LocalDev,
        vec!["storage.local", "storage.sync"],
    );
    let commit2 = MiniAppCommitRequest {
        expected_parent_rev_id: Some(rev1.clone()),
        branch: None,
        message: "feat: enable cloud sync and improve UI".to_string(),
        author_kind: MiniAppRepoAuthorKind::Bot,
        upserts: vec![
            MiniAppFileUpsertDto {
                path: "manifest.json".to_string(),
                text_content: Some(serde_json::to_string_pretty(&m2).unwrap()),
                base64_content: None,
            },
            MiniAppFileUpsertDto {
                path: "ui/web/index.html".to_string(),
                text_content: Some(
                    "<!doctype html><html><body><h1>Notes v2</h1><p>Synced!</p></body></html>"
                        .to_string(),
                ),
                base64_content: None,
            },
        ],
        deletes: Vec::new(),
    };
    let (st2, _, b2) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/commits"),
        Some(&alice_tok),
        Some(&commit2),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&b2));
    let c2: MiniAppCommitResponse = serde_json::from_slice(&b2).unwrap();
    let rev2 = c2.revision.rev_id.clone();
    assert_eq!(c2.revision.parent_rev_id.as_deref(), Some(rev1.as_str()));

    // Optimistic concurrency lock: stale `expectedParentRevId = rev1` -> 409 Conflict with currentHeadRevId.
    let (st_conflict, _, conflict_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/commits"),
        Some(&alice_tok),
        Some(&commit2),
    )
    .await;
    assert_eq!(st_conflict, StatusCode::CONFLICT);
    let conflict_json: Value = serde_json::from_slice(&conflict_body).unwrap();
    assert_eq!(conflict_json["error"], "revision_conflict");
    assert_eq!(conflict_json["currentHeadRevId"], rev2);

    // Diff rev1 -> rev2 captures unified diff + permission escalation (`storage.sync`).
    let (st_diff, _, diff_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/diff?from={rev1}&to={rev2}"),
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_diff, StatusCode::OK, "body: {}", String::from_utf8_lossy(&diff_body));
    let diff: MiniAppDiffResponse = serde_json::from_slice(&diff_body).unwrap();
    assert_eq!(diff.from_rev_id.as_deref(), Some(rev1.as_str()));
    assert_eq!(diff.to_rev_id, rev2);
    assert!(diff.files.iter().any(|f| f.path == "ui/web/index.html" && f.unified_diff.is_some()));
    assert!(diff.added_capabilities.contains(&"storage.sync".to_string()));
    assert!(diff.requires_permission_approval);
    assert!(!diff.suggested_release_notes.is_empty());

    // Download & cryptographically verify preview.fapp at rev2.
    let (st_prev, prev_hdrs, prev_bytes) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/preview.fapp?rev_id={rev2}"),
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_prev, StatusCode::OK);
    assert_eq!(
        prev_hdrs.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some(FABUSHI_FAPP_MIME_TYPE)
    );
    assert_eq!(
        prev_hdrs
            .get(HEADER_FABUSHI_PACKAGE_SHA256)
            .and_then(|v| v.to_str().ok()),
        Some(sha256_hex(&prev_bytes).as_str())
    );
    let verified_prev = inspect_and_verify_fapp(
        &prev_bytes,
        &FappVerificationPolicy::default().allow_local_dev(true),
    )
    .expect("preview.fapp must verify under localDev policy");
    assert_eq!(verified_prev.manifest.id, app_id);
    assert_eq!(verified_prev.manifest.trust_tier, HarnessTrustTier::LocalDev);

    // Non-destructive revert back to rev1 creates rev3 with rev1's tree while keeping rev2 in history.
    let revert_req = MiniAppRevertRequest {
        target_rev_id: rev1.clone(),
        expected_parent_rev_id: Some(rev2.clone()),
        message: Some("Undo sync draft".to_string()),
    };
    let (st_rev, _, rev_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/revert"),
        Some(&alice_tok),
        Some(&revert_req),
    )
    .await;
    assert_eq!(st_rev, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&rev_body));
    let reverted: MiniAppCommitResponse = serde_json::from_slice(&rev_body).unwrap();
    assert_ne!(reverted.revision.rev_id, rev1);
    assert_eq!(reverted.revision.tree_sha256, c1.revision.tree_sha256);
    assert_eq!(reverted.repo.revision_count, 3);

    let (st_hist, _, hist_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/revisions"),
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_hist, StatusCode::OK);
    let hist: MiniAppRevisionsResponse = serde_json::from_slice(&hist_body).unwrap();
    assert_eq!(hist.revisions.len(), 3);
    assert_eq!(hist.head_rev_id.as_deref(), Some(reverted.revision.rev_id.as_str()));

    // SemVer auto-bump (Minor: 1.0.0 -> 1.1.0) commits updated manifest.json.
    let bump_req = MiniAppBumpVersionRequest {
        expected_parent_rev_id: Some(reverted.revision.rev_id.clone()),
        bump: SemVerBumpKind::Minor,
        explicit_version: None,
        release_notes: Some("Polish notes layout".to_string()),
    };
    let (st_bump, _, bump_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/bump-version"),
        Some(&alice_tok),
        Some(&bump_req),
    )
    .await;
    assert_eq!(st_bump, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&bump_body));
    let bumped: MiniAppBumpVersionResponse = serde_json::from_slice(&bump_body).unwrap();
    assert_eq!(bumped.previous_version, "1.0.0");
    assert_eq!(bumped.new_version, "1.1.0");
    assert_eq!(bumped.release_notes, "Polish notes layout");

    // Server preflight on clean head passes.
    let (st_pf, _, pf_body) = send_json::<Value>(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/preflight"),
        Some(&alice_tok),
        None,
    )
    .await;
    assert_eq!(st_pf, StatusCode::OK, "body: {}", String::from_utf8_lossy(&pf_body));
    let pf: MiniAppRepoPreflightResponse = serde_json::from_slice(&pf_body).unwrap();
    assert!(pf.preflight_report.passed);
    assert!(pf.preflight_report.blockers.is_empty());

    // Tree endpoint returns full entries & text content for the bumped manifest.
    let (st_tree, _, tree_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/tree"),
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_tree, StatusCode::OK);
    let tree_resp: MiniAppTreeResponse = serde_json::from_slice(&tree_body).unwrap();
    assert!(tree_resp.manifest_json.as_deref().unwrap().contains("\"1.1.0\""));
    assert!(tree_resp.files.iter().any(|f| f.path == "ui/web/index.html"));
}

#[tokio::test]
async fn channels_beta_promote_instant_rollback_catalog_github_and_remix_fork_e2e() {
    let state = new_test_state();
    let (_, alice_tok) = seed_user(&state, 410_011, "alice_pub", false);
    let (bob_id, bob_tok) = seed_user(&state, 410_012, "bob_remixer", false);
    let (_, admin_tok) = seed_user(&state, 410_013, "repo_admin", true);
    let app = build_router_with_state(Arc::clone(&state));

    let app_id = "com.example.dharma-bell";
    let (sk, _) = generate_ed25519_keypair().unwrap();

    // 1. Submit v1.0.0 to default `stable` channel -> queued for mandatory human review.
    let (sub_v1, _, _) = build_signed_submission(
        app_id,
        "dharma-bell",
        "Dharma Bell",
        "1.0.0",
        vec!["storage.local"],
        "<!doctype html><html><body><h1>Bell v1.0.0</h1></body></html>",
        None,
        Some(&sk),
    );
    let (st1, _, b1) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&sub_v1),
    )
    .await;
    assert_eq!(st1, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&b1));
    let sub_r1: SubmitStoreAppResponse = serde_json::from_slice(&b1).unwrap();
    assert_eq!(sub_r1.status, "pending_admin_review");

    // Admin approves v1.0.0 -> published to `stable` channel.
    let (st_app1, _, b_app1) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/admin/{app_id}/decision"),
        Some(&admin_tok),
        Some(&serde_json::json!({ "decision": "approve", "version": "1.0.0" })),
    )
    .await;
    assert_eq!(st_app1, StatusCode::OK, "approve v1: {}", String::from_utf8_lossy(&b_app1));

    // 2. Submit v1.1.0 to `beta` channel -> pending review; admin approves v1.1.0 -> MUST NOT move `stable`!
    let (sub_v2, _, _) = build_signed_submission(
        app_id,
        "dharma-bell",
        "Dharma Bell",
        "1.1.0",
        vec!["storage.local"],
        "<!doctype html><html><body><h1>Bell v1.1.0 Beta</h1></body></html>",
        Some("beta"),
        Some(&sk),
    );
    let (st2, _, b2) = send_json(
        &app,
        "POST",
        "/api/v1/fabushi/apps/submissions",
        Some(&alice_tok),
        Some(&sub_v2),
    )
    .await;
    assert_eq!(st2, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&b2));
    let (st_app2, _, b_app2) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/admin/{app_id}/decision"),
        Some(&admin_tok),
        Some(&serde_json::json!({ "decision": "approve", "version": "1.1.0" })),
    )
    .await;
    assert_eq!(st_app2, StatusCode::OK, "approve v2: {}", String::from_utf8_lossy(&b_app2));

    // Default catalog stays on `1.0.0` (stable) while exposing `betaVersion: "1.1.0"`.
    let (st_cat, hdrs_v1, cat_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/catalog/{app_id}"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_cat, StatusCode::OK);
    let item_stable: AppCatalogItemDto = serde_json::from_slice(&cat_body).unwrap();
    assert_eq!(item_stable.version, "1.0.0");
    assert_eq!(item_stable.active_channel.as_deref(), Some("stable"));
    assert_eq!(item_stable.beta_version.as_deref(), Some("1.1.0"));
    assert_eq!(item_stable.release_notes.as_deref(), Some("Release v1.0.0 notes"));

    // `?channel=beta` resolves `1.1.0`.
    let (st_beta, _, beta_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/catalog/{app_id}?channel=beta"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_beta, StatusCode::OK);
    let item_beta: AppCatalogItemDto = serde_json::from_slice(&beta_body).unwrap();
    assert_eq!(item_beta.version, "1.1.0");
    assert_eq!(item_beta.active_channel.as_deref(), Some("beta"));

    // 3. Promote `beta` (1.1.0) -> `stable` via PUT /channels (zero AI re-review).
    let promote = MiniAppChannelUpdateRequest {
        channel: MiniAppReleaseChannel::Stable,
        version: "1.1.0".to_string(),
        reason: Some("Promote verified beta".to_string()),
    };
    let (st_prom, _, prom_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/channels"),
        Some(&alice_tok),
        Some(&promote),
    )
    .await;
    assert_eq!(st_prom, StatusCode::OK, "body: {}", String::from_utf8_lossy(&prom_body));
    let prom_resp: MiniAppChannelUpdateResponse = serde_json::from_slice(&prom_body).unwrap();
    assert_eq!(prom_resp.active_version, "1.1.0");
    assert_eq!(prom_resp.previous_version.as_deref(), Some("1.0.0"));

    let (_, hdrs_v2, cat_v2_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/catalog/{app_id}"),
        None,
        None,
        Vec::new(),
    )
    .await;
    let item_v2: AppCatalogItemDto = serde_json::from_slice(&cat_v2_body).unwrap();
    assert_eq!(item_v2.version, "1.1.0");
    assert_ne!(hdrs_v1.get(header::ETAG), hdrs_v2.get(header::ETAG));

    // 4. Instant zero-re-review rollback of `stable` back to `1.0.0`!
    let rollback = MiniAppChannelUpdateRequest {
        channel: MiniAppReleaseChannel::Stable,
        version: "1.0.0".to_string(),
        reason: Some("Rollback v1.1.0 regression".to_string()),
    };
    let (st_rb, _, rb_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/channels"),
        Some(&alice_tok),
        Some(&rollback),
    )
    .await;
    assert_eq!(st_rb, StatusCode::OK, "body: {}", String::from_utf8_lossy(&rb_body));
    let rb_resp: MiniAppChannelUpdateResponse = serde_json::from_slice(&rb_body).unwrap();
    assert_eq!(rb_resp.active_version, "1.0.0");
    assert_eq!(rb_resp.previous_version.as_deref(), Some("1.1.0"));

    // Catalog list & detail both immediately serve v1.0.0 again!
    let (st_list, _, list_body) = send_raw(
        &app,
        "GET",
        "/api/v1/fabushi/apps/catalog",
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_list, StatusCode::OK);
    let catalog: AppCatalogResponse = serde_json::from_slice(&list_body).unwrap();
    let listed = catalog.items.iter().find(|i| i.id == app_id).expect("listed");
    assert_eq!(listed.version, "1.0.0");
    assert_eq!(listed.beta_version.as_deref(), Some("1.1.0"));

    // GET /channels exposes both pointers & published versions list.
    let (st_ch, _, ch_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{app_id}/channels"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_ch, StatusCode::OK);
    let ch_resp: MiniAppChannelsResponse = serde_json::from_slice(&ch_body).unwrap();
    assert_eq!(ch_resp.active_stable_version.as_deref(), Some("1.0.0"));
    assert_eq!(ch_resp.active_beta_version.as_deref(), Some("1.1.0"));
    assert_eq!(ch_resp.published_versions, vec!["1.1.0".to_string(), "1.0.0".to_string()]);

    // Unverified/nonexistent version rejected with 422; non-owner rejected with 403.
    let bad_ver = MiniAppChannelUpdateRequest {
        channel: MiniAppReleaseChannel::Stable,
        version: "9.9.9".to_string(),
        reason: None,
    };
    let (st_unpub, _, _) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/channels"),
        Some(&alice_tok),
        Some(&bad_ver),
    )
    .await;
    assert_eq!(st_unpub, StatusCode::UNPROCESSABLE_ENTITY);

    let (st_forbid, _, _) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/channels"),
        Some(&bob_tok),
        Some(&rollback),
    )
    .await;
    assert_eq!(st_forbid, StatusCode::FORBIDDEN);

    // 5. GitHub Link: SSRF / private IP / credential / non-GitHub URLs rejected -> 400.
    for bad_url in [
        "http://127.0.0.1/alice/repo",
        "https://169.254.169.254/latest/meta-data",
        "https://user:secret@github.com/alice/dharma-bell",
        "https://evil.example.com/alice/dharma-bell",
    ] {
        let bad_gh = MiniAppGitHubLinkRequest {
            repository_url: Some(bad_url.to_string()),
            allow_remix: Some(false),
        };
        let (st_bad, _, _) = send_json(
            &app,
            "PUT",
            &format!("/api/v1/fabushi/apps/{app_id}/repo/github"),
            Some(&alice_tok),
            Some(&bad_gh),
        )
        .await;
        assert_eq!(st_bad, StatusCode::BAD_REQUEST, "expected 400 for `{bad_url}`");
    }

    // Valid GitHub link with allowRemix = false -> Bob's fork MUST be refused (403).
    let gh_no_remix = MiniAppGitHubLinkRequest {
        repository_url: Some("https://github.com/fabushi-labs/dharma-bell".to_string()),
        allow_remix: Some(false),
    };
    let (st_gh1, _, gh1_body) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/github"),
        Some(&alice_tok),
        Some(&gh_no_remix),
    )
    .await;
    assert_eq!(st_gh1, StatusCode::OK, "body: {}", String::from_utf8_lossy(&gh1_body));
    let gh1_info: MiniAppRepoInfoDto = serde_json::from_slice(&gh1_body).unwrap();
    assert_eq!(
        gh1_info.repository_url.as_deref(),
        Some("https://github.com/fabushi-labs/dharma-bell")
    );
    assert!(!gh1_info.allow_remix);

    let fork_req = MiniAppForkRequest {
        new_slug: "bobs-zen-bell".to_string(),
        new_name: Some("Bob's Zen Bell".to_string()),
        description: Some("Remixed with morning chant presets".to_string()),
    };
    let (st_fork_denied, _, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/fork"),
        Some(&bob_tok),
        Some(&fork_req),
    )
    .await;
    assert_eq!(st_fork_denied, StatusCode::FORBIDDEN);

    // 6. Enable allowRemix = true -> Bob can fork cleanly & gets `forkedFrom` + version 0.1.0 + stripped signatures!
    let gh_remix = MiniAppGitHubLinkRequest {
        repository_url: None,
        allow_remix: Some(true),
    };
    let (st_gh2, _, _) = send_json(
        &app,
        "PUT",
        &format!("/api/v1/fabushi/apps/{app_id}/repo/github"),
        Some(&alice_tok),
        Some(&gh_remix),
    )
    .await;
    assert_eq!(st_gh2, StatusCode::OK);

    let (st_fork, _, fork_body) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/fork"),
        Some(&bob_tok),
        Some(&fork_req),
    )
    .await;
    assert_eq!(st_fork, StatusCode::CREATED, "body: {}", String::from_utf8_lossy(&fork_body));
    let forked: MiniAppForkResponse = serde_json::from_slice(&fork_body).unwrap();
    assert_eq!(forked.new_app_id, "community.fabushi-studio.bobs-zen-bell");
    assert_eq!(forked.new_slug, "bobs-zen-bell");
    assert_eq!(forked.forked_from.app_id, app_id);
    assert_eq!(forked.forked_from.version, "1.0.0");
    assert_eq!(forked.repo.owner_user_id, bob_id.0 as i64);

    // Verify forked tree has NO signature/integrity files, version reset to 0.1.0, and forkedFrom stamped.
    let (st_ftree, _, ftree_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{}/repo/tree", forked.new_app_id),
        Some(&bob_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_ftree, StatusCode::OK);
    let ftree: MiniAppTreeResponse = serde_json::from_slice(&ftree_body).unwrap();
    assert!(!ftree.entries.iter().any(|e| e.path == "signature.ed25519" || e.path == "integrity.sha256"));
    let fmanifest: FabushiAppManifestV1 =
        serde_json::from_str(ftree.manifest_json.as_deref().unwrap()).unwrap();
    assert_eq!(fmanifest.version, "0.1.0");
    assert_eq!(fmanifest.trust_tier, AppTrustTier::LocalDev);
    assert!(fmanifest.author.public_key_id.is_none());
    let flisting = fmanifest.listing.expect("forked listing");
    assert!(flisting.review_badge.is_none());
    assert_eq!(flisting.forked_from.unwrap().app_id, app_id);

    // `GET /submissions/mine` reflects Alice's enriched metadata (stable, beta, headRevId, repoUrl, allowRemix, versions).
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
    let alice_item = mine.items.iter().find(|i| i.app_id == app_id).expect("alice app");
    assert_eq!(alice_item.active_stable_version.as_deref(), Some("1.0.0"));
    assert_eq!(alice_item.active_beta_version.as_deref(), Some("1.1.0"));
    assert!(alice_item.head_rev_id.is_some());
    assert_eq!(
        alice_item.repository_url.as_deref(),
        Some("https://github.com/fabushi-labs/dharma-bell")
    );
    assert!(alice_item.allow_remix);
    assert_eq!(alice_item.versions, vec!["1.1.0".to_string(), "1.0.0".to_string()]);

    // Duplicate fork slug -> 409 Conflict.
    let (st_dup_fork, _, _) = send_json(
        &app,
        "POST",
        &format!("/api/v1/fabushi/apps/{app_id}/fork"),
        Some(&bob_tok),
        Some(&fork_req),
    )
    .await;
    assert_eq!(st_dup_fork, StatusCode::CONFLICT);
}

#[tokio::test]
async fn lazy_auto_hydration_cloud_bridge_fail_closed_consent_and_vault_dev_key_category() {
    let state = new_test_state();
    let (alice_id, alice_tok) = seed_user(&state, 410_021, "alice_cloud", false);
    let app = build_router_with_state(Arc::clone(&state));

    // 1. Seed a legacy `.fapp` package directly into `fapp_packages` WITHOUT any `miniapp_repos` row.
    let legacy_id = "com.example.legacy-hydrated";
    let legacy_manifest = make_manifest(
        legacy_id,
        "legacy-hydrated",
        "Legacy Hydrated",
        "1.0.0",
        HarnessTrustTier::Community,
        vec!["storage.local"],
    );
    let mut builder = FappPackageBuilder::new(legacy_manifest.clone()).unwrap();
    builder
        .add_file("ui/schema.json", br#"{"title":"Legacy","widgets":[]}"#.to_vec())
        .unwrap();
    builder
        .add_file(
            "ui/web/index.html",
            b"<!doctype html><html><body><h1>Legacy</h1></body></html>".to_vec(),
        )
        .unwrap();
    let (sk, _) = generate_ed25519_keypair().unwrap();
    let pkg_bytes = builder.build_signed(&sk, "legacy-key").unwrap();
    let pkg_sha = sha256_hex(&pkg_bytes);
    let manifest_json = serde_json::to_string(&legacy_manifest).unwrap();
    state
        .db
        .insert_fapp_package(
            &NewFappPackage {
                app_id: legacy_id,
                version: "1.0.0",
                slug: "legacy-hydrated",
                title: "Legacy Hydrated",
                description: "Legacy package before v61",
                category: "productivity",
                trust_tier: AppTrustTier::Community,
                sha256: &pkg_sha,
                manifest_json: &manifest_json,
                package_bytes: &pkg_bytes,
                publisher_user_id: alice_id.0 as i64,
                published_at_ms: chrono::Utc::now().timestamp_millis(),
            },
            false,
        )
        .expect("insert legacy package");

    // Owner GET /repo lazily auto-hydrates initial revision from `fapp_packages`.
    let (st_hyd, _, hyd_body) = send_raw(
        &app,
        "GET",
        &format!("/api/v1/fabushi/apps/{legacy_id}/repo"),
        Some(&alice_tok),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_hyd, StatusCode::OK, "body: {}", String::from_utf8_lossy(&hyd_body));
    let hydrated: MiniAppRepoInfoDto = serde_json::from_slice(&hyd_body).unwrap();
    assert_eq!(hydrated.revision_count, 1);
    assert!(hydrated.head_rev_id.is_some());

    // 2. Per-user server HermesEngine automatically attaches `CloudMiniAppStudioBridge`.
    let user_engine = state
        .try_harness_agent_for_user(alice_id)
        .expect("per-user harness agent");
    let bridge: Arc<dyn MiniAppStudioHostBridge> = user_engine
        .miniapp_studio_bridge()
        .expect("CloudMiniAppStudioBridge must be attached automatically");
    assert_eq!(bridge.current_user_id(), alice_id.0.to_string());

    // Bridge executes repo inspection, bump, preview, and GitHub link directly in-process.
    let info = bridge.get_repo_info(legacy_id).await.expect("bridge get_repo_info");
    assert_eq!(info.app_id, legacy_id);
    let bumped = bridge
        .bump_repo_version(
            legacy_id,
            &MiniAppBumpVersionRequest {
                expected_parent_rev_id: info.head_rev_id.clone(),
                bump: SemVerBumpKind::Patch,
                explicit_version: None,
                release_notes: Some("Cloud Bot bump".to_string()),
            },
        )
        .await
        .expect("bridge bump_repo_version");
    assert_eq!(bumped.new_version, "1.0.1");

    let preview = bridge
        .preview_install_fapp_project(legacy_id)
        .await
        .expect("bridge cloud preview by app_id");
    assert!(!preview.opened_in_desktop);
    assert!(preview.launch_url.contains("/repo/preview.fapp?rev_id="));

    // P0 Multi-tenant confinement regression: arbitrary out-of-root directories (`/etc`, `..`,
    // and an external sibling TempDir containing a valid manifest.json) MUST be rejected fail-closed.
    let etc_err = bridge
        .preview_install_fapp_project("/etc")
        .await
        .expect_err("/etc must be rejected by workspace confinement");
    assert!(etc_err.contains("workspace confinement violation"), "got: {etc_err}");

    let trav_err = bridge
        .preview_install_fapp_project("../../etc")
        .await
        .expect_err("parent traversal must be rejected");
    assert!(trav_err.contains("workspace confinement violation"), "got: {trav_err}");

    let outside_tenant_dir = tempfile::tempdir().expect("outside tempdir");
    let outside_manifest = make_manifest(
        "com.example.other-tenant",
        "other-tenant",
        "Other Tenant",
        "1.0.0",
        HarnessTrustTier::LocalDev,
        vec!["storage.local"],
    );
    std::fs::write(
        outside_tenant_dir.path().join("manifest.json"),
        serde_json::to_vec_pretty(&outside_manifest).unwrap(),
    )
    .unwrap();
    let outside_err = bridge
        .preview_install_fapp_project(&outside_tenant_dir.path().to_string_lossy())
        .await
        .expect_err("sibling outside TempDir must be rejected fail-closed");
    assert!(
        outside_err.contains("workspace confinement violation"),
        "got: {outside_err}"
    );

    // Strictly fail-closed review consent: NEVER self-approves!
    let dummy_draft = SubmissionDraft {
        draft_id: "draft-test-fail-closed".to_string(),
        app_id: legacy_id.to_string(),
        slug: "legacy-hydrated".to_string(),
        distribution_kind: HarnessDistKind::FappBundle,
        source_track: HarnessSourceTrack::BotCoCreated,
        status: SubmissionStatus::ReadyForReview,
        manifest: legacy_manifest,
        content_sha256: pkg_sha,
        preflight_report: PreflightReport::default(),
        attestation: None,
        project_dir: None,
        fapp_path: None,
        website_inspection: None,
        server_submission_id: None,
        last_error: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    let consent = bridge
        .request_user_review_consent(
            &dummy_draft,
            &ReviewQuotaProviderInfo {
                provider_name: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                ready: true,
                message: None,
            },
        )
        .await;
    assert!(consent.is_err(), "CloudMiniAppStudioBridge MUST fail closed on review consent");
    assert!(consent.unwrap_err().contains("consent_required"));

    // 3. E2EE UserVault accepts `developer_keys` category for cross-device Ed25519 key sync.
    let vault_req = UpsertUserVaultItemRequest {
        expected_revision: Some(0),
        nonce_b64: base64::engine::general_purpose::STANDARD.encode([7u8; 12]),
        ciphertext_b64: base64::engine::general_purpose::STANDARD.encode(b"opaque-e2ee-ciphertext"),
        deleted: false,
    };
    let (st_vault, _, vault_body) = send_json(
        &app,
        "PUT",
        &format!(
            "/api/v1/user-vault/items/{USER_VAULT_CATEGORY_DEVELOPER_KEYS}/{USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1}"
        ),
        Some(&alice_tok),
        Some(&vault_req),
    )
    .await;
    assert_eq!(
        st_vault,
        StatusCode::OK,
        "UserVault must accept developer_keys category; body: {}",
        String::from_utf8_lossy(&vault_body)
    );
}
