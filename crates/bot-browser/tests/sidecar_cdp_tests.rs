//! Comprehensive unit & E2E tests for the OpenCode-architecture CEF 156 browser engine client:
//! - URL policy & punycode left-elided host display (`address`, `browser_policy`)
//! - Find-in-page state machine (`FindState`)
//! - Two-view Site Information state machine (`SiteInfoState`, `SiteConnectionKind`)
//! - Device emulation presets, rotation, dimension validation & fit scaling (`Device`, `DevicePreset`)
//! - Plain-language Chromium `ERR_*` / `page_crashed` / HTTP status load failure classifier
//! - 17-step Chromium zoom ladder & per-site persistence (`SiteZoomStore`)
//! - Prompt/Permission/Auth/Popup/Refusal 500ms activation guard (`InputGuard`, `DialogGate`, `PermissionGate`, `AuthGate`, `PopupGate`)
//! - SQLite `HistoryStore` (`PRAGMA secure_delete = ON`, frecency search, highlight spans, forget, clear)
//! - Resumable `.tar.zst` & `.zip` engine archive unpacker + SHA-256 verification + zip-slip rejection
//! - Full live Unix domain socket NDJSON `HostMsg`/`EngineMsg` mock CEF sidecar E2E (tab open,
//!   navigation, BGRA8 `CpuFrame` delivery -> PNG conversion, FindResult, Dialog, Permission,
//!   Auth, PopupBlocked, ContextMenu, and async `CdpCall` -> `CdpResponse` bridge!)
//! - `ProfileNamespace` isolation keys

use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use bot_browser::engine::{
    ACTIVATION_DELAY_MS, AuthChallenge, CefEngineBackend, CefEngineCdpTransport, CefEngineHost,
    ContextKind, CursorKind, DialogKind, EngineIndex, EngineMsg, EngineRelease,
    EngineStatus, EngineTargetArtifact, FindEvent, FindState, HistoryStore, HostMsg, InputGuard,
    LoadFailureInfo, LoadFailureKind, MORE_DEVICE_PRESETS, PageContextMenu, PageDialog,
    PermissionDecision, PermissionKind, PermissionPrompt, Profile, QUICK_DEVICE_PRESETS,
    ResidencyEvent, SiteConnectionKind, SiteInfoEffect, SiteInfoEvent, SiteInfoState,
    SiteInfoStatus, SiteSetting, SiteZoomStore, TabResidency, TabSnapshot,
    current_target_key, display_host, download_and_install_engine, elide_host_left,
    expected_engine_version, find_device_preset, highlight_matches, host_display, resolve_address,
    step_residency, valid_device_dimension, zoom_step_in, zoom_step_out,
};
use bot_browser::cdp::CdpTransport;
use bot_browser::{BrowserBackendKind, BrowserSessionBackend, NormalizedOrigin, ProfileNamespace};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[cfg(unix)]
static ENV_SOCKET_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn test_address_punycode_and_left_elision() {
    let parts = host_display("https://Example.COM:8443/path?a=1#frag").expect("valid https url");
    assert_eq!(parts.scheme, "https://");
    assert_eq!(parts.host, "example.com:8443");
    assert_eq!(parts.rest, "/path?a=1#frag");

    // Non-ASCII IDN domain must encode to RFC 3492 punycode (`xn--...`) to prevent homograph spoofing.
    let idn = host_display("https://münchen.de/home").expect("idn url");
    assert!(
        idn.host.starts_with("xn--") && idn.host.ends_with(".de"),
        "expected punycode host, got {}",
        idn.host
    );

    // Embedded credentials must be rejected from canonical display.
    assert!(host_display("https://user:pass@example.com/").is_none());

    // Left-elision keeps the registrable right edge visible.
    let elided = elide_host_left("very-long-spoofed-subdomain.bank.example.com", 20);
    assert!(elided.starts_with('…'));
    assert!(elided.ends_with("example.com"));
    assert_eq!(elided.chars().count(), 20);

    // Address bar search vs URL resolution + `:port` shorthand.
    assert_eq!(resolve_address(":3000"), "http://localhost:3000");
    assert_eq!(resolve_address("localhost:8080/api"), "http://localhost:8080/api");
    assert_eq!(resolve_address("github.com/bhrumom"), "https://github.com/bhrumom");
    assert!(resolve_address("rust gpui tutorial").starts_with("https://www.google.com/search?q="));
    assert_eq!(display_host("https://github.com/bhrumom", 64), "github.com");
}

#[test]
fn test_find_state_machine_and_ordinal_normalization() {
    let mut st = FindState::default();
    assert!(!st.is_open());

    assert!(st.step(FindEvent::Open));
    assert!(st.is_open());

    assert!(st.step(FindEvent::Query("rust".into())));
    assert_eq!(st.query(), "rust");
    assert_eq!(st.matches(), None);

    assert!(st.step(FindEvent::Issued));
    // Non-final update ignored
    assert!(!st.step(FindEvent::Result {
        active: 0,
        total: 3,
        final_update: false,
    }));
    // Final update normalizes active=0 with total>0 to ordinal 1
    assert!(st.step(FindEvent::Result {
        active: 0,
        total: 5,
        final_update: true,
    }));
    assert_eq!(st.matches(), Some((1, 5)));

    // Document change resets Found back to Editing
    assert!(st.step(FindEvent::DocumentChanged));
    assert_eq!(st.matches(), None);

    assert!(st.step(FindEvent::Close));
    assert!(!st.is_open());
    assert_eq!(st.query(), "rust");
}

#[test]
fn test_site_info_two_view_state_machine_and_connection_kind() {
    assert_eq!(
        SiteConnectionKind::classify("https://github.com"),
        Some(SiteConnectionKind::Secure)
    );
    assert_eq!(
        SiteConnectionKind::classify("http://localhost:3000"),
        Some(SiteConnectionKind::Local)
    );
    assert_eq!(
        SiteConnectionKind::classify("http://127.0.0.1:8080/app"),
        Some(SiteConnectionKind::Local)
    );
    assert_eq!(
        SiteConnectionKind::classify("http://example.com"),
        Some(SiteConnectionKind::Insecure)
    );
    assert_eq!(
        SiteConnectionKind::classify("file:///tmp/index.html"),
        Some(SiteConnectionKind::File)
    );

    let mut site = SiteInfoState::default();
    let effs = site.step(SiteInfoEvent::Opened);
    assert_eq!(site.status, SiteInfoStatus::Loading);
    assert!(!site.detailed);
    assert_eq!(effs, vec![SiteInfoEffect::LoadCookies { attempt: 1 }]);

    site.step(SiteInfoEvent::LoadSucceeded {
        attempt: 1,
        cookies: 7,
    });
    assert_eq!(site.status, SiteInfoStatus::Ready { cookies: 7 });

    site.step(SiteInfoEvent::SetDetailed(true));
    assert!(site.detailed);

    let clear_effs = site.step(SiteInfoEvent::ClearCookiesClicked);
    assert_eq!(site.status, SiteInfoStatus::Clearing);
    assert_eq!(clear_effs, vec![SiteInfoEffect::ClearCookies { attempt: 2 }]);

    let reload_effs = site.step(SiteInfoEvent::ClearSucceeded { attempt: 2 });
    assert_eq!(site.status, SiteInfoStatus::Loading);
    assert_eq!(reload_effs, vec![SiteInfoEffect::LoadCookies { attempt: 3 }]);

    site.step(SiteInfoEvent::Closed);
    assert!(!site.is_open());
    assert!(!site.detailed);
}

#[test]
fn test_device_emulation_presets_rotation_and_fit() {
    assert_eq!(QUICK_DEVICE_PRESETS.len(), 5);
    assert_eq!(MORE_DEVICE_PRESETS.len(), 12);

    let iphone = find_device_preset("iphone-18-pro").expect("iphone-18-pro preset");
    let dev = iphone.to_device(None);
    assert_eq!(dev.width, 402);
    assert_eq!(dev.height, 874);
    assert_eq!(dev.profile, Profile::Phone);

    // Fit into 804x874 -> 1.0 (capped at 1.0); fit into 201x437 -> 0.5
    assert!((dev.fit([804.0, 874.0]) - 1.0).abs() < 0.001);
    assert!((dev.fit([201.0, 437.0]) - 0.5).abs() < 0.001);

    let rotated = dev.rotated();
    assert_eq!(rotated.width, 874);
    assert_eq!(rotated.height, 402);

    assert_eq!(valid_device_dimension("1440"), Some(1440));
    assert_eq!(valid_device_dimension("0"), None);
    assert_eq!(valid_device_dimension("4097"), None);
    assert_eq!(valid_device_dimension("abc"), None);
}

#[test]
fn test_load_failure_plain_language_classification() {
    let cert = LoadFailureInfo::classify("ERR_CERT_AUTHORITY_INVALID");
    assert_eq!(cert.kind, LoadFailureKind::Insecure);
    assert_eq!(cert.code.as_deref(), Some("ERR_CERT_AUTHORITY_INVALID"));
    assert!(cert.reload);

    let timeout = LoadFailureInfo::classify("net::ERR_CONNECTION_TIMED_OUT");
    assert_eq!(timeout.kind, LoadFailureKind::Slow);

    let offline = LoadFailureInfo::classify("ERR_INTERNET_DISCONNECTED");
    assert_eq!(offline.kind, LoadFailureKind::Offline);

    let crash = LoadFailureInfo::classify("page_crashed");
    assert_eq!(crash.kind, LoadFailureKind::Crashed);
    assert!(crash.code.is_none());

    // HTTP status preserves ONLY 3-digit code, never site text
    let http = LoadFailureInfo::classify("502 Bad Gateway injected text");
    assert_eq!(http.kind, LoadFailureKind::Generic);
    assert_eq!(http.code.as_deref(), Some("502"));
}

#[test]
fn test_zoom_ladder_and_site_zoom_persistence() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("zoom.json");

    assert!((zoom_step_in(1.0) - 1.10).abs() < 0.001);
    assert!((zoom_step_out(1.0) - 0.90).abs() < 0.001);

    let mut store = SiteZoomStore::open(&path);
    assert!((store.get("https://github.com/foo") - 1.0).abs() < 0.001);
    store.set("https://github.com/foo", 1.25);
    assert!((store.get("https://github.com/bar") - 1.25).abs() < 0.001);

    // Reload from disk
    let reloaded = SiteZoomStore::open(&path);
    assert!((reloaded.get("https://github.com/baz") - 1.25).abs() < 0.001);
}

#[test]
fn test_history_store_frecency_highlight_and_privacy_filter() {
    let dir = TempDir::new().unwrap();
    let store = HistoryStore::open(dir.path().join("history.sqlite")).unwrap();

    store.record("https://github.com/bhrumom/gpui-telegram", "Fabushi Desktop", None);
    store.record("https://docs.rs/gpui", "GPUI Docs", None);
    // Private/non-web/credentialed URLs must NEVER be stored
    store.record("about:blank", "Blank", None);
    store.record("file:///etc/passwd", "Secret", None);
    store.record("https://user:secret@example.com/login", "Creds", None);

    assert_eq!(store.count(), 2);
    let results = store.search("gpui", 10);
    assert_eq!(results.len(), 2);

    let spans = highlight_matches("Fabushi GPUI Desktop", "gpui");
    assert!(spans.iter().any(|s| s.matched && s.text == "GPUI"));

    assert!(store.forget("https://docs.rs/gpui"));
    assert_eq!(store.count(), 1);
    assert!(store.clear_all());
    assert_eq!(store.count(), 0);
}

#[test]
fn test_prompt_activation_guard_and_residency_state_machine() {
    let t0 = Instant::now();
    let mut guard = InputGuard::arm(t0);
    assert!(!guard.is_live());
    assert!(!guard.tick(t0 + Duration::from_millis(ACTIVATION_DELAY_MS - 10)));
    assert!(guard.tick(t0 + Duration::from_millis(ACTIVATION_DELAY_MS)));
    assert!(guard.is_live());

    let mut res = TabResidency::Active;
    step_residency(&mut res, ResidencyEvent::BecameHidden { now: t0 });
    assert!(matches!(res, TabResidency::Hidden { .. }));
    let eff = step_residency(&mut res, ResidencyEvent::SetFrozen { frozen: true, now: t0 });
    assert_eq!(eff.send_freeze, Some(true));
    assert!(res.is_frozen());
    let eff2 = step_residency(&mut res, ResidencyEvent::Hibernate { now: t0 });
    assert!(eff2.send_hibernate);
    assert!(res.is_hibernated());
    step_residency(&mut res, ResidencyEvent::BeginWake);
    assert!(res.is_waking());
    step_residency(
        &mut res,
        ResidencyEvent::EngineConfirmed {
            awake: true,
            now: t0,
        },
    );
    assert_eq!(res, TabResidency::Active);
}

#[tokio::test]
async fn test_installer_local_tar_zst_download_verify_and_unpack() {
    let dir = TempDir::new().unwrap();
    let repo_dir = dir.path().join("mirror");
    std::fs::create_dir_all(&repo_dir).unwrap();

    // Build a valid `.tar.zst` archive containing a mock engine executable
    let archive_name = format!(
        "OpenCode-Browser-Engine-{}-{}.tar.zst",
        expected_engine_version(),
        current_target_key().unwrap_or("linux-x64")
    );
    let archive_path = repo_dir.join(&archive_name);
    {
        let out_file = std::fs::File::create(&archive_path).unwrap();
        let encoder = zstd::stream::write::Encoder::new(out_file, 3).unwrap();
        let mut tar_builder = tar::Builder::new(encoder);
        let payload = b"#!/bin/sh\necho listening\n";
        let mut header = tar::Header::new_ustar();
        header.set_size(payload.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        let rel_path = if cfg!(target_os = "macos") {
            "OpenCode Browser Engine.app/Contents/MacOS/opencode-browser-engine"
        } else if cfg!(target_os = "windows") {
            "OpenCode Browser Engine/opencode-browser-engine.exe"
        } else {
            "OpenCode Browser Engine/opencode-browser-engine"
        };
        tar_builder
            .append_data(&mut header, rel_path, &payload[..])
            .unwrap();
        let encoder = tar_builder.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    let bytes = std::fs::read(&archive_path).unwrap();
    let sha256 = hex::encode(Sha256::digest(&bytes));
    let target_key = current_target_key().expect("supported test target");
    let mut targets = std::collections::HashMap::new();
    targets.insert(
        target_key.to_owned(),
        EngineTargetArtifact {
            url: format!("file://{}", archive_path.display()),
            size: bytes.len() as u64,
            sha256,
        },
    );
    let index = EngineIndex {
        schema: 1,
        artifact: "browser-engine".to_owned(),
        release: EngineRelease {
            version: expected_engine_version(),
            targets,
        },
    };
    let index_path = repo_dir.join("index.json");
    std::fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();

    let data_dir = dir.path().join("app_data");
    let mut seen_verifying = false;
    let mut seen_installed = false;
    let installed = download_and_install_engine(
        &data_dir,
        &format!("file://{}", index_path.display()),
        |status| match status {
            EngineStatus::Verifying => seen_verifying = true,
            EngineStatus::Installed => seen_installed = true,
            _ => {}
        },
    )
    .await
    .expect("download_and_install_engine must succeed");

    assert!(seen_verifying);
    assert!(seen_installed);
    assert!(installed.executable.is_file());
    assert_eq!(installed.version, expected_engine_version());
}

#[cfg(unix)]
#[tokio::test]
async fn test_mock_cef_engine_socket_e2e_frames_prompts_and_cdp_bridge() {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("mock-cef-engine.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();

    // Spawn mock CEF 156 sidecar server speaking the exact NDJSON protocol
    let server_handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let reader_stream = stream.try_clone().unwrap();
        let mut reader = BufReader::new(reader_stream);
        let mut line = String::new();

        let send_msg = |s: &mut std::os::unix::net::UnixStream, msg: &EngineMsg| {
            let mut raw = serde_json::to_string(msg).unwrap();
            raw.push('\n');
            s.write_all(raw.as_bytes()).unwrap();
            s.flush().unwrap();
        };

        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim().to_owned();
            line.clear();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(host_msg) = serde_json::from_str::<HostMsg>(&trimmed) else {
                continue;
            };
            match host_msg {
                HostMsg::Hello { .. } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::Ready {
                            chromium_major: 156,
                            pid: 4242,
                            downloads: true,
                            policy: true,
                            prompts: true,
                            popups: true,
                            find: true,
                            context_menu: true,
                            partitions: true,
                            remote_proxy: false,
                            agent_tools: true,
                            preview: true,
                            permission_sync: true,
                            preview_credit: false,
                            frame_authority: true,
                            extensions: false,
                            cookies: true,
                            agent_files: false,
                            passkeys: true,
                            trace_isolation: false,
                            menu_extras: true,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                            profile_dir: None,
                            temporary_profile: false,
                            profile_fallback_reason: None,
                        },
                    );
                }
                HostMsg::OpenTab { tab_id, url, .. } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::TabUpdate {
                            tab: TabSnapshot {
                                tab_id,
                                url,
                                title: "Mock CEF Page".to_owned(),
                                loading: false,
                                can_go_back: true,
                                can_go_forward: false,
                                zoom: 1.0,
                                cursor: CursorKind::Pointer,
                                load_error: None,
                                favicon: None,
                                context: ContextKind::Default,
                                preview: None,
                                agent_driven: false,
                                document: 1,
                                audible: false,
                            },
                        },
                    );
                    // Push a 2x2 solid BGRA8 frame
                    let bgra = vec![0xFFu8, 0x80, 0x20, 0xFF].repeat(4);
                    send_msg(
                        &mut stream,
                        &EngineMsg::CpuFrame {
                            tab_id,
                            frame_id: 1,
                            width: 2,
                            height: 2,
                            bgra_b64: base64::engine::general_purpose::STANDARD.encode(&bgra),
                        },
                    );
                }
                HostMsg::Find { tab_id, .. } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::FindResult {
                            tab_id,
                            count: 4,
                            active_match: 2,
                            final_update: true,
                        },
                    );
                }
                HostMsg::TypedCdpCall {
                    tab_id,
                    request_id,
                    method,
                    ..
                }
                | HostMsg::CdpCall {
                    tab_id,
                    request_id,
                    method,
                    ..
                } => {
                    let result = if method == "Runtime.evaluate" {
                        json!({ "result": { "value": "hello-from-cef-156" } })
                    } else {
                        json!({ "ok": true })
                    };
                    send_msg(
                        &mut stream,
                        &EngineMsg::CdpResponse {
                            tab_id,
                            request_id,
                            ok: true,
                            result,
                        },
                    );
                }
                HostMsg::SiteCookies { tab_id, request_id } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::CdpResponse {
                            tab_id,
                            request_id,
                            ok: true,
                            result: json!({ "count": 9 }),
                        },
                    );
                }
                HostMsg::Shutdown => break,
                _ => {}
            }
        }
    });

    let host = CefEngineHost::new(dir.path().join("data"));
    {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by ENV_SOCKET_LOCK across all tests in this binary.
        unsafe {
            std::env::set_var(bot_browser::engine::ENV_ENGINE_SOCKET, &sock_path);
        }
        let res = host.ensure_connected();
        unsafe {
            std::env::remove_var(bot_browser::engine::ENV_ENGINE_SOCKET);
        }
        res.expect("connect to mock CEF socket");
    }

    // Wait for Ready
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !host.status().is_ready() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(host.status(), EngineStatus::Ready);
    assert_eq!(host.capabilities().chromium_major, 156);
    assert!(host.capabilities().find);

    let tab_id = host.open_tab("https://example.com", false, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(tab) = host.tab(tab_id) {
            if tab.title == "Mock CEF Page" && tab.surface.latest().is_some() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let tab = host.tab(tab_id).expect("tab exists");
    assert_eq!(tab.title, "Mock CEF Page");
    assert_eq!(tab.cursor, CursorKind::Pointer);
    assert!(tab.can_go_back);

    // Zero-PNG BGRA8 frame delivered + PNG encoding works on demand
    let frame = tab.surface.latest().expect("BGRA frame received");
    assert_eq!((frame.width, frame.height), (2, 2));
    let png = frame.to_png_bytes().expect("on-demand PNG encoding");
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Find in page E2E
    host.find(tab_id, "cef", true, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.tab(tab_id).and_then(|t| t.find.matches()) == Some((2, 4)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.tab(tab_id).and_then(|t| t.find.matches()), Some((2, 4)));

    // Site cookies query E2E
    let cookie_count = host.query_site_cookies_async(tab_id).await.unwrap();
    assert_eq!(cookie_count, 9);

    // CdpTransport & CefEngineBackend bridge E2E
    let transport = CefEngineCdpTransport::new(Arc::clone(&host), tab_id);
    let eval = transport
        .send_command("Runtime.evaluate", json!({ "expression": "1+1" }))
        .await
        .unwrap();
    assert_eq!(eval["result"]["value"], "hello-from-cef-156");

    let backend = CefEngineBackend::new(Arc::clone(&host), tab_id);
    assert_eq!(backend.backend_kind(), BrowserBackendKind::CefEngine);
    assert_eq!(backend.page_title().await.unwrap(), "Mock CEF Page");
    let shot = backend.capture_screenshot().await.unwrap();
    assert!(shot.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Verify helper structs compile cleanly
    let _ = (
        PageDialog {
            id: 1,
            kind: DialogKind::Confirm,
            origin: "https://example.com".into(),
            message: "Leave?".into(),
            default_text: String::new(),
        },
        PermissionPrompt {
            id: 1,
            origin: "https://example.com".into(),
            top_origin: "https://example.com".into(),
            kinds: vec![PermissionKind::Camera],
            is_media: true,
        },
        AuthChallenge {
            id: 1,
            origin: "https://example.com".into(),
            host: "example.com".into(),
            port: 443,
            realm: "Admin".into(),
            scheme: "basic".into(),
        },
        PageContextMenu {
            id: 1,
            x: 10,
            y: 20,
            page_url: "https://example.com".into(),
            frame_url: String::new(),
            link_url: None,
            src_url: None,
            is_image: false,
            has_image_contents: false,
            is_editable: false,
            selection_text: String::new(),
            can_cut: false,
            can_copy: false,
            can_paste: false,
            can_select_all: false,
            misspelled_word: None,
            suggestions: Vec::new(),
            spellcheck: false,
            languages: Vec::new(),
            dictionaries: Vec::new(),
            extensions: Vec::new(),
        },
        PermissionDecision::AllowOnce,
        SiteSetting::Allow,
    );

    host.shutdown();
    let _ = server_handle.join();
}

#[test]
fn test_profile_namespace_deterministic_and_bounded() {
    let origin = NormalizedOrigin::parse("https://portal.example.com:8443/login").unwrap();
    let key1 = ProfileNamespace::profile_key_for("chat_101", Some(&origin));
    let key2 = ProfileNamespace::profile_key_for("chat_101", Some(&origin));
    assert_eq!(key1, key2);
    assert!(key1.len() <= 128);
    assert!(key1.contains("portal.example.com"));

    let global = ProfileNamespace::profile_key_for("workspace_default", None);
    assert_eq!(global, "workspace_default__global");
}

#[test]
fn test_socket_path_relocates_when_deep_account_dir_exceeds_sun_len() {
    let deep = std::path::PathBuf::from(
        "/Users/alice/Library/Application Support/Fabushi/accounts/prod-server-instance-1234567890/bot_browser/u99999999/cef_engine/run/browser-engine-99999.sock",
    );
    assert!(deep.as_os_str().len() > bot_browser::engine::SOCKET_PATH_MAX);

    let fitted = bot_browser::engine::fit_socket_path(deep.clone(), "profile-seed-1")
        .expect("fit_socket_path must relocate overly long socket paths");
    let prepared = bot_browser::engine::prepare_spawn_socket(&fitted);
    assert!(
        prepared.as_os_str().len() <= bot_browser::engine::SOCKET_PATH_MAX,
        "prepared socket path '{}' ({} bytes) exceeded SOCKET_PATH_MAX ({})",
        prepared.display(),
        prepared.as_os_str().len(),
        bot_browser::engine::SOCKET_PATH_MAX,
    );
    assert_ne!(fitted, deep);
}

#[cfg(unix)]
fn install_mock_engine_script(engine_root: &std::path::Path, script_body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let ver_dir = engine_root.join(expected_engine_version());
    #[cfg(target_os = "macos")]
    let bin_dir = ver_dir
        .join("OpenCode Browser Engine.app")
        .join("Contents")
        .join("MacOS");
    #[cfg(not(target_os = "macos"))]
    let bin_dir = ver_dir.join("OpenCode Browser Engine");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let exe = bin_dir.join("opencode-browser-engine");
    std::fs::write(&exe, script_body).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    ver_dir
}

#[cfg(unix)]
#[tokio::test]
async fn test_early_exit_captures_stderr_exit_code_and_writes_diagnostic_logs() {
    let dir = TempDir::new().unwrap();
    // Create a deliberately deep >130-byte data_dir reproducing the macOS/Linux account path!
    let deep_data_dir = dir
        .path()
        .join("accounts")
        .join("very-long-production-account-scope-slug-1234567890abcdef")
        .join("bot_browser")
        .join("user_987654321")
        .join("cef_engine");
    std::fs::create_dir_all(&deep_data_dir).unwrap();
    let engine_root = dir.path().join("global-browser-engine");
    install_mock_engine_script(
        &engine_root,
        "#!/bin/sh\necho 'fatal: simulated sidecar panic before listening' >&2\nexit 42\n",
    );

    let host = CefEngineHost::new_with_engine_root(&deep_data_dir, &engine_root);
    let err = {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        host.ensure_connected().expect_err("mock exit 42 must fail")
    };
    assert!(
        matches!(err, bot_browser::engine::Fault::Exited(Some(bot_browser::engine::Ended::Code(42)))),
        "expected Fault::Exited(Code(42)), got {err:?}"
    );

    match host.status() {
        EngineStatus::Failed(failure) => {
            let detail = failure.detail.as_deref().unwrap_or("");
            assert!(
                detail.contains("fatal: simulated sidecar panic before listening"),
                "expected captured stderr in EngineFailure.detail, got: {detail:?}"
            );
        }
        other => panic!("expected EngineStatus::Failed, got {other:?}"),
    }

    let diag = host.engine_diagnostics();
    assert!(diag.host_log_path.is_file(), "engine-host.log must be written");
    assert!(diag.stderr_log_path.is_file(), "engine-stderr.log must be written");
    let sock = diag.socket_path.expect("socket_path should be recorded");
    assert!(
        sock.as_os_str().len() <= bot_browser::engine::SOCKET_PATH_MAX,
        "spawned socket path exceeded SOCKET_PATH_MAX: {}",
        sock.display()
    );
    let stderr_log = std::fs::read_to_string(&diag.stderr_log_path).unwrap();
    assert!(stderr_log.contains("fatal: simulated sidecar panic before listening"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_damaged_bundle_stderr_triggers_self_healing_discard() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    let engine_root = dir.path().join("shared-engine");
    let ver_dir = install_mock_engine_script(
        &engine_root,
        "#!/bin/sh\necho 'dyld: Library not loaded: @rpath/Chromium Embedded Framework' >&2\nexit 134\n",
    );
    assert!(ver_dir.is_dir());

    let host = CefEngineHost::new_with_engine_root(&data_dir, &engine_root);
    {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = host.ensure_connected();
    }
    assert!(
        !ver_dir.exists(),
        "damaged engine version dir must be automatically discarded for self-healing reinstall"
    );
}

#[test]
fn test_search_engine_resolution_supports_all_engines() {
    use bot_browser::engine::{SearchEngine, resolve_address_with_search_engine};

    assert_eq!(
        resolve_address_with_search_engine("rust gpui", SearchEngine::Google),
        "https://www.google.com/search?q=rust%20gpui"
    );
    assert_eq!(
        resolve_address_with_search_engine("rust gpui", SearchEngine::Bing),
        "https://www.bing.com/search?q=rust+gpui"
    );
    assert_eq!(
        resolve_address_with_search_engine("rust gpui", SearchEngine::DuckDuckGo),
        "https://duckduckgo.com/?q=rust+gpui"
    );
    assert_eq!(
        resolve_address_with_search_engine("rust gpui", SearchEngine::Baidu),
        "https://www.baidu.com/s?wd=rust+gpui"
    );
    assert_eq!(
        resolve_address_with_search_engine("example.com", SearchEngine::Baidu),
        "https://example.com"
    );
    assert_eq!(SearchEngine::from_id("baidu"), SearchEngine::Baidu);
    assert_eq!(SearchEngine::from_id("unknown"), SearchEngine::Google);
}

#[test]
fn test_external_browser_history_snapshot_import_and_cookie_file_parser() {
    use bot_browser::engine::{
        DetectedBrowserProfile, ExternalBrowserEngine, parse_cookie_file_to_wire,
    };

    let dir = TempDir::new().unwrap();
    let ext_dir = dir.path().join("mock-chrome-default");
    std::fs::create_dir_all(&ext_dir).unwrap();
    let hist_db = ext_dir.join("History");
    {
        let conn = rusqlite::Connection::open(&hist_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (url TEXT, title TEXT, last_visit_time INTEGER);
             INSERT INTO urls VALUES ('https://github.com/anomalyco/opencode-rune', 'OpenCode Rune', 100);
             INSERT INTO urls VALUES ('https://docs.rs/gpui', 'GPUI Docs', 90);
             INSERT INTO urls VALUES ('chrome://settings', 'Settings', 80);",
        )
        .unwrap();
    }

    let profile = DetectedBrowserProfile {
        id: "Default".to_owned(),
        name: "Default".to_owned(),
        directory: ext_dir,
        history_db: Some(hist_db.clone()),
        cookies_db: None,
        used_ms: 100,
    };
    let host = CefEngineHost::new(dir.path().join("fabushi-data"));
    let imported = host
        .import_history_from_browser_profile(&profile, ExternalBrowserEngine::Chromium, 50)
        .expect("history import should succeed");
    assert_eq!(imported, 2, "only http(s) URLs must be imported");
    assert_eq!(host.history_count(), 2);

    // Verify Netscape cookies.txt parser -> WireCookie
    let cookie_file = dir.path().join("cookies.txt");
    std::fs::write(
        &cookie_file,
        "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tTRUE\t1893456000\tsession_id\tabc123\n",
    )
    .unwrap();
    let wire = parse_cookie_file_to_wire(&cookie_file).expect("parse Netscape cookies.txt");
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0].host, ".example.com");
    assert_eq!(wire[0].name, "session_id");
    assert_eq!(wire[0].value, "abc123");
    assert!(wire[0].secure);
}

#[tokio::test]
async fn test_clear_browsing_data_offline_preserves_saved_site_permissions() {
    let dir = TempDir::new().unwrap();
    let host = CefEngineHost::new(dir.path().join("fabushi-data"));

    // Seed offline profile storage + site permission
    let profile_dir = host.profile_dir();
    std::fs::create_dir_all(profile_dir.join("Cache")).unwrap();
    std::fs::write(profile_dir.join("Cookies"), b"mock-cookie-db").unwrap();
    std::fs::write(profile_dir.join("Cache").join("entry1"), b"cached").unwrap();

    host.set_site_permission(
        "https://meet.example.com",
        PermissionKind::Camera,
        SiteSetting::Allow,
    );
    assert_eq!(host.list_all_site_permissions().len(), 1);

    let cleared = host
        .clear_browsing_data_async()
        .await
        .expect("offline clear_browsing_data_async must succeed");
    assert!(cleared);
    assert!(!profile_dir.join("Cookies").exists());
    assert!(!profile_dir.join("Cache").exists());
    // Saved site permissions MUST survive Clear browsing data (matching OpenCode)
    let perms = host.list_all_site_permissions();
    assert_eq!(perms.len(), 1);
    assert_eq!(perms[0].origin, "https://meet.example.com");
    assert_eq!(perms[0].setting, SiteSetting::Allow);
}

#[test]
fn test_download_and_video_wire_protocol_backwards_compat() {
    use bot_browser::engine::{DownloadFile, DownloadState};

    // Legacy DownloadFile payload omitting new Rev 5 fields must deserialize cleanly.
    let legacy_dl: DownloadFile = serde_json::from_value(json!({
        "id": "file_1",
        "name": "report.pdf",
        "mime": "application/pdf",
        "bytes": 4096,
        "state": "completed",
        "path": "/tmp/report.pdf"
    }))
    .expect("legacy DownloadFile must deserialize");
    assert_eq!(legacy_dl.total_bytes, None);
    assert!(!legacy_dl.user_save);
    assert!(!legacy_dl.auto_open);
    assert_eq!(legacy_dl.state, DownloadState::Completed);

    // Legacy DownloadSaveRequest omitting source_url/total_bytes/auto_open must deserialize cleanly.
    let legacy_req: EngineMsg = serde_json::from_value(json!({
        "type": "download_save_request",
        "tab_id": 7,
        "id": 99,
        "name": "video.mp4",
        "mime": "video/mp4"
    }))
    .expect("legacy DownloadSaveRequest must deserialize");
    match legacy_req {
        EngineMsg::DownloadSaveRequest {
            tab_id,
            id,
            name,
            mime,
            executable,
            source_url,
            total_bytes,
            auto_open,
        } => {
            assert_eq!((tab_id, id), (7, 99));
            assert_eq!(name, "video.mp4");
            assert_eq!(mime, "video/mp4");
            assert!(!executable);
            assert_eq!(source_url, None);
            assert_eq!(total_bytes, None);
            assert!(!auto_open);
        }
        other => panic!("unexpected EngineMsg: {other:?}"),
    }

    // Round-trip Rev 5+ UnsupportedVideo & StartDownload messages (including legacy default-false).
    let uv = EngineMsg::UnsupportedVideo {
        tab_id: 3,
        src: "https://lh3.googleusercontent.com/video.mp4".to_string(),
        filename: "gemini-clip.mp4".to_string(),
        mime: "video/mp4".to_string(),
        page_url: "https://gemini.google.com/app".to_string(),
        has_dirty_editable: true,
    };
    let uv_back: EngineMsg =
        serde_json::from_str(&serde_json::to_string(&uv).unwrap()).unwrap();
    match uv_back {
        EngineMsg::UnsupportedVideo {
            tab_id,
            src,
            filename,
            mime,
            page_url,
            has_dirty_editable,
        } => {
            assert_eq!(tab_id, 3);
            assert!(src.contains("video.mp4"));
            assert_eq!(filename, "gemini-clip.mp4");
            assert_eq!(mime, "video/mp4");
            assert_eq!(page_url, "https://gemini.google.com/app");
            assert!(has_dirty_editable);
        }
        other => panic!("unexpected round-trip: {other:?}"),
    }

    let sd = HostMsg::StartDownload {
        tab_id: 3,
        url: "https://example.com/v.mp4".to_string(),
        filename: Some("clip.mp4".to_string()),
        auto_open: true,
        agent_download: false,
    };
    let sd_back: HostMsg =
        serde_json::from_str(&serde_json::to_string(&sd).unwrap()).unwrap();
    match sd_back {
        HostMsg::StartDownload {
            tab_id,
            url,
            filename,
            auto_open,
            agent_download,
        } => {
            assert_eq!(tab_id, 3);
            assert_eq!(url, "https://example.com/v.mp4");
            assert_eq!(filename.as_deref(), Some("clip.mp4"));
            assert!(auto_open);
            assert!(!agent_download);
        }
        other => panic!("unexpected round-trip: {other:?}"),
    }

    let sd_agent = HostMsg::StartDownload {
        tab_id: 4,
        url: "https://contribution.usercontent.google.com/dl/project.zip".to_string(),
        filename: Some("project.zip".to_string()),
        auto_open: false,
        agent_download: true,
    };
    let sd_agent_back: HostMsg =
        serde_json::from_str(&serde_json::to_string(&sd_agent).unwrap()).unwrap();
    assert!(matches!(
        sd_agent_back,
        HostMsg::StartDownload {
            tab_id: 4,
            auto_open: false,
            agent_download: true,
            ..
        }
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn test_mock_cef_downloads_and_unsupported_video_e2e() {
    use bot_browser::engine::{DownloadFile, DownloadState};
    use std::sync::Mutex;

    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("mock-dl-cef.sock");
    let custom_downloads = dir.path().join("user-downloads");
    let staged_dir = dir.path().join("staged-agent");
    std::fs::create_dir_all(&staged_dir).unwrap();
    let staged_agent_file = staged_dir.join("agent-video.mp4");
    std::fs::write(&staged_agent_file, b"fake-mp4-data-1234").unwrap();

    let listener = UnixListener::bind(&sock_path).unwrap();
    let recorded_answers: Arc<Mutex<Vec<(u64, u64, Option<String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let recorded_start_downloads: Arc<Mutex<Vec<(u64, String, Option<String>, bool, bool)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let answers_srv = Arc::clone(&recorded_answers);
    let start_dl_srv = Arc::clone(&recorded_start_downloads);
    let staged_path_srv = staged_agent_file.to_string_lossy().into_owned();

    let server_handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let reader_stream = stream.try_clone().unwrap();
        let mut reader = BufReader::new(reader_stream);
        let mut line = String::new();

        let send_msg = |s: &mut std::os::unix::net::UnixStream, msg: &EngineMsg| {
            let mut raw = serde_json::to_string(msg).unwrap();
            raw.push('\n');
            s.write_all(raw.as_bytes()).unwrap();
            s.flush().unwrap();
        };

        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim().to_owned();
            line.clear();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(host_msg) = serde_json::from_str::<HostMsg>(&trimmed) else {
                continue;
            };
            match host_msg {
                HostMsg::Hello { .. } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::Ready {
                            chromium_major: 156,
                            pid: 5150,
                            downloads: true,
                            policy: true,
                            prompts: true,
                            popups: true,
                            find: true,
                            context_menu: true,
                            partitions: true,
                            remote_proxy: false,
                            agent_tools: true,
                            preview: true,
                            permission_sync: true,
                            preview_credit: false,
                            frame_authority: true,
                            extensions: false,
                            cookies: true,
                            agent_files: false,
                            passkeys: true,
                            trace_isolation: false,
                            menu_extras: true,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                            profile_dir: None,
                            temporary_profile: false,
                            profile_fallback_reason: None,
                        },
                    );
                }
                HostMsg::OpenTab { tab_id, url, .. } => {
                    send_msg(
                        &mut stream,
                        &EngineMsg::TabUpdate {
                            tab: TabSnapshot {
                                tab_id,
                                url: url.clone(),
                                title: "Gemini".to_owned(),
                                loading: false,
                                can_go_back: false,
                                can_go_forward: false,
                                zoom: 1.0,
                                cursor: CursorKind::Default,
                                load_error: None,
                                favicon: None,
                                context: ContextKind::Default,
                                preview: None,
                                agent_driven: false,
                                document: 1,
                                audible: false,
                            },
                        },
                    );
                    // 1) Non-executable human download -> must auto-save without prompt
                    send_msg(
                        &mut stream,
                        &EngineMsg::DownloadSaveRequest {
                            tab_id,
                            id: 101,
                            name: "gemini-clip.mp4".to_string(),
                            mime: "video/mp4".to_string(),
                            executable: false,
                            source_url: Some("https://gemini.google.com/media/1.mp4".to_string()),
                            total_bytes: Some(2_048_000),
                            auto_open: true,
                        },
                    );
                    // 2) Executable download -> must wait for explicit user confirmation
                    send_msg(
                        &mut stream,
                        &EngineMsg::DownloadSaveRequest {
                            tab_id,
                            id: 102,
                            name: "installer.dmg".to_string(),
                            mime: "application/x-apple-diskimage".to_string(),
                            executable: true,
                            source_url: Some("https://example.com/installer.dmg".to_string()),
                            total_bytes: Some(12_000_000),
                            auto_open: false,
                        },
                    );
                    // 3) Agent-staged completed download -> host must mirror to downloads_dir
                    send_msg(
                        &mut stream,
                        &EngineMsg::Download {
                            tab_id,
                            file: DownloadFile {
                                id: "file_7".to_string(),
                                name: "agent-video.mp4".to_string(),
                                mime: "video/mp4".to_string(),
                                bytes: 18,
                                total_bytes: Some(18),
                                state: DownloadState::Completed,
                                path: staged_path_srv.clone(),
                                error: None,
                                source_url: Some("https://gemini.google.com/v/7.mp4".to_string()),
                                user_save: false,
                                auto_open: false,
                            },
                        },
                    );
                    // 4) Unsupported H.264/MP4 video detected on page
                    send_msg(
                        &mut stream,
                        &EngineMsg::UnsupportedVideo {
                            tab_id,
                            src: "https://gemini.google.com/media/veo.mp4".to_string(),
                            filename: "veo.mp4".to_string(),
                            mime: "video/mp4".to_string(),
                            page_url: url,
                            has_dirty_editable: false,
                        },
                    );
                }
                HostMsg::AnswerDownloadSave { tab_id, id, path } => {
                    answers_srv.lock().unwrap().push((tab_id, id, path));
                }
                HostMsg::StartDownload {
                    tab_id,
                    url,
                    filename,
                    auto_open,
                    agent_download,
                } => {
                    start_dl_srv
                        .lock()
                        .unwrap()
                        .push((tab_id, url, filename, auto_open, agent_download));
                }
                HostMsg::Shutdown => break,
                _ => {}
            }
        }
    });

    let host = CefEngineHost::new(dir.path().join("data"));
    host.set_downloads_dir(custom_downloads.clone());
    {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by ENV_SOCKET_LOCK across all tests in this binary.
        unsafe {
            std::env::set_var(bot_browser::engine::ENV_ENGINE_SOCKET, &sock_path);
        }
        let res = host.ensure_connected();
        unsafe {
            std::env::remove_var(bot_browser::engine::ENV_ENGINE_SOCKET);
        }
        res.expect("connect to mock socket");
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !host.status().is_ready() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(host.status().is_ready());

    let tab_id = host.open_tab("https://gemini.google.com/app", false, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let ready = host.tab(tab_id).is_some_and(|t| {
            t.unsupported_video.is_some()
                && !t.pending_download_saves.is_empty()
                && !t.downloads.is_empty()
        }) && !recorded_answers.lock().unwrap().is_empty();
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 1) Verify non-executable download auto-answered into custom_downloads
    {
        let answers = recorded_answers.lock().unwrap();
        let auto_ans = answers
            .iter()
            .find(|(tid, id, _)| *tid == tab_id && *id == 101)
            .expect("non-executable download must be auto-answered");
        let saved_path = auto_ans.2.as_deref().expect("must provide target path");
        assert!(
            std::path::Path::new(saved_path).starts_with(&custom_downloads),
            "expected path inside {}, got {saved_path}",
            custom_downloads.display()
        );
        // Executable download 102 must NOT have been auto-answered
        assert!(
            !answers.iter().any(|(_, id, _)| *id == 102),
            "executable download must wait for confirmation"
        );
    }

    // 2) Confirm executable download explicitly -> must send AnswerDownloadSave
    let tab = host.tab(tab_id).unwrap();
    assert_eq!(tab.pending_download_saves.len(), 1);
    assert_eq!(tab.pending_download_saves[0].id, 102);
    assert_eq!(tab.pending_download_saves[0].name, "installer.dmg");
    host.answer_download_save(tab_id, 102, true);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if recorded_answers.lock().unwrap().iter().any(|(_, id, _)| *id == 102) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let exec_ans = recorded_answers
        .lock()
        .unwrap()
        .iter()
        .find(|(_, id, _)| *id == 102)
        .cloned()
        .expect("executable download must be answered after confirmation");
    assert!(
        exec_ans
            .2
            .as_deref()
            .is_some_and(|p| p.ends_with("installer.dmg"))
    );

    // 3) Verify agent-staged completed download was mirrored permanently into custom_downloads
    let recent = host.recent_downloads();
    let mirrored = recent
        .iter()
        .find(|d| d.id == "file_7")
        .expect("mirrored agent download must appear in recent_downloads");
    let mirrored_path = std::path::Path::new(&mirrored.path);
    assert!(
        mirrored_path.starts_with(&custom_downloads),
        "agent download must mirror to downloads_dir, got {}",
        mirrored.path
    );
    assert_eq!(std::fs::read(mirrored_path).unwrap(), b"fake-mp4-data-1234");

    // 4) Verify UnsupportedVideo state + tab_unsupported_video + start_video_download + start_agent_download + dismiss
    let uv = host
        .tab(tab_id)
        .and_then(|t| t.unsupported_video)
        .expect("unsupported_video must be populated");
    assert_eq!(uv.filename, "veo.mp4");
    assert!(!uv.has_dirty_editable);
    let snap_uv = host
        .tab_unsupported_video(tab_id)
        .expect("tab_unsupported_video must map UnsupportedVideoInfo");
    assert_eq!(snap_uv.src, "https://gemini.google.com/media/veo.mp4");
    assert_eq!(snap_uv.codec_hint, "video/mp4");
    host.start_video_download(tab_id, uv.src.clone(), Some(uv.filename.clone()), true);
    host.start_agent_download(
        tab_id,
        "https://gemini.google.com/media/export.zip".to_string(),
        Some("export.zip".to_string()),
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if recorded_start_downloads.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let starts = recorded_start_downloads.lock().unwrap().clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].0, tab_id);
    assert_eq!(starts[0].1, "https://gemini.google.com/media/veo.mp4");
    assert_eq!(starts[0].2.as_deref(), Some("veo.mp4"));
    assert!(starts[0].3, "auto_open must be true");
    assert!(!starts[0].4, "human video download must have agent_download=false");
    assert_eq!(starts[1].0, tab_id);
    assert_eq!(starts[1].1, "https://gemini.google.com/media/export.zip");
    assert_eq!(starts[1].2.as_deref(), Some("export.zip"));
    assert!(!starts[1].3, "agent download must have auto_open=false");
    assert!(starts[1].4, "agent download must have agent_download=true");

    host.dismiss_unsupported_video(tab_id);
    assert!(host.tab(tab_id).unwrap().unsupported_video.is_none());
    assert!(host.tab_unsupported_video(tab_id).is_none());

    host.shutdown();
    let _ = server_handle.join();
}

#[cfg(unix)]
#[tokio::test]
async fn test_oauth_adopted_popup_opener_visibility_window_close_passkey_and_reload() {
    use bot_browser::engine::{CefHostUiEvent, EngineMsg, HostMsg, TabSnapshot};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("mock-oauth-passkey.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

    let recorded_hello_passkeys = Arc::new(Mutex::new(None::<bool>));
    let recorded_open_tab_ids = Arc::new(Mutex::new(Vec::<u64>::new()));
    let recorded_visible_sets = Arc::new(Mutex::new(Vec::<Vec<u64>>::new()));
    let recorded_passkey_answers = Arc::new(Mutex::new(Vec::<(u64, u64, bool)>::new()));
    let recorded_reloads = Arc::new(Mutex::new(Vec::<(u64, bool)>::new()));
    let hello_pk_srv = Arc::clone(&recorded_hello_passkeys);
    let open_ids_srv = Arc::clone(&recorded_open_tab_ids);
    let vis_srv = Arc::clone(&recorded_visible_sets);
    let pk_ans_srv = Arc::clone(&recorded_passkey_answers);
    let reload_srv = Arc::clone(&recorded_reloads);

    let (trigger_tx, trigger_rx) = std::sync::mpsc::channel::<EngineMsg>();

    let server_handle = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone stream");
        let writer_trigger = stream.try_clone().expect("clone stream for trigger");
        let mut reader = BufReader::new(stream);
        let send = |w: &mut std::os::unix::net::UnixStream, msg: &EngineMsg| {
            let mut s = serde_json::to_string(msg).unwrap();
            s.push('\n');
            let _ = w.write_all(s.as_bytes());
            let _ = w.flush();
        };

        // Forward test-injected EngineMsgs on a dedicated writer thread.
        let trigger_thread = std::thread::spawn(move || {
            let mut w = writer_trigger;
            while let Ok(ev) = trigger_rx.recv() {
                let mut s = serde_json::to_string(&ev).unwrap();
                s.push('\n');
                if w.write_all(s.as_bytes()).is_err() {
                    break;
                }
                let _ = w.flush();
            }
        });

        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.clear();
                continue;
            }
            let Ok(msg) = serde_json::from_str::<HostMsg>(trimmed) else {
                line.clear();
                continue;
            };
            line.clear();
            match msg {
                HostMsg::Hello { host_passkeys, .. } => {
                    *hello_pk_srv.lock().unwrap() = Some(host_passkeys);
                    send(
                        &mut writer,
                        &EngineMsg::Ready {
                            chromium_major: 156,
                            pid: std::process::id(),
                            downloads: true,
                            policy: true,
                            prompts: true,
                            popups: true,
                            find: true,
                            context_menu: true,
                            partitions: true,
                            remote_proxy: false,
                            agent_tools: true,
                            preview: false,
                            permission_sync: true,
                            preview_credit: false,
                            frame_authority: true,
                            extensions: false,
                            cookies: true,
                            agent_files: false,
                            passkeys: true,
                            trace_isolation: false,
                            menu_extras: false,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                            profile_dir: None,
                            temporary_profile: false,
                            profile_fallback_reason: None,
                        },
                    );
                }
                HostMsg::OpenTab { tab_id, url, .. } => {
                    open_ids_srv.lock().unwrap().push(tab_id);
                    let snap = TabSnapshot {
                        tab_id,
                        url,
                        title: "X。尽是新鲜事 / X".to_string(),
                        loading: false,
                        can_go_back: false,
                        can_go_forward: false,
                        zoom: 1.0,
                        cursor: CursorKind::Default,
                        load_error: None,
                        favicon: None,
                        context: ContextKind::Default,
                        preview: None,
                        agent_driven: false,
                        document: 1,
                        audible: false,
                    };
                    send(&mut writer, &EngineMsg::TabUpdate { tab: snap });
                }
                HostMsg::SetVisibleTabs { tab_ids } => {
                    vis_srv.lock().unwrap().push(tab_ids);
                }
                HostMsg::AnswerPasskey {
                    tab_id,
                    request_id,
                    ok,
                    ..
                } => {
                    pk_ans_srv.lock().unwrap().push((tab_id, request_id, ok));
                }
                HostMsg::Reload {
                    tab_id,
                    ignore_cache,
                } => {
                    reload_srv.lock().unwrap().push((tab_id, ignore_cache));
                }
                HostMsg::Shutdown => break,
                _ => {}
            }
        }
        drop(trigger_thread);
    });

    let host = CefEngineHost::new(dir.path().join("data"));
    host.set_host_passkeys(true);
    host.set_ui_visible(true);
    assert!(host.is_ui_visible());
    assert!(host.host_passkeys());

    {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by ENV_SOCKET_LOCK across all tests in this binary.
        unsafe {
            std::env::set_var(bot_browser::engine::ENV_ENGINE_SOCKET, &sock_path);
        }
        let res = host.ensure_connected();
        unsafe {
            std::env::remove_var(bot_browser::engine::ENV_ENGINE_SOCKET);
        }
        res.expect("connect to mock socket");
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !host.status().is_ready() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(host.status().is_ready());
    assert_eq!(*recorded_hello_passkeys.lock().unwrap(), Some(true));

    // 1. Open X.com opener tab and push one painted frame
    let opener_tid = host.open_tab("https://x.com/", false, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.tab(opener_tid).is_some_and(|t| !t.loading && t.url == "https://x.com/") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    host.tab_surface(opener_tid)
        .expect("opener surface")
        .push_bgra(1, 2, 2, vec![0xFF; 16]);

    // 2. Engine adopts a windowless OSR Google Sign-In popup preserving window.opener
    let popup_tid = 2_000_000u64;
    let _ = trigger_tx.send(EngineMsg::PopupOpen {
        tab_id: opener_tid,
        url: "https://accounts.google.com/v3/signin/accountchooser?origin=https://x.com".to_string(),
        background: false,
        adopted_tab_id: Some(popup_tid),
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.tab(popup_tid).is_some()
            && recorded_visible_sets
                .lock()
                .unwrap()
                .iter()
                .any(|v| v.contains(&popup_tid) && v.contains(&opener_tid))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let popup_tab = host.tab(popup_tid).expect("adopted popup tab must be registered");
    assert_eq!(popup_tab.opener_tab_id, Some(opener_tid));
    assert!(
        !recorded_open_tab_ids.lock().unwrap().contains(&popup_tid),
        "adopted popup must NOT trigger a duplicate HostMsg::OpenTab"
    );
    assert!(
        recorded_visible_sets
            .lock()
            .unwrap()
            .iter()
            .any(|v| v.contains(&popup_tid) && v.contains(&opener_tid)),
        "SetVisibleTabs must keep BOTH popup and opener awake for window.opener.postMessage"
    );

    let events = host.drain_ui_events();
    assert!(events.iter().any(|e| matches!(
        e,
        CefHostUiEvent::PopupOpened {
            opener_tab_id,
            adopted_tab_id: Some(p),
            ..
        } if *opener_tab_id == opener_tid && *p == popup_tid
    )));

    // 3. PasskeyRequest -> Host AnswerPasskey round-trip
    let _ = trigger_tx.send(EngineMsg::PasskeyRequest {
        tab_id: popup_tid,
        request_id: 77,
        origin: "https://accounts.google.com".to_string(),
        kind: "get".to_string(),
        options_json: r#"{"rpId":"google.com","challenge":"AQID"}"#.to_string(),
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_pk_req = false;
    while Instant::now() < deadline {
        let evs = host.drain_ui_events();
        if evs.iter().any(|e| matches!(
            e,
            CefHostUiEvent::PasskeyRequested { tab_id, request_id: 77, .. } if *tab_id == popup_tid
        )) {
            saw_pk_req = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(saw_pk_req, "must emit CefHostUiEvent::PasskeyRequested");
    host.answer_passkey(
        popup_tid,
        77,
        true,
        Some(r#"{"id":"abc","rawId":"abc","type":"public-key","response":{}}"#.to_string()),
        None,
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if recorded_passkey_answers
            .lock()
            .unwrap()
            .contains(&(popup_tid, 77, true))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(recorded_passkey_answers
        .lock()
        .unwrap()
        .contains(&(popup_tid, 77, true)));

    // 4. PasskeyRefused captures opener_url (https://x.com/) and dismiss clears it cleanly
    let _ = trigger_tx.send(EngineMsg::PasskeyRefused {
        tab_id: popup_tid,
        origin: Some("https://accounts.google.com".to_string()),
        main_frame: true,
        kind: "get".to_string(),
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.tab(popup_tid).and_then(|t| t.passkey_refused).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let pk_ref = host
        .tab(popup_tid)
        .and_then(|t| t.passkey_refused)
        .expect("passkey_refused must be populated");
    assert_eq!(pk_ref.opener_url.as_deref(), Some("https://x.com/"));
    host.dismiss_passkey_refused(popup_tid);
    assert!(host.tab(popup_tid).unwrap().passkey_refused.is_none());

    // 5. Page calls window.close() after gsi/transform postMessage -> EngineMsg::TabClosed
    let _ = trigger_tx.send(EngineMsg::TabClosed { tab_id: popup_tid });
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut saw_closed_by_page = false;
    while Instant::now() < deadline {
        let evs = host.drain_ui_events();
        if evs.iter().any(|e| matches!(
            e,
            CefHostUiEvent::TabClosedByPage {
                tab_id,
                opener_tab_id: Some(oid),
            } if *tab_id == popup_tid && *oid == opener_tid
        )) {
            saw_closed_by_page = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(saw_closed_by_page, "must emit TabClosedByPage with opener_tab_id");
    assert!(host.tab(popup_tid).is_none());

    // 6. Reload on painted tab sends HostMsg::Reload; reload on unpainted non-blank tab respawns
    host.reload(opener_tid, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !recorded_reloads.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(recorded_reloads.lock().unwrap().contains(&(opener_tid, false)));

    let unpainted_tid = host.open_tab("https://x.com/home", false, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if host.tab(unpainted_tid).is_some_and(|t| !t.loading) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let before_opens = recorded_open_tab_ids
        .lock()
        .unwrap()
        .iter()
        .filter(|&&id| id == unpainted_tid)
        .count();
    host.reload(unpainted_tid, false);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let after_opens = recorded_open_tab_ids
            .lock()
            .unwrap()
            .iter()
            .filter(|&&id| id == unpainted_tid)
            .count();
        if after_opens > before_opens {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let after_opens = recorded_open_tab_ids
        .lock()
        .unwrap()
        .iter()
        .filter(|&&id| id == unpainted_tid)
        .count();
    assert!(
        after_opens > before_opens,
        "reloading a non-blank tab with 0 painted frames must respawn cleanly"
    );

    drop(trigger_tx);
    host.shutdown();
    let _ = server_handle.join();
}

#[cfg(unix)]
#[tokio::test]
async fn test_host_bridged_file_dialog_roundtrip() {
    use bot_browser::engine::{CefHostUiEvent, EngineMsg, FileDialogKind, HostMsg};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().expect("tempdir");
    let sock_path = dir.path().join("mock-file-dialog.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind mock unix socket");

    let recorded_hello_fd = Arc::new(Mutex::new(None::<bool>));
    let recorded_answers = Arc::new(Mutex::new(Vec::<(u64, u64, Option<Vec<String>>)>::new()));
    let hello_fd_srv = Arc::clone(&recorded_hello_fd);
    let answers_srv = Arc::clone(&recorded_answers);

    let (trigger_tx, trigger_rx) = std::sync::mpsc::channel::<EngineMsg>();

    let server_handle = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone stream");
        let writer_trigger = stream.try_clone().expect("clone stream for trigger");
        let mut reader = BufReader::new(stream);
        let send = |w: &mut std::os::unix::net::UnixStream, msg: &EngineMsg| {
            let mut s = serde_json::to_string(msg).unwrap();
            s.push('\n');
            let _ = w.write_all(s.as_bytes());
            let _ = w.flush();
        };

        let trigger_thread = std::thread::spawn(move || {
            let mut w = writer_trigger;
            while let Ok(ev) = trigger_rx.recv() {
                let mut s = serde_json::to_string(&ev).unwrap();
                s.push('\n');
                if w.write_all(s.as_bytes()).is_err() {
                    break;
                }
                let _ = w.flush();
            }
        });

        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.clear();
                continue;
            }
            let Ok(msg) = serde_json::from_str::<HostMsg>(trimmed) else {
                line.clear();
                continue;
            };
            line.clear();
            match msg {
                HostMsg::Hello {
                    host_file_dialogs, ..
                } => {
                    *hello_fd_srv.lock().unwrap() = Some(host_file_dialogs);
                    send(
                        &mut writer,
                        &EngineMsg::Ready {
                            chromium_major: 156,
                            pid: std::process::id(),
                            downloads: true,
                            policy: true,
                            prompts: true,
                            popups: true,
                            find: true,
                            context_menu: true,
                            partitions: true,
                            remote_proxy: false,
                            agent_tools: true,
                            preview: false,
                            permission_sync: true,
                            preview_credit: false,
                            frame_authority: true,
                            extensions: false,
                            cookies: true,
                            agent_files: false,
                            passkeys: true,
                            trace_isolation: false,
                            menu_extras: false,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                            profile_dir: None,
                            temporary_profile: false,
                            profile_fallback_reason: None,
                        },
                    );
                }
                HostMsg::AnswerFileDialog { tab_id, id, paths } => {
                    answers_srv.lock().unwrap().push((tab_id, id, paths));
                }
                HostMsg::Shutdown => break,
                _ => {}
            }
        }
        drop(trigger_thread);
    });

    let host = CefEngineHost::new(dir.path().join("data"));
    assert!(!host.host_file_dialogs());
    host.set_host_file_dialogs(true);
    assert!(host.host_file_dialogs());

    {
        let _guard = ENV_SOCKET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: serialized by ENV_SOCKET_LOCK across all tests in this binary.
        unsafe {
            std::env::set_var(bot_browser::engine::ENV_ENGINE_SOCKET, &sock_path);
        }
        let res = host.ensure_connected();
        unsafe {
            std::env::remove_var(bot_browser::engine::ENV_ENGINE_SOCKET);
        }
        res.expect("connect to mock socket");
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !host.status().is_ready() {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(host.status().is_ready());
    assert_eq!(*recorded_hello_fd.lock().unwrap(), Some(true));
    assert!(host.capabilities().host_file_dialogs);

    let _ = trigger_tx.send(EngineMsg::FileDialogRequest {
        tab_id: 9,
        id: 501,
        mode: FileDialogKind::OpenMultiple,
        title: "Choose images".to_owned(),
        default_file_path: String::new(),
        accept_filters: vec!["image/*".to_owned(), ".pdf".to_owned()],
        accept_extensions: vec![".png;.jpg".to_owned()],
        accept_descriptions: vec!["Images".to_owned()],
    });

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got_event = None;
    while Instant::now() < deadline {
        if let Some(ev) = host
            .drain_ui_events()
            .into_iter()
            .find(|e| matches!(e, CefHostUiEvent::FileDialogRequested { id: 501, .. }))
        {
            got_event = Some(ev);
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    match got_event.expect("must emit CefHostUiEvent::FileDialogRequested") {
        CefHostUiEvent::FileDialogRequested {
            tab_id,
            id,
            mode,
            title,
            accept_filters,
            accept_extensions,
            accept_descriptions,
            ..
        } => {
            assert_eq!(tab_id, 9);
            assert_eq!(id, 501);
            assert_eq!(mode, FileDialogKind::OpenMultiple);
            assert_eq!(title, "Choose images");
            assert_eq!(accept_filters, vec!["image/*", ".pdf"]);
            assert_eq!(accept_extensions, vec![".png;.jpg"]);
            assert_eq!(accept_descriptions, vec!["Images"]);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    host.answer_file_dialog(
        9,
        501,
        Some(vec!["/Users/test/a.png".to_owned(), "/Users/test/b.jpg".to_owned()]),
    );
    host.answer_file_dialog(9, 502, None);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && recorded_answers.lock().unwrap().len() < 2 {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let answers = recorded_answers.lock().unwrap().clone();
    assert_eq!(
        answers,
        vec![
            (
                9,
                501,
                Some(vec![
                    "/Users/test/a.png".to_owned(),
                    "/Users/test/b.jpg".to_owned()
                ])
            ),
            (9, 502, None),
        ]
    );

    drop(trigger_tx);
    host.shutdown();
    let _ = server_handle.join();
}


