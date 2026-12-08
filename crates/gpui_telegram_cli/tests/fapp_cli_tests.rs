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

                    // Cryptographically verify Ed25519 attestation via Layer-1 fabushi_harness!
                    let harness_att: fabushi_harness::apps::LocalAiReviewAttestation =
                        serde_json::from_value(
                            serde_json::to_value(&req.review_attestation).unwrap(),
                        )
                        .unwrap();
                    verify_review_attestation(&harness_att, &computed_sha, Some(1800))
                        .expect("CLI Ed25519 review attestation must verify cleanly");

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
    assert_eq!(tools.len(), 5);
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
