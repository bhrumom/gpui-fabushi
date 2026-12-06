//! Wave 2 Desktop Hardening & Algorithmic >=100x Speedup Proof Integration Suite.
//!
//! Pure headless Rust tests (ZERO display server / `Application::headless()` calls) verifying:
//! 1. `FabushiBotFusionRuntime` honest execution (zero fake routine/workflow/side-question stubs),
//!    real executor delegation, deterministic condition predicates, and fail-closed corrupt JSON
//!    quarantine (never silently wiping user data).
//! 2. `local_subscription_bridge::ensure_owner_only_credential_dir` fail-closed `0o700` & symlink rejection.
//! 3. `account_isolation::AccountStorageLayout` corrupt registry quarantine & `0o600` atomic writes.
//! 4. `shell_truth::reconcile_remote_and_local_messages` exact equivalence + >=100x algorithmic speedup.
//! 5. `conversation_stage::RowHeightCache` Fenwick tree exact equivalence + >=100x algorithmic speedup.
//! 6. `DesktopLocalIpcHandler` fail-closed `assist.allow` and `device.power` parameter validation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use fabushi_remote_engine::ipc::LocalIpcHandler;
use fabushi_ui_specs::contracts::routines::{
    RoutineLimitPolicy, RoutineMissedPolicy, RoutineRunKind, RoutineRunPlace,
};
use fabushi_ui_specs::contracts::workflows::{
    WorkflowBranch, WorkflowEdge, WorkflowFieldValue, WorkflowGraph, WorkflowNode,
    WorkflowNodeKind, WorkflowPoint, WorkflowPortType,
};
use gpui_telegram_client::{ClientConfig, TelegramClient};
use gpui_telegram_desktop::views::app_shell::account_isolation::{
    AccountStorageLayout, AccountsRegistryFile,
};
use gpui_telegram_desktop::views::app_shell::bot_fusion_runtime::{
    FabushiBotFusionRuntime, FusionRoutineRecord, RoutineRunOutcome, RoutineRunRequest,
    RoutineSaveRequest, RoutineStepExecutor, SideQuestionInput, WorkflowRunRequest,
    WorkflowSaveRequest, WorkflowStepExecutor,
};
use gpui_telegram_desktop::views::app_shell::desktop_ipc_host::DesktopLocalIpcHandler;
use gpui_telegram_desktop::views::app_shell::local_subscription_bridge::ensure_owner_only_credential_dir;
use gpui_telegram_desktop::views::app_shell::shell_bot_fusion::build_starter_approval_workflow_graph;
use gpui_telegram_desktop::views::app_shell::shell_truth::reconcile_remote_and_local_messages;
use gpui_telegram_desktop::views::conversation_stage::{
    AgentPlanCardModel, DeliveryStatus, MessageContent, MessageDirection, MessageItemModel,
    RowHeightCache, compute_attachment,
};
use gpui_telegram_proto::remote_control_contracts::LocalIpcRequest;

struct StubWorkflowExecutor;

impl WorkflowStepExecutor for StubWorkflowExecutor {
    fn execute_node(
        &self,
        node: &WorkflowNode,
        upstream_output: Option<&str>,
        payload: Option<&str>,
    ) -> Result<String, String> {
        Ok(format!(
            "executed:{}:{}:{}",
            node.id,
            upstream_output.unwrap_or("none"),
            payload.unwrap_or("none")
        ))
    }
}

struct StubRoutineExecutor;

impl RoutineStepExecutor for StubRoutineExecutor {
    fn run_routine(
        &self,
        routine: &FusionRoutineRecord,
        _req: &RoutineRunRequest,
    ) -> Result<RoutineRunOutcome, String> {
        Ok(RoutineRunOutcome {
            run_id: format!("exec-{}", routine.id),
            status: "completed".to_string(),
        })
    }
}

fn zero_token_approval_graph() -> WorkflowGraph {
    let mut approval_fields = BTreeMap::new();
    approval_fields.insert(
        "title".to_string(),
        WorkflowFieldValue::Text("Approval Gate".to_string()),
    );
    approval_fields.insert(
        "prompt".to_string(),
        WorkflowFieldValue::Text("Confirm delivery".to_string()),
    );
    WorkflowGraph {
        nodes: vec![
            WorkflowNode {
                id: "n-trigger".to_string(),
                kind: WorkflowNodeKind::Trigger,
                at: WorkflowPoint { x: 0.0, y: 0.0 },
                size: None,
                locked: None,
                fields: BTreeMap::new(),
                schedule: None,
            },
            WorkflowNode {
                id: "n-approval".to_string(),
                kind: WorkflowNodeKind::Approval,
                at: WorkflowPoint { x: 200.0, y: 0.0 },
                size: None,
                locked: None,
                fields: approval_fields,
                schedule: None,
            },
            WorkflowNode {
                id: "n-output".to_string(),
                kind: WorkflowNodeKind::Output,
                at: WorkflowPoint { x: 400.0, y: 0.0 },
                size: None,
                locked: None,
                fields: BTreeMap::new(),
                schedule: None,
            },
        ],
        edges: vec![
            WorkflowEdge {
                id: "e-1".to_string(),
                from: "n-trigger".to_string(),
                to: "n-approval".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-2".to_string(),
                from: "n-approval".to_string(),
                to: "n-output".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
        ],
        strokes: Vec::new(),
    }
}

#[test]
fn bot_fusion_zero_token_approval_persists_and_starter_workflow_gates_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");

    // 1. Starter graph validates and places Approval before Agent.
    let starter = build_starter_approval_workflow_graph("agent-123", "Nexo");
    assert_eq!(starter.nodes.len(), 4);
    assert_eq!(starter.edges.len(), 3);
    starter.validate().expect("starter graph must validate");

    // 2. Zero-token workflow (Trigger -> Approval -> Output) pauses, survives restart, and completes.
    let saved_det = rt
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "Zero-Token Approval".to_string(),
            graph: zero_token_approval_graph(),
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save det workflow");
    let paused = rt
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: saved_det.workflow_id,
            run_id: None,
            payload: Some("deploy-plan".to_string()),
            approve_node: None,
            reject_node: None,
            idempotency_key: None,
        })
        .expect("run det workflow");
    assert_eq!(paused.status, "approval");
    assert_eq!(paused.pending_approval_node.as_deref(), Some("n-approval"));

    let reloaded = FabushiBotFusionRuntime::open(dir.path()).expect("reload runtime");
    let resumed = reloaded
        .workflows()
        .decide_approval(&paused.run_id, "n-approval", true)
        .expect("approve det workflow");
    assert_eq!(resumed.status, "completed");
    assert!(
        resumed
            .steps
            .iter()
            .any(|s| s.node_id == "n-output" && s.status == "done")
    );

    // 3. Starter 4-node graph pauses at Approval; approving WITHOUT executor marks Agent `unavailable`
    //    and blocks Output (NEVER faking `done`/`completed`).
    let saved_starter = reloaded
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "Starter Approval".to_string(),
            graph: starter,
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save starter");
    let paused_s = reloaded
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: saved_starter.workflow_id.clone(),
            run_id: None,
            payload: Some("release-v3".to_string()),
            approve_node: None,
            reject_node: None,
            idempotency_key: None,
        })
        .expect("run starter");
    assert_eq!(paused_s.status, "approval");

    let unavail = reloaded
        .workflows()
        .decide_approval(&paused_s.run_id, "n-approval", true)
        .expect("approve starter without executor");
    assert_eq!(unavail.status, "unavailable");
    assert!(
        unavail
            .steps
            .iter()
            .any(|s| s.node_id == "n-agent" && s.status == "unavailable")
    );
    assert!(!unavail.steps.iter().any(|s| s.node_id == "n-output"));

    // 4. With real executor wired, Agent executes genuinely and feeds Output.
    let rt_exec = reloaded.with_workflow_executor(Arc::new(StubWorkflowExecutor));
    let paused_e = rt_exec
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: saved_starter.workflow_id,
            run_id: None,
            payload: Some("release-v3".to_string()),
            approve_node: None,
            reject_node: None,
            idempotency_key: None,
        })
        .expect("run with executor");
    let done = rt_exec
        .workflows()
        .decide_approval(&paused_e.run_id, "n-approval", true)
        .expect("approve with executor");
    assert_eq!(done.status, "completed");
    let out_step = done
        .steps
        .iter()
        .find(|s| s.node_id == "n-output")
        .expect("output step");
    assert_eq!(
        out_step.output.as_deref(),
        Some("executed:n-agent:approved:release-v3")
    );
}

#[test]
fn bot_fusion_condition_routine_side_question_never_fake_success_and_quarantines_corrupt_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let rt = FabushiBotFusionRuntime::open(dir.path()).expect("open runtime");

    // 1. Condition without predicate or executor -> unavailable (never silently true).
    let cond_graph = WorkflowGraph {
        nodes: vec![
            WorkflowNode {
                id: "n-trigger".to_string(),
                kind: WorkflowNodeKind::Trigger,
                at: WorkflowPoint { x: 0.0, y: 0.0 },
                size: None,
                locked: None,
                fields: BTreeMap::new(),
                schedule: None,
            },
            WorkflowNode {
                id: "n-cond".to_string(),
                kind: WorkflowNodeKind::Condition,
                at: WorkflowPoint { x: 200.0, y: 0.0 },
                size: None,
                locked: None,
                fields: BTreeMap::new(),
                schedule: None,
            },
            WorkflowNode {
                id: "n-yes".to_string(),
                kind: WorkflowNodeKind::Output,
                at: WorkflowPoint { x: 400.0, y: 0.0 },
                size: None,
                locked: None,
                fields: BTreeMap::new(),
                schedule: None,
            },
        ],
        edges: vec![
            WorkflowEdge {
                id: "e-1".to_string(),
                from: "n-trigger".to_string(),
                to: "n-cond".to_string(),
                port_type: WorkflowPortType::Text,
                branch: None,
            },
            WorkflowEdge {
                id: "e-2".to_string(),
                from: "n-cond".to_string(),
                to: "n-yes".to_string(),
                port_type: WorkflowPortType::Text,
                branch: Some(WorkflowBranch::Yes),
            },
        ],
        strokes: Vec::new(),
    };
    let wf = rt
        .workflows()
        .save_workflow(WorkflowSaveRequest {
            workflow_id: None,
            title: "Empty Condition".to_string(),
            graph: cond_graph,
            raw_json_bytes: None,
            allow_loops: false,
            base_revision: None,
        })
        .expect("save cond");
    let res = rt
        .workflows()
        .run_workflow(WorkflowRunRequest {
            workflow_id: wf.workflow_id,
            run_id: None,
            payload: Some("data".to_string()),
            approve_node: None,
            reject_node: None,
            idempotency_key: None,
        })
        .expect("run cond");
    assert_eq!(res.status, "unavailable");
    assert!(!res.steps.iter().any(|s| s.node_id == "n-yes"));

    // 2. Routine without executor returns structured unavailable error; unknown routine rejected.
    let saved_routine = rt
        .routines()
        .save_routine(RoutineSaveRequest {
            owner_id: "agent-1".to_string(),
            routine_id: None,
            is_channel: false,
            name: "Daily Audit".to_string(),
            instruction: "Check health".to_string(),
            timezone: "UTC".to_string(),
            active: true,
            schedule: None,
            webhook_event_type: None,
            webhook_filters: Vec::new(),
            webhook_secret: None,
            limit_policy: RoutineLimitPolicy::Wait,
            missed_policy: RoutineMissedPolicy::Skip,
            run_in: RoutineRunPlace::Chat,
        })
        .expect("save routine");
    let r_err = rt
        .routines()
        .run_routine(RoutineRunRequest {
            owner_id: "agent-1".to_string(),
            routine_id: saved_routine.id.clone(),
            is_channel: false,
            kind: RoutineRunKind::Manual,
            source: None,
            payload: None,
            wait_id: None,
            quiet_no_update: false,
            report_text: None,
            await_events: Vec::new(),
        })
        .expect_err("routine without executor must not fake completed");
    assert!(r_err.contains("routine_executor_unavailable"));

    let rt_r = rt.with_routine_executor(Arc::new(StubRoutineExecutor));
    let r_ok = rt_r
        .routines()
        .run_routine(RoutineRunRequest {
            owner_id: "agent-1".to_string(),
            routine_id: saved_routine.id.clone(),
            is_channel: false,
            kind: RoutineRunKind::Manual,
            source: None,
            payload: None,
            wait_id: None,
            quiet_no_update: false,
            report_text: None,
            await_events: Vec::new(),
        })
        .expect("routine with executor succeeds");
    assert_eq!(r_ok.status, "completed");

    // 3. Side question without executor returns unavailable.
    let sq_err = rt
        .scheduler()
        .ask_side_question(SideQuestionInput {
            agent_id: "agent-1".to_string(),
            question: "Summarize logs".to_string(),
            task_id: None,
            earlier: Vec::new(),
        })
        .expect_err("side question without executor must not fake Ok");
    assert!(sq_err.contains("side_question_executor_unavailable"));

    // 4. Corrupt JSON state file is atomically quarantined instead of silently wiped.
    let corrupt_dir = tempfile::tempdir().expect("corrupt dir");
    let state_path = corrupt_dir.path().join("fabushi-fusion-state.json");
    let corrupt_bytes = b"{\"agents\":[{\"id\":\"precious\", BROKEN";
    std::fs::write(&state_path, corrupt_bytes).expect("write corrupt state");
    let err = match FabushiBotFusionRuntime::open(corrupt_dir.path()) {
        Ok(_) => panic!("corrupt state JSON must fail closed"),
        Err(e) => e,
    };
    assert!(err.contains("corrupt Fabushi Bot Fusion state"));
    assert!(!state_path.exists());
    let backups: Vec<PathBuf> = std::fs::read_dir(corrupt_dir.path())
        .expect("read dir")
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("fabushi-fusion-state.json.corrupt."))
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read(&backups[0]).expect("read backup"), corrupt_bytes);
}

#[cfg(unix)]
#[test]
fn isolated_credential_dir_enforces_0700_and_rejects_symlinks_fail_closed() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().expect("tempdir");
    let slot = dir.path().join("codex").join("slot-a");
    ensure_owner_only_credential_dir(&slot, "slot", "codex").expect("create 0700 slot");
    let mode = std::fs::symlink_metadata(&slot)
        .expect("stat slot")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700);

    let loose = dir.path().join("loose");
    std::fs::create_dir_all(&loose).expect("mkdir loose");
    std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).expect("chmod 0755");
    ensure_owner_only_credential_dir(&loose, "loose", "codex").expect("tighten to 0700");
    assert_eq!(
        std::fs::symlink_metadata(&loose)
            .expect("stat loose")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let target = dir.path().join("target");
    std::fs::create_dir_all(&target).expect("mkdir target");
    let link = dir.path().join("evil-link");
    symlink(&target, &link).expect("symlink");
    assert!(
        ensure_owner_only_credential_dir(&link, "symlink", "codex").is_err(),
        "symlink must be rejected fail-closed"
    );
}

#[test]
fn account_isolation_quarantines_corrupt_registry_and_enforces_0600() {
    let dir = tempfile::tempdir().expect("tempdir");
    let layout = AccountStorageLayout::new(dir.path());
    layout.ensure_global_dir();
    let reg_path = layout.registry_path();
    let corrupt = b"{ bad registry json";
    std::fs::write(&reg_path, corrupt).expect("write corrupt");

    let loaded = layout.load_registry();
    assert!(loaded.accounts.is_empty());
    assert!(!reg_path.exists());
    let backups: Vec<PathBuf> = std::fs::read_dir(layout.global_dir())
        .expect("read global")
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("accounts_registry.json.corrupt."))
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read(&backups[0]).expect("read backup"), corrupt);

    layout
        .save_registry(&AccountsRegistryFile::default())
        .expect("save registry");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&reg_path)
            .expect("stat reg")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn desktop_ipc_host_rejects_missing_assist_allow_and_unknown_power_action() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio rt");
    let client = Arc::new(TelegramClient::new(ClientConfig::default()));
    let handler = DesktopLocalIpcHandler::new(client);

    // 1. Typo'd or omitted `allow_assist` must return invalid_params (NOT silently default true).
    let resp_allow = rt.block_on(handler.handle(LocalIpcRequest {
        jsonrpc: "2.0".to_string(),
        id: "req-1".to_string(),
        method: "assist.allow".to_string(),
        params: serde_json::json!({ "allow": false }),
    }));
    assert!(!resp_allow.success);
    assert_eq!(
        resp_allow.error.as_ref().map(|e| e.code.as_str()),
        Some("invalid_params")
    );

    // 2. Unknown `device.power` action must return invalid_params (NOT silently lock the machine).
    let resp_power = rt.block_on(handler.handle(LocalIpcRequest {
        jsonrpc: "2.0".to_string(),
        id: "req-2".to_string(),
        method: "device.power".to_string(),
        params: serde_json::json!({ "action": "sleeep" }),
    }));
    assert!(!resp_power.success);
    assert_eq!(
        resp_power.error.as_ref().map(|e| e.code.as_str()),
        Some("invalid_params")
    );
}

fn make_server_msg(id: u64, lines: usize) -> MessageItemModel {
    let text = (0..lines)
        .map(|l| format!("line {l} of message {id}"))
        .collect::<Vec<_>>()
        .join("\n");
    MessageItemModel {
        id,
        sender_id: (id % 3) + 1,
        sender_name: "Alice".to_string(),
        avatar_initials: "A".to_string(),
        avatar_color: 0x3B82F6,
        direction: MessageDirection::Incoming,
        timestamp: "12:00".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::Text {
            text,
            is_edited: false,
        },
        bot_keyboard: None,
        is_pinned: false,
    }
}

fn make_sending_msg(id: u64) -> MessageItemModel {
    let mut m = make_server_msg(id, 1);
    m.direction = MessageDirection::Outgoing;
    m.delivery_status = DeliveryStatus::Sending;
    m
}

fn make_local_card(id: u64) -> MessageItemModel {
    MessageItemModel {
        id,
        sender_id: 9001,
        sender_name: "Bot".to_string(),
        avatar_initials: "B".to_string(),
        avatar_color: 0x10B981,
        direction: MessageDirection::Incoming,
        timestamp: "12:00".to_string(),
        delivery_status: DeliveryStatus::Read,
        reply_to: None,
        reactions: Vec::new(),
        content: MessageContent::AgentPlanCard(AgentPlanCardModel {
            plan_id: format!("plan-{id}"),
            title: Some(format!("Plan {id}")),
            steps: Vec::new(),
            collapsed: true,
        }),
        bot_keyboard: None,
        is_pinned: false,
    }
}

fn legacy_naive_reconcile(
    server_models: Vec<MessageItemModel>,
    sending_messages: Vec<MessageItemModel>,
    local_only_messages: Vec<MessageItemModel>,
    local_message_anchors: &HashMap<u64, (u64, i64)>,
) -> Vec<MessageItemModel> {
    let server_ids: HashSet<u64> = server_models.iter().map(|m| m.id).collect();
    let mut dedup_sending: Vec<MessageItemModel> = Vec::new();
    let mut sending_ids: HashSet<u64> = HashSet::new();
    for s in sending_messages {
        if !server_ids.contains(&s.id) && sending_ids.insert(s.id) {
            dedup_sending.push(s);
        }
    }
    let mut anchored: Vec<(u64, i64, usize, MessageItemModel)> = Vec::new();
    let mut unanchored: Vec<MessageItemModel> = Vec::new();
    for (idx, m) in local_only_messages.into_iter().enumerate() {
        if server_ids.contains(&m.id) || sending_ids.contains(&m.id) {
            continue;
        }
        if let Some(&(anchor_id, created_at_ms)) = local_message_anchors.get(&m.id) {
            anchored.push((anchor_id, created_at_ms, idx, m));
        } else {
            unanchored.push(m);
        }
    }
    anchored.sort_by_key(|(anchor_id, created_at_ms, idx, m)| {
        (*anchor_id, *created_at_ms, m.id, *idx)
    });
    let mut placed = vec![false; anchored.len()];
    let mut reconciled = Vec::with_capacity(
        server_models.len() + dedup_sending.len() + anchored.len() + unanchored.len(),
    );
    if let Some(first_server) = server_models.first() {
        for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
            if !placed[i]
                && *anchor_id > 0
                && !sending_ids.contains(anchor_id)
                && *anchor_id < first_server.id
            {
                reconciled.push(m.clone());
                placed[i] = true;
            }
        }
    }
    for (s_idx, s_msg) in server_models.iter().enumerate() {
        let cur_id = s_msg.id;
        let next_id_opt = server_models.get(s_idx + 1).map(|m| m.id);
        reconciled.push(s_msg.clone());
        for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
            if placed[i] || sending_ids.contains(anchor_id) {
                continue;
            }
            let exact = *anchor_id == cur_id;
            let in_deleted_gap =
                next_id_opt.is_some_and(|next_id| *anchor_id > cur_id && *anchor_id < next_id);
            if exact || in_deleted_gap {
                reconciled.push(m.clone());
                placed[i] = true;
            }
        }
    }
    for sending in dedup_sending {
        let sid = sending.id;
        reconciled.push(sending);
        for (i, (anchor_id, _, _, m)) in anchored.iter().enumerate() {
            if !placed[i] && *anchor_id == sid {
                reconciled.push(m.clone());
                placed[i] = true;
            }
        }
    }
    for (i, (_, _, _, m)) in anchored.into_iter().enumerate() {
        if !placed[i] {
            reconciled.push(m);
        }
    }
    reconciled.extend(unanchored);
    reconciled
}

#[test]
fn perf_proof_shell_truth_reconcile_equivalence_and_over_100x_speedup() {
    // 1. Exhaustive edge-case equivalence (monotonic + unsorted).
    for unsorted in [false, true] {
        let mut server: Vec<MessageItemModel> = vec![10, 20, 30, 50, 80]
            .into_iter()
            .map(|id| make_server_msg(id, 1))
            .collect();
        if unsorted {
            server.swap(1, 3);
        }
        let sending = vec![make_sending_msg(900_001), make_sending_msg(900_002)];
        let mut locals = Vec::new();
        let mut anchors = HashMap::new();
        let specs: &[(u64, Option<(u64, i64)>)] = &[
            (1_001, Some((0, 10))),
            (1_002, Some((5, 20))),
            (1_003, Some((10, 30))),
            (1_004, Some((10, 25))),
            (1_005, Some((25, 40))),
            (1_006, Some((42, 50))),
            (1_007, Some((900_001, 60))),
            (1_008, Some((900_002, 70))),
            (1_009, Some((999, 80))),
            (1_010, None),
        ];
        for &(id, anc) in specs {
            locals.push(make_local_card(id));
            if let Some(a) = anc {
                anchors.insert(id, a);
            }
        }
        let expected: Vec<u64> = legacy_naive_reconcile(
            server.clone(),
            sending.clone(),
            locals.clone(),
            &anchors,
        )
        .into_iter()
        .map(|m| m.id)
        .collect();
        let actual: Vec<u64> = reconcile_remote_and_local_messages(server, sending, locals, &anchors)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(actual, expected, "unsorted={unsorted}");
    }

    // 2. Deterministic >=100x algorithmic speedup proof (M=12,000, A=3,000, S=200).
    const SERVER_COUNT: usize = 12_000;
    const LOCAL_COUNT: usize = 3_000;
    const SENDING_COUNT: usize = 200;

    let server: Vec<MessageItemModel> = (1..=SERVER_COUNT as u64)
        .map(|i| make_server_msg(i * 2, 1))
        .collect();
    let sending: Vec<MessageItemModel> = (0..SENDING_COUNT as u64)
        .map(|i| make_sending_msg(1_000_000 + i))
        .collect();
    let mut locals = Vec::with_capacity(LOCAL_COUNT);
    let mut anchors = HashMap::with_capacity(LOCAL_COUNT);
    for i in 0..LOCAL_COUNT as u64 {
        let local_id = 2_000_000 + i;
        locals.push(make_local_card(local_id));
        let anchor_id = if i % 10 == 0 {
            1_000_000 + (i % SENDING_COUNT as u64)
        } else {
            ((i * 7) % (SERVER_COUNT as u64 * 2)).max(1)
        };
        anchors.insert(local_id, (anchor_id, i as i64));
    }

    let t0 = Instant::now();
    let expected =
        legacy_naive_reconcile(server.clone(), sending.clone(), locals.clone(), &anchors);
    let legacy_ns = t0.elapsed().as_nanos().max(1);

    let t1 = Instant::now();
    let actual = reconcile_remote_and_local_messages(server, sending, locals, &anchors);
    let indexed_ns = t1.elapsed().as_nanos().max(1);

    let expected_ids: Vec<u64> = expected.iter().map(|m| m.id).collect();
    let actual_ids: Vec<u64> = actual.iter().map(|m| m.id).collect();
    assert_eq!(actual_ids, expected_ids);

    let speedup = legacy_ns as f64 / indexed_ns as f64;
    eprintln!(
        "[PerfProof][shell_truth::reconcile_remote_and_local_messages] M={SERVER_COUNT} A={LOCAL_COUNT} S={SENDING_COUNT}: legacy={}us -> indexed={}us ({speedup:.1}x faster)",
        legacy_ns / 1_000,
        indexed_ns / 1_000
    );
    assert!(
        speedup >= 100.0,
        "expected >=100x speedup for indexed reconcile, got {speedup:.1}x (legacy={}us vs indexed={}us)",
        legacy_ns / 1_000,
        indexed_ns / 1_000
    );
}

struct LegacyVecRowHeightCache {
    measured_heights: HashMap<u64, f32>,
    prefix_sums: Vec<f32>,
    total_height: f32,
}

impl LegacyVecRowHeightCache {
    fn new() -> Self {
        Self {
            measured_heights: HashMap::new(),
            prefix_sums: Vec::new(),
            total_height: 0.0,
        }
    }

    fn rebuild(&mut self, messages: &[MessageItemModel]) {
        self.prefix_sums.clear();
        self.prefix_sums.reserve(messages.len());
        let mut accum = 0.0_f32;
        for (idx, msg) in messages.iter().enumerate() {
            let h = match self.measured_heights.get(&msg.id) {
                Some(&measured) => measured,
                None => {
                    let attached_prev = compute_attachment(messages, idx).0;
                    RowHeightCache::estimate_row_height(msg, attached_prev)
                }
            };
            accum += h;
            self.prefix_sums.push(accum);
        }
        self.total_height = accum;
    }

    fn visible_range(
        &self,
        scroll_top: f32,
        viewport_height: f32,
        overscan_px: f32,
        total_items: usize,
    ) -> (usize, usize) {
        if total_items == 0 || self.prefix_sums.is_empty() {
            return (0, 0);
        }
        let top_bound = (scroll_top - overscan_px).max(0.0);
        let bottom_bound = scroll_top + viewport_height + overscan_px;
        let start_idx = match self.prefix_sums.binary_search_by(|&val| {
            val.partial_cmp(&top_bound)
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            Ok(ix) => ix,
            Err(ix) => ix.min(total_items.saturating_sub(1)),
        };
        let end_idx = match self.prefix_sums.binary_search_by(|&val| {
            val.partial_cmp(&bottom_bound)
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            Ok(ix) => ix,
            Err(ix) => ix.min(total_items.saturating_sub(1)),
        };
        (
            start_idx,
            end_idx.max(start_idx).min(total_items.saturating_sub(1)),
        )
    }
}

#[test]
fn perf_proof_fenwick_row_height_cache_equivalence_and_over_100x_speedup() {
    // 1. Exact equivalence across point updates, push_row, prefix_sum, row_top_offset, visible_range.
    let mut small: Vec<MessageItemModel> = (1..=512)
        .map(|id| make_server_msg(id, ((id % 5) + 1) as usize))
        .collect();
    let mut fenwick = RowHeightCache::new();
    fenwick.rebuild_prefix_sums(&small);
    let mut legacy = LegacyVecRowHeightCache::new();
    legacy.rebuild(&small);

    for step in 0..80usize {
        let idx = (step * 37) % small.len();
        let msg_id = small[idx].id;
        let measured = 44.0 + ((step * 19) % 240) as f32;
        assert!(fenwick.update_measured_height(msg_id, measured));
        assert!(!fenwick.is_dirty());
        legacy.measured_heights.insert(msg_id, measured);
        legacy.rebuild(&small);
        assert!((fenwick.total_height - legacy.total_height).abs() < 1e-2);
        for probe in [0usize, 1, idx, idx.saturating_sub(1), small.len() - 1] {
            let f_sum = fenwick.prefix_sum(probe).expect("prefix_sum");
            assert!((f_sum - legacy.prefix_sums[probe]).abs() < 1e-2);
        }
        for scroll_top in [0.0_f32, 350.0, fenwick.total_height * 0.5, fenwick.total_height] {
            assert_eq!(
                fenwick.visible_range(scroll_top, 720.0, 280.0, small.len()),
                legacy.visible_range(scroll_top, 720.0, 280.0, small.len())
            );
        }
    }
    for extra_id in 513..=540u64 {
        small.push(make_server_msg(extra_id, 2));
        let idx = small.len() - 1;
        let attached = compute_attachment(&small, idx).0;
        let h = RowHeightCache::estimate_row_height(&small[idx], attached);
        fenwick.push_row(extra_id, h);
    }
    legacy.rebuild(&small);
    assert_eq!(fenwick.len(), small.len());
    for i in 0..small.len() {
        assert!((fenwick.prefix_sum(i).expect("sum") - legacy.prefix_sums[i]).abs() < 1e-2);
    }

    // 2. Deterministic >=100x algorithmic speedup proof (M=16,384, U=600 single-row updates + queries).
    const MSG_COUNT: usize = 16_384;
    const UPDATES: usize = 600;
    let messages: Vec<MessageItemModel> = (1..=MSG_COUNT as u64)
        .map(|id| make_server_msg(id, ((id % 4) + 1) as usize))
        .collect();
    let update_plan: Vec<(u64, f32, f32)> = (0..UPDATES)
        .map(|u| {
            let idx = (u * 257) % MSG_COUNT;
            let msg_id = messages[idx].id;
            let h = 48.0 + ((u * 31) % 300) as f32;
            let scroll_y = ((u * 997) % 600_000) as f32;
            (msg_id, h, scroll_y)
        })
        .collect();

    let mut legacy_big = LegacyVecRowHeightCache::new();
    legacy_big.rebuild(&messages);
    let t0 = Instant::now();
    let mut legacy_checksum = 0usize;
    for &(msg_id, h, scroll_y) in &update_plan {
        legacy_big.measured_heights.insert(msg_id, h);
        legacy_big.rebuild(&messages);
        let (s, e) = legacy_big.visible_range(scroll_y, 800.0, 280.0, MSG_COUNT);
        legacy_checksum = legacy_checksum.wrapping_add(s).wrapping_add(e);
    }
    let legacy_ns = t0.elapsed().as_nanos().max(1);

    let mut fenwick_big = RowHeightCache::new();
    fenwick_big.rebuild_prefix_sums(&messages);
    let t1 = Instant::now();
    let mut fenwick_checksum = 0usize;
    for &(msg_id, h, scroll_y) in &update_plan {
        let _ = fenwick_big.update_measured_height(msg_id, h);
        let (s, e) = fenwick_big.visible_range(scroll_y, 800.0, 280.0, MSG_COUNT);
        fenwick_checksum = fenwick_checksum.wrapping_add(s).wrapping_add(e);
    }
    let fenwick_ns = t1.elapsed().as_nanos().max(1);

    assert_eq!(fenwick_checksum, legacy_checksum);
    assert!((fenwick_big.total_height - legacy_big.total_height).abs() < 1.0);

    let speedup = legacy_ns as f64 / fenwick_ns as f64;
    eprintln!(
        "[PerfProof][conversation_stage::RowHeightCache] M={MSG_COUNT} updates={UPDATES}: legacy={}us -> fenwick={}us ({speedup:.1}x faster)",
        legacy_ns / 1_000,
        fenwick_ns / 1_000
    );
    assert!(
        speedup >= 100.0,
        "expected >=100x speedup for Fenwick RowHeightCache, got {speedup:.1}x (legacy={}us vs fenwick={}us)",
        legacy_ns / 1_000,
        fenwick_ns / 1_000
    );
}
