//! End-to-end integration tests for the complete OpenCode Agentic Engine (`OC-F20`..`OC-F27`)
//! executed by `cargo test -p gpui_telegram_agent --test opencode_engine_tests`.

use gpui_telegram_agent::hermes::security::SecurityEngine;
use gpui_telegram_agent::hermes::state_db::{AppendMessageRequest, HermesStateStore};
use gpui_telegram_agent::hermes::toolsets::{HermesToolContext, HermesToolExecutor};
use gpui_telegram_agent::opencode::agents_config::{
    AgentMode, Delivery, InstructionDiscoveryTracker, LayeredConfigLoader, NoticeKind,
    SessionAgentModeState, check_plan_mode_action, discover_custom_agents_and_commands,
};
use gpui_telegram_agent::opencode::browser_policy::{
    AllowedUrl, BrowserGrant, BrowserPolicy, Refusal, is_cdp_method_allowed,
    sanitize_download_filename,
};
use gpui_telegram_agent::opencode::formatter::{AutoFormatter, FormatOutcome, FormatterSpec};
use gpui_telegram_agent::opencode::lsp::{
    LspManager, LspServerSpec, builtin_lsp_servers, format_diagnostics_for_tool_result,
};
use gpui_telegram_agent::opencode::mcp_bridge::{McpBridgeError, McpCall, ReverseMcpBridge};
use gpui_telegram_agent::opencode::permissions::{
    DoomLoopStatus, EvaluateOptions, PermissionEffect, PermissionPolicyEngine,
    PermissionReplyDecision, PermissionReplyRequest, PermissionRule,
};
use gpui_telegram_agent::opencode::session_ops::{
    EXPORT_PAGE_LIMITS, ForkSessionRequest, ensure_session_record, export_session_with_budget,
    fork_session, get_shared_snapshot, import_session_value, share_session, unshare_session,
};
use gpui_telegram_agent::opencode::snapshot::{ShadowSnapshotEngine, SnapshotMode};
use gpui_telegram_agent::opencode::tool_io::{
    ContextPruner, ContextPrunerConfig, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES,
    PrunableMessage, TOOL_OUTPUT_RETENTION_SECS, ToolInputRepair, ToolOutputSpiller,
};
use gpui_telegram_agent::opencode::workflows::{
    BtwContextMessage, BtwEngine, BtwRequest, GoalCommand, GoalError, GoalJudgeVerdict,
    GoalLoopManager, GoalStatus, MAX_ROUNDS, MAX_STALLS, WorktreeError, WorktreeManager,
};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().expect("temp git repo");
    git_in(dir.path(), &["init", "-q"]);
    git_in(dir.path(), &["config", "user.name", "OpenCode Test"]);
    git_in(dir.path(), &["config", "user.email", "opencode@test.local"]);
    for (rel, content) in files {
        let p = dir.path().join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    git_in(dir.path(), &["add", "-A"]);
    git_in(dir.path(), &["commit", "-q", "-m", "baseline"]);
    dir
}

#[test]
fn engine_ocf20_shadow_snapshot_revert_unrevert_selective_and_take_back() {
    let repo = init_git_repo(&[
        ("src/a.rs", "pub const A: i32 = 1;\n"),
        ("src/b.rs", "pub const B: i32 = 2;\n"),
    ]);
    let head_before = git_in(repo.path(), &["rev-parse", "HEAD"]);
    let data = TempDir::new().unwrap();

    let engine = ShadowSnapshotEngine::new(data.path(), "engine_test", repo.path());
    let cap = engine.record_session_baseline("s_snap").unwrap();
    assert_eq!(cap.mode, SnapshotMode::ShadowGit);
    let base_tree = cap.tree_id.expect("tree id");

    // Mutate tracked files + add untracked shell artifact
    fs::write(repo.path().join("src/a.rs"), "pub const A: i32 = 100;\n").unwrap();
    fs::write(repo.path().join("src/b.rs"), "pub const B: i32 = 200;\n").unwrap();
    fs::write(repo.path().join("bash.log"), "shell output\n").unwrap();

    let diffs = engine.diff(&base_tree, None, 3, None).unwrap();
    assert!(diffs.iter().any(|d| d.path == "src/a.rs"));
    assert!(diffs.iter().any(|d| d.path == "bash.log"));

    // Selective revert of ONLY src/a.rs leaves src/b.rs untouched
    let sel_rev = engine
        .stage_revert("s_snap", None, Some(&base_tree), true, Some(vec!["src/a.rs".into()]))
        .unwrap();
    assert!(sel_rev.reverted && sel_rev.staged && engine.is_queue_edit_blocked("s_snap"));
    assert!(fs::read_to_string(repo.path().join("src/a.rs")).unwrap().contains("= 1;"));
    assert!(fs::read_to_string(repo.path().join("src/b.rs")).unwrap().contains("= 200;"));

    // Unrevert restores post-turn edit to src/a.rs
    let unrev = engine.unrevert("s_snap").unwrap();
    assert!(unrev.unreverted && !engine.is_queue_edit_blocked("s_snap"));
    assert!(fs::read_to_string(repo.path().join("src/a.rs")).unwrap().contains("= 100;"));

    // Take-Back with files=false strictly preserves disk edits
    let tb = engine
        .take_back("s_snap", None, "Keep this draft", false)
        .unwrap();
    assert_eq!(tb.draft, "Keep this draft");
    assert!(!tb.files_touched);
    assert!(fs::read_to_string(repo.path().join("src/a.rs")).unwrap().contains("= 100;"));

    // User repo HEAD untouched
    assert_eq!(git_in(repo.path(), &["rev-parse", "HEAD"]), head_before);

    // Non-git directory degrades cleanly to noop
    let plain = TempDir::new().unwrap();
    fs::write(plain.path().join("notes.txt"), "plain\n").unwrap();
    let noop_eng = ShadowSnapshotEngine::new(data.path(), "plain", plain.path());
    let noop_cap = noop_eng.capture().unwrap();
    assert_eq!(noop_cap.mode, SnapshotMode::Noop);
}

#[test]
fn engine_ocf21_fork_adaptive_export_import_and_redacted_share() {
    let store = HermesStateStore::open_in_memory().unwrap();
    let payload = json!({
        "info": { "id": "sess_src", "title": "Engine Integration" },
        "messages": [
            { "id": "m1", "role": "user", "content": "Key fb_sk_live_abc1234567890secret" },
            { "id": "m2", "role": "assistant", "content": "Bearer eyJhbGciOiJSUzI1NiJ9.secretPayload.sig999" },
            { "id": "m3", "role": "user", "content": "Branch before this message" }
        ]
    });
    let imp = import_session_value(&store, &payload, Some("42")).unwrap();
    assert_eq!(imp.imported_messages, 3);

    // Fork strictly before m3
    let forked = fork_session(
        &store,
        &ForkSessionRequest {
            source_session_id: imp.session_id.clone(),
            before_message_id: Some("m3".into()),
            title: Some("Forked".into()),
            owner_user_id: Some("42".into()),
        },
    )
    .unwrap();
    assert_ne!(forked.session_id, imp.session_id);
    assert_eq!(forked.copied_messages, 2);

    // Adaptive export shrink ladder (200 -> 50 -> 10 -> 1) triggers on tight budget
    let big_sess = ensure_session_record(&store, "sess_big", Some("42")).unwrap();
    for i in 0..25 {
        store
            .append_message(AppendMessageRequest {
                session_id: big_sess.id.clone(),
                role: "assistant".into(),
                content: format!("chunk_{i}_") + &"Z".repeat(512),
                ..Default::default()
            })
            .unwrap();
    }
    let exported = export_session_with_budget(&store, &big_sess.id, 1_500, 128 * 1024 * 1024).unwrap();
    assert_eq!(EXPORT_PAGE_LIMITS, [200, 50, 10, 1]);
    assert_eq!(exported.messages.len(), 25);
    assert!(exported.export_meta.shrink_events >= 1);

    // Redacted share + unshare -> 404
    let shared = share_session(&store, &imp.session_id, &["extra_tok_xyz".into()]).unwrap();
    let snap = get_shared_snapshot(&store, &shared.share_token).unwrap();
    let snap_json = serde_json::to_string(&snap).unwrap();
    assert!(!snap_json.contains("abc1234567890secret"));
    assert!(!snap_json.contains("secretPayload"));

    let unshared = unshare_session(&store, &imp.session_id).unwrap();
    assert!(unshared.unshared && !unshared.shared);
    assert!(get_shared_snapshot(&store, &shared.share_token).is_err());
}

#[test]
fn engine_ocf22_ocf23_modes_discovery_permissions_and_doom_loop() {
    let ws = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".opencode/plan")).unwrap();
    fs::create_dir_all(ws.path().join(".opencode/commands")).unwrap();
    fs::create_dir_all(ws.path().join(".fabushi/agents")).unwrap();
    fs::write(
        ws.path().join(".opencode/commands/check.md"),
        "---\ndescription: Run workspace check\n---\nVerify all invariants.\n",
    )
    .unwrap();
    fs::write(
        ws.path().join(".fabushi/agents/auditor.md"),
        "---\nname: auditor\nmode: plan\n---\nReview safety.\n",
    )
    .unwrap();
    fs::write(ws.path().join("AGENTS.md"), "# Rules\nNo unsafe.\n").unwrap();
    fs::write(
        ws.path().join("opencode.jsonc"),
        "// jsonc comment\n{\"default_agent\": \"build\", \"theme\": \"dark\"}\n",
    )
    .unwrap();

    // Plan mode blocks repo edits with BlockedError while allowing plan dir
    let plan_dir = ws.path().join(".opencode/plan");
    let blocked = check_plan_mode_action(
        &plan_dir,
        "edit",
        &ws.path().join("src/main.rs").display().to_string(),
    );
    assert!(blocked.is_err());
    let allowed = check_plan_mode_action(
        &plan_dir,
        "write",
        &plan_dir.join("roadmap.md").display().to_string(),
    );
    assert!(allowed.is_ok());

    // Custom markdown discovery + live AGENTS.md NoticeKind::Instructions + layered JSONC
    let ext = discover_custom_agents_and_commands(&[ws.path()], &plan_dir).unwrap();
    assert!(ext.commands.iter().any(|c| c.name == "check"));
    assert!(ext.agents.iter().any(|a| a.name == "auditor"));

    let mut tracker = InstructionDiscoveryTracker::new();
    let notice = tracker
        .scan(ws.path(), Some(ws.path()), None)
        .expect("must emit instructions notice");
    assert_eq!(notice.kind, NoticeKind::Instructions);

    let cfg = LayeredConfigLoader::load_from_dirs(None, None, Some(ws.path())).unwrap();
    assert_eq!(cfg.default_agent.as_deref(), Some("build"));

    // Queued mode switch does not mutate active turn
    let mut mode_state = SessionAgentModeState::new("s1", AgentMode::Build);
    mode_state.turn_running = true;
    let sw = mode_state.apply_choice(AgentMode::Plan, Delivery::Queue);
    assert_eq!(sw.active_mode, "build");
    assert_eq!(sw.queued_mode.as_deref(), Some("plan"));

    // Permission algebra + required floor + 3x Doom-Loop + SecurityEngine hook
    let mut perms = PermissionPolicyEngine::new();
    perms.add_session_override("s1", PermissionRule::deny("read", "*.env*"));
    perms.add_fallback_rule(PermissionRule::allow("read", "*"));
    let env_eval = perms.evaluate_for_session(
        "s1",
        "read",
        ".ENV.production",
        EvaluateOptions {
            required: true,
            auto_accept: true,
            ignores_case: true,
            is_form_or_question: false,
        },
    );
    assert_eq!(env_eval.effective, PermissionEffect::Deny);

    let reply = perms.apply_reply(
        "s1",
        PermissionReplyRequest {
            request_id: "req_1".into(),
            decision: PermissionReplyDecision::Reject,
            action: Some("shell".into()),
            pattern: Some("rm -rf /".into()),
            guidance: Some("Never delete root".into()),
        },
    );
    assert!(reply.correction_error.is_some());

    assert!(matches!(
        perms.record_tool_call("s1", "shell", &json!({"cmd": "cargo test"})),
        DoomLoopStatus::Ok { .. }
    ));
    assert!(matches!(
        perms.record_tool_call("s1", "shell", &json!({"cmd": "cargo test"})),
        DoomLoopStatus::Ok { .. }
    ));
    assert!(matches!(
        perms.record_tool_call("s1", "shell", &json!({"cmd": "cargo test"})),
        DoomLoopStatus::PauseAndAsk { .. }
    ));

    let sec = SecurityEngine::new(ws.path());
    let sec_eval = sec.evaluate_permission(
        "s1",
        "read",
        ".env",
        EvaluateOptions {
            required: true,
            auto_accept: true,
            ignores_case: true,
            is_form_or_question: false,
        },
    );
    assert_ne!(sec_eval.effective, PermissionEffect::Allow);
}

#[tokio::test]
async fn engine_ocf24_ocf25_ocf26_ocf27_integrated_runtime_pipeline() {
    // OC-F24: ToolInputRepair + ToolOutputSpiller + ContextPruner
    let repair = ToolInputRepair::new()
        .repair_tool_input(
            "bash",
            json!("{\"cmd\": \"echo ok\", \"retries\": \"2\", \"strict\": \"true\", \"junk\": 1}"),
            &json!({
                "type": "object",
                "required": ["cmd"],
                "additionalProperties": false,
                "properties": {
                    "cmd": { "type": "string" },
                    "retries": { "type": "integer" },
                    "strict": { "type": "boolean" }
                }
            }),
        )
        .unwrap();
    assert_eq!(repair.canonical_tool, "shell");
    assert_eq!(repair.repaired_input["retries"], json!(2));
    assert_eq!(repair.repaired_input["strict"], json!(true));
    assert!(repair.repaired_input.get("junk").is_none());
    assert!(repair.feedback_note.unwrap().contains("<tool-repair"));

    let data_dir = TempDir::new().unwrap();
    let spiller = ToolOutputSpiller::new(data_dir.path());
    let big = (0..2_200).map(|i| format!("line_{i}")).collect::<Vec<_>>().join("\n");
    let spilled = spiller.process("eng_call", &big);
    assert!(spilled.truncated && spilled.preview.len() <= MAX_TOOL_OUTPUT_BYTES);
    assert!(spilled.preview.lines().count() <= MAX_TOOL_OUTPUT_LINES);
    assert!(spilled.spill_path.as_ref().unwrap().is_file());
    let swept = spiller.sweep_expired(SystemTime::now() + Duration::from_secs(TOOL_OUTPUT_RETENTION_SECS + 60));
    assert_eq!(swept.removed, 1);

    let pruner = ContextPruner::new(ContextPrunerConfig {
        compaction_trigger_tokens: 500,
        protect_recent_tool_outputs: 1,
        min_prune_bytes: 256,
    });
    let mut msgs = vec![
        PrunableMessage { id: "u1".into(), role: "user".into(), tool_name: None, content: "Keep me".into(), already_pruned: false },
        PrunableMessage { id: "t1".into(), role: "tool".into(), tool_name: Some("shell".into()), content: "A".repeat(4000), already_pruned: false },
        PrunableMessage { id: "t2".into(), role: "tool".into(), tool_name: Some("shell".into()), content: "RECENT".into(), already_pruned: false },
    ];
    let pr = pruner.prune_stale_tool_outputs(&mut msgs);
    assert_eq!(pr.stage1_pruned_count, 1);
    assert_eq!(msgs[0].content, "Keep me");
    assert_eq!(msgs[2].content, "RECENT");

    // OC-F25: Built-in LSP registry + real mock LSP diagnostics + file write hook + formatter fail-soft
    assert_eq!(builtin_lsp_servers().len(), 4);
    let ws = TempDir::new().unwrap();
    let ctx = HermesToolContext::new(ws.path()).with_session("s_edit", 1);
    let write_res = HermesToolExecutor::execute(
        "write_file",
        json!({ "path": "hello.txt", "content": "hello opencode\n" }),
        &ctx,
    )
    .await;
    assert!(write_res.success);

    let mock_lsp = ws.path().join("mock_lsp.py");
    fs::write(
        &mock_lsp,
        "#!/usr/bin/env python3\nimport json,sys\ndef rd():\n cl=None\n while True:\n  l=sys.stdin.buffer.readline()\n  if not l: return None\n  s=l.decode().strip()\n  if not s: break\n  if s.lower().startswith('content-length:'): cl=int(s.split(':',1)[1])\n return json.loads(sys.stdin.buffer.read(cl).decode())\ndef wr(o):\n b=json.dumps(o).encode(); sys.stdout.buffer.write(f'Content-Length: {len(b)}\\r\\n\\r\\n'.encode()+b); sys.stdout.buffer.flush()\nwhile True:\n m=rd()\n if m is None: break\n if m.get('method')=='initialize': wr({'jsonrpc':'2.0','id':m['id'],'result':{'capabilities':{}}})\n elif m.get('method')=='textDocument/didOpen': wr({'jsonrpc':'2.0','method':'textDocument/publishDiagnostics','params':{'uri':m['params']['textDocument']['uri'],'diagnostics':[{'range':{'start':{'line':0,'character':0},'end':{'line':0,'character':1}},'severity':1,'message':'syntax error'}]}})\n elif m.get('method')=='shutdown': wr({'jsonrpc':'2.0','id':m['id'],'result':None})\n elif m.get('method')=='exit': break\n",
    )
    .unwrap();
    fs::set_permissions(&mock_lsp, fs::Permissions::from_mode(0o755)).unwrap();
    let sample = ws.path().join("bad.fake");
    fs::write(&sample, "bad").unwrap();
    let lsp = LspManager::new().with_specs(vec![LspServerSpec {
        id: "mock".into(),
        command: mock_lsp.display().to_string(),
        fallback_commands: Vec::new(),
        args: Vec::new(),
        language_id: "fake".into(),
        extensions: vec!["fake".into()],
        root_markers: Vec::new(),
    }]);
    let diags = lsp.diagnostics_for_file(ws.path(), &sample, "bad").await;
    assert_eq!(diags.len(), 1);
    assert!(format_diagnostics_for_tool_result(&sample, &diags).unwrap().contains("syntax error"));
    lsp.shutdown_all().await;

    let fail_fmt = AutoFormatter::new().with_specs(vec![FormatterSpec {
        id: "missing".into(),
        command: "nonexistent_fmt_bin_12345".into(),
        args: Vec::new(),
        extensions: vec!["fake".into()],
    }]);
    assert!(matches!(fail_fmt.format_file(&sample).await, FormatOutcome::Skipped { .. }));

    // OC-F26: /btw + /goal (50/3/processBoot/CAS) + git worktree lifecycle
    let btw = BtwEngine::new();
    let ans = btw
        .answer_side_question(
            BtwRequest {
                session_id: "s1".into(),
                question: "What does WriteLane::Control prioritize?".into(),
                context_snapshot: vec![BtwContextMessage { role: "user".into(), content: "hi".into() }],
            },
            None,
        )
        .unwrap();
    assert!(ans.isolated && !ans.main_transcript_mutated);

    let g1 = GoalLoopManager::with_process_boot("boot-1");
    let armed = g1.execute("s1", GoalCommand::Start { objective: "Ship OC-M4".into() }).unwrap();
    let g2 = GoalLoopManager::with_process_boot("boot-2");
    let paused = g2.hydrate_persisted_state(armed);
    assert_eq!(paused.status, GoalStatus::Paused);
    let resumed = g2.execute("s1", GoalCommand::Resume).unwrap();
    assert!(matches!(
        g2.apply_judge_verdict_cas(
            "s1",
            resumed.revision - 1,
            GoalJudgeVerdict { achieved: true, made_progress: true, summary: "stale".into(), next_instruction: None }
        ),
        Err(GoalError::RevisionConflict { .. })
    ));
    assert_eq!(MAX_ROUNDS, 50);
    assert_eq!(MAX_STALLS, 3);

    let git_repo = init_git_repo(&[("main.rs", "fn main() {}\n")]);
    let wt_mgr = WorktreeManager::new(data_dir.path().join("worktrees"));
    let wt = wt_mgr.create_worktree("u1", git_repo.path(), Some("feat/e2e"), None).unwrap();
    fs::write(wt.path.join("main.rs"), "fn main() { /* dirty */ }\n").unwrap();
    assert!(matches!(wt_mgr.delete_worktree("u1", &wt.id, false), Err(WorktreeError::DirtyWorktree { .. })));
    wt_mgr.delete_worktree("u1", &wt.id, true).unwrap();
    assert!(!wt.path.exists());

    // OC-F27: BrowserPolicy + ReverseMcpBridge + BrowserGrant::Held
    let home = data_dir.path().join("home_dir");
    fs::create_dir_all(&home).unwrap();
    let policy = BrowserPolicy::new(ws.path(), Some(home.clone()));
    assert!(matches!(policy.check_url("oc-preview://ws/hello.txt"), Ok(AllowedUrl::OcPreview { .. })));
    assert!(matches!(policy.check_url("file:///etc/passwd"), Err(Refusal::Blocked(_))));
    assert_eq!(policy.check_url("https://u:p@example.com/"), Err(Refusal::Credentials));
    assert!(is_cdp_method_allowed("Page.captureScreenshot"));
    assert_eq!(sanitize_download_filename("NUL.txt"), "_NUL.txt");

    let bridge = ReverseMcpBridge::new(ws.path(), Some(home));
    assert!(matches!(
        bridge.invoke(McpCall {
            call_id: "m1".into(),
            tool: "browser_open".into(),
            arguments: json!({ "url": "https://example.com" }),
        }),
        Err(McpBridgeError::PolicyRefusal(Refusal::GrantRequired))
    ));
    assert!(matches!(bridge.grant_browser_access("s1"), BrowserGrant::Held { .. }));
    assert!(bridge
        .invoke(McpCall {
            call_id: "m2".into(),
            tool: "browser_open".into(),
            arguments: json!({ "url": "https://example.com" }),
        })
        .is_ok());
}
