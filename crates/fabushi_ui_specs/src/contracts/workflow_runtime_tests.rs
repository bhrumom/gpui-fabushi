use std::collections::BTreeMap;

use super::WorkflowRunNodeConfig;

#[test]
fn plugin_app_run_node_config_round_trips_and_validates() {
    let cfg = WorkflowRunNodeConfig::PluginApp {
        app_id: "com.fabushi.script-fetcher".to_string(),
        automation_id: Some("sync_daily".to_string()),
        params: BTreeMap::from([("limit".to_string(), "10".to_string())]),
    };
    assert_eq!(cfg.mode(), "plugin_app");
    assert_eq!(cfg.op_kind_str(), "plugin_app");
    assert!(cfg.is_zero_token());
    assert!(cfg.validate().is_ok());

    let raw = serde_json::to_string(&cfg).expect("serialize plugin_app");
    assert!(raw.contains("\"op\":\"plugin_app\""));
    let back: WorkflowRunNodeConfig = serde_json::from_str(&raw).expect("deserialize plugin_app");
    assert_eq!(back, cfg);

    let minimal = WorkflowRunNodeConfig::PluginApp {
        app_id: "com.fabushi.pure-script".to_string(),
        automation_id: None,
        params: BTreeMap::new(),
    };
    assert!(minimal.validate().is_ok());
    let minimal_json = serde_json::to_string(&minimal).expect("serialize minimal");
    assert!(!minimal_json.contains("automation_id"));
    assert!(!minimal_json.contains("params"));
    let back_minimal: WorkflowRunNodeConfig =
        serde_json::from_str(&minimal_json).expect("deserialize minimal");
    assert_eq!(back_minimal, minimal);
}

#[test]
fn plugin_app_run_node_config_rejects_empty_and_path_traversal() {
    let empty_app = WorkflowRunNodeConfig::PluginApp {
        app_id: "   ".to_string(),
        automation_id: None,
        params: BTreeMap::new(),
    };
    assert!(empty_app.validate().is_err());

    let traversal_app = WorkflowRunNodeConfig::PluginApp {
        app_id: "../etc/passwd".to_string(),
        automation_id: None,
        params: BTreeMap::new(),
    };
    assert!(traversal_app.validate().is_err());

    let slash_app = WorkflowRunNodeConfig::PluginApp {
        app_id: "a/b".to_string(),
        automation_id: None,
        params: BTreeMap::new(),
    };
    assert!(slash_app.validate().is_err());

    let bad_automation = WorkflowRunNodeConfig::PluginApp {
        app_id: "com.fabushi.ok".to_string(),
        automation_id: Some("../escape".to_string()),
        params: BTreeMap::new(),
    };
    assert!(bad_automation.validate().is_err());

    let empty_automation = WorkflowRunNodeConfig::PluginApp {
        app_id: "com.fabushi.ok".to_string(),
        automation_id: Some("   ".to_string()),
        params: BTreeMap::new(),
    };
    assert!(empty_automation.validate().is_err());
}
