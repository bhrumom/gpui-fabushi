//! Lean CI compatibility smoke tests for `openbot_runtime` platform services (Wave 2 hollowed).

use openbot_contracts::routines::{RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunPlace};
use openbot_contracts::workflows::WorkflowGraph;
use openbot_runtime::agent_lifecycle::CreateAgentRequest;
use openbot_runtime::platform::marketplace::openbot_marketplace_catalog;
use openbot_runtime::platform::routines::RoutineSaveRequest;
use openbot_runtime::platform::workflows::WorkflowSaveRequest;
use openbot_runtime::OpenBotHostRuntime;

#[test]
fn openbot_host_runtime_platform_smoke() {
    let dir = std::env::temp_dir().join(format!(
        "fabushi_openbot_m4_smoke_{}",
        uuid::Uuid::new_v4().simple()
    ));
    let rt = OpenBotHostRuntime::open(&dir).expect("open host runtime");
    assert!(rt.marketplace().list_connected_apps().is_empty());
    assert!(!openbot_marketplace_catalog().plugins.is_empty());

    let agent = rt
        .agents()
        .create_agent_full(CreateAgentRequest {
            name: "PlatformSmokeAgent".to_string(),
            ..Default::default()
        })
        .expect("create agent");

    let routine = rt
        .routines()
        .save_routine(RoutineSaveRequest {
            owner_id: agent.id.clone(),
            routine_id: None,
            is_channel: false,
            name: "SmokeRoutine".to_string(),
            instruction: "summarize status".to_string(),
            timezone: "UTC".to_string(),
            active: false,
            schedule: None,
            webhook_event_type: None,
            webhook_filters: Vec::new(),
            webhook_secret: None,
            limit_policy: RoutineLimitPolicy::Wait,
            missed_policy: RoutineMissedPolicy::Skip,
            run_in: RoutineRunPlace::Chat,
        })
        .expect("save routine");
    assert_eq!(routine.name, "SmokeRoutine");

    let wf = rt
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "SmokeWorkflow".to_string(),
            graph: WorkflowGraph::default(),
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save workflow");
    assert_eq!(wf.title, "SmokeWorkflow");
    assert_eq!(rt.workflows().list_workflows().expect("list").len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
