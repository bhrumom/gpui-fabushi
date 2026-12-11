use fabushi_remote_engine::accessibility::{
    AccessibilityEngine, classify_ax_actions, reset_headless_fixture_state,
};
use fabushi_remote_engine::ax_platform::linux::{
    parse_hyprctl_clients_json, parse_wmctrl_lpg_output,
};
use fabushi_remote_engine::capabilities::probe_host_capabilities;
use fabushi_remote_engine::capture::{CaptureFormat, ScreenCaptureEngine};
use fabushi_remote_engine::control_lease::RemoteControlHub;
use fabushi_remote_engine::cua_runtime::{
    FabushiCuaRuntime, TargetedActionRequest, WindowStateRequest,
};
use fabushi_remote_engine::error::{EngineResult, RemoteEngineError};
use fabushi_remote_engine::focus_guard::{
    FocusController, FocusGuard, NoopFocusController, PerPidMutationLock,
};
use fabushi_remote_engine::input::{
    BackgroundInputOutcome, BackgroundRefusal, GamepadStateFrame, KeyboardActionParams,
    MacOsTextSegment, MouseActionParams, NativeInputBackend, NativeInputEngine,
    WindowBackgroundRequest, split_text_for_macos_cgevent,
};
use fabushi_remote_engine::presence::{
    AGENT_CURSOR_TTL_MS, CursorPresenceHub, HUMAN_CURSOR_TTL_MS,
};
use fabushi_remote_engine::set_headless_test_mode;
use fabushi_remote_engine::snapshot_store::{
    LRU_CAP_PER_PID, SnapshotElementInput, SnapshotInsertRequest, SnapshotStore,
    format_snapshot_id, parse_element_token, reject_internal_underscore_args,
    strip_internal_underscore_args,
};
use fabushi_remote_engine::verify_state::{
    VerifyStateEngine, VerifyStateProbe, VerifyStateRequest, kleene_and, kleene_negate,
};
use gpui_telegram_proto::{
    AccessibilityNodeDto, ActionTarget, AgentCursorPresenceDto, InputDeliveryMode,
    RemoteControlMode, RemoteControllerKind, RemoteSessionDto, StatePredicateDto,
    StatePredicateKind, VerifyOutcome, WindowCaptureMode, WindowInfoDto,
};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;

fn init_headless() {
    set_headless_test_mode(true);
}

fn sample_elements(label: &str) -> Vec<SnapshotElementInput> {
    vec![
        SnapshotElementInput {
            element_id: format!("test:{label}:root"),
            ax_path: "root".to_string(),
            role: "AXWindow".to_string(),
            name: Some(label.to_string()),
            value: None,
            enabled: Some(true),
            selected: Some(false),
            focused: Some(true),
            bounds: Some([0, 0, 800, 600]),
            actions: vec!["focus".to_string()],
            custom_actions: Vec::new(),
        },
        SnapshotElementInput {
            element_id: format!("test:{label}:0"),
            ax_path: "0".to_string(),
            role: "AXButton".to_string(),
            name: Some("Save".to_string()),
            value: None,
            enabled: Some(true),
            selected: Some(false),
            focused: Some(false),
            bounds: Some([20, 20, 100, 32]),
            actions: vec!["press".to_string(), "focus".to_string()],
            custom_actions: vec!["AXShowMenu".to_string()],
        },
    ]
}

fn make_session(session_id: &str) -> RemoteSessionDto {
    RemoteSessionDto {
        session_id: session_id.to_string(),
        controller_kind: RemoteControllerKind::AiMcp,
        controller_name: "Fabushi CUA Agent".to_string(),
        controller_platform: "test".to_string(),
        controller_id: "agent-1".to_string(),
        target_node_id: "node-local".to_string(),
        target_device_id: "dev-local".to_string(),
        mode: RemoteControlMode::AiControl,
        ..Default::default()
    }
}

#[test]
fn snapshot_store_monotonic_tokens_lru_and_multi_session_isolation() {
    let store = SnapshotStore::new();
    assert_eq!(store.lru_cap_per_pid(), LRU_CAP_PER_PID);
    assert_eq!(format_snapshot_id(1), "s00000001");
    assert_eq!(parse_element_token("s00000001:3").unwrap(), ("s00000001", 3));
    assert!(parse_element_token("bad-token").is_err());

    // Session A captures window 10 on PID 42.
    let snap_a1 = store
        .insert_snapshot(SnapshotInsertRequest {
            session_id: "sess-a".to_string(),
            pid: 42,
            window_id: 10,
            frame_id: Some(100),
            scale_factor_x100: 200,
            bounds: [0, 0, 800, 600],
            elements: sample_elements("a1"),
        })
        .unwrap();
    assert_eq!(snap_a1.snapshot_id, "s00000001");
    assert_eq!(snap_a1.elements[1].token, "s00000001:1");

    // RFC #4722 multi-session isolation: Session B captures the SAME (pid=42, window_id=10).
    let snap_b1 = store
        .insert_snapshot(SnapshotInsertRequest {
            session_id: "sess-b".to_string(),
            pid: 42,
            window_id: 10,
            frame_id: Some(200),
            scale_factor_x100: 200,
            bounds: [0, 0, 800, 600],
            elements: sample_elements("b1"),
        })
        .unwrap();
    assert_eq!(snap_b1.snapshot_id, "s00000002");

    // Session A's token MUST remain completely valid!
    let resolved_a = store
        .resolve_token("sess-a", &snap_a1.elements[1].token)
        .expect("Session B reading window must NEVER invalidate Session A tokens");
    assert_eq!(resolved_a.name.as_deref(), Some("Save"));

    // Cross-session access MUST fail with StaleElementToken listing ONLY caller's snapshots.
    let cross_err = store
        .resolve_token("sess-a", &snap_b1.elements[1].token)
        .expect_err("Session A must not resolve Session B token");
    match cross_err {
        RemoteEngineError::StaleElementToken {
            current_snapshots, ..
        } => {
            assert_eq!(current_snapshots, vec!["s00000001".to_string()]);
        }
        other => panic!("expected StaleElementToken, got {other:?}"),
    }

    // Session A re-reading window 10 retires ONLY Session A's prior snapshot, NOT Session B's.
    let snap_a2 = store
        .insert_snapshot(SnapshotInsertRequest {
            session_id: "sess-a".to_string(),
            pid: 42,
            window_id: 10,
            frame_id: Some(101),
            scale_factor_x100: 200,
            bounds: [0, 0, 800, 600],
            elements: sample_elements("a2"),
        })
        .unwrap();
    assert_eq!(snap_a2.snapshot_id, "s00000003");

    // Prior Session A token is now stale and lists new snapshot s00000003.
    let stale_err = store
        .resolve_token("sess-a", &snap_a1.elements[0].token)
        .expect_err("prior Session A token should be retired");
    match stale_err {
        RemoteEngineError::StaleElementToken {
            current_snapshots, ..
        } => {
            assert_eq!(current_snapshots, vec!["s00000003".to_string()]);
        }
        other => panic!("expected StaleElementToken, got {other:?}"),
    }

    // Session B's token is STILL live!
    assert!(store
        .resolve_token("sess-b", &snap_b1.elements[0].token)
        .is_ok());

    // Frame validation catches drift.
    assert!(store.validate_frame("sess-a", 10, 101).is_ok());
    let drift_err = store
        .validate_frame("sess-a", 10, 100)
        .expect_err("expected FrameMismatch on drifted frame");
    assert!(matches!(
        drift_err,
        RemoteEngineError::FrameMismatch {
            expected: 100,
            actual: Some(101),
            ..
        }
    ));

    // Per-(session_id, pid) LRU capacity = 8: insert 9 distinct windows for sess-lru.
    let mut first_token = String::new();
    let mut second_token = String::new();
    for wid in 1u64..=9 {
        let s = store
            .insert_snapshot(SnapshotInsertRequest {
                session_id: "sess-lru".to_string(),
                pid: 99,
                window_id: wid,
                frame_id: Some(wid),
                scale_factor_x100: 100,
                bounds: [0, 0, 400, 300],
                elements: sample_elements(&format!("w{wid}")),
            })
            .unwrap();
        if wid == 1 {
            first_token = s.elements[0].token.clone();
        } else if wid == 2 {
            second_token = s.elements[0].token.clone();
        }
    }
    assert_eq!(store.bucket_len("sess-lru", 99), LRU_CAP_PER_PID);
    assert!(matches!(
        store.resolve_token("sess-lru", &first_token),
        Err(RemoteEngineError::StaleElementToken { .. })
    ));
    assert!(store.resolve_token("sess-lru", &second_token).is_ok());
}

#[test]
fn snapshot_store_strips_and_rejects_internal_underscore_args() {
    let raw = serde_json::json!({
        "action": "click",
        "_internal_override": true,
        "nested": {
            "x": 10,
            "_secret_flag": "nope"
        },
        "items": [
            { "ok": 1, "_hidden": 2 }
        ]
    });
    let (clean, stripped) = strip_internal_underscore_args(&raw);
    assert_eq!(stripped.len(), 3);
    assert!(clean.get("_internal_override").is_none());
    assert!(clean["nested"].get("_secret_flag").is_none());
    assert!(clean["items"][0].get("_hidden").is_none());
    assert_eq!(clean["action"], "click");
    assert_eq!(clean["nested"]["x"], 10);

    assert!(reject_internal_underscore_args(&raw).is_err());
    assert!(reject_internal_underscore_args(&clean).is_ok());
}

#[tokio::test]
async fn per_pid_mutation_lock_serializes_same_pid_parallels_distinct_reenters_and_prunes() {
    let lock = Arc::new(PerPidMutationLock::new());

    // 1. Same PID serializes strictly (max concurrent active count == 1).
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let lock_c = Arc::clone(&lock);
        let active_c = Arc::clone(&active);
        let max_c = Arc::clone(&max_active);
        handles.push(tokio::spawn(async move {
            lock_c
                .run_serialized(500, || async {
                    let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    active_c.fetch_sub(1, Ordering::SeqCst);
                })
                .await;
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    assert_eq!(
        lock.tracked_pid_count(),
        0,
        "dropped Weak PID locks must prune automatically"
    );

    // 2. Different PIDs run concurrently (proved via tokio::sync::Barrier(2)).
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let lock_a = Arc::clone(&lock);
    let lock_b = Arc::clone(&lock);
    let bar_a = Arc::clone(&barrier);
    let bar_b = Arc::clone(&barrier);

    let t1 = tokio::spawn(async move {
        lock_a
            .run_serialized(601, || async move {
                bar_a.wait().await;
            })
            .await;
    });
    let t2 = tokio::spawn(async move {
        lock_b
            .run_serialized(602, || async move {
                bar_b.wait().await;
            })
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        t1.await.unwrap();
        t2.await.unwrap();
    })
    .await
    .expect("distinct PIDs must execute concurrently without blocking each other");

    // 3. Reentrant same-task lock on same PID does NOT deadlock.
    let inner_val = lock
        .run_serialized(700, || async {
            assert!(lock.is_held_by_current_task(700));
            lock.run_serialized(700, || async {
                assert!(lock.is_held_by_current_task(700));
                42u32
            })
            .await
        })
        .await;
    assert_eq!(inner_val, 42);
    assert!(!lock.is_held_by_current_task(700));
    assert_eq!(lock.tracked_pid_count(), 0);
}

struct MockFocusController {
    frontmost: AtomicU32,
    activated: Mutex<Vec<u32>>,
}

impl MockFocusController {
    fn new(initial_pid: u32) -> Self {
        Self {
            frontmost: AtomicU32::new(initial_pid),
            activated: Mutex::new(Vec::new()),
        }
    }

    fn set_frontmost(&self, pid: u32) {
        self.frontmost.store(pid, Ordering::SeqCst);
    }

    fn activations(&self) -> Vec<u32> {
        self.activated.lock().clone()
    }
}

impl FocusController for MockFocusController {
    fn frontmost_pid(&self) -> Option<u32> {
        Some(self.frontmost.load(Ordering::SeqCst))
    }

    fn activate_pid(&self, pid: u32) -> EngineResult<()> {
        self.frontmost.store(pid, Ordering::SeqCst);
        self.activated.lock().push(pid);
        Ok(())
    }

    fn supports_focus_restore(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn focus_guard_restores_prior_pid_on_reflexive_focus_theft() {
    init_headless();
    let ctrl = Arc::new(MockFocusController::new(100));
    let guard = FocusGuard::with_controller(ctrl.clone(), Duration::from_millis(50));
    assert!(guard.supports_focus_restore());

    // Target PID 200 reflexively steals focus from prior PID 100 during mutation.
    let ctrl_steal = Arc::clone(&ctrl);
    let (res, outcome) = guard
        .guard_async(200, || async move {
            ctrl_steal.set_frontmost(200);
            Ok("ok")
        })
        .await;
    assert_eq!(res.unwrap(), "ok");
    assert_eq!(outcome.prior_frontmost_pid, Some(100));
    assert_eq!(outcome.post_action_frontmost_pid, Some(200));
    assert!(outcome.restored_focus);
    assert_eq!(ctrl.frontmost_pid(), Some(100));
    assert_eq!(ctrl.activations(), vec![100]);

    // When target PID 100 was ALREADY frontmost, no restore activation happens.
    let (_, same_outcome) = guard
        .guard_async(100, || async { Ok(()) })
        .await;
    assert!(!same_outcome.restored_focus);
    assert_eq!(ctrl.activations(), vec![100]);

    // NoopFocusController honestly reports unsupported.
    let noop = FocusGuard::with_controller(Arc::new(NoopFocusController), Duration::ZERO);
    assert!(!noop.supports_focus_restore());
}

#[test]
fn ax_action_classification_and_linux_window_parsers() {
    let raw = vec![
        "AXPress".to_string(),
        "AXConfirm".to_string(),
        "AXShowMenu".to_string(),
        "Name:Pin Tab".to_string(),
        "AXPress".to_string(),
    ];
    let (std_acts, custom_acts) = classify_ax_actions(&raw);
    assert_eq!(std_acts, vec!["press".to_string(), "confirm".to_string()]);
    assert_eq!(
        custom_acts,
        vec!["AXShowMenu".to_string(), "Name:Pin Tab".to_string()]
    );

    let hypr_json = r#"[
        {
            "address": "0x55a1bc20",
            "mapped": true,
            "hidden": false,
            "at": [100, 200],
            "size": [1280, 720],
            "monitor": 0,
            "class": "Alacritty",
            "title": "Terminal",
            "pid": 4242,
            "focusHistoryID": 0
        }
    ]"#;
    let hypr_wins = parse_hyprctl_clients_json(hypr_json).unwrap();
    assert_eq!(hypr_wins.len(), 1);
    assert_eq!(hypr_wins[0].pid, 4242);
    assert_eq!(hypr_wins[0].window_id, 0x55a1bc20);
    assert_eq!(hypr_wins[0].bounds, [100, 200, 1280, 720]);
    assert!(hypr_wins[0].is_focused);

    let wmctrl_out = "0x03400007  0 7777  50  60 1024 768 host-box Fabushi Editor Window\n";
    let x11_wins = parse_wmctrl_lpg_output(wmctrl_out, Some(0x03400007));
    assert_eq!(x11_wins.len(), 1);
    assert_eq!(x11_wins[0].pid, 7777);
    assert_eq!(x11_wins[0].window_id, 0x03400007);
    assert_eq!(x11_wins[0].title, "Fabushi Editor Window");
    assert!(x11_wins[0].is_focused);
}

#[test]
fn capabilities_and_presence_ttl_expiry() {
    init_headless();
    let caps = probe_host_capabilities("2.19.0");
    assert_eq!(caps.daemon_version, "2.19.0");
    assert_eq!(caps.os, std::env::consts::OS);
    assert_eq!(caps.arch, std::env::consts::ARCH);
    assert!(caps.features.contains_key("display_server"));
    assert!(caps.features.contains_key("element_tokens"));
    assert!(caps.features.contains_key("verify_state"));

    let hub = CursorPresenceHub::new();
    assert_eq!(hub.agent_ttl_ms(), AGENT_CURSOR_TTL_MS);
    assert_eq!(hub.human_ttl_ms(), HUMAN_CURSOR_TTL_MS);

    let t0 = 1_000_000i64;
    hub.update_at(
        AgentCursorPresenceDto {
            session_id: "ai-1".to_string(),
            label: "Claude".to_string(),
            x: 100,
            y: 200,
            nx: 0.25,
            ny: 0.5,
            shape: "pointer".to_string(),
            badge: Some("AI".to_string()),
            active_action: Some("click".to_string()),
            is_human: false,
            updated_at_ms: t0,
            ..Default::default()
        },
        t0,
    )
    .unwrap();
    hub.update_at(
        AgentCursorPresenceDto {
            session_id: "human-1".to_string(),
            label: "Owner".to_string(),
            x: 300,
            y: 400,
            nx: 0.5,
            ny: 0.5,
            shape: "arrow".to_string(),
            badge: None,
            active_action: None,
            is_human: true,
            updated_at_ms: t0,
            ..Default::default()
        },
        t0,
    )
    .unwrap();

    // At +10s both are active.
    assert_eq!(hub.snapshot_active_at(t0 + 10_000).len(), 2);
    // At +20s agent (15s TTL) expired, human (60s TTL) still active.
    let active_20s = hub.snapshot_active_at(t0 + 20_000);
    assert_eq!(active_20s.len(), 1);
    assert_eq!(active_20s[0].session_id, "human-1");
    // At +65s human also expired.
    assert!(hub.snapshot_active_at(t0 + 65_000).is_empty());

    // Explicit leave removes immediately.
    hub.update_at(
        AgentCursorPresenceDto {
            session_id: "ai-2".to_string(),
            label: "Bot".to_string(),
            is_human: false,
            updated_at_ms: t0 + 70_000,
            ..Default::default()
        },
        t0 + 70_000,
    )
    .unwrap();
    assert!(hub.leave("ai-2"));
    assert!(hub.snapshot_active_at(t0 + 70_001).is_empty());
}

struct UnavailableVerifyProbe;

impl VerifyStateProbe for UnavailableVerifyProbe {
    fn list_windows(&self, pid: u32) -> EngineResult<Vec<WindowInfoDto>> {
        Ok(vec![WindowInfoDto {
            pid,
            window_id: 99,
            title: "Opaque".to_string(),
            app_name: "App".to_string(),
            bounds: [0, 0, 800, 600],
            focused: true,
            minimized: false,
            display_id: Some(0),
        }])
    }

    fn capture_tree(
        &self,
        _session_id: &str,
        _pid: u32,
        _window_id: u64,
        _store: &SnapshotStore,
    ) -> EngineResult<Option<AccessibilityNodeDto>> {
        Err(RemoteEngineError::Unavailable(
            "AT-SPI2 bus unavailable".to_string(),
        ))
    }
}

struct SequencedValueProbe {
    sequence: Vec<&'static str>,
    calls: AtomicUsize,
}

impl VerifyStateProbe for SequencedValueProbe {
    fn list_windows(&self, pid: u32) -> EngineResult<Vec<WindowInfoDto>> {
        Ok(vec![WindowInfoDto {
            pid,
            window_id: 77,
            title: "Form".to_string(),
            app_name: "App".to_string(),
            bounds: [0, 0, 800, 600],
            focused: true,
            minimized: false,
            display_id: Some(0),
        }])
    }

    fn capture_tree(
        &self,
        _session_id: &str,
        _pid: u32,
        _window_id: u64,
        _store: &SnapshotStore,
    ) -> EngineResult<Option<AccessibilityNodeDto>> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let val = self
            .sequence
            .get(idx)
            .copied()
            .unwrap_or_else(|| *self.sequence.last().unwrap());
        Ok(Some(AccessibilityNodeDto {
            element_id: "seq:root".to_string(),
            role: "AXWindow".to_string(),
            name: Some("Form".to_string()),
            children: vec![AccessibilityNodeDto {
                element_id: "seq:0".to_string(),
                role: "AXTextField".to_string(),
                name: Some("Status".to_string()),
                value: Some(val.to_string()),
                enabled: None, // Intentionally unavailable to test Unknown invariant.
                ..Default::default()
            }],
            ..Default::default()
        }))
    }
}

#[tokio::test]
async fn verify_state_tri_state_unknown_invariant_and_stability_sampling() {
    init_headless();
    // Kleene truth-table invariants.
    assert_eq!(kleene_negate(VerifyOutcome::Unknown, true), VerifyOutcome::Unknown);
    assert_eq!(kleene_negate(VerifyOutcome::Satisfied, true), VerifyOutcome::Unsatisfied);
    assert_eq!(kleene_negate(VerifyOutcome::Unsatisfied, true), VerifyOutcome::Satisfied);
    assert_eq!(
        kleene_and(&[VerifyOutcome::Satisfied, VerifyOutcome::Unknown]),
        VerifyOutcome::Unknown
    );
    assert_eq!(
        kleene_and(&[VerifyOutcome::Unsatisfied, VerifyOutcome::Unknown]),
        VerifyOutcome::Unsatisfied
    );

    let store = SnapshotStore::new();
    let unavail_engine =
        VerifyStateEngine::with_probe(Arc::new(UnavailableVerifyProbe), Duration::from_millis(2));

    // Reject 0 and 9 predicates with InvalidArgument.
    let zero_err = unavail_engine
        .verify(
            &VerifyStateRequest {
                session_id: None,
                pid: 1,
                window_id: 99,
                predicates: vec![],
                timeout_ms: Some(0),
                stable_samples: Some(1),
                include_screenshot: false,
            },
            &store,
            None,
        )
        .await
        .expect_err("0 predicates must be rejected");
    assert!(matches!(zero_err, RemoteEngineError::InvalidArgument(_)));

    let nine_preds = vec![
        StatePredicateDto {
            kind: StatePredicateKind::WindowExists,
            ..Default::default()
        };
        9
    ];
    let nine_err = unavail_engine
        .verify(
            &VerifyStateRequest {
                session_id: None,
                pid: 1,
                window_id: 99,
                predicates: nine_preds,
                timeout_ms: Some(0),
                stable_samples: Some(1),
                include_screenshot: false,
            },
            &store,
            None,
        )
        .await
        .expect_err(">8 predicates must be rejected");
    assert!(matches!(nine_err, RemoteEngineError::InvalidArgument(_)));

    // CRITICAL INVARIANT: Unavailable AX with negate=true MUST stay Unknown (NEVER Satisfied!).
    let res_unknown = unavail_engine
        .verify(
            &VerifyStateRequest {
                session_id: None,
                pid: 1,
                window_id: 99,
                predicates: vec![StatePredicateDto {
                    kind: StatePredicateKind::ElementExists,
                    role: Some("AXButton".to_string()),
                    negate: true,
                    ..Default::default()
                }],
                timeout_ms: Some(0),
                stable_samples: Some(1),
                include_screenshot: false,
            },
            &store,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res_unknown.outcome, VerifyOutcome::Unknown);

    // Flaky state transitions require `stable_samples = 3` consecutive Satisfied samples.
    let seq_probe = Arc::new(SequencedValueProbe {
        sequence: vec!["loading", "done", "loading", "done", "done", "done"],
        calls: AtomicUsize::new(0),
    });
    let seq_engine =
        VerifyStateEngine::with_probe(seq_probe.clone(), Duration::from_millis(2));
    let res_stable = seq_engine
        .verify(
            &VerifyStateRequest {
                session_id: None,
                pid: 1,
                window_id: 77,
                predicates: vec![StatePredicateDto {
                    kind: StatePredicateKind::ElementValueEquals,
                    role: Some("AXTextField".to_string()),
                    name_contains: Some("Status".to_string()),
                    expected_value: Some("done".to_string()),
                    ..Default::default()
                }],
                timeout_ms: Some(1_000),
                stable_samples: Some(3),
                include_screenshot: false,
            },
            &store,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res_stable.outcome, VerifyOutcome::Satisfied);
    assert_eq!(res_stable.stable_samples_observed, 3);
    assert_eq!(seq_probe.calls.load(Ordering::SeqCst), 6);

    // Missing `enabled: None` attribute MUST return Unknown even with negate=true.
    let res_attr_unknown = seq_engine
        .verify(
            &VerifyStateRequest {
                session_id: None,
                pid: 1,
                window_id: 77,
                predicates: vec![StatePredicateDto {
                    kind: StatePredicateKind::ElementEnabled,
                    role: Some("AXTextField".to_string()),
                    expected_bool: Some(true),
                    negate: true,
                    ..Default::default()
                }],
                timeout_ms: Some(0),
                stable_samples: Some(1),
                include_screenshot: false,
            },
            &store,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res_attr_unknown.outcome, VerifyOutcome::Unknown);
}

#[tokio::test]
async fn cua_runtime_kill_switch_delivery_honesty_frame_drift_and_end_to_end_flow() {
    init_headless();
    reset_headless_fixture_state();
    let runtime = FabushiCuaRuntime::headless();

    // Legacy v1 AccessibilityEngine remains compatible.
    let ax = AccessibilityEngine;
    assert_eq!(ax.capture_tree(Some(2)).unwrap().element_id, "headless-root");

    // 1. Discover apps & windows.
    let apps = runtime.list_apps().unwrap();
    assert!(!apps.is_empty());
    let windows = runtime.list_windows(None).unwrap();
    assert!(!windows.is_empty());
    let target_win = &windows[0];

    // 2. Capture window state with minted element tokens & screenshot.
    let snap = runtime
        .get_window_state(&WindowStateRequest {
            session_id: "cua-sess-1".to_string(),
            pid: target_win.pid,
            window_id: Some(target_win.window_id),
            max_depth: Some(6),
            include_screenshot: true,
            ..Default::default()
        })
        .unwrap();
    assert!(snap.snapshot_id.starts_with('s'));
    assert!(snap.frame_data_url.as_deref().is_some_and(|url| {
        url.starts_with("data:image/jpeg;base64,") || url.starts_with("data:image/png;base64,")
    }));
    let tree = snap.tree.as_ref().expect("window tree must be present");
    assert!(tree.element_token.is_some());
    let text_field = tree
        .children
        .iter()
        .find(|n| n.role == "AXTextField")
        .expect("headless fixture includes AXTextField");
    let tf_token = text_field
        .element_token
        .clone()
        .expect("every node must have a minted element_token");

    // 3. Unregistered session MUST be blocked by RemoteControlHub::verify_control_lease!
    let no_lease_err = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-sess-1".to_string()),
            expected_override_epoch: None,
            target: ActionTarget::Window {
                pid: target_win.pid,
                window_id: target_win.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "set_value".to_string(),
            element_token: Some(tf_token.clone()),
            text: Some("hello world".to_string()),
            expected_frame_id: Some(snap.frame_id),
            ..Default::default()
        })
        .await
        .expect_err("unregistered session must be blocked");
    assert!(matches!(no_lease_err, RemoteEngineError::Preempted(_)));
    assert_eq!(no_lease_err.error_code(), "preempted");

    // Register active AI control session.
    runtime
        .control_hub()
        .register_session(make_session("cua-sess-1"));

    // 4. Raw coordinate action targeting Desktop in Background delivery MUST be refused honestly!
    let bg_refusal = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-sess-1".to_string()),
            target: ActionTarget::Desktop {
                display_id: "primary".to_string(),
            },
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(120),
            y: Some(240),
            ..Default::default()
        })
        .await
        .expect_err("raw pixel action on Desktop in background mode must refuse with UnsupportedDelivery");
    assert!(matches!(bg_refusal, RemoteEngineError::UnsupportedDelivery(_)));
    assert_eq!(bg_refusal.error_code(), "unsupported_delivery");
    assert_eq!(bg_refusal.refusal_code(), Some("background_unavailable"));
    assert_eq!(bg_refusal.recommended_escalation(), Some("foreground"));

    // 5. Frame drift mismatch MUST fail with FrameMismatch!
    let drift_err = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-sess-1".to_string()),
            target: ActionTarget::Window {
                pid: target_win.pid,
                window_id: target_win.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "set_value".to_string(),
            element_token: Some(tf_token.clone()),
            text: Some("stale frame".to_string()),
            expected_frame_id: Some(snap.frame_id + 999),
            ..Default::default()
        })
        .await
        .expect_err("mismatched expected_frame_id must fail with FrameMismatch");
    assert!(matches!(drift_err, RemoteEngineError::FrameMismatch { .. }));
    assert_eq!(drift_err.error_code(), "frame_mismatch");

    // 6. Valid semantic token action succeeds in background and updates cursor presence.
    let res = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-sess-1".to_string()),
            target: ActionTarget::Window {
                pid: target_win.pid,
                window_id: target_win.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "set_value".to_string(),
            element_token: Some(tf_token.clone()),
            text: Some("verified-cua-2".to_string()),
            expected_frame_id: Some(snap.frame_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(res.delivered_mode, InputDeliveryMode::Background);
    assert_eq!(res.element_token.as_deref(), Some(tf_token.as_str()));
    assert_eq!(runtime.list_presence().len(), 1);

    // 7. VerifyState confirms the semantic postcondition with 2 consecutive stable samples.
    let verify = runtime
        .verify_state(&VerifyStateRequest {
            session_id: Some("cua-sess-1".to_string()),
            pid: target_win.pid,
            window_id: target_win.window_id,
            predicates: vec![
                StatePredicateDto {
                    kind: StatePredicateKind::WindowExists,
                    ..Default::default()
                },
                StatePredicateDto {
                    kind: StatePredicateKind::ElementValueEquals,
                    element_token: Some(tf_token.clone()),
                    expected_value: Some("verified-cua-2".to_string()),
                    ..Default::default()
                },
            ],
            timeout_ms: Some(500),
            stable_samples: Some(2),
            include_screenshot: true,
        })
        .await
        .unwrap();
    assert_eq!(verify.outcome, VerifyOutcome::Satisfied);
    assert_eq!(verify.stable_samples_observed, 2);
    assert!(verify.frame_data_url.is_some());

    // 8. Kill-Switch preemption immediately blocks subsequent mutations!
    runtime.control_hub().disconnect_all();
    let killed_err = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some("cua-sess-1".to_string()),
            target: ActionTarget::Window {
                pid: target_win.pid,
                window_id: target_win.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "press".to_string(),
            element_token: Some(tf_token),
            ..Default::default()
        })
        .await
        .expect_err("Kill-Switch disconnect_all must immediately block CUA mutations");
    assert!(matches!(killed_err, RemoteEngineError::Preempted(_)));
}

#[tokio::test]
async fn cua_runtime_window_region_capture_activate_and_hotkey_normalization() {
    init_headless();
    reset_headless_fixture_state();

    // 1. ScreenCaptureEngine::capture_window_region crops and scales cleanly in headless mode.
    let cap = ScreenCaptureEngine::new();
    let region = cap
        .capture_window_region(
            0,
            [100, 100, 800, 600],
            Some(400),
            CaptureFormat::Jpeg { quality: 82 },
        )
        .expect("capture_window_region must succeed in headless mode");
    assert!(region.width > 0 && region.width <= 400);
    assert!(region.height > 0);
    assert!(region.to_data_url().starts_with("data:image/jpeg;base64,"));

    // 2. FabushiCuaRuntime activate action: refused honestly in Background, succeeds in Auto/Foreground.
    let runtime = FabushiCuaRuntime::headless();
    let sid = "cua-sess-activate";
    runtime.control_hub().register_session(make_session(sid));

    let wins = runtime.list_windows(None).expect("list_windows");
    let win = &wins[0];

    let bg_activate = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: ActionTarget::Window {
                pid: win.pid,
                window_id: win.window_id,
            },
            delivery: InputDeliveryMode::Background,
            action: "activate".to_string(),
            ..Default::default()
        })
        .await
        .expect_err("activate must be refused in strict Background delivery mode");
    assert!(matches!(bg_activate, RemoteEngineError::UnsupportedDelivery(_)));
    assert_eq!(bg_activate.refusal_code(), Some("background_unavailable"));

    let fg_activate = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: ActionTarget::Window {
                pid: win.pid,
                window_id: win.window_id,
            },
            delivery: InputDeliveryMode::Auto,
            action: "activate".to_string(),
            ..Default::default()
        })
        .await
        .expect("activate must succeed in Auto/Foreground delivery mode");
    assert_eq!(fg_activate.delivered_mode, InputDeliveryMode::Foreground);
    assert!(!fg_activate.focus_restored);

    // 3. Hotkey & key_press normalization in Foreground HID dispatch.
    let hk = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: ActionTarget::Window {
                pid: win.pid,
                window_id: win.window_id,
            },
            delivery: InputDeliveryMode::Foreground,
            action: "hotkey".to_string(),
            key: Some("f".to_string()),
            modifiers: vec!["cmd".to_string()],
            ..Default::default()
        })
        .await
        .expect("hotkey with modifiers must succeed in headless Foreground mode");
    assert_eq!(hk.delivered_mode, InputDeliveryMode::Foreground);

    let kp = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: ActionTarget::Window {
                pid: win.pid,
                window_id: win.window_id,
            },
            delivery: InputDeliveryMode::Foreground,
            action: "key_press".to_string(),
            key: Some("Return".to_string()),
            ..Default::default()
        })
        .await
        .expect("key_press alias must normalize cleanly");
    assert_eq!(kp.delivered_mode, InputDeliveryMode::Foreground);

    // 4. release_ephemeral_lease_without_disconnect releases the hub lease WITHOUT wiping snapshots.
    let snap = runtime
        .get_window_state(&WindowStateRequest {
            session_id: sid.to_string(),
            pid: win.pid,
            window_id: Some(win.window_id),
            max_depth: Some(6),
            include_screenshot: true,
            ..Default::default()
        })
        .expect("get_window_state");
    assert!(snap.frame_data_url.is_some());
    assert!(runtime.control_hub().release_ephemeral_lease_without_disconnect(sid));
    assert!(runtime.control_hub().list_sessions().is_empty());
    let first_token = snap
        .tree
        .as_ref()
        .and_then(|t| t.element_token.as_deref())
        .expect("root element token");
    assert!(
        runtime.snapshot_store().resolve_token(sid, first_token).is_ok(),
        "ephemeral lease release must NOT wipe SnapshotStore tokens"
    );
}

struct TrackingFocusAndCursorController {
    frontmost_pid: AtomicU32,
    frontmost_window_id: Mutex<Option<u64>>,
    cursor_pos: Mutex<(i32, i32)>,
    activated_windows: Mutex<Vec<(u32, Option<u64>)>>,
    restored_cursors: Mutex<Vec<(i32, i32)>>,
}

impl TrackingFocusAndCursorController {
    fn new(initial_pid: u32, initial_window_id: u64, initial_cursor: (i32, i32)) -> Self {
        Self {
            frontmost_pid: AtomicU32::new(initial_pid),
            frontmost_window_id: Mutex::new(Some(initial_window_id)),
            cursor_pos: Mutex::new(initial_cursor),
            activated_windows: Mutex::new(Vec::new()),
            restored_cursors: Mutex::new(Vec::new()),
        }
    }

    fn set_cursor(&self, x: i32, y: i32) {
        *self.cursor_pos.lock() = (x, y);
    }

    fn activations(&self) -> Vec<(u32, Option<u64>)> {
        self.activated_windows.lock().clone()
    }

    fn restored_cursors(&self) -> Vec<(i32, i32)> {
        self.restored_cursors.lock().clone()
    }
}

impl FocusController for TrackingFocusAndCursorController {
    fn frontmost_pid(&self) -> Option<u32> {
        Some(self.frontmost_pid.load(Ordering::SeqCst))
    }

    fn frontmost_window_id(&self) -> Option<u64> {
        *self.frontmost_window_id.lock()
    }

    fn activate_pid(&self, pid: u32) -> EngineResult<()> {
        self.frontmost_pid.store(pid, Ordering::SeqCst);
        self.activated_windows.lock().push((pid, None));
        Ok(())
    }

    fn activate_window(&self, pid: u32, window_id: Option<u64>) -> EngineResult<()> {
        self.frontmost_pid.store(pid, Ordering::SeqCst);
        *self.frontmost_window_id.lock() = window_id;
        self.activated_windows.lock().push((pid, window_id));
        Ok(())
    }

    fn supports_focus_restore(&self) -> bool {
        true
    }

    fn current_cursor_position(&self) -> Option<(i32, i32)> {
        Some(*self.cursor_pos.lock())
    }

    fn restore_cursor_position(&self, x: i32, y: i32) -> EngineResult<()> {
        *self.cursor_pos.lock() = (x, y);
        self.restored_cursors.lock().push((x, y));
        Ok(())
    }
}

struct ProgrammableInputBackend {
    bg_refusal: Mutex<Option<BackgroundRefusal>>,
    recorded_bg: Mutex<Vec<WindowBackgroundRequest>>,
    recorded_fg_mouse: Mutex<Vec<MouseActionParams>>,
    recorded_fg_kb: Mutex<Vec<KeyboardActionParams>>,
    fail_fg_mouse: Mutex<bool>,
    cursor_tracker: Option<Arc<TrackingFocusAndCursorController>>,
}

impl ProgrammableInputBackend {
    fn new(
        bg_refusal: Option<BackgroundRefusal>,
        cursor_tracker: Option<Arc<TrackingFocusAndCursorController>>,
    ) -> Self {
        Self {
            bg_refusal: Mutex::new(bg_refusal),
            recorded_bg: Mutex::new(Vec::new()),
            recorded_fg_mouse: Mutex::new(Vec::new()),
            recorded_fg_kb: Mutex::new(Vec::new()),
            fail_fg_mouse: Mutex::new(false),
            cursor_tracker,
        }
    }

    fn set_bg_refusal(&self, refusal: Option<BackgroundRefusal>) {
        *self.bg_refusal.lock() = refusal;
    }

    fn set_fail_fg_mouse(&self, fail: bool) {
        *self.fail_fg_mouse.lock() = fail;
    }

    fn bg_calls(&self) -> Vec<WindowBackgroundRequest> {
        self.recorded_bg.lock().clone()
    }

    fn fg_mouse_calls(&self) -> Vec<MouseActionParams> {
        self.recorded_fg_mouse.lock().clone()
    }
}

impl NativeInputBackend for ProgrammableInputBackend {
    fn execute_mouse(&self, params: &MouseActionParams) -> EngineResult<()> {
        self.recorded_fg_mouse.lock().push(params.clone());
        if let (Some(tracker), Some(x), Some(y)) = (&self.cursor_tracker, params.x, params.y) {
            tracker.set_cursor(x, y);
        }
        if *self.fail_fg_mouse.lock() {
            return Err(RemoteEngineError::Other(
                "simulated foreground HID failure".to_string(),
            ));
        }
        Ok(())
    }

    fn execute_keyboard(&self, params: &KeyboardActionParams) -> EngineResult<()> {
        self.recorded_fg_kb.lock().push(params.clone());
        Ok(())
    }

    fn set_relative_mouse(&self, _enabled: bool) -> EngineResult<()> {
        Ok(())
    }

    fn inject_gamepad(&self, _frame: &GamepadStateFrame) -> EngineResult<()> {
        Ok(())
    }

    fn release_all_modifiers(&self) -> EngineResult<()> {
        Ok(())
    }

    fn execute_window_background(
        &self,
        req: &WindowBackgroundRequest,
    ) -> Option<Result<BackgroundInputOutcome, BackgroundRefusal>> {
        self.recorded_bg.lock().push(req.clone());
        if let Some(refusal) = self.bg_refusal.lock().clone() {
            return Some(Err(refusal));
        }
        Some(Ok(BackgroundInputOutcome {
            cursor_pos: req.end_x.zip(req.end_y).or_else(|| req.x.zip(req.y)),
            focus_restored: false,
            route: "programmable_window_background".to_string(),
            detail: format!("bg {} on window {}", req.action, req.window_id),
        }))
    }
}

#[tokio::test]
async fn cua_window_background_raw_actions_drag_scroll_hotkey_and_auto_prefers_background() {
    init_headless();
    reset_headless_fixture_state();

    let focus_ctrl = Arc::new(TrackingFocusAndCursorController::new(9001, 555_001, (320, 240)));
    let input_backend = Arc::new(ProgrammableInputBackend::new(None, Some(focus_ctrl.clone())));
    let runtime = FabushiCuaRuntime::with_components(
        Arc::new(RemoteControlHub::new()),
        Arc::new(SnapshotStore::new()),
        Arc::new(PerPidMutationLock::new()),
        Arc::new(FocusGuard::with_controller(focus_ctrl.clone(), Duration::ZERO)),
        Arc::new(AccessibilityEngine),
        Arc::new(ScreenCaptureEngine::headless()),
        Arc::new(NativeInputEngine::with_backend(input_backend.clone())),
        Arc::new(CursorPresenceHub::new()),
        "2.31.0-test",
    );

    let sid = "cua-bg-raw";
    runtime.control_hub().register_session(make_session(sid));
    let wins = runtime.list_windows(None).unwrap();
    let target = &wins[0];
    let win_target = ActionTarget::Window {
        pid: target.pid,
        window_id: target.window_id,
    };

    // 1. Raw click, right_click, double_click, hover, drag, scroll, type, key, hotkey all run in Background!
    let actions = vec![
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(45),
            y: Some(60),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "right_click".to_string(),
            x: Some(50),
            y: Some(70),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "double_click".to_string(),
            x: Some(55),
            y: Some(75),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "hover".to_string(),
            x: Some(80),
            y: Some(90),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "drag".to_string(),
            x: Some(10),
            y: Some(20),
            end_x: Some(210),
            end_y: Some(220),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "scroll".to_string(),
            x: Some(100),
            y: Some(120),
            scroll_x: Some(2),
            scroll_y: Some(-5),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "type".to_string(),
            text: Some("hello background".to_string()),
            ..Default::default()
        },
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "hotkey".to_string(),
            key: Some("k".to_string()),
            modifiers: vec!["cmd".to_string()],
            ..Default::default()
        },
        // Auto on Window target MUST also prefer Background FIRST without stealing focus!
        TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Auto,
            action: "click".to_string(),
            x: Some(120),
            y: Some(140),
            ..Default::default()
        },
    ];

    for req in &actions {
        let res = runtime
            .execute_targeted_action(req)
            .await
            .unwrap_or_else(|e| panic!("action '{}' failed: {e}", req.action));
        assert_eq!(res.delivered_mode, InputDeliveryMode::Background);
        assert_eq!(res.delivery_route.as_deref(), Some("programmable_window_background"));
    }

    assert_eq!(input_backend.bg_calls().len(), actions.len());
    // Verify drag and scroll parameters were passed cleanly into WindowBackgroundRequest.
    let drag_call = &input_backend.bg_calls()[4];
    assert_eq!(drag_call.end_x, Some(210));
    assert_eq!(drag_call.end_y, Some(220));
    let scroll_call = &input_backend.bg_calls()[5];
    assert_eq!(scroll_call.scroll_x, Some(2));
    assert_eq!(scroll_call.scroll_y, Some(-5));

    // User's prior frontmost app & cursor were NEVER touched!
    assert!(focus_ctrl.activations().is_empty());
    assert_eq!(focus_ctrl.frontmost_pid(), Some(9001));
    assert_eq!(focus_ctrl.current_cursor_position(), Some((320, 240)));
    assert!(input_backend.fg_mouse_calls().is_empty());
}

#[tokio::test]
async fn cua_structured_refusals_and_foreground_focus_cursor_auto_restore() {
    init_headless();
    reset_headless_fixture_state();

    let focus_ctrl = Arc::new(TrackingFocusAndCursorController::new(9001, 555_001, (640, 360)));
    let input_backend = Arc::new(ProgrammableInputBackend::new(None, Some(focus_ctrl.clone())));
    let runtime = FabushiCuaRuntime::with_components(
        Arc::new(RemoteControlHub::new()),
        Arc::new(SnapshotStore::new()),
        Arc::new(PerPidMutationLock::new()),
        Arc::new(FocusGuard::with_controller(focus_ctrl.clone(), Duration::ZERO)),
        Arc::new(AccessibilityEngine),
        Arc::new(ScreenCaptureEngine::headless()),
        Arc::new(NativeInputEngine::with_backend(input_backend.clone())),
        Arc::new(CursorPresenceHub::new()),
        "2.31.0-test",
    );

    let sid = "cua-refusal-restore";
    runtime.control_hub().register_session(make_session(sid));
    let wins = runtime.list_windows(None).unwrap();
    let target = &wins[0];
    let win_target = ActionTarget::Window {
        pid: target.pid,
        window_id: target.window_id,
    };

    // 1. Strict Background refuses `background_occluded` honestly and NEVER steals focus!
    input_backend.set_bg_refusal(Some(BackgroundRefusal::new(
        "background_occluded",
        "target coordinate is covered by another window",
        Some("foreground"),
    )));
    let occ_err = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Background,
            action: "click".to_string(),
            x: Some(100),
            y: Some(120),
            ..Default::default()
        })
        .await
        .expect_err("strict Background must refuse background_occluded");
    assert!(matches!(occ_err, RemoteEngineError::UnsupportedDelivery(_)));
    assert_eq!(occ_err.refusal_code(), Some("background_occluded"));
    assert_eq!(occ_err.recommended_escalation(), Some("foreground"));
    assert!(focus_ctrl.activations().is_empty());

    // 2. Under Auto, `background_uipi_blocked` (recommended_escalation: None) MUST NOT escalate!
    input_backend.set_bg_refusal(Some(BackgroundRefusal::new(
        "background_uipi_blocked",
        "target window runs at higher integrity level than Fabushi daemon",
        None::<String>,
    )));
    let uipi_err = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Auto,
            action: "click".to_string(),
            x: Some(100),
            y: Some(120),
            ..Default::default()
        })
        .await
        .expect_err("Auto must NOT escalate when recommended_escalation is None");
    assert_eq!(uipi_err.refusal_code(), Some("background_uipi_blocked"));
    assert_eq!(uipi_err.recommended_escalation(), None);
    assert!(focus_ctrl.activations().is_empty());

    // 3. Under Auto, `background_unavailable` WITH `recommended_escalation = Some("foreground")`
    // escalates briefly AND immediately restores prior frontmost app/window AND cursor position!
    input_backend.set_bg_refusal(Some(BackgroundRefusal::new(
        "background_unavailable",
        "toolkit drops background synthetic input",
        Some("foreground"),
    )));
    let escalated = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target.clone(),
            delivery: InputDeliveryMode::Auto,
            action: "drag".to_string(),
            x: Some(20),
            y: Some(30),
            end_x: Some(200),
            end_y: Some(240),
            ..Default::default()
        })
        .await
        .expect("Auto should escalate when foreground is recommended");
    assert_eq!(escalated.delivered_mode, InputDeliveryMode::Foreground);
    assert!(escalated.focus_restored);
    assert_eq!(focus_ctrl.frontmost_pid(), Some(9001));
    assert_eq!(focus_ctrl.frontmost_window_id(), Some(555_001));
    assert_eq!(focus_ctrl.current_cursor_position(), Some((640, 360)));
    assert_eq!(focus_ctrl.restored_cursors(), vec![(640, 360)]);
    assert_eq!(
        focus_ctrl.activations(),
        vec![(target.pid, Some(target.window_id)), (9001, Some(555_001))]
    );
    // Verify foreground drag decomposed into down -> drag -> up.
    let fg_mouse = input_backend.fg_mouse_calls();
    assert_eq!(fg_mouse.len(), 3);
    assert_eq!(fg_mouse[0].action, "down");
    assert_eq!(fg_mouse[1].action, "drag");
    assert_eq!(fg_mouse[2].action, "up");

    // 4. Even when a Foreground action FAILS, prior app/window AND cursor are STILL restored!
    input_backend.set_fail_fg_mouse(true);
    let fg_fail = runtime
        .execute_targeted_action(&TargetedActionRequest {
            session_id: Some(sid.to_string()),
            target: win_target,
            delivery: InputDeliveryMode::Foreground,
            action: "click".to_string(),
            x: Some(50),
            y: Some(60),
            ..Default::default()
        })
        .await
        .expect_err("simulated foreground failure should propagate");
    assert!(matches!(fg_fail, RemoteEngineError::Other(_)));
    assert_eq!(focus_ctrl.frontmost_pid(), Some(9001));
    assert_eq!(focus_ctrl.frontmost_window_id(), Some(555_001));
    assert_eq!(focus_ctrl.current_cursor_position(), Some((640, 360)));
}

#[test]
fn cua_window_capture_modes_som_ax_vision_and_zoom_crop() {
    init_headless();
    reset_headless_fixture_state();

    let runtime = FabushiCuaRuntime::headless();
    let wins = runtime.list_windows(None).unwrap();
    let target = &wins[0];

    // 1. SoM mode: BOTH AX tree and single-window screenshot.
    let som = runtime
        .get_window_state(&WindowStateRequest {
            session_id: "cap-modes".to_string(),
            pid: target.pid,
            window_id: Some(target.window_id),
            max_depth: Some(6),
            include_screenshot: false,
            capture_mode: Some(WindowCaptureMode::Som),
            crop_bounds: None,
            ..Default::default()
        })
        .unwrap();
    assert!(som.tree.is_some());
    assert!(som.frame_data_url.as_deref().is_some_and(|u| {
        u.starts_with("data:image/jpeg;base64,") || u.starts_with("data:image/png;base64,")
    }));

    // 2. Ax mode: AX tree ONLY, zero screen capture.
    let ax_only = runtime
        .get_window_state(&WindowStateRequest {
            session_id: "cap-modes".to_string(),
            pid: target.pid,
            window_id: Some(target.window_id),
            max_depth: Some(6),
            include_screenshot: true,
            capture_mode: Some(WindowCaptureMode::Ax),
            crop_bounds: None,
            ..Default::default()
        })
        .unwrap();
    assert!(ax_only.tree.is_some());
    assert!(ax_only.frame_data_url.is_none());

    // 3. Vision mode: single-window screenshot ONLY, zero AX tree traversal.
    let vision_only = runtime
        .get_window_state(&WindowStateRequest {
            session_id: "cap-modes".to_string(),
            pid: target.pid,
            window_id: Some(target.window_id),
            max_depth: Some(6),
            include_screenshot: false,
            capture_mode: Some(WindowCaptureMode::Vision),
            crop_bounds: None,
            ..Default::default()
        })
        .unwrap();
    assert!(vision_only.tree.is_none());
    assert!(vision_only
        .frame_data_url
        .as_deref()
        .is_some_and(|u| u.starts_with("data:image/jpeg;base64,")));

    // 4. Zoom crop (`crop_bounds`) produces a cropped sub-frame from single-window capture.
    let zoomed = runtime
        .get_window_state(&WindowStateRequest {
            session_id: "cap-modes".to_string(),
            pid: target.pid,
            window_id: Some(target.window_id),
            max_depth: Some(6),
            include_screenshot: false,
            capture_mode: Some(WindowCaptureMode::Vision),
            crop_bounds: Some([100, 80, 320, 180]),
            ..Default::default()
        })
        .unwrap();
    assert!(zoomed.tree.is_none());
    assert!(zoomed.frame_data_url.is_some());

    let crop_frame = runtime
        .capture()
        .capture_window_crop(
            target.window_id,
            0,
            Some(target.bounds),
            [100, 80, 320, 180],
            Some(640),
            CaptureFormat::Png,
        )
        .expect("capture_window_crop must succeed");
    assert!(crop_frame.width > 0 && crop_frame.width < 320);
    assert!(crop_frame.height > 0 && crop_frame.height < 180);
}

#[test]
fn macos_cgevent_utf16_chunking_and_capabilities_v2_fields() {
    init_headless();

    // 1. UTF-16 <= 16 code unit chunking, surrogate-pair safety, and Return/Tab splitting.
    // 9 emoji = 18 UTF-16 code units -> must split into 8 emoji (16 units) + 1 emoji (2 units)!
    let input = "😀😀😀😀😀😀😀😀😀\r\nhello\tworld\nline3\rline4";
    let segments = split_text_for_macos_cgevent(input);
    assert_eq!(
        segments,
        vec![
            MacOsTextSegment::TextChunk("😀😀😀😀😀😀😀😀".to_string()),
            MacOsTextSegment::TextChunk("😀".to_string()),
            MacOsTextSegment::Return,
            MacOsTextSegment::TextChunk("hello".to_string()),
            MacOsTextSegment::Tab,
            MacOsTextSegment::TextChunk("world".to_string()),
            MacOsTextSegment::Return,
            MacOsTextSegment::TextChunk("line3".to_string()),
            MacOsTextSegment::Return,
            MacOsTextSegment::TextChunk("line4".to_string()),
        ]
    );
    for seg in &segments {
        if let MacOsTextSegment::TextChunk(s) = seg {
            assert!(
                s.encode_utf16().count() <= 16,
                "chunk exceeded 16 UTF-16 units: {s:?}"
            );
        }
    }

    // 2. Capabilities report new CUA 2.0 fields truthfully.
    let caps = probe_host_capabilities("2.31.0");
    assert!(caps.single_window_capture_supported);
    assert!(caps.background_pixel_input_supported);
    assert!(caps.features.contains_key("single_window_capture"));
    assert!(caps
        .active_cua_backend
        .as_deref()
        .is_some_and(|b| b.contains("Fabushi")));
}

#[test]
fn cua_2_0_parity_pacing_scale_motion_diff_cjk_marker_and_shapes() {
    use fabushi_remote_engine::cursor_motion::{
        MotionParams, MotionTiming, MoveRequest, Pt, format_key_combo_chip, idle_float_offset,
        plan_move,
    };
    use fabushi_remote_engine::desktop_capture_scale::{
        CaptureTargetKey, CoordinateSpace, RegisterCaptureRequest, SessionCaptureScaleRegistry,
    };
    use fabushi_remote_engine::input_pacing::{InputPacingConfig, needs_clipboard_paste};
    use fabushi_remote_engine::snapshot_store::{
        compute_ax_diff_markdown, project_ax_tree_markdown,
    };
    use fabushi_remote_engine::trajectory::{
        FastForwardSegmentKind, plan_recording_fast_forward, render_click_marker_rgba,
    };
    use gpui_telegram_proto::{
        AccessibilityNodeDto, CursorMotionStyle, CursorShape, TrajectoryStepDto,
    };
    use image::{Rgba, RgbaImage};

    init_headless();

    // 1. InputPacingConfig bounds & CJK/Unicode clipboard-paste guard.
    let pacing = InputPacingConfig::default().clamped();
    assert_eq!(pacing.mouse_primer_ms, 12);
    assert_eq!(pacing.click_gap_ms, 28);
    assert_eq!(pacing.multi_click_gap_ms, 80);
    assert!(needs_clipboard_paste("你好 Muse"));
    assert!(needs_clipboard_paste("line1\nline2"));
    assert!(!needs_clipboard_paste("ok"));

    // 2. DesktopCaptureScale: image / normalized_1000 scaling & atomic one-use capture_id.
    let scales = SessionCaptureScaleRegistry::new();
    let win_target = ActionTarget::Window {
        pid: 99,
        window_id: 777,
    };
    let rec = scales.register_capture(RegisterCaptureRequest {
        session_id: "scale-test".to_string(),
        target: CaptureTargetKey::from_action_target(&win_target),
        logical_width: 1000,
        logical_height: 800,
        image_width: 500,
        image_height: 400,
        scale_factor: 2.0,
        window_bounds: Some([0, 0, 1000, 800]),
        crop_bounds: None,
    });
    assert_eq!(rec.map_to_logical(CoordinateSpace::Image, 250, 200), (500, 400));
    assert_eq!(
        rec.map_to_logical(CoordinateSpace::Normalized1000, 500, 500),
        (500, 400)
    );
    assert!(scales
        .consume_capture_id("scale-test", &rec.capture_id, &win_target)
        .is_ok());
    assert_eq!(
        scales
            .consume_capture_id("scale-test", &rec.capture_id, &win_target)
            .unwrap_err()
            .refusal_code(),
        Some("capture_expired")
    );

    // 3. 120Hz cursor_motion: SignatureArc + Fitts' Law + idle float easing to 0 at impact + chips.
    let traj = plan_move(
        &MotionParams {
            style: CursorMotionStyle::SignatureArc,
            timing: MotionTiming::Fitts,
            ..Default::default()
        },
        &MoveRequest {
            from: Pt::new(10.0, 20.0),
            to: Pt::new(610.0, 420.0),
            target_rect: Some([580.0, 400.0, 60.0, 40.0]),
            seed: "parity".to_string(),
            ends_with_click: true,
        },
    );
    let end_sample = traj.sample_at(traj.duration());
    assert!((end_sample.x - 610.0).abs() < 1e-6);
    assert!((end_sample.y - 420.0).abs() < 1e-6);
    let at_impact = idle_float_offset(1.25, 1.0);
    assert_eq!((at_impact.dx_pt, at_impact.dy_pt, at_impact.tilt_rad), (0.0, 0.0, 0.0));
    assert_eq!(format_key_combo_chip("c", &["cmd".to_string()]), "⌘C");

    // 4. AX query="a|b" ancestor-preserving filter, observations split & incremental diff.
    let tree = AccessibilityNodeDto {
        element_id: "root".to_string(),
        role: "AXWindow".to_string(),
        name: Some("WeChat".to_string()),
        children: vec![
            AccessibilityNodeDto {
                element_id: "obs".to_string(),
                role: "AXStaticText".to_string(),
                value: Some("Muse online".to_string()),
                ..Default::default()
            },
            AccessibilityNodeDto {
                element_id: "btn".to_string(),
                role: "AXButton".to_string(),
                name: Some("Send".to_string()),
                actions: vec!["press".to_string()],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let proj = project_ax_tree_markdown(&tree, Some("send|muse"), 50);
    assert!(proj.tree_markdown.contains("AXWindow \"WeChat\""));
    assert!(proj.tree_markdown.contains("AXButton \"Send\""));
    assert_eq!(proj.observations, vec!["AXStaticText: Muse online"]);

    let store = SnapshotStore::new();
    let s1 = store
        .insert_snapshot(SnapshotInsertRequest {
            session_id: "diff-sess".to_string(),
            pid: 10,
            window_id: 20,
            frame_id: Some(1),
            scale_factor_x100: 200,
            bounds: [0, 0, 800, 600],
            elements: vec![SnapshotElementInput {
                element_id: "tf".to_string(),
                ax_path: "0/0".to_string(),
                role: "AXTextField".to_string(),
                value: Some("old".to_string()),
                ..Default::default()
            }],
        })
        .unwrap();
    let s2 = store
        .insert_snapshot(SnapshotInsertRequest {
            session_id: "diff-sess".to_string(),
            pid: 10,
            window_id: 20,
            frame_id: Some(2),
            scale_factor_x100: 200,
            bounds: [0, 0, 800, 600],
            elements: vec![SnapshotElementInput {
                element_id: "tf".to_string(),
                ax_path: "0/0".to_string(),
                role: "AXTextField".to_string(),
                value: Some("new".to_string()),
                ..Default::default()
            }],
        })
        .unwrap();
    assert!(compute_ax_diff_markdown(&s1, &s2).contains("~ [0] AXTextField val=\"new\""));

    // 5. Red click marker & labeled recording_fast_forward plan + all 14 CursorShapes.
    let base_img = RgbaImage::from_pixel(64, 64, Rgba([20, 20, 20, 255]));
    let marked = render_click_marker_rgba(&base_img, 32, 32);
    assert_eq!(marked.get_pixel(32, 32), &Rgba([239, 68, 68, 255]));

    let ff_steps = vec![
        TrajectoryStepDto {
            step_index: 0,
            timestamp_ms: 1_000,
            action_name: "click".to_string(),
            duration_ms: 200,
            ..Default::default()
        },
        TrajectoryStepDto {
            step_index: 1,
            timestamp_ms: 8_000,
            action_name: "type".to_string(),
            duration_ms: 300,
            ..Default::default()
        },
    ];
    let plan = plan_recording_fast_forward(&ff_steps, 10_000.0);
    assert!(plan.iter().any(|s| s.kind == FastForwardSegmentKind::Skip));
    assert!(plan.iter().any(|s| s.kind == FastForwardSegmentKind::RealTime));

    assert_eq!(CursorShape::ALL.len(), 14);
    for shape in CursorShape::ALL {
        assert_eq!(CursorShape::parse_opt(shape.as_str()), Some(shape));
    }
}

#[test]
fn cursor_overlay_occlusion_gate_dedup_human_guard_and_hide_now() {
    use fabushi_remote_engine::cursor_overlay::{
        CursorOverlayBackend, CursorOverlayCapabilities, CursorOverlayRenderCommand,
        NativeCursorOverlayManager,
    };
    use gpui_telegram_proto::NativeCursorOverlayConfigDto;
    use std::sync::atomic::AtomicBool;

    struct MockOccludingOverlayBackend {
        point_visible: AtomicBool,
        covered_by_self: AtomicBool,
        rendered: Mutex<Vec<CursorOverlayRenderCommand>>,
        hide_calls: AtomicUsize,
        visibility_queries: Mutex<Vec<(u64, i32, i32)>>,
    }

    impl MockOccludingOverlayBackend {
        fn new() -> Self {
            Self {
                point_visible: AtomicBool::new(true),
                covered_by_self: AtomicBool::new(false),
                rendered: Mutex::new(Vec::new()),
                hide_calls: AtomicUsize::new(0),
                visibility_queries: Mutex::new(Vec::new()),
            }
        }

        fn set_point_visible(&self, visible: bool) {
            self.point_visible.store(visible, Ordering::SeqCst);
        }

        fn set_covered_by_self(&self, covered: bool) {
            self.covered_by_self.store(covered, Ordering::SeqCst);
        }

        fn render_count(&self) -> usize {
            self.rendered.lock().len()
        }

        fn hide_count(&self) -> usize {
            self.hide_calls.load(Ordering::SeqCst)
        }
    }

    impl CursorOverlayBackend for MockOccludingOverlayBackend {
        fn capabilities(&self) -> CursorOverlayCapabilities {
            CursorOverlayCapabilities {
                supported: true,
                backend: Some("mock_occluding_overlay".to_string()),
                click_through_guaranteed: true,
                limitation: None,
            }
        }

        fn render(&self, cmd: &CursorOverlayRenderCommand) -> EngineResult<bool> {
            self.rendered.lock().push(cmd.clone());
            Ok(true)
        }

        fn hide(&self) {
            self.hide_calls.fetch_add(1, Ordering::SeqCst);
        }

        fn is_target_point_visible(&self, window_id: u64, x: i32, y: i32) -> bool {
            self.visibility_queries.lock().push((window_id, x, y));
            self.point_visible.load(Ordering::SeqCst)
        }

        fn is_point_covered_by_self_app(&self, _x: i32, _y: i32) -> bool {
            self.covered_by_self.load(Ordering::SeqCst)
        }
    }

    init_headless();
    let backend = Arc::new(MockOccludingOverlayBackend::new());
    let overlay = Arc::new(NativeCursorOverlayManager::with_backend(
        NativeCursorOverlayConfigDto::default(),
        backend.clone(),
    ));
    let presence = CursorPresenceHub::new();
    presence.attach_overlay(Arc::clone(&overlay));

    // Target window tracking ignores 0 and preserves non-zero IDs.
    assert_eq!(overlay.active_target_window(), None);
    overlay.set_active_target_window(Some(0));
    assert_eq!(overlay.active_target_window(), None);
    overlay.set_active_target_window(Some(777));
    assert_eq!(overlay.active_target_window(), Some(777));

    let t0 = 12_000_000i64;

    // 1. Human cursor MUST NEVER render the virtual Agent overlay (via direct sync or presence hub).
    let human_cursor = AgentCursorPresenceDto {
        session_id: "human-takeover".to_string(),
        label: "Owner".to_string(),
        x: 300,
        y: 220,
        nx: 0.3,
        ny: 0.3,
        active_action: Some("click".to_string()),
        is_human: true,
        updated_at_ms: t0,
        ..Default::default()
    };
    assert!(!overlay.sync_from_presence(&human_cursor).unwrap());
    presence.update_at(human_cursor, t0).unwrap();
    assert_eq!(backend.render_count(), 0);
    assert!(!overlay.state_snapshot().visible);

    // 2. Visible target window renders cleanly and deduplicates identical non-ripple updates.
    let agent_move = AgentCursorPresenceDto {
        session_id: "ai-agent-1".to_string(),
        label: "Fabushi".to_string(),
        x: 420,
        y: 260,
        nx: 0.4,
        ny: 0.4,
        active_action: Some("move".to_string()),
        is_human: false,
        updated_at_ms: t0 + 50,
        ..Default::default()
    };
    assert!(overlay.sync_from_presence(&agent_move).unwrap());
    assert_eq!(backend.render_count(), 1);
    assert!(overlay.state_snapshot().visible);
    assert_eq!(overlay.state_snapshot().update_count, 1);
    assert_eq!(*backend.visibility_queries.lock(), vec![(777, 420, 260)]);

    // Identical non-ripple update at same coordinates & style is deduplicated (no backend render).
    let mut agent_move_dup = agent_move.clone();
    agent_move_dup.updated_at_ms = t0 + 80;
    assert!(overlay.sync_from_presence(&agent_move_dup).unwrap());
    assert_eq!(backend.render_count(), 1);
    assert_eq!(overlay.state_snapshot().update_count, 1);

    // Moving to new coordinates renders immediately.
    let mut agent_move_2 = agent_move.clone();
    agent_move_2.x = 480;
    agent_move_2.y = 300;
    agent_move_2.updated_at_ms = t0 + 110;
    assert!(overlay.sync_from_presence(&agent_move_2).unwrap());
    assert_eq!(backend.render_count(), 2);

    // Same coordinates WITH click ripple MUST NOT be deduplicated.
    let mut agent_click = agent_move_2.clone();
    agent_click.active_action = Some("click".to_string());
    agent_click.updated_at_ms = t0 + 140;
    assert!(overlay.sync_from_presence(&agent_click).unwrap());
    assert_eq!(backend.render_count(), 3);
    assert_eq!(overlay.state_snapshot().ripple_count, 1);

    // Changed composed label (key_combo_chip) MUST re-render, then identical repeat deduplicates.
    let mut agent_chip = agent_move_2.clone();
    agent_chip.key_combo_chip = Some("⌘C".to_string());
    agent_chip.updated_at_ms = t0 + 170;
    assert!(overlay.sync_from_presence(&agent_chip).unwrap());
    assert_eq!(backend.render_count(), 4);
    agent_chip.updated_at_ms = t0 + 200;
    assert!(overlay.sync_from_presence(&agent_chip).unwrap());
    assert_eq!(backend.render_count(), 4);

    // 3. When target window becomes occluded, sync_from_presence auto-hides and returns Ok(false).
    backend.set_point_visible(false);
    let hides_before_occlude = backend.hide_count();
    let mut occluded_update = agent_chip.clone();
    occluded_update.updated_at_ms = t0 + 240;
    assert!(!overlay.sync_from_presence(&occluded_update).unwrap());
    assert!(backend.hide_count() > hides_before_occlude);
    assert!(!overlay.state_snapshot().visible);
    assert!(!overlay.state_snapshot().native_rendered);
    assert_eq!(backend.render_count(), 4);

    // 4. Once exposed again, even the exact same coordinates/label re-render cleanly.
    backend.set_point_visible(true);
    occluded_update.updated_at_ms = t0 + 280;
    assert!(overlay.sync_from_presence(&occluded_update).unwrap());
    assert_eq!(backend.render_count(), 5);
    assert!(overlay.state_snapshot().visible);

    // 5. CursorPresenceHub::hide_overlay_now() immediately hides the active overlay.
    let hides_before_now = backend.hide_count();
    presence.hide_overlay_now();
    assert_eq!(backend.hide_count(), hides_before_now + 1);
    assert!(!overlay.state_snapshot().visible);
    assert!(!overlay.state_snapshot().native_rendered);

    // 6. Desktop-scoped updates (no target window) suppress painting over Fabushi's own window.
    overlay.set_active_target_window(None);
    backend.set_covered_by_self(true);
    let mut desktop_over_self = agent_move.clone();
    desktop_over_self.x = 40;
    desktop_over_self.y = 40;
    desktop_over_self.label = "Desktop".to_string();
    desktop_over_self.updated_at_ms = t0 + 320;
    assert!(!overlay.sync_from_presence(&desktop_over_self).unwrap());
    assert!(!overlay.state_snapshot().visible);
    assert_eq!(backend.render_count(), 5);

    backend.set_covered_by_self(false);
    desktop_over_self.x = 900;
    desktop_over_self.y = 400;
    desktop_over_self.updated_at_ms = t0 + 360;
    assert!(overlay.sync_from_presence(&desktop_over_self).unwrap());
    assert!(overlay.state_snapshot().visible);
    assert_eq!(backend.render_count(), 6);
}

