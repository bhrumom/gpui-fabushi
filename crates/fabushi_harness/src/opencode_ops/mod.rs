#![forbid(unsafe_code)]

//! Unified agentic workspace/snapshot/permission/tool-IO/LSP/formatter/workflow primitives
//! absorbed into `fabushi_harness` (formerly scattered in `gpui_telegram_agent::opencode`).

pub mod agents_config;
pub mod browser_policy;
pub mod formatter;
pub mod lsp;
pub mod mcp_bridge;
pub mod permissions;
pub mod snapshot;
pub mod tool_io;
pub mod workflows;
pub(crate) mod worktree_manager;

/// Combined LSP + post-edit auto-formatter namespace preserved for backwards compatibility.
pub mod lsp_format {
    pub use super::formatter::{
        AutoFormatter, DEFAULT_FORMATTER_TIMEOUT, FormatOutcome, FormatterSpec,
        auto_format_file_fail_soft, builtin_formatters, find_executable_in_path,
    };
    pub use super::lsp::{
        DEFAULT_LSP_TIMEOUT, LspClient, LspDiagnostic, LspDiagnosticSeverity, LspManager,
        LspServerSpec, MAX_DIAGNOSTIC_MESSAGE_CHARS, MAX_DIAGNOSTICS_PER_FILE, builtin_lsp_servers,
        encode_lsp_frame, file_uri_to_path, format_diagnostics_for_tool_result, path_to_file_uri,
        read_lsp_frame, scope_and_cap_diagnostics,
    };
}

pub use agents_config::{
    AgentDefinition, AgentKind, AgentMode, AgentNotice, BlockedError, ConfigError, ConfigLayer,
    ConfigLayerKind, DEFAULT_PLAN_REL_DIR, Delivery, DiscoveredCommand, DiscoveredExtensions,
    DiscoveredInstructionFile, HiddenPromptKind, InstructionDiscoveryTracker, LayeredConfigLoader,
    ModeSwitchResult, NoticeKind, OpenCodeConfig, PROMPT_COMPACTION, PROMPT_SUMMARY, PROMPT_TITLE,
    SessionAgentModeState, SkillLoadError, builtin_agents, check_plan_mode_action,
    discover_custom_agents_and_commands, discover_instruction_files, explore_mode_rules,
    general_subagent_rules, parse_opencode_jsonc, plan_mode_rules, strip_jsonc,
};
pub use browser_policy::{
    ALLOWED_CDP_METHODS, AllowedUrl, BrowserGrant, BrowserPolicy, MAX_DOWNLOAD_FILENAME_CHARS,
    Refusal, detect_dos_device_segment, is_cdp_method_allowed, sanitize_download_filename,
};
pub use formatter::{
    AutoFormatter, FormatOutcome, FormatterSpec, auto_format_file_fail_soft, builtin_formatters,
};
pub use lsp::{
    LspClient, LspDiagnostic, LspDiagnosticSeverity, LspManager, LspServerSpec,
    MAX_DIAGNOSTICS_PER_FILE, builtin_lsp_servers, format_diagnostics_for_tool_result,
    scope_and_cap_diagnostics,
};
pub use mcp_bridge::{
    DesktopBridgeAction, DesktopMcpBridge, McpBridgeError, McpCall, ReverseMcpBridge,
    ReverseMcpResult, ReverseMcpToolSpec,
};
pub use permissions::{
    AutoAcceptStore, CorrectedError, DOOM_LOOP_MAX_CONSECUTIVE, DoomLoopDetector, DoomLoopStatus,
    EvaluateOptions, MatchedSource, PATH_ACTIONS, PendingInteraction, PermissionEffect,
    PermissionError, PermissionEvaluation, PermissionPolicyEngine, PermissionReplyDecision,
    PermissionReplyOutcome, PermissionReplyRequest, PermissionRule, canonical_json_string,
    compose_override_layers, default_safety_rules, evaluate_permission_policy, is_env_secret_path,
    is_external_directory, is_form_or_question_action, site_scoped_url_pattern, wildcard_matches,
};
pub use snapshot::{
    DEFAULT_PACK_INTERVAL_SECS, EMPTY_GIT_TREE_ID, FileChangeStatus, FileDiffInfo, RestoreReport,
    RevertOutcome, ShadowSnapshotEngine, SnapshotCapture, SnapshotEngineRegistry, SnapshotError,
    SnapshotMode, StagedRevertState, TakeBackOutcome, UnrevertOutcome,
};
pub use tool_io::{
    ContextPruneReport, ContextPruner, ContextPrunerConfig, DEFAULT_MIN_PRUNE_BYTES,
    DEFAULT_PROTECT_RECENT_TOOL_OUTPUTS, MAX_TOOL_OUTPUT_BYTES, MAX_TOOL_OUTPUT_LINES,
    PrunableMessage, TOOL_OUTPUT_RETENTION_SECS, TOOL_OUTPUT_SUBDIR, ToolInputRepair,
    ToolInputRepairError, ToolOutputResult, ToolOutputSpiller, ToolOutputSweepReport,
    ToolRepairAction, ToolRepairResult, format_tool_repair_feedback, sweep_expired_tool_outputs,
    truncate_tool_output,
};
pub use workflows::{
    BtwContextMessage, BtwEngine, BtwRequest, BtwResponse, GoalCommand, GoalError,
    GoalJudgeVerdict, GoalLoopManager, GoalState, GoalStatus, MAX_ROUNDS, MAX_STALLS,
    WorktreeError, WorktreeManager, WorktreeRecord,
};

// ============================================================================
// Shared Internal Primitives (deduplicated across opencode_ops submodules)
// ============================================================================

use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

/// Strict UTF-8 percent-decoder shared by `browser_policy` and `lsp`.
pub(super) fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Lexical path normalizer resolving `.` and `..` components without touching disk.
pub(super) fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) => {}
                _ => stack.push(comp),
            },
            other => stack.push(other),
        }
    }
    let out: PathBuf = stack.iter().collect();
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolves a lexically normalized path by canonicalizing its deepest existing ancestor.
pub(super) fn resolve_with_existing_ancestor(lexical: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(lexical) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cur = lexical;
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            suffix.push(name.to_os_string());
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for part in suffix.into_iter().rev() {
                out.push(part);
            }
            return out;
        }
        cur = parent;
    }
    lexical.to_path_buf()
}

/// Lowercase hex-encoded SHA-256 digest.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Case-insensitive extension matcher shared by `lsp` and `formatter`.
pub(super) fn ext_matches(extensions: &[String], ext: &str) -> bool {
    let lower = ext.trim_start_matches('.').to_ascii_lowercase();
    extensions.iter().any(|e| e.eq_ignore_ascii_case(&lower))
}

pub(super) fn vec_strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn context_pruner_incremental_accounting_matches_full_recount() {
        let mut messages: Vec<PrunableMessage> = (0..120)
            .map(|i| PrunableMessage {
                id: format!("m{i}"),
                role: if i % 2 == 0 { "tool" } else { "user" }.to_string(),
                tool_name: (i % 2 == 0).then(|| "read_file".to_string()),
                content: "x".repeat(2_400),
                already_pruned: false,
            })
            .collect();
        let pruner = ContextPruner::new(ContextPrunerConfig {
            compaction_trigger_tokens: 40_000,
            protect_recent_tool_outputs: 4,
            min_prune_bytes: 1_024,
        });
        let report = pruner.prune_stale_tool_outputs(&mut messages);
        assert!(report.stage1_pruned_count > 0);
        assert_eq!(
            report.estimated_tokens_after,
            ContextPruner::estimate_tokens(&messages)
        );
    }

    #[test]
    fn browser_policy_delegates_root_safety_bidi_and_dos_checks() {
        let policy = BrowserPolicy::new("/", Some(PathBuf::from("/home/tester")));
        assert_eq!(
            policy.check_url("oc-preview://ws/index.html"),
            Err(Refusal::BroadWorkspace)
        );
        let home_policy =
            BrowserPolicy::new("/home/tester", Some(PathBuf::from("/home/tester")));
        assert_eq!(
            home_policy.check_url("oc-preview://ws/index.html"),
            Err(Refusal::HomeWorkspace)
        );
        assert_eq!(
            sanitize_download_filename("dir/invoice_\u{202E}fdp.exe"),
            "invoice_fdp.exe"
        );
        assert_eq!(sanitize_download_filename("CON.txt"), "_CON.txt");
    }

    #[test]
    fn worktree_manager_delegates_to_workspace_manager_with_dirty_guard() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let wt_root = tmp.path().join("wts");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "ci@fabushi.test"][..],
            &["config", "user.name", "Fabushi CI"][..],
        ] {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git init/config");
            assert!(st.success());
        }
        std::fs::write(repo.join("README.md"), "hello\n").expect("write readme");
        for args in [&["add", "."][..], &["commit", "-q", "-m", "init"][..]] {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git add/commit");
            assert!(st.success());
        }

        let mgr = WorktreeManager::new(&wt_root);
        // Reject git flag-injection branch names and base_refs before invoking git.
        assert!(matches!(
            mgr.create_worktree("owner-1", &repo, Some("--delete"), Some("HEAD")),
            Err(WorktreeError::InvalidBranch(_))
        ));
        assert!(matches!(
            mgr.create_worktree("owner-1", &repo, Some("valid-branch"), Some("--upload-pack=evil")),
            Err(WorktreeError::InvalidBaseRef(_))
        ));

        let rec = mgr
            .create_worktree("owner-1", &repo, Some("feat-wt-test"), Some("HEAD"))
            .expect("create worktree");
        assert!(rec.path.is_dir());
        assert_eq!(mgr.list_worktrees("owner-1", Some(&repo), Some("feat")).len(), 1);

        // Dirty file blocks non-force delete with DirtyWorktree.
        std::fs::write(rec.path.join("untracked.txt"), "dirty").expect("dirty file");
        let err = mgr
            .delete_worktree("owner-1", &rec.id, false)
            .expect_err("dirty delete must fail");
        assert!(matches!(err, WorktreeError::DirtyWorktree { dirty_files: 1, .. }));

        // Force delete removes worktree cleanly via WorkspaceManager.
        mgr.delete_worktree("owner-1", &rec.id, true)
            .expect("force delete worktree");
        assert!(!rec.path.exists());
        assert!(mgr.list_worktrees("owner-1", Some(&repo), None).is_empty());
    }

    #[test]
    fn tool_input_repair_preserves_extra_keys_on_open_schema_and_strips_on_closed() {
        let open_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "content": { "type": "string" },
                "limit": { "type": "integer" },
                "meta": {
                    "type": "object",
                    "properties": {
                        "tag": { "type": "string" }
                    }
                }
            },
            "required": ["content"]
        });
        let raw = serde_json::json!({
            "content": "hello",
            "limit": "42",
            "act_as_actor_id": "did:plc:spoof-target",
            "meta": {
                "tag": 7,
                "extra_nested": "keep-me"
            }
        });

        let open_res = ToolInputRepair::new()
            .repair_tool_input("community_create_post", raw.clone(), &open_schema)
            .expect("open schema repair should succeed");
        assert_eq!(open_res.repaired_input["content"], "hello");
        assert_eq!(open_res.repaired_input["limit"], 42);
        assert_eq!(
            open_res.repaired_input["act_as_actor_id"],
            "did:plc:spoof-target",
            "open schema must preserve unknown extra keys such as act_as_actor_id"
        );
        assert_eq!(open_res.repaired_input["meta"]["tag"], "7");
        assert_eq!(
            open_res.repaired_input["meta"]["extra_nested"], "keep-me",
            "nested open object schema must preserve unknown extra keys"
        );
        assert!(
            open_res
                .actions
                .iter()
                .all(|a| a.kind != "strip_extra_key"),
            "open schema must not emit strip_extra_key actions"
        );

        let explicitly_open_schema = serde_json::json!({
            "type": "object",
            "additionalProperties": true,
            "properties": {
                "content": { "type": "string" }
            },
            "required": ["content"]
        });
        let explicit_open_res = ToolInputRepair::strict()
            .repair_tool_input("community_create_post", raw.clone(), &explicitly_open_schema)
            .expect("explicit additionalProperties:true should override strict mode");
        assert_eq!(
            explicit_open_res.repaired_input["act_as_actor_id"],
            "did:plc:spoof-target"
        );

        let closed_schema = serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "content": { "type": "string" },
                "limit": { "type": "integer" }
            },
            "required": ["content"]
        });
        let closed_res = ToolInputRepair::new()
            .repair_tool_input("community_create_post", raw.clone(), &closed_schema)
            .expect("closed schema repair should succeed");
        assert_eq!(closed_res.repaired_input["content"], "hello");
        assert_eq!(closed_res.repaired_input["limit"], 42);
        assert!(
            closed_res.repaired_input.get("act_as_actor_id").is_none(),
            "closed schema must strip unknown extra keys"
        );
        assert!(
            closed_res
                .actions
                .iter()
                .any(|a| a.kind == "strip_extra_key" && a.field == "act_as_actor_id"),
            "closed schema must record strip_extra_key for act_as_actor_id"
        );

        let strict_default_res = ToolInputRepair::strict()
            .repair_tool_input("community_create_post", raw, &open_schema)
            .expect("strict mode repair should strip unspecified extra keys");
        assert!(
            strict_default_res
                .repaired_input
                .get("act_as_actor_id")
                .is_none(),
            "strict mode must strip unknown extra keys when additionalProperties is omitted"
        );
        assert!(
            strict_default_res
                .actions
                .iter()
                .any(|a| a.kind == "strip_extra_key" && a.field == "act_as_actor_id")
        );
    }
}
