//! Comprehensive unit & integration tests covering OC-F20 (Shadow Git Snapshots,
//! Staged Revert/Unrevert, Take-Back), OC-F21 (Session Fork, Adaptive Export/Import,
//! Redacted Share/Unshare), OC-F22 (Agent Modes, Plan BlockedError, Custom Agents/Commands,
//! Live AGENTS.md/CLAUDE.md Discovery, Layered opencode.json(c)), and OC-F23 (Composable
//! Wildcard Permission Algebra, Cross-OS Guards, Auto-Accept Floor, Doom-Loop Detector,
//! and SecurityEngine hooks).

use gpui_telegram_agent::hermes::security::SecurityEngine;
use gpui_telegram_agent::hermes::state_db::{
    AppendMessageRequest, CreateSessionRequest, HermesStateStore,
};
use gpui_telegram_agent::opencode::agents_config::{
    builtin_agents, check_plan_mode_action, discover_custom_agents_and_commands,
    explore_mode_rules, general_subagent_rules, parse_opencode_jsonc, AgentKind, AgentMode,
    ConfigError, ConfigLayer, ConfigLayerKind, Delivery, HiddenPromptKind,
    InstructionDiscoveryTracker, LayeredConfigLoader, NoticeKind, SessionAgentModeState,
    SkillLoadError,
};
use gpui_telegram_agent::opencode::permissions::{
    compose_override_layers, evaluate_permission_policy, is_env_secret_path,
    is_external_directory, site_scoped_url_pattern, wildcard_matches, AutoAcceptStore,
    DoomLoopDetector, EvaluateOptions, MatchedSource, PendingInteraction, PermissionEffect,
    PermissionPolicyEngine, PermissionReplyDecision, PermissionReplyRequest, PermissionRule,
    DOOM_LOOP_MAX_CONSECUTIVE,
};
use gpui_telegram_agent::opencode::session_ops::{
    export_session, export_session_with_budget, fork_session, get_shared_snapshot,
    import_session_json_str, import_session_value, next_export_page_limit,
    redact_secrets_for_share, share_session, unshare_session, ForkSessionRequest,
    SessionOpsError, EXPORT_PAGE_LIMITS, MAX_INLINE_EXPORT_BYTES,
};
use gpui_telegram_agent::opencode::snapshot::{
    FileChangeStatus, ShadowSnapshotEngine, SnapshotError, SnapshotMode,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_temp_git_repo(files: &[(&str, &str)]) -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    git_ok(tmp.path(), &["init", "-q"]);
    git_ok(tmp.path(), &["config", "user.email", "test@example.com"]);
    git_ok(tmp.path(), &["config", "user.name", "Test User"]);
    for (rel, content) in files {
        let p = tmp.path().join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&p, content).expect("write seed file");
    }
    git_ok(tmp.path(), &["add", "-A"]);
    git_ok(tmp.path(), &["commit", "-q", "-m", "initial"]);
    tmp
}

// ===========================================================================
// OC-F20: Shadow Git Snapshot Engine, Staged Revert/Unrevert & Take-Back
// ===========================================================================

#[test]
fn oc_f20_shadow_git_capture_diff_restore_never_touches_user_git() {
    let repo = init_temp_git_repo(&[
        ("src/main.rs", "fn main() { println!(\"v1\"); }\n"),
        ("README.md", "# v1\n"),
    ]);
    let data_dir = TempDir::new().expect("data dir");

    let head_before = git_ok(repo.path(), &["rev-parse", "HEAD"]);
    let index_before = std::fs::read(repo.path().join(".git/index")).expect("read user index");

    let engine = ShadowSnapshotEngine::new(data_dir.path(), "demo-proj", repo.path());
    assert!(engine.is_git_worktree());
    assert!(engine
        .shadow_dir()
        .starts_with(data_dir.path().join("snapshot").join("demo-proj")));

    let snap1 = engine.capture().expect("capture baseline");
    assert!(!snap1.noop);
    assert_eq!(snap1.mode, SnapshotMode::ShadowGit);
    let tree1 = snap1.tree_id.expect("tree1 hash");
    assert_eq!(tree1.len(), 40);

    // Mutate tracked file and add untracked shell artifact
    std::fs::write(
        repo.path().join("src/main.rs"),
        "fn main() { println!(\"v2\"); }\n",
    )
    .expect("edit main.rs");
    std::fs::write(repo.path().join("bash_out.log"), "shell mutation\n").expect("create log");

    let changed_files = engine.files(&tree1, None).expect("list changed files");
    assert_eq!(
        changed_files,
        vec!["bash_out.log".to_string(), "src/main.rs".to_string()]
    );

    let diffs = engine.diff(&tree1, None, 3, None).expect("compute diffs");
    assert_eq!(diffs.len(), 2);
    let main_diff = diffs
        .iter()
        .find(|d| d.path == "src/main.rs")
        .expect("main.rs diff");
    assert_eq!(main_diff.status, FileChangeStatus::Modified);
    assert_eq!(main_diff.additions, 1);
    assert_eq!(main_diff.deletions, 1);
    assert!(main_diff.patch.contains("v2"));
    let log_diff = diffs
        .iter()
        .find(|d| d.path == "bash_out.log")
        .expect("bash_out.log diff");
    assert_eq!(log_diff.status, FileChangeStatus::Added);

    // Full restore resets modified file AND removes added untracked file
    let report = engine.restore(&tree1, None).expect("restore tree1");
    assert!(!report.noop);
    assert!(report.removed_files.contains(&"bash_out.log".to_string()));
    assert!(!repo.path().join("bash_out.log").exists());
    assert_eq!(
        std::fs::read_to_string(repo.path().join("src/main.rs")).expect("read main.rs"),
        "fn main() { println!(\"v1\"); }\n"
    );

    // User repository HEAD and index bytes MUST be 100% untouched
    assert_eq!(git_ok(repo.path(), &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        std::fs::read(repo.path().join(".git/index")).expect("read user index after"),
        index_before
    );
    assert_eq!(git_ok(repo.path(), &["status", "--porcelain"]), "");
}

#[test]
fn oc_f20_staged_revert_unrevert_selective_paths_and_file_map() {
    let repo = init_temp_git_repo(&[
        ("a.rs", "pub const A: i32 = 1;\n"),
        ("b.rs", "pub const B: i32 = 2;\n"),
    ]);
    let data_dir = TempDir::new().expect("data dir");
    let engine = ShadowSnapshotEngine::new(data_dir.path(), "sel-proj", repo.path());
    let base = engine
        .record_session_baseline("sess_1")
        .expect("baseline")
        .tree_id
        .expect("base tree");

    std::fs::write(repo.path().join("a.rs"), "pub const A: i32 = 100;\n").expect("edit a");
    std::fs::write(repo.path().join("b.rs"), "pub const B: i32 = 200;\n").expect("edit b");
    let after_edit = engine.capture().expect("after edit").tree_id.expect("tree2");

    // Selective revert restores ONLY a.rs leaving sibling b.rs intact
    let rev = engine
        .stage_revert("sess_1", Some("msg_2".into()), Some(&base), true, Some(vec!["a.rs".into()]))
        .expect("selective revert");
    assert!(rev.reverted && rev.staged && rev.queue_edit_blocked);
    assert_eq!(rev.effect, "Reverted");
    assert!(engine.is_queue_edit_blocked("sess_1"));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.rs")).expect("read a"),
        "pub const A: i32 = 1;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("b.rs")).expect("read b"),
        "pub const B: i32 = 200;\n"
    );

    // Unrevert redoes staged revert and clears queue lock
    let unrev = engine.unrevert("sess_1").expect("unrevert");
    assert!(unrev.unreverted && !unrev.noop);
    assert!(!engine.is_queue_edit_blocked("sess_1"));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.rs")).expect("read a after unrevert"),
        "pub const A: i32 = 100;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("b.rs")).expect("read b after unrevert"),
        "pub const B: i32 = 200;\n"
    );

    // restore_file_map supports heterogeneous tree IDs per file
    let mut map = BTreeMap::new();
    map.insert("a.rs".to_string(), base.clone());
    map.insert("b.rs".to_string(), after_edit);
    engine.restore_file_map(&map).expect("restore file map");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.rs")).expect("read a"),
        "pub const A: i32 = 1;\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("b.rs")).expect("read b"),
        "pub const B: i32 = 200;\n"
    );

    // Commit revert clears staged state cleanly
    engine
        .stage_revert("sess_1", None, Some(&base), false, None)
        .expect("stage without files");
    assert!(engine.is_queue_edit_blocked("sess_1"));
    assert!(engine.commit_revert("sess_1").is_some());
    assert!(!engine.is_queue_edit_blocked("sess_1"));
}

#[test]
fn oc_f20_take_back_files_false_preserves_concurrent_disk_edits() {
    let repo = init_temp_git_repo(&[("service.rs", "pub fn port() -> u16 { 8080 }\n")]);
    let data_dir = TempDir::new().expect("data dir");
    let engine = ShadowSnapshotEngine::new(data_dir.path(), "tb-proj", repo.path());
    engine.record_session_baseline("sess_tb").expect("baseline");

    let user_edit = "pub fn port() -> u16 { 9090 } // manual user edit\n";
    std::fs::write(repo.path().join("service.rs"), user_edit).expect("user edit");
    std::fs::write(repo.path().join("keep_me.txt"), "do not delete\n").expect("untracked");

    let outcome = engine
        .take_back("sess_tb", Some("msg_1".into()), "Take back this prompt", false)
        .expect("take_back files=false");
    assert!(outcome.ok);
    assert!(!outcome.files && !outcome.files_touched);
    assert_eq!(outcome.draft, "Take back this prompt");
    assert_eq!(
        std::fs::read_to_string(repo.path().join("service.rs")).expect("read service.rs"),
        user_edit
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("keep_me.txt")).expect("read keep_me"),
        "do not delete\n"
    );
}

#[test]
fn oc_f20_non_git_noop_path_guards_head_fallback_and_worktree_isolation() {
    let plain_dir = TempDir::new().expect("plain dir");
    std::fs::write(plain_dir.path().join("notes.md"), "plain text\n").expect("write notes");
    let data_dir = TempDir::new().expect("data dir");

    let noop_engine = ShadowSnapshotEngine::new(data_dir.path(), "plain", plain_dir.path());
    assert!(!noop_engine.is_git_worktree());
    let cap = noop_engine.capture().expect("noop capture");
    assert!(cap.noop && cap.mode == SnapshotMode::Noop && cap.tree_id.is_none());
    assert!(noop_engine.files("deadbeef", None).expect("noop files").is_empty());

    // Real repo: test read-only HEAD baseline import without explicit prior capture
    let repo = init_temp_git_repo(&[("lib.rs", "pub const X: i32 = 10;\n")]);
    let head_before = git_ok(repo.path(), &["rev-parse", "HEAD"]);
    std::fs::write(repo.path().join("lib.rs"), "pub const X: i32 = 999;\n").expect("mutate");

    let engine = ShadowSnapshotEngine::new(data_dir.path(), "head-proj", repo.path());
    let base = engine
        .ensure_session_baseline("sess_head")
        .expect("head baseline")
        .expect("tree sha");
    let diffs = engine.diff(&base, None, 3, None).expect("diff from head");
    assert_eq!(diffs.len(), 1);
    assert_eq!(diffs[0].path, "lib.rs");

    // Path traversal / .git target rejected cleanly
    let bad = engine.restore(&base, Some(&["../outside.txt".into()]));
    assert!(matches!(bad, Err(SnapshotError::InvalidPath { .. })));
    let bad_git = engine.restore(&base, Some(&[".git/config".into()]));
    assert!(matches!(bad_git, Err(SnapshotError::InvalidPath { .. })));

    // Repack runs cleanly and user HEAD stays untouched
    assert!(engine.pack_objects_if_due(0).expect("repack"));
    assert_eq!(git_ok(repo.path(), &["rev-parse", "HEAD"]), head_before);

    // Separate git worktree gets its own isolated shadow_dir
    let wt_parent = TempDir::new().expect("wt parent");
    let wt_path = wt_parent.path().join("wt_isolated");
    git_ok(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "test-wt",
            wt_path.to_str().expect("wt utf8"),
        ],
    );
    let wt_engine = ShadowSnapshotEngine::new(data_dir.path(), "head-proj", &wt_path);
    assert_ne!(engine.shadow_dir(), wt_engine.shadow_dir());
}

// ===========================================================================
// OC-F21: Session Fork, Adaptive Export/Import JSON & Redacted Session Share
// ===========================================================================

#[test]
fn oc_f21_fork_before_message_and_missing_message_rejected() {
    let store = HermesStateStore::open_in_memory().expect("in-memory store");
    let imported = import_session_value(
        &store,
        &json!({
            "info": {"id": "fork_src_1", "title": "Parent Session"},
            "messages": [
                {"id": "msg_1", "role": "user", "content": "First step"},
                {"id": "msg_2", "role": "assistant", "content": "First reply"},
                {"id": "msg_3", "role": "user", "content": "Branch before here"},
                {"id": "msg_4", "role": "assistant", "content": "Second reply"}
            ]
        }),
        Some("user_42"),
    )
    .expect("import parent");

    let forked = fork_session(
        &store,
        &ForkSessionRequest {
            source_session_id: imported.session_id.clone(),
            before_message_id: Some("msg_3".to_string()),
            title: None,
            owner_user_id: Some("user_42".to_string()),
        },
    )
    .expect("fork before msg_3");

    assert_ne!(forked.session_id, imported.session_id);
    assert_eq!(forked.copied_messages, 2);

    let exported_fork = export_session(&store, &forked.session_id).expect("export fork");
    let ids: Vec<&str> = exported_fork.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["msg_1", "msg_2"]);
    assert!(!ids.contains(&"msg_3"));

    // Non-existent before_message_id returns typed MessageNotFound error
    let err = fork_session(
        &store,
        &ForkSessionRequest {
            source_session_id: imported.session_id,
            before_message_id: Some("msg_does_not_exist".to_string()),
            title: None,
            owner_user_id: None,
        },
    );
    assert!(matches!(err, Err(SessionOpsError::MessageNotFound { .. })));
}

#[test]
fn oc_f21_adaptive_export_shrinks_200_50_10_1_and_validates_import() {
    assert_eq!(EXPORT_PAGE_LIMITS, [200, 50, 10, 1]);
    assert_eq!(MAX_INLINE_EXPORT_BYTES, 32 * 1024 * 1024);
    assert_eq!(next_export_page_limit(200), Some(50));
    assert_eq!(next_export_page_limit(50), Some(10));
    assert_eq!(next_export_page_limit(10), Some(1));
    assert_eq!(next_export_page_limit(1), None);

    let store = HermesStateStore::open_in_memory().expect("store");
    let sess = store
        .create_session(CreateSessionRequest {
            id: Some("big_export_sess".to_string()),
            title: Some("Screenshot Heavy Session".to_string()),
            ..Default::default()
        })
        .expect("create session");

    let chunk = "X".repeat(1_200);
    for idx in 0..75 {
        store
            .append_message(AppendMessageRequest {
                id: Some(format!("big_m_{idx}")),
                session_id: sess.id.clone(),
                role: if idx % 2 == 0 { "user" } else { "assistant" }.to_string(),
                content: format!("msg_{idx}:{chunk}"),
                ..Default::default()
            })
            .expect("append");
    }

    // Use a 2,500-byte inline page budget so 200 -> 50 -> 10 -> 1 triggers all shrink steps
    let doc = export_session_with_budget(&store, &sess.id, 2_500, 64 * 1024)
        .expect("adaptive export");
    assert_eq!(doc.messages.len(), 75);
    assert!(doc.export_meta.shrink_events >= 3);
    assert!(doc.export_meta.page_sizes_used.contains(&1));
    assert!(doc.export_meta.inline_media_only);
    assert_eq!(doc.messages[0].id, "big_m_0");
    assert_eq!(doc.messages[74].id, "big_m_74");

    // Roundtrip re-import produces clean independent session
    let json_text = serde_json::to_string(&doc).expect("serialize export");
    let reimported = import_session_json_str(&store, &json_text, None).expect("reimport");
    assert_ne!(reimported.session_id, sess.id);
    assert_eq!(reimported.imported_messages, 75);

    // Malformed JSON and schema violations fail cleanly without corrupting existing sessions
    assert!(matches!(
        import_session_json_str(&store, "{not valid json [[[", None),
        Err(SessionOpsError::InvalidImport { .. })
    ));
    assert!(matches!(
        import_session_value(&store, &json!({"info": "bad", "messages": "bad"}), None),
        Err(SessionOpsError::InvalidImport { .. })
    ));
    assert_eq!(
        export_session(&store, &sess.id).expect("existing healthy").messages.len(),
        75
    );
}

#[test]
fn oc_f21_share_unshare_redacts_secrets_and_revokes_to_404() {
    let store = HermesStateStore::open_in_memory().expect("store");
    let secret_fb = "fb_sk_liveprefix01_superSecretMaterial9988776655";
    let secret_sk = "sk-proj-e2eSecretOpenAiKey112233445566";
    let secret_bearer = "Bearer eyJhbGciOiJSUzI1NiJ9.e2eSecretOAuthPayload.sig123456";
    let caller_tok = "tok_caller_session_secret_987654321";

    let imported = import_session_value(
        &store,
        &json!({
            "info": {"id": "share_secret_sess", "title": "Share Leak Check"},
            "messages": [
                {"id": "s1", "role": "user", "content": format!("Keys: {secret_fb} and {secret_sk}")},
                {"id": "s2", "role": "assistant", "content": format!("Authorization: {secret_bearer} / {caller_tok}")}
            ]
        }),
        None,
    )
    .expect("import");

    let shared = share_session(&store, &imported.session_id, &[caller_tok.to_string()])
        .expect("share session");
    assert!(shared.shared && shared.read_only);
    assert!(shared.url.starts_with("/api/v1/hermes/shares/"));
    assert!(shared.redactions_count >= 3);

    let snapshot = get_shared_snapshot(&store, &shared.share_id).expect("fetch share");
    let raw_published = serde_json::to_string(&snapshot).expect("serialize snapshot");
    assert!(!raw_published.contains(secret_fb));
    assert!(!raw_published.contains(secret_sk));
    assert!(!raw_published.contains("e2eSecretOAuthPayload"));
    assert!(!raw_published.contains(caller_tok));

    // Also test direct redactor on PEM block
    let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEF\n-----END PRIVATE KEY-----";
    let (clean_pem, pem_hits) = redact_secrets_for_share(pem, &[]);
    assert!(pem_hits >= 1 && !clean_pem.contains("MIIEvQIBADAN"));

    // Unshare revokes share token cleanly
    let unshared = unshare_session(&store, &imported.session_id).expect("unshare");
    assert!(!unshared.shared && unshared.unshared);
    assert!(matches!(
        get_shared_snapshot(&store, &shared.share_id),
        Err(SessionOpsError::ShareNotFound { .. })
    ));
}

// ===========================================================================
// OC-F22: Agent Modes, Custom Agents/Commands, Live Instructions, opencode.json(c)
// ===========================================================================

#[test]
fn oc_f22_builtin_agents_plan_blocked_error_explore_and_queued_switch() {
    let plan_dir = Path::new("/home/dev/.opencode/plan");
    let agents = builtin_agents(plan_dir);
    assert!(agents.iter().any(|a| a.id == "build" && a.kind == AgentKind::Primary));
    assert!(agents.iter().any(|a| a.id == "plan" && a.kind == AgentKind::Primary));
    assert!(agents.iter().any(|a| a.id == "explore" && a.kind == AgentKind::Primary));
    assert!(agents.iter().any(|a| a.id == "general" && a.kind == AgentKind::Subagent));
    assert!(agents.iter().any(|a| a.id == "title" && a.kind == AgentKind::Hidden));
    assert!(agents.iter().any(|a| a.id == "summary" && a.kind == AgentKind::Hidden));
    assert!(agents.iter().any(|a| a.id == "compaction" && a.kind == AgentKind::Hidden));
    assert!(!HiddenPromptKind::Title.prompt_text().is_empty());
    assert!(!HiddenPromptKind::Summary.prompt_text().is_empty());
    assert!(!HiddenPromptKind::Compaction.prompt_text().is_empty());

    // Plan mode permits writes inside plan_dir / .opencode/plan/* and blocks repo edits with BlockedError
    assert!(check_plan_mode_action(plan_dir, "write", "/home/dev/.opencode/plan/roadmap.md").is_ok());
    let blocked = check_plan_mode_action(plan_dir, "edit", "/workspace/src/lib.rs")
        .expect_err("Plan mode must block repo edits");
    assert!(blocked.hint.contains(".opencode/plan"));
    assert!(blocked.hint.contains("Build"));

    // Explore mode is read-only whitelist + prompts on .env
    let exp_rules = explore_mode_rules();
    assert_eq!(
        evaluate_permission_policy("read", "src/main.rs", &exp_rules, &[], EvaluateOptions::default())
            .decision,
        PermissionEffect::Allow
    );
    assert_eq!(
        evaluate_permission_policy("read", ".env.production", &exp_rules, &[], EvaluateOptions::default())
            .decision,
        PermissionEffect::Ask
    );
    assert_eq!(
        evaluate_permission_policy("write", "src/main.rs", &exp_rules, &[], EvaluateOptions::default())
            .decision,
        PermissionEffect::Deny
    );

    // General subagent denies nested subagent and question
    let gen_rules = general_subagent_rules();
    assert_eq!(
        evaluate_permission_policy("subagent", "child", &gen_rules, &[], EvaluateOptions::default())
            .decision,
        PermissionEffect::Deny
    );
    assert_eq!(
        evaluate_permission_policy("question", "ask_user", &gen_rules, &[], EvaluateOptions::default())
            .decision,
        PermissionEffect::Deny
    );

    // Unknown mode returns structured UnknownAgentMode error
    assert!(matches!(
        AgentMode::parse("nonexistent_god_mode"),
        Err(ConfigError::UnknownAgentMode { .. })
    ));

    // Delivery::Queue does NOT mutate active running turn
    let mut mode_state = SessionAgentModeState::new("sess_q", AgentMode::Build);
    mode_state.turn_running = true;
    let queued = mode_state.apply_choice(AgentMode::Plan, Delivery::Queue);
    assert_eq!(queued.active_mode, "build");
    assert_eq!(queued.queued_mode.as_deref(), Some("plan"));
    assert!(!queued.mutated_running_turn);
    mode_state.on_turn_finished();
    assert_eq!(mode_state.active_mode, AgentMode::Plan);

    // SkillLoadError extracts skill name and is definitively non-transient
    let sk_err = SkillLoadError::new("rune-ui", "missing SKILL.md");
    assert!(sk_err.failed_for_sure() && !sk_err.transient());
    assert_eq!(
        SkillLoadError::extract_skill_name(r#"{"error":"SkillLoadError","skill":"deploy-prod"}"#).as_deref(),
        Some("deploy-prod")
    );
}

#[test]
fn oc_f22_custom_markdown_discovery_instructions_notice_and_layered_jsonc() {
    let ws = TempDir::new().expect("ws");
    let global_dir = TempDir::new().expect("global");
    let sys_dir = TempDir::new().expect("system");

    for (rel, body) in [
        (
            ".opencode/agents/reviewer.md",
            "---\nname: reviewer\nmode: plan\ndescription: Audits PRs\n---\nReview carefully.\n",
        ),
        (
            ".opencode/commands/release.md",
            "---\ndescription: Prepare release notes\n---\nSummarize commits.\n",
        ),
        (
            ".fabushi/agents/architect.md",
            "---\nname: architect\nmode: build\n---\nDesign crate boundaries.\n",
        ),
        (
            ".fabushi/commands/lint.md",
            "---\ndescription: Run guardrails\n---\nCheck guardrails.\n",
        ),
    ] {
        let p = ws.path().join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, body).expect("write md");
    }

    let discovered = discover_custom_agents_and_commands(&[ws.path()], &ws.path().join(".opencode/plan"))
        .expect("discover extensions");
    assert_eq!(discovered.agents.len(), 2);
    assert_eq!(discovered.commands.len(), 2);
    assert!(discovered.agents.iter().any(|a| a.id == "reviewer" && a.mode == AgentMode::Plan));
    assert!(discovered.agents.iter().any(|a| a.id == "architect" && a.mode == AgentMode::Build));
    assert!(discovered.commands.iter().any(|c| c.name == "release" && c.source_namespace == ".opencode"));
    assert!(discovered.commands.iter().any(|c| c.name == "lint" && c.source_namespace == ".fabushi"));

    // Live AGENTS.md & CLAUDE.md discovery emits NoticeKind::Instructions on change only
    std::fs::write(ws.path().join("AGENTS.md"), "# Rules\nZero unsafe.\n").expect("write AGENTS");
    std::fs::write(ws.path().join("CLAUDE.md"), "# Claude\nStay focused.\n").expect("write CLAUDE");
    let mut tracker = InstructionDiscoveryTracker::new();
    let notice1 = tracker
        .scan(ws.path(), Some(ws.path()), None)
        .expect("initial notice");
    assert_eq!(notice1.kind, NoticeKind::Instructions);
    assert_eq!(notice1.files.len(), 2);
    assert!(tracker.scan(ws.path(), Some(ws.path()), None).is_none());

    std::fs::write(ws.path().join("AGENTS.md"), "# Rules v2\nZero unsafe + tests.\n")
        .expect("update AGENTS");
    let notice2 = tracker
        .scan(ws.path(), Some(ws.path()), None)
        .expect("live reload notice");
    assert_eq!(notice2.kind, NoticeKind::Instructions);
    assert_eq!(notice2.changed_paths.len(), 1);

    // Layered opencode.json(c) enforces system > global > project precedence
    std::fs::write(
        ws.path().join("opencode.jsonc"),
        "// project layer\n{\n  \"default_agent\": \"build\",\n  \"theme\": \"project-light\",\n  \"model\": \"project-model\",\n  \"docs_url\": \"https://example.com//keep-slashes\",\n}\n",
    )
    .expect("write project jsonc");
    std::fs::write(
        global_dir.path().join("opencode.jsonc"),
        "/* global layer */\n{\"theme\": \"global-dark\", \"model\": \"global-model\"}\n",
    )
    .expect("write global jsonc");
    std::fs::write(
        sys_dir.path().join("opencode.jsonc"),
        "// system managed policy\n{\"theme\": \"system-enforced\", \"auto_accept\": false}\n",
    )
    .expect("write system jsonc");

    let cfg = LayeredConfigLoader::load_from_dirs(
        Some(sys_dir.path()),
        Some(global_dir.path()),
        Some(ws.path()),
    )
    .expect("load layered config");
    assert_eq!(cfg.theme.as_deref(), Some("system-enforced")); // System > Global > Project
    assert_eq!(cfg.model.as_deref(), Some("global-model")); // Global > Project
    assert_eq!(cfg.default_agent.as_deref(), Some("build")); // Preserved from Project
    assert_eq!(cfg.auto_accept, Some(false));
    assert_eq!(
        cfg.raw.get("docs_url").and_then(|v| v.as_str()),
        Some("https://example.com//keep-slashes")
    );
    assert_eq!(
        cfg.layers_loaded,
        vec![ConfigLayerKind::Project, ConfigLayerKind::Global, ConfigLayerKind::System]
    );

    // Malformed JSONC returns structured ParseError without panicking
    assert!(matches!(
        parse_opencode_jsonc("/* unterminated comment {\"a\": 1}", "broken.jsonc"),
        Err(ConfigError::ParseError { .. })
    ));
    let invalid_layer = ConfigLayer {
        kind: ConfigLayerKind::Project,
        path: ws.path().join("bad.json"),
        value: json!(["not", "an", "object"]),
    };
    assert!(matches!(
        LayeredConfigLoader::merge_layers(&[invalid_layer]),
        Err(ConfigError::ValidationError { .. })
    ));
}

// ===========================================================================
// OC-F23: Composable Wildcard Permission Algebra, Auto-Accept Floor & Doom-Loop
// ===========================================================================

#[test]
fn oc_f23_override_fallback_algebra_cross_os_guards_and_site_urls() {
    let defaults = [PermissionRule::ask("shell", "*")];
    let agent = [PermissionRule::allow("shell", "git *")];
    let session = [PermissionRule::deny("shell", "git push --force*")];
    let layered = compose_override_layers(&[&defaults, &agent, &session]);

    let r_status = evaluate_permission_policy("shell", "git status -s", &layered, &[], EvaluateOptions::default());
    assert_eq!(r_status.decision, PermissionEffect::Allow);
    assert_eq!(r_status.matched_source, MatchedSource::Override);

    let r_force = evaluate_permission_policy(
        "shell",
        "git push --force origin main",
        &layered,
        &[],
        EvaluateOptions::default(),
    );
    assert_eq!(r_force.decision, PermissionEffect::Deny);
    assert_eq!(r_force.matched_source, MatchedSource::Override);

    // Fallback settles Ask ONLY and NEVER overrides explicit Deny or Allow
    let override_deny = [PermissionRule::deny("read", "*.env*")];
    let fallback_allow = [PermissionRule::allow("read", "*")];
    let denied_env = evaluate_permission_policy(
        "read",
        ".ENV",
        &override_deny,
        &fallback_allow,
        EvaluateOptions {
            auto_accept: true,
            ignores_case: true,
            ..Default::default()
        },
    );
    assert_eq!(denied_env.decision, PermissionEffect::Deny);
    assert_eq!(denied_env.effective, PermissionEffect::Deny);
    assert_eq!(denied_env.matched_source, MatchedSource::Override);

    let override_ask = [PermissionRule::ask("read", "src/*")];
    let settled = evaluate_permission_policy(
        "read",
        "src/lib.rs",
        &override_ask,
        &fallback_allow,
        EvaluateOptions::default(),
    );
    assert_eq!(settled.decision, PermissionEffect::Allow);
    assert_eq!(settled.matched_source, MatchedSource::Fallback);

    // Cross-OS case-insensitive .env & external_directory detection
    assert!(is_env_secret_path(".ENV"));
    assert!(is_env_secret_path("config\\.EnV.local"));
    assert!(!is_env_secret_path(".env.example"));
    assert!(wildcard_matches("*.env*", "config/.EnV.local", true));

    let ws = TempDir::new().expect("ws");
    assert!(!is_external_directory(Path::new("src/lib.rs"), ws.path()));
    assert!(is_external_directory(Path::new("../outside/secret.key"), ws.path()));

    // Site-scoped URL "Allow always" pattern generation
    assert_eq!(
        site_scoped_url_pattern("https://Docs.RS/gpui/latest/gpui/").expect("site url"),
        "https://docs.rs/*"
    );
    assert!(site_scoped_url_pattern("file:///etc/passwd").is_err());
    assert!(site_scoped_url_pattern("https://user:pass@example.com/secret").is_err());
}

#[test]
fn oc_f23_auto_accept_floor_reject_guidance_doom_loop_and_security_engine_hook() {
    // Non-bypassable required:true & PendingInteraction::Form floor
    let routine = evaluate_permission_policy(
        "shell",
        "cargo fmt --check",
        &[],
        &[],
        EvaluateOptions {
            required: false,
            auto_accept: true,
            ..Default::default()
        },
    );
    assert_eq!(routine.effective, PermissionEffect::Allow);
    assert!(routine.auto_accepted && !routine.blocked_auto_accept);

    let required_call = evaluate_permission_policy(
        "shell",
        "rm -rf /workspace/data",
        &[],
        &[],
        EvaluateOptions {
            required: true,
            auto_accept: true,
            ..Default::default()
        },
    );
    assert_eq!(required_call.effective, PermissionEffect::Ask);
    assert!(!required_call.auto_accepted && required_call.blocked_auto_accept);

    let form_prompt = PendingInteraction::Form {
        request_id: "frm_1".into(),
        title: "Deploy confirmation".into(),
        fields: vec!["target_env".into()],
    };
    assert!(!form_prompt.eligible_for_auto_accept());
    let question_eval = evaluate_permission_policy(
        "question",
        "confirm_deploy",
        &[],
        &[],
        EvaluateOptions {
            required: false,
            auto_accept: true,
            ..Default::default()
        },
    );
    assert_eq!(question_eval.effective, PermissionEffect::Ask);
    assert!(question_eval.blocked_auto_accept);

    // Per-project AutoAcceptStore
    let mut store = AutoAcceptStore::new(false);
    assert!(!store.is_enabled("proj_a"));
    assert!(store.toggle_project("proj_a"));
    assert!(store.is_enabled("proj_a"));
    assert!(!store.is_enabled("proj_b"));

    // PermissionPolicyEngine reply: once, always (site-scoped), reject with inline guidance
    let mut policy = PermissionPolicyEngine::new();
    let always_web = policy.apply_reply(
        "sess_p",
        PermissionReplyRequest {
            request_id: "req_web".into(),
            decision: PermissionReplyDecision::Always,
            action: Some("webfetch".into()),
            pattern: Some("https://docs.rs/tokio/latest".into()),
            guidance: None,
        },
    );
    assert_eq!(
        always_web
            .saved_fallback_rule
            .as_ref()
            .map(|r| r.pattern.as_str()),
        Some("https://docs.rs/*")
    );
    let web_eval = policy.evaluate_for_session(
        "sess_p",
        "webfetch",
        "https://docs.rs/serde/latest",
        EvaluateOptions::default(),
    );
    assert_eq!(web_eval.decision, PermissionEffect::Allow);

    let rejected = policy.apply_reply(
        "sess_p",
        PermissionReplyRequest {
            request_id: "req_rej".into(),
            decision: PermissionReplyDecision::Reject,
            action: Some("edit".into()),
            pattern: Some("Cargo.lock".into()),
            guidance: Some("Use cargo check instead of modifying Cargo.lock".into()),
        },
    );
    assert_eq!(rejected.decision, PermissionReplyDecision::Reject);
    assert!(rejected
        .correction_error
        .as_ref()
        .is_some_and(|e| e.guidance.contains("Cargo.lock")));

    // Doom-Loop Detector pauses on 3 consecutive identical calls (key-order invariant)
    assert_eq!(DOOM_LOOP_MAX_CONSECUTIVE, 3);
    let mut doom = DoomLoopDetector::default();
    assert!(!doom.record_call("shell", &json!({"cmd": "cargo test", "a": 1, "b": 2})).is_paused());
    assert!(!doom.record_call("shell", &json!({"b": 2, "cmd": "cargo test", "a": 1})).is_paused());
    let third = doom.record_call("shell", &json!({"a": 1, "b": 2, "cmd": "cargo test"}));
    assert!(third.is_paused());
    // Distinct call resets streak
    assert!(!doom.record_call("read", &json!({"path": "Cargo.toml"})).is_paused());
    assert_eq!(doom.consecutive_count(), 1);

    // SecurityEngine thin hooks & fb_sk_ redaction
    let ws = TempDir::new().expect("ws");
    let mut sec = SecurityEngine::new(ws.path());
    sec.set_project_auto_accept("proj_sec", true);
    assert!(sec.is_project_auto_accept("proj_sec"));
    let auto_ok = sec.evaluate_permission_for_project("proj_sec", "s1", "shell", "cargo check", false);
    assert_eq!(auto_ok.effective, PermissionEffect::Allow);
    let floor_hold = sec.evaluate_permission_for_project("proj_sec", "s1", "shell", "rm -rf /tmp/x", true);
    assert_eq!(floor_hold.effective, PermissionEffect::Ask);
    assert!(floor_hold.blocked_auto_accept);

    assert!(!sec.record_tool_call_doom_loop("s1", "grep", &json!({"q": "foo"})).is_paused());
    assert!(!sec.record_tool_call_doom_loop("s1", "grep", &json!({"q": "foo"})).is_paused());
    assert!(sec.record_tool_call_doom_loop("s1", "grep", &json!({"q": "foo"})).is_paused());
    sec.reset_doom_loop("s1");
    assert!(!sec.record_tool_call_doom_loop("s1", "grep", &json!({"q": "foo"})).is_paused());

    let scan = sec.scan_output("key=fb_sk_test1234567890abcdef");
    assert!(!scan.sanitized_text.contains("fb_sk_test1234567890abcdef"));
}
