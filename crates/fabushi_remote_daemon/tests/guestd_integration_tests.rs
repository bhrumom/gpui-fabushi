//! Comprehensive loopback HTTP + WebSocket integration tests for `fabushi-guestd`
//! (`fabushi_remote_daemon`).
//!
//! Covers:
//! 1. Unauthenticated `GET /health` + mandatory Bearer auth on `/api/v1/guest/*` + fail-closed
//!    non-loopback bind guard.
//! 2. Ticketed WebSocket `/media` lifecycle: `401` invalid/expired/revoked, `410` closed,
//!    subprotocol (`fabushi.ticket.<token>`) & query (`?ticket=`) auth, server-first `hello` +
//!    `session_opened` handshake, live bounded frame push, multi-cursor presence, interactive
//!    input forwarding, read-only rejection, and token-rotation revocation.
//! 3. CUA 2.0 guest control surface (`/api/v1/guest/cua/exec`, `/windows`, `/capabilities`,
//!    `/presence`, `/trajectories`, `/clipboard`, `/files/upload`, `/files/download`, kill switch).
//! 4. Consented Session Teleport (`/api/v1/guest/teleport/inspect` & `/import`): `default_selected`
//!    always `false`, sensitive-item denial without `acknowledged_sensitive_ids` (403), SHA-256
//!    mismatch rejection (400), path-traversal tar rejection (400), and verified atomic extraction.

use base64::Engine as _;
use fabushi_remote_daemon::cli::DaemonRunMode;
use fabushi_remote_daemon::guest_http::GuestDaemonServer;
use fabushi_remote_daemon::ipc_daemon::DaemonServices;
use fabushi_remote_daemon::media_ws::{MediaClientMessage, MediaServerMessage};
use fabushi_remote_daemon::teleport_archive::sha256_hex;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::{SinkExt, StreamExt};
use gpui_telegram_proto::computer_contracts::{
    AgentCursorPresenceDto, CuaTrajectoryDto, HostCapabilitiesDto, TeleportApprovalDto,
    TeleportItemKind, TeleportManifestDto, TeleportTransferResultDto, TeleportTransferStatus,
    WindowInfoDto,
};
use gpui_telegram_proto::remote_control_contracts::{
    ClipboardPayloadDto, OpenWindowStreamRequest, StreamTargetKind, WindowStreamTicketDto,
};
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type TestWs = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

async fn spawn_guestd(
    token: Option<&str>,
    clock_ms: Option<Arc<AtomicI64>>,
) -> (GuestDaemonServer, tempfile::TempDir) {
    fabushi_remote_engine::set_headless_test_mode(true);
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let services = Arc::new(
        DaemonServices::headless(DaemonRunMode::Foreground, tmp.path().join("transfers"))
            .expect("headless services"),
    );
    let workspace = tmp.path().join("workspace");
    let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let server = match clock_ms {
        Some(clock) => {
            GuestDaemonServer::bind_with_clock(
                addr,
                token,
                services,
                workspace,
                Arc::new(move || clock.load(Ordering::SeqCst)),
            )
            .await
            .expect("bind guestd with clock")
        }
        None => GuestDaemonServer::bind(addr, token, services, workspace)
            .await
            .expect("bind guestd"),
    };
    (server, tmp)
}

async fn next_media_msg(ws: &mut TestWs) -> MediaServerMessage {
    let item = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timed out waiting for /media WS message")
        .expect("WS stream ended")
        .expect("WS frame error");
    match item {
        WsMsg::Text(txt) => serde_json::from_str::<MediaServerMessage>(txt.as_ref())
            .expect("valid MediaServerMessage JSON"),
        other => panic!("expected MediaServerMessage text frame, got {other:?}"),
    }
}

fn ws_http_error_status(err: WsError) -> u16 {
    match err {
        WsError::Http(resp) => resp.status().as_u16(),
        other => panic!("expected HTTP upgrade rejection error, got {other:?}"),
    }
}

fn make_tar_gz(entries: &[(&str, &[u8])]) -> (Vec<u8>, String, String) {
    let mut raw_tar = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut raw_tar);
        for (path, content) in entries {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(content.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            builder.append_data(&mut hdr, *path, *content).unwrap();
        }
        builder.finish().unwrap();
    }
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&raw_tar).unwrap();
    let gz = enc.finish().unwrap();
    let sha = sha256_hex(&gz);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&gz);
    (gz, sha, b64)
}

fn craft_raw_traversal_tar(raw_name: &[u8], data: &[u8]) -> (Vec<u8>, String, String) {
    let mut block = [0u8; 512];
    block[..raw_name.len()].copy_from_slice(raw_name);
    block[100..107].copy_from_slice(b"0000644");
    block[108..115].copy_from_slice(b"0000000");
    block[116..123].copy_from_slice(b"0000000");
    let size_oct = format!("{:011o}", data.len());
    block[124..135].copy_from_slice(size_oct.as_bytes());
    block[136..147].copy_from_slice(b"00000000000");
    block[148..156].fill(b' ');
    block[156] = b'0';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let cksum: u32 = block.iter().map(|&b| b as u32).sum();
    let cksum_str = format!("{cksum:06o}\0 ");
    block[148..156].copy_from_slice(cksum_str.as_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&block);
    out.extend_from_slice(data);
    let pad = (512 - (data.len() % 512)) % 512;
    out.resize(out.len() + pad, 0);
    out.resize(out.len() + 1024, 0);
    let sha = sha256_hex(&out);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&out);
    (out, sha, b64)
}

#[tokio::test]
async fn guestd_health_unauthenticated_bearer_auth_and_non_loopback_fail_closed() {
    // 1. Fail-closed: non-loopback bind without a token MUST fail before listening.
    let tmp_fail = tempfile::TempDir::new().unwrap();
    let svc_fail = Arc::new(
        DaemonServices::headless(DaemonRunMode::Foreground, tmp_fail.path().join("t"))
            .expect("svc"),
    );
    let err = GuestDaemonServer::bind(
        "0.0.0.0:0".parse().unwrap(),
        None,
        svc_fail,
        tmp_fail.path().join("ws"),
    )
    .await
    .err()
    .expect("non-loopback without token must fail closed");
    assert!(err.contains("non-loopback"));

    // 2. Loopback bind WITH token enforces constant-time Bearer auth everywhere except /health.
    let token = "fabushi-sandbox-token-9f8e7d6c5b4a";
    let (server, _tmp) = spawn_guestd(Some(token), None).await;
    let base = format!("http://{}", server.local_addr());
    let http = reqwest::Client::new();

    let health = http
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("GET /health");
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    let health_json: serde_json::Value = health.json().await.unwrap();
    assert_eq!(health_json["status"], "ok");
    assert_eq!(health_json["service"], "fabushi-guestd");
    assert_eq!(health_json["guest_mode"], true);

    for path in [
        "/api/v1/guest/capabilities",
        "/api/v1/guest/windows",
        "/api/v1/guest/presence",
        "/api/v1/guest/trajectories",
        "/api/v1/guest/clipboard",
    ] {
        let unauth = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(
            unauth.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{path} must reject unauthenticated requests"
        );
        let wrong = http
            .get(format!("{base}{path}"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap();
        assert_eq!(
            wrong.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "{path} must reject wrong Bearer token"
        );
    }

    let caps_resp = http
        .get(format!("{base}/api/v1/guest/capabilities"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(caps_resp.status(), reqwest::StatusCode::OK);
    let caps: HostCapabilitiesDto = caps_resp.json().await.unwrap();
    assert!(!caps.os.is_empty());

    let wins_resp = http
        .get(format!("{base}/api/v1/guest/windows"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(wins_resp.status(), reqwest::StatusCode::OK);
    let wins: Vec<WindowInfoDto> = wins_resp.json().await.unwrap();
    assert!(!wins.is_empty());

    server.shutdown();
    server.wait_stopped().await;
}

#[tokio::test]
async fn guestd_media_ws_401_410_subprotocol_handshake_frames_presence_and_input() {
    let token = "fabushi-media-secret-0123456789ab";
    let (server, _tmp) = spawn_guestd(Some(token), None).await;
    let addr = server.local_addr();
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Fetch a real headless window target.
    let wins: Vec<WindowInfoDto> = http
        .get(format!("{base}/api/v1/guest/windows"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_win = &wins[0];

    // Out-of-range TTL rejected (400).
    let bad_ttl = http
        .post(format!("{base}/api/v1/guest/media/open"))
        .bearer_auth(token)
        .json(&OpenWindowStreamRequest {
            ttl_seconds: Some(10),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ttl.status(), reqwest::StatusCode::BAD_REQUEST);

    // 1. Missing or invalid media ticket -> HTTP 401 BEFORE WS upgrade.
    let err_missing = tokio_tungstenite::connect_async(format!("ws://{addr}/media"))
        .await
        .expect_err("missing ticket must fail");
    assert_eq!(ws_http_error_status(err_missing), 401);

    let err_forged =
        tokio_tungstenite::connect_async(format!("ws://{addr}/media?ticket=ft_forged_bad_token"))
            .await
            .expect_err("forged ticket must fail");
    assert_eq!(ws_http_error_status(err_forged), 401);

    // 2. Mint interactive single-window ticket and connect via `Sec-WebSocket-Protocol: fabushi.ticket.<tok>`.
    let open_req = OpenWindowStreamRequest {
        target: StreamTargetKind::Window {
            pid: target_win.pid,
            window_id: target_win.window_id,
            app_name: target_win.app_name.clone(),
            title: target_win.title.clone(),
        },
        preferred_codecs: Some(vec!["png".into(), "jpeg".into()]),
        max_fps: Some(20),
        max_dimension: Some(640),
        interactive: true,
        ttl_seconds: Some(120),
        bound_chat_id: Some(777),
    };
    let ticket: WindowStreamTicketDto = http
        .post(format!("{base}/api/v1/guest/media/open"))
        .bearer_auth(token)
        .json(&open_req)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_tok = ticket.ticket_token.as_deref().expect("ticket_token");
    assert!(raw_tok.starts_with("ft_") && raw_tok.len() >= 50);

    let mut ws_req = format!("ws://{addr}/media").into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "sec-websocket-protocol",
        format!("fabushi.media.v1, fabushi.ticket.{raw_tok}")
            .parse()
            .unwrap(),
    );
    let (mut ws, upgrade_resp) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("subprotocol WS connect succeeds");
    assert_eq!(
        upgrade_resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok()),
        Some("fabushi.media.v1")
    );

    // Server-first handshake: `hello` -> `session_opened`.
    match next_media_msg(&mut ws).await {
        MediaServerMessage::Hello {
            protocol_version,
            service,
            session_id,
            ..
        } => {
            assert_eq!(protocol_version, 1);
            assert_eq!(service, "fabushi-guestd");
            assert_eq!(session_id, ticket.session_id);
        }
        other => panic!("expected Hello first, got {other:?}"),
    }
    match next_media_msg(&mut ws).await {
        MediaServerMessage::SessionOpened {
            session_id,
            target,
            interactive,
            ..
        } => {
            assert_eq!(session_id, ticket.session_id);
            assert_eq!(target, open_req.target);
            assert!(interactive);
        }
        other => panic!("expected SessionOpened second, got {other:?}"),
    }

    // Receive live video frame pushed from WindowStreamHub.
    let mut got_frame = false;
    for _ in 0..8 {
        match next_media_msg(&mut ws).await {
            MediaServerMessage::Frame { frame } => {
                assert_eq!(frame.session_id, ticket.session_id);
                assert!(frame.width > 0 && frame.height > 0);
                assert!(!frame.payload_b64.is_empty());
                got_frame = true;
                break;
            }
            MediaServerMessage::Presence { .. } => continue,
            other => panic!("unexpected frame-phase message: {other:?}"),
        }
    }
    assert!(got_frame, "must receive live video frame over /media WS");

    // Send Ping + Interactive Pointer scroll and verify Pong + InputAck + Presence update.
    let ping_json = serde_json::to_string(&MediaClientMessage::Ping { seq: 42 }).unwrap();
    ws.send(WsMsg::Text(ping_json.into())).await.unwrap();

    let ptr_json = serde_json::to_string(&MediaClientMessage::Pointer {
        action: "scroll".to_string(),
        x: Some(40),
        y: Some(50),
        end_x: None,
        end_y: None,
        scroll_x: Some(0),
        scroll_y: Some(-3),
        nx: Some(0.25),
        ny: Some(0.5),
        delivery: Some(gpui_telegram_proto::computer_contracts::InputDeliveryMode::Background),
    })
    .unwrap();
    ws.send(WsMsg::Text(ptr_json.into())).await.unwrap();

    let mut got_pong = false;
    let mut got_ack = false;
    for _ in 0..10 {
        match next_media_msg(&mut ws).await {
            MediaServerMessage::Pong { seq: 42, .. } => got_pong = true,
            MediaServerMessage::InputAck { action, .. } if action == "scroll" => got_ack = true,
            MediaServerMessage::Frame { .. } | MediaServerMessage::Presence { .. } => {}
            other => panic!("unexpected interactive message: {other:?}"),
        }
        if got_pong && got_ack {
            break;
        }
    }
    assert!(got_pong, "expected Pong response");
    assert!(got_ack, "expected InputAck for interactive pointer scroll");

    let presence: Vec<AgentCursorPresenceDto> = http
        .get(format!("{base}/api/v1/guest/presence"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        presence.iter().any(|c| c.is_human),
        "interactive pointer input must register human cursor presence"
    );

    // 3. Read-only stream ticket (`interactive: false`) rejects pointer input cleanly.
    let ro_ticket: WindowStreamTicketDto = http
        .post(format!("{base}/api/v1/guest/media/open"))
        .bearer_auth(token)
        .json(&OpenWindowStreamRequest {
            target: StreamTargetKind::Desktop { display_id: Some(0) },
            interactive: false,
            ttl_seconds: Some(120),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (mut ro_ws, _) = tokio_tungstenite::connect_async(&ro_ticket.media_ws_url)
        .await
        .expect("query ticket WS connect succeeds");
    let _ = next_media_msg(&mut ro_ws).await; // Hello
    let _ = next_media_msg(&mut ro_ws).await; // SessionOpened
    let ro_click = serde_json::to_string(&MediaClientMessage::Pointer {
        action: "click".to_string(),
        x: Some(10),
        y: Some(10),
        end_x: None,
        end_y: None,
        scroll_x: None,
        scroll_y: None,
        nx: None,
        ny: None,
        delivery: None,
    })
    .unwrap();
    ro_ws.send(WsMsg::Text(ro_click.into())).await.unwrap();
    let mut got_ro_err = false;
    for _ in 0..8 {
        if let MediaServerMessage::Error { code, .. } = next_media_msg(&mut ro_ws).await {
            assert_eq!(code, "read_only_stream");
            got_ro_err = true;
            break;
        }
    }
    assert!(got_ro_err, "watch-only ticket must reject pointer input");

    // 4. Close session via DELETE -> subsequent WS connect returns HTTP 410 Gone!
    let close_resp = http
        .delete(format!("{base}/api/v1/guest/media/{}", ticket.session_id))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(close_resp.status(), reqwest::StatusCode::OK);

    let err_closed = tokio_tungstenite::connect_async(&ticket.media_ws_url)
        .await
        .expect_err("closed session must reject reconnect");
    assert_eq!(ws_http_error_status(err_closed), 410);

    let _ = ws.close(None).await;
    let _ = ro_ws.close(None).await;
    server.shutdown();
    server.wait_stopped().await;
}

#[tokio::test]
async fn guestd_media_ticket_expiry_and_token_rotation_revoke_immediately() {
    let clock = Arc::new(AtomicI64::new(1_750_000_000_000));
    let token_v1 = "guest-token-v1-secret-11111111";
    let token_v2 = "guest-token-v2-secret-22222222";
    let (server, _tmp) = spawn_guestd(Some(token_v1), Some(Arc::clone(&clock))).await;
    let base = format!("http://{}", server.local_addr());
    let http = reqwest::Client::new();

    // 1. Ticket expiry at exact TTL boundary -> HTTP 401.
    let expiring: WindowStreamTicketDto = http
        .post(format!("{base}/api/v1/guest/media/open"))
        .bearer_auth(token_v1)
        .json(&OpenWindowStreamRequest {
            ttl_seconds: Some(60),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    clock.fetch_add(60_000, Ordering::SeqCst);
    let err_exp = tokio_tungstenite::connect_async(&expiring.media_ws_url)
        .await
        .expect_err("expired ticket must be rejected");
    assert_eq!(ws_http_error_status(err_exp), 401);

    // 2. Token rotation revokes active tickets AND closes live WS sockets.
    let active_ticket: WindowStreamTicketDto = http
        .post(format!("{base}/api/v1/guest/media/open"))
        .bearer_auth(token_v1)
        .json(&OpenWindowStreamRequest {
            ttl_seconds: Some(300),
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let (mut ws, _) = tokio_tungstenite::connect_async(&active_ticket.media_ws_url)
        .await
        .expect("live ws connected before rotation");
    let _ = next_media_msg(&mut ws).await; // Hello
    let _ = next_media_msg(&mut ws).await; // SessionOpened

    let rot = http
        .post(format!("{base}/api/v1/guest/auth/rotate"))
        .bearer_auth(token_v1)
        .json(&serde_json::json!({ "new_token": token_v2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(rot.status(), reqwest::StatusCode::OK);
    let rot_json: serde_json::Value = rot.json().await.unwrap();
    assert_eq!(rot_json["token_generation"], 2);
    assert_eq!(rot_json["revoked_tickets"], 1);

    // Old Bearer token rejected, new Bearer token accepted.
    assert_eq!(
        http.get(format!("{base}/api/v1/guest/capabilities"))
            .bearer_auth(token_v1)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.get(format!("{base}/api/v1/guest/capabilities"))
            .bearer_auth(token_v2)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );

    // Pre-rotation media ticket is immediately rejected with 401.
    let err_revoked = tokio_tungstenite::connect_async(&active_ticket.media_ws_url)
        .await
        .expect_err("revoked ticket must fail");
    assert_eq!(ws_http_error_status(err_revoked), 401);

    // Existing live WS terminates cleanly upon token rotation signal.
    let mut saw_close = false;
    for _ in 0..8 {
        match tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                saw_close = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) => break,
        }
    }
    assert!(saw_close, "live /media WS must close on token rotation");

    server.shutdown();
    server.wait_stopped().await;
}

#[tokio::test]
async fn guestd_cua_exec_trajectories_clipboard_and_confined_files() {
    let token = "guest-cua-token-abcdef0123456789";
    let (server, _tmp) = spawn_guestd(Some(token), None).await;
    let base = format!("http://{}", server.local_addr());
    let http = reqwest::Client::new();

    let wins: Vec<WindowInfoDto> = http
        .get(format!("{base}/api/v1/guest/windows"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = wins[0].pid;
    let wid = wins[0].window_id;

    // 1. Acquire lease, inspect window state, execute background targeted action, verify_state.
    let lease = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "operation": "acquire_lease",
            "session_id": "guest-sess-1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(lease.status(), reqwest::StatusCode::OK);

    let snap: serde_json::Value = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "operation": "get_window_state",
            "session_id": "guest-sess-1",
            "pid": pid,
            "window_id": wid
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let elem_tok = snap["tree"]["element_token"].as_str().unwrap().to_string();

    let act = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "operation": "targeted_action",
            "session_id": "guest-sess-1",
            "target": { "kind": "window", "pid": pid, "window_id": wid },
            "delivery": "background",
            "action": "focus",
            "element_token": elem_tok
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(act.status(), reqwest::StatusCode::OK);

    let ver = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "operation": "verify_state",
            "session_id": "guest-sess-1",
            "pid": pid,
            "window_id": wid,
            "predicates": [{ "kind": "window_exists" }],
            "timeout_ms": 500,
            "stable_samples": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ver.status(), reqwest::StatusCode::OK);

    // 2. Trajectory export captures executed step + attached verification outcome!
    let trajectories: Vec<CuaTrajectoryDto> = http
        .get(format!("{base}/api/v1/guest/trajectories?trajectory_id=guest-sess-1"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trajectories.len(), 1);
    assert!(!trajectories[0].steps.is_empty());
    assert_eq!(trajectories[0].steps[0].verify_passed, Some(true));

    // 3. Unified Kill-Switch blocks subsequent actions with 409 Conflict.
    let kill = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "operation": "disconnect_all" }))
        .send()
        .await
        .unwrap();
    assert_eq!(kill.status(), reqwest::StatusCode::OK);

    let blocked = http
        .post(format!("{base}/api/v1/guest/cua/exec"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "operation": "targeted_action",
            "session_id": "guest-sess-1",
            "target": { "kind": "desktop", "display_id": "primary" },
            "delivery": "foreground",
            "action": "click",
            "x": 10,
            "y": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::CONFLICT);

    // 4. Clipboard set/get round-trip.
    let clip_set = http
        .post(format!("{base}/api/v1/guest/clipboard"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "text": "hello from guestd" }))
        .send()
        .await
        .unwrap();
    assert_eq!(clip_set.status(), reqwest::StatusCode::OK);
    let clip_get: ClipboardPayloadDto = http
        .get(format!("{base}/api/v1/guest/clipboard"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clip_get.text.as_deref(), Some("hello from guestd"));

    // 5. Bounded confined file upload/download + traversal & SHA-256 mismatch rejection.
    let data = b"hello bounded guest workspace";
    let sha = sha256_hex(data);
    let b64 = base64::engine::general_purpose::STANDARD.encode(data);

    let bad_trav = http
        .post(format!("{base}/api/v1/guest/files/upload"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "path": "../escape.txt",
            "content_b64": b64,
            "sha256_hex": sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_trav.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_sha = http
        .post(format!("{base}/api/v1/guest/files/upload"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "path": "safe/hello.txt",
            "content_b64": b64,
            "sha256_hex": "0".repeat(64)
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sha.status(), reqwest::StatusCode::BAD_REQUEST);

    let up_ok = http
        .post(format!("{base}/api/v1/guest/files/upload"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "path": "safe/hello.txt",
            "content_b64": b64,
            "sha256_hex": sha
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(up_ok.status(), reqwest::StatusCode::OK);

    let dl_ok: serde_json::Value = http
        .get(format!("{base}/api/v1/guest/files/download?path=safe/hello.txt"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dl_ok["sha256_hex"], sha);
    assert_eq!(dl_ok["content_b64"], b64);

    let dl_trav = http
        .get(format!("{base}/api/v1/guest/files/download?path=../../etc/passwd"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_trav.status(), reqwest::StatusCode::BAD_REQUEST);

    server.shutdown();
    server.wait_stopped().await;
}

#[tokio::test]
async fn guestd_teleport_sensitive_denial_sha256_mismatch_path_traversal_and_verified_import() {
    let token = "guest-teleport-token-fedcba987654";
    let (server, tmp) = spawn_guestd(Some(token), None).await;
    let base = format!("http://{}", server.local_addr());
    let http = reqwest::Client::new();

    let (_gz, sha, archive_b64) = make_tar_gz(&[
        ("workspace/notes.md", b"# Safe notes"),
        ("Chrome/Default/Cookies", b"auth_cookie=super_secret"),
        (".ssh/id_ed25519", b"PRIVATE_KEY_MATERIAL"),
    ]);

    // 1. Inspect -> ALL items default_selected == false, sensitive items explicitly flagged.
    let manifest: TeleportManifestDto = http
        .post(format!("{base}/api/v1/guest/teleport/inspect"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "source_app": "Chrome",
            "target_sandbox_id": "sb-test-1",
            "archive_b64": archive_b64
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest.items.len(), 3);
    assert!(
        manifest.items.iter().all(|i| !i.default_selected),
        "ALL teleport manifest items MUST have default_selected=false"
    );
    let notes_item = manifest
        .items
        .iter()
        .find(|i| i.path_hint == "workspace/notes.md")
        .unwrap();
    let cookies_item = manifest
        .items
        .iter()
        .find(|i| i.path_hint == "Chrome/Default/Cookies")
        .unwrap();
    let ssh_item = manifest
        .items
        .iter()
        .find(|i| i.path_hint == ".ssh/id_ed25519")
        .unwrap();
    assert!(!notes_item.sensitive);
    assert!(cookies_item.sensitive && cookies_item.kind == TeleportItemKind::BrowserProfile);
    assert!(ssh_item.sensitive && ssh_item.kind == TeleportItemKind::CredentialSecret);

    // 2. Import selecting sensitive Cookies WITHOUT acknowledged_sensitive_ids -> 403 Forbidden!
    let denied_resp = http
        .post(format!("{base}/api/v1/guest/teleport/import"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "approval": TeleportApprovalDto {
                manifest_id: manifest.manifest_id.clone(),
                approved_item_ids: vec![notes_item.item_id.clone(), cookies_item.item_id.clone()],
                acknowledged_sensitive_ids: vec![],
                sha256_digest: sha.clone(),
                approved_at_ms: 1_750_000_000_000,
            },
            "archive_b64": archive_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let denied_dto: TeleportTransferResultDto = denied_resp.json().await.unwrap();
    assert_eq!(denied_dto.status, TeleportTransferStatus::Rejected);
    assert_eq!(denied_dto.imported_count, 0);

    // 3. Import with wrong SHA-256 digest -> 400 Bad Request, sha256_verified == false!
    let bad_sha_resp = http
        .post(format!("{base}/api/v1/guest/teleport/import"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "approval": TeleportApprovalDto {
                manifest_id: manifest.manifest_id.clone(),
                approved_item_ids: vec![notes_item.item_id.clone()],
                acknowledged_sensitive_ids: vec![],
                sha256_digest: "f".repeat(64),
                approved_at_ms: 1_750_000_000_001,
            },
            "archive_b64": archive_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sha_resp.status(), reqwest::StatusCode::BAD_REQUEST);
    let bad_sha_dto: TeleportTransferResultDto = bad_sha_resp.json().await.unwrap();
    assert_eq!(bad_sha_dto.status, TeleportTransferStatus::Rejected);
    assert!(!bad_sha_dto.sha256_verified);

    // 4. Path-traversal tar archive with valid SHA-256 -> 400 Bad Request and zero files written!
    let (_trav_raw, trav_sha, trav_b64) = craft_raw_traversal_tar(b"../../outside_pwn.txt", b"evil");
    let trav_inspect = http
        .post(format!("{base}/api/v1/guest/teleport/inspect"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "source_app": "Evil",
            "target_sandbox_id": "sb-test-1",
            "archive_b64": trav_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(trav_inspect.status(), reqwest::StatusCode::BAD_REQUEST);

    let inline_trav_manifest = TeleportManifestDto {
        manifest_id: "tp_trav_inline".into(),
        source_app: "Evil".into(),
        target_sandbox_id: "sb-test-1".into(),
        items: vec![gpui_telegram_proto::computer_contracts::TeleportManifestItemDto::new(
            "i1",
            TeleportItemKind::File,
            "benign",
            "safe.txt",
            4,
            false,
        )],
        created_at_ms: 1,
    };
    let trav_import = http
        .post(format!("{base}/api/v1/guest/teleport/import"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "manifest": inline_trav_manifest,
            "approval": TeleportApprovalDto {
                manifest_id: "tp_trav_inline".into(),
                approved_item_ids: vec!["i1".into()],
                acknowledged_sensitive_ids: vec![],
                sha256_digest: trav_sha,
                approved_at_ms: 2,
            },
            "archive_b64": trav_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(trav_import.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(!tmp.path().join("outside_pwn.txt").exists());

    // 5. Verified consented import (notes + explicitly acknowledged cookies; ssh NOT selected).
    let ok_resp = http
        .post(format!("{base}/api/v1/guest/teleport/import"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "approval": TeleportApprovalDto {
                manifest_id: manifest.manifest_id.clone(),
                approved_item_ids: vec![notes_item.item_id.clone(), cookies_item.item_id.clone()],
                acknowledged_sensitive_ids: vec![cookies_item.item_id.clone()],
                sha256_digest: sha.clone(),
                approved_at_ms: 1_750_000_000_005,
            },
            "archive_b64": archive_b64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let ok_dto: TeleportTransferResultDto = ok_resp.json().await.unwrap();
    assert_eq!(ok_dto.status, TeleportTransferStatus::Completed);
    assert_eq!(ok_dto.imported_count, 2);
    assert!(ok_dto.sha256_verified);

    let dest = tmp
        .path()
        .join("workspace")
        .join("teleports")
        .join(&manifest.manifest_id);
    assert_eq!(
        std::fs::read(dest.join("workspace/notes.md")).unwrap(),
        b"# Safe notes"
    );
    assert_eq!(
        std::fs::read(dest.join("Chrome/Default/Cookies")).unwrap(),
        b"auth_cookie=super_secret"
    );
    assert!(
        !dest.join(".ssh/id_ed25519").exists(),
        "unselected sensitive item MUST NOT be extracted"
    );

    server.shutdown();
    server.wait_stopped().await;
}
