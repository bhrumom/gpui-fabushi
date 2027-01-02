use std::sync::Arc;

use base64::Engine as _;
use fabushi_remote_engine::control_lease::RemoteControlHub;
use fabushi_remote_engine::ipc::{LocalIpcClient, LocalIpcHandler as _, LocalIpcServer};
use fabushi_client::net::shared_remote_engine;
use fabushi_client::{ClientConfig, TelegramClient};
use fabushi_desktop::app::cli_installer::{
    inspect_cli_status_with, install_cli_to_target, locate_bundled_fabushi_cli_from_exe,
};
use fabushi_desktop::platform::mac::tray_mac::{TrayMacMac, tray_action_ids};
use fabushi_desktop::platform::win::tray_win::TrayWinWin;
use fabushi_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
use fabushi_desktop::views::app_shell::desktop_ipc_host::DesktopLocalIpcHandler;
use fabushi_desktop::views::computer_workbench::{
    ComputerWorkbench, DisplayMappingSpec, MeasuredStreamTelemetry, MouseControlMode,
    StreamConnectionState, ViewportFitMode, WorkbenchCommand, WorkbenchHotkeyPreset,
    compute_rendered_image_rect, format_bytes, format_os_badge, format_transfer_progress,
    is_disconnect_chord, is_special_remote_key, is_valid_unicast_wol_mac,
    map_viewport_point_to_remote, normalize_remote_key_name,
};
use fabushi_desktop::views::remote_terminal_view::{
    RemoteTerminalAction, RemoteTerminalView, TerminalScreen, encode_terminal_key,
};
use fabushi_desktop::views::settings::sections::{
    AssistInputField, McpClientPreset, SettingsComputersEvent, SettingsComputersSections,
    SettingsComputersTab, build_mcp_client_config_json, format_assist_id_display,
    is_valid_custom_assist_code,
};
use fabushi_proto::ComputerNodeKind;
use fabushi_proto::remote_control_contracts::{
    AssistCodeMode, ColorSubsampling, DisplayInfoDto, FileConflictPolicy, FileTransferDirection,
    FileTransferStatus, FileTransferTaskDto, LocalIpcRequest, McpOAuthGrantSummaryDto,
    PowerActionKind, RemoteAssistConfigDto, RemoteControlMode, RemoteControllerKind,
    RemoteSessionDto, StreamQuality,
};
use fabushi_proto::tailnet_contracts::TailnetRelayMode;

fn sample_session(
    id: &str,
    kind: RemoteControllerKind,
    name: &str,
    started_at_ms: i64,
    tool: Option<&str>,
) -> RemoteSessionDto {
    RemoteSessionDto {
        session_id: id.to_string(),
        controller_kind: kind,
        controller_name: name.to_string(),
        controller_platform: if kind == RemoteControllerKind::AiMcp {
            "MCP".to_string()
        } else {
            "macOS".to_string()
        },
        controller_id: format!("ctrl-{id}"),
        target_node_id: "local:1:host".to_string(),
        target_device_id: "dev-host".to_string(),
        mode: match kind {
            RemoteControllerKind::AiMcp => RemoteControlMode::AiControl,
            _ => RemoteControlMode::Desktop,
        },
        started_at_ms,
        last_activity_ms: started_at_ms + 1_000,
        active_tool: tool.map(str::to_string),
        relay_mode: TailnetRelayMode::DirectUdp,
        rtt_ms: Some(11),
        fps: Some(60),
        ..Default::default()
    }
}

#[test]
fn test_remote_control_hub_sessions_and_kill_switch_without_controlled_window() {
    let hub = Arc::new(RemoteControlHub::new());
    let _s1 = hub.register_session(sample_session(
        "s-own",
        RemoteControllerKind::OwnDevice,
        "MacBook Pro",
        1_000_000,
        None,
    ));
    let _s2 = hub.register_session(sample_session(
        "s-assist",
        RemoteControllerKind::AssistGuest,
        "Support Helper",
        1_002_000,
        None,
    ));
    let _s3 = hub.register_session(sample_session(
        "s-ai",
        RemoteControllerKind::AiMcp,
        "Antigravity Agent",
        1_004_000,
        Some("screen.capture"),
    ));

    assert_eq!(hub.active_count(), 3);
    let token = hub.preemption_token();
    assert!(!token.is_cancelled());

    assert!(hub.disconnect_session("s-assist"));
    assert_eq!(hub.active_count(), 2);
    assert!(token.is_cancelled());

    let disconnected = hub.disconnect_all();
    assert_eq!(disconnected, 2);
    assert_eq!(hub.active_count(), 0);
}

#[test]
fn test_remote_terminal_view_ansi_sgr_scrollback_osc52_and_tabs() {
    let mut screen = TerminalScreen::new(40, 6);
    screen.feed_str("\x1b[38;5;196mRed256\x1b[38;2;10;200;150m TrueClr\x1b[0m");
    let row0 = screen.visible_row(0).unwrap();
    assert_eq!(row0[0].ch, 'R');
    assert_eq!(row0[7].ch, 'T');
    assert_eq!(row0[7].fg, 0x0AC896);

    // Push scrollback + test OSC 52 + OSC title
    for i in 0..20 {
        screen.feed_str(&format!("\r\nline-{i:02}"));
    }
    assert!(screen.scrollback_len() >= 14);
    screen.scroll_lines(5);
    assert!(screen.scroll_offset > 0);
    screen.scroll_lines(-5);
    assert_eq!(screen.scroll_offset, 0);

    // OSC 52: base64("hello-osc52") = "aGVsbG8tb3NjNTI="
    screen.feed_str("\x1b]0;fabushi-zsh\x07\x1b]52;c;aGVsbG8tb3NjNTI=\x07");
    assert_eq!(screen.title.as_deref(), Some("fabushi-zsh"));
    assert_eq!(
        screen.pending_osc52_clipboard,
        vec!["hello-osc52".to_string()]
    );

    // Special key encoding
    assert_eq!(
        encode_terminal_key("c", false, true, false, None),
        Some(vec![0x03])
    );
    assert_eq!(
        encode_terminal_key("up", false, false, false, None),
        Some(b"\x1b[A".to_vec())
    );
    assert_eq!(
        encode_terminal_key("enter", false, false, false, None),
        Some(b"\r".to_vec())
    );

    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x1E6BFF, 14, 12);
    let mut term = RemoteTerminalView::new(pal, "zh-CN");
    let tab1 = term.tabs[0].session_id.clone();
    let tab2 = term.open_new_tab(Some("build".to_string()));
    assert_eq!(term.tabs.len(), 2);

    term.begin_rename_tab(1);
    term.rename_draft = "deploy-shell".to_string();
    assert!(term.commit_rename());
    assert_eq!(term.tabs[1].name, "deploy-shell");

    // Default keep_alive_on_exit=true keeps exited tab open for inspection
    assert!(term.tabs[1].keep_alive_on_exit);
    term.mark_session_exited(&tab2, 0);
    assert_eq!(term.tabs.len(), 2);
    assert!(!term.tabs[1].alive);

    // Toggling keep_alive_on_exit=false on a third tab auto-closes it when process exits
    let tab3 = term.open_new_tab(Some("auto-close".to_string()));
    assert_eq!(term.tabs.len(), 3);
    term.toggle_exit_keep_alive(2);
    assert!(!term.tabs[2].keep_alive_on_exit);
    term.mark_session_exited(&tab3, 0);
    assert_eq!(term.tabs.len(), 2);

    // Kill tab2 explicitly
    term.close_or_kill_tab(1, true);
    assert_eq!(term.tabs.len(), 1);
    assert_eq!(term.tabs[0].session_id, tab1);

    let acts = term.take_actions();
    assert!(acts
        .iter()
        .any(|a| matches!(a, RemoteTerminalAction::NewSession { .. })));
    assert!(acts
        .iter()
        .any(|a| matches!(a, RemoteTerminalAction::KillSession { .. })));
}

#[test]
fn test_tray_mac_and_win_remote_menu_and_assist_formatting() {
    let mut mac_tray = TrayMacMac::new();
    mac_tray.create_icon().unwrap();
    mac_tray.set_remote_control_status(
        true,
        2,
        true,
        false,
        "482910375".to_string(),
        Some("Xy99Ab12".to_string()),
        "zh-CN",
    );
    let clip_text = mac_tray.formatted_assist_clipboard_text();
    assert!(
        clip_text.contains("482 910 375") && clip_text.contains("Xy99Ab12"),
        "unexpected assist clipboard text: {clip_text}"
    );
    assert!(mac_tray
        .actions
        .iter()
        .any(|a| a.id == tray_action_ids::DISCONNECT_ALL && a.is_enabled));
    assert!(!mac_tray
        .actions
        .iter()
        .any(|a| a.id == "controlled_status"));
    assert!(mac_tray
        .actions
        .iter()
        .any(|a| a.id == tray_action_ids::TOGGLE_ALLOW_REMOTE && !a.title.contains('✓')));

    let mut win_tray = TrayWinWin::new();
    win_tray.tray().unwrap();
    win_tray.set_remote_control_status(
        true,
        0,
        false,
        true,
        "123456789".to_string(),
        None,
        "zh-CN",
    );
    assert!(win_tray
        .actions
        .iter()
        .any(|a| a.id == tray_action_ids::DISCONNECT_ALL && !a.is_enabled));
    assert!(!win_tray
        .actions
        .iter()
        .any(|a| a.id == "controlled_status"));
    assert!(win_tray
        .actions
        .iter()
        .any(|a| a.id == tray_action_ids::COPY_ASSIST));
}

#[test]
fn test_cli_installer_symlink_and_status_in_tempdir() {
    let dir = tempfile::TempDir::new().unwrap();
    let app_macos = dir.path().join("Fabushi.app/Contents/MacOS");
    let app_helpers = dir.path().join("Fabushi.app/Contents/Helpers");
    std::fs::create_dir_all(&app_macos).unwrap();
    std::fs::create_dir_all(&app_helpers).unwrap();

    let exe_path = app_macos.join("gpui_telegram_desktop");
    std::fs::write(&exe_path, b"stub").unwrap();
    let bin_name = if cfg!(windows) {
        "fabushi.exe"
    } else {
        "fabushi"
    };
    let bundled_cli = app_helpers.join(bin_name);
    std::fs::write(&bundled_cli, b"#!/bin/sh\necho ok\n").unwrap();

    let located = locate_bundled_fabushi_cli_from_exe(&exe_path).unwrap();
    assert_eq!(located, bundled_cli.canonicalize().unwrap());

    let target_bin_dir = dir.path().join("user_bin");
    let target_link = target_bin_dir.join(bin_name);
    let installed_path = install_cli_to_target(&located, &target_link).unwrap();
    assert_eq!(installed_path, target_link);

    let status = inspect_cli_status_with(
        Some(located),
        &[target_link],
        &target_bin_dir.display().to_string(),
    );
    assert!(status.installed);
    assert!(status.on_path);
}

#[test]
fn test_computer_workbench_hud_controls_mouse_modes_power_and_file_transfers() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x1E6BFF, 14, 12);
    let mut wb = ComputerWorkbench::new_live("Studio-Mac".to_string(), pal, "zh-CN");
    wb.device.os_name = "macOS 15.3".to_string();

    wb.set_stream_fps(144);
    wb.set_stream_quality(StreamQuality::Ultra4K);
    wb.toggle_truecolor_444();
    wb.toggle_hdr();
    assert_eq!(wb.stream_settings.target_fps, 144);
    assert_eq!(wb.stream_settings.quality, StreamQuality::Ultra4K);
    assert_eq!(
        wb.stream_settings.color_mode,
        ColorSubsampling::TrueColor444
    );
    assert!(wb.stream_settings.hdr);

    wb.set_mouse_mode(MouseControlMode::CursorLock);
    assert!(wb.stream_settings.relative_mouse);
    assert!(wb.stream_settings.lock_cursor_in_window);

    wb.set_displays(vec![
        DisplayInfoDto {
            display_id: 0,
            name: "Main".into(),
            width: 2560,
            height: 1440,
            scale_factor_x100: 200,
            is_primary: true,
            is_virtual: false,
            refresh_hz: 120,
            ..Default::default()
        },
        DisplayInfoDto {
            display_id: 1,
            name: "Virtual 1080p".into(),
            width: 1920,
            height: 1080,
            scale_factor_x100: 100,
            is_primary: false,
            is_virtual: true,
            refresh_hz: 60,
            ..Default::default()
        },
    ]);
    wb.switch_display(1);
    wb.toggle_virtual_display();
    wb.toggle_privacy_screen();
    wb.trigger_hotkey(WorkbenchHotkeyPreset::Copy);
    wb.trigger_power_action(PowerActionKind::Lock);
    assert!(!wb.trigger_wake_on_lan(), "unset MAC must not send WOL");
    wb.wol_mac_address = "AA:BB:CC:DD:EE:FF".to_string();
    assert!(wb.trigger_wake_on_lan(), "valid unicast MAC must emit WOL");
    wb.trigger_screenshot();

    wb.upsert_file_transfer(FileTransferTaskDto {
        transfer_id: "xf-1".into(),
        direction: FileTransferDirection::Upload,
        local_path: "/tmp/a.bin".into(),
        remote_path: "/home/a.bin".into(),
        total_bytes: 1000,
        transferred_bytes: 400,
        chunk_size: 200,
        sha256: None,
        status: FileTransferStatus::Running,
        conflict_policy: FileConflictPolicy::Overwrite,
        error: None,
        created_at_ms: 1,
        updated_at_ms: 2,
    });
    wb.set_file_conflict_policy(FileConflictPolicy::Rename);
    wb.pause_file_transfer("xf-1");
    assert_eq!(wb.file_transfers[0].status, FileTransferStatus::Paused);
    wb.resume_file_transfer("xf-1");
    assert_eq!(wb.file_transfers[0].status, FileTransferStatus::Running);

    let cmds = wb.take_commands();
    assert!(cmds
        .iter()
        .any(|c| matches!(c, WorkbenchCommand::SwitchDisplay { display_index: 1 })));
    assert!(cmds.iter().any(|c| matches!(
        c,
        WorkbenchCommand::ToggleVirtualDisplay { enabled: true, .. }
    )));
    assert!(cmds.iter().any(|c| matches!(
        c,
        WorkbenchCommand::TogglePrivacyScreen { enabled: true, .. }
    )));
    assert!(cmds.iter().any(|c| matches!(
        c,
        WorkbenchCommand::SendHotkey { key, modifiers } if key == "c" && modifiers == &vec!["Meta".to_string()]
    )));
    assert!(cmds.iter().any(|c| matches!(
        c,
        WorkbenchCommand::PowerAction(PowerActionKind::WakeOnLan { mac_address, .. }) if mac_address == "AA:BB:CC:DD:EE:FF"
    )));
    assert!(cmds
        .iter()
        .any(|c| matches!(c, WorkbenchCommand::TakeScreenshot)));
}

#[test]
fn test_settings_computers_four_tabs_assist_mcp_and_cli() {
    assert_eq!(format_assist_id_display("482910375"), "482 910 375");
    assert!(is_valid_custom_assist_code("Abc12345"));
    assert!(!is_valid_custom_assist_code("short"));
    assert!(!is_valid_custom_assist_code("invalid-char!"));

    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x1E6BFF, 14, 12);
    let mut sc = SettingsComputersSections::new_live(pal, "zh-CN");
    assert_eq!(sc.mcp_endpoint_url, "https://mcp.ombhrum.com/mcp");
    sc.sync_assist_config(Some(RemoteAssistConfigDto {
        assist_id: "482910375".into(),
        allow_assist: true,
        code_mode: AssistCodeMode::Temporary,
        current_code: Some("99887766".into()),
        expires_at_ms: None,
    }));
    sc.sync_mcp_grants(
        None,
        vec![McpOAuthGrantSummaryDto {
            family_id: "fam-1".into(),
            client_id: "antigravity-mcp".into(),
            client_name: "Antigravity".into(),
            scopes: vec!["devices:read".into(), "screen:capture".into()],
            allowed_node_ids: vec![],
            allowed_connector_ids: vec!["*".into()],
            created_at_ms: 100,
            last_used_ms: Some(200),
            expires_at_ms: 999999,
        }],
    );
    assert_eq!(sc.mcp_endpoint_url, "https://mcp.ombhrum.com/mcp");

    sc.set_overview_tab(SettingsComputersTab::RemoteAssist);
    sc.assist_focus = AssistInputField::CustomCode;
    assert!(sc.is_input_active());
    sc.assist_custom_code_draft = "MyPass2026".to_string();
    assert!(sc.submit_assist_custom_code());
    assert!(matches!(
        sc.take_event(),
        Some(SettingsComputersEvent::SetAssistCustomCode(ref c)) if c == "MyPass2026"
    ));

    sc.assist_target_id_draft = "123 456 789".to_string();
    sc.assist_target_code_draft = "SecRet88".to_string();
    assert!(sc.submit_assist_connect());
    assert!(matches!(
        sc.take_event(),
        Some(SettingsComputersEvent::StartAssistConnect(ref req))
            if req.assist_id == "123456789" && req.access_code == "SecRet88"
    ));

    sc.set_overview_tab(SettingsComputersTab::AiMcpHub);
    sc.trigger_copy_mcp_preset(McpClientPreset::Antigravity);
    match sc.take_event() {
        Some(SettingsComputersEvent::CopyMcpClientConfig {
            client_name,
            config_json,
        }) => {
            assert_eq!(client_name, "Antigravity");
            assert!(config_json.contains("serverUrl"));
            assert!(config_json.contains("https://mcp.ombhrum.com/mcp"));
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let vs_json = build_mcp_client_config_json(McpClientPreset::VsCode, "");
    assert!(vs_json.contains("\"servers\""));
    assert!(vs_json.contains("https://mcp.ombhrum.com/mcp"));

    use fabushi_desktop::views::app_shell::shell_computers_sync::resolve_official_mcp_endpoint_url;
    assert_eq!(
        resolve_official_mcp_endpoint_url("http://34.46.77.133:8080"),
        "https://mcp.ombhrum.com/mcp"
    );
    assert_eq!(
        resolve_official_mcp_endpoint_url("http://133.77.46.34.bc.googleusercontent.com:8080"),
        "https://mcp.ombhrum.com/mcp"
    );
    assert_eq!(
        resolve_official_mcp_endpoint_url("https://connect.ombhrum.com"),
        "https://connect.ombhrum.com/mcp"
    );
    assert_eq!(
        resolve_official_mcp_endpoint_url("http://127.0.0.1:8080"),
        "http://127.0.0.1:8080/mcp"
    );
}

fn lock_shared_remote_engine_for_test() -> std::sync::MutexGuard<'static, ()> {
    fabushi_remote_engine::set_headless_test_mode(true);
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn test_desktop_local_ipc_handler_roundtrip() {
    let _engine_lock = lock_shared_remote_engine_for_test();
    shared_remote_engine().reset_kill_switch();
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("desktop-ipc-test.sock");
    let cfg = ClientConfig::default();
    let client = Arc::new(TelegramClient::new(cfg));
    let handler = Arc::new(DesktopLocalIpcHandler::new(client.clone()));
    handler.set_local_node_id(Some("local:1:test".to_string()));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async move {
        let server = LocalIpcServer::bind(sock_path.clone(), handler)
            .await
            .expect("bind LocalIpcServer in TempDir");
        let ipc = LocalIpcClient::new(sock_path);

        let echo = ipc
            .call("echo", serde_json::json!({ "ping": 42 }))
            .await
            .unwrap();
        assert!(echo.success);
        assert_eq!(echo.data.unwrap()["ping"], 42);

        let status = ipc.call("status", serde_json::json!({})).await.unwrap();
        assert!(status.success);
        assert_eq!(status.data.unwrap()["running"], true);

        let new_term = ipc
            .call(
                "lterm.new",
                serde_json::json!({ "name": "ipc-smoke", "cols": 80, "rows": 24 }),
            )
            .await
            .unwrap();
        assert!(new_term.success, "lterm.new failed: {:?}", new_term.error);

        let ls_term = ipc.call("lterm.ls", serde_json::json!({})).await.unwrap();
        assert!(ls_term.success);
        let sessions = ls_term.data.unwrap()["sessions"].as_array().unwrap().clone();
        assert!(sessions.iter().any(|s| s["name"] == "ipc-smoke"));

        let kill_term = ipc
            .call("lterm.kill", serde_json::json!({ "name": "ipc-smoke" }))
            .await
            .unwrap();
        assert!(kill_term.success);

        let clip_set = ipc
            .call(
                "clipboard.set",
                serde_json::json!({ "text": "fabushi-ipc-clip" }),
            )
            .await
            .unwrap();
        assert!(clip_set.success);

        let mcp_tools = ipc.call("mcp.tools", serde_json::json!({})).await.unwrap();
        assert!(mcp_tools.success);
        assert!(mcp_tools.data.unwrap()["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "screen.capture"));

        server.shutdown();
    });
}

#[test]
fn test_desktop_local_ipc_cli_contract_and_fallback() {
    let _engine_lock = lock_shared_remote_engine_for_test();
    fabushi_remote_engine::set_headless_test_mode(true);
    shared_remote_engine().reset_kill_switch();
    let temp = tempfile::TempDir::new().unwrap();
    let sock_path = temp.path().join("desktop-ipc-contract.sock");
    let pushed_file = temp.path().join("sub").join("pushed.bin");
    let cfg = ClientConfig::default();
    let client = Arc::new(TelegramClient::new(cfg));
    let handler = Arc::new(DesktopLocalIpcHandler::new(client));
    handler.set_local_node_id(Some("local:1:contract".to_string()));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async move {
        let server = LocalIpcServer::bind(sock_path.clone(), handler)
            .await
            .expect("bind LocalIpcServer in TempDir");
        let ipc = LocalIpcClient::new(sock_path);

        // 1. term.open -> term.new and term.exit -> term.kill (supporting both `name` & `session_name`)
        let open_term = ipc
            .call(
                "term.open",
                serde_json::json!({
                    "node_id": "local:1:contract",
                    "session_name": "cli-term-contract",
                    "cols": 90,
                    "rows": 30
                }),
            )
            .await
            .unwrap();
        assert!(open_term.success, "term.open failed: {:?}", open_term.error);

        let has_open = ipc
            .call("lterm.has", serde_json::json!({ "name": "cli-term-contract" }))
            .await
            .unwrap();
        assert!(has_open.success);
        assert_eq!(has_open.data.unwrap()["exists"], true);

        let exit_term = ipc
            .call(
                "term.exit",
                serde_json::json!({
                    "node_id": "local:1:contract",
                    "name": "cli-term-contract"
                }),
            )
            .await
            .unwrap();
        assert!(exit_term.success, "term.exit failed: {:?}", exit_term.error);

        let has_after_exit = ipc
            .call("lterm.has", serde_json::json!({ "name": "cli-term-contract" }))
            .await
            .unwrap();
        assert!(has_after_exit.success);
        assert_eq!(has_after_exit.data.unwrap()["exists"], false);

        // 2. input.drag & input.scroll (CLI exact param names)
        let drag = ipc
            .call(
                "input.drag",
                serde_json::json!({
                    "node_id": "local",
                    "x": 100,
                    "y": 150,
                    "dx": 40,
                    "dy": -20,
                    "button": "left"
                }),
            )
            .await
            .unwrap();
        assert!(drag.success, "input.drag failed: {:?}", drag.error);
        assert_eq!(drag.data.unwrap()["ok"], true);

        let scroll = ipc
            .call(
                "input.scroll",
                serde_json::json!({
                    "node_id": "local",
                    "x": 200,
                    "y": 240,
                    "scroll_x": 0,
                    "scroll_y": -120
                }),
            )
            .await
            .unwrap();
        assert!(scroll.success, "input.scroll failed: {:?}", scroll.error);
        assert_eq!(scroll.data.unwrap()["ok"], true);

        // 3. file.push & file.pull (CLI remote_path + data_b64 -> binary roundtrip)
        let raw_payload = b"\x00\x01fabushi-binary-test\xff\n".to_vec();
        let encoded_payload = base64::engine::general_purpose::STANDARD.encode(&raw_payload);
        let push = ipc
            .call(
                "file.push",
                serde_json::json!({
                    "node_id": "local:1:contract",
                    "local_path": "/tmp/source.bin",
                    "remote_path": pushed_file.to_string_lossy().to_string(),
                    "data_b64": encoded_payload,
                    "size": raw_payload.len(),
                }),
            )
            .await
            .unwrap();
        assert!(push.success, "file.push failed: {:?}", push.error);
        assert_eq!(push.data.unwrap()["bytes_written"], raw_payload.len() as u64);

        let pull = ipc
            .call(
                "file.pull",
                serde_json::json!({
                    "node_id": "local:1:contract",
                    "remote_path": pushed_file.to_string_lossy().to_string(),
                    "local_path": "/tmp/dest.bin",
                }),
            )
            .await
            .unwrap();
        assert!(pull.success, "file.pull failed: {:?}", pull.error);
        let pull_data = pull.data.unwrap();
        let pulled_b64 = pull_data["data_b64"].as_str().expect("data_b64 in file.pull");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(pulled_b64)
            .unwrap();
        assert_eq!(decoded, raw_payload);

        // 4. user.info, msg.history, assist.id dispatch check (do NOT return method_not_found when handled)
        let user_info_self = ipc.call("user.info", serde_json::json!({})).await.unwrap();
        assert!(!user_info_self.success);
        assert_eq!(
            user_info_self.error.as_ref().map(|e| e.code.as_str()),
            Some("unauthenticated")
        );

        let msg_hist = ipc
            .call(
                "msg.history",
                serde_json::json!({ "chat_id": 1, "limit": 20 }),
            )
            .await
            .unwrap();
        assert!(!msg_hist.success);
        assert_eq!(
            msg_hist.error.as_ref().map(|e| e.code.as_str()),
            Some("unauthenticated")
        );

        let assist_id = ipc.call("assist.id", serde_json::json!({})).await.unwrap();
        assert!(!assist_id.success);
        assert_ne!(
            assist_id.error.as_ref().map(|e| e.code.as_str()),
            Some("method_not_found")
        );

        // 5. All unhandled / fallback-delegated methods MUST return "method_not_found"
        for (method, params) in [
            ("lterm.unknown", serde_json::json!({})),
            ("user.wallet", serde_json::json!({})),
            ("user.info", serde_json::json!({ "user_id": 42 })),
            ("device.disconnect", serde_json::json!({})),
            ("cloudpc.launch", serde_json::json!({ "node_id": "n1" })),
            ("assist.unknown", serde_json::json!({})),
            ("screen.unknown", serde_json::json!({})),
            ("input.unknown", serde_json::json!({})),
            ("file.unknown", serde_json::json!({})),
            ("clipboard.unknown", serde_json::json!({})),
            (
                "msg.history",
                serde_json::json!({ "chat_id": 1, "limit": 20, "offset_id": 99 }),
            ),
            ("msg.search", serde_json::json!({ "query": "hi" })),
            ("mcp.status", serde_json::json!({})),
            ("vault.status", serde_json::json!({})),
        ] {
            let resp = ipc.call(method, params).await.unwrap();
            assert!(!resp.success, "{method} unexpectedly succeeded");
            assert_eq!(
                resp.error.as_ref().map(|e| e.code.as_str()),
                Some("method_not_found"),
                "expected method_not_found for {method}, got {:?}",
                resp.error
            );
        }

        server.shutdown();
    });
}

// [T5-29] R8-5: Concurrent DesktopLocalIpcHandler::exec_computer_op calls use unique ephemeral
// session IDs and finish_ephemeral_session without evicting cli-<device_id> or bumping override_epoch.
#[test]
fn t5_29_desktop_local_ipc_concurrent_exec_preserves_cli_session_and_override_epoch() {
    let _engine_lock = lock_shared_remote_engine_for_test();
    shared_remote_engine().reset_kill_switch();
    let temp = tempfile::TempDir::new().unwrap();
    let cfg = ClientConfig::default();
    let client = Arc::new(TelegramClient::new(cfg));
    let device_id = client.device_id();
    let cli_sid = format!("cli-{device_id}");
    let handler = DesktopLocalIpcHandler::new(client);
    handler.set_local_node_id(Some(format!("local:{device_id}")));

    let hub = &shared_remote_engine().hub;
    let mut existing = sample_session(
        &cli_sid,
        RemoteControllerKind::Cli,
        "fabushi CLI",
        1_000_000,
        None,
    );
    existing.target_device_id = device_id.clone();
    existing.controller_id = device_id.clone();
    hub.register_session(existing);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let epoch_before = hub.override_epoch();
        let req1 = LocalIpcRequest {
            jsonrpc: "2.0".into(),
            id: "r1".into(),
            method: "file.ls".into(),
            params: serde_json::json!({
                "node_id": "local",
                "path": temp.path().to_string_lossy().to_string(),
            }),
        };
        let req2 = LocalIpcRequest {
            jsonrpc: "2.0".into(),
            id: "r2".into(),
            method: "file.ls".into(),
            params: serde_json::json!({
                "node_id": "local",
                "path": temp.path().to_string_lossy().to_string(),
            }),
        };
        let (resp1, resp2) = tokio::join!(handler.handle(req1), handler.handle(req2));
        assert!(resp1.success, "req1 failed: {:?}", resp1.error);
        assert!(resp2.success, "req2 failed: {:?}", resp2.error);
        assert_eq!(
            hub.override_epoch(),
            epoch_before,
            "ephemeral IPC cleanup must not bump override_epoch"
        );
        assert!(
            hub.get_session(&cli_sid).is_some(),
            "existing cli-<device_id> session must remain registered"
        );
        let ephemeral_prefix = format!("{cli_sid}-ipc-");
        assert!(
            !hub.list_sessions()
                .iter()
                .any(|s| s.session_id.starts_with(&ephemeral_prefix)),
            "ephemeral IPC sessions must be cleaned up on completion"
        );
    });

    hub.finish_ephemeral_session(&cli_sid);
}

#[test]
fn test_tray_diff_guards_and_action_notifiers_avoid_redundant_rebuilds() {
    use fabushi_desktop::platform::mac::tray_mac::TrayMacMac;
    use fabushi_desktop::platform::win::tray_win::TrayWinWin;

    let mut mac_tray = TrayMacMac::new();
    mac_tray.set_remote_control_status(
        true,
        0,
        false,
        true,
        "123456789",
        Some("PASS1234".to_string()),
        "zh-CN",
    );
    let mac_actions_v1 = mac_tray.actions.clone();
    assert!(!mac_actions_v1.is_empty());

    // Identical status update is a no-op.
    mac_tray.set_remote_control_status(
        true,
        0,
        false,
        true,
        "123456789",
        Some("PASS1234".to_string()),
        "zh-CN",
    );
    assert_eq!(mac_tray.actions, mac_actions_v1);

    // State change rebuilds menu immediately.
    mac_tray.set_remote_control_status(
        true,
        1,
        true,
        true,
        "123456789",
        Some("PASS1234".to_string()),
        "zh-CN",
    );
    assert_ne!(mac_tray.actions, mac_actions_v1);
    assert_eq!(mac_tray.controlled_count, 1);
    assert!(std::sync::Arc::ptr_eq(
        &TrayMacMac::action_notify(),
        &TrayMacMac::action_notify()
    ));

    let mut win_tray = TrayWinWin::new();
    win_tray.set_remote_control_status(
        true,
        0,
        false,
        true,
        "987654321",
        Some("WIN12345".to_string()),
        "en",
    );
    let win_actions_v1 = win_tray.actions.clone();
    assert!(!win_actions_v1.is_empty());
    win_tray.set_remote_control_status(
        true,
        0,
        false,
        true,
        "987654321",
        Some("WIN12345".to_string()),
        "en",
    );
    assert_eq!(win_tray.actions, win_actions_v1);
    assert!(std::sync::Arc::ptr_eq(
        &TrayWinWin::action_notify(),
        &TrayWinWin::action_notify()
    ));
}

#[test]
fn test_remote_viewer_normalized_coordinate_mapping_retina_multimonitor_and_letterbox() {
    // 1. Letterboxed 16:9 remote display (1920x1080) inside a wider 2000x900 viewport
    let rect = compute_rendered_image_rect(2000.0, 900.0, 1920.0, 1080.0, ViewportFitMode::Fit);
    assert!((rect.height - 900.0).abs() < 0.01);
    assert!((rect.width - 1600.0).abs() < 0.01);
    assert!((rect.x - 200.0).abs() < 0.01);
    assert!((rect.y - 0.0).abs() < 0.01);

    // 2. Retina 2x display (3840x2160 physical -> 1920x1080 logical) centered click
    let retina = DisplayMappingSpec::from_display_info(&DisplayInfoDto {
        display_id: 0,
        name: "Built-in Retina".into(),
        width: 3840,
        height: 2160,
        logical_width: 1920,
        logical_height: 1080,
        scale_factor_x100: 200,
        origin_x: 0,
        origin_y: 0,
        is_primary: true,
        is_virtual: false,
        refresh_hz: 120,
        native_display_id: 1,
    });
    let center = map_viewport_point_to_remote(
        1000.0,
        450.0,
        0.0,
        0.0,
        2000.0,
        900.0,
        &retina,
        ViewportFitMode::Fit,
    );
    assert!(center.inside_frame);
    assert!((center.nx - 0.5).abs() < 0.001);
    assert!((center.ny - 0.5).abs() < 0.001);
    assert_eq!(center.logical_x, 960);
    assert_eq!(center.logical_y, 540);

    // 3. Multi-monitor secondary display with non-zero origin (origin_x = 1920, origin_y = -200)
    let secondary = DisplayMappingSpec::from_display_info(&DisplayInfoDto {
        display_id: 1,
        name: "Studio Display".into(),
        width: 5120,
        height: 2880,
        logical_width: 2560,
        logical_height: 1440,
        scale_factor_x100: 200,
        origin_x: 1920,
        origin_y: -200,
        is_primary: false,
        is_virtual: false,
        refresh_hz: 60,
        native_display_id: 2,
    });
    // Click at top-left of letterboxed frame (x=200, y=0 inside 2000x900 viewport)
    let tl = map_viewport_point_to_remote(
        200.0,
        0.0,
        0.0,
        0.0,
        2000.0,
        900.0,
        &secondary,
        ViewportFitMode::Fit,
    );
    assert!(tl.inside_frame);
    assert_eq!(tl.display_id, 1);
    assert_eq!(tl.logical_x, 1920);
    assert_eq!(tl.logical_y, -200);

    // Click inside letterbox black bar (x=50 < rect.x=200) clamps cleanly to nx=0.0 and marks inside_frame=false
    let bar = map_viewport_point_to_remote(
        50.0,
        450.0,
        0.0,
        0.0,
        2000.0,
        900.0,
        &secondary,
        ViewportFitMode::Fit,
    );
    assert!(!bar.inside_frame);
    assert_eq!(bar.nx, 0.0);
    assert_eq!(bar.logical_x, 1920);
}

#[test]
fn test_remote_viewer_measured_telemetry_adaptive_pacing_and_reconnect_backoff() {
    // Exponential backoff 1s -> 2s -> 4s -> 8s capped at 8s
    assert_eq!(StreamConnectionState::backoff_delay_ms(1), 1_000);
    assert_eq!(StreamConnectionState::backoff_delay_ms(2), 2_000);
    assert_eq!(StreamConnectionState::backoff_delay_ms(3), 4_000);
    assert_eq!(StreamConnectionState::backoff_delay_ms(4), 8_000);
    assert_eq!(StreamConnectionState::backoff_delay_ms(9), 8_000);

    // Target FPS selection MUST NOT fabricate measured FPS!
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3B82F6, 14, 12);
    let mut wb = ComputerWorkbench::new_live("Office-Mac".to_string(), pal, "zh-CN");
    assert_eq!(wb.device.fps, 0);
    wb.set_stream_fps(120);
    assert_eq!(wb.stream_settings.target_fps, 120);
    assert_eq!(wb.device.fps, 0, "set_stream_fps must not fake measured FPS");

    // Real rolling telemetry measurements
    let mut t = MeasuredStreamTelemetry::default();
    t.set_relay_mode_from_tailnet(Some(TailnetRelayMode::DirectUdp), false);
    for i in 0..10u64 {
        t.record_frame(
            50_000,
            12,
            4,
            2,
            false,
            "jpeg",
            1920,
            1080,
            Some(i + 1),
            1_000 + i * 50,
        );
    }
    assert!(t.measured_fps >= 15 && t.measured_fps <= 30);
    assert_eq!(t.rtt_ms, 12);
    assert!(t.bitrate_kbps > 0);
    let pill = t.format_hud_pill(true, &StreamConnectionState::Connected);
    assert!(pill.contains("P2P 12ms"));
    assert!(pill.contains("JPEG"));

    // Idle unchanged streak smoothly backs off capture interval
    let active_ms = t.recommended_next_interval_ms(60, false);
    for i in 0..10u64 {
        t.record_frame(0, 12, 1, 0, true, "jpeg", 1920, 1080, Some(10), 2_000 + i * 100);
    }
    let idle_ms = t.recommended_next_interval_ms(60, false);
    assert!(idle_ms >= 240 && idle_ms > active_ms);

    // Human-readable transfer progress (zero raw Debug formatting!) & honest OS badges
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(2048), "2 KB");
    let prog = format_transfer_progress(
        12 * 1024 * 1024,
        48 * 1024 * 1024,
        4 * 1024 * 1024,
        FileTransferStatus::Running,
        true,
    );
    assert!(prog.contains("12.0 MB / 48.0 MB"));
    assert!(prog.contains("4.0 MB/s"));
    assert!(!prog.contains("Running"));
    assert_eq!(
        format_os_badge("macOS 15.3 (arm64)", ComputerNodeKind::LocalDevice, true),
        "macOS"
    );
    assert_eq!(
        format_os_badge("Ubuntu 24.04", ComputerNodeKind::CloudServer, true),
        "云电脑"
    );
}

#[test]
fn test_remote_viewer_fifo_command_queue_ordering_no_clobber() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3B82F6, 14, 12);
    let mut wb = ComputerWorkbench::new_live("Dev-Linux".to_string(), pal, "en");
    wb.enqueue_command(WorkbenchCommand::ListDisplays);
    wb.enqueue_command(WorkbenchCommand::SwitchDisplay { display_index: 1 });
    wb.enqueue_command(WorkbenchCommand::ListFiles {
        path: "/home".to_string(),
    });
    wb.enqueue_command(WorkbenchCommand::TakeScreenshot);

    let drained = wb.take_commands();
    assert_eq!(drained.len(), 4);
    assert_eq!(drained[0], WorkbenchCommand::ListDisplays);
    assert_eq!(
        drained[1],
        WorkbenchCommand::SwitchDisplay { display_index: 1 }
    );
    assert_eq!(
        drained[2],
        WorkbenchCommand::ListFiles {
            path: "/home".to_string()
        }
    );
    assert_eq!(drained[3], WorkbenchCommand::TakeScreenshot);
    assert!(wb.take_commands().is_empty());
}

#[test]
fn test_remote_viewer_power_two_step_confirmation_and_safe_wol() {
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3B82F6, 14, 12);
    let mut wb = ComputerWorkbench::new_live("Prod-Box".to_string(), pal, "zh-CN");

    // Non-destructive Lock dispatches immediately
    assert!(wb.request_power_action(PowerActionKind::Lock));
    assert!(wb.pending_power_confirm.is_none());
    assert_eq!(wb.take_commands().len(), 1);

    // Destructive Reboot requires explicit 2-step confirmation
    assert!(!wb.request_power_action(PowerActionKind::Reboot));
    assert_eq!(wb.pending_power_confirm, Some(PowerActionKind::Reboot));
    assert!(
        wb.take_commands().is_empty(),
        "Reboot must NOT fire before confirmation"
    );

    // Cancel clears confirmation without dispatching
    wb.cancel_pending_power_action();
    assert!(wb.pending_power_confirm.is_none());
    assert!(!wb.confirm_pending_power_action());
    assert!(wb.take_commands().is_empty());

    // Arm Shutdown and confirm -> dispatches exactly once
    assert!(!wb.request_power_action(PowerActionKind::Shutdown));
    assert!(wb.confirm_pending_power_action());
    assert!(wb.pending_power_confirm.is_none());
    let cmds = wb.take_commands();
    assert_eq!(
        cmds,
        vec![WorkbenchCommand::PowerAction(PowerActionKind::Shutdown)]
    );

    // WOL rejects empty, malformed, and broadcast placeholder MACs
    assert!(!is_valid_unicast_wol_mac(""));
    assert!(!is_valid_unicast_wol_mac("FF:FF:FF:FF:FF:FF"));
    assert!(!is_valid_unicast_wol_mac("00:00:00:00:00:00"));
    assert!(is_valid_unicast_wol_mac("00:11:22:33:44:55"));
    wb.wol_mac_address = "FF:FF:FF:FF:FF:FF".to_string();
    assert!(!wb.trigger_wake_on_lan());
    assert!(wb.take_commands().is_empty());
}

#[test]
fn test_remote_viewer_keyboard_codec_disconnect_chord_and_terminal_session_lifecycle() {
    // Explicit emergency disconnect chord Ctrl+Shift+Alt+Q
    let mut chord = gpui::Modifiers::none();
    chord.control = true;
    chord.shift = true;
    chord.alt = true;
    assert!(is_disconnect_chord("q", chord));
    assert!(is_disconnect_chord("Q", chord));
    assert!(!is_disconnect_chord("escape", gpui::Modifiers::none()));
    assert!(is_special_remote_key("escape"));
    assert_eq!(normalize_remote_key_name("enter"), "Return");
    assert_eq!(normalize_remote_key_name("escape"), "Escape");

    // RemoteTerminalView::new emits initial NewSession with OS default shell (shell: None)
    // and consistent session_id matching subsequent SendInput/KillSession!
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3B82F6, 14, 12);
    let mut tv = RemoteTerminalView::new(pal, "en");
    let init_acts = tv.take_actions();
    assert_eq!(init_acts.len(), 1);
    match &init_acts[0] {
        RemoteTerminalAction::NewSession { name, shell, .. } => {
            assert_eq!(name, &tv.tabs[0].session_id);
            assert!(shell.is_none(), "initial PTY must not hardcode zsh");
        }
        other => panic!("expected initial NewSession, got {other:?}"),
    }
    tv.bind_remote_session("term-1", Some("pty-remote-42".into()), Some("bash".into()), None);
    assert_eq!(
        tv.active_remote_stream_cursor(),
        Some(("pty-remote-42".to_string(), 0))
    );
    tv.advance_output_seq("pty-remote-42", 128);
    assert_eq!(
        tv.active_remote_stream_cursor(),
        Some(("pty-remote-42".to_string(), 128))
    );
}

#[test]
fn test_fabushi_remote_branding_zero_legacy_uu_strings() {
    let desktop_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files_to_check = [
        desktop_root.join("views/computer_workbench.rs"),
        desktop_root.join("views/remote_terminal_view.rs"),
        desktop_root.join("views/remote_viewer/geometry.rs"),
        desktop_root.join("views/remote_viewer/telemetry.rs"),
        desktop_root.join("views/remote_viewer/input_codec.rs"),
        desktop_root.join("views/remote_viewer/hud_bar.rs"),
        desktop_root.join("views/remote_viewer/hud_popovers.rs"),
        desktop_root.join("views/remote_viewer/file_drawer.rs"),
        desktop_root.join("views/app_shell/shell_computers_sync.rs"),
        desktop_root.join("views/settings/sections/settings_computers.rs"),
    ];
    let forbidden = ["UU 远程电脑", "UU_BLUE", "UU_ONLINE_GREEN", "NetEase UU Remote"];
    for path in files_to_check {
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        for needle in forbidden {
            assert!(
                !content.contains(needle),
                "forbidden legacy branding '{needle}' found in {}",
                path.display()
            );
        }
    }
}

#[test]
fn test_local_cli_does_not_unlatch_remote_kill_switch_and_ui_tracks_both_planes() {
    let _engine_lock = lock_shared_remote_engine_for_test();
    let temp = tempfile::TempDir::new().unwrap();
    let cfg = ClientConfig::default();
    let client = Arc::new(TelegramClient::new(cfg));
    let device_id = client.device_id();
    let handler = DesktopLocalIpcHandler::new(client);
    handler.set_local_node_id(Some(format!("local:{device_id}")));

    let engine = shared_remote_engine();
    engine.set_local_ai_control_enabled(true);
    engine.engage_kill_switch();
    assert!(engine.is_kill_switch_engaged());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // Local CLI file.ls MUST succeed even when remote kill switch is engaged,
        // AND MUST NOT silently unlatch remote kill switch!
        let ls_req = LocalIpcRequest {
            jsonrpc: "2.0".into(),
            id: "ls-under-ks".into(),
            method: "file.ls".into(),
            params: serde_json::json!({
                "node_id": "local",
                "path": temp.path().to_string_lossy().to_string(),
            }),
        };
        let ls_resp = handler.handle(ls_req).await;
        assert!(
            ls_resp.success,
            "local CLI file.ls should succeed while remote kill switch is engaged: {:?}",
            ls_resp.error
        );
        assert!(
            engine.is_kill_switch_engaged(),
            "local CLI IPC call must NEVER silently unlatch remote kill switch"
        );

        let st_resp = handler
            .handle(LocalIpcRequest {
                jsonrpc: "2.0".into(),
                id: "st-planes".into(),
                method: "status".into(),
                params: serde_json::json!({}),
            })
            .await;
        assert!(st_resp.success);
        let data = st_resp.data.expect("status payload");
        assert_eq!(data["local_ai_control_enabled"], true);
        assert_eq!(data["remote_kill_switch_engaged"], true);
        assert_eq!(data["active_remote_sessions"], 0);
    });

    // Verify SettingsComputersSections exposes separated local AI vs remote kill-switch state.
    let pal = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x1E6BFF, 14, 12);
    let mut sections = SettingsComputersSections::new_live(pal, "zh-CN");
    assert!(sections.local_ai_control_enabled);
    assert!(!sections.remote_kill_switch_engaged);
    sections.sync_control_planes(false, true);
    assert!(!sections.local_ai_control_enabled);
    assert!(sections.remote_kill_switch_engaged);

    // Clean up shared process engine state for subsequent tests.
    engine.set_local_ai_control_enabled(true);
    engine.reset_kill_switch();
}
