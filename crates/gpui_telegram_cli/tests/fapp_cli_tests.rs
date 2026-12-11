use std::fs;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const CLI_BIN: &str = env!("CARGO_BIN_EXE_fabushi");

fn run_cli(args: &[&str]) -> Output {
    let mut cmd = Command::new(CLI_BIN);
    cmd.env_remove("GPUI_TELEGRAM_SERVER_URL")
        .env_remove("FABUSHI_SERVER_URL")
        .env_remove("GPUI_TELEGRAM_TOKEN")
        .env_remove("FABUSHI_TOKEN")
        .env_remove("FABUSHI_IPC_SOCKET")
        .args(args);
    cmd.output().expect("spawn fabushi cli")
}

fn parse_ok_data(out: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "CLI failed (status={}):\nstdout: {stdout}\nstderr: {stderr}",
        out.status
    );
    let env: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("invalid JSON stdout ({e}):\n{stdout}"));
    assert_eq!(env["success"], true, "expected success envelope: {env}");
    env["data"].clone()
}

#[test]
fn cli_pack_flagship_verify_install_info_list_and_uninstall_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let fapp_path = tmp.path().join("global-dharma.fapp");
    let apps_dir = tmp.path().join("apps");

    // 1. Materialize signed flagship .fapp artifact ("全球法布施 / 禅房")
    let packed = parse_ok_data(&run_cli(&[
        "app",
        "pack-flagship",
        "--out",
        fapp_path.to_str().unwrap(),
    ]));
    assert_eq!(packed["flagship"], true);
    assert_eq!(packed["appId"], "com.fabushi.global-dharma");
    assert_eq!(
        packed["version"],
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
    assert_eq!(packed["signed"], true);
    assert_eq!(packed["verified"], true);
    assert!(fapp_path.is_file());

    // 2. Verify signed flagship .fapp through fabushi_harness::apps
    let verified = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        fapp_path.to_str().unwrap(),
    ]));
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["appId"], "com.fabushi.global-dharma");
    assert_eq!(verified["securityPassed"], true);
    assert_eq!(verified["verifiedKeyId"], "fabushi-official-v1");

    // 3. Install flagship .fapp into isolated apps-dir
    let installed = parse_ok_data(&run_cli(&[
        "app",
        "install",
        fapp_path.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--pin",
    ]));
    assert_eq!(installed["record"]["appId"], "com.fabushi.global-dharma");
    assert_eq!(
        installed["record"]["version"],
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
    assert_eq!(installed["record"]["activeSlot"], "slot_a");
    assert_eq!(installed["record"]["pinnedNavRail"], true);

    // 4. List & inspect installed app
    let listed = parse_ok_data(&run_cli(&[
        "app",
        "list",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["apps"][0]["appId"], "com.fabushi.global-dharma");

    let info = parse_ok_data(&run_cli(&[
        "app",
        "info",
        "com.fabushi.global-dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(
        info["version"],
        fabushi_miniapp::flagship_fapp::FLAGSHIP_APP_VERSION
    );
    assert_eq!(info["manifest"]["slug"], "global-dharma");

    // 5. Uninstall flagship app cleanly
    let removed = parse_ok_data(&run_cli(&[
        "app",
        "uninstall",
        "com.fabushi.global-dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--purge-data",
    ]));
    assert_eq!(removed["uninstalled"], true);
    assert_eq!(removed["purgedData"], true);

    let after = parse_ok_data(&run_cli(&[
        "app",
        "list",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(after["count"], 0);
}

#[test]
fn cli_init_pack_sign_upgrade_permission_diff_and_ab_rollback_work() {
    let tmp = TempDir::new().expect("tempdir");
    let src_dir = tmp.path().join("my-dharma-tool");
    let pkg_v1 = tmp.path().join("v1.fapp");
    let pkg_v1_signed = tmp.path().join("v1-signed.fapp");
    let pkg_v2_signed = tmp.path().join("v2-signed.fapp");
    let key_file = tmp.path().join("publisher.key");
    let apps_dir = tmp.path().join("apps");

    // 1. Init scaffold
    let init = parse_ok_data(&run_cli(&[
        "app",
        "init",
        src_dir.to_str().unwrap(),
        "--id",
        "com.example.merit-demo",
        "--slug",
        "merit-demo",
        "--name",
        "Merit Demo",
        "--version",
        "1.0.0",
        "--trust-tier",
        "verified",
    ]));
    assert_eq!(init["initialized"], true);
    assert_eq!(init["appId"], "com.example.merit-demo");

    // 2. Pack unsigned first, then sign with generated keypair saved to 0600 file
    let packed_v1 = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v1.to_str().unwrap(),
    ]));
    assert_eq!(packed_v1["packed"], true);
    assert_eq!(packed_v1["signed"], false);

    // Signing unsigned verified package fails verify until signed; set localDev for unsigned sign input or sign directly with pack --key
    // First sign via `app sign` by temporarily using localDev OR passing a generated key.
    // Let's test `app sign --generate-key --save-key` on a localDev app AND verified upgrade!
    let mut m: Value =
        serde_json::from_str(&fs::read_to_string(src_dir.join("manifest.json")).unwrap()).unwrap();
    m["trustTier"] = Value::String("localDev".to_string());
    fs::write(
        src_dir.join("manifest.json"),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v1.to_str().unwrap(),
    ]));

    let signed_v1 = parse_ok_data(&run_cli(&[
        "app",
        "sign",
        pkg_v1.to_str().unwrap(),
        "--out",
        pkg_v1_signed.to_str().unwrap(),
        "--generate-key",
        "--save-key",
        key_file.to_str().unwrap(),
        "--key-id",
        "demo-pub-v1",
    ]));
    let pub_key = signed_v1["publicKey"].as_str().unwrap().to_string();
    assert_eq!(signed_v1["signed"], true);
    assert!(key_file.is_file());

    // 3. Verify & install v1
    let v1_verify = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        pkg_v1_signed.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(v1_verify["verified"], true);

    let inst_v1 = parse_ok_data(&run_cli(&[
        "app",
        "install",
        pkg_v1_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(inst_v1["record"]["version"], "1.0.0");
    assert_eq!(inst_v1["record"]["activeSlot"], "slot_a");

    // 4. Bump to v1.1.0 with an extra required capability to trigger Permission Diff Gate!
    m["version"] = Value::String("1.1.0".to_string());
    m["capabilities"]["required"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("net.fetch".to_string()));
    fs::write(
        src_dir.join("manifest.json"),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();

    let packed_v2 = parse_ok_data(&run_cli(&[
        "app",
        "pack",
        src_dir.to_str().unwrap(),
        "--out",
        pkg_v2_signed.to_str().unwrap(),
        "--key",
        key_file.to_str().unwrap(),
        "--key-id",
        "demo-pub-v1",
    ]));
    assert_eq!(packed_v2["signed"], true);

    // 5. Installing v1.1.0 without --approve-diff MUST be blocked by Permission Diff Gate!
    let blocked = run_cli(&[
        "app",
        "install",
        pkg_v2_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
    ]);
    assert!(
        !blocked.status.success(),
        "upgrade with new capability must fail without --approve-diff"
    );

    // 6. Installing v1.1.0 WITH --approve-diff succeeds into slot_b
    let inst_v2 = parse_ok_data(&run_cli(&[
        "app",
        "install",
        pkg_v2_signed.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--public-key",
        &pub_key,
        "--key-id",
        "demo-pub-v1",
        "--approve-diff",
    ]));
    assert_eq!(inst_v2["record"]["version"], "1.1.0");
    assert_eq!(inst_v2["record"]["activeSlot"], "slot_b");
    assert_eq!(inst_v2["record"]["previousVersion"], "1.0.0");

    // 7. Instant A/B rollback restores v1.0.0 in slot_a
    let rolled = parse_ok_data(&run_cli(&[
        "app",
        "rollback",
        "com.example.merit-demo",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(rolled["rolledBack"], true);
    assert_eq!(rolled["version"], "1.0.0");
    assert_eq!(rolled["activeSlot"], "slot_a");
}

#[test]
fn cli_unsigned_official_flagship_sign_pipeline_and_escaped_scaffold() {
    let tmp = TempDir::new().expect("tempdir");
    let unsigned_fapp = tmp.path().join("flagship-unsigned.fapp");
    let signed_fapp = tmp.path().join("flagship-signed.fapp");
    let key_file = tmp.path().join("official.key");

    let pack_u = parse_ok_data(&run_cli(&[
        "app",
        "pack-flagship",
        "--unsigned",
        "--out",
        unsigned_fapp.to_str().unwrap(),
    ]));
    assert_eq!(pack_u["signed"], false);

    let signed = parse_ok_data(&run_cli(&[
        "app",
        "sign",
        unsigned_fapp.to_str().unwrap(),
        "--out",
        signed_fapp.to_str().unwrap(),
        "--generate-key",
        "--save-key",
        key_file.to_str().unwrap(),
        "--key-id",
        "official-offline-v2",
    ]));
    let pub_key = signed["publicKey"].as_str().unwrap();
    assert_eq!(signed["signed"], true);
    assert_eq!(signed["appId"], "com.fabushi.global-dharma");

    let verified = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        signed_fapp.to_str().unwrap(),
        "--public-key",
        pub_key,
        "--key-id",
        "official-offline-v2",
    ]));
    assert_eq!(verified["verified"], true);
    assert_eq!(verified["verifiedKeyId"], "official-offline-v2");

    let xss_dir = tmp.path().join("xss-test");
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        xss_dir.to_str().unwrap(),
        "--id",
        "com.example.xss-safe",
        "--slug",
        "xss-safe",
        "--name",
        "<script>alert(1)</script>",
    ]));
    let html = fs::read_to_string(xss_dir.join("ui/web/index.html")).unwrap();
    assert!(!html.contains("<script>alert(1)</script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
}

#[test]
fn cli_app_help_documents_dual_track_website_and_fapp_publishing() {
    let out = run_cli(&["app", "--help"]);
    assert!(out.status.success(), "app --help failed");
    let stdout = String::from_utf8_lossy(&out.stdout);
    for expected in [
        "inspect-url",
        "preflight",
        "publish",
        "submissions",
        "unpublish",
        "republish",
        "sarvakosa.com",
        "--confirm-review-quota",
        "hostedUrl",
    ] {
        assert!(
            stdout.contains(expected),
            "app --help missing '{expected}':\n{stdout}"
        );
    }
}

#[test]
fn cli_inspect_url_rejects_http_and_ssrf_targets() {
    let http_out = run_cli(&["app", "inspect-url", "http://sarvakosa.com", "--json"]);
    assert!(!http_out.status.success(), "http:// URL must be rejected");
    let http_err = String::from_utf8_lossy(&http_out.stderr);
    assert!(
        http_err.to_ascii_lowercase().contains("https"),
        "expected HTTPS-only error, got: {http_err}"
    );

    let ssrf_out = run_cli(&["app", "inspect-url", "https://127.0.0.1:8443/", "--json"]);
    assert!(!ssrf_out.status.success(), "loopback SSRF URL must be rejected");
}

#[test]
fn cli_preflight_auto_detects_project_dir_and_blocks_sast_violations() {
    let tmp = TempDir::new().expect("tempdir");
    let clean_dir = tmp.path().join("clean-demo");

    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        clean_dir.to_str().unwrap(),
        "--id",
        "community.demo.clean-app",
        "--slug",
        "clean-app",
        "--name",
        "Clean Demo App",
        "--version",
        "1.0.0",
    ]));

    // 1. Clean project dir passes preflight (packed LocalDev in memory) in both JSON and text modes.
    let preflight_json = parse_ok_data(&run_cli(&[
        "app",
        "preflight",
        clean_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(preflight_json["passed"], true);
    assert_eq!(preflight_json["packedInMemory"], true);
    assert_eq!(preflight_json["distributionKind"], "fappBundle");
    assert_eq!(
        preflight_json["contentSha256"].as_str().unwrap().len(),
        64
    );
    assert!(preflight_json["estimatedInputTokens"].as_u64().unwrap() > 0);

    let preflight_text = run_cli(&["app", "preflight", clean_dir.to_str().unwrap()]);
    assert!(preflight_text.status.success());
    let text_out = String::from_utf8_lossy(&preflight_text.stdout);
    assert!(text_out.contains("Stage-1 Preflight: PASS"));
    assert!(text_out.contains("Content SHA-256"));

    // 2. Inject dynamic eval() blocker into ui/web/index.html -> Stage-1 MUST fail with exit code != 0!
    fs::write(
        clean_dir.join("ui/web/index.html"),
        "<!doctype html><html><head><title>Bad</title></head><body><script>window.eval('1+1')</script></body></html>",
    )
    .unwrap();
    let blocked = run_cli(&[
        "app",
        "preflight",
        clean_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        !blocked.status.success(),
        "eval() SAST violation must fail preflight with non-zero exit"
    );
    let blocked_stdout = String::from_utf8_lossy(&blocked.stdout);
    let blocked_env: Value = serde_json::from_str(&blocked_stdout).expect("blocked json");
    assert_eq!(blocked_env["success"], false);
    assert_eq!(blocked_env["data"]["passed"], false);
    assert!(!blocked_env["data"]["blockers"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_publish_preflight_consent_review_and_store_management_e2e() {
    use axum::{
        Json, Router,
        extract::{Path as AxumPath, State},
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use base64::Engine as _;
    use fabushi_harness::apps::{
        OFFICIAL_REVIEW_RUBRIC_VERSION, sha256_hex, verify_review_attestation,
    };
    use gpui_telegram_proto::miniapp_package_contracts::{AppDistributionKind, AppTrustTier};
    use gpui_telegram_proto::miniapp_submission_contracts::{
        ManageSubmissionStatusRequest, ManageSubmissionStatusResponse, MyAppSubmissionItemDto,
        MyAppSubmissionsResponse, SubmitStoreAppRequest, SubmitStoreAppResponse,
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockState {
        llm_calls: Arc<AtomicUsize>,
        store_submit_calls: Arc<AtomicUsize>,
        approve_review: Arc<AtomicBool>,
    }

    let state = MockState {
        llm_calls: Arc::new(AtomicUsize::new(0)),
        store_submit_calls: Arc::new(AtomicUsize::new(0)),
        approve_review: Arc::new(AtomicBool::new(true)),
    };

    // Mock OpenAI-compatible local LLM server verifying isolated zero-tool prompt + returning rubric JSON.
    let llm_app = Router::new()
        .route(
            "/v1/chat/completions",
            post(|State(st): State<MockState>, Json(body): Json<Value>| async move {
                st.llm_calls.fetch_add(1, Ordering::SeqCst);
                // Verify strict isolation: zero tools & single user message.
                assert!(
                    body.get("tools").is_none()
                        || body["tools"].as_array().is_some_and(|a| a.is_empty()),
                    "Official AI review turn must have zero tools"
                );
                let messages = body["messages"].as_array().expect("messages");
                let user_text = messages
                    .iter()
                    .find(|m| m["role"] == "user")
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("");
                let sha = user_text
                    .lines()
                    .find_map(|l| l.strip_prefix("contentSha256: "))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                assert_eq!(sha.len(), 64, "prompt missing contentSha256 host fact");

                let verdict = if st.approve_review.load(Ordering::SeqCst) {
                    json!({
                        "decision": "approve",
                        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                        "contentSha256": sha,
                        "dimensions": {
                            "securityMalware": 94,
                            "privacyPermissions": 92,
                            "contentLegalSafety": 95,
                            "functionalityRenderability": 90,
                            "metadataStoreQuality": 88,
                            "urlWebSafety": 96
                        },
                        "overallScore": 93,
                        "blockingIssues": [],
                        "warnings": [],
                        "summary": "Clean offline-ready Fabushi MiniApp bundle with minimal permissions and zero static security blockers.",
                        "fixHints": []
                    })
                } else {
                    json!({
                        "decision": "changesRequested",
                        "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                        "contentSha256": sha,
                        "dimensions": {
                            "securityMalware": 88,
                            "privacyPermissions": 60,
                            "contentLegalSafety": 90,
                            "functionalityRenderability": 82,
                            "metadataStoreQuality": 70,
                            "urlWebSafety": 92
                        },
                        "overallScore": 79,
                        "blockingIssues": [{
                            "code": "privacy.excessive_capability",
                            "dimension": "privacyPermissions",
                            "severity": "blocker",
                            "path": "manifest.json",
                            "message": "Unjustified capability declared in manifest.",
                            "fixHint": "Remove unused capabilities from manifest.json."
                        }],
                        "warnings": [],
                        "summary": "Privacy score fell below threshold; trim unneeded capabilities before resubmitting.",
                        "fixHints": ["Remove unused capabilities from manifest.json and add a clear privacy disclosure."]
                    })
                };

                Json(json!({
                    "id": "chatcmpl-review-test",
                    "model": "gpt-4o-mini-review",
                    "choices": [{
                        "index": 0,
                        "message": { "role": "assistant", "content": verdict.to_string() },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 1120,
                        "completion_tokens": 280,
                        "total_tokens": 1400
                    }
                }))
            }),
        )
        .with_state(state.clone());

    // Mock Official Fabushi App Store server verifying Bearer token, Ed25519 attestation, and SHA-256!
    let store_app = Router::new()
        .route(
            "/api/v1/fabushi/apps/submissions",
            post(
                |State(st): State<MockState>,
                 headers: HeaderMap,
                 Json(req): Json<SubmitStoreAppRequest>| async move {
                    st.store_submit_calls.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert_eq!(auth, "Bearer cli-test-token");
                    assert_eq!(req.distribution_kind, AppDistributionKind::FappBundle);
                    assert_eq!(req.manifest.trust_tier, AppTrustTier::Community);

                    let b64 = req
                        .fapp_package_base64
                        .as_deref()
                        .expect("fappPackageBase64 present");
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(b64)
                        .expect("valid base64");
                    let computed_sha = sha256_hex(&bytes);
                    assert_eq!(computed_sha, req.review_attestation.content_sha256);

                    if req.visibility.is_private() {
                        assert_eq!(req.review_attestation.provider_name, "private_bypass");
                        assert_eq!(req.review_attestation.token_usage.total_tokens, 0);
                    } else {
                        // Cryptographically verify Ed25519 attestation via Layer-1 fabushi_harness!
                        let harness_att: fabushi_harness::apps::LocalAiReviewAttestation =
                            serde_json::from_value(
                                serde_json::to_value(&req.review_attestation).unwrap(),
                            )
                            .unwrap();
                        verify_review_attestation(&harness_att, &computed_sha, Some(1800))
                            .expect("CLI Ed25519 review attestation must verify cleanly");
                    }

                    (
                        StatusCode::OK,
                        Json(SubmitStoreAppResponse {
                            app_id: req.manifest.id.clone(),
                            slug: req.manifest.slug.clone(),
                            version: req.manifest.version.clone(),
                            distribution_kind: req.distribution_kind,
                            status: "published".to_string(),
                            trust_tier: AppTrustTier::Community,
                            content_sha256: computed_sha,
                            review_score: req.review_attestation.verdict.overall_score,
                            rubric_version: req.review_attestation.rubric_version.clone(),
                            deep_link: format!("fabushi://apps/{}", req.manifest.slug),
                            audit_id: "audit-cli-001".to_string(),
                            published_at: "2026-12-07T03:00:00Z".to_string(),
                            message: "Published to Official Fabushi App Store.".to_string(),
                        }),
                    )
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/submissions/mine",
            get(|headers: HeaderMap| async move {
                assert_eq!(
                    headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(""),
                    "Bearer cli-test-token"
                );
                Json(MyAppSubmissionsResponse {
                    items: vec![
                        MyAppSubmissionItemDto {
                            app_id: "web.thirdparty.com.sarvakosa".to_string(),
                            slug: "sarvakosa-com".to_string(),
                            name: "Sarvakosa".to_string(),
                            description: "Sanskrit dictionary and reference web app".to_string(),
                            version: "1.0.0".to_string(),
                            category: "reference".to_string(),
                            distribution_kind: AppDistributionKind::HostedUrl,
                            trust_tier: AppTrustTier::Community,
                            status: "published".to_string(),
                            launch_url: Some("https://sarvakosa.com/".to_string()),
                            icon_url: None,
                            review_score: Some(92),
                            rubric_version: Some(OFFICIAL_REVIEW_RUBRIC_VERSION.to_string()),
                            review_summary: Some("Verified public HTTPS website.".to_string()),
                            install_count: 42,
                            created_at: "2026-12-07T02:00:00Z".to_string(),
                            updated_at: "2026-12-07T03:00:00Z".to_string(),
                            active_stable_version: Some("1.0.0".to_string()),
                            active_beta_version: None,
                            head_rev_id: None,
                            repository_url: None,
                            allow_remix: false,
                            versions: vec!["1.0.0".to_string()],
                            ..MyAppSubmissionItemDto::default()
                        },
                    ],
                })
            }),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/unpublish",
            post(
                |AxumPath(app_id): AxumPath<String>,
                 headers: HeaderMap,
                 Json(body): Json<ManageSubmissionStatusRequest>| async move {
                    assert_eq!(
                        headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(""),
                        "Bearer cli-test-token"
                    );
                    Json(ManageSubmissionStatusResponse {
                        app_id,
                        status: "unpublished".to_string(),
                        message: format!(
                            "Unpublished ({})",
                            body.reason.unwrap_or_else(|| "none".to_string())
                        ),
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/republish",
            post(|AxumPath(app_id): AxumPath<String>, headers: HeaderMap| async move {
                assert_eq!(
                    headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(""),
                    "Bearer cli-test-token"
                );
                Json(ManageSubmissionStatusResponse {
                    app_id,
                    status: "published".to_string(),
                    message: "Republished to store.".to_string(),
                })
            }),
        )
        .with_state(state.clone());

    let llm_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    let llm_handle = tokio::spawn(async move {
        let _ = axum::serve(llm_listener, llm_app).await;
    });

    let store_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let store_addr = store_listener.local_addr().unwrap();
    let store_handle = tokio::spawn(async move {
        let _ = axum::serve(store_listener, store_app).await;
    });

    let llm_base = format!("http://{llm_addr}/v1");
    let store_base = format!("http://{store_addr}");

    let tmp = TempDir::new().expect("tempdir");
    let data_dir = tmp.path().join("fabushi-data");
    let app_dir = tmp.path().join("lotus-notes");

    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        app_dir.to_str().unwrap(),
        "--id",
        "community.demo.lotus-notes",
        "--slug",
        "lotus-notes",
        "--name",
        "Lotus Notes",
        "--version",
        "1.0.0",
    ]));

    // A. Without --confirm-review-quota in non-interactive mode -> MUST fail closed BEFORE calling LLM!
    let no_consent = Command::new(CLI_BIN)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY", "1")
        .args([
            "app",
            "publish",
            app_dir.to_str().unwrap(),
            "--non-interactive",
            "--api-base-url",
            &llm_base,
            "--model",
            "gpt-4o-mini-review",
            "--server-url",
            &store_base,
            "--token",
            "cli-test-token",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("spawn publish without consent");
    assert!(!no_consent.status.success());
    assert_eq!(state.llm_calls.load(Ordering::SeqCst), 0);
    assert_eq!(state.store_submit_calls.load(Ordering::SeqCst), 0);

    // B. With --confirm-review-quota and Approve verdict -> publishes cleanly with valid Ed25519 attestation!
    let published_out = Command::new(CLI_BIN)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY", "1")
        .args([
            "app",
            "publish",
            app_dir.to_str().unwrap(),
            "--name",
            "Lotus Notes Pro",
            "--description",
            "Offline-first contemplative note taking MiniApp for Fabushi.",
            "--category",
            "productivity",
            "--tags",
            "notes,offline",
            "--tagline",
            "Private offline notes",
            "--confirm-review-quota",
            "--api-base-url",
            &llm_base,
            "--model",
            "gpt-4o-mini-review",
            "--server-url",
            &store_base,
            "--token",
            "cli-test-token",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("spawn publish approve");
    let pub_data = parse_ok_data(&published_out);
    assert_eq!(pub_data["published"], true);
    assert_eq!(pub_data["autoPublished"], true);
    assert_eq!(pub_data["privateExempt"], false);
    assert_eq!(pub_data["visibility"], "public");
    assert_eq!(pub_data["moderationAuthority"], "server_official_ai_reviewer");
    assert_eq!(pub_data["appId"], "community.demo.lotus-notes");
    assert_eq!(pub_data["status"], "published");
    assert_eq!(pub_data["reviewScore"], 93);
    assert_eq!(pub_data["deepLink"], "fabushi://apps/lotus-notes");
    assert_eq!(state.llm_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.store_submit_calls.load(Ordering::SeqCst), 1);

    // C. When Official AI Review returns ChangesRequested -> non-zero exit, prints scorecard + fixHints, does NOT submit!
    state.approve_review.store(false, Ordering::SeqCst);
    let rejected_out = Command::new(CLI_BIN)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY", "1")
        .args([
            "app",
            "publish",
            app_dir.to_str().unwrap(),
            "--confirm-review-quota",
            "--api-base-url",
            &llm_base,
            "--model",
            "gpt-4o-mini-review",
            "--server-url",
            &store_base,
            "--token",
            "cli-test-token",
            "--data-dir",
            data_dir.to_str().unwrap(),
        ])
        .output()
        .expect("spawn publish changes requested");
    assert!(!rejected_out.status.success());
    let rej_text = String::from_utf8_lossy(&rejected_out.stdout);
    assert!(rej_text.contains("6-Dimension Scorecard"));
    assert!(rej_text.contains("privacyPermissions"));
    assert!(rej_text.contains("Fix Hints"));
    assert_eq!(state.llm_calls.load(Ordering::SeqCst), 2);
    assert_eq!(state.store_submit_calls.load(Ordering::SeqCst), 1);

    // D. Stage-1 SAST blocker aborts BEFORE calling LLM!
    let dirty_dir = tmp.path().join("dirty-app");
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        dirty_dir.to_str().unwrap(),
        "--id",
        "community.demo.dirty-app",
        "--slug",
        "dirty-app",
        "--name",
        "Dirty App",
    ]));
    fs::write(
        dirty_dir.join("ui/web/index.html"),
        "<!doctype html><html><body><script>eval('bad')</script></body></html>",
    )
    .unwrap();
    let preflight_blocked = Command::new(CLI_BIN)
        .env_remove("OPENAI_API_KEY")
        .env("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY", "1")
        .args([
            "app",
            "publish",
            dirty_dir.to_str().unwrap(),
            "--confirm-review-quota",
            "--api-base-url",
            &llm_base,
            "--server-url",
            &store_base,
            "--token",
            "cli-test-token",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("spawn blocked publish");
    assert!(!preflight_blocked.status.success());
    assert_eq!(
        state.llm_calls.load(Ordering::SeqCst),
        2,
        "Stage-1 blocker must abort with 0 LLM calls"
    );

    // D2. Explicit `--visibility private` bypasses client AI review, needs NO --confirm-review-quota
    //     and NO local LLM provider, and spends ZERO LLM calls while propagating private visibility.
    let private_out = Command::new(CLI_BIN)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env("FABUSHI_DISABLE_LOCAL_PROVIDER_DISCOVERY", "1")
        .args([
            "app",
            "publish",
            app_dir.to_str().unwrap(),
            "--visibility",
            "private",
            "--non-interactive",
            "--server-url",
            &store_base,
            "--token",
            "cli-test-token",
            "--data-dir",
            data_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("spawn private publish");
    let priv_data = parse_ok_data(&private_out);
    assert_eq!(priv_data["published"], true);
    assert_eq!(priv_data["visibility"], "private");
    assert_eq!(priv_data["privateExempt"], true);
    assert_eq!(priv_data["autoPublished"], false);
    assert_eq!(priv_data["moderationAuthority"], "private_bypass");
    assert_eq!(priv_data["reviewProvider"], "private_bypass");
    assert_eq!(priv_data["reviewTokenUsage"]["totalTokens"], 0);
    assert_eq!(
        state.llm_calls.load(Ordering::SeqCst),
        2,
        "Private publish must spend 0 LLM calls"
    );
    assert_eq!(state.store_submit_calls.load(Ordering::SeqCst), 2);

    // E. `submissions`, `unpublish`, and `republish` roundtrip (table + JSON)!
    let subs_table = run_cli(&[
        "app",
        "submissions",
        "--server-url",
        &store_base,
        "--token",
        "cli-test-token",
    ]);
    assert!(subs_table.status.success());
    let subs_text = String::from_utf8_lossy(&subs_table.stdout);
    assert!(subs_text.contains("web.thirdparty.com.sarvakosa"));
    assert!(subs_text.contains("hostedUrl"));
    assert!(subs_text.contains("92/100"));

    let subs_json = parse_ok_data(&run_cli(&[
        "app",
        "submissions",
        "--server-url",
        &store_base,
        "--token",
        "cli-test-token",
        "--json",
    ]));
    assert_eq!(subs_json["count"], 1);
    assert_eq!(subs_json["items"][0]["installCount"], 42);

    let unpub = parse_ok_data(&run_cli(&[
        "app",
        "unpublish",
        "web.thirdparty.com.sarvakosa",
        "--reason",
        "maintenance",
        "--server-url",
        &store_base,
        "--token",
        "cli-test-token",
        "--json",
    ]));
    assert_eq!(unpub["status"], "unpublished");
    assert!(unpub["message"].as_str().unwrap().contains("maintenance"));

    let repub = parse_ok_data(&run_cli(&[
        "app",
        "republish",
        "web.thirdparty.com.sarvakosa",
        "--server-url",
        &store_base,
        "--token",
        "cli-test-token",
        "--json",
    ]));
    assert_eq!(repub["status"], "published");

    llm_handle.abort();
    store_handle.abort();
}

#[test]
fn cli_headless_app_tools_and_call_with_streaming_large_file_and_requires_ui() {
    let tmp = TempDir::new().expect("tempdir");
    let fapp_path = tmp.path().join("global-dharma.fapp");
    let apps_dir = tmp.path().join("apps");

    // 1. Pack & install flagship .fapp into isolated apps-dir
    let packed = parse_ok_data(&run_cli(&[
        "app",
        "pack-flagship",
        "--out",
        fapp_path.to_str().unwrap(),
    ]));
    assert_eq!(packed["appId"], "com.fabushi.global-dharma");

    let installed = parse_ok_data(&run_cli(&[
        "app",
        "install",
        fapp_path.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(installed["record"]["appId"], "com.fabushi.global-dharma");

    // 2. `fabushi app tools` lists declared tools, headless eligibility, and WASM-reported tools
    let tools_data = parse_ok_data(&run_cli(&[
        "app",
        "tools",
        "com.fabushi.global-dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(tools_data["appId"], "com.fabushi.global-dharma");
    assert_eq!(tools_data["hasLogicWasm"], true);
    let tools = tools_data["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 6);
    assert!(
        tools
            .iter()
            .any(|t| t["name"] == "dedicate_merit" && t["headlessEligible"] == true && t["executionMode"] == "auto")
    );
    assert!(tools_data["wasmReportedTools"].is_object());

    // 3. Create a 5 MiB (>4 MiB) UTF-8 text file and stream it headlessly via `fabushi app call --file`
    let large_file = tmp.path().join("large_sutra.txt");
    let mut big_bytes = Vec::with_capacity(5 * 1024 * 1024);
    big_bytes.extend_from_slice("如是我闻。一时佛在舍卫国祇树给孤独园。\n".as_bytes());
    big_bytes.resize(5 * 1024 * 1024, b'A');
    fs::write(&large_file, &big_bytes).expect("write 5 MiB temp file");

    let call_send = parse_ok_data(&run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "dedicate_merit",
        "--args",
        r#"{"targetCountry":"JP","looping":true}"#,
        "--file",
        large_file.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(call_send["executed"], true);
    assert_eq!(call_send["mode"], "headless_wasm");
    assert_eq!(call_send["result"]["status"], "staged_for_upload");
    assert_eq!(call_send["result"]["dispatched"], false);
    assert_eq!(call_send["result"]["requires_network_upload"], true);
    assert_eq!(call_send["result"]["streamingHandle"], true);
    assert_eq!(call_send["result"]["fileSizeBytes"], 5 * 1024 * 1024);
    assert_eq!(call_send["result"]["verifiedLocalBytes"], 5 * 1024 * 1024);
    assert_eq!(call_send["bytesReadFromFiles"], 5 * 1024 * 1024);
    assert_eq!(call_send["stateMutated"], true);

    // 4. Separate CLI invocation reads persisted SQLite state via `get_offering_summary`
    //    (staged honestly for network upload — zero fake offline byte credit).
    let call_summary = parse_ok_data(&run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "get_offering_summary",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(call_summary["executed"], true);
    assert_eq!(call_summary["result"]["isTransferring"], false);
    assert_eq!(
        call_summary["result"]["active_transfer"]["status"],
        "staged_for_upload"
    );
    assert_eq!(call_summary["result"]["total_transfer_bytes"], 0);
    assert_eq!(call_summary["result"]["countryList"][0], "JP");

    // 5. `stop_dharma` cancels the staged upload manifest in shared SQLite
    let call_stop = parse_ok_data(&run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "stop_dharma",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(call_stop["result"]["stopped"], true);

    let after_stop = parse_ok_data(&run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "get_offering_summary",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(after_stop["result"]["isTransferring"], false);
    assert_eq!(after_stop["result"]["total_transfer_bytes"], 0);

    // 6. UI-only tool (`open_zen_room` with `startSession=true`) fails cleanly with REQUIRES_UI fallback error
    let ui_out = run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "open_zen_room",
        "--args",
        r#"{"startSession":true}"#,
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(!ui_out.status.success(), "UI-only call must exit non-zero in headless CLI");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&ui_out.stdout),
        String::from_utf8_lossy(&ui_out.stderr)
    );
    assert!(
        combined.contains("WasmRequestedUi") || combined.contains("REQUIRES_UI"),
        "expected WasmRequestedUi/REQUIRES_UI detail, got: {combined}"
    );

    // 7. Secret file `.env` is unconditionally rejected fail-closed by Layer-1 file policy
    let secret_env = tmp.path().join(".env");
    fs::write(&secret_env, "API_KEY=super_secret").expect("write .env");
    let secret_out = run_cli(&[
        "app",
        "call",
        "com.fabushi.global-dharma",
        "dedicate_merit",
        "--file",
        secret_env.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        !secret_out.status.success(),
        "secret .env file must be blocked fail-closed"
    );
}

#[test]
fn cli_local_bump_github_init_and_history_local_flows() {
    let tmp = TempDir::new().expect("tempdir");
    let app_dir = tmp.path().join("lotus-timer");

    // 1. `app init` creates scaffold + initializes local Git repo
    let init = parse_ok_data(&run_cli(&[
        "app",
        "init",
        app_dir.to_str().unwrap(),
        "--id",
        "community.demo.lotus-timer",
        "--slug",
        "lotus-timer",
        "--name",
        "Lotus Timer",
        "--version",
        "1.0.0",
    ]));
    assert_eq!(init["initialized"], true);
    assert_eq!(init["version"], "1.0.0");

    // 2. `app bump --minor --notes` bumps 1.0.0 -> 1.1.0, updates manifest.json, creates git checkpoint
    let bumped = parse_ok_data(&run_cli(&[
        "app",
        "bump",
        app_dir.to_str().unwrap(),
        "--minor",
        "--notes",
        "Add meditation chime",
        "--json",
    ]));
    assert_eq!(bumped["bumped"], true);
    assert_eq!(bumped["previousVersion"], "1.0.0");
    assert_eq!(bumped["newVersion"], "1.1.0");
    assert_eq!(bumped["releaseNotes"], "Add meditation chime");
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(app_dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["version"], "1.1.0");
    assert_eq!(manifest["listing"]["releaseNotes"], "Add meditation chime");

    // 3. `app bump --version 2.0.0` sets explicit SemVer cleanly (not confused with CLI --version!)
    let bumped_explicit = parse_ok_data(&run_cli(&[
        "app",
        "bump",
        app_dir.to_str().unwrap(),
        "--version",
        "2.0.0",
        "--json",
    ]));
    assert_eq!(bumped_explicit["previousVersion"], "1.1.0");
    assert_eq!(bumped_explicit["newVersion"], "2.0.0");

    // 4. `app github-init` writes `.github/workflows/fabushi-publish.yml` and updates manifest listing
    let gh = parse_ok_data(&run_cli(&[
        "app",
        "github-init",
        app_dir.to_str().unwrap(),
        "--repo",
        "https://github.com/alice/lotus-timer",
        "--allow-remix",
        "--json",
    ]));
    assert_eq!(gh["initialized"], true);
    assert_eq!(gh["allowRemix"], true);
    assert_eq!(gh["repositoryUrl"], "https://github.com/alice/lotus-timer");
    let wf_path = app_dir.join(".github/workflows/fabushi-publish.yml");
    assert!(wf_path.is_file(), "expected workflow YAML at {}", wf_path.display());
    let wf_yaml = fs::read_to_string(&wf_path).unwrap();
    assert!(wf_yaml.contains("fabushi app preflight ."));
    assert!(wf_yaml.contains("fabushi app publish ."));
    let manifest_after_gh: Value =
        serde_json::from_str(&fs::read_to_string(app_dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(
        manifest_after_gh["listing"]["repositoryUrl"],
        "https://github.com/alice/lotus-timer"
    );
    assert_eq!(manifest_after_gh["listing"]["allowRemix"], true);

    // 5. `app github-init` rejects non-GitHub / private SSRF URL fail-closed
    let bad_gh = run_cli(&[
        "app",
        "github-init",
        app_dir.to_str().unwrap(),
        "--repo",
        "http://127.0.0.1:8080/evil/repo",
    ]);
    assert!(
        !bad_gh.status.success(),
        "SSRF/non-HTTPS repo URL must fail closed"
    );

    // 6. `app history --local <DIR>` works offline and lists all local Git checkpoints
    let hist = parse_ok_data(&run_cli(&[
        "app",
        "history",
        "community.demo.lotus-timer",
        "--local",
        app_dir.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(hist["mode"], "local");
    assert_eq!(hist["appId"], "community.demo.lotus-timer");
    let count = hist["count"].as_u64().unwrap_or(0);
    assert!(
        count >= 3,
        "expected >= 3 local git checkpoints (init + bumps + github-init), got {count}: {hist}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_cloud_repo_pull_push_diff_revert_channel_fork_and_e2ee_key_sync_e2e() {
    use axum::{
        Json, Router,
        extract::{Path as AxumPath, Query, State},
        http::{HeaderMap, StatusCode},
        routing::{get, post, put},
    };
    use fabushi_harness::apps::{MiniAppRevisionTree, sha256_hex};
    use gpui_telegram_proto::miniapp_package_contracts::AppForkSourceSpec;
    use gpui_telegram_proto::miniapp_repo_contracts::{
        MiniAppChannelUpdateRequest, MiniAppChannelUpdateResponse, MiniAppCommitRequest,
        MiniAppCommitResponse, MiniAppDiffResponse, MiniAppFileChangeKind, MiniAppFileContentDto,
        MiniAppFileDiffDto, MiniAppForkRequest, MiniAppForkResponse, MiniAppReleaseChannel,
        MiniAppRepoAuthorKind, MiniAppRepoInfoDto, MiniAppRevertRequest, MiniAppRevisionDto,
        MiniAppRevisionsResponse, MiniAppTreeEntryDto, MiniAppTreeResponse,
        USER_VAULT_CATEGORY_DEVELOPER_KEYS, USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1,
    };
    use gpui_telegram_proto::user_vault::{
        UpsertUserVaultItemRequest, UpsertUserVaultItemResponse, UserVaultItemDto,
        UserVaultSyncPullResponse,
    };
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    // Build a valid MiniApp tree to serve from the mock cloud repo.
    let tmp = TempDir::new().expect("tempdir");
    let seed_dir = tmp.path().join("seed-app");
    let _ = parse_ok_data(&run_cli(&[
        "app",
        "init",
        seed_dir.to_str().unwrap(),
        "--id",
        "community.demo.cloud-zen",
        "--slug",
        "cloud-zen",
        "--name",
        "Cloud Zen",
        "--version",
        "1.0.0",
    ]));
    let seed_tree = MiniAppRevisionTree::from_directory(&seed_dir).expect("seed tree");
    let seed_entries: Vec<MiniAppTreeEntryDto> = seed_tree
        .entries()
        .into_iter()
        .map(|e| MiniAppTreeEntryDto {
            path: e.path,
            sha256: e.sha256,
            size_bytes: e.bytes.len() as u64,
            mime_type: e.mime_type,
            is_binary: e.is_binary,
        })
        .collect();
    let seed_files: Vec<MiniAppFileContentDto> = seed_tree
        .entries()
        .into_iter()
        .map(|e| MiniAppFileContentDto {
            path: e.path,
            sha256: e.sha256,
            size_bytes: e.bytes.len() as u64,
            is_binary: e.is_binary,
            text_content: Some(String::from_utf8(e.bytes).unwrap()),
            base64_content: None,
        })
        .collect();
    let seed_tree_sha = seed_tree.tree_sha256();
    let seed_manifest_json =
        String::from_utf8(seed_tree.files["manifest.json"].clone()).unwrap();

    #[derive(Clone)]
    struct CloudMockState {
        tree_entries: Vec<MiniAppTreeEntryDto>,
        tree_files: Vec<MiniAppFileContentDto>,
        tree_sha: String,
        manifest_json: String,
        vault_rev: Arc<Mutex<i64>>,
        vault_items: Arc<Mutex<Vec<UserVaultItemDto>>>,
        vault_raw_bodies: Arc<Mutex<Vec<String>>>,
        commits_seen: Arc<Mutex<Vec<MiniAppCommitRequest>>>,
    }

    let state = CloudMockState {
        tree_entries: seed_entries,
        tree_files: seed_files,
        tree_sha: seed_tree_sha,
        manifest_json: seed_manifest_json,
        vault_rev: Arc::new(Mutex::new(0)),
        vault_items: Arc::new(Mutex::new(Vec::new())),
        vault_raw_bodies: Arc::new(Mutex::new(Vec::new())),
        commits_seen: Arc::new(Mutex::new(Vec::new())),
    };

    fn sample_repo(app_id: &str, slug: &str) -> MiniAppRepoInfoDto {
        MiniAppRepoInfoDto {
            app_id: app_id.to_string(),
            slug: slug.to_string(),
            owner_user_id: 42,
            default_branch: "main".to_string(),
            head_rev_id: Some("rev_001".to_string()),
            active_stable_version: Some("1.0.0".to_string()),
            active_beta_version: Some("1.1.0".to_string()),
            repository_url: None,
            allow_remix: true,
            forked_from: None,
            revision_count: 1,
            updated_at: "2026-12-08T03:00:00Z".to_string(),
        }
    }

    let app = Router::new()
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo",
            get(move |AxumPath(app_id): AxumPath<String>| async move {
                Json(sample_repo(&app_id, "cloud-zen"))
            }),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/revisions",
            get(|AxumPath(app_id): AxumPath<String>| async move {
                Json(MiniAppRevisionsResponse {
                    app_id: app_id.clone(),
                    head_rev_id: Some("rev_001".to_string()),
                    revisions: vec![MiniAppRevisionDto {
                        rev_id: "rev_001".to_string(),
                        app_id,
                        parent_rev_id: None,
                        branch: "main".to_string(),
                        message: "chore: initial cloud commit".to_string(),
                        author_kind: MiniAppRepoAuthorKind::User,
                        tree_sha256: "a".repeat(64),
                        file_count: 4,
                        release_version: Some("1.0.0".to_string()),
                        release_channel: Some(MiniAppReleaseChannel::Stable),
                        created_at: "2026-12-08T03:00:00Z".to_string(),
                    }],
                })
            }),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/tree",
            get(
                |State(st): State<CloudMockState>,
                 AxumPath(app_id): AxumPath<String>,
                 Query(q): Query<HashMap<String, String>>| async move {
                    let rev_id = q
                        .get("rev_id")
                        .cloned()
                        .unwrap_or_else(|| "rev_001".to_string());
                    let mut files = st.tree_files.clone();
                    let mut manifest_json = st.manifest_json.clone();
                    if app_id.ends_with(".remixed-zen") {
                        let mut mv: Value = serde_json::from_str(&manifest_json).unwrap();
                        mv["id"] = Value::String(app_id.clone());
                        mv["slug"] = Value::String("remixed-zen".to_string());
                        manifest_json = serde_json::to_string_pretty(&mv).unwrap();
                        if let Some(mf) = files.iter_mut().find(|f| f.path == "manifest.json") {
                            mf.sha256 = sha256_hex(manifest_json.as_bytes());
                            mf.size_bytes = manifest_json.len() as u64;
                            mf.text_content = Some(manifest_json.clone());
                        }
                    }
                    Json(MiniAppTreeResponse {
                        app_id,
                        rev_id,
                        tree_sha256: st.tree_sha.clone(),
                        manifest_json: Some(manifest_json),
                        entries: st.tree_entries.clone(),
                        files,
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/diff",
            get(
                |AxumPath(app_id): AxumPath<String>, Query(q): Query<HashMap<String, String>>| async move {
                    Json(MiniAppDiffResponse {
                        app_id,
                        from_rev_id: q.get("from").cloned(),
                        to_rev_id: q.get("to").cloned().unwrap_or_else(|| "rev_002".to_string()),
                        files: vec![MiniAppFileDiffDto {
                            path: "ui/web/index.html".to_string(),
                            kind: MiniAppFileChangeKind::Modified,
                            old_sha256: Some("1".repeat(64)),
                            new_sha256: Some("2".repeat(64)),
                            is_binary: false,
                            unified_diff: Some("@@ -1 +1 @@\n-old\n+new".to_string()),
                            lines_added: 1,
                            lines_removed: 1,
                        }],
                        total_added: 1,
                        total_removed: 1,
                        added_capabilities: vec![],
                        removed_capabilities: vec![],
                        added_hosts: vec![],
                        requires_permission_approval: false,
                        suggested_release_notes: "Updated index.html".to_string(),
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/commits",
            post(
                move |State(st): State<CloudMockState>,
                      AxumPath(app_id): AxumPath<String>,
                      headers: HeaderMap,
                      Json(body): Json<MiniAppCommitRequest>| async move {
                    assert_eq!(
                        headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(""),
                        "Bearer cli-repo-tok"
                    );
                    st.commits_seen.lock().unwrap().push(body.clone());
                    let mut repo = sample_repo(&app_id, "cloud-zen");
                    repo.head_rev_id = Some("rev_002".to_string());
                    (
                        StatusCode::CREATED,
                        Json(MiniAppCommitResponse {
                            repo,
                            revision: MiniAppRevisionDto {
                                rev_id: "rev_002".to_string(),
                                app_id,
                                parent_rev_id: body.expected_parent_rev_id,
                                branch: "main".to_string(),
                                message: body.message,
                                author_kind: body.author_kind,
                                tree_sha256: "b".repeat(64),
                                file_count: 4,
                                release_version: None,
                                release_channel: None,
                                created_at: "2026-12-08T03:05:00Z".to_string(),
                            },
                            preview_url: "/api/v1/fabushi/apps/community.demo.cloud-zen/repo/preview.fapp?rev_id=rev_002".to_string(),
                        }),
                    )
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/repo/revert",
            post(
                move |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppRevertRequest>| async move {
                    assert_eq!(body.target_rev_id, "rev_001");
                    let mut repo = sample_repo(&app_id, "cloud-zen");
                    repo.head_rev_id = Some("rev_003".to_string());
                    (
                        StatusCode::CREATED,
                        Json(MiniAppCommitResponse {
                            repo,
                            revision: MiniAppRevisionDto {
                                rev_id: "rev_003".to_string(),
                                app_id,
                                parent_rev_id: Some("rev_002".to_string()),
                                branch: "main".to_string(),
                                message: body.message.unwrap_or_else(|| "revert".to_string()),
                                author_kind: MiniAppRepoAuthorKind::User,
                                tree_sha256: "a".repeat(64),
                                file_count: 4,
                                release_version: None,
                                release_channel: None,
                                created_at: "2026-12-08T03:06:00Z".to_string(),
                            },
                            preview_url: "/api/v1/fabushi/apps/community.demo.cloud-zen/repo/preview.fapp?rev_id=rev_003".to_string(),
                        }),
                    )
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/channels",
            put(
                |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppChannelUpdateRequest>| async move {
                    Json(MiniAppChannelUpdateResponse {
                        app_id,
                        channel: body.channel,
                        active_version: body.version,
                        previous_version: Some("1.1.0".to_string()),
                        message: "Instant zero-re-review rollback complete".to_string(),
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/{app_id}/fork",
            post(
                move |AxumPath(app_id): AxumPath<String>, Json(body): Json<MiniAppForkRequest>| async move {
                    let new_app_id = format!("community.fabushi-studio.{}", body.new_slug);
                    let repo = sample_repo(&new_app_id, &body.new_slug);
                    (
                        StatusCode::CREATED,
                        Json(MiniAppForkResponse {
                            new_app_id,
                            new_slug: body.new_slug,
                            forked_from: AppForkSourceSpec {
                                app_id,
                                version: "1.0.0".to_string(),
                                author_name: Some("Demo Author".to_string()),
                            },
                            repo,
                            head_rev_id: "rev_fork_001".to_string(),
                        }),
                    )
                },
            ),
        )
        .route(
            "/api/v1/user-vault/items",
            get(
                |State(st): State<CloudMockState>, Query(q): Query<HashMap<String, String>>| async move {
                    let rev = *st.vault_rev.lock().unwrap();
                    let cat = q.get("category").map(String::as_str);
                    let items = st
                        .vault_items
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|i| cat.is_none_or(|c| i.category == c))
                        .cloned()
                        .collect();
                    Json(UserVaultSyncPullResponse {
                        latest_revision: rev,
                        items,
                    })
                },
            ),
        )
        .route(
            "/api/v1/user-vault/items/{category}/{item_key}",
            put(
                |State(st): State<CloudMockState>,
                 AxumPath((category, item_key)): AxumPath<(String, String)>,
                 body: String| async move {
                    let req: UpsertUserVaultItemRequest = serde_json::from_str(&body).unwrap();
                    st.vault_raw_bodies.lock().unwrap().push(body);
                    let mut rev_guard = st.vault_rev.lock().unwrap();
                    *rev_guard += 1;
                    let rev = *rev_guard;
                    drop(rev_guard);
                    let mut items = st.vault_items.lock().unwrap();
                    items.retain(|i| !(i.category == category && i.item_key == item_key));
                    items.push(UserVaultItemDto {
                        category: category.clone(),
                        item_key: item_key.clone(),
                        revision: rev,
                        nonce_b64: req.nonce_b64,
                        ciphertext_b64: req.ciphertext_b64,
                        deleted: req.deleted,
                        updated_at_ms: 1_765_162_900_000,
                    });
                    Json(UpsertUserVaultItemResponse {
                        ok: true,
                        category,
                        item_key,
                        revision: rev,
                        updated_at_ms: 1_765_162_900_000,
                    })
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server_url = format!("http://{addr}");

    // 1. `app pull` pulls cloud revision tree and unpacks into local Git workspace
    let studio_root = tmp.path().join("studio");
    let pulled = parse_ok_data(&run_cli(&[
        "app",
        "pull",
        "community.demo.cloud-zen",
        "--dir",
        studio_root.to_str().unwrap(),
        "--rev",
        "rev_001",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(pulled["pulled"], true);
    assert_eq!(pulled["source"], "cloud_repo");
    assert_eq!(pulled["slug"], "cloud-zen");
    let pulled_project = studio_root.join("cloud-zen");
    assert!(pulled_project.join("manifest.json").is_file());
    assert!(pulled_project.join("ui/web/index.html").is_file());

    // 2. Edit a file locally and `app push` to cloud repo
    fs::write(
        pulled_project.join("ui/web/index.html"),
        "<!DOCTYPE html><html><body><h1>Cloud Zen v2</h1></body></html>\n",
    )
    .unwrap();
    let pushed = parse_ok_data(&run_cli(&[
        "app",
        "push",
        pulled_project.to_str().unwrap(),
        "-m",
        "feat: update heading",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(pushed["pushed"], true);
    assert_eq!(pushed["revision"]["revId"], "rev_002");
    assert_eq!(state.commits_seen.lock().unwrap().len(), 1);

    // 3. `app diff` + `app revert` + `app channel` + `app fork --pull-dir`
    let diff = parse_ok_data(&run_cli(&[
        "app",
        "diff",
        "community.demo.cloud-zen",
        "--from",
        "rev_001",
        "--to",
        "rev_002",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(diff["totalAdded"], 1);

    let reverted = parse_ok_data(&run_cli(&[
        "app",
        "revert",
        "community.demo.cloud-zen",
        "rev_001",
        "-m",
        "revert heading",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(reverted["reverted"], true);
    assert_eq!(reverted["revision"]["revId"], "rev_003");

    let channel = parse_ok_data(&run_cli(&[
        "app",
        "channel",
        "community.demo.cloud-zen",
        "--channel",
        "stable",
        "--version",
        "1.0.0",
        "--reason",
        "instant rollback",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(channel["updated"], true);
    assert_eq!(channel["activeVersion"], "1.0.0");

    let fork_root = tmp.path().join("forks");
    let forked = parse_ok_data(&run_cli(&[
        "app",
        "fork",
        "community.demo.cloud-zen",
        "--slug",
        "remixed-zen",
        "--name",
        "Remixed Zen",
        "--pull-dir",
        fork_root.to_str().unwrap(),
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(forked["forked"], true);
    assert_eq!(forked["newAppId"], "community.fabushi-studio.remixed-zen");
    assert!(fork_root.join("remixed-zen/manifest.json").is_file());

    // 4. `app key-sync` push from device A -> pull onto device B (E2EE UserVault, zero plaintext!)
    let dev_a_data = tmp.path().join("device-a");
    let dev_b_data = tmp.path().join("device-b");
    let vault_key_hex = "77".repeat(32);

    let key_push = parse_ok_data(&run_cli(&[
        "app",
        "key-sync",
        "--direction",
        "push",
        "--vault-key",
        &vault_key_hex,
        "--data-dir",
        dev_a_data.to_str().unwrap(),
        "--user-id",
        "42",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(key_push["synced"], true);
    assert_eq!(key_push["direction"], "push");
    assert_eq!(key_push["category"], USER_VAULT_CATEGORY_DEVELOPER_KEYS);
    assert_eq!(key_push["itemKey"], USER_VAULT_ITEM_DEVELOPER_SIGNING_KEY_V1);
    let pushed_key_id = key_push["keyId"].as_str().unwrap().to_string();
    let pushed_pub_hex = key_push["publicKeyHex"].as_str().unwrap().to_string();
    // Verify zero plaintext keyId / pubkey sent to server
    {
        let bodies = state.vault_raw_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert!(!bodies[0].contains(&pushed_key_id));
        assert!(!bodies[0].contains(&pushed_pub_hex));
    }

    let key_pull = parse_ok_data(&run_cli(&[
        "app",
        "key-sync",
        "--direction",
        "pull",
        "--vault-key",
        &vault_key_hex,
        "--data-dir",
        dev_b_data.to_str().unwrap(),
        "--user-id",
        "42",
        "--server-url",
        &server_url,
        "--token",
        "cli-repo-tok",
        "--json",
    ]));
    assert_eq!(key_pull["synced"], true);
    assert_eq!(key_pull["direction"], "pull");
    assert_eq!(key_pull["keyId"], pushed_key_id);
    assert_eq!(key_pull["publicKeyHex"], pushed_pub_hex);

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_domain_verification_moderation_and_personal_shortcuts_roundtrip() {
    use axum::extract::{Path as AxumPath, Query};
    use axum::http::HeaderMap;
    use axum::routing::{get, post, put};
    use axum::{Json, Router};
    use gpui_telegram_proto::miniapp_package_contracts::{
        PersonalWebShortcutDto, PersonalWebShortcutsResponse, UpsertPersonalWebShortcutRequest,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::{
        AdminReviewDecisionRequest, AdminReviewDecisionResponse, AdminReviewQueueItemDto,
        AdminReviewQueueResponse, CreateDomainChallengeRequest, DomainChallengeDto,
        DomainChallengeProofInstructionsDto, MyVerifiedDomainsResponse, VerifiedDomainDto,
        VerifyDomainChallengeRequest, VerifyDomainChallengeResponse,
    };
    use std::collections::HashMap;
    use tokio::net::TcpListener;

    let router = Router::new()
        .route(
            "/api/v1/fabushi/apps/domain-challenges",
            post(
                |headers: HeaderMap, Json(req): Json<CreateDomainChallengeRequest>| async move {
                    assert_eq!(
                        headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(""),
                        "Bearer cli-gov-token"
                    );
                    assert_eq!(req.host_or_url, "sarvakosa.com");
                    Json(DomainChallengeDto {
                        challenge_id: "chg_cli_001".to_string(),
                        normalized_host: "sarvakosa.com".to_string(),
                        token: "fabushi-site-verification=v1.chg_cli_001.mac".to_string(),
                        status: "pending".to_string(),
                        method: None,
                        expires_at: "2026-12-12T07:00:00Z".to_string(),
                        verified_at: None,
                        reverify_due_at: None,
                        instructions: DomainChallengeProofInstructionsDto {
                            well_known_txt_url:
                                "https://sarvakosa.com/.well-known/fabushi-site-verification.txt"
                                    .to_string(),
                            well_known_json_url:
                                "https://sarvakosa.com/.well-known/fabushi-site-verification.json"
                                    .to_string(),
                            dns_txt_host: "_fabushi-verify.sarvakosa.com".to_string(),
                            dns_txt_apex_host: "sarvakosa.com".to_string(),
                            html_meta_tag:
                                "<meta name=\"fabushi-site-verification\" content=\"fabushi-site-verification=v1.chg_cli_001.mac\">"
                                    .to_string(),
                        },
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/domain-challenges/{challenge_id}/verify",
            post(
                |AxumPath(challenge_id): AxumPath<String>,
                 Json(req): Json<VerifyDomainChallengeRequest>| async move {
                    assert_eq!(challenge_id, "chg_cli_001");
                    assert_eq!(req.method, "well_known_file");
                    Json(VerifyDomainChallengeResponse {
                        verified: true,
                        challenge_id,
                        normalized_host: "sarvakosa.com".to_string(),
                        method: req.method,
                        verified_at: "2026-12-09T07:10:00Z".to_string(),
                        reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                        resolved_ips: vec!["93.184.216.34".to_string()],
                        probe_target:
                            "https://sarvakosa.com/.well-known/fabushi-site-verification.txt"
                                .to_string(),
                        message: "Verified".to_string(),
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/domains/mine",
            get(|| async {
                Json(MyVerifiedDomainsResponse {
                    domains: vec![VerifiedDomainDto {
                        normalized_host: "sarvakosa.com".to_string(),
                        owner_user_id: 42,
                        challenge_id: "chg_cli_001".to_string(),
                        method: "well_known_file".to_string(),
                        status: "active".to_string(),
                        verified_at: "2026-12-09T07:10:00Z".to_string(),
                        reverify_due_at: "2027-03-09T07:10:00Z".to_string(),
                    }],
                })
            }),
        )
        .route(
            "/api/v1/fabushi/apps/admin/review-queue",
            get(|Query(params): Query<HashMap<String, String>>| async move {
                assert_eq!(
                    params.get("status").map(String::as_str),
                    Some("pending_admin_review")
                );
                Json(AdminReviewQueueResponse {
                    items: vec![AdminReviewQueueItemDto {
                        app_id: "web.thirdparty.com.sarvakosa".to_string(),
                        slug: "sarvakosa-com".to_string(),
                        name: "Sarvakosa".to_string(),
                        version: "1.0.0".to_string(),
                        status: "pending_admin_review".to_string(),
                        publisher_user_id: 42,
                        publisher_username: Some("dharma_dev".to_string()),
                        domain_verified: true,
                        verified_domain: Some("sarvakosa.com".to_string()),
                        ai_advisory_score: Some(94),
                        ai_advisory_verdict: Some("approve".to_string()),
                        submitted_at: "2026-12-09T07:12:00Z".to_string(),
                        updated_at: "2026-12-09T07:12:00Z".to_string(),
                        ..AdminReviewQueueItemDto::default()
                    }],
                    total: 1,
                })
            }),
        )
        .route(
            "/api/v1/fabushi/apps/admin/{app_id}/decision",
            post(
                |AxumPath(app_id): AxumPath<String>,
                 Json(req): Json<AdminReviewDecisionRequest>| async move {
                    assert_eq!(app_id, "web.thirdparty.com.sarvakosa");
                    assert_eq!(req.decision, "approve");
                    assert_eq!(req.notes.as_deref(), Some("Verified owner"));
                    Json(AdminReviewDecisionResponse {
                        app_id,
                        version: "1.0.0".to_string(),
                        previous_status: "pending_admin_review".to_string(),
                        status: "published".to_string(),
                        reviewed_by_user_id: 1,
                        reviewed_at: "2026-12-09T07:20:00Z".to_string(),
                        audit_id: "aud_cli_1".to_string(),
                        message: "Approved".to_string(),
                    })
                },
            ),
        )
        .route(
            "/api/v1/fabushi/apps/shortcuts",
            get(|| async {
                Json(PersonalWebShortcutsResponse {
                    shortcuts: vec![PersonalWebShortcutDto {
                        shortcut_id: "sc-sarvakosa".to_string(),
                        title: "Sarvakosa".to_string(),
                        url: "https://sarvakosa.com/".to_string(),
                        canonical_origin: "https://sarvakosa.com".to_string(),
                        icon_url: None,
                        icon_emoji: None,
                        category: "reference".to_string(),
                        description: String::new(),
                        pinned: true,
                        created_at_ms: 1_700_000_000_000,
                        updated_at_ms: 1_700_000_000_000,
                    }],
                })
            }),
        )
        .route(
            "/api/v1/fabushi/apps/shortcuts/{shortcut_id}",
            put(
                |AxumPath(shortcut_id): AxumPath<String>,
                 Json(req): Json<UpsertPersonalWebShortcutRequest>| async move {
                    assert_eq!(shortcut_id, "sc-sarvakosa");
                    assert_eq!(req.title, "Sarvakosa");
                    Json(PersonalWebShortcutDto {
                        shortcut_id,
                        title: req.title,
                        url: req.url,
                        canonical_origin: "https://sarvakosa.com".to_string(),
                        icon_url: req.icon_url,
                        icon_emoji: req.icon_emoji,
                        category: req.category.unwrap_or_else(|| "web".to_string()),
                        description: req.description.unwrap_or_default(),
                        pinned: req.pinned.unwrap_or(false),
                        created_at_ms: 1_700_000_000_000,
                        updated_at_ms: 1_700_000_000_001,
                    })
                },
            )
            .delete(|AxumPath(shortcut_id): AxumPath<String>| async move {
                Json(serde_json::json!({ "ok": true, "shortcut_id": shortcut_id }))
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let server_url = format!("http://{addr}");

    // 1. domain-challenge
    let chg = parse_ok_data(&run_cli(&[
        "app",
        "domain-challenge",
        "https://sarvakosa.com/",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(chg["challengeId"], "chg_cli_001");
    assert_eq!(chg["normalizedHost"], "sarvakosa.com");

    // 2. domain-verify
    let ver = parse_ok_data(&run_cli(&[
        "app",
        "domain-verify",
        "chg_cli_001",
        "--method",
        "well_known_file",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(ver["verified"], true);
    assert_eq!(ver["method"], "well_known_file");

    // 3. domains
    let doms = parse_ok_data(&run_cli(&[
        "app",
        "domains",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(doms["count"], 1);
    assert_eq!(doms["domains"][0]["normalizedHost"], "sarvakosa.com");

    // 4. review-queue
    let queue = parse_ok_data(&run_cli(&[
        "app",
        "review-queue",
        "--status",
        "pending_admin_review",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(queue["total"], 1);
    assert_eq!(queue["items"][0]["appId"], "web.thirdparty.com.sarvakosa");

    // 5. review-decision
    let dec = parse_ok_data(&run_cli(&[
        "app",
        "review-decision",
        "web.thirdparty.com.sarvakosa",
        "--decision",
        "approve",
        "--notes",
        "Verified owner",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(dec["status"], "published");
    assert_eq!(dec["auditId"], "aud_cli_1");

    // 6. shortcuts add -> list -> remove
    let sc_add = parse_ok_data(&run_cli(&[
        "app",
        "shortcuts",
        "add",
        "https://sarvakosa.com/",
        "--id",
        "sc-sarvakosa",
        "--title",
        "Sarvakosa",
        "--pinned",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(sc_add["shortcutId"], "sc-sarvakosa");
    assert_eq!(sc_add["pinned"], true);

    let sc_list = parse_ok_data(&run_cli(&[
        "app",
        "shortcuts",
        "list",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(sc_list["count"], 1);

    let sc_rm = parse_ok_data(&run_cli(&[
        "app",
        "shortcuts",
        "remove",
        "sc-sarvakosa",
        "--server-url",
        &server_url,
        "--token",
        "cli-gov-token",
        "--json",
    ]));
    assert_eq!(sc_rm["deleted"], true);
    assert_eq!(sc_rm["shortcutId"], "sc-sarvakosa");

    server_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_moderation_models_report_reports_audits_and_visibility_roundtrip() {
    use std::collections::HashMap;

    use axum::extract::{Path as AxumPath, Query};
    use axum::http::HeaderMap;
    use axum::routing::{get, patch, post};
    use axum::{Json, Router};
    use gpui_telegram_proto::moderation_contracts::{
        ContentReportDto, ContentReportsListResponse, ContentVisibility,
        FABUSHI_MODERATION_BOT_DISPLAY_NAME, FABUSHI_MODERATION_BOT_USER_ID,
        FABUSHI_MODERATION_BOT_USERNAME, MODERATION_RUBRIC_VERSION_V1, ModerationAuditDto,
        ModerationAuditsListResponse, ModerationContentDomain, ModerationOutcomeStatus,
        ModerationVerdictDto, OfficialModerationDomainPolicyDto,
        OfficialModerationModelDescriptorDto, OfficialModerationModelsResponse,
        ReportReasonCategory, SubmitContentReportRequest, SubmitContentReportResponse,
        UpdateContentVisibilityRequest, UpdateContentVisibilityResponse,
    };
    use tokio::net::TcpListener;

    let sample_verdict = ModerationVerdictDto {
        rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
        domain: ModerationContentDomain::Music,
        reviewer_name: ModerationContentDomain::Music
            .reviewer_persona_zh()
            .to_string(),
        model_id: "gemini-2.5-flash".to_string(),
        content_sha256: "a".repeat(64),
        outcome: ModerationOutcomeStatus::TakenDown,
        overall_score: 28,
        confidence: 0.96,
        violations: Vec::new(),
        dimension_scores: Vec::new(),
        summary_zh: "经音乐专用官方 AI 审核员核实存在违规内容，已自动下架。".to_string(),
        summary_en: "Confirmed policy violation by Music AI Reviewer; content taken down."
            .to_string(),
        remediation_hints: Vec::new(),
        reviewed_at_ms: 1_765_000_000_000,
    };
    let report_verdict = sample_verdict.clone();

    let router = Router::new()
        .route(
            "/api/v1/fabushi/moderation/models",
            get(|| async {
                Json(OfficialModerationModelsResponse {
                    rubric_version: MODERATION_RUBRIC_VERSION_V1.to_string(),
                    reviewer_bot_user_id: FABUSHI_MODERATION_BOT_USER_ID,
                    reviewer_bot_username: FABUSHI_MODERATION_BOT_USERNAME.to_string(),
                    reviewer_bot_display_name: FABUSHI_MODERATION_BOT_DISPLAY_NAME.to_string(),
                    official_models: vec![OfficialModerationModelDescriptorDto {
                        model_id: "gemini-2.5-flash".to_string(),
                        vendor: "google".to_string(),
                        display_name: "Gemini 2.5 Flash".to_string(),
                        cost_tier: "economical".to_string(),
                        rationale: "Official Go-tier long-context media reviewer".to_string(),
                        input_per_million_micros: 300_000,
                        output_per_million_micros: 2_500_000,
                        context_window: 1_000_000,
                        supported_domains: vec![
                            ModerationContentDomain::Music,
                            ModerationContentDomain::Book,
                        ],
                    }],
                    domain_policies: vec![OfficialModerationDomainPolicyDto {
                        domain: ModerationContentDomain::Music,
                        display_name_zh: "音乐".to_string(),
                        display_name_en: "Music".to_string(),
                        reviewer_persona_zh: "音乐专用 AI 审核员".to_string(),
                        reviewer_persona_en: "Fabushi Dedicated Music AI Reviewer".to_string(),
                        primary_model_id: "gemini-2.5-flash".to_string(),
                        fallback_model_ids: vec!["deepseek-v3.2".to_string()],
                        min_overall_score: 80,
                        min_safety_score: 90,
                    }],
                    local_and_byok_allowed: false,
                    free_models_allowed: false,
                })
            }),
        )
        .route(
            "/api/v1/fabushi/moderation/report",
            post(
                move |headers: HeaderMap, Json(req): Json<SubmitContentReportRequest>| {
                    let v = report_verdict.clone();
                    async move {
                        assert_eq!(
                            headers
                                .get("authorization")
                                .and_then(|h| h.to_str().ok()),
                            Some("Bearer cli-mod-token")
                        );
                        assert_eq!(req.domain, ModerationContentDomain::Music);
                        assert_eq!(req.target_id, "cr_music_99");
                        assert_eq!(req.reason_category, ReportReasonCategory::ScamOrFraud);
                        assert_eq!(req.reason_detail, "Contains phishing links");
                        Json(SubmitContentReportResponse {
                            report_id: "rep_cli_99".to_string(),
                            status: ModerationOutcomeStatus::TakenDown,
                            takedown_applied: true,
                            verdict: v,
                            billed_to_reporter: true,
                            billed_model_id: "gemini-2.5-flash".to_string(),
                            notification_sent: true,
                            message_zh: "举报核实违规，已自动下架并通知双方。".to_string(),
                            message_en: "Violation confirmed; auto-taken down and notified."
                                .to_string(),
                        })
                    }
                },
            ),
        )
        .route(
            "/api/v1/fabushi/moderation/reports/mine",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("limit").map(String::as_str), Some("10"));
                Json(ContentReportsListResponse {
                    reports: vec![ContentReportDto {
                        report_id: "rep_cli_99".to_string(),
                        domain: ModerationContentDomain::Music,
                        target_id: "cr_music_99".to_string(),
                        target_title: Some("Spam Track".to_string()),
                        reporter_user_id: 2002,
                        author_user_id: Some(1001),
                        reason_category: ReportReasonCategory::ScamOrFraud,
                        reason_detail: "Contains phishing links".to_string(),
                        content_sha256: "a".repeat(64),
                        status: ModerationOutcomeStatus::TakenDown,
                        takedown_applied: true,
                        billed_model_id: "gemini-2.5-flash".to_string(),
                        verdict: None,
                        created_at_ms: 1_765_000_000_000,
                        resolved_at_ms: Some(1_765_000_001_000),
                    }],
                    total: 1,
                })
            }),
        )
        .route(
            "/api/v1/fabushi/moderation/audits/mine",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                assert_eq!(q.get("limit").map(String::as_str), Some("5"));
                Json(ModerationAuditsListResponse {
                    audits: vec![ModerationAuditDto {
                        audit_id: "aud_cli_55".to_string(),
                        domain: ModerationContentDomain::Moment,
                        target_id: "fpost_55".to_string(),
                        mode: "publish_review".to_string(),
                        actor_user_id: 2002,
                        billed_user_id: 2002,
                        visibility: ContentVisibility::Public,
                        model_id: "deepseek-v3.2".to_string(),
                        content_sha256: "b".repeat(64),
                        outcome: ModerationOutcomeStatus::Approved,
                        overall_score: 95,
                        confidence: 0.95,
                        summary_zh: "审核通过并自动发布。".to_string(),
                        summary_en: "Approved and auto-published.".to_string(),
                        verdict: None,
                        created_at_ms: 1_765_000_000_000,
                    }],
                    total: 1,
                })
            }),
        )
        .route(
            "/api/v1/fabushi/moments/{id}/visibility",
            patch(
                |AxumPath(id): AxumPath<String>,
                 Json(req): Json<UpdateContentVisibilityRequest>| async move {
                    assert_eq!(id, "fpost_55");
                    assert_eq!(req.visibility, ContentVisibility::Private);
                    Json(UpdateContentVisibilityResponse {
                        domain: ModerationContentDomain::Moment,
                        target_id: id,
                        visibility: req.visibility,
                        moderation_triggered: false,
                        verdict: None,
                        message_zh: "已设为仅自己可见（免审核）。".to_string(),
                        message_en: "Set to private (only me).".to_string(),
                    })
                },
            ),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let server_url = format!("http://{addr}");

    // 1. moderation models
    let models = parse_ok_data(&run_cli(&[
        "moderation",
        "models",
        "--server-url",
        &server_url,
        "--json",
    ]));
    assert_eq!(models["local_and_byok_allowed"], false);
    assert_eq!(models["free_models_allowed"], false);
    assert_eq!(models["reviewer_bot_username"], "FabushiReviewBot");

    // 2. moderation report
    let report = parse_ok_data(&run_cli(&[
        "moderation",
        "report",
        "--domain",
        "music",
        "--target-id",
        "cr_music_99",
        "--reason",
        "scam",
        "--detail",
        "Contains phishing links",
        "--server-url",
        &server_url,
        "--token",
        "cli-mod-token",
        "--json",
    ]));
    assert_eq!(report["report_id"], "rep_cli_99");
    assert_eq!(report["takedown_applied"], true);
    assert_eq!(report["billed_to_reporter"], true);
    assert_eq!(report["billed_model_id"], "gemini-2.5-flash");

    // 3. moderation reports
    let reports = parse_ok_data(&run_cli(&[
        "moderation",
        "reports",
        "--limit",
        "10",
        "--server-url",
        &server_url,
        "--token",
        "cli-mod-token",
        "--json",
    ]));
    assert_eq!(reports["total"], 1);
    assert_eq!(reports["reports"][0]["report_id"], "rep_cli_99");

    // 4. moderation audits
    let audits = parse_ok_data(&run_cli(&[
        "moderation",
        "audits",
        "--limit",
        "5",
        "--server-url",
        &server_url,
        "--token",
        "cli-mod-token",
        "--json",
    ]));
    assert_eq!(audits["total"], 1);
    assert_eq!(audits["audits"][0]["audit_id"], "aud_cli_55");

    // 5. moderation visibility
    let vis = parse_ok_data(&run_cli(&[
        "moderation",
        "visibility",
        "--domain",
        "moment",
        "--target-id",
        "fpost_55",
        "--visibility",
        "private",
        "--server-url",
        &server_url,
        "--token",
        "cli-mod-token",
        "--json",
    ]));
    assert_eq!(vis["visibility"], "private");
    assert_eq!(vis["moderation_triggered"], false);

    server_handle.abort();
}

#[test]
fn cli_verify_and_install_plain_codex_zip_and_static_web_tar_gz() {
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;

    let tmp = TempDir::new().expect("tempdir");
    let apps_dir = tmp.path().join("apps");

    // 1. Build a plain Codex-style .zip with wrapper root dir, macOS junk, plugin.json, SKILL.md, and mcp.json
    let codex_zip_path = tmp.path().join("codex-assistant.zip");
    {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            zw.start_file("__MACOSX/._codex-assistant", opts).unwrap();
            zw.write_all(b"mac junk").unwrap();
            zw.start_file("codex-assistant/.codex-plugin/plugin.json", opts)
                .unwrap();
            zw.write_all(
                br#"{
                  "name": "codex-assistant",
                  "version": "1.2.0",
                  "description": "Portable Codex plugin packaged as a plain zip",
                  "interface": { "displayName": "Codex Assistant" }
                }"#,
            )
            .unwrap();
            zw.start_file("codex-assistant/skills/triage/SKILL.md", opts)
                .unwrap();
            zw.write_all(
                b"---\nname: triage\ndescription: Triage issues cleanly\n---\n\n# Triage\nFollow standard triage steps.\n",
            )
            .unwrap();
            zw.start_file("codex-assistant/mcp.json", opts).unwrap();
            zw.write_all(
                br#"{
                  "mcpServers": {
                    "docs": { "url": "https://docs.example.com/mcp" }
                  }
                }"#,
            )
            .unwrap();
            zw.finish().unwrap();
        }
        fs::write(&codex_zip_path, cursor.into_inner()).unwrap();
    }

    let verified_zip = parse_ok_data(&run_cli(&[
        "app",
        "verify",
        codex_zip_path.to_str().unwrap(),
    ]));
    assert_eq!(verified_zip["verified"], true);
    assert_eq!(verified_zip["packageKind"], "agentPlugin");
    assert_eq!(verified_zip["sourceFormat"], "zip");
    assert_eq!(verified_zip["skillsCount"], 1);
    assert_eq!(verified_zip["mcpServersCount"], 1);

    let installed_zip = parse_ok_data(&run_cli(&[
        "app",
        "install",
        codex_zip_path.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    let codex_app_id = installed_zip["record"]["appId"]
        .as_str()
        .expect("appId")
        .to_string();
    assert_eq!(installed_zip["packageKind"], "agentPlugin");
    assert_eq!(installed_zip["discoveredSkills"], serde_json::json!(["triage"]));
    assert_eq!(installed_zip["discoveredMcpServers"], serde_json::json!(["docs"]));

    // 2. Build a plain static web .tar.gz containing only index.html + app.js (no manifest.json)
    let web_tgz_path = tmp.path().join("mini-calc.tar.gz");
    {
        let gz = GzEncoder::new(Vec::new(), Compression::default());
        let mut tar = tar::Builder::new(gz);
        let html = b"<!doctype html><html><head><title>Mini Calc</title></head><body><h1>Calc</h1><script src=\"app.js\"></script></body></html>";
        let mut h1 = tar::Header::new_gnu();
        h1.set_size(html.len() as u64);
        h1.set_mode(0o644);
        h1.set_cksum();
        tar.append_data(&mut h1, "mini-calc/index.html", &html[..])
            .unwrap();

        let js = b"console.log('ready');";
        let mut h2 = tar::Header::new_gnu();
        h2.set_size(js.len() as u64);
        h2.set_mode(0o644);
        h2.set_cksum();
        tar.append_data(&mut h2, "mini-calc/app.js", &js[..])
            .unwrap();

        let gz = tar.into_inner().unwrap();
        fs::write(&web_tgz_path, gz.finish().unwrap()).unwrap();
    }

    let installed_tgz = parse_ok_data(&run_cli(&[
        "app",
        "install",
        web_tgz_path.to_str().unwrap(),
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(installed_tgz["packageKind"], "staticWebApp");
    assert_eq!(installed_tgz["sourceFormat"], "tar.gz");

    let listed = parse_ok_data(&run_cli(&[
        "app",
        "list",
        "--apps-dir",
        apps_dir.to_str().unwrap(),
    ]));
    assert_eq!(listed["count"], 2);
    assert!(
        listed["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["appId"] == codex_app_id)
    );
}


