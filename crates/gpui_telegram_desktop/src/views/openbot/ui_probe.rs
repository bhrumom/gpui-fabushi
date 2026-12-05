//! Deterministic headless `ui-probe` evaluator covering all 15 OpenBot E2E scenarios (`OB-F03`..`OB-F20`).
//!
//! Delegates to `fabushi_ui_specs::ui_probe` while preserving the exact desktop export surface
//! (`ALL_UI_PROBE_SCENARIOS`, `UiProbeError`, `LiveFusionSnapshot`, `evaluate_ui_probe`).

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use fabushi_ui_specs::ui_probe as specs_probe;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// All 15 canonical `openbot ui-probe --scenario` identifiers.
pub const ALL_UI_PROBE_SCENARIOS: [&str; 15] = specs_probe::ALL_UI_PROBE_SCENARIOS;

/// Structured domain error emitted by [`evaluate_ui_probe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiProbeError {
    Validation(String),
    Forbidden(String),
    Execution(String),
}

impl UiProbeError {
    pub const fn exit_code(&self) -> i32 {
        match self {
            Self::Validation(_) => 2,
            Self::Forbidden(_) => 4,
            Self::Execution(_) => 1,
        }
    }

    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::Validation(_) => "validation_error",
            Self::Forbidden(_) => "forbidden",
            Self::Execution(_) => "execution_error",
        }
    }
}

impl fmt::Display for UiProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(msg) | Self::Forbidden(msg) | Self::Execution(msg) => {
                write!(f, "{msg}")
            }
        }
    }
}

impl std::error::Error for UiProbeError {}

/// Live database-backed snapshot passed into `ui-probe` for scenarios that project real agents,
/// channels, and channel members (`OB-F17`, `OB-F20`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveFusionSnapshot {
    pub projected_agent_peers: usize,
    pub projected_channel_peers: usize,
    pub mention_candidates: Vec<String>,
    pub channel_members_by_id: HashMap<String, Vec<String>>,
}

/// Evaluates any of the 15 canonical `openbot ui-probe` scenarios deterministically by delegating
/// to `fabushi_ui_specs::ui_probe::evaluate_ui_probe`.
pub fn evaluate_ui_probe(
    scenario_arg: &str,
    data_dir: &Path,
    live_fusion: Option<&LiveFusionSnapshot>,
) -> Result<Value, UiProbeError> {
    let specs_live = live_fusion.map(|lf| specs_probe::LiveFusionSnapshot {
        projected_agent_peers: lf.projected_agent_peers,
        projected_channel_peers: lf.projected_channel_peers,
        mention_candidates: lf.mention_candidates.clone(),
        channel_members_by_id: lf.channel_members_by_id.clone(),
    });
    specs_probe::evaluate_ui_probe(scenario_arg, data_dir, specs_live.as_ref()).map_err(|err| {
        match err {
            specs_probe::UiProbeError::Validation(msg) => UiProbeError::Validation(msg),
            specs_probe::UiProbeError::Forbidden(msg) => UiProbeError::Forbidden(msg),
            specs_probe::UiProbeError::Execution(msg) => UiProbeError::Execution(msg),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct ScopedTestDir(std::path::PathBuf);

    impl ScopedTestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "openbot_ui_probe_{label}_{}_{seq}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&dir);
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScopedTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ui_probe_rejects_malformed_json_and_unknown_scenario() {
        let dir = ScopedTestDir::new("errors");
        let bad = evaluate_ui_probe("{bad", dir.path(), None).expect_err("malformed json");
        assert_eq!(bad.exit_code(), 2);
        assert!(bad.to_string().to_ascii_lowercase().contains("json"));

        let unk = evaluate_ui_probe("no-such-probe", dir.path(), None).expect_err("unknown");
        assert_eq!(unk.exit_code(), 2);
        assert!(unk.to_string().to_ascii_lowercase().contains("unknown"));
    }

    #[test]
    fn ui_probe_openbot_shell_corrupt_json_and_responsive_bounds() {
        let dir = ScopedTestDir::new("shell");
        std::fs::write(dir.path().join("openbot-sidebar-v1.json"), b"{corrupt").unwrap();
        std::fs::write(dir.path().join("openbot-rail-v1.json"), b"\xff\x00bad").unwrap();

        let res = evaluate_ui_probe("openbot-shell", dir.path(), None).expect("corrupt fallback");
        let sh = &res["openbot_shell"];
        assert_eq!(sh["page_rail_count"], 11);
        assert_eq!(sh["sidebar_width_px"], 280);
        assert_eq!(sh["sidebar_compact_px"], 88);
        assert_eq!(sh["beam_duration_ms"], 1400);

        let below = evaluate_ui_probe(
            r#"{"scenario":"openbot-shell","server_view":"rail","platform":"linux","window_width_px":759}"#,
            dir.path(),
            None,
        )
        .unwrap();
        assert_eq!(below["openbot_shell"]["sidebar_compact"], true);

        let above = evaluate_ui_probe(
            r#"{"scenario":"openbot-shell","server_view":"rail","platform":"linux","window_width_px":801}"#,
            dir.path(),
            None,
        )
        .unwrap();
        assert_eq!(above["openbot_shell"]["sidebar_compact"], false);
    }

    #[test]
    fn ui_probe_conversation_composer_channel_and_pages_contracts() {
        let dir = ScopedTestDir::new("contracts");

        let conv = evaluate_ui_probe(
            r#"{"scenario":"conversation-virtualized","message_length":25000,"inject_corrupt_row":true,"subagents":[{"id":"s1","status":"running"},{"id":"s2","status":"finished"}]}"#,
            dir.path(),
            None,
        )
        .unwrap();
        assert_eq!(conv["conversation"]["collapsed"], true);
        assert_eq!(conv["conversation"]["row_boundary_isolated"], true);
        assert_eq!(conv["conversation"]["subagent_dock"]["in_ms"], 340);
        assert_eq!(conv["conversation"]["subagent_dock"]["running"], 1);

        let comp = evaluate_ui_probe(
            r#"{"scenario":"composer-queue-sidepanel","trigger":"@","query":"auth","in_channel":true,"paste_length":4500,"active_turn_routine":true,"press_tab_steer":true}"#,
            dir.path(),
            None,
        )
        .unwrap();
        assert_eq!(comp["composer_probe"]["pasted_as_file"], true);
        assert_eq!(comp["composer_probe"]["queue_panel"]["steer_refused"], true);
        assert_eq!(comp["composer_probe"]["side_panel"]["max_splits"], 2);

        let mut live = LiveFusionSnapshot {
            projected_agent_peers: 2,
            projected_channel_peers: 1,
            mention_candidates: vec!["FusionAlpha".to_string(), "FusionBeta".to_string()],
            channel_members_by_id: HashMap::new(),
        };
        live.channel_members_by_id.insert(
            "ch-1".to_string(),
            vec!["a1".to_string(), "a2".to_string(), "a3".to_string()],
        );
        let ch = evaluate_ui_probe(
            r#"{"scenario":"channel-conversation-recovery","channel_id":"ch-1","stopped_tasks":[{"task_id":"t1","owner_agent_id":"a1"}]}"#,
            dir.path(),
            Some(&live),
        )
        .unwrap();
        assert_eq!(ch["channel_ui"]["icon_catalog_count"], 20);
        let cands = ch["channel_ui"]["stopped_tasks_banner"]["reassign_candidates"]
            .as_array()
            .unwrap();
        assert_eq!(cands.len(), 2);
        assert!(cands.iter().all(|v| v != "a1"));

        let pages = evaluate_ui_probe(
            r#"{"scenario":"workflow-canvas-pages","settings_tab":"hosted-servers","chat_window":false}"#,
            dir.path(),
            None,
        )
        .unwrap();
        assert_eq!(pages["pages_probe"]["resolved_settings_tab"], "billing");
        assert_eq!(
            pages["pages_probe"]["app_settings_tabs"].as_array().unwrap().len(),
            14
        );

        let os = evaluate_ui_probe("desktop-os-surfaces", dir.path(), None).unwrap();
        assert_eq!(os["os_surfaces"]["surfaces"].as_array().unwrap().len(), 7);

        let fusion = evaluate_ui_probe(
            r#"{"scenario":"telegram-bidirectional-fusion","avatar_specs":["classic","blob","bloub:goutte","plush:a1","unknown:foo"]}"#,
            dir.path(),
            Some(&live),
        )
        .unwrap();
        assert_eq!(fusion["bidirectional"]["projected_agent_peers"], 2);
        assert_eq!(fusion["bidirectional"]["avatar_engines"]["blob"], "grok_bot");
        assert_eq!(
            fusion["bidirectional"]["avatar_engines"]["bloub:goutte"],
            "bloub_flat"
        );
        assert_ne!(fusion["bidirectional"]["resolved_goutte_shape"], "goutte");
    }

    #[test]
    fn ui_probe_all_six_m2_scenarios_succeed() {
        let dir = ScopedTestDir::new("m2");
        for name in [
            "crew-pile-physics",
            "crew-pile-reduced-motion-and-broken-url",
            "avatar-horizon-cull",
            "avatar-mid-morph",
            "theme-hot-reload",
            "theme-sweep-reduced-motion",
        ] {
            let val = evaluate_ui_probe(name, dir.path(), None)
                .unwrap_or_else(|e| panic!("M2 probe '{name}' failed: {e}"));
            assert!(val.is_object(), "probe '{name}' must return JSON object");
        }
    }

    #[test]
    fn ui_probe_openbot_shell_clamps_5_level_chain_and_breaks_cycles() {
        use super::super::shell_state::{
            SidebarLayoutSnapshot, SidebarSection, validate_sidebar_layout_strict,
        };

        let dir = ScopedTestDir::new("f14_03_clamp");
        let payload = serde_json::json!({
            "scenario": "openbot-shell",
            "sidebar_layout": {
                "sections": [
                    {"id": "d0", "name": "Level 0", "parent_id": null, "collapsed": false},
                    {"id": "d1", "name": "Level 1", "parent_id": "d0", "collapsed": false},
                    {"id": "d2", "name": "Level 2", "parent_id": "d1", "collapsed": false},
                    {"id": "d3", "name": "Level 3", "parent_id": "d2", "collapsed": false},
                    {"id": "d4", "name": "Level 4", "parent_id": "d3", "collapsed": false},
                    {"id": "cyc_a", "name": "Cycle A", "parent_id": "cyc_b", "collapsed": false},
                    {"id": "cyc_b", "name": "Cycle B", "parent_id": "cyc_a", "collapsed": false}
                ],
                "order": ["d0", "d1", "d2", "d3", "d4", "cyc_a", "cyc_b", "people", "unassigned"],
                "agent_assignments": {},
                "agent_order": [],
                "revision": 1
            }
        });
        let raw_spec = serde_json::to_string(&payload).unwrap();
        let val = evaluate_ui_probe(&raw_spec, dir.path(), None)
            .expect("openbot-shell probe must clamp 5-level chains and break cycles (TEST-T2-OB-F14-03)");
        let depths = val["openbot_shell"]["resolved_folder_depths"]
            .as_object()
            .expect("resolved_folder_depths must be an object");
        assert!(
            depths.values().all(|v| v.as_u64().unwrap_or(99) <= 2),
            "every resolved folder depth must be clamped <= 2: {depths:?}"
        );
        assert_eq!(depths.get("d0").and_then(Value::as_u64), Some(0));
        assert_eq!(depths.get("d1").and_then(Value::as_u64), Some(1));
        assert_eq!(depths.get("d2").and_then(Value::as_u64), Some(2));
        assert_eq!(depths.get("d3").and_then(Value::as_u64), Some(2));
        assert_eq!(depths.get("d4").and_then(Value::as_u64), Some(2));
        assert_eq!(depths.get("cyc_a").and_then(Value::as_u64), Some(0));
        assert_eq!(depths.get("cyc_b").and_then(Value::as_u64), Some(0));

        let cyclic_snap: SidebarLayoutSnapshot =
            serde_json::from_value(payload["sidebar_layout"].clone()).unwrap();
        let strict_cyc = validate_sidebar_layout_strict(&cyclic_snap)
            .expect_err("strict validator must reject cycle/depth");
        assert!(
            strict_cyc.code == "folder_cycle" || strict_cyc.code == "folder_depth_exceeded",
            "unexpected strict error code: {}",
            strict_cyc.code
        );

        let only_cycle = SidebarLayoutSnapshot {
            sections: vec![
                SidebarSection {
                    id: "cyc_a".into(),
                    name: "Cycle A".into(),
                    parent_id: Some("cyc_b".into()),
                    collapsed: false,
                },
                SidebarSection {
                    id: "cyc_b".into(),
                    name: "Cycle B".into(),
                    parent_id: Some("cyc_a".into()),
                    collapsed: false,
                },
            ],
            order: vec![
                "cyc_a".into(),
                "cyc_b".into(),
                "people".into(),
                "unassigned".into(),
            ],
            ..SidebarLayoutSnapshot::default()
        };
        assert_eq!(
            validate_sidebar_layout_strict(&only_cycle)
                .expect_err("strict validator must reject folder cycle")
                .code,
            "folder_cycle"
        );

        let deep_acyclic = SidebarLayoutSnapshot {
            sections: vec![
                SidebarSection {
                    id: "s1".into(),
                    name: "L0".into(),
                    parent_id: None,
                    collapsed: false,
                },
                SidebarSection {
                    id: "s2".into(),
                    name: "L1".into(),
                    parent_id: Some("s1".into()),
                    collapsed: false,
                },
                SidebarSection {
                    id: "s3".into(),
                    name: "L2".into(),
                    parent_id: Some("s2".into()),
                    collapsed: false,
                },
                SidebarSection {
                    id: "s4".into(),
                    name: "L3".into(),
                    parent_id: Some("s3".into()),
                    collapsed: false,
                },
            ],
            order: vec![
                "s1".into(),
                "s2".into(),
                "s3".into(),
                "s4".into(),
                "people".into(),
                "unassigned".into(),
            ],
            ..SidebarLayoutSnapshot::default()
        };
        assert_eq!(
            validate_sidebar_layout_strict(&deep_acyclic)
                .expect_err("strict validator must reject 4-level acyclic nesting")
                .code,
            "folder_depth_exceeded"
        );
    }
}
