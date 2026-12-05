//! Pure-Rust deterministic headless `ui-probe` evaluator covering all 15 scenarios (`OB-F03`..`OB-F20`).
//!
//! Zero GPUI dependency — shared by both `gpui_telegram_cli` and `gpui_telegram_desktop`.

pub mod ask_ui;
pub mod ask_ui_raw;
pub mod channel;
pub mod composer;
pub mod conversation;
pub mod fusion;
pub mod os_surfaces_cua;
pub mod os_surfaces_dock;
pub mod os_surfaces_win;
pub mod pages;
pub mod shell;
pub mod shell_sidebar;
pub mod workflow;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::avatar::{
    probe_avatar_horizon_cull, probe_avatar_mid_morph, probe_crew_pile_physics,
    probe_crew_pile_reduced_motion_and_broken_url,
};
use crate::theme::{probe_theme_hot_reload, probe_theme_sweep_reduced_motion};

use self::channel::eval_channel_conversation_recovery;
use self::composer::eval_composer_queue_sidepanel;
use self::conversation::eval_conversation_virtualized;
use self::fusion::{
    DualSurfaceFusionSnapshot, classify_unified_avatar_spec, resolve_goutte_fallback_shape,
};
use self::os_surfaces_cua::evaluate_desktop_os_surfaces_probe;
use self::pages::eval_workflow_canvas_pages;
use self::shell::eval_openbot_shell;

/// All 15 canonical `ui-probe --scenario` identifiers.
pub const ALL_UI_PROBE_SCENARIOS: [&str; 15] = [
    "openbot-shell",
    "conversation-virtualized",
    "composer-queue-sidepanel",
    "channel-conversation-recovery",
    "workflow-canvas-pages",
    "desktop-os-surfaces",
    "workspace-routing",
    "workspace-switch-theme-isolation",
    "telegram-bidirectional-fusion",
    "crew-pile-physics",
    "crew-pile-reduced-motion-and-broken-url",
    "avatar-horizon-cull",
    "avatar-mid-morph",
    "theme-hot-reload",
    "theme-sweep-reduced-motion",
];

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

/// Live database-backed snapshot passed from `gpui_telegram_cli` / runtime into `ui-probe`
/// for scenarios that project real agents, channels, and channel members (`OB-F17`, `OB-F20`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveFusionSnapshot {
    pub projected_agent_peers: usize,
    pub projected_channel_peers: usize,
    pub mention_candidates: Vec<String>,
    pub channel_members_by_id: HashMap<String, Vec<String>>,
}

/// Evaluates any of the 15 canonical `ui-probe` scenarios deterministically.
///
/// `scenario_arg` may be either a bare scenario name (e.g. `"openbot-shell"`) or a JSON object
/// containing `"scenario": "<name>"` alongside scenario-specific parameters.
pub fn evaluate_ui_probe(
    scenario_arg: &str,
    data_dir: &Path,
    live_fusion: Option<&LiveFusionSnapshot>,
) -> Result<Value, UiProbeError> {
    let trimmed = scenario_arg.trim();
    if trimmed.is_empty() {
        return Err(UiProbeError::Validation(
            "ui-probe scenario name must not be empty".to_string(),
        ));
    }

    let (scenario_name, params): (String, Value) = if trimmed.starts_with('{') {
        let parsed: Value = serde_json::from_str(trimmed).map_err(|err| {
            UiProbeError::Validation(format!("malformed scenario JSON syntax: {err}"))
        })?;
        let obj = parsed.as_object().ok_or_else(|| {
            UiProbeError::Validation("scenario JSON payload must be a JSON object".to_string())
        })?;
        let name = obj
            .get("scenario")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                UiProbeError::Validation(
                    "scenario JSON object must include a non-empty string 'scenario'".to_string(),
                )
            })?
            .to_string();
        (name, parsed)
    } else {
        (trimmed.to_string(), json!({}))
    };

    match scenario_name.as_str() {
        "openbot-shell" => eval_openbot_shell(&params, data_dir),
        "conversation-virtualized" => eval_conversation_virtualized(&params),
        "composer-queue-sidepanel" => eval_composer_queue_sidepanel(&params),
        "channel-conversation-recovery" => {
            eval_channel_conversation_recovery(&params, live_fusion)
        }
        "workflow-canvas-pages" => eval_workflow_canvas_pages(&params),
        "desktop-os-surfaces" => eval_desktop_os_surfaces(&params),
        "workspace-routing"
        | "workspace-switch-theme-isolation"
        | "telegram-bidirectional-fusion" => eval_dual_surface_fusion(&params, live_fusion),
        "crew-pile-physics" => Ok(json!({ "crew_pile": probe_crew_pile_physics(None, None) })),
        "crew-pile-reduced-motion-and-broken-url" => Ok(json!({
            "crew_pile_reduced": probe_crew_pile_reduced_motion_and_broken_url(None, None)
        })),
        "avatar-horizon-cull" => Ok(json!({ "horizon_gaze": probe_avatar_horizon_cull() })),
        "avatar-mid-morph" => Ok(json!({ "mid_morph": probe_avatar_mid_morph() })),
        "theme-hot-reload" => probe_theme_hot_reload(Some(data_dir))
            .map(|report| json!({ "hot_reload": report }))
            .map_err(|err| UiProbeError::Execution(err.to_string())),
        "theme-sweep-reduced-motion" => Ok(json!({
            "theme_sweep": probe_theme_sweep_reduced_motion(true)
        })),
        other => Err(UiProbeError::Validation(format!(
            "unknown ui-probe scenario '{other}': unsupported probe identifier"
        ))),
    }
}

fn eval_desktop_os_surfaces(params: &Value) -> Result<Value, UiProbeError> {
    let report = evaluate_desktop_os_surfaces_probe(params)
        .map_err(|err| UiProbeError::Validation(err.to_string()))?;
    Ok(json!({ "os_surfaces": report }))
}

fn eval_dual_surface_fusion(
    params: &Value,
    live_fusion: Option<&LiveFusionSnapshot>,
) -> Result<Value, UiProbeError> {
    let shortcut = params.get("shortcut").and_then(Value::as_str);
    let switch_sequence: Option<Vec<String>> = params
        .get("switch_sequence")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let tdesktop_mode = params.get("tdesktop_mode").and_then(Value::as_str);

    let snap = DualSurfaceFusionSnapshot::evaluate(
        shortcut,
        switch_sequence.as_deref(),
        tdesktop_mode,
    );

    let mut avatar_engines: BTreeMap<String, String> = BTreeMap::new();
    if let Some(specs) = params.get("avatar_specs").and_then(Value::as_array) {
        for spec_val in specs {
            if let Some(spec) = spec_val.as_str() {
                avatar_engines.insert(
                    spec.to_string(),
                    classify_unified_avatar_spec(spec).to_string(),
                );
            }
        }
    }

    let projected_agent_peers = live_fusion.map_or(0, |lf| lf.projected_agent_peers);
    let projected_channel_peers = live_fusion.map_or(0, |lf| lf.projected_channel_peers);
    let mention_candidates = live_fusion
        .map(|lf| lf.mention_candidates.clone())
        .unwrap_or_default();

    Ok(json!({
        "active_panel": snap.active_panel,
        "nav_destination": snap.nav_destination,
        "tdesktop_mode": snap.tdesktop_mode,
        "openbot_shell": snap.openbot_shell,
        "telegram_baseline": snap.telegram_baseline,
        "bidirectional": {
            "projected_agent_peers": projected_agent_peers,
            "projected_channel_peers": projected_channel_peers,
            "mention_candidates": mention_candidates,
            "avatar_engines": avatar_engines,
            "resolved_goutte_shape": resolve_goutte_fallback_shape(),
        }
    }))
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
                "fabushi_ui_specs_probe_{label}_{}_{seq}",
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
        use self::shell_sidebar::{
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
            .expect("openbot-shell probe must clamp 5-level chains and break cycles");
        let depths = val["openbot_shell"]["resolved_folder_depths"]
            .as_object()
            .expect("resolved_folder_depths must be an object");
        assert!(depths.values().all(|v| v.as_u64().unwrap_or(99) <= 2));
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
            strict_cyc.code == "folder_cycle" || strict_cyc.code == "folder_depth_exceeded"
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
