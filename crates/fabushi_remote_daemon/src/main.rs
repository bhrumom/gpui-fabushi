//! Entrypoint for `fabushi-remote-daemon` (supporting both host Local IPC mode and
//! `--guest-mode` / `fabushi-guestd` HTTP + ticketed WebSocket `/media` mode).

#![forbid(unsafe_code)]

use fabushi_remote_daemon::cli::{DaemonEnvInputs, parse_daemon_cli_args_with_env};
use fabushi_remote_daemon::guest_http::GuestDaemonServer;
use fabushi_remote_daemon::ipc_daemon::{
    DaemonServices, STANDBY_REBIND_INTERVAL, bind_ipc_server_with_standby,
    default_guest_workspace_dir, default_transfer_state_dir, log_daemon_event,
    wait_for_shutdown_signal,
};
use fabushi_remote_engine::ipc::{LocalIpcClient, LocalIpcHandler, default_ipc_endpoint};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("fabushi-remote-daemon {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let env_inputs = DaemonEnvInputs::from_process_env();
    let cli = match parse_daemon_cli_args_with_env(&args, &env_inputs) {
        Ok(cfg) => cfg,
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
    };
    let mode = cli.mode;
    let endpoint = cli.socket_override.unwrap_or_else(default_ipc_endpoint);

    if cli.status_only {
        let client = LocalIpcClient::new(endpoint);
        match client.call("status", serde_json::json!({})).await {
            Ok(resp) => {
                println!("{}", serde_json::to_string_pretty(&resp)?);
                return Ok(());
            }
            Err(err) => {
                eprintln!("daemon offline: {err}");
                std::process::exit(1);
            }
        }
    }

    let daemon_services = Arc::new(
        DaemonServices::new(mode, default_transfer_state_dir())?
            .with_embedded_context(cli.embedded, cli.host_bundle_id.clone()),
    );

    let guest_server = if let Some(listen_addr) = cli.listen_addr {
        let workspace_dir = cli
            .workspace_dir
            .clone()
            .unwrap_or_else(default_guest_workspace_dir);
        let server = match GuestDaemonServer::bind(
            listen_addr,
            cli.guest_token.as_deref(),
            Arc::clone(&daemon_services),
            workspace_dir.clone(),
        )
        .await
        {
            Ok(srv) => srv,
            Err(err) => {
                eprintln!("error: {err}");
                std::process::exit(2);
            }
        };
        log_daemon_event(
            "info",
            "guestd_started",
            serde_json::json!({
                "listen_addr": server.local_addr().to_string(),
                "auth_required": cli.guest_token.is_some() || !server.local_addr().ip().is_loopback(),
                "workspace_dir": workspace_dir.display().to_string(),
                "version": env!("CARGO_PKG_VERSION"),
            }),
        );
        Some(server)
    } else {
        None
    };

    let ipc_server = if !cli.disable_local_ipc {
        let handler: Arc<dyn LocalIpcHandler> = daemon_services;
        match bind_ipc_server_with_standby(
            endpoint.clone(),
            handler,
            mode,
            STANDBY_REBIND_INTERVAL,
            wait_for_shutdown_signal(),
        )
        .await?
        {
            Some(server) => {
                log_daemon_event(
                    "info",
                    "daemon_started",
                    serde_json::json!({
                        "endpoint": endpoint.display().to_string(),
                        "mode": format!("{mode:?}"),
                        "embedded": cli.embedded,
                        "host_bundle_id": cli.host_bundle_id,
                        "version": env!("CARGO_PKG_VERSION"),
                    }),
                );
                Some(server)
            }
            None => {
                log_daemon_event("info", "daemon_stopped_in_standby", serde_json::json!({}));
                if let Some(gs) = guest_server {
                    gs.shutdown();
                    gs.wait_stopped().await;
                }
                return Ok(());
            }
        }
    } else {
        None
    };

    wait_for_shutdown_signal().await;

    if let Some(gs) = guest_server {
        gs.shutdown();
        gs.wait_stopped().await;
    }
    if let Some(server) = ipc_server {
        server.shutdown();
        server.wait_stopped().await;
    }
    log_daemon_event("info", "daemon_stopped", serde_json::json!({}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use fabushi_remote_daemon::cli::{DaemonRunMode, parse_daemon_cli_args};
    use fabushi_remote_daemon::ipc_daemon::{
        DaemonServices, bind_ipc_server_with_standby, default_transfer_state_dir,
    };
    use fabushi_remote_engine::audio::{AudioBackend, AudioPipeline};
    use fabushi_remote_engine::control_lease::RemoteControlHub;
    use fabushi_remote_engine::ipc::{LocalIpcClient, LocalIpcHandler, LocalIpcServer};
    use fabushi_remote_engine::{EngineResult, RemoteEngineError};
    use gpui_telegram_proto::remote_control_contracts::{
        LocalIpcEnvelope, RemoteControlMode, RemoteControllerKind, RemoteSessionDto,
    };
    use gpui_telegram_proto::tailnet_contracts::TailnetRelayMode;
    use std::sync::Arc;
    use std::time::Duration;

    struct FailingAudioBackend;
    impl AudioBackend for FailingAudioBackend {
        fn set_mic_passthrough(&self, enabled: bool) -> EngineResult<()> {
            Err(RemoteEngineError::PermissionDenied(format!(
                "OS microphone capture permission denied while setting passthrough={enabled}"
            )))
        }
    }

    fn sample_session(id: &str) -> RemoteSessionDto {
        RemoteSessionDto {
            session_id: id.into(),
            controller_kind: RemoteControllerKind::OwnDevice,
            controller_name: "Alice MacBook".into(),
            controller_platform: "macos".into(),
            controller_id: "dev-alice".into(),
            target_node_id: "local:1".into(),
            target_device_id: "host-1".into(),
            mode: RemoteControlMode::Desktop,
            started_at_ms: 0,
            last_activity_ms: 0,
            active_tool: None,
            relay_mode: TailnetRelayMode::DirectUdp,
            rtt_ms: Some(3),
            fps: Some(60),
            ..Default::default()
        }
    }

    #[test]
    fn default_transfer_state_dir_is_persistent_under_fabushi_home() {
        let dir = default_transfer_state_dir();
        let display = dir.to_string_lossy();
        assert!(
            !display.contains(&format!("fabushi-transfers-{}", std::process::id())),
            "transfer state dir must not be ephemeral per-PID temp path: {display}"
        );
        assert!(
            dir.ends_with("transfers") || display.contains(".fabushi"),
            "expected persistent transfers dir under ~/.fabushi/transfers, got: {display}"
        );
    }

    #[tokio::test]
    async fn daemon_ipc_roundtrip_and_terminal_lifecycle() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("daemon.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Agent, state_dir, hub)
                .expect("services"),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind daemon ipc");
        let client = LocalIpcClient::new(sock);

        let st: LocalIpcEnvelope<serde_json::Value> = client
            .call_typed("status", serde_json::json!({}))
            .await
            .expect("status");
        assert!(st.success);
        assert_eq!(st.data.as_ref().unwrap()["mode"], "agent");

        let created = client
            .call("lterm.new", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.new");
        assert!(created.success);

        let has = client
            .call("lterm.has", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.has");
        assert_eq!(has.data.as_ref().unwrap()["exists"], true);

        let exec_res = client
            .call(
                "lterm.exec",
                serde_json::json!({ "name": "dterm", "command": "echo daemon_ok", "timeout_ms": 5000 }),
            )
            .await
            .expect("lterm.exec");
        assert!(exec_res.success);
        assert_eq!(exec_res.data.as_ref().unwrap()["exit_code"], 0);
        assert!(exec_res.data.as_ref().unwrap()["output"]
            .as_str()
            .unwrap_or("")
            .contains("daemon_ok"));

        let killed = client
            .call("lterm.kill", serde_json::json!({ "name": "dterm" }))
            .await
            .expect("lterm.kill");
        assert_eq!(killed.data.as_ref().unwrap()["killed"], true);

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_enforces_kill_switch_preemption_across_all_privileged_methods() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("preempt.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Daemon, state_dir, Arc::clone(&hub))
                .expect("services"),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        let mouse_payload = serde_json::json!({
            "action": "click",
            "x": 100,
            "y": 100,
            "relative": false,
        });
        let keyboard_payload = serde_json::json!({
            "action": "type",
            "text": "hello",
            "modifiers": [],
        });

        for (method, params) in [
            ("input.mouse", mouse_payload.clone()),
            ("input.keyboard", keyboard_payload.clone()),
            ("power.action", serde_json::json!({ "kind": "lock" })),
            (
                "ax.action",
                serde_json::json!({ "element_id": "headless-root", "action": "focus" }),
            ),
            ("display.privacy", serde_json::json!({ "enabled": true })),
        ] {
            let resp = client.call(method, params).await.expect("ipc call");
            assert!(!resp.success, "{method} must fail without active lease");
            assert_eq!(
                resp.error.as_ref().map(|e| e.code.as_str()),
                Some("preempted"),
                "{method} must return preempted code"
            );
        }

        let acquired = client
            .call(
                "sessions.acquire_lease",
                serde_json::to_value(sample_session("sess-human-1")).unwrap(),
            )
            .await
            .expect("acquire lease");
        assert!(acquired.success, "acquire_lease failed: {:?}", acquired.error);
        let lease_epoch = acquired.data.as_ref().unwrap()["override_epoch"]
            .as_u64()
            .unwrap();

        let ok_mouse = client
            .call("input.mouse", mouse_payload.clone())
            .await
            .expect("mouse");
        assert!(ok_mouse.success, "mouse should succeed under active lease");
        let ok_priv = client
            .call("display.privacy", serde_json::json!({ "enabled": true }))
            .await
            .expect("privacy");
        assert!(ok_priv.success);
        assert_eq!(ok_priv.data.as_ref().unwrap()["privacy_screen"], true);

        let stale = client
            .call(
                "display.privacy",
                serde_json::json!({ "enabled": false, "override_epoch": lease_epoch + 99 }),
            )
            .await
            .expect("stale epoch");
        assert!(!stale.success);
        assert_eq!(stale.error.as_ref().unwrap().code, "preempted");

        hub.bump_user_override();
        let blocked_after_override = client
            .call("input.keyboard", keyboard_payload.clone())
            .await
            .expect("keyboard after override");
        assert!(!blocked_after_override.success);
        assert_eq!(
            blocked_after_override.error.as_ref().unwrap().code,
            "preempted"
        );

        let rereg = client
            .call(
                "sessions.register",
                serde_json::to_value(sample_session("sess-human-2")).unwrap(),
            )
            .await
            .expect("re-register");
        assert!(rereg.success);

        let kill_resp = client
            .call("sessions.disconnect_all", serde_json::json!({}))
            .await
            .expect("disconnect_all");
        assert!(kill_resp.success);
        assert_eq!(kill_resp.data.as_ref().unwrap()["disconnected"], 2);

        for (method, params) in [
            ("input.mouse", mouse_payload),
            ("input.keyboard", keyboard_payload),
            ("power.action", serde_json::json!({ "kind": "lock" })),
            (
                "ax.action",
                serde_json::json!({ "element_id": "headless-root", "action": "focus" }),
            ),
            ("display.privacy", serde_json::json!({ "enabled": false })),
            ("audio.mic_passthrough", serde_json::json!({ "enabled": true })),
        ] {
            let resp = client.call(method, params).await.expect("post-kill call");
            assert!(
                !resp.success,
                "{method} MUST remain blocked after sessions.disconnect_all"
            );
            assert_eq!(resp.error.as_ref().unwrap().code, "preempted");
        }

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_fails_closed_on_typo_booleans_overflowing_u32_and_mic_errors() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("strict.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let mut svc =
            DaemonServices::with_control_hub(DaemonRunMode::Daemon, state_dir, Arc::clone(&hub))
                .expect("services");
        svc.audio = Arc::new(AudioPipeline::with_backend(Arc::new(FailingAudioBackend)));
        let services = Arc::new(svc);
        let handler: Arc<dyn LocalIpcHandler> = services.clone();
        let server = LocalIpcServer::bind(sock.clone(), handler)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        let reg = client
            .call(
                "sessions.register",
                serde_json::to_value(sample_session("sess-strict-1")).unwrap(),
            )
            .await
            .expect("register");
        assert!(reg.success);

        let on_resp = client
            .call("display.privacy", serde_json::json!({ "enabled": true }))
            .await
            .expect("privacy on");
        assert!(on_resp.success);
        assert!(services.display_privacy.is_privacy_screen_enabled());

        for bad_payload in [
            serde_json::json!({ "enable": true }),
            serde_json::json!({ "enabled": "true" }),
            serde_json::json!({ "enabled": 1 }),
            serde_json::json!({}),
        ] {
            let resp = client
                .call("display.privacy", bad_payload)
                .await
                .expect("bad privacy call");
            assert!(!resp.success, "malformed bool must fail closed");
            assert_eq!(resp.error.as_ref().unwrap().code, "invalid_params");
            assert!(
                services.display_privacy.is_privacy_screen_enabled(),
                "privacy screen MUST stay enabled on invalid params"
            );
        }

        let bad_rel = client
            .call("input.relative_mouse", serde_json::json!({ "enable": true }))
            .await
            .expect("bad relative_mouse");
        assert!(!bad_rel.success);
        assert_eq!(bad_rel.error.as_ref().unwrap().code, "invalid_params");

        let overflow_idx = (u32::MAX as u64) + 1;
        let bad_switch = client
            .call(
                "display.switch",
                serde_json::json!({ "display_index": overflow_idx }),
            )
            .await
            .expect("overflow display.switch");
        assert!(!bad_switch.success);
        assert_eq!(bad_switch.error.as_ref().unwrap().code, "invalid_params");

        let bad_capture = client
            .call(
                "screen.capture",
                serde_json::json!({ "display_index": overflow_idx }),
            )
            .await
            .expect("overflow screen.capture");
        assert!(!bad_capture.success);
        assert_eq!(bad_capture.error.as_ref().unwrap().code, "invalid_params");

        let mic_err = client
            .call("audio.mic_passthrough", serde_json::json!({ "enabled": true }))
            .await
            .expect("mic passthrough");
        assert!(
            !mic_err.success,
            "audio.mic_passthrough MUST propagate backend failure"
        );
        assert_eq!(mic_err.error.as_ref().unwrap().code, "audio_failed");
        assert!(
            mic_err
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("permission denied"),
            "unexpected mic error message: {:?}",
            mic_err.error
        );
        assert!(!services.audio.is_mic_passthrough_enabled());

        server.shutdown();
        server.wait_stopped().await;
    }

    #[tokio::test]
    async fn daemon_agent_standby_waits_for_owner_release_without_crashing() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("standby.sock");
        let state_dir1 = tmp.path().join("t1");
        let state_dir2 = tmp.path().join("t2");
        let svc1: Arc<dyn LocalIpcHandler> = Arc::new(
            DaemonServices::with_control_hub(
                DaemonRunMode::Foreground,
                state_dir1,
                Arc::new(RemoteControlHub::new()),
            )
            .expect("svc1"),
        );
        let svc2: Arc<dyn LocalIpcHandler> = Arc::new(
            DaemonServices::with_control_hub(
                DaemonRunMode::Agent,
                state_dir2,
                Arc::new(RemoteControlHub::new()),
            )
            .expect("svc2"),
        );

        let owner = LocalIpcServer::bind(sock.clone(), svc1)
            .await
            .expect("owner bind");

        let sock_for_standby = sock.clone();
        let standby_task = tokio::spawn(async move {
            bind_ipc_server_with_standby(
                sock_for_standby,
                svc2,
                DaemonRunMode::Agent,
                Duration::from_millis(25),
                std::future::pending::<()>(),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !standby_task.is_finished(),
            "agent must remain passively parked in standby while desktop owns ipc.sock"
        );

        owner.shutdown();
        owner.wait_stopped().await;

        let acquired = tokio::time::timeout(Duration::from_secs(3), standby_task)
            .await
            .expect("standby should acquire socket once owner exits")
            .expect("join")
            .expect("bind ok")
            .expect("server acquired");

        let client = LocalIpcClient::new(sock);
        let resp = client.call("status", serde_json::json!({})).await.expect("status");
        assert!(resp.success);
        assert_eq!(resp.data.as_ref().unwrap()["mode"], "agent");

        acquired.shutdown();
        acquired.wait_stopped().await;
    }

    #[test]
    fn daemon_cli_parses_embedded_flags_and_env_without_breaking_modes() {
        let args = vec![
            "fabushi-remote-daemon".into(),
            "--agent".into(),
            "--embedded".into(),
            "--host-bundle-id".into(),
            "com.fabushi.desktop".into(),
            "--socket".into(),
            "/tmp/fabushi-test.sock".into(),
        ];
        let cfg = parse_daemon_cli_args(&args, None, None).expect("parse ok");
        assert_eq!(cfg.mode, DaemonRunMode::Agent);
        assert!(cfg.embedded);
        assert_eq!(cfg.host_bundle_id.as_deref(), Some("com.fabushi.desktop"));
        assert_eq!(
            cfg.socket_override.as_deref(),
            Some(std::path::Path::new("/tmp/fabushi-test.sock"))
        );

        let env_cfg = parse_daemon_cli_args(
            &["fabushi-remote-daemon".into(), "--daemon".into()],
            Some("1"),
            Some("com.fabushi.app"),
        )
        .expect("env parse ok");
        assert_eq!(env_cfg.mode, DaemonRunMode::Daemon);
        assert!(env_cfg.embedded);
        assert_eq!(env_cfg.host_bundle_id.as_deref(), Some("com.fabushi.app"));

        assert!(
            parse_daemon_cli_args(
                &["fabushi-remote-daemon".into(), "--host-bundle-id".into()],
                None,
                None
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn daemon_cua_v2_ipc_methods_and_unified_kill_switch() {
        fabushi_remote_engine::set_headless_test_mode(true);
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let sock = tmp.path().join("cua_v2.sock");
        let state_dir = tmp.path().join("transfers");
        let hub = Arc::new(RemoteControlHub::new());
        let services = Arc::new(
            DaemonServices::with_control_hub(DaemonRunMode::Agent, state_dir, Arc::clone(&hub))
                .expect("services")
                .with_embedded_context(true, Some("com.fabushi.desktop".into())),
        );
        let server = LocalIpcServer::bind(sock.clone(), services)
            .await
            .expect("bind");
        let client = LocalIpcClient::new(sock);

        let status = client.call("status", serde_json::json!({})).await.expect("status");
        assert!(status.success);
        assert_eq!(status.data.as_ref().unwrap()["embedded"], true);
        assert_eq!(
            status.data.as_ref().unwrap()["host_bundle_id"],
            "com.fabushi.desktop"
        );

        let caps = client
            .call("cua.capabilities", serde_json::json!({}))
            .await
            .expect("cua.capabilities");
        assert!(caps.success, "capabilities failed: {:?}", caps.error);
        assert!(caps.data.as_ref().unwrap().get("os").is_some());

        let apps = client
            .call("cua.list_apps", serde_json::json!({}))
            .await
            .expect("cua.list_apps");
        assert!(apps.success, "list_apps failed: {:?}", apps.error);

        let wins = client
            .call("cua.list_windows", serde_json::json!({}))
            .await
            .expect("cua.list_windows");
        assert!(wins.success, "list_windows failed: {:?}", wins.error);
        let first_win = wins.data.as_ref().unwrap().as_array().unwrap()[0].clone();
        let pid = first_win["pid"].as_u64().unwrap() as u32;
        let window_id = first_win["window_id"].as_u64().unwrap();

        let snap_resp = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "max_depth": 6,
                    "include_screenshot": false
                }),
            )
            .await
            .expect("cua.get_window_state");
        assert!(snap_resp.success, "get_window_state failed: {:?}", snap_resp.error);
        let snap_data = snap_resp.data.as_ref().unwrap();
        let frame_id = snap_data["frame_id"].as_u64().unwrap();
        let token = snap_data["tree"]["element_token"]
            .as_str()
            .expect("element_token minted")
            .to_string();

        let verify_resp = client
            .call(
                "cua.verify_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "predicates": [{ "kind": "window_exists" }],
                    "timeout_ms": 500,
                    "stable_samples": 1
                }),
            )
            .await
            .expect("cua.verify_state");
        assert!(verify_resp.success, "verify_state failed: {:?}", verify_resp.error);
        assert_eq!(verify_resp.data.as_ref().unwrap()["outcome"], "satisfied");

        let presence_resp = client
            .call("cua.presence", serde_json::json!({}))
            .await
            .expect("cua.presence");
        assert!(presence_resp.success);
        assert!(presence_resp.data.as_ref().unwrap().is_array());

        let blocked_no_lease = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id
                }),
            )
            .await
            .expect("targeted without lease");
        assert!(!blocked_no_lease.success);
        assert_eq!(blocked_no_lease.error.as_ref().unwrap().code, "preempted");

        let acq = client
            .call(
                "sessions.acquire_lease",
                serde_json::to_value(sample_session("sess-cua-1")).unwrap(),
            )
            .await
            .expect("acquire lease");
        assert!(acq.success);

        let ok_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id
                }),
            )
            .await
            .expect("valid targeted action");
        assert!(ok_act.success, "targeted action failed: {:?}", ok_act.error);

        let stale_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": "sdeadbeef:99"
                }),
            )
            .await
            .expect("stale token");
        assert!(!stale_act.success);
        assert_eq!(
            stale_act.error.as_ref().unwrap().code,
            "stale_element_token"
        );

        let mismatch_act = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "focus",
                    "element_token": token,
                    "expected_frame_id": frame_id + 999
                }),
            )
            .await
            .expect("frame mismatch");
        assert!(!mismatch_act.success);
        assert_eq!(mismatch_act.error.as_ref().unwrap().code, "frame_mismatch");

        let unsupported_bg = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "desktop", "display_id": "primary" },
                    "delivery": "background",
                    "action": "click",
                    "x": 100,
                    "y": 100
                }),
            )
            .await
            .expect("unsupported background delivery");
        assert!(!unsupported_bg.success);
        assert_eq!(
            unsupported_bg.error.as_ref().unwrap().code,
            "unsupported_delivery"
        );

        let vision_snap = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "capture_mode": "vision",
                    "crop_bounds": [0, 0, 120, 80]
                }),
            )
            .await
            .expect("vision get_window_state");
        assert!(
            vision_snap.success,
            "vision capture_mode failed: {:?}",
            vision_snap.error
        );
        let vision_data = vision_snap.data.as_ref().unwrap();
        assert!(vision_data["tree"].is_null());
        assert!(vision_data["frame_data_url"].is_string());

        let bad_capture = client
            .call(
                "cua.get_window_state",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "pid": pid,
                    "window_id": window_id,
                    "capture_mode": "unsupported_mode"
                }),
            )
            .await
            .expect("invalid capture_mode");
        assert!(!bad_capture.success);
        assert_eq!(bad_capture.error.as_ref().unwrap().code, "invalid_params");

        let bg_drag = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "drag",
                    "x": 15,
                    "y": 25,
                    "end_x": 115,
                    "end_y": 125
                }),
            )
            .await
            .expect("window background drag");
        assert!(
            bg_drag.success,
            "window background drag failed: {:?}",
            bg_drag.error
        );

        let bg_scroll = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "window", "pid": pid, "window_id": window_id },
                    "delivery": "background",
                    "action": "scroll",
                    "x": 40,
                    "y": 50,
                    "scroll_x": 0,
                    "scroll_y": -4
                }),
            )
            .await
            .expect("window background scroll");
        assert!(
            bg_scroll.success,
            "window background scroll failed: {:?}",
            bg_scroll.error
        );

        let kill = client
            .call("sessions.disconnect_all", serde_json::json!({}))
            .await
            .expect("disconnect_all");
        assert!(kill.success);

        let post_kill = client
            .call(
                "cua.targeted_action",
                serde_json::json!({
                    "session_id": "sess-cua-1",
                    "target": { "kind": "desktop", "display_id": "primary" },
                    "delivery": "foreground",
                    "action": "click",
                    "x": 100,
                    "y": 100
                }),
            )
            .await
            .expect("post-kill targeted action");
        assert!(!post_kill.success);
        assert_eq!(post_kill.error.as_ref().unwrap().code, "preempted");

        server.shutdown();
        server.wait_stopped().await;
    }
}
