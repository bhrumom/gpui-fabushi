//! Integration & Stress Test Suite for Swipe Feed Performance (`SP-M2`, `SP-F04..SP-F11`).
//!
//! Verifies:
//! - 1200ms stabilization + >=35 FPS health gate + 1-deep prewarm depth + 6s/error deadlock release
//! - Fixed 4-tab CEF / WK recycler pool (`recycle_outside` + `take_recycled_handle`) with zero
//!   loopback tab destructions across 25+ swipes while tearing down isolated `HostedUrl` tabs
//! - `ImmersiveFeedItem::stage_slug()` parity with `fabushi_harness::scenes::sanitize_scene_slug`
//! - Fast verified single-entry `.fapp` cover extraction + cryptographic tamper rejection
//! - Trackpad inertia cooldown + immediate direction reversal physics
//! - Headless GPUI `ScenesWorkspace` 60-swipe + reversal latency percentiles (`p50 < 0.5ms`,
//!   `p95 < 2.0ms`, `p99 < 5.0ms`), real pool/cache leak bounds, and zero loopback `CloseTab` IPC
//! - Headless GPUI `ScenesWorkspace` 100-frame `render_workspace_tree` / `window.draw` budget
//! - Zero redundant idle `cx.notify()` invalidations & 5-FPS bucket telemetry deduplication
//! - `CefEngineSurface` `swipe_browse_passthrough`, `set_tab_id` viewport guard, and `set_palette` no-op guard

use std::time::{Duration, Instant};

use fabushi_harness::scenes::{
    SceneBridgeEvent, SceneBridgeEventKind, SceneInteractionMode, sanitize_scene_slug,
};
use gpui_telegram_desktop::views::scenes::{
    ImmersiveAuthorInfo, ImmersiveFeedItem, ImmersiveItemPayload, LiveStagePool,
    MAX_BACKGROUND_PREWARM_DEPTH, MAX_LIVE_POOL_SLOTS, PREWARM_FPS_HEALTH_THRESHOLD,
    PREWARM_STABILIZE_DELAY_MS, PREWARM_TIMEOUT_MS, PREWARM_WARM_PROMOTION_DELAY_MS,
    PooledSlotMeta, PublishSceneDraft, RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS, ScenesPerfAuditSnapshot,
    SwipeSpringTransition, SwipeWheelController, encode_bgra_snapshot_to_poster_jpeg,
    extract_verified_fapp_cover_bytes, is_fps_gated_prewarm_eligible,
};
use gpui_telegram_proto::miniapp_package_contracts::{
    AppDistributionKind, CameraTourMode, CameraTourSpec, InteractiveAssetKind,
    InteractivePluginSpec, InteractiveRenderEngine,
};

fn sample_author() -> ImmersiveAuthorInfo {
    ImmersiveAuthorInfo {
        actor_id: "bot:9001".to_string(),
        is_bot: true,
        bot_id: Some(9001),
        display_name: "Fabushi Studio".to_string(),
        handle: "@fabushi_studio".to_string(),
        avatar_seed: "bot:9001".to_string(),
        avatar_shape: None,
        avatar_color: "#6366F1".to_string(),
        avatar_url: None,
    }
}

fn sample_plugin(
    app_id: &str,
    slug: &str,
    title: &str,
    rank: u32,
    asset_kind: InteractiveAssetKind,
    hosted_url: Option<&str>,
) -> ImmersiveFeedItem {
    let is_hosted = hosted_url.is_some();
    ImmersiveFeedItem {
        id: app_id.to_string(),
        title: title.to_string(),
        description: format!("Description for {title}"),
        tags: vec!["3d".to_string()],
        author: sample_author(),
        likes_count: 10,
        comments_count: 2,
        bookmarks_count: 1,
        is_liked: false,
        is_bookmarked: false,
        created_at: 1_770_000_000_000 + i64::from(rank),
        payload: ImmersiveItemPayload::UiPlugin {
            app_id: app_id.to_string(),
            slug: slug.to_string(),
            version: "1.0.0".to_string(),
            category: if asset_kind.is_game() {
                "game".to_string()
            } else {
                "scene3d".to_string()
            },
            icon_emoji: None,
            distribution_kind: if is_hosted {
                AppDistributionKind::HostedUrl
            } else {
                AppDistributionKind::FappBundle
            },
            launch_url: hosted_url.map(ToString::to_string),
            download_url: (!is_hosted).then(|| format!("https://example.invalid/{app_id}.fapp")),
            local_fapp_path: None,
            installed: !is_hosted,
            featured_rank: Some(rank),
            interactive: Some(InteractivePluginSpec {
                has_ui: true,
                swipe_feed_eligible: true,
                asset_kind,
                render_engine: if asset_kind.is_game() {
                    InteractiveRenderEngine::Canvas2d
                } else {
                    InteractiveRenderEngine::ThreeJs
                },
                offline_ready: !is_hosted,
                tour: (!asset_kind.is_game()).then(|| CameraTourSpec {
                    supported: true,
                    auto_play_on_feed: true,
                    duration_secs: Some(60.0),
                    loops: true,
                    mode: CameraTourMode::DirectorApi,
                    ..Default::default()
                }),
                ..Default::default()
            }),
        },
    }
}

#[test]
fn prewarm_1200ms_fps_gate_1deep_depth_and_watchdog_failure_recovery() {
    assert!(PREWARM_STABILIZE_DELAY_MS >= 1200);
    assert!(PREWARM_WARM_PROMOTION_DELAY_MS >= 1200);
    assert!(PREWARM_FPS_HEALTH_THRESHOLD >= 35);
    assert_eq!(MAX_BACKGROUND_PREWARM_DEPTH, 1);
    assert_eq!(PREWARM_TIMEOUT_MS, 6_000);
    assert_eq!(RAPID_SWIPE_COLD_NAV_DEBOUNCE_MS, 140);

    // Reject below 1200ms or below 35 FPS or when occluded/cold.
    assert!(!is_fps_gated_prewarm_eligible(true, false, 1199, Some(60)));
    assert!(!is_fps_gated_prewarm_eligible(true, false, 1200, Some(34)));
    assert!(!is_fps_gated_prewarm_eligible(true, false, 2000, Some(20)));
    assert!(!is_fps_gated_prewarm_eligible(false, false, 2000, Some(60)));
    assert!(!is_fps_gated_prewarm_eligible(true, true, 2000, Some(60)));

    // Permit at >= 1200ms with healthy FPS (>= 35) or when FPS telemetry has not arrived yet.
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, Some(35)));
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, Some(60)));
    assert!(is_fps_gated_prewarm_eligible(true, false, 1200, None));

    // Verify `mark_prewarm_failed_by_key` breaks background prewarm deadlocks immediately.
    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let active_idx = pool.allocate_slot_idx();
    pool.insert_bound_and_recycle_outside(
        active_idx,
        false,
        PooledSlotMeta {
            item_id: "active-0".to_string(),
            slug: "active-0".to_string(),
            url: "http://127.0.0.1:9999/s/tok/fapp/active-0/".to_string(),
            is_hosted: false,
            warm_ready: true,
            preloaded_paused: false,
            last_used_seq: 0,
        },
        101,
        &["active-0", "broken-1"],
        |_| {},
    );
    let bg_idx = pool.allocate_slot_idx();
    pool.insert_bound_and_recycle_outside(
        bg_idx,
        true,
        PooledSlotMeta {
            item_id: "broken-1".to_string(),
            slug: "broken-scene".to_string(),
            url: "http://127.0.0.1:9999/s/tok/fapp/broken-1/?preload=1".to_string(),
            is_hosted: false,
            warm_ready: false,
            preloaded_paused: true,
            last_used_seq: 0,
        },
        102,
        &["active-0", "broken-1"],
        |_| {},
    );
    assert!(pool.has_background_slot_prewarming(Some("active-0")));
    assert_eq!(
        pool.mark_prewarm_failed_by_key("broken-scene").as_deref(),
        Some("broken-1")
    );
    assert!(!pool.has_background_slot_prewarming(Some("active-0")));
    assert!(!pool.is_warm_ready("broken-1"));
}

#[test]
fn cef_fixed_4_tab_recycler_zero_close_across_25_swipes_and_hosted_teardown() {
    let mut pool: LiveStagePool<u64> = LiveStagePool::new(MAX_LIVE_POOL_SLOTS);
    let mut next_tab_id: u64 = 1;
    let mut recycled_events: usize = 0;
    let mut destroyed_loopback: usize = 0;

    for step in 0..25usize {
        let cur = format!("slide-{step:02}");
        let prev = step.checked_sub(1).map(|i| format!("slide-{i:02}"));
        let next1 = format!("slide-{:02}", step + 1);
        let next2 = format!("slide-{:02}", step + 2);
        let mut keep_owned = vec![cur.clone(), next1.clone(), next2.clone()];
        if let Some(p) = prev {
            keep_owned.push(p);
        }
        let keep_refs: Vec<&str> = keep_owned.iter().map(String::as_str).collect();

        // Recycle any out-of-window loopback tabs first.
        let displaced = pool.recycle_outside(&keep_refs, |_| {
            recycled_events += 1;
        });
        destroyed_loopback += displaced.len();

        // Bind active slide by taking a recycled tab handle whenever available.
        if !pool.contains_item(&cur) {
            let (slot_idx, tid) = if let Some((idx, recycled_tid)) = pool.take_recycled_handle() {
                (idx, recycled_tid)
            } else {
                let idx = pool.allocate_slot_idx();
                let tid = next_tab_id;
                next_tab_id += 1;
                (idx, tid)
            };
            let meta = PooledSlotMeta {
                item_id: cur.clone(),
                slug: cur.clone(),
                url: format!("http://127.0.0.1:9999/s/tok/fapp/{cur}/"),
                is_hosted: false,
                warm_ready: true,
                preloaded_paused: false,
                last_used_seq: 0,
            };
            let d2 = pool.insert_bound_and_recycle_outside(
                slot_idx,
                false,
                meta,
                tid,
                &keep_refs,
                |_| {
                    recycled_events += 1;
                },
            );
            destroyed_loopback += d2.len();
        }
        pool.touch(&cur);
        assert!(
            pool.total_allocated_handles() <= MAX_LIVE_POOL_SLOTS,
            "fixed 4-tab CEF pool must never exceed 4 live + spare handles"
        );
    }

    assert_eq!(destroyed_loopback, 0, "loopback tabs must recycle, never close");
    assert!(
        recycled_events >= 20,
        "25 swipes should recycle evicted loopback handles (got {recycled_events})"
    );
    assert!(
        next_tab_id <= (MAX_LIVE_POOL_SLOTS as u64) + 1,
        "at most 4 CEF tabs opened across 25 swipes (opened {})",
        next_tab_id - 1
    );

    // Isolated third-party `is_hosted` tabs MUST NOT enter recycled spares and must be returned for teardown.
    let hosted_idx = pool.allocate_slot_idx();
    let displaced = pool.insert_bound_and_recycle_outside(
        hosted_idx,
        false,
        PooledSlotMeta {
            item_id: "hosted-web-1".to_string(),
            slug: "hosted-web-1".to_string(),
            url: "https://example.com/game".to_string(),
            is_hosted: true,
            warm_ready: true,
            preloaded_paused: false,
            last_used_seq: 0,
        },
        999,
        &["hosted-web-1"],
        |_| {},
    );
    assert_eq!(displaced.len(), 0);
    let torn_down = pool.recycle_outside(&["slide-24"], |_| {});
    assert_eq!(torn_down.len(), 1);
    assert_eq!(torn_down[0].handle, 999);
    assert!(torn_down[0].meta.is_hosted);
}

#[test]
fn stage_slug_matches_sanitize_scene_slug_for_community_and_mixed_case_items() {
    let cases = [
        ("io.fabushi.Demo_World", "  LanternFall!! 2026  "),
        ("io.fabushi.Space", "Galaxy / Space Shooter"),
        ("io.fabushi.EmptySlug", "   "),
        ("io.fabushi.Unicode", "世界切片-XXL"),
    ];
    for (app_id, raw_slug) in cases {
        let item = sample_plugin(app_id, raw_slug, "Title", 1, InteractiveAssetKind::Scene3d, None);
        let expected_raw = if raw_slug.trim().is_empty() {
            app_id
        } else {
            raw_slug
        };
        assert_eq!(
            item.stage_slug(),
            sanitize_scene_slug(expected_raw),
            "stage_slug must match harness sanitize_scene_slug for ({app_id}, {raw_slug:?})"
        );
    }
}

#[test]
fn fast_verified_cover_extraction_accepts_valid_and_rejects_tampered_archives() {
    let cover_jpeg =
        encode_bgra_snapshot_to_poster_jpeg(24, 24, vec![160u8; 24 * 24 * 4]).expect("cover jpeg");
    let bot = sample_author();
    let mut draft = PublishSceneDraft::default();
    draft.select_identity(&bot);
    draft.title = "SP-F06 Fast Cover Verification".to_string();
    draft.load_starter_template();
    let mut pkg_input = draft
        .build_interactive_package_input("Fabushi Studio")
        .expect("pkg input");
    pkg_input.cover_png = Some(cover_jpeg.clone());
    let built =
        fabushi_harness::apps::build_interactive_fapp_package(&pkg_input).expect("build signed fapp");

    let policy = fabushi_harness::apps::FappVerificationPolicy::default()
        .allow_self_signed_community(true)
        .allow_local_dev(true);
    let extracted = extract_verified_fapp_cover_bytes(&built.fapp_bytes, &policy, None)
        .expect("fast verified cover bytes");
    assert_eq!(extracted, cover_jpeg);

    // Tampering with archive bytes MUST fail cryptographic verification.
    let mut tampered = built.fapp_bytes.clone();
    let idx = tampered.len() / 2;
    tampered[idx] ^= 0xAA;
    assert!(extract_verified_fapp_cover_bytes(&tampered, &policy, None).is_none());
}

#[test]
fn swipe_wheel_controller_and_vsync_spring_settle_deterministically() {
    let mut ctrl = SwipeWheelController::new();
    let t0 = Instant::now();
    assert_eq!(ctrl.push_delta_at(48.0, t0), 1);

    // Momentum tail decays across 500ms: zero double-jumps allowed.
    for (ms, dy) in [(30, 38.0), (80, 26.0), (160, 14.0), (280, 8.0), (420, 4.0)] {
        assert_eq!(
            ctrl.push_delta_at(dy, t0 + Duration::from_millis(ms)),
            0,
            "momentum tail at {ms}ms must not double-jump"
        );
    }

    // Immediate deliberate reverse flick unlocks and steps -1.
    assert_eq!(ctrl.push_delta_at(-52.0, t0 + Duration::from_millis(450)), -1);

    // Vsync spring transition advances smoothly and settles strictly to 0-FPS idle.
    let mut spring = SwipeSpringTransition::new();
    let _gen = spring.start_at(1, 800.0, t0);
    assert!(spring.is_active());
    assert!(spring.sample_at(t0 + Duration::from_millis(60)));
    assert!(!spring.sample_at(t0 + Duration::from_millis(220)));
    assert!(!spring.is_active());
    assert_eq!(spring.incoming_offset_y_px(), 0.0);
}

fn percentile_us(sorted_us: &[u128], num: usize, den: usize) -> u128 {
    assert!(!sorted_us.is_empty(), "percentile input must be non-empty");
    let idx = (sorted_us.len() * num)
        .div_ceil(den)
        .saturating_sub(1)
        .min(sorted_us.len() - 1);
    sorted_us[idx]
}

fn sample_feed_items(count: usize) -> Vec<ImmersiveFeedItem> {
    (0..count)
        .map(|i| {
            let kind = if i % 5 == 4 {
                InteractiveAssetKind::Game2d
            } else {
                InteractiveAssetKind::Scene3d
            };
            sample_plugin(
                &format!("io.fabushi.perf.scene-{i:02}"),
                &format!("scene-{i:02}"),
                &format!("Perf Scene {i:02}"),
                (i + 1) as u32,
                kind,
                None,
            )
        })
        .collect()
}

fn run_in_headless_subprocess(child_env: &str, test_name: &str) -> bool {
    if std::env::var(child_env).ok().as_deref() == Some("1") {
        return true;
    }
    let exe = std::env::current_exe().expect("current test exe");
    let output = std::process::Command::new(exe)
        .env(child_env, "1")
        .env("GPUI_TEST_HEADLESS", "1")
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .output()
        .expect("spawn headless perf test child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !stdout.is_empty() {
        print!("{stdout}");
    }
    assert!(
        output.status.success(),
        "headless child `{test_name}` failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    false
}

fn exit_on_unwind(result: Result<(), Box<dyn std::any::Any + Send>>, tag: &str) -> ! {
    match result {
        Ok(()) => std::process::exit(0),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("panic");
            eprintln!("[fabushi_scenes_perf_tests {tag} panic]: {msg}");
            std::process::exit(101);
        }
    }
}

#[cfg(unix)]
fn spawn_mock_cef_engine_host(
    tmp: &tempfile::TempDir,
    sock_name: &str,
) -> (
    std::sync::Arc<bot_browser::engine::CefEngineHost>,
    std::sync::Arc<std::sync::Mutex<Vec<bot_browser::engine::HostMsg>>>,
    std::thread::JoinHandle<()>,
) {
    use bot_browser::engine::{
        CefEngineHost, ContextKind, CursorKind, EngineMsg, HostMsg, TabSnapshot,
    };
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    let sock_path = tmp.path().join(sock_name);
    let listener = UnixListener::bind(&sock_path).expect("bind mock CEF socket");
    let received_msgs: Arc<Mutex<Vec<HostMsg>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_for_server = Arc::clone(&received_msgs);

    let server_thread = std::thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut send_engine = |msg: EngineMsg| {
            if let Ok(mut payload) = serde_json::to_string(&msg) {
                payload.push('\n');
                let _ = writer.write_all(payload.as_bytes());
                let _ = writer.flush();
            }
        };
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                line.clear();
                continue;
            }
            if let Ok(msg) = serde_json::from_str::<HostMsg>(trimmed) {
                recorded_for_server.lock().unwrap().push(msg.clone());
                match msg {
                    HostMsg::Hello { .. } => {
                        send_engine(EngineMsg::Ready {
                            chromium_major: 156,
                            pid: 99991,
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
                            agent_files: true,
                            passkeys: true,
                            trace_isolation: true,
                            menu_extras: true,
                            tab_lifecycle: true,
                            tab_hibernation: true,
                            host_clipboard: true,
                            x11_clipboard: false,
                            fingerprint_profiles: true,
                            host_file_dialogs: true,
                        });
                    }
                    HostMsg::OpenTab { tab_id, url, .. } => {
                        send_engine(EngineMsg::TabUpdate {
                            tab: TabSnapshot {
                                tab_id,
                                url,
                                title: "Perf Scene Tab".to_string(),
                                loading: false,
                                audible: false,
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
                            },
                        });
                    }
                    HostMsg::Shutdown => break,
                    _ => {}
                }
            }
            line.clear();
        }
    });

    let host = CefEngineHost::new(tmp.path());
    host.connect_to_existing_socket(&sock_path)
        .expect("connect mock CEF host");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !host.status().is_ready() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(host.status().is_ready(), "mock CEF engine must reach Ready");
    (host, received_msgs, server_thread)
}

#[test]
fn headless_gpui_scenes_workspace_50_swipe_stress_and_mode_transitions() {
    if !run_in_headless_subprocess(
        "FABUSHI_SCENES_PERF_STRESS_CHILD",
        "headless_gpui_scenes_workspace_50_swipe_stress_and_mode_transitions",
    ) {
        return;
    }

    use futures::FutureExt;
    use gpui::{App, AppContext, Application, AsyncApp};
    use gpui_telegram_desktop::theme::TdesktopThemePalette;
    use gpui_telegram_desktop::views::scenes::ScenesWorkspace;

    Application::headless().run(move |cx: &mut App| {
        #[cfg(all(unix, not(target_os = "macos")))]
        let (mock_tmp, mock_cef_host, received_msgs, server_thread) = {
            let tmp = tempfile::TempDir::new().expect("tempdir for mock CEF");
            let (host, msgs, thread) =
                spawn_mock_cef_engine_host(&tmp, "mock-scenes-60swipe-stress.sock");
            (tmp, host, msgs, thread)
        };

        #[cfg(all(unix, not(target_os = "macos")))]
        let cef_host_for_ws = Some(std::sync::Arc::clone(&mock_cef_host));
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let cef_host_for_ws = None;

        let ws = cx.new(|wcx| {
            ScenesWorkspace::new(
                TdesktopThemePalette::default(),
                "zh-CN".to_string(),
                cef_host_for_ws,
                wcx,
            )
        });
        let items = sample_feed_items(30);
        ws.update(cx, |w, wcx| {
            w.set_ui_plugins(items, wcx);
            assert_eq!(w.state.visible_count(), 30);
            assert_eq!(w.state.active_index, 0);
            w.on_panel_shown(wcx);
        });

        cx.spawn(async move |app: &mut AsyncApp| {
            let result = std::panic::AssertUnwindSafe(async move {
                // Wait for real `LocalSceneRuntimeServer` startup and initial slide-0 warmup.
                let deadline = Instant::now() + Duration::from_secs(3);
                while !ws
                    .read_with(app, |w, _| w.runtime_server_arc().is_some())
                    .unwrap_or(false)
                {
                    assert!(
                        Instant::now() < deadline,
                        "LocalSceneRuntimeServer failed to start within 3s"
                    );
                    app.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                app.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;

                // 4 warmup swipes prior to timing (matching Test #7's warmup discipline) so one-time
                // `CefEngineSurface::new`, initial 4-tab pool allocation, and Tokio thread startup
                // do not contaminate steady-state swipe latency percentiles, while pool handle caps
                // and IPC counters (`open_tab <= 4`, `close_tab == 0`, `navigate >= 20`) remain
                // enforced across the ENTIRE run (warmup + timed burst).
                for warmup in 0..4usize {
                    let snap: ScenesPerfAuditSnapshot = ws
                        .update(app, |w, wcx| {
                            w.go_next_item(wcx);
                            w.perf_audit_snapshot()
                        })
                        .expect("update ScenesWorkspace during warmup swipes");
                    assert!(
                        snap.pool_total_allocated_handles <= MAX_LIVE_POOL_SLOTS,
                        "warmup {warmup}: live pool handles {} exceeded MAX_LIVE_POOL_SLOTS ({})",
                        snap.pool_total_allocated_handles,
                        MAX_LIVE_POOL_SLOTS
                    );
                }
                app.background_executor()
                    .timer(Duration::from_millis(10))
                    .await;

                // Timed 60-swipe + direction-reversal burst:
                // 48 alternating forward/backward steps (`step % 4 == 3`) + 12 rapid 1-step reversals.
                let mut samples_us: Vec<u128> = Vec::with_capacity(60);
                for step in 0..60usize {
                    let t0 = Instant::now();
                    let snap: ScenesPerfAuditSnapshot = ws
                        .update(app, |w, wcx| {
                            if step < 48 {
                                if step % 4 == 3 {
                                    w.go_prev_item(wcx);
                                } else {
                                    w.go_next_item(wcx);
                                }
                            } else if step % 2 == 0 {
                                w.go_prev_item(wcx);
                            } else {
                                w.go_next_item(wcx);
                            }
                            w.perf_audit_snapshot()
                        })
                        .expect("update ScenesWorkspace during 60-swipe burst");
                    samples_us.push(t0.elapsed().as_micros());
                    assert!(
                        snap.pool_total_allocated_handles <= MAX_LIVE_POOL_SLOTS,
                        "step {step}: live pool handles {} exceeded MAX_LIVE_POOL_SLOTS ({})",
                        snap.pool_total_allocated_handles,
                        MAX_LIVE_POOL_SLOTS
                    );
                }

                samples_us.sort_unstable();
                let p50_us = percentile_us(&samples_us, 50, 100);
                let p95_us = percentile_us(&samples_us, 95, 100);
                let p99_us = percentile_us(&samples_us, 99, 100);
                let max_us = *samples_us.last().unwrap();
                println!(
                    "[perf] 60-swipe+reversal burst: p50={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms",
                    p50_us as f64 / 1000.0,
                    p95_us as f64 / 1000.0,
                    p99_us as f64 / 1000.0,
                    max_us as f64 / 1000.0,
                );
                // Unoptimized `opt-level = 0` test builds omit LLVM inlining across `browser_policy`
                // URL parsing, `serde_json` IPC, and GPUI updates (empirically ~0.71ms p50 on Linux
                // vs <0.10ms in release). Enforce strict `p95 < 2.0ms` and `p99 < 5.0ms` in all
                // profiles, and `p50 < 0.5ms` in optimized builds (`< 1.5ms` in `debug_assertions`).
                let p50_budget_us: u128 = if cfg!(debug_assertions) { 1_500 } else { 500 };
                assert!(
                    p50_us < p50_budget_us,
                    "60-swipe burst p50 latency {:.3}ms exceeded {:.3}ms budget",
                    p50_us as f64 / 1000.0,
                    p50_budget_us as f64 / 1000.0
                );
                assert!(
                    p95_us < 2_000,
                    "60-swipe burst p95 latency {:.3}ms exceeded 2.000ms budget",
                    p95_us as f64 / 1000.0
                );
                assert!(
                    p99_us < 5_000,
                    "60-swipe burst p99 latency {:.3}ms exceeded 5.000ms budget",
                    p99_us as f64 / 1000.0
                );

                // Browse <-> Explore transitions + `hide_native_surfaces` teardown & leak bounds.
                let final_snap: ScenesPerfAuditSnapshot = ws
                    .update(app, |w, wcx| {
                        assert!(w.state.active_index < 30);
                        w.pause_tour_and_interact(wcx);
                        assert_eq!(w.state.interaction_mode, SceneInteractionMode::Explore);
                        w.resume_tour(wcx);
                        assert_eq!(w.state.interaction_mode, SceneInteractionMode::Browse);
                        w.toggle_interaction_mode(wcx);
                        assert_eq!(w.state.interaction_mode, SceneInteractionMode::Explore);
                        w.toggle_interaction_mode(wcx);
                        assert_eq!(w.state.interaction_mode, SceneInteractionMode::Browse);
                        w.hide_native_surfaces(wcx);
                        w.perf_audit_snapshot()
                    })
                    .expect("mode transitions and hide_native_surfaces");

                assert!(
                    final_snap.pool_total_allocated_handles <= MAX_LIVE_POOL_SLOTS,
                    "final pool total handles {} > {}",
                    final_snap.pool_total_allocated_handles,
                    MAX_LIVE_POOL_SLOTS
                );
                assert!(
                    final_snap.pool_active_slots <= MAX_LIVE_POOL_SLOTS,
                    "final pool active slots {} > {}",
                    final_snap.pool_active_slots,
                    MAX_LIVE_POOL_SLOTS
                );
                assert!(
                    final_snap.fetching_cover_ids_len <= 30,
                    "fetching_cover_ids exceeded feed size bound ({} > 30)",
                    final_snap.fetching_cover_ids_len
                );
                assert_eq!(
                    final_snap.loading_poster_keys_len, 0,
                    "loading_poster_keys leaked entries"
                );
                assert_eq!(
                    final_snap.downloading_plugin_ids_len, 0,
                    "downloading_plugin_ids leaked entries"
                );
                assert!(
                    final_snap.cover_image_cache_len <= 96,
                    "cover_image_cache exceeded 96-entry bound ({})",
                    final_snap.cover_image_cache_len
                );
                assert!(
                    final_snap.plugin_cover_bytes_len <= 256,
                    "plugin_cover_bytes exceeded 256-entry bound ({})",
                    final_snap.plugin_cover_bytes_len
                );
                assert_eq!(
                    final_snap.pending_dynamic_scenes_len, 0,
                    "pending_dynamic_scenes leaked entries"
                );
                assert_eq!(final_snap.fworld_loading_slugs_len, 0);
                assert_eq!(final_snap.fworld_fetching_slugs_len, 0);
                assert!(
                    !final_snap.swipe_spring_active,
                    "swipe_spring must be inactive after hide_native_surfaces"
                );

                #[cfg(all(unix, not(target_os = "macos")))]
                {
                    app.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    mock_cef_host.shutdown();
                    let _ = server_thread.join();
                    let msgs = received_msgs.lock().unwrap();
                    let open_tab_count = msgs
                        .iter()
                        .filter(|m| matches!(m, bot_browser::engine::HostMsg::OpenTab { .. }))
                        .count();
                    let close_tab_count = msgs
                        .iter()
                        .filter(|m| matches!(m, bot_browser::engine::HostMsg::CloseTab { .. }))
                        .count();
                    let navigate_count = msgs
                        .iter()
                        .filter(|m| matches!(m, bot_browser::engine::HostMsg::Navigate { .. }))
                        .count();
                    println!(
                        "[perf] real ScenesWorkspace CEF pool IPC: open_tab={open_tab_count} close_tab={close_tab_count} navigate={navigate_count}"
                    );
                    assert!(
                        (1..=MAX_LIVE_POOL_SLOTS).contains(&open_tab_count),
                        "expected 1..={MAX_LIVE_POOL_SLOTS} OpenTab calls across 60 swipes, got {open_tab_count}"
                    );
                    assert_eq!(
                        close_tab_count, 0,
                        "loopback recycle MUST emit 0 CloseTab destructions across 60 swipes (got {close_tab_count})"
                    );
                    assert!(
                        navigate_count >= 20,
                        "expected >= 20 recycled Navigate calls across 60 swipes, got {navigate_count}"
                    );
                    drop(mock_tmp);
                }
            })
            .catch_unwind()
            .await;

            exit_on_unwind(result, "60-swipe-stress");
        })
        .detach();
    });
}

#[test]
fn headless_gpui_scenes_workspace_100_frame_render_budget() {
    if !run_in_headless_subprocess(
        "FABUSHI_SCENES_PERF_RENDER_CHILD",
        "headless_gpui_scenes_workspace_100_frame_render_budget",
    ) {
        return;
    }

    use gpui::{App, AppContext, Application, Bounds, WindowBounds, WindowOptions, point, px, size};
    use gpui_telegram_desktop::theme::TdesktopThemePalette;
    use gpui_telegram_desktop::views::scenes::ScenesWorkspace;

    Application::headless().run(move |cx: &mut App| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let ws = cx.new(|wcx| {
                ScenesWorkspace::new(
                    TdesktopThemePalette::default(),
                    "zh-CN".to_string(),
                    None,
                    wcx,
                )
            });
            let items = sample_feed_items(30);
            ws.update(cx, |w, wcx| {
                w.set_ui_plugins(items, wcx);
                w.state.scene_ready = true;
                w.state.live_fps = Some(60);
            });

            // Attempt opening a real 1280x800 headless GPUI window (succeeds on local macOS / GPU
            // desktops; gracefully returns Err on displayless Linux HeadlessClient).
            let skip_macos_ci_window = cfg!(target_os = "macos")
                && (std::env::var("CI").ok().as_deref() == Some("true")
                    || std::env::var("GITHUB_ACTIONS").ok().as_deref() == Some("true")
                    || std::env::var("GPUI_HEADLESS_NO_WINDOW").ok().as_deref() == Some("1"));
            let win_opt = if skip_macos_ci_window {
                None
            } else {
                let ws_for_win = ws.clone();
                cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                            point(px(0.0), px(0.0)),
                            size(px(1280.0), px(800.0)),
                        ))),
                        show: false,
                        ..Default::default()
                    },
                    move |_window, _app| ws_for_win.clone(),
                )
                .ok()
            };

            // Path A (ALWAYS executed): 100 real production `render_workspace_tree` frames
            // across Browse steady-state, active swipe cycling, Cinema mode, and Overlays.
            ws.update(cx, |w, wcx| {
                for _ in 0..3 {
                    let _ = std::hint::black_box(w.render_workspace_tree(wcx));
                }

                let mut samples_us: Vec<u128> = Vec::with_capacity(100);
                for frame in 0..100usize {
                    if (40..70).contains(&frame) {
                        if frame % 4 == 3 {
                            w.go_prev_item(wcx);
                        } else {
                            w.go_next_item(wcx);
                        }
                    } else if frame == 70 {
                        w.state.cinema_mode = true;
                    } else if frame == 85 {
                        w.state.cinema_mode = false;
                        w.state.caption_expanded = true;
                    } else if frame == 92 {
                        w.state.caption_expanded = false;
                        w.state.comments_drawer_open = true;
                    } else if frame == 96 {
                        w.state.comments_drawer_open = false;
                        w.state.interaction_mode = SceneInteractionMode::Explore;
                    }

                    let t0 = Instant::now();
                    let el = w.render_workspace_tree(wcx);
                    std::hint::black_box(el);
                    samples_us.push(t0.elapsed().as_micros());
                }

                samples_us.sort_unstable();
                let p50_us = percentile_us(&samples_us, 50, 100);
                let p95_us = percentile_us(&samples_us, 95, 100);
                let p99_us = percentile_us(&samples_us, 99, 100);
                let max_us = *samples_us.last().unwrap();
                println!(
                    "[perf] 100-frame render_workspace_tree: p50={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms",
                    p50_us as f64 / 1000.0,
                    p95_us as f64 / 1000.0,
                    p99_us as f64 / 1000.0,
                    max_us as f64 / 1000.0,
                );
                // Unoptimized `opt-level = 0` test builds construct ~120 GPUI elements + procedural
                // bot avatars without inlining (~0.80ms p50 on Linux vs <0.10ms in release).
                // Enforce strict `p95 < 2.0ms` and `p99 < 5.0ms` in all profiles, and `p50 < 0.5ms`
                // in optimized builds (`< 1.5ms` in `debug_assertions`).
                let p50_budget_us: u128 = if cfg!(debug_assertions) { 1_500 } else { 500 };
                assert!(
                    p50_us < p50_budget_us,
                    "100-frame render_workspace_tree p50 {:.3}ms exceeded {:.3}ms budget",
                    p50_us as f64 / 1000.0,
                    p50_budget_us as f64 / 1000.0
                );
                assert!(
                    p95_us < 2_000,
                    "100-frame render_workspace_tree p95 {:.3}ms exceeded 2.000ms budget",
                    p95_us as f64 / 1000.0
                );
                assert!(
                    p99_us < 5_000,
                    "100-frame render_workspace_tree p99 {:.3}ms exceeded 5.000ms budget",
                    p99_us as f64 / 1000.0
                );
            });

            // Path B (When `open_window` succeeds on local macOS / GPU desktop):
            // 100 full `window.draw(cx).clear()` frames (Render::render + Taffy layout + paint).
            if let Some(win) = win_opt {
                let mut draw_samples_us: Vec<u128> = Vec::with_capacity(100);
                for _ in 0..100 {
                    let t0 = Instant::now();
                    let _ = win.update(cx, |_, window, wcx| {
                        window.draw(wcx).clear();
                    });
                    draw_samples_us.push(t0.elapsed().as_micros());
                }
                draw_samples_us.sort_unstable();
                let p50_us = percentile_us(&draw_samples_us, 50, 100);
                let p95_us = percentile_us(&draw_samples_us, 95, 100);
                let p99_us = percentile_us(&draw_samples_us, 99, 100);
                let max_us = *draw_samples_us.last().unwrap();
                println!(
                    "[perf] 100-frame window.draw(1280x800): p50={:.3}ms p95={:.3}ms p99={:.3}ms max={:.3}ms",
                    p50_us as f64 / 1000.0,
                    p95_us as f64 / 1000.0,
                    p99_us as f64 / 1000.0,
                    max_us as f64 / 1000.0,
                );
                assert!(
                    p95_us < 8_000,
                    "100-frame window.draw(1280x800) p95 {:.3}ms exceeded 8.000ms budget",
                    p95_us as f64 / 1000.0
                );
            }
        }));

        exit_on_unwind(result, "100-frame-render");
    });
}

#[test]
fn headless_gpui_scenes_workspace_zero_redundant_idle_notify_and_telemetry_dedup() {
    if !run_in_headless_subprocess(
        "FABUSHI_SCENES_PERF_IDLE_NOTIFY_CHILD",
        "headless_gpui_scenes_workspace_zero_redundant_idle_notify_and_telemetry_dedup",
    ) {
        return;
    }

    use futures::FutureExt;
    use gpui::{App, AppContext, Application, AsyncApp};
    use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
    use gpui_telegram_desktop::views::scenes::ScenesWorkspace;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    Application::headless().run(move |cx: &mut App| {
        let night_palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);
        let day_palette = TdesktopThemePalette::build(TdesktopThemeMode::Day, 0x3b82f6, 14, 10);
        let ws = cx.new(|wcx| ScenesWorkspace::new(night_palette, "zh-CN".to_string(), None, wcx));

        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_counter = Arc::clone(&notify_count);
        let _obs = cx.observe(&ws, move |_, _| {
            notify_counter.fetch_add(1, Ordering::SeqCst);
        });
        _obs.detach();

        let items = sample_feed_items(10);
        ws.update(cx, |w, wcx| {
            w.set_ui_plugins(items, wcx);
        });

        cx.spawn(async move |app: &mut AsyncApp| {
            let result = std::panic::AssertUnwindSafe(async move {
                // Wait for `ScenesWorkspace::new`'s async `LocalSceneRuntimeServer::start()` to
                // settle before measuring steady-state idle `cx.notify()` counts.
                let deadline = Instant::now() + Duration::from_secs(3);
                while !ws
                    .read_with(app, |w, _| w.runtime_server_arc().is_some())
                    .unwrap_or(false)
                {
                    assert!(
                        Instant::now() < deadline,
                        "LocalSceneRuntimeServer failed to start within 3s"
                    );
                    app.background_executor()
                        .timer(Duration::from_millis(10))
                        .await;
                }
                app.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;

                ws.update(app, |w, wcx| {
                    w.state.scene_ready = true;
                    // Establish baseline telemetry (`fps=58` -> 5-FPS bucket `60`, `tour_state=playing`)
                    // and arm `last_telemetry_notify_at`.
                    w.dispatch_bridge_event_for_audit(
                        SceneBridgeEvent {
                            slug: "scene-00".to_string(),
                            kind: SceneBridgeEventKind::TourStateChanged,
                            detail: String::new(),
                            tour_supported: Some(true),
                            tour_state: Some("playing".to_string()),
                            tour_elapsed_secs: Some(1.0),
                            tour_duration_secs: Some(60.0),
                            fps: Some(58),
                            dpr_scale: Some(1.0),
                            capability: None,
                            frame_ms: Some(16.6),
                            drs_scale: Some(1.0),
                            governor_active: Some(false),
                        },
                        wcx,
                    );
                })
                .expect("baseline telemetry setup");

                // Reset observer after startup and baseline setup.
                notify_count.store(0, Ordering::SeqCst);

                // 1. Unchanged `set_language` (3 calls) -> 0 notifies.
                for _ in 0..3 {
                    ws.update(app, |w, wcx| w.set_language("zh-CN".to_string(), wcx))
                        .expect("set_language unchanged");
                }
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "unchanged set_language must emit 0 cx.notify()"
                );

                // 2. Unchanged `set_palette` (3 calls) -> 0 notifies.
                for _ in 0..3 {
                    ws.update(app, |w, wcx| w.set_palette(night_palette, wcx))
                        .expect("set_palette unchanged");
                }
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "unchanged set_palette must emit 0 cx.notify()"
                );

                // 3. 120ms idle window -> 0 background/idle notifies.
                app.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "120ms idle wait must emit 0 cx.notify()"
                );

                // 4. 10 steady-state `TourStateChanged` events inside the same 5-FPS bucket (`60`):
                // `((fps + 2) / 5) * 5 == 60` for fps in {58, 59, 60, 61, 62}.
                for (i, fps) in [58u32, 59, 60, 61, 62, 60, 59, 58, 61, 60]
                    .into_iter()
                    .enumerate()
                {
                    ws.update(app, |w, wcx| {
                        w.dispatch_bridge_event_for_audit(
                            SceneBridgeEvent {
                                slug: "scene-00".to_string(),
                                kind: SceneBridgeEventKind::TourStateChanged,
                                detail: String::new(),
                                tour_supported: Some(true),
                                tour_state: Some("playing".to_string()),
                                tour_elapsed_secs: Some(2.0 + i as f32 * 0.5),
                                tour_duration_secs: Some(60.0),
                                fps: Some(fps),
                                dpr_scale: Some(1.0),
                                capability: None,
                                frame_ms: Some(16.1 + (i as f32) * 0.08),
                                drs_scale: Some(1.0),
                                governor_active: Some(false),
                            },
                            wcx,
                        );
                    })
                    .expect("steady-state TourStateChanged");
                }
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "10 steady-state 5-FPS-bucket telemetry events must emit 0 cx.notify()"
                );

                // 5. FPS bucket drop (`60 -> 45`) inside the 4000ms throttle window -> 0 notifies,
                // and in `cinema_mode = true` (`45 -> 30`) -> 0 notifies.
                ws.update(app, |w, wcx| {
                    w.dispatch_bridge_event_for_audit(
                        SceneBridgeEvent {
                            slug: "scene-00".to_string(),
                            kind: SceneBridgeEventKind::TourStateChanged,
                            detail: String::new(),
                            tour_supported: Some(true),
                            tour_state: Some("playing".to_string()),
                            tour_elapsed_secs: Some(8.0),
                            tour_duration_secs: Some(60.0),
                            fps: Some(45),
                            dpr_scale: Some(1.0),
                            capability: None,
                            frame_ms: Some(22.2),
                            drs_scale: Some(1.0),
                            governor_active: Some(false),
                        },
                        wcx,
                    );
                })
                .expect("throttled fps bucket change");
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "FPS bucket change within 4000ms throttle window must emit 0 cx.notify()"
                );

                ws.update(app, |w, wcx| {
                    w.state.cinema_mode = true;
                    w.dispatch_bridge_event_for_audit(
                        SceneBridgeEvent {
                            slug: "scene-00".to_string(),
                            kind: SceneBridgeEventKind::TourStateChanged,
                            detail: String::new(),
                            tour_supported: Some(true),
                            tour_state: Some("playing".to_string()),
                            tour_elapsed_secs: Some(10.0),
                            tour_duration_secs: Some(60.0),
                            fps: Some(30),
                            dpr_scale: Some(1.0),
                            capability: None,
                            frame_ms: Some(33.3),
                            drs_scale: Some(1.0),
                            governor_active: Some(false),
                        },
                        wcx,
                    );
                })
                .expect("cinema-mode telemetry suppression");
                assert_eq!(
                    notify_count.load(Ordering::SeqCst),
                    0,
                    "cinema_mode telemetry updates must emit 0 cx.notify()"
                );

                // Positive controls: prove `cx.observe(&ws, ...)` genuinely fires on real state mutations!
                ws.update(app, |w, wcx| {
                    w.dispatch_bridge_event_for_audit(
                        SceneBridgeEvent {
                            slug: "scene-00".to_string(),
                            kind: SceneBridgeEventKind::TourStateChanged,
                            detail: String::new(),
                            tour_supported: Some(true),
                            tour_state: Some("paused".to_string()),
                            tour_elapsed_secs: Some(11.0),
                            tour_duration_secs: Some(60.0),
                            fps: Some(30),
                            dpr_scale: Some(1.0),
                            capability: None,
                            frame_ms: Some(33.3),
                            drs_scale: Some(1.0),
                            governor_active: Some(false),
                        },
                        wcx,
                    );
                })
                .expect("structural tour_state change");
                assert!(
                    notify_count.load(Ordering::SeqCst) >= 1,
                    "structural tour_state change must trigger >= 1 cx.notify() (positive control)"
                );

                notify_count.store(0, Ordering::SeqCst);
                ws.update(app, |w, wcx| w.set_language("en-US".to_string(), wcx))
                    .expect("genuine language change");
                assert!(
                    notify_count.load(Ordering::SeqCst) >= 1,
                    "genuine set_language change must trigger >= 1 cx.notify() (positive control)"
                );

                notify_count.store(0, Ordering::SeqCst);
                ws.update(app, |w, wcx| w.set_palette(day_palette, wcx))
                    .expect("genuine palette change");
                assert!(
                    notify_count.load(Ordering::SeqCst) >= 1,
                    "genuine set_palette change must trigger >= 1 cx.notify() (positive control)"
                );

                println!(
                    "[perf] idle/telemetry notify dedup: 0 redundant notifies across 5 idle scenarios; positive controls verified"
                );
            })
            .catch_unwind()
            .await;

            exit_on_unwind(result, "idle-notify-dedup");
        })
        .detach();
    });
}

#[cfg(unix)]
#[test]
fn headless_gpui_cef_engine_surface_passthrough_viewport_and_palette_guards() {
    if !run_in_headless_subprocess(
        "FABUSHI_SCENES_PERF_CEF_SURFACE_CHILD",
        "headless_gpui_cef_engine_surface_passthrough_viewport_and_palette_guards",
    ) {
        return;
    }

    use bot_browser::engine::HostMsg;
    use futures::FutureExt;
    use gpui::{App, AppContext, Application, AsyncApp, Bounds, Point, px, size};
    use gpui_telegram_desktop::theme::{TdesktopThemeMode, TdesktopThemePalette};
    use gpui_telegram_desktop::views::browser::CefEngineSurface;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    Application::headless().run(move |cx: &mut App| {
        let tmp = tempfile::TempDir::new().expect("tempdir for CefEngineSurface mock");
        let (host, received_msgs, server_thread) =
            spawn_mock_cef_engine_host(&tmp, "mock-cef-surface-guards.sock");

        let tab1 = host.open_tab("http://127.0.0.1:1/slide-1", false, false);
        let tab2 = host.open_tab("http://127.0.0.1:1/slide-2", false, false);
        // Seed warm matching-aspect (`1.6 == 1280/800`) frames so both tabs represent converged
        // warm slides without firing the stale-aspect convergence watchdog during Check B/C.
        if let Some(sf1) = host.tab_surface(tab1) {
            sf1.push_bgra(1, 128, 80, vec![0x22u8; 128 * 80 * 4]);
        }
        if let Some(sf2) = host.tab_surface(tab2) {
            sf2.push_bgra(1, 128, 80, vec![0x33u8; 128 * 80 * 4]);
        }

        let night_palette = TdesktopThemePalette::build(TdesktopThemeMode::Night, 0x3b82f6, 14, 10);
        let day_palette = TdesktopThemePalette::build(TdesktopThemeMode::Day, 0x3b82f6, 14, 10);

        let surface = cx.new(|scx| {
            CefEngineSurface::new(
                Arc::clone(&host),
                tab1,
                None,
                night_palette,
                "zh-CN".to_string(),
                scx,
            )
        });
        let surf_notifies = Arc::new(AtomicUsize::new(0));
        let surf_counter = Arc::clone(&surf_notifies);
        let _obs = cx.observe(&surface, move |_, _| {
            surf_counter.fetch_add(1, Ordering::SeqCst);
        });
        _obs.detach();

        cx.spawn(async move |app: &mut AsyncApp| {
            let result = std::panic::AssertUnwindSafe(async move {
                app.background_executor()
                    .timer(Duration::from_millis(30))
                    .await;

                // Check A: `swipe_browse_passthrough` toggle & default (`false`).
                surface
                    .update(app, |s, _scx| {
                        assert!(
                            !s.is_swipe_browse_passthrough(),
                            "swipe_browse_passthrough must default to false"
                        );
                        s.set_swipe_browse_passthrough(true);
                        assert!(s.is_swipe_browse_passthrough());
                        s.set_swipe_browse_passthrough(false);
                        assert!(!s.is_swipe_browse_passthrough());
                    })
                    .expect("Check A swipe_browse_passthrough");

                // Check B: `set_tab_id` matching-viewport guard (0 redundant Resize) vs mismatched
                // viewport (genuine Resize at 900x600).
                let bounds_1280x800 = Bounds {
                    origin: Point::default(),
                    size: size(px(1280.0), px(800.0)),
                };
                let bounds_900x600 = Bounds {
                    origin: Point::default(),
                    size: size(px(900.0), px(600.0)),
                };
                surface
                    .update(app, |s, scx| {
                        s.sync_bounds_and_resize(bounds_1280x800, 2.0, scx);
                        s.set_tab_id(tab2, scx);
                    })
                    .expect("prime tab1 and tab2 at 1280x800");
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;

                let mark_matching = received_msgs.lock().unwrap().len();
                for step in 0..6usize {
                    let target_tab = if step % 2 == 0 { tab1 } else { tab2 };
                    surface
                        .update(app, |s, scx| {
                            s.set_tab_id(target_tab, scx);
                        })
                        .expect("matching-viewport set_tab_id switch");
                }
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let redundant_resizes = received_msgs.lock().unwrap()[mark_matching..]
                    .iter()
                    .filter(|m| matches!(m, HostMsg::Resize { .. }))
                    .count();
                assert_eq!(
                    redundant_resizes, 0,
                    "6 matching-viewport set_tab_id switches must emit 0 HostMsg::Resize (got {redundant_resizes})"
                );

                // Resize active `tab2` to `900x600`, then switch to `tab1` (whose viewport is still 1280x800).
                if let Some(sf2) = host.tab_surface(tab2) {
                    sf2.push_bgra(2, 90, 60, vec![0x44u8; 90 * 60 * 4]);
                }
                surface
                    .update(app, |s, scx| {
                        s.sync_bounds_and_resize(bounds_900x600, 2.0, scx);
                    })
                    .expect("resize tab2 to 900x600");
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;

                let mark_mismatch = received_msgs.lock().unwrap().len();
                if let Some(sf1) = host.tab_surface(tab1) {
                    sf1.push_bgra(2, 90, 60, vec![0x55u8; 90 * 60 * 4]);
                }
                surface
                    .update(app, |s, scx| {
                        s.set_tab_id(tab1, scx);
                    })
                    .expect("switch to tab1 with mismatched viewport");
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let genuine_tab1_resizes = received_msgs.lock().unwrap()[mark_mismatch..]
                    .iter()
                    .filter(|m| {
                        matches!(
                            m,
                            HostMsg::Resize {
                                tab_id,
                                width_pt,
                                height_pt,
                                ..
                            } if *tab_id == tab1
                                && (*width_pt - 900.0).abs() < 0.5
                                && (*height_pt - 600.0).abs() < 0.5
                        )
                    })
                    .count();
                assert!(
                    genuine_tab1_resizes >= 1,
                    "switching to tab1 after resizing to 900x600 must emit >= 1 genuine HostMsg::Resize for tab1"
                );

                // Check C: `set_palette` no-op guard (0 cx.notify() + 0 SetColorScheme on repeated
                // identical calls) vs positive control (Day palette emits >= 1 notify + SetColorScheme { dark: false }).
                surface
                    .update(app, |s, scx| {
                        s.set_palette(night_palette, "zh-CN".to_string(), scx);
                    })
                    .expect("prime last_color_scheme_dark");
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let mark_palette = received_msgs.lock().unwrap().len();
                surf_notifies.store(0, Ordering::SeqCst);

                for _ in 0..5 {
                    surface
                        .update(app, |s, scx| {
                            s.set_palette(night_palette, "zh-CN".to_string(), scx);
                        })
                        .expect("repeat identical set_palette");
                }
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                assert_eq!(
                    surf_notifies.load(Ordering::SeqCst),
                    0,
                    "5 identical set_palette calls must emit 0 cx.notify()"
                );
                let redundant_scheme_msgs = received_msgs.lock().unwrap()[mark_palette..]
                    .iter()
                    .filter(|m| matches!(m, HostMsg::SetColorScheme { .. }))
                    .count();
                assert_eq!(
                    redundant_scheme_msgs, 0,
                    "5 identical set_palette calls must emit 0 HostMsg::SetColorScheme"
                );

                // Positive control: Day palette switches scheme dark=false and notifies surface.
                surface
                    .update(app, |s, scx| {
                        s.set_palette(day_palette, "zh-CN".to_string(), scx);
                    })
                    .expect("switch to day palette");
                app.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                assert!(
                    surf_notifies.load(Ordering::SeqCst) >= 1,
                    "switching to Day palette must emit >= 1 cx.notify()"
                );
                let day_scheme_msgs = received_msgs.lock().unwrap()[mark_palette..]
                    .iter()
                    .filter(|m| matches!(m, HostMsg::SetColorScheme { dark: false }))
                    .count();
                assert_eq!(
                    day_scheme_msgs, 1,
                    "switching to Day palette must emit exactly 1 HostMsg::SetColorScheme {{ dark: false }}"
                );

                println!(
                    "[perf] CefEngineSurface guards: passthrough OK, 0/6 redundant Resize, {genuine_tab1_resizes} genuine 900x600 Resize, 0/5 redundant SetColorScheme, 1 genuine Day SetColorScheme"
                );

                host.shutdown();
                let _ = server_thread.join();
                drop(tmp);
            })
            .catch_unwind()
            .await;

            exit_on_unwind(result, "cef-surface-guards");
        })
        .detach();
    });
}
