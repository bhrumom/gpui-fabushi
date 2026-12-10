//! End-to-end security, protocol, and canonical API tests for Fabushi Remote Control server.

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use ed25519_dalek::{Signer, SigningKey};
use futures::{SinkExt, StreamExt};
use gpui_telegram_core::types::UserId;
use gpui_telegram_proto::computer_contracts::{
    CloudAuthMethod, RegisterLocalComputerRequest, RemoteComputerCommandRequest, RemoteComputerOp,
    UpsertCloudComputerRequest,
};
use gpui_telegram_proto::remote_control_contracts::{
    RemoteAssistPermissionsDto, RemoteAssistRespondRequest, RemoteControlMode,
    RemoteControllerKind, RemoteSessionTelemetryDto,
};
use gpui_telegram_proto::tailnet_contracts::{
    DerpClientFrame, DerpServerFrame, TailnetRegisterRequest, TailnetRelayMode,
    canonical_derp_hello_message,
};
use gpui_telegram_server::auth::session_manager::hash_password;
use gpui_telegram_server::config::ServerConfig;
use gpui_telegram_server::db::ServerDatabase;
use gpui_telegram_server::db::computer_store::{
    DEFAULT_SANDBOX_NODE_ID, MAX_THUMBNAIL_DATA_URL_BYTES, resolve_computer_master_key_strict,
};
use gpui_telegram_server::db::schema::UserRecord;
use gpui_telegram_server::routes::remote_assist::RemoteSessionCreate;
use gpui_telegram_server::server::{AppState, build_router_with_state};
use gpui_telegram_webrtc::signaling::SignalingFrame;
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tower::ServiceExt;

struct TestHarness {
    _tmp: TempDir,
    state: Arc<AppState>,
    router: Router,
}

impl TestHarness {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let mut cfg = ServerConfig::default();
        cfg.database_url = ":memory:".to_string();
        cfg.media_storage_path = tmp.path().to_string_lossy().to_string();
        let db = Arc::new(ServerDatabase::open_in_memory().expect("in-memory db"));
        let state = Arc::new(AppState::with_db(cfg, db));
        let router = build_router_with_state(state.clone());
        Self {
            _tmp: tmp,
            state,
            router,
        }
    }

    fn seed_user(&self, user_id: u64, username: &str, device_id: &str) -> String {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let rec = UserRecord {
            user_id: UserId(user_id),
            username: Some(username.to_string()),
            phone: Some(format!("+1555999{user_id:04}")),
            first_name: username.to_string(),
            last_name: None,
            bio: None,
            password_hash: Some(hash_password("Pass1234!").expect("hash")),
            is_bot: false,
            is_verified: false,
            is_support: false,
            is_scam: false,
            is_fake: false,
            profile_photo_file_id: None,
            account_generation: 1,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let _ = self.state.db.create_user(&rec);
        let (_sess, token) = self.state.session_manager.create_session(
            UserId(user_id),
            device_id,
            chrono::Duration::days(7),
        );
        token
    }

    async fn req(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        extra_headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = bearer {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
        }
        for (k, v) in extra_headers {
            builder = builder.header(*k, *v);
        }
        let body_val = if let Some(b) = body {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        } else {
            Body::empty()
        };
        let resp = self
            .router
            .clone()
            .oneshot(builder.body(body_val).expect("request"))
            .await
            .expect("oneshot");
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 16 * 1024 * 1024)
            .await
            .expect("read body");
        let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, headers, val)
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[tokio::test]
async fn p0_cloud_sandbox_blocks_raw_host_shell_rce_and_keeps_contained_fs() {
    let h = TestHarness::new();
    let tok = h.seed_user(5001, "sandbox_tester", "dev-sb");

    // Raw host shell execution MUST fail-closed with 503 sandbox_isolation_unavailable
    let (st, _, val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&tok),
            &[("X-Device-Id", "dev-sb")],
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-sb".to_string()),
                caller_bot_id: None,
                caller_label: "Tester".to_string(),
                operation: RemoteComputerOp::ShellExec {
                    command: "id && uname -a".to_string(),
                    cwd: None,
                    timeout_ms: Some(3000),
                },
            })),
        )
        .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "body={val}");
    assert_eq!(val["error"], "sandbox_isolation_unavailable");
    assert_eq!(val["ok"], false);

    // TerminalOp("exec") in CloudSandbox MUST also fail-closed with 503
    let (st2, _, val2) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&tok),
            &[("X-Device-Id", "dev-sb")],
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-sb".to_string()),
                caller_bot_id: None,
                caller_label: "Tester".to_string(),
                operation: RemoteComputerOp::TerminalOp {
                    op: "exec".to_string(),
                    session_name: None,
                    shell: None,
                    input: None,
                    command: Some("whoami".to_string()),
                    cols: None,
                    rows: None,
                    timeout_ms: Some(3000),
                    new_name: None,
                },
            })),
        )
        .await;
    assert_eq!(st2, StatusCode::SERVICE_UNAVAILABLE, "body={val2}");
    assert_eq!(val2["error"], "sandbox_isolation_unavailable");

    // Strictly contained FS ops still work and block traversal
    let (wst, _, wval) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&tok),
            &[("X-Device-Id", "dev-sb")],
            Some(json!(RemoteComputerCommandRequest {
                node_id: DEFAULT_SANDBOX_NODE_ID.to_string(),
                caller_device_id: Some("dev-sb".to_string()),
                caller_bot_id: None,
                caller_label: "Tester".to_string(),
                operation: RemoteComputerOp::WriteFile {
                    path: "safe.txt".to_string(),
                    content: "contained-ok".to_string(),
                    create_dirs: true,
                },
            })),
        )
        .await;
    assert_eq!(wst, StatusCode::OK, "write failed: {wval}");
    assert_eq!(wval["ok"], true);
}

#[tokio::test]
async fn p0_cloud_ssh_blocks_ssrf_targets_and_reflects_verified_online_flag() {
    let h = TestHarness::new();
    let tok = h.seed_user(5002, "ssrf_tester", "dev-ssrf");

    for forbidden_host in ["127.0.0.1", "169.254.169.254", "10.0.0.5", "localhost"] {
        let (st, _, val) = h
            .req(
                Method::POST,
                "/api/v1/fabushi/remote/cloud",
                Some(&tok),
                &[],
                Some(json!(UpsertCloudComputerRequest {
                    node_id: None,
                    display_name: format!("Blocked {forbidden_host}"),
                    host: forbidden_host.to_string(),
                    port: 22,
                    username: "root".to_string(),
                    auth_method: CloudAuthMethod::SshPassword,
                    secret: Some("pass123".to_string()),
                    agent_endpoint_url: None,
                    workdir: None,
                    bind_bot_id: None,
                    verify_connection: false,
                })),
            )
            .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "host `{forbidden_host}` must be SSRF blocked: {val}"
        );
        assert_eq!(val["error"], "ssrf_blocked");
    }

    // An unverified cloud server (verify_connection: false) must report online == false!
    let (ust, _, uval) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/cloud",
            Some(&tok),
            &[],
            Some(json!(UpsertCloudComputerRequest {
                node_id: None,
                display_name: "Unverified Public Cloud".to_string(),
                host: "93.184.216.34".to_string(),
                port: 22,
                username: "root".to_string(),
                auth_method: CloudAuthMethod::SshPassword,
                secret: Some("pass123".to_string()),
                agent_endpoint_url: None,
                workdir: None,
                bind_bot_id: None,
                verify_connection: false,
            })),
        )
        .await;
    assert_eq!(ust, StatusCode::OK, "unverified public cloud upsert failed: {uval}");
    assert_eq!(
        uval["online"], false,
        "unverified cloud server must not fabricate online=true"
    );
}

#[test]
fn p0_master_key_persists_0600_and_fails_closed_on_unwritable_dir() {
    let dir = TempDir::new().expect("tmp");
    let key1 = resolve_computer_master_key_strict(Some(dir.path())).expect("first key");
    let key2 = resolve_computer_master_key_strict(Some(dir.path())).expect("reload key");
    assert_eq!(&*key1, &*key2);
    assert!(key1.len() >= 32);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(dir.path().join("computer_master.key")).expect("key file");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }

    // Passing a regular file as data_dir must fail-closed cleanly (never fallback to a hardcoded key)
    let blocker_file = dir.path().join("not_a_dir");
    std::fs::write(&blocker_file, b"file").expect("write blocker");
    let err = resolve_computer_master_key_strict(Some(&blocker_file));
    assert!(err.is_err(), "unwritable master key dir must fail closed");
}

#[tokio::test]
async fn p0_computer_lease_broker_is_tenant_and_device_isolated() {
    let h = TestHarness::new();
    let tok_a = h.seed_user(5010, "lease_alice", "dev-a");
    let tok_b = h.seed_user(5011, "lease_bob", "dev-b");

    // Alice acquires lease on desktop_local
    let (st_a, _, val_a) = h
        .req(
            Method::POST,
            "/api/v1/computer/lease/acquire",
            Some(&tok_a),
            &[],
            Some(json!({ "device_id": "desktop_local" })),
        )
        .await;
    assert_eq!(st_a, StatusCode::CREATED, "alice lease={val_a}");
    let gen_a = val_a["lease"]["generation"].as_u64().unwrap();

    // Bob can ALSO acquire his own tenant-isolated lease on desktop_local (no global conflict)
    let (st_b, _, val_b) = h
        .req(
            Method::POST,
            "/api/v1/computer/lease/acquire",
            Some(&tok_b),
            &[],
            Some(json!({ "device_id": "desktop_local" })),
        )
        .await;
    assert_eq!(st_b, StatusCode::CREATED, "bob lease={val_b}");
    let gen_b = val_b["lease"]["generation"].as_u64().unwrap();

    // Bob calls emergency_takeover -> MUST NOT preempt Alice's lease!
    let (tk_b, _, _) = h
        .req(
            Method::POST,
            "/api/v1/computer/lease/emergency_takeover",
            Some(&tok_b),
            &[],
            None,
        )
        .await;
    assert_eq!(tk_b, StatusCode::OK);

    // Alice's action execute with gen_a STILL succeeds!
    let (ex_a, _, ex_a_val) = h
        .req(
            Method::POST,
            "/api/v1/computer/action",
            Some(&tok_a),
            &[],
            Some(json!({ "device_id": "desktop_local", "generation": gen_a })),
        )
        .await;
    assert_eq!(ex_a, StatusCode::OK, "alice action must survive bob takeover: {ex_a_val}");

    // Bob's action execute after his own takeover is fenced (403)
    let (ex_b, _, _) = h
        .req(
            Method::POST,
            "/api/v1/computer/action",
            Some(&tok_b),
            &[],
            Some(json!({ "device_id": "desktop_local", "generation": gen_b })),
        )
        .await;
    assert_eq!(ex_b, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn p0_tailnet_key_pinning_timestamp_freshness_and_safe_multi_mac_dedup() {
    let h = TestHarness::new();
    let tok = h.seed_user(5020, "mesh_owner", "mac-alpha");
    let now_ms = chrono::Utc::now().timestamp_millis();

    let sk_a = SigningKey::from_bytes(&[11u8; 32]);
    let pk_a = hex_lower(&sk_a.verifying_key().to_bytes());
    let sk_b = SigningKey::from_bytes(&[22u8; 32]);
    let pk_b = hex_lower(&sk_b.verifying_key().to_bytes());

    let mut reg_a = TailnetRegisterRequest {
        device_id: "mac-alpha".to_string(),
        display_name: "Mac Studio".to_string(),
        lan_ip: "192.168.1.10".to_string(),
        os_name: "macOS".to_string(),
        resolution: "2560x1440".to_string(),
        machine_public_key: pk_a.clone(),
        node_public_key: hex_lower(&[33u8; 32]),
        disco_public_key: hex_lower(&[44u8; 32]),
        endpoints: vec![],
        timestamp_ms: now_ms,
        signature_hex: None,
    };
    let sig_a = sk_a.sign(reg_a.canonical_signing_message(5020).as_bytes());
    reg_a.signature_hex = Some(hex_lower(&sig_a.to_bytes()));

    let (st1, _, nm1) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(reg_a)),
        )
        .await;
    assert_eq!(st1, StatusCode::OK, "reg_a failed: {nm1}");
    let ip_a = nm1["self_peer"]["tailnet_ip"].as_str().unwrap().to_string();
    assert!(ip_a.starts_with("100."));

    // Register a SECOND Mac with same os_name="macOS" & different key -> MUST NOT wipe Mac Alpha!
    let mut reg_b = TailnetRegisterRequest {
        device_id: "mac-beta".to_string(),
        display_name: "MacBook Pro".to_string(),
        lan_ip: "192.168.1.11".to_string(),
        os_name: "macOS".to_string(),
        resolution: "3024x1964".to_string(),
        machine_public_key: pk_b.clone(),
        node_public_key: hex_lower(&[55u8; 32]),
        disco_public_key: hex_lower(&[66u8; 32]),
        endpoints: vec![],
        timestamp_ms: now_ms,
        signature_hex: None,
    };
    let sig_b = sk_b.sign(reg_b.canonical_signing_message(5020).as_bytes());
    reg_b.signature_hex = Some(hex_lower(&sig_b.to_bytes()));

    let (st2, _, nm2) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(reg_b)),
        )
        .await;
    assert_eq!(st2, StatusCode::OK, "reg_b failed: {nm2}");
    let ip_b = nm2["self_peer"]["tailnet_ip"].as_str().unwrap().to_string();
    assert_ne!(ip_a, ip_b, "two devices must get distinct Tailnet IPs");
    assert_eq!(
        nm2["peers"].as_array().unwrap().len(),
        1,
        "Mac Alpha must NOT be deleted by os_name dedup"
    );

    // Unsigned overwrite of pinned mac-alpha MUST be rejected (403 key_pinning_violation)
    let mut unsigned_overwrite = reg_a.clone();
    unsigned_overwrite.signature_hex = None;
    let (st3, _, v3) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(unsigned_overwrite)),
        )
        .await;
    assert_eq!(st3, StatusCode::FORBIDDEN, "v3={v3}");
    assert_eq!(v3["error"], "key_pinning_violation");

    // Conflicting machine_public_key for pinned mac-alpha MUST be rejected (403 key_pinning_mismatch)
    let mut swapped_key = reg_a.clone();
    swapped_key.machine_public_key = pk_b;
    let sig_swap = sk_b.sign(swapped_key.canonical_signing_message(5020).as_bytes());
    swapped_key.signature_hex = Some(hex_lower(&sig_swap.to_bytes()));
    let (st4, _, v4) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(swapped_key)),
        )
        .await;
    assert_eq!(st4, StatusCode::FORBIDDEN, "v4={v4}");
    assert_eq!(v4["error"], "key_pinning_mismatch");

    // Stale timestamp (>5 min) MUST be rejected (400 stale_timestamp)
    let mut stale = reg_a.clone();
    stale.timestamp_ms = now_ms - 10 * 60_000;
    let sig_stale = sk_a.sign(stale.canonical_signing_message(5020).as_bytes());
    stale.signature_hex = Some(hex_lower(&sig_stale.to_bytes()));
    let (st5, _, v5) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(stale)),
        )
        .await;
    assert_eq!(st5, StatusCode::BAD_REQUEST, "v5={v5}");
    assert_eq!(v5["error"], "stale_timestamp");
}

#[tokio::test]
async fn p0_command_approval_prevents_self_approval_and_claims_inflight_once() {
    let h = Arc::new(TestHarness::new());
    let tok_caller = h.seed_user(5030, "cmd_owner", "dev-caller");
    let tok_target = h.seed_user(5030, "cmd_owner", "dev-target");

    // Register target device (AskEveryTime default)
    let (rst, _, rval) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "dev-target".to_string(),
                display_name: "Target Mac".to_string(),
                ip_address: "10.0.0.9".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    assert_eq!(rst, StatusCode::OK, "reg={rval}");
    let node_id = rval["node_id"].as_str().unwrap().to_string();

    // Launch remote exec from dev-caller (blocks awaiting approval & completion)
    let h_bg = Arc::clone(&h);
    let tok_c = tok_caller.clone();
    let nid_bg = node_id.clone();
    let exec_task = tokio::spawn(async move {
        h_bg.req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&tok_c),
            &[("X-Device-Id", "dev-caller")],
            Some(json!(RemoteComputerCommandRequest {
                node_id: nid_bg,
                caller_device_id: Some("dev-caller".to_string()),
                caller_bot_id: None,
                caller_label: "Caller".to_string(),
                operation: RemoteComputerOp::ShellExec {
                    command: "echo ok".to_string(),
                    cwd: None,
                    timeout_ms: Some(5000),
                },
            })),
        )
        .await
    });

    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // Poll pending approvals on dev-target
    let (pst, _, pval) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/devices/poll",
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            None,
        )
        .await;
    assert_eq!(pst, StatusCode::OK);
    let pending_arr = pval.as_array().unwrap();
    assert_eq!(pending_arr.len(), 1);
    let cmd_id = pending_arr[0]["command_id"].as_str().unwrap().to_string();
    assert_eq!(pending_arr[0]["requires_user_approval"], true);
    assert_eq!(pending_arr[0]["approved"], false);

    // Self-approval attempt from dev-caller MUST be blocked with 403!
    let (self_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/approve"),
            Some(&tok_caller),
            &[("X-Device-Id", "dev-caller")],
            Some(json!({ "approved": true })),
        )
        .await;
    assert_eq!(self_st, StatusCode::FORBIDDEN);

    // Target device approves -> succeeds!
    let (app_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/approve"),
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!({ "approved": true })),
        )
        .await;
    assert_eq!(app_st, StatusCode::OK);

    // First poll returns approved command and claims it; immediate second poll returns empty!
    let (_, _, poll1) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/devices/poll",
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            None,
        )
        .await;
    assert_eq!(poll1.as_array().unwrap().len(), 1);
    assert_eq!(poll1[0]["approved"], true);

    let (_, _, poll2) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/devices/poll",
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            None,
        )
        .await;
    assert!(
        poll2.as_array().unwrap().is_empty(),
        "already-claimed approved command must not double-dispatch on overlapping poll"
    );

    // Wrong device trying to complete MUST fail with 403!
    let (bad_comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_caller),
            &[("X-Device-Id", "dev-caller")],
            Some(json!({
                "command_id": cmd_id,
                "node_id": node_id,
                "ok": true,
                "exit_code": 0,
                "stdout": "spoofed",
                "stderr": "",
                "entries": [],
                "executed_by": "dev-caller",
                "duration_ms": 1
            })),
        )
        .await;
    assert_eq!(bad_comp_st, StatusCode::FORBIDDEN);

    // Target device completes -> exec_task receives result & audit log records it!
    let (comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!({
                "command_id": cmd_id,
                "node_id": node_id,
                "ok": true,
                "exit_code": 0,
                "stdout": "real-ok",
                "stderr": "",
                "entries": [],
                "executed_by": "dev-target",
                "duration_ms": 12
            })),
        )
        .await;
    assert_eq!(comp_st, StatusCode::OK);

    let (exec_st, _, exec_val) = exec_task.await.expect("join exec");
    assert_eq!(exec_st, StatusCode::OK);
    assert_eq!(exec_val["stdout"], "real-ok");

    // Audit endpoint exposes the completed command
    let (aud_st, _, aud_val) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/audit",
            Some(&tok_target),
            &[],
            None,
        )
        .await;
    assert_eq!(aud_st, StatusCode::OK);
    assert!(aud_val["total"].as_u64().unwrap() >= 1);
}

#[tokio::test]
async fn p0_assist_anti_enumeration_single_use_consent_permissions_ttl_and_webrtc() {
    let h = TestHarness::new();
    let host_tok = h.seed_user(5040, "host_alice", "mac-host");
    let guest_tok = h.seed_user(5041, "guest_bob", "win-guest");

    // Register host local device
    let (_, _, reg_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&host_tok),
            &[("X-Device-Id", "mac-host")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "mac-host".to_string(),
                display_name: "Alice Mac".to_string(),
                ip_address: "10.0.1.5".to_string(),
                os_name: "macOS".to_string(),
                resolution: "2560x1600".to_string(),
            })),
        )
        .await;
    let host_node_id = reg_val["node_id"].as_str().unwrap().to_string();

    // Fetch assist info (permanent 9-digit ID + single-use temp code)
    let (ist, _, ival) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/assist/info",
            Some(&host_tok),
            &[("X-Device-Id", "mac-host")],
            None,
        )
        .await;
    assert_eq!(ist, StatusCode::OK);
    let assist_id = ival["assist_id"].as_str().unwrap().to_string();
    let temp_code = ival["current_code"].as_str().unwrap().to_string();

    // Nonexistent assist_id returns unified 401 invalid_assist_credentials (no ID enumeration)
    let (nf_st, _, nf_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/assist/start",
            Some(&guest_tok),
            &[],
            Some(json!({
                "assist_id": "999999999",
                "access_code": "Abcd1234",
                "mode": "desktop"
            })),
        )
        .await;
    assert_eq!(nf_st, StatusCode::UNAUTHORIZED);
    assert_eq!(nf_val["error"], "invalid_assist_credentials");

    // Valid temp code succeeds ONCE with requires_host_confirm == true
    let (s1_st, _, s1_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/assist/start",
            Some(&guest_tok),
            &[],
            Some(json!({
                "assist_id": assist_id,
                "access_code": temp_code,
                "requester_device_id": "win-guest",
                "requester_name": "Bob",
                "requester_platform": "windows",
                "mode": "desktop"
            })),
        )
        .await;
    assert_eq!(s1_st, StatusCode::OK, "s1={s1_val}");
    assert_eq!(s1_val["requires_host_confirm"], true);
    let sid = s1_val["session_id"].as_str().unwrap().to_string();
    let relay_tok = s1_val["temp_relay_token"].as_str().unwrap().to_string();

    // Replaying the SAME temporary code immediately MUST fail (single-use consumption!)
    let (replay_st, _, replay_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/assist/start",
            Some(&guest_tok),
            &[],
            Some(json!({
                "assist_id": assist_id,
                "access_code": temp_code,
                "mode": "desktop"
            })),
        )
        .await;
    assert_eq!(replay_st, StatusCode::UNAUTHORIZED);
    assert_eq!(replay_val["error"], "invalid_assist_credentials");

    // Before host consent: ICE servers, exec, and WebRTC signaling MUST be blocked (403 host_consent_pending)
    let (pre_ice_st, _, pre_ice_val) = h
        .req(
            Method::GET,
            &format!("/api/v1/fabushi/remote/ice-servers?session_id={sid}"),
            Some(&relay_tok),
            &[],
            None,
        )
        .await;
    assert_eq!(pre_ice_st, StatusCode::FORBIDDEN, "pre_ice={pre_ice_val}");
    assert_eq!(pre_ice_val["error"], "host_consent_pending");

    let (pre_exec_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&relay_tok),
            &[],
            Some(json!(RemoteComputerCommandRequest {
                node_id: host_node_id.clone(),
                caller_device_id: None,
                caller_bot_id: None,
                caller_label: "Bob".to_string(),
                operation: RemoteComputerOp::CaptureScreen,
            })),
        )
        .await;
    assert_eq!(pre_exec_st, StatusCode::FORBIDDEN);

    // Host approves with view_only=true!
    let (resp_st, _, resp_val) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/assist/sessions/{sid}/respond"),
            Some(&host_tok),
            &[],
            Some(json!(RemoteAssistRespondRequest {
                accept: true,
                permissions: Some(RemoteAssistPermissionsDto {
                    view_only: true,
                    allow_clipboard: false,
                    allow_file_transfer: false,
                    allow_audio: true,
                    allow_terminal: false,
                }),
            })),
        )
        .await;
    assert_eq!(resp_st, StatusCode::OK, "respond={resp_val}");
    assert_eq!(resp_val["session"]["consent_status"], "approved");

    // After approval: ICE servers succeed for guest!
    let (ice_st, _, ice_val) = h
        .req(
            Method::GET,
            &format!("/api/v1/fabushi/remote/ice-servers?session_id={sid}"),
            Some(&relay_tok),
            &[],
            None,
        )
        .await;
    assert_eq!(ice_st, StatusCode::OK, "ice={ice_val}");
    assert!(ice_val["ice_servers"].is_array());

    // View-only guest attempting MouseAction is blocked with 403!
    let (mo_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&relay_tok),
            &[],
            Some(json!(RemoteComputerCommandRequest {
                node_id: host_node_id.clone(),
                caller_device_id: None,
                caller_bot_id: None,
                caller_label: "Bob".to_string(),
                operation: RemoteComputerOp::MouseAction {
                    action: "click".to_string(),
                    x: Some(10),
                    y: Some(20),
                    dx: None,
                    dy: None,
                    button: Some("left".to_string()),
                    clicks: Some(1),
                    scroll_x: None,
                    scroll_y: None,
                    relative: false,
                },
            })),
        )
        .await;
    assert_eq!(mo_st, StatusCode::FORBIDDEN);

    // Guest attempting to impersonate host owner_user_id in WebRTC Invite is rejected (403)!
    let (imp_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "win-guest",
                "target_device_id": "mac-host",
                "session_id": sid,
                "frame": SignalingFrame::Invite {
                    call_id: "impersonate-call".to_string(),
                    from_user: UserId(5040),
                    to_user: UserId(5040),
                    is_video: true,
                }
            })),
        )
        .await;
    assert_eq!(imp_st, StatusCode::FORBIDDEN);

    // Guest reports live telemetry -> persisted and returned on GET /sessions!
    let (tel_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/sessions/{sid}/telemetry"),
            Some(&relay_tok),
            &[],
            Some(json!(RemoteSessionTelemetryDto {
                session_id: sid.clone(),
                rtt_ms: 14,
                fps: 58,
                bitrate_kbps: 4200,
                packet_loss_pct: 0.25,
                encode_ms: 4,
                decode_ms: 3,
                codec: "jpeg".to_string(),
                relay_mode: "direct_udp".to_string(),
                width: 1920,
                height: 1080,
                last_frame_age_ms: Some(16),
                target_idle: false,
            })),
        )
        .await;
    assert_eq!(tel_st, StatusCode::OK);

    let (_, _, sess_list) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/sessions",
            Some(&host_tok),
            &[],
            None,
        )
        .await;
    let found = sess_list["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == sid)
        .expect("session listed");
    assert_eq!(found["rtt_ms"], 14);
    assert_eq!(found["fps"], 58);
    assert_eq!(found["bitrate_kbps"], 4200);
    assert_eq!(found["codec"], "jpeg");

    // Relay token TTL enforcement: far future timestamp MUST reject token!
    let far_future = chrono::Utc::now().timestamp_millis() + 4 * 3_600_000;
    let expired_check = h
        .state
        .db
        .verify_assist_relay_token_at(&relay_tok, &sid, far_future)
        .expect("ttl check");
    assert!(expired_check.is_none(), "expired relay token must be rejected");
}

#[tokio::test]
async fn p0_derp_full_queue_drops_without_disconnect_and_offline_thumbnail_reaper_work() {
    let h = TestHarness::new();
    let tok = h.seed_user(5050, "derp_user", "dev-derp");

    let (_, _, reg) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&tok),
            &[("X-Device-Id", "dev-derp")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "dev-derp".to_string(),
                display_name: "DERP Mac".to_string(),
                ip_address: "10.0.2.2".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    let node_id = reg["node_id"].as_str().unwrap().to_string();

    // Register peer with capacity-1 channel and fill it so next send hits TrySendError::Full
    let (tx, _rx) = mpsc::channel(1);
    let conn_gen = h.state.tailnet.next_conn_generation();
    h.state.tailnet.register_session(
        conn_gen,
        5050,
        "dev-derp".to_string(),
        "node-key-derp".to_string(),
        tx,
    );
    assert!(h
        .state
        .tailnet
        .forward_packet_to_peer(5050, "dev-src", "src-k", "node-key-derp", "AA==".into()));
    // Second packet hits Full -> returns false, increments dropped_packets_total, AND stays connected!
    assert!(!h
        .state
        .tailnet
        .forward_packet_to_peer(5050, "dev-src", "src-k", "node-key-derp", "BB==".into()));
    assert!(h.state.tailnet.dropped_packets_total() >= 1);
    assert!(
        h.state.tailnet.is_device_derp_connected(5050, "dev-derp"),
        "TrySendError::Full MUST NOT unregister/disconnect peer!"
    );

    // Thumbnail > 256 KiB is rejected from storage; valid <= 256 KiB thumbnail is stored and served
    let huge = format!("data:image/png;base64,{}", "A".repeat(MAX_THUMBNAIL_DATA_URL_BYTES + 128));
    let small = "data:image/png;base64,iVBORw0KGgo=";
    let now_ms = chrono::Utc::now().timestamp_millis();
    h.state
        .db
        .touch_computer_node_heartbeat_and_frame(5050, &node_id, Some(small), now_ms)
        .expect("store small thumb");
    h.state
        .db
        .touch_computer_node_heartbeat_and_frame(5050, &node_id, Some(&huge), now_ms + 1)
        .expect("skip huge thumb");
    let (tst, _, tval) = h
        .req(
            Method::GET,
            &format!("/api/v1/fabushi/remote/devices/{node_id}/thumbnail"),
            Some(&tok),
            &[],
            None,
        )
        .await;
    assert_eq!(tst, StatusCode::OK);
    assert_eq!(tval["frame_data_url"], small);

    // Graceful offline endpoint immediately drops DERP presence and marks node offline
    let (ost, _, oval) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/devices/{node_id}/offline"),
            Some(&tok),
            &[],
            None,
        )
        .await;
    assert_eq!(ost, StatusCode::OK, "offline={oval}");
    assert_eq!(oval["online"], false);
    assert!(!h.state.tailnet.is_device_derp_connected(5050, "dev-derp"));

    // Idle session reaper cleans up stale sessions
    let _ = h.state.remote_sessions.register_or_touch(
        &h.state,
        RemoteSessionCreate {
            session_id: "sess_stale_gc".to_string(),
            owner_user_id: 5050,
            controller_user_id: None,
            controller_kind: RemoteControllerKind::OwnDevice,
            controller_name: "Stale Controller".to_string(),
            controller_platform: "desktop".to_string(),
            controller_id: "dev-old".to_string(),
            target_node_id: node_id.clone(),
            target_device_id: "dev-derp".to_string(),
            mode: RemoteControlMode::Desktop,
            active_tool: None,
            relay_mode: TailnetRelayMode::DirectUdp,
            family_id: None,
            temp_relay_token_hash: None,
            token_expires_at_ms: None,
            consent_status: Some("approved".to_string()),
            permissions: None,
        },
    );
    let future_ms = chrono::Utc::now().timestamp_millis() + 10 * 60_000;
    let reaped = h
        .state
        .remote_sessions
        .reap_idle_sessions(&h.state, 5 * 60_000, future_ms);
    assert!(reaped >= 1);
    assert!(h.state.remote_sessions.list_active(&h.state, 5050).is_empty());

    // SignalingHub blocks active call_id route hijacking and enforces generation-safe unregister
    let (tx1, _rx1) = mpsc::channel(8);
    let (tx2, _rx2) = mpsc::channel(8);
    let g1 = h
        .state
        .signaling_hub
        .register_device_client_gen(UserId(5050), "dev-1", tx1);
    let _g2 = h
        .state
        .signaling_hub
        .register_device_client_gen(UserId(5050), "dev-2", tx2);
    h.state
        .signaling_hub
        .dispatch_device_frame(
            UserId(5050),
            "dev-1",
            Some("dev-2"),
            SignalingFrame::Invite {
                call_id: "active-call-xyz".to_string(),
                from_user: UserId(5050),
                to_user: UserId(5050),
                is_video: true,
            },
        )
        .await
        .expect("initial invite");
    // Second invite attempting to hijack the active call_id MUST fail!
    let hijack = h
        .state
        .signaling_hub
        .dispatch_device_frame(
            UserId(5050),
            "dev-1",
            Some("dev-2"),
            SignalingFrame::Invite {
                call_id: "active-call-xyz".to_string(),
                from_user: UserId(5050),
                to_user: UserId(5050),
                is_video: true,
            },
        )
        .await;
    assert!(hijack.is_err(), "active call_id hijack must be rejected");
    // Generation-guarded unregister does not clobber a newer connection
    let (tx1_new, _rx1_new) = mpsc::channel(8);
    let _g1_new = h
        .state
        .signaling_hub
        .register_device_client_gen(UserId(5050), "dev-1", tx1_new);
    h.state
        .signaling_hub
        .unregister_device_client(UserId(5050), "dev-1", Some(g1));
    assert!(h.state.signaling_hub.is_device_registered(UserId(5050), "dev-1"));
}

#[tokio::test]
async fn p0_assist_per_ip_rate_limiter_blocks_enumeration_burst() {
    let h = TestHarness::new();
    let mut saw_429 = false;
    for i in 0..20 {
        let (st, _, val) = h
            .req(
                Method::POST,
                "/api/v1/fabushi/remote/assist/start",
                None,
                &[],
                Some(json!({
                    "assist_id": format!("{:09}", 100_000_000 + i),
                    "access_code": "Guess1234",
                    "mode": "desktop"
                })),
            )
            .await;
        if st == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(val["error"], "assist_rate_limited");
            saw_429 = true;
            break;
        }
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        assert_eq!(val["error"], "invalid_assist_credentials");
    }
    assert!(saw_429, "per-IP rate limiter must trip with 429 on burst");
}

#[tokio::test]
async fn p0_mcp_fail_closed_allowlist_assist_scope_banner_and_power_policy() {
    let h = TestHarness::new();
    let tok = h.seed_user(5060, "mcp_sec_user", "mac-allowed");
    let now_ms = chrono::Utc::now().timestamp_millis();

    let (_, _, reg_ok) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&tok),
            &[("X-Device-Id", "mac-allowed")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "mac-allowed".to_string(),
                display_name: "Allowed Mac".to_string(),
                ip_address: "10.0.3.1".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    let node_allowed = reg_ok["node_id"].as_str().unwrap().to_string();

    let (_, _, reg_forbid) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&tok),
            &[("X-Device-Id", "mac-secret")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "mac-secret".to_string(),
                display_name: "Secret Mac".to_string(),
                ip_address: "10.0.3.2".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    let _node_forbidden = reg_forbid["node_id"].as_str().unwrap().to_string();

    // Seed two OAuth tokens via real DB OAuth code exchange:
    // (1) empty allowed_node_ids (fail-closed!), (2) scoped to node_allowed
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use gpui_telegram_server::db::mcp_oauth_store::{
        McpCodeExchangeOutcome, McpOAuthClientRecord, McpOAuthCodeRecord, sha256_hex,
    };
    use sha2::{Digest, Sha256};

    let client_id = "mcp_sec_client";
    let redirect_uri = "http://127.0.0.1/cb";
    h.state
        .db
        .upsert_mcp_oauth_client(&McpOAuthClientRecord {
            client_id: client_id.to_string(),
            client_name: "Security Test AI".to_string(),
            redirect_uris: vec![redirect_uri.to_string()],
            token_endpoint_auth_method: "none".to_string(),
            client_secret_hash: None,
            is_cimd: false,
            created_at_ms: now_ms,
        })
        .expect("upsert mcp oauth client");

    let issue_token = |raw_code: &str, scopes: Vec<String>, allowed_node_ids: Vec<String>| -> String {
        let verifier = "sec-test-pkce-verifier-0123456789abcdefghijklmnopqrstuvwxyz";
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        h.state
            .db
            .create_mcp_oauth_code(&McpOAuthCodeRecord {
                code_hash: sha256_hex(raw_code),
                client_id: client_id.to_string(),
                user_id: 5060,
                redirect_uri: redirect_uri.to_string(),
                resource: String::new(),
                code_challenge: challenge,
                code_challenge_method: "S256".to_string(),
                scopes,
                allowed_node_ids,
                allowed_connector_ids: vec![],
                issued_family_id: None,
                expires_at_ms: now_ms + 300_000,
                consumed_at_ms: None,
            })
            .expect("create mcp oauth code");
        match h
            .state
            .db
            .exchange_mcp_oauth_code(raw_code, client_id, redirect_uri, verifier, None, now_ms)
            .expect("exchange mcp oauth code")
        {
            McpCodeExchangeOutcome::Issued(pair) => pair.access_token,
            other => panic!("expected Issued token pair, got {other:?}"),
        }
    };

    let raw_empty = issue_token(
        "code_empty_allowlist_sec_0001",
        vec![
            "devices:read".into(),
            "assist:manage".into(),
            "chats:read".into(),
        ],
        vec![],
    );

    // Empty allowed_node_ids MUST fail closed: list_devices returns 0 devices, assist_get_info returns 403!
    let (ld_st, _, ld_val) = h
        .req(
            Method::POST,
            "/mcp",
            Some(&raw_empty),
            &[],
            Some(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "list_devices", "arguments": {} }
            })),
        )
        .await;
    assert_eq!(ld_st, StatusCode::OK, "ld={ld_val}");
    assert!(
        ld_val["result"]["structuredContent"]["devices"]
            .as_array()
            .unwrap()
            .is_empty(),
        "empty allowed_node_ids MUST fail closed (0 devices)"
    );

    let (ag_st, _, _) = h
        .req(
            Method::POST,
            "/mcp",
            Some(&raw_empty),
            &[],
            Some(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "assist_get_info", "arguments": { "device_id": "mac-secret" } }
            })),
        )
        .await;
    assert_eq!(ag_st, StatusCode::FORBIDDEN);

    // Non-device tool (`list_dialogs`) MUST NOT register a remote-control session banner!
    let raw_scoped = issue_token(
        "code_scoped_allowlist_sec_0002",
        vec![
            "devices:read".into(),
            "assist:manage".into(),
            "power:control".into(),
            "chats:read".into(),
        ],
        vec![node_allowed.clone()],
    );
    let _ = h.state.remote_sessions.disconnect_all(&h.state, 5060, "reset");
    let (dlg_st, _, _) = h
        .req(
            Method::POST,
            "/mcp",
            Some(&raw_scoped),
            &[],
            Some(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "list_dialogs", "arguments": {} }
            })),
        )
        .await;
    assert_eq!(dlg_st, StatusCode::OK);
    assert!(
        h.state.remote_sessions.list_active(&h.state, 5060).is_empty(),
        "non-device MCP tool must not trigger remote-control session banner"
    );

    // Scoped token calling assist_get_info on disallowed device `mac-secret` MUST fail with 403!
    let (forbid_assist_st, _, _) = h
        .req(
            Method::POST,
            "/mcp",
            Some(&raw_scoped),
            &[],
            Some(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "assist_get_info", "arguments": { "device_id": "mac-secret" } }
            })),
        )
        .await;
    assert_eq!(forbid_assist_st, StatusCode::FORBIDDEN);

    // device_power_action with LLM `confirm: true` MUST STILL require host AskEveryTime approval!
    let h_arc = Arc::new(h);
    let h_bg = Arc::clone(&h_arc);
    let nid_p = node_allowed.clone();
    let tok_p = raw_scoped.clone();
    let power_task = tokio::spawn(async move {
        h_bg.req(
            Method::POST,
            "/mcp",
            Some(&tok_p),
            &[],
            Some(json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "device_power_action",
                    "arguments": { "node_id": nid_p, "action": "lock", "confirm": true }
                }
            })),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let pending = h_arc
        .state
        .computers
        .pending_approvals_for_device(5060, Some("mac-allowed"));
    assert_eq!(
        pending.len(),
        1,
        "device_power_action with confirm=true MUST still queue AskEveryTime host approval!"
    );
    assert!(pending[0].requires_user_approval);
    assert!(!pending[0].approved);
    let _ = h_arc
        .state
        .computers
        .approve_pending_command_by_device(5060, Some("mac-allowed"), &pending[0].command_id, false);
    let _ = power_task.await;
}

#[tokio::test]
async fn p0_derp_ws_pop_and_first_time_tailnet_register_require_ed25519_signature() {
    use tokio::net::TcpListener;
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::protocol::Message as TungsteniteMessage;

    let h = TestHarness::new();
    let tok = h.seed_user(5070, "derp_pop_user", "mac-pop");
    let now_ms = chrono::Utc::now().timestamp_millis();

    let sk = SigningKey::from_bytes(&[77u8; 32]);
    let pk_hex = hex_lower(&sk.verifying_key().to_bytes());
    let node_key = hex_lower(&[88u8; 32]);

    // 1. First-time tailnet_register with non-empty machine_public_key and signature_hex=None MUST fail (403)!
    let unsigned_first = TailnetRegisterRequest {
        device_id: "mac-pop".to_string(),
        display_name: "PoP Mac".to_string(),
        lan_ip: "192.168.1.50".to_string(),
        os_name: "macOS".to_string(),
        resolution: "2560x1440".to_string(),
        machine_public_key: pk_hex.clone(),
        node_public_key: node_key.clone(),
        disco_public_key: hex_lower(&[99u8; 32]),
        endpoints: vec![],
        timestamp_ms: now_ms,
        signature_hex: None,
    };
    let (st_unsigned, _, val_unsigned) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(unsigned_first)),
        )
        .await;
    assert_eq!(st_unsigned, StatusCode::FORBIDDEN, "unsigned={val_unsigned}");
    assert_eq!(val_unsigned["error"], "missing_registration_signature");

    // 2. Properly signed first-time tailnet_register succeeds and pins machine_public_key.
    let mut signed_first = unsigned_first;
    let sig = sk.sign(signed_first.canonical_signing_message(5070).as_bytes());
    signed_first.signature_hex = Some(hex_lower(&sig.to_bytes()));
    let (st_signed, _, val_signed) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/tailnet/register",
            Some(&tok),
            &[],
            Some(json!(signed_first)),
        )
        .await;
    assert_eq!(st_signed, StatusCode::OK, "signed={val_signed}");

    // 3. Real DERP WebSocket: unsigned Hello for a pinned device MUST be rejected with missing_hello_signature!
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let app = h.router.clone();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let ws_url = format!("ws://{addr}/api/v1/fabushi/remote/tailnet/derp?token={tok}");
    let (mut ws_legit, _) = connect_async(&ws_url).await.expect("ws connect");
    let challenge_nonce = match ws_legit.next().await.expect("challenge").expect("ok") {
        TungsteniteMessage::Text(txt) => match serde_json::from_str::<DerpServerFrame>(&txt).unwrap() {
            DerpServerFrame::Challenge { nonce_hex } => nonce_hex,
            other => panic!("expected Challenge frame, got {other:?}"),
        },
        other => panic!("expected text Challenge, got {other:?}"),
    };

    // Send unsigned Hello (signature_hex: None) -> MUST be rejected, device stays NOT connected!
    let unsigned_hello = DerpClientFrame::Hello {
        device_id: "mac-pop".to_string(),
        node_public_key: node_key.clone(),
        disco_public_key: String::new(),
        endpoints: vec![],
        signature_hex: None,
        challenge_nonce_hex: None,
        auth_token: None,
    };
    ws_legit
        .send(TungsteniteMessage::Text(
            serde_json::to_string(&unsigned_hello).unwrap().into(),
        ))
        .await
        .unwrap();
    match ws_legit.next().await.expect("err frame").expect("ok") {
        TungsteniteMessage::Text(txt) => match serde_json::from_str::<DerpServerFrame>(&txt).unwrap() {
            DerpServerFrame::Error { code, .. } => assert_eq!(code, "missing_hello_signature"),
            other => panic!("expected missing_hello_signature Error, got {other:?}"),
        },
        other => panic!("expected text error, got {other:?}"),
    }
    assert!(
        !h.state.tailnet.is_device_derp_connected(5070, "mac-pop"),
        "unsigned Hello MUST NOT register pinned device in DerpRegistry"
    );

    // Send properly signed Hello -> Welcome + registered!
    let msg = canonical_derp_hello_message("mac-pop", &node_key, &challenge_nonce);
    let hello_sig = hex_lower(&sk.sign(msg.as_bytes()).to_bytes());
    let signed_hello = DerpClientFrame::Hello {
        device_id: "mac-pop".to_string(),
        node_public_key: node_key.clone(),
        disco_public_key: String::new(),
        endpoints: vec![],
        signature_hex: Some(hello_sig),
        challenge_nonce_hex: Some(challenge_nonce),
        auth_token: None,
    };
    ws_legit
        .send(TungsteniteMessage::Text(
            serde_json::to_string(&signed_hello).unwrap().into(),
        ))
        .await
        .unwrap();
    match ws_legit.next().await.expect("welcome").expect("ok") {
        TungsteniteMessage::Text(txt) => match serde_json::from_str::<DerpServerFrame>(&txt).unwrap() {
            DerpServerFrame::Welcome { .. } => {}
            other => panic!("expected Welcome after valid PoP, got {other:?}"),
        },
        other => panic!("expected text welcome, got {other:?}"),
    }
    assert!(h.state.tailnet.is_device_derp_connected(5070, "mac-pop"));

    // Second attacker WS sending unsigned Hello MUST be rejected and MUST NOT evict the real host!
    let (mut ws_attacker, _) = connect_async(&ws_url).await.expect("attacker ws connect");
    let _ = ws_attacker.next().await; // consume Challenge
    ws_attacker
        .send(TungsteniteMessage::Text(
            serde_json::to_string(&unsigned_hello).unwrap().into(),
        ))
        .await
        .unwrap();
    match ws_attacker.next().await.expect("attacker err").expect("ok") {
        TungsteniteMessage::Text(txt) => match serde_json::from_str::<DerpServerFrame>(&txt).unwrap() {
            DerpServerFrame::Error { code, .. } => assert_eq!(code, "missing_hello_signature"),
            other => panic!("expected missing_hello_signature for attacker, got {other:?}"),
        },
        other => panic!("expected text err, got {other:?}"),
    }
    drop(ws_attacker);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        h.state.tailnet.is_device_derp_connected(5070, "mac-pop"),
        "legitimate pinned host must stay connected after rejected unsigned hijack attempt"
    );

    srv.abort();
}

#[tokio::test]
async fn p0_command_complete_fails_closed_without_device_id_and_session_device_beats_spoofed_header() {
    let h = Arc::new(TestHarness::new());
    let tok_target = h.seed_user(5080, "comp_owner", "dev-target");

    // Issue a persistent mobile session bound to "mobile-iphone" (unregistered computer device).
    let (_mobile_rec, tok_mobile) = h
        .state
        .session_store
        .issue_session(5080, "mobile-iphone", "ios", "2.7.1", 1, 3600)
        .expect("issue persistent mobile session");

    let (rst, _, rval) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "dev-target".to_string(),
                display_name: "Target Desktop".to_string(),
                ip_address: "10.0.4.1".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    assert_eq!(rst, StatusCode::OK, "reg={rval}");
    let node_id = rval["node_id"].as_str().unwrap().to_string();

    // Mobile session spoofing X-Device-Id: dev-target MUST NOT claim is_same_device_owner;
    // command MUST queue for host AskEveryTime approval instead of bypassing approval!
    let h_bg = Arc::clone(&h);
    let tok_m = tok_mobile.clone();
    let nid_bg = node_id.clone();
    let exec_task = tokio::spawn(async move {
        h_bg.req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/exec",
            Some(&tok_m),
            &[("X-Device-Id", "dev-target")],
            Some(json!(RemoteComputerCommandRequest {
                node_id: nid_bg,
                caller_device_id: Some("dev-target".to_string()),
                caller_bot_id: None,
                caller_label: "Spoofed Mobile".to_string(),
                operation: RemoteComputerOp::ShellExec {
                    command: "echo spoof".to_string(),
                    cwd: None,
                    timeout_ms: Some(5000),
                },
            })),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let pending = h
        .state
        .computers
        .pending_approvals_for_device(5080, Some("dev-target"));
    assert_eq!(
        pending.len(),
        1,
        "unregistered mobile session spoofing X-Device-Id must still require host approval"
    );
    let cmd_id = pending[0].command_id.clone();
    assert!(pending[0].requires_user_approval);
    assert!(!pending[0].approved);

    // Mobile session spoofing X-Device-Id: dev-target CANNOT approve (session device_id wins -> 403)!
    let (spoof_app_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/approve"),
            Some(&tok_mobile),
            &[("X-Device-Id", "dev-target")],
            Some(json!({ "approved": true })),
        )
        .await;
    assert_eq!(spoof_app_st, StatusCode::FORBIDDEN);

    let fake_result = json!({
        "command_id": cmd_id,
        "node_id": node_id,
        "ok": true,
        "exit_code": 0,
        "stdout": "spoofed",
        "stderr": "",
        "entries": [],
        "executed_by": "attacker",
        "duration_ms": 1
    });

    // Completing BEFORE approval fails closed with 403 even with target X-Device-Id!
    let (unapproved_comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(fake_result.clone()),
        )
        .await;
    assert_eq!(unapproved_comp_st, StatusCode::FORBIDDEN);

    // Target approves cleanly.
    let (app_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/approve"),
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!({ "approved": true })),
        )
        .await;
    assert_eq!(app_st, StatusCode::OK);

    // Completing WITHOUT X-Device-Id MUST fail closed with 403!
    let (no_hdr_comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_target),
            &[],
            Some(fake_result.clone()),
        )
        .await;
    assert_eq!(
        no_hdr_comp_st,
        StatusCode::FORBIDDEN,
        "omitting X-Device-Id on /complete must fail closed"
    );

    // Mobile session spoofing X-Device-Id: dev-target on /complete MUST fail with 403!
    let (spoof_comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_mobile),
            &[("X-Device-Id", "dev-target")],
            Some(fake_result),
        )
        .await;
    assert_eq!(spoof_comp_st, StatusCode::FORBIDDEN);

    // Target device with matching X-Device-Id completes cleanly!
    let (ok_comp_st, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/commands/{cmd_id}/complete"),
            Some(&tok_target),
            &[("X-Device-Id", "dev-target")],
            Some(json!({
                "command_id": cmd_id,
                "node_id": node_id,
                "ok": true,
                "exit_code": 0,
                "stdout": "legit-ok",
                "stderr": "",
                "entries": [],
                "executed_by": "dev-target",
                "duration_ms": 5
            })),
        )
        .await;
    assert_eq!(ok_comp_st, StatusCode::OK);
    let (exec_st, _, exec_val) = exec_task.await.expect("join exec");
    assert_eq!(exec_st, StatusCode::OK);
    assert_eq!(exec_val["stdout"], "legit-ok");
}

#[tokio::test]
async fn p0_assist_start_never_binds_other_node_or_cloud_and_fbrelay_webrtc_enforces_all_frames() {
    let h = TestHarness::new();
    let host_tok = h.seed_user(5090, "assist_iso_host", "mac-other");
    let guest_tok = h.seed_user(5091, "assist_iso_guest", "win-guest");

    // Register an unrelated LocalDevice (`mac-other`) and a CloudServer for host.
    let (_, _, other_reg) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/devices/register",
            Some(&host_tok),
            &[("X-Device-Id", "mac-other")],
            Some(json!(RegisterLocalComputerRequest {
                device_id: "mac-other".to_string(),
                display_name: "Unrelated Mac".to_string(),
                ip_address: "10.0.5.1".to_string(),
                os_name: "macOS".to_string(),
                resolution: "1920x1080".to_string(),
            })),
        )
        .await;
    let other_node_id = other_reg["node_id"].as_str().unwrap().to_string();

    // Request assist info for a DIFFERENT, unregistered device `mac-unreg`.
    let (ist, _, ival) = h
        .req(
            Method::GET,
            "/api/v1/fabushi/remote/assist/info",
            Some(&host_tok),
            &[("X-Device-Id", "mac-unreg")],
            None,
        )
        .await;
    assert_eq!(ist, StatusCode::OK);
    let assist_id = ival["assist_id"].as_str().unwrap().to_string();
    let temp_code = ival["current_code"].as_str().unwrap().to_string();

    let (sst, _, sval) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/assist/start",
            Some(&guest_tok),
            &[],
            Some(json!({
                "assist_id": assist_id,
                "access_code": temp_code,
                "requester_device_id": "win-guest",
                "requester_name": "Guest",
                "requester_platform": "windows",
                "mode": "desktop"
            })),
        )
        .await;
    assert_eq!(sst, StatusCode::OK, "sval={sval}");
    assert_eq!(
        sval["target_node_id"].as_str().unwrap(),
        "local:5090:mac-unreg",
        "assist_start MUST synthesize local:{{uid}}:{{dev}} and NEVER bind to mac-other or CloudServer!"
    );
    assert_ne!(sval["target_node_id"].as_str().unwrap(), other_node_id);

    let sid = sval["session_id"].as_str().unwrap().to_string();
    let relay_tok = sval["temp_relay_token"].as_str().unwrap().to_string();

    // Approve assist session.
    let (ast, _, _) = h
        .req(
            Method::POST,
            &format!("/api/v1/fabushi/remote/assist/sessions/{sid}/respond"),
            Some(&host_tok),
            &[],
            Some(json!(RemoteAssistRespondRequest {
                accept: true,
                permissions: None,
            })),
        )
        .await;
    assert_eq!(ast, StatusCode::OK);

    // Register signaling channels for host target (`mac-unreg`), unrelated (`mac-other`), and guest (`win-guest`).
    let (tx_target, mut rx_target) = mpsc::channel(16);
    let (tx_other, _rx_other) = mpsc::channel(16);
    let (tx_guest, _rx_guest) = mpsc::channel(16);
    h.state
        .signaling_hub
        .register_device_client(UserId(5090), "mac-unreg", tx_target);
    h.state
        .signaling_hub
        .register_device_client(UserId(5090), "mac-other", tx_other);
    h.state
        .signaling_hub
        .register_device_client(UserId(5091), "win-guest", tx_guest);

    // Establish an unrelated active call between win-guest and mac-other directly on signaling_hub.
    h.state
        .signaling_hub
        .dispatch_device_frame(
            UserId(5091),
            "win-guest",
            Some("mac-other"),
            SignalingFrame::Invite {
                call_id: "unrelated-call-other".to_string(),
                from_user: UserId(5091),
                to_user: UserId(5090),
                is_video: true,
            },
        )
        .await
        .expect("seed unrelated call");

    // Legitimate Invite via fbrelay_* to authorized target `mac-unreg` succeeds.
    let (inv_st, _, inv_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "win-guest",
                "target_device_id": "mac-unreg",
                "session_id": sid,
                "frame": SignalingFrame::Invite {
                    call_id: "assist-call-legit".to_string(),
                    from_user: UserId(5091),
                    to_user: UserId(5090),
                    is_video: true,
                }
            })),
        )
        .await;
    assert_eq!(inv_st, StatusCode::OK, "inv={inv_val}");
    assert!(matches!(
        rx_target.recv().await,
        Some(SignalingFrame::Invite { .. })
    ));

    // Non-Invite Offer with mismatched target_device_id MUST be rejected (403)!
    let (bad_target_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "win-guest",
                "target_device_id": "mac-other",
                "session_id": sid,
                "frame": SignalingFrame::Offer {
                    call_id: "assist-call-legit".to_string(),
                    sdp: "v=0".to_string(),
                }
            })),
        )
        .await;
    assert_eq!(bad_target_st, StatusCode::FORBIDDEN);

    // Non-Invite Offer with spoofed sender_device_id MUST be rejected (403)!
    let (bad_sender_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "spoofed-dev",
                "target_device_id": "mac-unreg",
                "session_id": sid,
                "frame": SignalingFrame::Offer {
                    call_id: "assist-call-legit".to_string(),
                    sdp: "v=0".to_string(),
                }
            })),
        )
        .await;
    assert_eq!(bad_sender_st, StatusCode::FORBIDDEN);

    // Non-Invite Offer smuggling call_id of unrelated call (`mac-other`) MUST be rejected (403)!
    let (smuggle_st, _, _) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "win-guest",
                "target_device_id": "mac-unreg",
                "session_id": sid,
                "frame": SignalingFrame::Offer {
                    call_id: "unrelated-call-other".to_string(),
                    sdp: "v=0".to_string(),
                }
            })),
        )
        .await;
    assert_eq!(smuggle_st, StatusCode::FORBIDDEN);

    // Legitimate Offer on the authorized assist call succeeds!
    let (ok_offer_st, _, ok_offer_val) = h
        .req(
            Method::POST,
            "/api/v1/fabushi/remote/webrtc/signal",
            Some(&relay_tok),
            &[],
            Some(json!({
                "sender_device_id": "win-guest",
                "target_device_id": "mac-unreg",
                "session_id": sid,
                "frame": SignalingFrame::Offer {
                    call_id: "assist-call-legit".to_string(),
                    sdp: "v=0\r\nm=video".to_string(),
                }
            })),
        )
        .await;
    assert_eq!(ok_offer_st, StatusCode::OK, "ok_offer={ok_offer_val}");
    assert!(matches!(
        rx_target.recv().await,
        Some(SignalingFrame::Offer { .. })
    ));
}

#[tokio::test]
async fn p1_assist_id_anti_enumeration_oracle_locks_at_attempt_5_for_nonexistent_id() {
    let h = TestHarness::new();
    // 5 failed attempts on a nonexistent assist_id must produce the exact same 401/401/401/401/429
    // sequence as a valid assist_id (eliminating the attempt-#5 429-vs-401 enumeration oracle).
    for attempt in 1..=5 {
        let (st, _, val) = h
            .req(
                Method::POST,
                "/api/v1/fabushi/remote/assist/start",
                None,
                &[],
                Some(json!({
                    "assist_id": "888777666",
                    "access_code": "Wrong1234",
                    "mode": "desktop"
                })),
            )
            .await;
        if attempt < 5 {
            assert_eq!(st, StatusCode::UNAUTHORIZED, "attempt {attempt}: {val}");
            assert_eq!(val["error"], "invalid_assist_credentials");
        } else {
            assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "attempt 5: {val}");
            assert_eq!(val["error"], "assist_rate_limited");
        }
    }
}


