//! Hermetic tests for Local VM/Container Sandbox management and capability-aware backend routing.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::security::approval::ApprovalLedger;

#[test]
fn local_sandbox_validation_shell_free_argv_gvisor_and_loopback_policy() {
    assert!(validate_sandbox_name("dev-vm_01").is_ok());
    for bad in ["", "UpperCase", "-dash", "bad;rm", "a b", "../escape"] {
        assert!(validate_sandbox_name(bad).is_err(), "expected invalid name: {bad}");
    }
    assert!(validate_sandbox_name(&"a".repeat(64)).is_err());

    let mut ok_env = BTreeMap::new();
    ok_env.insert("RUST_LOG".to_string(), "info".to_string());
    assert!(validate_sandbox_env(&ok_env).is_ok());

    for forbidden in [
        "HOME", "TMPDIR", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "FABUSHI_API_KEY", "ORCA_TOKEN",
    ] {
        let mut bad_env = BTreeMap::new();
        bad_env.insert(forbidden.to_string(), "val".to_string());
        assert!(
            matches!(validate_sandbox_env(&bad_env), Err(SandboxError::ForbiddenEnvKey { .. })),
            "expected forbidden env key `{forbidden}`"
        );
    }

    let lume_spec = LocalSandboxSpec {
        name: "macos-dev-1".to_string(),
        runtime: SandboxRuntimeKind::LumeMacOs,
        image: "latest".to_string(),
        cpu_cores: 4,
        memory_mb: 8192,
        disk_gb: 50,
        ports: vec![(2222, 22)],
        env: ok_env.clone(),
        use_gvisor_if_available: false,
        readiness_probes: vec![SandboxReadinessProbe::TcpPort {
            port: 2222,
            timeout_ms: 5000,
        }],
    };
    let (lume_bin, lume_args) =
        LocalSandboxManager::build_create_argv(&lume_spec, false).expect("lume argv");
    assert_eq!(lume_bin, "lume");
    assert_eq!(
        lume_args,
        vec![
            "create", "macos-dev-1", "--os", "macos", "--cpu", "4", "--memory", "8192MB",
            "--disk-size", "50GB", "--ipsw", "latest",
        ]
    );

    let docker_spec = LocalSandboxSpec {
        name: "cua-linux-1".to_string(),
        runtime: SandboxRuntimeKind::DockerContainer,
        image: "ghcr.io/fabushi/cua-linux:latest".to_string(),
        cpu_cores: 2,
        memory_mb: 4096,
        disk_gb: 20,
        ports: vec![(18080, 8080)],
        env: ok_env,
        use_gvisor_if_available: true,
        readiness_probes: vec![SandboxReadinessProbe::HttpGet {
            port: 18080,
            path: "/healthz".to_string(),
            expected_status: 200,
            timeout_ms: 5000,
        }],
    };
    let (docker_bin, with_gvisor) =
        LocalSandboxManager::build_create_argv(&docker_spec, true).expect("docker gvisor argv");
    assert_eq!(docker_bin, "docker");
    assert!(with_gvisor.contains(&"--runtime=runsc".to_string()));
    assert!(with_gvisor.contains(&"127.0.0.1:18080:8080".to_string()));
    assert!(with_gvisor.contains(&"--cap-drop=ALL".to_string()));
    assert_eq!(with_gvisor.last().map(String::as_str), Some("ghcr.io/fabushi/cua-linux:latest"));

    let (_, without_gvisor) =
        LocalSandboxManager::build_create_argv(&docker_spec, false).expect("docker no-gvisor argv");
    assert!(!without_gvisor.contains(&"--runtime=runsc".to_string()));

    assert!(validate_local_daemon_url("http://127.0.0.1:7777/vms").is_ok());
    assert!(validate_local_daemon_url("http://[::1]:7777/health").is_ok());
    assert!(validate_local_daemon_url("http://localhost:7777/vms").is_ok());
    for bad_url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5:7777/vms",
        "http://192.168.1.2:7777/vms",
        "https://example.com/vms",
        "http://0x7f000001:7777/vms",
        "http://2130706433:7777/vms",
        "http://user:pass@127.0.0.1:7777/vms",
        "file:///etc/passwd",
    ] {
        assert!(
            matches!(validate_local_daemon_url(bad_url), Err(SandboxError::NonLoopbackEndpoint { .. })),
            "non-loopback URL must be rejected: {bad_url}"
        );
    }

    assert!(SandboxReadinessProbe::build_loopback_http_url(8080, "//evil.com/x").is_err());
    assert!(SandboxReadinessProbe::build_loopback_http_url(8080, "/ok\r\nHost: evil").is_err());

    let lume_rows = LocalSandboxManager::parse_lume_list_json(
        r#"[{"name":"mac-1","status":"running","ipAddress":"192.168.64.2","sshPort":22}]"#,
        SandboxRuntimeKind::LumeMacOs,
    )
    .expect("parse lume");
    assert_eq!(lume_rows.len(), 1);
    assert_eq!(lume_rows[0].phase, LocalSandboxPhase::Running);

    let docker_rows = LocalSandboxManager::parse_container_list_json(
        "{\"ID\":\"abc123\",\"Names\":\"cua-box\",\"State\":\"running\"}\n{\"ID\":\"def456\",\"Names\":\"old-box\",\"State\":\"exited\"}\n",
        SandboxRuntimeKind::DockerContainer,
    )
    .expect("parse docker ndjson");
    assert_eq!(docker_rows.len(), 2);
    assert_eq!(docker_rows[0].phase, LocalSandboxPhase::Running);
    assert_eq!(docker_rows[1].phase, LocalSandboxPhase::Stopped);
}

#[tokio::test]
async fn local_sandbox_loopback_readiness_probes_verify_real_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    let port = listener.local_addr().expect("addr").port();

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 512];
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    stream.read(&mut buf),
                )
                .await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            }
        }
    });

    let probes = vec![
        SandboxReadinessProbe::TcpPort { port, timeout_ms: 2_000 },
        SandboxReadinessProbe::HttpGet {
            port,
            path: "/health".to_string(),
            expected_status: 200,
            timeout_ms: 2_000,
        },
    ];
    LocalSandboxManager::verify_readiness_probes(&probes)
        .await
        .expect("loopback readiness probes must pass");
    let _ = server.await;
}

#[test]
fn router_selects_optimal_backends_and_returns_exact_honest_refusals() {
    let ledger = Arc::new(ApprovalLedger::new());
    let gate = Arc::new(
        ComputerUsePolicyGate::new(ComputerUsePermissionMode::Standard, Arc::clone(&ledger))
            .expect("gate"),
    );

    let linux_caps = HostComputerCapabilities {
        os: HostOs::Linux,
        native_engine_available: true,
        native_a11y_supported: true,
        native_background_input_supported: false,
        native_window_capture_supported: true,
        sidecar_availability: SidecarAvailability::Unavailable {
            reason: "not installed".to_string(),
            install_hint: "install".to_string(),
        },
        sandbox_runtimes: HostSandboxRuntimes {
            lume: None,
            docker: Some(PathBuf::from("/usr/bin/docker")),
            podman: None,
            runsc: Some(PathBuf::from("/usr/bin/runsc")),
        },
        available_cloud_nodes: vec!["cloud-gpu-1".to_string()],
    };
    let linux_router = ComputerUseRouter::new(Arc::clone(&gate), linux_caps);

    let ro_decision = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "list_windows",
            json!({}),
            RouteTargetSpec::HostDesktop,
        ))
        .expect("ro route");
    assert_eq!(ro_decision.backend, ComputerExecutionBackend::NativeRemoteEngine);

    // Unsupported background delivery refuses honestly WITHOUT consuming single-use approval.
    ledger.grant_once("sess-1", "targeted_action", &json!({"action": "press"}));
    let mut bg_req = RouteRequest::new(
        "sess-1",
        "targeted_action",
        json!({"action": "press"}),
        RouteTargetSpec::HostWindow {
            app_id: Some("firefox".to_string()),
            requires_background_delivery: true,
        },
    );
    bg_req.delivery_mode = Some(ComputerDeliveryMode::Background);
    let bg_err = linux_router
        .plan_route(&bg_req)
        .expect_err("background unsupported on linux");
    assert_eq!(bg_err.code, RouteRefusalCode::UnsupportedBackgroundDelivery);
    assert_eq!(ledger.pending_single_use_count("sess-1"), 1);

    let lume_err = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "get_capabilities",
            json!({}),
            RouteTargetSpec::LocalSandbox {
                sandbox_name: "mac-box".to_string(),
                runtime: SandboxRuntimeKind::LumeMacOs,
            },
        ))
        .expect_err("macos vm unsupported on linux");
    assert_eq!(lume_err.code, RouteRefusalCode::UnsupportedPlatformRuntime);

    let docker_dec = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "get_capabilities",
            json!({}),
            RouteTargetSpec::LocalSandbox {
                sandbox_name: "linux-box".to_string(),
                runtime: SandboxRuntimeKind::DockerContainer,
            },
        ))
        .expect("docker route");
    assert_eq!(
        docker_dec.backend,
        ComputerExecutionBackend::LocalVmSandbox { sandbox_name: "linux-box".to_string() }
    );

    let cloud_ok = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "get_capabilities",
            json!({}),
            RouteTargetSpec::CloudNode { node_id: "cloud-gpu-1".to_string() },
        ))
        .expect("known cloud node");
    assert_eq!(
        cloud_ok.backend,
        ComputerExecutionBackend::CloudComputer { node_id: "cloud-gpu-1".to_string() }
    );
    let cloud_missing = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "get_capabilities",
            json!({}),
            RouteTargetSpec::CloudNode { node_id: "missing-node".to_string() },
        ))
        .expect_err("unknown cloud node");
    assert_eq!(cloud_missing.code, RouteRefusalCode::UnknownCloudNode);

    let browser_err = linux_router
        .plan_route(&RouteRequest::new(
            "sess-1",
            "browser_click",
            json!({}),
            RouteTargetSpec::HostDesktop,
        ))
        .expect_err("browser shadow blocked");
    assert_eq!(browser_err.code, RouteRefusalCode::BlockedBrowserShadow);

    let mut iso_req = RouteRequest::new(
        "sess-1",
        "get_capabilities",
        json!({}),
        RouteTargetSpec::HostDesktop,
    );
    iso_req.require_isolation = true;
    assert_eq!(
        linux_router.plan_route(&iso_req).expect_err("isolation required").code,
        RouteRefusalCode::IsolationRequired
    );

    let macos_caps = HostComputerCapabilities {
        os: HostOs::MacOs,
        native_engine_available: false,
        native_a11y_supported: false,
        native_background_input_supported: false,
        native_window_capture_supported: false,
        sidecar_availability: SidecarAvailability::Available {
            binary_path: PathBuf::from("/opt/homebrew/bin/cua-driver"),
            version: Some("0.5.0".to_string()),
        },
        sandbox_runtimes: HostSandboxRuntimes {
            lume: Some(PathBuf::from("/opt/homebrew/bin/lume")),
            docker: None,
            podman: None,
            runsc: None,
        },
        available_cloud_nodes: Vec::new(),
    };
    let macos_router = ComputerUseRouter::new(gate, macos_caps);
    let mac_bg = macos_router
        .plan_route(&bg_req)
        .expect("macos sidecar supports background delivery and consumes grant");
    assert_eq!(mac_bg.backend, ComputerExecutionBackend::CuaDriverSidecar);
    assert_eq!(ledger.pending_single_use_count("sess-1"), 0);
}
