//! Comprehensive unit tests for [`super::task_orchestrator`] and [`super::task_whiteboard`].

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use super::task_orchestrator::{
    AssessmentVerdict, EvidenceCitation, FabushiTaskOrchestrator, MAX_ASSESSMENT_CORRECTIONS,
    RequirementAssessment, RequirementOutcomeStatus, StartTaskRequest, TargetStateFingerprint,
    TaskAssessmentProposal, TaskBudgetLimits, TaskExecutionMode, TaskLifecycleState,
    TaskOrchestratorError, TaskPlanProposal, TaskPlanStep, TaskStepProfile, TaskStepRecord,
    compute_config_fingerprint,
};
use super::task_compaction::{
    CompactionMessage, CompactionMessageRole, CompactionOutcome, CompactionPolicy,
    ContextCompactor, recall_context_archive,
};
use super::task_whiteboard::{
    COMPACTION_IMAGE_PLACEHOLDER, MAX_COMPACTION_IMAGE_BYTES, StepCompletionOutput,
    StepObservation, WHITEBOARD_BRIEF_CHARS, WHITEBOARD_EVIDENCE_CHARS, WhiteboardRole,
};
use crate::storage::FabushiStateDb;

fn test_orchestrator() -> (TempDir, FabushiTaskOrchestrator) {
    let dir = TempDir::new().expect("temp dir");
    let db = Arc::new(FabushiStateDb::open(dir.path().join("state.db")).expect("open state db"));
    (dir, FabushiTaskOrchestrator::new(db))
}

fn completed_step_record(
    step_id: &str,
    profile: TaskStepProfile,
    deps: Vec<&str>,
    obs_id: &str,
    output_text: &str,
) -> TaskStepRecord {
    TaskStepRecord {
        step_id: step_id.to_string(),
        description: format!("Run {step_id}"),
        profile,
        dependencies: deps.into_iter().map(str::to_string).collect(),
        skills: Vec::new(),
        status: "completed".to_string(),
        error: None,
        uncertain_call_id: None,
        pending_operation_ids: Vec::new(),
        substeps_used: 1,
        output: Some(StepCompletionOutput {
            status: "completed".to_string(),
            conclusion: format!("{step_id} done"),
            evidence: vec![obs_id.to_string()],
            state: "clean".to_string(),
            facts: vec![format!("fact:{step_id}")],
        }),
        observations: vec![StepObservation::from_raw(
            obs_id,
            "terminal",
            &json!({ "command": "read_file", "secret_token": "ghp_secret123" }),
            output_text,
            Vec::new(),
            false,
            1_000,
        )],
    }
}

#[test]
fn parallel_scheduler_runs_browser_and_terminal_together_but_serializes_computer() {
    let (_dir, orch) = test_orchestrator();
    let cfg = compute_config_fingerprint(&json!({ "model": "opus", "mode": "parallel" }));
    let task = orch
        .start_task(StartTaskRequest {
            task_id: Some("t_par".into()),
            query: "Cross-check web order and local invoice".into(),
            mode: TaskExecutionMode::Parallel,
            config_fingerprint: cfg,
            limits: TaskBudgetLimits::default(),
            approve_tools: false,
            unattended: false,
        })
        .unwrap();

    orch.activate_plan(
        &task.task_id,
        TaskPlanProposal {
            steps: vec![
                TaskPlanStep {
                    id: "s_browser".into(),
                    description: "Inspect web portal".into(),
                    profile: Some(TaskStepProfile::BrowserUse),
                    dependencies: vec![],
                    reuse: false,
                    skills: vec![],
                },
                TaskPlanStep {
                    id: "s_term".into(),
                    description: "Parse local CSV".into(),
                    profile: Some(TaskStepProfile::TerminalUse),
                    dependencies: vec![],
                    reuse: false,
                    skills: vec![],
                },
                TaskPlanStep {
                    id: "s_cua".into(),
                    description: "Confirm in desktop app".into(),
                    profile: Some(TaskStepProfile::ComputerUse),
                    dependencies: vec![],
                    reuse: false,
                    skills: vec![],
                },
            ],
            requirements: vec![],
        },
    )
    .unwrap();

    let batch = orch.schedule_next_batch("t_par").unwrap();
    let ids: HashSet<&str> = batch.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, HashSet::from(["s_browser", "s_term"]));
    assert!(!ids.contains("s_cua"), "ComputerUse must not run concurrently with Browser/Terminal");
}

#[test]
fn config_immutability_monotonic_limits_and_crash_revokes_preapproval() {
    let (_dir, orch) = test_orchestrator();
    let cfg = compute_config_fingerprint(&json!({ "model": "planner-v1", "provider": "fabushi" }));
    orch.start_task(StartTaskRequest {
        task_id: Some("t_rec".into()),
        query: "Deploy build".into(),
        mode: TaskExecutionMode::Sequential,
        config_fingerprint: cfg.clone(),
        limits: TaskBudgetLimits {
            max_steps: 20,
            max_substeps: 50,
            max_model_requests: Some(10),
            concurrency: 2,
        },
        approve_tools: true,
        unattended: false,
    })
    .unwrap();

    orch.activate_plan(
        "t_rec",
        TaskPlanProposal {
            steps: vec![TaskPlanStep {
                id: "s1".into(),
                description: "Run deploy".into(),
                profile: Some(TaskStepProfile::TerminalUse),
                dependencies: vec![],
                reuse: false,
                skills: vec![],
            }],
            requirements: vec![],
        },
    )
    .unwrap();
    let batch = orch.schedule_next_batch("t_rec").unwrap();
    assert_eq!(batch.len(), 1);

    // Simulate runner crash while s1 is in flight.
    let interrupted = orch.mark_runner_interrupted("t_rec", "runner_lost").unwrap();
    assert_eq!(interrupted.status, TaskLifecycleState::Interrupted);

    // Pausing an interrupted task must fail with RecoveryRequired.
    assert!(matches!(
        orch.pause_task("t_rec", TargetStateFingerprint::default()),
        Err(TaskOrchestratorError::RecoveryRequired { .. })
    ));

    // Changed config fingerprint must fail closed.
    assert!(matches!(
        orch.resume_task(
            "t_rec",
            "wrong_fingerprint",
            TaskBudgetLimits::default(),
            TargetStateFingerprint::default()
        ),
        Err(TaskOrchestratorError::ConfigurationChanged)
    ));

    // Resume with looser limits -> must tighten monotonically, revoke approve_tools, ask recovery.
    let recovered = orch
        .resume_task(
            "t_rec",
            &cfg,
            TaskBudgetLimits {
                max_steps: 999,
                max_substeps: 10,
                max_model_requests: Some(100),
                concurrency: 8,
            },
            TargetStateFingerprint {
                terminal_hash: Some("cwd_hash_1".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(recovered.status, TaskLifecycleState::AwaitingInput);
    assert!(!recovered.approve_tools, "crash recovery must revoke --approve-tools");
    assert!(recovered.require_reapproval);
    assert_eq!(recovered.limits.max_steps, 20);
    assert_eq!(recovered.limits.max_substeps, 10);
    assert_eq!(recovered.limits.max_model_requests, Some(10));

    let rec_req_id = recovered.requests[0].request_id.clone();
    orch.respond_request("t_rec", &rec_req_id, "verified clean").unwrap();

    // Resuming with matching target consumes recovery and transitions to Planning.
    let replan_state = orch
        .resume_task(
            "t_rec",
            &cfg,
            TaskBudgetLimits::default(),
            TargetStateFingerprint {
                terminal_hash: Some("cwd_hash_1".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(replan_state.status, TaskLifecycleState::Planning);
}

#[test]
fn assessor_enforces_citations_runs_corrections_and_restores_dropped_step() {
    let (_dir, orch) = test_orchestrator();
    let cfg = compute_config_fingerprint(&json!({ "m": 1 }));
    orch.start_task(StartTaskRequest {
        task_id: Some("t_assess".into()),
        query: "Produce verified report".into(),
        mode: TaskExecutionMode::Sequential,
        config_fingerprint: cfg,
        limits: TaskBudgetLimits::default(),
        approve_tools: false,
        unattended: false,
    })
    .unwrap();

    orch.activate_plan(
        "t_assess",
        TaskPlanProposal {
            steps: vec![TaskPlanStep {
                id: "s1".into(),
                description: "Generate report".into(),
                profile: Some(TaskStepProfile::TerminalUse),
                dependencies: vec![],
                reuse: false,
                skills: vec![],
            }],
            requirements: vec![],
        },
    )
    .unwrap();
    orch.record_step_result(
        "t_assess",
        completed_step_record("s1", TaskStepProfile::TerminalUse, vec![], "obs_1", "report ok"),
    )
    .unwrap();

    // Reject citing a non-evidence tool like `step_details`.
    let bad_step = TaskStepRecord {
        step_id: "s_bad".into(),
        description: "bad".into(),
        profile: TaskStepProfile::TerminalUse,
        dependencies: vec![],
        skills: vec![],
        status: "completed".into(),
        error: None,
        uncertain_call_id: None,
        pending_operation_ids: vec![],
        substeps_used: 1,
        output: Some(StepCompletionOutput {
            status: "completed".into(),
            conclusion: "done".into(),
            evidence: vec!["obs_meta".into()],
            state: String::new(),
            facts: vec![],
        }),
        observations: vec![StepObservation::from_raw(
            "obs_meta",
            "step_details",
            &json!({ "step_id": "s1" }),
            "history",
            vec![],
            false,
            1000,
        )],
    };
    assert!(matches!(
        orch.record_step_result("t_assess", bad_step),
        Err(TaskOrchestratorError::InvalidPlan { code, .. }) if code == "non_evidence_tool_cited"
    ));

    // Replan dropping s1 and adding s2.
    orch.activate_plan(
        "t_assess",
        TaskPlanProposal {
            steps: vec![TaskPlanStep {
                id: "s2".into(),
                description: "Verify report".into(),
                profile: Some(TaskStepProfile::TerminalUse),
                dependencies: vec![],
                reuse: false,
                skills: vec![],
            }],
            requirements: vec![],
        },
    )
    .unwrap();
    orch.record_step_result(
        "t_assess",
        completed_step_record("s2", TaskStepProfile::TerminalUse, vec![], "obs_2", "verified"),
    )
    .unwrap();

    // Assessor cites dropped step s1/obs_1 -> 2 correction rounds, then automatic 1x restoration!
    let dropped_citation_proposal = TaskAssessmentProposal {
        conclusion: "Report verified".into(),
        outcomes: vec![RequirementAssessment {
            requirement_id: "r1".into(),
            requirement: String::new(),
            status: RequirementOutcomeStatus::Satisfied,
            evidence: vec![EvidenceCitation {
                step_id: "s1".into(),
                observation_id: "obs_1".into(),
            }],
            note: "cited s1".into(),
        }],
    };
    for expected_attempt in 1..=MAX_ASSESSMENT_CORRECTIONS {
        let v = orch
            .submit_assessment("t_assess", dropped_citation_proposal.clone(), None)
            .unwrap();
        assert!(matches!(
            v,
            AssessmentVerdict::RequestCorrection { attempt, .. } if attempt == expected_attempt
        ));
    }
    let restored = orch
        .submit_assessment("t_assess", dropped_citation_proposal.clone(), None)
        .unwrap();
    assert!(matches!(
        restored,
        AssessmentVerdict::RestoredDroppedSteps { ref restored_step_ids } if restored_step_ids == &vec!["s1".to_string()]
    ));

    // Re-assessing now succeeds because s1 was restored to active_plan!
    let final_v = orch
        .submit_assessment("t_assess", dropped_citation_proposal, None)
        .unwrap();
    assert!(matches!(final_v, AssessmentVerdict::Succeeded { .. }));
    let done_task = orch.get_task("t_assess").unwrap();
    assert_eq!(done_task.status, TaskLifecycleState::Succeeded);
    assert!(matches!(
        orch.stop_task("t_assess"),
        Err(TaskOrchestratorError::TerminalTask { .. })
    ));
}

#[test]
fn whiteboard_role_truncation_step_details_and_safe_compaction_with_recall() {
    let (dir, orch) = test_orchestrator();
    let cfg = compute_config_fingerprint(&json!({ "v": 2 }));
    orch.start_task(StartTaskRequest {
        task_id: Some("t_wb".into()),
        query: "Inspect logs".into(),
        mode: TaskExecutionMode::Sequential,
        config_fingerprint: cfg,
        limits: TaskBudgetLimits::default(),
        approve_tools: false,
        unattended: false,
    })
    .unwrap();
    orch.activate_plan(
        "t_wb",
        TaskPlanProposal {
            steps: vec![
                TaskPlanStep {
                    id: "s1".into(),
                    description: "Fetch log".into(),
                    profile: Some(TaskStepProfile::TerminalUse),
                    dependencies: vec![],
                    reuse: false,
                    skills: vec![],
                },
                TaskPlanStep {
                    id: "s2".into(),
                    description: "Analyze log".into(),
                    profile: Some(TaskStepProfile::TerminalUse),
                    dependencies: vec!["s1".into()],
                    reuse: false,
                    skills: vec![],
                },
            ],
            requirements: vec![],
        },
    )
    .unwrap();
    let huge = "X".repeat(3_500);
    orch.record_step_result(
        "t_wb",
        completed_step_record("s1", TaskStepProfile::TerminalUse, vec![], "obs_big", &huge),
    )
    .unwrap();

    // Planner sees 240-char excerpt; Executor for s2 sees 2,000-char cited dep evidence; Assessor sees full 3,500!
    let planner_wb = orch
        .render_whiteboard("t_wb", WhiteboardRole::Planner, None)
        .unwrap();
    assert!(planner_wb[0].observations[0].output.len() < WHITEBOARD_BRIEF_CHARS + 64);
    assert_eq!(
        planner_wb[0].observations[0].arguments["secret_token"],
        json!("[redacted]")
    );

    let exec_wb = orch
        .render_whiteboard("t_wb", WhiteboardRole::Executor, Some("s2"))
        .unwrap();
    assert!(exec_wb[0].observations[0].output.len() > WHITEBOARD_EVIDENCE_CHARS);
    assert!(exec_wb[0].observations[0].output.len() < WHITEBOARD_EVIDENCE_CHARS + 64);

    let assess_wb = orch
        .render_whiteboard("t_wb", WhiteboardRole::Assessor, None)
        .unwrap();
    assert_eq!(assess_wb[0].observations[0].output.len(), 3_500);

    let page = orch.step_details("t_wb", "s1", Some("obs_big"), 0).unwrap();
    assert!(page.historical);
    assert!(page.content.contains("obs_big"));

    // ContextCompactor: safe cut point strictly between complete tool transactions + archive recall.
    let mut compactor = ContextCompactor::new(
        CompactionPolicy {
            token_threshold: Some(1_000),
            max_image_bytes: MAX_COMPACTION_IMAGE_BYTES,
            ..Default::default()
        },
        dir.path(),
    );
    let transcript = vec![
        CompactionMessage {
            role: CompactionMessageRole::System,
            text: "System prompt".into(),
            tool_call_ids: vec![],
            tool_result_ids: vec![],
            tools_revealed: vec![],
            image_count: 0,
            image_bytes: 0,
            reported_total_tokens: None,
        },
        CompactionMessage {
            role: CompactionMessageRole::Assistant,
            text: "A".repeat(4_000),
            tool_call_ids: vec!["c1".into()],
            tool_result_ids: vec![],
            tools_revealed: vec!["mcp_jira_search".into()],
            image_count: 0,
            image_bytes: 0,
            reported_total_tokens: None,
        },
        CompactionMessage {
            role: CompactionMessageRole::ToolResult,
            text: "R1".into(),
            tool_call_ids: vec![],
            tool_result_ids: vec!["c1".into()],
            tools_revealed: vec![],
            image_count: 1,
            image_bytes: 2_000_000,
            reported_total_tokens: None,
        },
        CompactionMessage {
            role: CompactionMessageRole::Assistant,
            text: "Step 2".into(),
            tool_call_ids: vec![],
            tool_result_ids: vec![],
            tools_revealed: vec![],
            image_count: 0,
            image_bytes: 0,
            reported_total_tokens: None,
        },
        CompactionMessage {
            role: CompactionMessageRole::User,
            text: "Continue".into(),
            tool_call_ids: vec![],
            tool_result_ids: vec![],
            tools_revealed: vec![],
            image_count: 0,
            image_bytes: 0,
            reported_total_tokens: None,
        },
    ];
    let outcome = compactor
        .compact_if_needed(&transcript, |_prefix| {
            Ok("OBJECTIVE AND CONSTRAINTS\nKeep logs.\nVERIFIED PROGRESS\nc1 ok.\nWORKING STATE\nready.\nUNRESOLVED DETAILS\nnone.\nREMAINING WORK\nfinish.".into())
        })
        .unwrap();
    let archive_id = match outcome {
        CompactionOutcome::Compacted {
            archive_id,
            cut_index,
            revealed_tools_preserved,
            ..
        } => {
            assert_eq!(cut_index, 3, "must cut cleanly after c1 ToolResult");
            assert_eq!(revealed_tools_preserved, vec!["mcp_jira_search".to_string()]);
            archive_id
        }
        other => panic!("expected Compacted, got {other:?}"),
    };
    let recalled = recall_context_archive(dir.path(), &archive_id, 2, 0).unwrap();
    assert!(recalled.historical);
    assert!(recalled.content.contains("binary image attachment(s) omitted"));
    assert!(recall_context_archive(dir.path(), "../evil.json", 0, 0).is_err());

    // Image pruning fallback when image bytes exceed 20 MiB and summary fails.
    let mut big_img_transcript = transcript.clone();
    big_img_transcript[2].image_bytes = MAX_COMPACTION_IMAGE_BYTES + 1;
    let fallback = compactor
        .compact_if_needed(&big_img_transcript, |_| Err("summarizer offline".into()))
        .unwrap();
    match fallback {
        CompactionOutcome::ImagesPrunedFallback {
            pruned_images,
            messages,
            ..
        } => {
            assert_eq!(pruned_images, 1);
            assert!(messages[2].text.contains(COMPACTION_IMAGE_PLACEHOLDER));
        }
        other => panic!("expected ImagesPrunedFallback, got {other:?}"),
    }
}
