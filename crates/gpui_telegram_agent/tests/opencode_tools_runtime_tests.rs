//! Dedicated integration tests for OC-F24, OC-F25, OC-F26, and OC-F27
//! (`tool_io`, `lsp_format` / `lsp` / `formatter`, `workflows`, `browser_policy`, `mcp_bridge`).

use gpui_telegram_agent::opencode::browser_policy::{
    AllowedUrl, BrowserGrant, BrowserPolicy, Refusal, is_cdp_method_allowed,
    sanitize_download_filename,
};
use gpui_telegram_agent::opencode::formatter::{AutoFormatter, FormatOutcome, FormatterSpec, builtin_formatters};
use gpui_telegram_agent::opencode::lsp::{
    LspDiagnostic, LspDiagnosticSeverity, LspManager, LspServerSpec, builtin_lsp_servers,
    encode_lsp_frame, format_diagnostics_for_tool_result, read_lsp_frame,
    scope_and_cap_diagnostics,
};
use gpui_telegram_agent::opencode::mcp_bridge::{DesktopBridgeAction, McpBridgeError, McpCall, ReverseMcpBridge};
use gpui_telegram_agent::opencode::tool_io::{
    ContextPruner, ContextPrunerConfig, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES,
    PrunableMessage, TOOL_OUTPUT_RETENTION_SECS, ToolInputRepair, ToolInputRepairError,
    ToolOutputSpiller, truncate_tool_output,
};
use gpui_telegram_agent::opencode::workflows::{
    BtwContextMessage, BtwEngine, BtwRequest, GoalCommand, GoalError, GoalJudgeVerdict,
    GoalLoopManager, GoalStatus, MAX_ROUNDS, MAX_STALLS, WorktreeError, WorktreeManager,
};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

// ============================================================================
// OC-F24: ToolInputRepair, ToolOutput Spill-to-Disk & 2-Stage Context Pruner
// ============================================================================

#[test]
fn ocf24_tool_input_repair_coerces_types_strips_extra_keys_and_aliases_bash() {
    let repairer = ToolInputRepair::new();
    let schema = json!({
        "type": "object",
        "required": ["command", "timeout_secs", "dry_run"],
        "additionalProperties": false,
        "properties": {
            "command": { "type": "string" },
            "timeout_secs": { "type": "integer" },
            "ratio": { "type": "number" },
            "dry_run": { "type": "boolean" },
            "env": {
                "type": "object",
                "properties": {
                    "RETRIES": { "type": "integer" }
                }
            },
            "tags": {
                "type": "array",
                "items": { "type": "string" }
            }
        }
    });

    // Pass stringified top-level JSON, stringified nested object/array, stringified int/float/bool,
    // an unknown extra key on a closed schema, AND the `Bash` tool alias.
    let raw = json!(r#"{
        "command": "cargo check",
        "timeout_secs": "45",
        "ratio": "0.75",
        "dry_run": "true",
        "env": "{\"RETRIES\": \"3\"}",
        "tags": "[\"ci\", \"fast\"]",
        "unknown_extra_field": "drop-me"
    }"#);

    let repaired = repairer
        .repair_tool_input("Bash", raw, &schema)
        .expect("should repair stringified inputs");
    assert_eq!(repaired.canonical_tool, "shell");
    assert!(repaired.was_repaired());
    assert_eq!(repaired.repaired_input["command"], json!("cargo check"));
    assert_eq!(repaired.repaired_input["timeout_secs"], json!(45));
    assert_eq!(repaired.repaired_input["ratio"], json!(0.75));
    assert_eq!(repaired.repaired_input["dry_run"], json!(true));
    assert_eq!(repaired.repaired_input["env"]["RETRIES"], json!(3));
    assert_eq!(repaired.repaired_input["tags"], json!(["ci", "fast"]));
    assert!(
        repaired.repaired_input.get("unknown_extra_field").is_none(),
        "unknown extra key must be stripped when additionalProperties=false"
    );

    let feedback = repaired.feedback_note.expect("must emit <tool-repair> note");
    assert!(feedback.contains("<tool-repair"));
    assert!(feedback.contains("shell"));
    assert!(feedback.contains("unknown_extra_field"));

    // Irredeemable schema mismatch must fail cleanly instead of panicking or passing corrupt input.
    let bad = repairer.repair_tool_input(
        "shell",
        json!({
            "command": "echo hi",
            "timeout_secs": "not_an_integer",
            "dry_run": true
        }),
        &schema,
    );
    assert!(matches!(bad, Err(ToolInputRepairError::SchemaMismatch { .. })));

    let missing = repairer.repair_tool_input("shell", json!({ "command": "ls" }), &schema);
    assert!(matches!(missing, Err(ToolInputRepairError::MissingRequiredField { .. })));
}

#[test]
fn ocf24_tool_output_inline_bounds_spill_ro_fallback_and_7day_sweep() {
    assert_eq!(MAX_TOOL_OUTPUT_LINES, 2_000);
    assert_eq!(MAX_TOOL_OUTPUT_BYTES, 51_200);
    assert_eq!(TOOL_OUTPUT_RETENTION_SECS, 604_800);

    // Exactly 2,000 lines and <= 50 KiB stays inline untouched.
    let exact_lines: String = (0..2_000)
        .map(|i| format!("l{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (out_inline, trunc_inline) =
        truncate_tool_output(&exact_lines, MAX_TOOL_OUTPUT_LINES, MAX_TOOL_OUTPUT_BYTES);
    assert!(!trunc_inline);
    assert_eq!(out_inline, exact_lines);

    // Exactly 51,200 bytes stays inline untouched.
    let exact_bytes = "a".repeat(MAX_TOOL_OUTPUT_BYTES);
    let (out_bytes, trunc_bytes) =
        truncate_tool_output(&exact_bytes, MAX_TOOL_OUTPUT_LINES, MAX_TOOL_OUTPUT_BYTES);
    assert!(!trunc_bytes);
    assert_eq!(out_bytes.len(), MAX_TOOL_OUTPUT_BYTES);

    // Oversized output (>2,000 lines) truncates cleanly with no trailing newline and spills to disk.
    let data_dir = TempDir::new().expect("temp data dir");
    let spiller = ToolOutputSpiller::new(data_dir.path());
    let oversized: String = (0..2_400)
        .map(|i| format!("row_{i:04}_payload_line"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let res = spiller.process("call_abc_123", &oversized);
    assert!(res.truncated);
    assert!(res.preview.lines().count() <= 2_000);
    assert!(res.preview.len() <= MAX_TOOL_OUTPUT_BYTES);
    assert!(!res.preview.ends_with('\n'));
    let spill_path = res.spill_path.expect("must spill oversized output to disk");
    assert!(spill_path.is_file());
    assert!(spill_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("tool_"));
    assert_eq!(fs::read_to_string(&spill_path).unwrap(), oversized);

    // 7-day retention sweep: files younger than 7 days survive; files older than 7 days are removed.
    let now = SystemTime::now();
    let report_keep = spiller.sweep_expired(now);
    assert_eq!(report_keep.scanned, 1);
    assert_eq!(report_keep.removed, 0);
    assert!(spill_path.is_file());

    let future_8_days = now + Duration::from_secs(TOOL_OUTPUT_RETENTION_SECS + 3600);
    let report_sweep = spiller.sweep_expired(future_8_days);
    assert_eq!(report_sweep.removed, 1);
    assert!(!spill_path.exists());

    // Disk-write failure (read-only parent directory) degrades gracefully without panic.
    let ro_parent = TempDir::new().expect("ro parent");
    let ro_data = ro_parent.path().join("readonly_data");
    fs::create_dir_all(&ro_data).unwrap();
    fs::set_permissions(&ro_data, fs::Permissions::from_mode(0o500)).unwrap();
    let ro_spiller = ToolOutputSpiller::new(&ro_data);
    let ro_res = ro_spiller.process("fail_grace", &"z".repeat(70_000));
    fs::set_permissions(&ro_data, fs::Permissions::from_mode(0o700)).unwrap();

    assert!(ro_res.truncated);
    assert!(ro_res.preview.len() <= MAX_TOOL_OUTPUT_BYTES);
    assert!(ro_res.spill_path.is_none());
    assert!(ro_res.spill_error.is_some());
}

#[test]
fn ocf24_two_stage_context_pruner_protects_users_and_recent_tool_outputs() {
    let pruner = ContextPruner::new(ContextPrunerConfig {
        compaction_trigger_tokens: 1_500,
        protect_recent_tool_outputs: 2,
        min_prune_bytes: 512,
    });

    let mut msgs = vec![
        PrunableMessage {
            id: "u1".into(),
            role: "user".into(),
            tool_name: None,
            content: "Please inspect workspace files carefully.".into(),
            already_pruned: false,
        },
        PrunableMessage {
            id: "t1".into(),
            role: "tool".into(),
            tool_name: Some("shell".into()),
            content: "X".repeat(6_000),
            already_pruned: false,
        },
        PrunableMessage {
            id: "t2".into(),
            role: "tool".into(),
            tool_name: Some("read_file".into()),
            content: "Y".repeat(4_000),
            already_pruned: false,
        },
        PrunableMessage {
            id: "u2".into(),
            role: "user".into(),
            tool_name: None,
            content: "Now check the latest test output.".into(),
            already_pruned: false,
        },
        PrunableMessage {
            id: "t3".into(),
            role: "tool".into(),
            tool_name: Some("shell".into()),
            content: "RECENT_1_".to_string() + &"R".repeat(1_200),
            already_pruned: false,
        },
        PrunableMessage {
            id: "t4".into(),
            role: "tool".into(),
            tool_name: Some("shell".into()),
            content: "RECENT_2_".to_string() + &"Q".repeat(1_200),
            already_pruned: false,
        },
    ];

    let report = pruner.prune_stale_tool_outputs(&mut msgs);
    assert_eq!(report.stage1_pruned_count, 2);
    assert!(report.bytes_reclaimed > 9_000);
    assert!(!report.needs_full_compaction, "Stage 1 pruning brought tokens under budget");

    // User messages untouched.
    assert_eq!(msgs[0].content, "Please inspect workspace files carefully.");
    assert_eq!(msgs[3].content, "Now check the latest test output.");
    // Stale tool outputs cleared.
    assert!(msgs[1].already_pruned && msgs[1].content.contains("cleared"));
    assert!(msgs[2].already_pruned && msgs[2].content.contains("cleared"));
    // Recent 2 tool outputs strictly preserved.
    assert!(!msgs[4].already_pruned && msgs[4].content.starts_with("RECENT_1_"));
    assert!(!msgs[5].already_pruned && msgs[5].content.starts_with("RECENT_2_"));
}

// ============================================================================
// OC-F25: Stdio JSON-RPC 2.0 LSP Diagnostics Manager & Post-Edit Auto-Formatter
// ============================================================================

#[tokio::test]
async fn ocf25_lsp_real_stdio_jsonrpc_lifecycle_scoping_capping_and_timeout_cleanup() {
    // 1. Verify built-in registry contains all 4 required language servers.
    let builtins = builtin_lsp_servers();
    let ids: Vec<&str> = builtins.iter().map(|s| s.id.as_str()).collect();
    for expected in [
        "rust-analyzer",
        "typescript-language-server",
        "pyright",
        "gopls",
    ] {
        assert!(ids.contains(&expected), "missing built-in LSP server {expected}");
    }

    // 2. Verify framing round-trip.
    let sample = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    let wire = encode_lsp_frame(&sample);
    let mut cursor = tokio::io::BufReader::new(std::io::Cursor::new(wire));
    let decoded = read_lsp_frame(&mut cursor).await.unwrap().unwrap();
    assert_eq!(decoded, sample);

    // 3. Real stdio JSON-RPC mock LSP server speaking initialize -> didOpen -> didChange -> publishDiagnostics.
    let ws = TempDir::new().expect("ws temp");
    let target_file = ws.path().join("demo.fake");
    fs::write(&target_file, "let broken = 1;\n").unwrap();

    let server_script = ws.path().join("mock_lsp.py");
    fs::write(
        &server_script,
        r#"#!/usr/bin/env python3
import json, sys

def read_msg():
    content_len = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        s = line.decode("utf-8").strip()
        if not s:
            break
        if s.lower().startswith("content-length:"):
            content_len = int(s.split(":", 1)[1].strip())
    if content_len is None:
        return None
    body = sys.stdin.buffer.read(content_len)
    return json.loads(body.decode("utf-8"))

def send_msg(obj):
    raw = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode("ascii") + raw)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "initialize":
        send_msg({"jsonrpc": "2.0", "id": msg["id"], "result": {"capabilities": {}}})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        uri = msg["params"]["textDocument"]["uri"]
        text = msg["params"].get("textDocument", {}).get("text") or msg["params"]["contentChanges"][0]["text"]
        diags = []
        if "broken" in text:
            diags.append({
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 10}},
                "severity": 1,
                "code": "E999",
                "source": "mock-lsp",
                "message": "unresolved identifier `broken`"
            })
        send_msg({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {"uri": uri, "diagnostics": diags}
        })
    elif method == "shutdown":
        send_msg({"jsonrpc": "2.0", "id": msg["id"], "result": None})
    elif method == "exit":
        break
"#,
    )
    .unwrap();
    fs::set_permissions(&server_script, fs::Permissions::from_mode(0o755)).unwrap();

    let mgr = LspManager::new()
        .with_specs(vec![LspServerSpec {
            id: "mock-lsp".to_string(),
            command: server_script.display().to_string(),
            fallback_commands: Vec::new(),
            args: Vec::new(),
            language_id: "fake".to_string(),
            extensions: vec!["fake".to_string()],
            root_markers: Vec::new(),
        }])
        .with_timeout(Duration::from_secs(3));

    // didOpen emits error diagnostic
    let diags_open = mgr
        .diagnostics_for_file(ws.path(), &target_file, "let broken = 1;\n")
        .await;
    assert_eq!(diags_open.len(), 1);
    assert_eq!(diags_open[0].severity, LspDiagnosticSeverity::Error);
    assert!(diags_open[0].message.contains("unresolved identifier"));
    let formatted = format_diagnostics_for_tool_result(&target_file, &diags_open).unwrap();
    assert!(formatted.contains("<lsp-diagnostics") && formatted.contains("E999"));

    // didChange with fixed content clears diagnostics
    let diags_fixed = mgr
        .diagnostics_for_file(ws.path(), &target_file, "let ok = 1;\n")
        .await;
    assert!(diags_fixed.is_empty());
    mgr.shutdown_all().await;

    // 4. Missing binary degrades fail-soft without error.
    let missing_mgr = LspManager::new().with_specs(vec![LspServerSpec {
        id: "absent-lsp".to_string(),
        command: "definitely_nonexistent_lsp_bin_xyz_987".to_string(),
        fallback_commands: Vec::new(),
        args: Vec::new(),
        language_id: "fake".to_string(),
        extensions: vec!["fake".to_string()],
        root_markers: Vec::new(),
    }]);
    let empty = missing_mgr
        .diagnostics_for_file(ws.path(), &target_file, "x")
        .await;
    assert!(empty.is_empty());

    // 5. Unresponsive/hanging LSP child times out cleanly and is killed without deadlock.
    let hang_script = ws.path().join("hang_lsp.sh");
    fs::write(&hang_script, "#!/bin/sh\nsleep 30\n").unwrap();
    fs::set_permissions(&hang_script, fs::Permissions::from_mode(0o755)).unwrap();
    let hang_mgr = LspManager::new()
        .with_specs(vec![LspServerSpec {
            id: "hang-lsp".to_string(),
            command: hang_script.display().to_string(),
            fallback_commands: Vec::new(),
            args: Vec::new(),
            language_id: "fake".to_string(),
            extensions: vec!["fake".to_string()],
            root_markers: Vec::new(),
        }])
        .with_timeout(Duration::from_millis(200));
    let started = std::time::Instant::now();
    let res = hang_mgr
        .diagnostics_for_file(ws.path(), &target_file, "x")
        .await;
    assert!(res.is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "unresponsive LSP must time out promptly"
    );

    // 6. Workspace scoping & capping drops outside-workspace diagnostics and caps count.
    let outside = PathBuf::from("/tmp/outside_file_not_in_ws.rs");
    let mut mixed = vec![LspDiagnostic {
        uri: "file:///tmp/outside_file_not_in_ws.rs".into(),
        path: outside,
        line: 1,
        character: 1,
        severity: LspDiagnosticSeverity::Error,
        code: None,
        source: None,
        message: "outside error".into(),
    }];
    for i in 0..35 {
        mixed.push(LspDiagnostic {
            uri: "file:///inside".into(),
            path: target_file.clone(),
            line: i + 1,
            character: 1,
            severity: LspDiagnosticSeverity::Warning,
            code: None,
            source: None,
            message: format!("warning {i}"),
        });
    }
    let scoped = scope_and_cap_diagnostics(mixed, ws.path(), Some(&target_file), 10);
    assert_eq!(scoped.len(), 10);
    assert!(scoped.iter().all(|d| d.path == fs::canonicalize(&target_file).unwrap()));
}

#[tokio::test]
async fn ocf25_auto_formatter_registry_fail_soft_and_nonzero_exit_preservation() {
    let fmts = builtin_formatters();
    let names: Vec<&str> = fmts.iter().map(|f| f.id.as_str()).collect();
    for expected in [
        "rustfmt",
        "prettier",
        "biome",
        "gofmt",
        "ruff",
        "clang-format",
    ] {
        assert!(names.contains(&expected), "missing built-in formatter {expected}");
    }

    let ws = TempDir::new().expect("fmt ws");
    let sample = ws.path().join("sample.mock");
    let orig = "unchanged_content_line\n";
    fs::write(&sample, orig).unwrap();

    // Missing executable fails soft leaving file intact.
    let missing_fmt = AutoFormatter::new().with_specs(vec![FormatterSpec {
        id: "absent".into(),
        command: "nonexistent_formatter_xyz_999".into(),
        args: Vec::new(),
        extensions: vec!["mock".into()],
    }]);
    let skipped = missing_fmt.format_file(&sample).await;
    assert!(matches!(skipped, FormatOutcome::Skipped { .. }));
    assert_eq!(fs::read_to_string(&sample).unwrap(), orig);

    // Non-zero exit code NEVER overwrites target file even if stdout has garbage or is empty.
    let bad_script = ws.path().join("bad_fmt.sh");
    fs::write(&bad_script, "#!/bin/sh\necho 'CORRUPTED'\nexit 2\n").unwrap();
    fs::set_permissions(&bad_script, fs::Permissions::from_mode(0o755)).unwrap();
    let failing_fmt = AutoFormatter::new().with_specs(vec![FormatterSpec {
        id: "failing".into(),
        command: bad_script.display().to_string(),
        args: Vec::new(),
        extensions: vec!["mock".into()],
    }]);
    let failed = failing_fmt.format_file(&sample).await;
    assert!(matches!(failed, FormatOutcome::FailedSoft { .. }));
    assert_eq!(
        fs::read_to_string(&sample).unwrap(),
        orig,
        "non-zero formatter exit must preserve original file bytes"
    );

    // Valid formatter succeeding with exit 0 updates file cleanly.
    let ok_script = ws.path().join("ok_fmt.sh");
    fs::write(&ok_script, "#!/bin/sh\ntr 'a-z' 'A-Z'\n").unwrap();
    fs::set_permissions(&ok_script, fs::Permissions::from_mode(0o755)).unwrap();
    let ok_fmt = AutoFormatter::new().with_specs(vec![FormatterSpec {
        id: "upper".into(),
        command: ok_script.display().to_string(),
        args: Vec::new(),
        extensions: vec!["mock".into()],
    }]);
    let ok = ok_fmt.format_file(&sample).await;
    assert!(matches!(
        ok,
        FormatOutcome::Formatted { changed: true, .. }
    ));
    assert_eq!(fs::read_to_string(&sample).unwrap(), "UNCHANGED_CONTENT_LINE\n");
}

// ============================================================================
// OC-F26: /btw Isolation, /goal Loop (50/3/processBoot/CAS) & Managed Worktrees
// ============================================================================

#[test]
fn ocf26_btw_isolation_and_goal_loop_bounds_process_boot_and_cas() {
    // 1. /btw isolation
    let btw = BtwEngine::new();
    assert_eq!(
        BtwEngine::parse_slash_command("/btw What is DPoP?").as_deref(),
        Some("What is DPoP?")
    );
    let main_transcript = vec![BtwContextMessage {
        role: "user".into(),
        content: "Main session prompt".into(),
    }];
    let resp = btw
        .answer_side_question(
            BtwRequest {
                session_id: "sess_1".into(),
                question: "What does RFC 9449 specify?".into(),
                context_snapshot: main_transcript.clone(),
            },
            None,
        )
        .expect("btw succeeds");
    assert!(resp.isolated && !resp.main_transcript_mutated);
    assert!(resp.answer.contains("DPoP"));
    assert_eq!(main_transcript.len(), 1);

    // 2. /goal lifecycle + processBoot crash-pause guard + CAS revision fencing + MAX_STALLS=3 + MAX_ROUNDS=50
    assert_eq!(MAX_ROUNDS, 50);
    assert_eq!(MAX_STALLS, 3);

    let boot_a = GoalLoopManager::with_process_boot("boot-uuid-A");
    let armed = boot_a
        .execute(
            "sess_goal",
            GoalCommand::Start {
                objective: "Keep clippy clean".into(),
            },
        )
        .unwrap();
    assert_eq!(armed.status, GoalStatus::Running);
    assert_eq!(armed.process_boot, "boot-uuid-A");

    // Simulate server crash/restart with a new processBoot UUID: must boot PAUSED, never auto-resume.
    let boot_b = GoalLoopManager::with_process_boot("boot-uuid-B");
    let hydrated = boot_b.hydrate_persisted_state(armed);
    assert_eq!(hydrated.status, GoalStatus::Paused);
    assert!(hydrated
        .pause_reason
        .as_deref()
        .unwrap_or("")
        .contains("processBoot"));

    // Explicit resume re-stamps current boot UUID.
    let resumed = boot_b.execute("sess_goal", GoalCommand::Resume).unwrap();
    assert_eq!(resumed.status, GoalStatus::Running);
    assert_eq!(resumed.process_boot, "boot-uuid-B");

    // Stale judge CAS rejection.
    let stale_rev = resumed.revision.saturating_sub(1);
    let cas_err = boot_b.apply_judge_verdict_cas(
        "sess_goal",
        stale_rev,
        GoalJudgeVerdict {
            achieved: false,
            made_progress: true,
            summary: "stale judge".into(),
            next_instruction: None,
        },
    );
    assert!(matches!(cas_err, Err(GoalError::RevisionConflict { .. })));

    // 3 consecutive stalls pause cleanly (MAX_STALLS = 3).
    let mut cur = resumed;
    for _ in 0..MAX_STALLS {
        cur = boot_b
            .apply_judge_verdict_cas(
                "sess_goal",
                cur.revision,
                GoalJudgeVerdict {
                    achieved: false,
                    made_progress: false,
                    summary: "no diff".into(),
                    next_instruction: None,
                },
            )
            .unwrap();
    }
    assert_eq!(cur.status, GoalStatus::Paused);
    assert_eq!(cur.stalls, MAX_STALLS);

    // Reaching MAX_ROUNDS = 50 stops cleanly.
    let loop_50 = GoalLoopManager::with_process_boot("boot-50");
    let mut st = loop_50
        .execute(
            "sess_50",
            GoalCommand::Start {
                objective: "Run 50 rounds".into(),
            },
        )
        .unwrap();
    for round_idx in 1..=MAX_ROUNDS {
        st = loop_50
            .apply_judge_verdict_cas(
                "sess_50",
                st.revision,
                GoalJudgeVerdict {
                    achieved: false,
                    made_progress: true,
                    summary: format!("progress {round_idx}"),
                    next_instruction: None,
                },
            )
            .unwrap();
    }
    assert_eq!(st.round, MAX_ROUNDS);
    assert_eq!(st.status, GoalStatus::Stopped);
}

#[test]
fn ocf26_managed_git_worktrees_create_list_search_dirty_409_and_force_delete() {
    let tmp = TempDir::new().expect("wt test dir");
    let repo_dir = tmp.path().join("main_repo");
    let wt_root = tmp.path().join("managed_worktrees");
    fs::create_dir_all(&repo_dir).unwrap();
    fs::write(repo_dir.join("lib.rs"), "pub const MAIN: u32 = 1;\n").unwrap();

    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Test User"][..],
        &["config", "user.email", "test@example.local"][..],
        &["add", "-A"][..],
        &["commit", "-q", "-m", "initial"][..],
    ] {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    }

    let mgr = WorktreeManager::new(&wt_root);
    let rec = mgr
        .create_worktree("user_1", &repo_dir, Some("feat/oc-worktree"), None)
        .expect("create worktree");
    assert!(rec.path.is_dir() && rec.path != repo_dir);

    let listed = mgr.list_worktrees("user_1", Some(&repo_dir), Some("oc-worktree"));
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, rec.id);

    let branches = mgr.search_branches(&repo_dir, Some("oc-work")).unwrap();
    assert!(branches.iter().any(|b| b == "feat/oc-worktree"));

    // Dirty the worktree -> non-forced delete refuses with DirtyWorktree.
    fs::write(rec.path.join("lib.rs"), "pub const MAIN: u32 = 999;\n").unwrap();
    let dirty_err = mgr.delete_worktree("user_1", &rec.id, false);
    assert!(matches!(dirty_err, Err(WorktreeError::DirtyWorktree { .. })));
    assert!(rec.path.is_dir());

    // Forced delete removes worktree cleanly without touching main checkout.
    mgr.delete_worktree("user_1", &rec.id, true)
        .expect("forced delete");
    assert!(!rec.path.exists());
    assert!(fs::read_to_string(repo_dir.join("lib.rs"))
        .unwrap()
        .contains("MAIN: u32 = 1"));
}

// ============================================================================
// OC-F27: Reverse Desktop MCP Tool Bridge & #![forbid(unsafe_code)] BrowserPolicy
// ============================================================================

#[test]
fn ocf27_browser_policy_confinement_and_reverse_mcp_bridge() {
    let tmp = TempDir::new().expect("bp tmp");
    let ws = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    let home = tmp.path().join("home_alice");
    fs::create_dir_all(ws.join("docs")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(ws.join("docs/index.html"), "<h1>ok</h1>").unwrap();
    fs::write(outside.join("secret.txt"), "top-secret").unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), ws.join("escape.txt")).unwrap();

    let policy = BrowserPolicy::new(&ws, Some(home.clone()));

    // Allowed URLs.
    assert!(matches!(
        policy.check_url("oc-preview://ws/docs/index.html"),
        Ok(AllowedUrl::OcPreview { .. })
    ));
    assert!(matches!(
        policy.check_url("https://docs.rs/gpui/latest"),
        Ok(AllowedUrl::Https(_))
    ));
    assert!(matches!(
        policy.check_url("http://127.0.0.1:4096/preview"),
        Ok(AllowedUrl::LoopbackHttp(_))
    ));

    // Unconditionally rejected raw file:// and UNC.
    for hostile in [
        "file:///etc/passwd",
        "file://localhost/etc/hosts",
        "file:////fileserver/share/secret.txt",
        "FILE:///C:/Windows/System32/drivers/etc/hosts",
    ] {
        assert!(matches!(policy.check_url(hostile), Err(Refusal::Blocked(_))));
    }

    // Credentials, encoded traversal, .. traversal, physical symlink escape, and DOS devices.
    assert_eq!(
        policy.check_url("https://alice:s3cret@example.com/"),
        Err(Refusal::Credentials)
    );
    assert!(matches!(
        policy.check_url("oc-preview://ws/a%2f..%2fetc/passwd"),
        Err(Refusal::Workspace(_))
    ));
    assert!(matches!(
        policy.check_url("oc-preview://ws/index.html%00.png"),
        Err(Refusal::Workspace(_))
    ));
    assert!(matches!(
        policy.check_url("oc-preview://ws/docs/../../outside/secret.txt"),
        Err(Refusal::Workspace(_))
    ));
    assert!(matches!(
        policy.check_url("oc-preview://ws/escape.txt"),
        Err(Refusal::Workspace(_))
    ));
    for dos in [
        "oc-preview://ws/CON",
        "oc-preview://ws/sub/PRN.txt",
        "oc-preview://ws/AUX.html",
        "oc-preview://ws/NUL",
        "oc-preview://ws/COM1.log",
        "oc-preview://ws/COM\u{00b9}.txt",
        "oc-preview://ws/LPT\u{00b3}.md",
    ] {
        assert!(
            matches!(policy.check_url(dos), Err(Refusal::Blocked(_))),
            "expected DOS refusal for {dos}"
        );
    }

    // $HOME and broad / workspace roots refused.
    let home_policy = BrowserPolicy::new(&home, Some(home.clone()));
    assert_eq!(
        home_policy.check_url("oc-preview://ws/index.html"),
        Err(Refusal::HomeWorkspace)
    );
    let root_policy = BrowserPolicy::new("/", Some(home.clone()));
    assert_eq!(
        root_policy.check_url("oc-preview://ws/index.html"),
        Err(Refusal::BroadWorkspace)
    );

    // CDP allow-list & parameter guards.
    assert!(is_cdp_method_allowed("Page.captureScreenshot"));
    assert!(!is_cdp_method_allowed("Browser.close"));
    assert!(policy
        .validate_cdp_command("DOM.getDocument", &json!({ "pierce": true }))
        .is_err());
    assert!(policy
        .validate_cdp_command("Runtime.evaluate", &json!({ "expression": "1+1" }))
        .is_ok());

    // Download filename sanitization.
    assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_download_filename("CON.txt"), "_CON.txt");
    assert_eq!(sanitize_download_filename("..."), "download");

    // Reverse Desktop MCP bridge requires BrowserGrant::Held for all browser_* tools.
    let bridge = ReverseMcpBridge::new(&ws, Some(home));
    let tool_names: Vec<String> = bridge.tool_specs().into_iter().map(|s| s.name).collect();
    for required in ["open_file", "open_diff", "open_terminal", "browser_open"] {
        assert!(tool_names.iter().any(|t| t == required));
    }

    // Non-browser desktop tools work without BrowserGrant.
    let opened = bridge
        .invoke(McpCall {
            call_id: "c1".into(),
            tool: "open_file".into(),
            arguments: json!({ "path": "docs/index.html", "line": 1 }),
        })
        .expect("open_file allowed");
    assert!(matches!(opened.action, DesktopBridgeAction::OpenFile { .. }));

    // browser_* tool refused without BrowserGrant::Held.
    let no_grant = bridge.invoke(McpCall {
        call_id: "c2".into(),
        tool: "browser_open".into(),
        arguments: json!({ "url": "https://docs.rs/gpui" }),
    });
    assert!(matches!(
        no_grant,
        Err(McpBridgeError::PolicyRefusal(Refusal::GrantRequired))
    ));

    // After acquiring BrowserGrant::Held, allowed URLs succeed and hostile URLs stay refused.
    let grant = bridge.grant_browser_access("sess_bp");
    assert!(matches!(grant, BrowserGrant::Held { .. }));
    let nav_ok = bridge
        .invoke(McpCall {
            call_id: "c3".into(),
            tool: "browser_open".into(),
            arguments: json!({ "url": "oc-preview://ws/docs/index.html" }),
        })
        .expect("browser_open allowed with grant");
    assert!(matches!(nav_ok.action, DesktopBridgeAction::BrowserOpen { .. }));

    let nav_hostile = bridge.invoke(McpCall {
        call_id: "c4".into(),
        tool: "browser_open".into(),
        arguments: json!({ "url": "file:///etc/passwd" }),
    });
    assert!(matches!(
        nav_hostile,
        Err(McpBridgeError::PolicyRefusal(Refusal::Blocked(_)))
    ));
}
