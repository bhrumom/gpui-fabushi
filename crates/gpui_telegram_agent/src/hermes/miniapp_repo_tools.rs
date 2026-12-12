//! Layer-2 Bot MiniApp Repo, Versioning, Diff, Checkpoints, Release Channels,
//! GitHub Sync & Fork/Remix Tools (`gpui_telegram_agent::hermes::miniapp_repo_tools`).
//!
//! Extends the `"miniapp_studio"` progressive tool scene with 7 lifecycle tools:
//! - `miniapp_repo_history`: list cloud revisions and/or local Git checkpoints
//! - `miniapp_repo_diff`: file + permission diff & suggested release notes
//! - `miniapp_repo_checkpoint`: commit upserts/deletes or non-destructively revert
//! - `miniapp_bump_version`: SemVer bump + release notes + clean checkpoint
//! - `miniapp_manage_channels`: promote `beta`/`stable` or instant zero-re-review rollback
//! - `miniapp_fork_app`: fork/remix an `allowRemix: true` Store app with `forkedFrom`
//! - `miniapp_github_sync`: link GitHub repo / `allowRemix`, generate Actions workflow, optional push
//!
//! Security guarantees:
//! - Every tool call sanitizes arguments via `fabushi_harness::security::approval::sanitize_tool_arguments`.
//! - ZERO trust, approval, verdict, score, or signature fields exist in any JSON schema.
//! - Every schema closes `"additionalProperties": false`.
//! - All local directory/file paths are confined to `~/.fabushi/miniapp-studio/` or `ctx.workspace_root`.
//! - GitHub URLs are strictly validated via `validate_github_https_repo_url` (public HTTPS, zero creds/SSRF).

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use base64::Engine as _;
use fabushi_harness::apps::{
    FabushiAppManifestV1, MANIFEST_PATH, MiniAppRevisionTree, SemVer,
    SemVerBumpKind as HarnessSemVerBumpKind, compute_tree_diff, configure_and_push_github_remote,
    create_git_checkpoint, generate_github_publish_workflow, init_miniapp_git_repo,
    is_valid_app_slug, list_git_checkpoints, revert_git_to_checkpoint, unpack_tree_to_workspace,
    validate_github_https_repo_url, validate_manifest,
};
use fabushi_harness::security::approval::sanitize_tool_arguments;
use gpui_telegram_proto::miniapp_repo_contracts::{
    MiniAppBumpVersionRequest, MiniAppChannelUpdateRequest, MiniAppCommitRequest,
    MiniAppFileUpsertDto, MiniAppForkRequest, MiniAppGitHubLinkRequest, MiniAppReleaseChannel,
    MiniAppRepoAuthorKind, MiniAppRevertRequest, SemVerBumpKind as ProtoSemVerBumpKind,
};
use serde_json::{Value, json};

use crate::mcp::ToolRiskLevel;

use super::miniapp_studio_tools::{
    get_non_empty_str, parse_string_array, read_bounded_fapp_bytes, require_bridge,
    resolve_confined_studio_or_workspace_path, resolve_studio_root, tree_from_proto_response,
};
use super::toolsets::{HermesToolContext, HermesToolResult, HermesToolSpec, ToolsetId};

/// All 7 progressive MiniApp Repo, Versioning, Channel, GitHub Sync & Fork tool names.
pub const MINIAPP_REPO_TOOL_NAMES: &[&str] = &[
    "miniapp_repo_history",
    "miniapp_repo_diff",
    "miniapp_repo_checkpoint",
    "miniapp_bump_version",
    "miniapp_manage_channels",
    "miniapp_fork_app",
    "miniapp_github_sync",
];

/// Returns `true` if `name` is one of the 7 built-in MiniApp Repo & Lifecycle tools.
pub fn is_miniapp_repo_tool(name: &str) -> bool {
    MINIAPP_REPO_TOOL_NAMES.contains(&name)
}

/// Returns the 7 `HermesToolSpec` definitions for MiniApp Repo & Lifecycle operations.
///
/// Registered under `ToolsetId::Core` and promoted progressively via the `"miniapp_studio"` scene.
pub fn miniapp_repo_tool_specs() -> Vec<HermesToolSpec> {
    vec![
        HermesToolSpec::new(
            "miniapp_repo_history",
            ToolsetId::Core,
            "List cloud repository revision history and/or local Git checkpoints for a MiniApp by app_id and/or local project_dir.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Optional canonical reverse-DNS MiniApp app_id for fetching cloud repository revisions."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Optional local MiniApp project directory (inside ~/.fabushi/miniapp-studio/ or workspace root) for listing local Git checkpoints."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "description": "Maximum number of revisions/checkpoints to return (default: 20)."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "miniapp_repo_diff",
            ToolsetId::Core,
            "Compute file-level unified diffs, Permission Diff Gate changes (added capabilities/hosts), and auto-drafted release notes between two cloud revisions or between a local project_dir and a prior cloud revision or .fapp baseline.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Canonical MiniApp app_id for cloud revision diff or cloud baseline tree lookup."
                    },
                    "from_rev_id": {
                        "type": "string",
                        "description": "Optional starting/baseline revision ID (defaults to previous/head revision)."
                    },
                    "to_rev_id": {
                        "type": "string",
                        "description": "Optional target cloud revision ID when diffing two cloud revisions (defaults to HEAD)."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Optional local MiniApp project directory to diff against cloud revision or baseline_fapp_path."
                    },
                    "baseline_fapp_path": {
                        "type": "string",
                        "description": "Optional local baseline .fapp archive or previous project directory to compare project_dir against offline."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::ReadOnly,
            true,
        ),
        HermesToolSpec::new(
            "miniapp_repo_checkpoint",
            ToolsetId::Core,
            "Create a MiniApp checkpoint commit (cloud file upserts/deletes and/or local Git checkpoint) or non-destructively revert to an earlier cloud revision / local Git checkpoint.",
            json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["commit", "revert"],
                        "description": "Checkpoint operation: 'commit' creates a new revision/checkpoint; 'revert' non-destructively restores an earlier target_rev_id."
                    },
                    "app_id": {
                        "type": "string",
                        "description": "Optional canonical MiniApp app_id for cloud repository commit or revert."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Optional local MiniApp project directory for local Git checkpoint commit/revert (or syncing workspace files to cloud on commit)."
                    },
                    "message": {
                        "type": "string",
                        "description": "Commit or revert message (required for action='commit')."
                    },
                    "expected_parent_rev_id": {
                        "type": "string",
                        "description": "Optional optimistic concurrency guard matching the expected cloud head_rev_id."
                    },
                    "branch": {
                        "type": "string",
                        "description": "Optional cloud branch name for commit (defaults to 'main')."
                    },
                    "upserts": {
                        "type": "array",
                        "description": "Optional list of files to create or update in the cloud repository on commit.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": {
                                    "type": "string",
                                    "description": "POSIX relative file path (e.g. 'ui/web/index.html', 'manifest.json')."
                                },
                                "text_content": {
                                    "type": "string",
                                    "description": "UTF-8 file content for text files."
                                },
                                "base64_content": {
                                    "type": "string",
                                    "description": "Base64-encoded file bytes for binary assets."
                                }
                            },
                            "required": ["path"],
                            "additionalProperties": false
                        }
                    },
                    "deletes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional relative POSIX file paths to remove from the cloud repository on commit."
                    },
                    "target_rev_id": {
                        "type": "string",
                        "description": "Required when action='revert': target cloud rev_id or local Git commit hash/ref to restore non-destructively."
                    }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_bump_version",
            ToolsetId::Core,
            "Increment a MiniApp's SemVer (patch, minor, major, or explicit strictly-higher version), populate auto-drafted or custom release_notes in manifest.json, and record a clean cloud revision and/or local Git checkpoint.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Optional canonical MiniApp app_id for cloud repository version bump."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Optional local MiniApp project directory for updating manifest.json and creating a local Git checkpoint."
                    },
                    "bump": {
                        "type": "string",
                        "enum": ["patch", "minor", "major"],
                        "description": "SemVer bump granularity (default: 'patch', ignored when explicit_version is supplied)."
                    },
                    "explicit_version": {
                        "type": "string",
                        "description": "Optional explicit target SemVer string (must be strictly greater than current version, e.g. '1.2.0')."
                    },
                    "release_notes": {
                        "type": "string",
                        "description": "Optional custom release notes (auto-drafted when omitted)."
                    },
                    "expected_parent_rev_id": {
                        "type": "string",
                        "description": "Optional optimistic concurrency guard for cloud repository bump."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_manage_channels",
            ToolsetId::Core,
            "Promote an already-verified published MiniApp version to the 'stable' or 'beta' release channel, or perform an instant zero-re-review rollback of 'stable' to a previously published version.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Canonical reverse-DNS MiniApp app_id."
                    },
                    "channel": {
                        "type": "string",
                        "enum": ["stable", "beta"],
                        "description": "Release channel pointer to update ('stable' or 'beta')."
                    },
                    "version": {
                        "type": "string",
                        "description": "Already-published SemVer version string (e.g. '1.0.0' for instant rollback or '1.2.0' to promote beta to stable)."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional human-readable audit reason for the channel switch or rollback."
                    }
                },
                "required": ["app_id", "channel", "version"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_fork_app",
            ToolsetId::Core,
            "Fork/remix a published Official Store MiniApp (with allowRemix=true or owned by the caller) into a new user-owned app_id with forkedFrom attribution, optionally pulling it into the local MiniApp Studio workspace.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Canonical app_id of the source Store MiniApp to fork/remix."
                    },
                    "new_slug": {
                        "type": "string",
                        "description": "Lowercase URL-safe slug for the newly forked MiniApp (matching ^[a-z0-9][a-z0-9-]{0,63}$)."
                    },
                    "new_name": {
                        "type": "string",
                        "description": "Optional display name for the forked MiniApp."
                    },
                    "description": {
                        "type": "string",
                        "description": "Optional description override for the forked MiniApp."
                    },
                    "pull_to_local": {
                        "type": "boolean",
                        "description": "When true, also unpacks the forked cloud revision into ~/.fabushi/miniapp-studio/<new_slug>/ for immediate local editing."
                    }
                },
                "required": ["app_id", "new_slug"],
                "additionalProperties": false
            }),
            ToolRiskLevel::Low,
            false,
        ),
        HermesToolSpec::new(
            "miniapp_github_sync",
            ToolsetId::Core,
            "Link a public GitHub HTTPS repository URL and/or allow_remix flag on a MiniApp repo, optionally generate .github/workflows/fabushi-publish.yml for CI auto-publishing, and optionally push a local MiniApp project directory to GitHub.",
            json!({
                "type": "object",
                "properties": {
                    "app_id": {
                        "type": "string",
                        "description": "Optional canonical MiniApp app_id to update cloud repository_url and allow_remix metadata."
                    },
                    "repository_url": {
                        "type": "string",
                        "description": "Optional public GitHub HTTPS repository URL (https://github.com/<owner>/<repo>)."
                    },
                    "allow_remix": {
                        "type": "boolean",
                        "description": "Optional toggle allowing other Fabushi users to fork/remix this published MiniApp."
                    },
                    "project_dir": {
                        "type": "string",
                        "description": "Optional local MiniApp project directory for writing .github/workflows/fabushi-publish.yml and/or pushing to GitHub."
                    },
                    "generate_workflow": {
                        "type": "boolean",
                        "description": "When true, generates .github/workflows/fabushi-publish.yml (written to project_dir if supplied and returned in output)."
                    },
                    "push": {
                        "type": "boolean",
                        "description": "When true, configures the GitHub 'origin' remote and pushes project_dir via git."
                    },
                    "push_tags": {
                        "type": "boolean",
                        "description": "When true alongside push=true, also pushes v* release tags to GitHub."
                    }
                },
                "additionalProperties": false
            }),
            ToolRiskLevel::Medium,
            false,
        ),
    ]
}

/// Executes one of the 7 MiniApp Repo & Lifecycle tools with defense-in-depth argument sanitization.
pub async fn execute_miniapp_repo_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    let sanitized = sanitize_tool_arguments(&args);
    let clean_args = sanitized.value;

    match name {
        "miniapp_repo_history" => tool_repo_history(clean_args, ctx).await,
        "miniapp_repo_diff" => tool_repo_diff(clean_args, ctx).await,
        "miniapp_repo_checkpoint" => tool_repo_checkpoint(clean_args, ctx).await,
        "miniapp_bump_version" => tool_bump_version(clean_args, ctx).await,
        "miniapp_manage_channels" => tool_manage_channels(clean_args, ctx).await,
        "miniapp_fork_app" => tool_fork_app(clean_args, ctx).await,
        "miniapp_github_sync" => tool_github_sync(clean_args, ctx).await,
        _ => HermesToolResult::err(name, format!("Unknown MiniApp Repo tool '{name}'")),
    }
}

// ---------------------------------------------------------------------------
// Tool 1: miniapp_repo_history
// ---------------------------------------------------------------------------

async fn tool_repo_history(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let app_id = get_non_empty_str(&args, "app_id");
    let raw_dir = get_non_empty_str(&args, "project_dir");
    if app_id.is_none() && raw_dir.is_none() {
        return HermesToolResult::err(
            "miniapp_repo_history",
            "Missing required parameter: provide 'app_id' (cloud repo) and/or 'project_dir' (local Git workspace)",
        );
    }

    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, 100))
        .unwrap_or(20);

    let mut local_dir_out: Option<String> = None;
    let mut local_checkpoints = Vec::new();
    let mut local_manifest_app_id: Option<String> = None;

    if let Some(dir_raw) = raw_dir {
        let verified_dir = match resolve_confined_studio_or_workspace_path(dir_raw, ctx) {
            Ok(p) => p,
            Err(err) => return HermesToolResult::err("miniapp_repo_history", err),
        };
        if !verified_dir.is_dir() {
            return HermesToolResult::err(
                "miniapp_repo_history",
                format!(
                    "MiniApp project directory '{}' does not exist or is not a directory",
                    verified_dir.display()
                ),
            );
        }
        if let Some((mid, _)) = read_local_manifest_identity(&verified_dir) {
            local_manifest_app_id = Some(mid);
        }
        match list_git_checkpoints(&verified_dir, limit) {
            Ok(entries) => {
                local_checkpoints = entries;
                local_dir_out = Some(verified_dir.to_string_lossy().to_string());
            }
            Err(err) => {
                return HermesToolResult::err(
                    "miniapp_repo_history",
                    format!("Failed listing local Git checkpoints: {err}"),
                );
            }
        }
    }

    let mut head_rev_id: Option<String> = None;
    let mut repo_info_val: Option<Value> = None;
    let mut cloud_revisions = Vec::new();
    let mut cloud_error: Option<String> = None;

    if let Some(target_app_id) = app_id {
        match require_bridge("miniapp_repo_history", ctx) {
            Ok(bridge) => {
                if let Ok(info) = bridge.get_repo_info(target_app_id).await {
                    repo_info_val = serde_json::to_value(&info).ok();
                }
                match bridge.list_repo_revisions(target_app_id).await {
                    Ok(mut resp) => {
                        head_rev_id = resp.head_rev_id;
                        if resp.revisions.len() > limit {
                            resp.revisions.truncate(limit);
                        }
                        cloud_revisions = resp.revisions;
                    }
                    Err(err) => {
                        if local_dir_out.is_none() {
                            return HermesToolResult::err("miniapp_repo_history", err);
                        }
                        cloud_error = Some(err);
                    }
                }
            }
            Err(err_res) => {
                if local_dir_out.is_none() {
                    return err_res;
                }
                cloud_error = Some(err_res.output);
            }
        }
    }

    let effective_app_id = app_id
        .map(ToOwned::to_owned)
        .or(local_manifest_app_id);

    let payload = json!({
        "appId": effective_app_id,
        "headRevId": head_rev_id,
        "repoInfo": repo_info_val,
        "cloudRevisions": cloud_revisions,
        "projectDir": local_dir_out,
        "localCheckpoints": local_checkpoints,
        "cloudError": cloud_error,
    });

    let summary = format!(
        "Loaded MiniApp history (cloud_revisions={}, head_rev={:?}, local_checkpoints={}{}).",
        cloud_revisions.len(),
        head_rev_id,
        local_checkpoints.len(),
        cloud_error
            .as_deref()
            .map(|e| format!(", cloud_note={e}"))
            .unwrap_or_default()
    );
    HermesToolResult::ok("miniapp_repo_history", summary, Some(payload))
}

// ---------------------------------------------------------------------------
// Tool 2: miniapp_repo_diff
// ---------------------------------------------------------------------------

async fn tool_repo_diff(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let app_id = get_non_empty_str(&args, "app_id");
    let from_rev_id = get_non_empty_str(&args, "from_rev_id");
    let to_rev_id = get_non_empty_str(&args, "to_rev_id");
    let raw_dir = get_non_empty_str(&args, "project_dir");
    let raw_baseline = get_non_empty_str(&args, "baseline_fapp_path");

    // Mode A: Local directory compared against offline baseline (.fapp/dir) or cloud revision tree.
    if let Some(dir_raw) = raw_dir {
        let verified_dir = match resolve_confined_studio_or_workspace_path(dir_raw, ctx) {
            Ok(p) => p,
            Err(err) => return HermesToolResult::err("miniapp_repo_diff", err),
        };
        if !verified_dir.is_dir() {
            return HermesToolResult::err(
                "miniapp_repo_diff",
                format!(
                    "MiniApp project directory '{}' does not exist or is not a directory",
                    verified_dir.display()
                ),
            );
        }
        let new_tree = match MiniAppRevisionTree::from_directory(&verified_dir) {
            Ok(t) => t,
            Err(err) => {
                return HermesToolResult::err(
                    "miniapp_repo_diff",
                    format!("Failed reading local project tree: {err}"),
                );
            }
        };

        let (old_tree, resolved_from_ref, resolved_app_id) = if let Some(base_raw) = raw_baseline {
            let verified_base = match resolve_confined_studio_or_workspace_path(base_raw, ctx) {
                Ok(p) => p,
                Err(err) => return HermesToolResult::err("miniapp_repo_diff", err),
            };
            let tree = if verified_base.is_dir() {
                MiniAppRevisionTree::from_directory(&verified_base).map_err(|e| e.to_string())
            } else if verified_base.is_file() {
                read_bounded_fapp_bytes(&verified_base)
                    .and_then(|bytes| MiniAppRevisionTree::from_fapp_bytes(&bytes).map_err(|e| e.to_string()))
            } else {
                Err(format!(
                    "Baseline path '{}' does not exist as a directory or .fapp file",
                    verified_base.display()
                ))
            };
            match tree {
                Ok(t) => {
                    let mid = app_id
                        .map(ToOwned::to_owned)
                        .or_else(|| new_tree.manifest().ok().map(|m| m.id));
                    (t, Some(verified_base.to_string_lossy().to_string()), mid)
                }
                Err(err) => return HermesToolResult::err("miniapp_repo_diff", err),
            }
        } else {
            let inferred_app_id = app_id
                .map(ToOwned::to_owned)
                .or_else(|| new_tree.manifest().ok().map(|m| m.id));
            let Some(target_app_id) = inferred_app_id else {
                return HermesToolResult::err(
                    "miniapp_repo_diff",
                    "Provide 'app_id' (or valid manifest.json) or 'baseline_fapp_path' to diff a local project_dir",
                );
            };
            let bridge = match require_bridge("miniapp_repo_diff", ctx) {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            let cloud_tree_resp = match bridge.get_repo_tree(&target_app_id, from_rev_id).await {
                Ok(r) => r,
                Err(err) => return HermesToolResult::err("miniapp_repo_diff", err),
            };
            let rev_label = cloud_tree_resp.rev_id.clone();
            let old_tree = match tree_from_proto_response(&cloud_tree_resp) {
                Ok(t) => t,
                Err(err) => return HermesToolResult::err("miniapp_repo_diff", err),
            };
            (old_tree, Some(rev_label), Some(target_app_id))
        };

        let report = compute_tree_diff(&old_tree, &new_tree);
        let added_capabilities: Vec<String> = report
            .permission_diff
            .as_ref()
            .map(|p| {
                p.added_required
                    .iter()
                    .chain(p.added_optional.iter())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let removed_capabilities: Vec<String> = report
            .permission_diff
            .as_ref()
            .map(|p| p.removed_capabilities.clone())
            .unwrap_or_default();
        let added_hosts: Vec<String> = report
            .permission_diff
            .as_ref()
            .map(|p| p.added_hosts.clone())
            .unwrap_or_default();
        let requires_permission_approval = report
            .permission_diff
            .as_ref()
            .is_some_and(|p| p.requires_user_approval);

        let payload = json!({
            "mode": "localVsBaseline",
            "appId": resolved_app_id,
            "fromRef": resolved_from_ref,
            "projectDir": verified_dir.to_string_lossy(),
            "oldTreeSha256": report.old_tree_sha256,
            "newTreeSha256": report.new_tree_sha256,
            "files": report.files,
            "addedFiles": report.added_files,
            "modifiedFiles": report.modified_files,
            "removedFiles": report.removed_files,
            "totalAdded": report.total_lines_added,
            "totalRemoved": report.total_lines_removed,
            "permissionDiff": report.permission_diff,
            "addedCapabilities": added_capabilities,
            "removedCapabilities": removed_capabilities,
            "addedHosts": added_hosts,
            "requiresPermissionApproval": requires_permission_approval,
            "suggestedReleaseNotes": report.suggested_release_notes,
        });
        let summary = format!(
            "Computed local diff ({} file(s) changed: +{} / -{} lines, permission_approval_required={}). Suggested notes: {}",
            report.files.len(),
            report.total_lines_added,
            report.total_lines_removed,
            requires_permission_approval,
            report.suggested_release_notes
        );
        return HermesToolResult::ok("miniapp_repo_diff", summary, Some(payload));
    }

    // Mode B: Cloud revision-to-revision diff via bridge.
    let Some(target_app_id) = app_id else {
        return HermesToolResult::err(
            "miniapp_repo_diff",
            "Missing required parameter: provide 'app_id' (cloud diff) or 'project_dir' (local diff)",
        );
    };
    let bridge = match require_bridge("miniapp_repo_diff", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    match bridge.get_repo_diff(target_app_id, from_rev_id, to_rev_id).await {
        Ok(diff) => {
            let payload = json!({
                "mode": "cloudRevisions",
                "appId": diff.app_id,
                "fromRevId": diff.from_rev_id,
                "toRevId": diff.to_rev_id,
                "files": diff.files,
                "totalAdded": diff.total_added,
                "totalRemoved": diff.total_removed,
                "addedCapabilities": diff.added_capabilities,
                "removedCapabilities": diff.removed_capabilities,
                "addedHosts": diff.added_hosts,
                "requiresPermissionApproval": diff.requires_permission_approval,
                "suggestedReleaseNotes": diff.suggested_release_notes,
            });
            let summary = format!(
                "Diffed '{}' ({:?} -> {}): {} file(s) changed (+{} / -{} lines, permission_approval_required={}). Suggested notes: {}",
                diff.app_id,
                diff.from_rev_id,
                diff.to_rev_id,
                diff.files.len(),
                diff.total_added,
                diff.total_removed,
                diff.requires_permission_approval,
                diff.suggested_release_notes
            );
            HermesToolResult::ok("miniapp_repo_diff", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_repo_diff", err),
    }
}

// ---------------------------------------------------------------------------
// Tool 3: miniapp_repo_checkpoint
// ---------------------------------------------------------------------------

async fn tool_repo_checkpoint(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(action_raw) = get_non_empty_str(&args, "action") else {
        return HermesToolResult::err(
            "miniapp_repo_checkpoint",
            "Missing required parameter 'action' ('commit' or 'revert')",
        );
    };
    let action = action_raw.to_ascii_lowercase();
    if action != "commit" && action != "revert" {
        return HermesToolResult::err(
            "miniapp_repo_checkpoint",
            format!("Unsupported action '{action_raw}'. Expected 'commit' or 'revert'."),
        );
    }

    let app_id = get_non_empty_str(&args, "app_id");
    let raw_dir = get_non_empty_str(&args, "project_dir");
    if app_id.is_none() && raw_dir.is_none() {
        return HermesToolResult::err(
            "miniapp_repo_checkpoint",
            "Provide 'app_id' (cloud repo) and/or 'project_dir' (local Git workspace)",
        );
    }

    let verified_dir = match raw_dir {
        Some(dir_raw) => match resolve_confined_studio_or_workspace_path(dir_raw, ctx) {
            Ok(p) if p.is_dir() => Some(p),
            Ok(p) => {
                return HermesToolResult::err(
                    "miniapp_repo_checkpoint",
                    format!(
                        "MiniApp project directory '{}' does not exist or is not a directory",
                        p.display()
                    ),
                );
            }
            Err(err) => return HermesToolResult::err("miniapp_repo_checkpoint", err),
        },
        None => None,
    };

    let expected_parent_rev_id =
        get_non_empty_str(&args, "expected_parent_rev_id").map(ToOwned::to_owned);
    let message = get_non_empty_str(&args, "message");

    if action == "commit" {
        let Some(commit_msg) = message else {
            return HermesToolResult::err(
                "miniapp_repo_checkpoint",
                "Missing required parameter 'message' for checkpoint commit",
            );
        };

        let mut local_checkpoint = None;
        if let Some(ref dir) = verified_dir {
            let entry = if dir.join(".git").exists() {
                create_git_checkpoint(dir, commit_msg).map_err(|e| e.to_string())
            } else {
                init_miniapp_git_repo(dir, "")
                    .and_then(|_| list_git_checkpoints(dir, 1).map(|v| v.into_iter().next()))
                    .map_err(|e| e.to_string())
            };
            match entry {
                Ok(cp) => local_checkpoint = cp,
                Err(err) => {
                    return HermesToolResult::err(
                        "miniapp_repo_checkpoint",
                        format!("Failed creating local Git checkpoint: {err}"),
                    );
                }
            }
        }

        let mut cloud_commit = None;
        if let Some(target_app_id) = app_id {
            let bridge = match require_bridge("miniapp_repo_checkpoint", ctx) {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            let mut upserts = match parse_commit_upserts(args.get("upserts")) {
                Ok(u) => u,
                Err(err) => return HermesToolResult::err("miniapp_repo_checkpoint", err),
            };
            let deletes = parse_string_array(args.get("deletes"));
            if upserts.is_empty() && deletes.is_empty() {
                if let Some(ref dir) = verified_dir {
                    match MiniAppRevisionTree::from_directory(dir) {
                        Ok(tree) => upserts = tree_to_file_upserts(&tree),
                        Err(err) => {
                            return HermesToolResult::err(
                                "miniapp_repo_checkpoint",
                                format!("Failed reading project_dir for cloud commit: {err}"),
                            );
                        }
                    }
                } else {
                    return HermesToolResult::err(
                        "miniapp_repo_checkpoint",
                        "Cloud commit requires non-empty 'upserts', 'deletes', or 'project_dir'",
                    );
                }
            }

            let req = MiniAppCommitRequest {
                expected_parent_rev_id,
                branch: get_non_empty_str(&args, "branch").map(ToOwned::to_owned),
                message: commit_msg.to_string(),
                author_kind: MiniAppRepoAuthorKind::Bot,
                upserts,
                deletes,
            };
            match bridge.commit_repo_changes(target_app_id, &req).await {
                Ok(resp) => cloud_commit = Some(resp),
                Err(err) => return HermesToolResult::err("miniapp_repo_checkpoint", err),
            }
        }

        let payload = json!({
            "action": "commit",
            "appId": app_id,
            "projectDir": verified_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
            "cloudCommit": cloud_commit,
            "localCheckpoint": local_checkpoint,
        });
        let summary = format!(
            "Created MiniApp checkpoint commit '{}' (cloud_rev={:?}, local_commit={:?}).",
            commit_msg,
            cloud_commit.as_ref().map(|c| c.revision.rev_id.as_str()),
            local_checkpoint.as_ref().map(|c| c.short_id.as_str())
        );
        return HermesToolResult::ok("miniapp_repo_checkpoint", summary, Some(payload));
    }

    // action == "revert"
    let Some(target_rev_id) = get_non_empty_str(&args, "target_rev_id") else {
        return HermesToolResult::err(
            "miniapp_repo_checkpoint",
            "Missing required parameter 'target_rev_id' for checkpoint revert",
        );
    };

    let mut cloud_revert = None;
    if let Some(target_app_id) = app_id {
        let bridge = match require_bridge("miniapp_repo_checkpoint", ctx) {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        let req = MiniAppRevertRequest {
            target_rev_id: target_rev_id.to_string(),
            expected_parent_rev_id,
            message: message.map(ToOwned::to_owned),
        };
        match bridge.revert_repo_revision(target_app_id, &req).await {
            Ok(resp) => cloud_revert = Some(resp),
            Err(err) => return HermesToolResult::err("miniapp_repo_checkpoint", err),
        }
    }

    let mut local_revert = None;
    let mut local_revert_note: Option<String> = None;
    if let Some(ref dir) = verified_dir {
        match revert_git_to_checkpoint(dir, target_rev_id) {
            Ok(cp) => local_revert = Some(cp),
            Err(err) => {
                if cloud_revert.is_none() {
                    return HermesToolResult::err(
                        "miniapp_repo_checkpoint",
                        format!("Failed reverting local Git checkpoint: {err}"),
                    );
                }
                local_revert_note = Some(format!(
                    "Cloud repo reverted to '{target_rev_id}'; local Git ref unchanged ({err})"
                ));
            }
        }
    }

    let payload = json!({
        "action": "revert",
        "appId": app_id,
        "targetRevId": target_rev_id,
        "projectDir": verified_dir.as_ref().map(|p| p.to_string_lossy().to_string()),
        "cloudRevert": cloud_revert,
        "localCheckpoint": local_revert,
        "localNote": local_revert_note,
    });
    let summary = format!(
        "Non-destructively reverted MiniApp to '{}' (new_cloud_rev={:?}, new_local_commit={:?}).",
        target_rev_id,
        cloud_revert.as_ref().map(|c| c.revision.rev_id.as_str()),
        local_revert.as_ref().map(|c| c.short_id.as_str())
    );
    HermesToolResult::ok("miniapp_repo_checkpoint", summary, Some(payload))
}

// ---------------------------------------------------------------------------
// Tool 4: miniapp_bump_version
// ---------------------------------------------------------------------------

async fn tool_bump_version(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let app_id = get_non_empty_str(&args, "app_id");
    let raw_dir = get_non_empty_str(&args, "project_dir");
    if app_id.is_none() && raw_dir.is_none() {
        return HermesToolResult::err(
            "miniapp_bump_version",
            "Missing required parameter: provide 'app_id' (cloud repo) and/or 'project_dir' (local workspace)",
        );
    }

    let bump_raw = get_non_empty_str(&args, "bump").unwrap_or("patch");
    let Some((proto_bump, harness_bump)) = parse_semver_bump_kind(bump_raw) else {
        return HermesToolResult::err(
            "miniapp_bump_version",
            format!("Unsupported bump '{bump_raw}'. Expected 'patch', 'minor', or 'major'."),
        );
    };

    let explicit_version = get_non_empty_str(&args, "explicit_version").map(ToOwned::to_owned);
    if let Some(ref explicit) = explicit_version {
        if SemVer::parse(explicit).is_none() {
            return HermesToolResult::err(
                "miniapp_bump_version",
                format!("Invalid SemVer explicit_version '{explicit}'"),
            );
        }
    }
    let custom_release_notes = get_non_empty_str(&args, "release_notes").map(ToOwned::to_owned);
    let expected_parent_rev_id =
        get_non_empty_str(&args, "expected_parent_rev_id").map(ToOwned::to_owned);

    let mut local_dir_out: Option<String> = None;
    let mut local_prev_ver: Option<String> = None;
    let mut local_new_ver: Option<String> = None;
    let mut local_notes: Option<String> = None;
    let mut local_checkpoint = None;
    let mut resolved_app_id = app_id.map(ToOwned::to_owned);

    if let Some(dir_raw) = raw_dir {
        let verified_dir = match resolve_confined_studio_or_workspace_path(dir_raw, ctx) {
            Ok(p) => p,
            Err(err) => return HermesToolResult::err("miniapp_bump_version", err),
        };
        if !verified_dir.is_dir() {
            return HermesToolResult::err(
                "miniapp_bump_version",
                format!(
                    "MiniApp project directory '{}' does not exist or is not a directory",
                    verified_dir.display()
                ),
            );
        }
        let mut tree = match MiniAppRevisionTree::from_directory(&verified_dir) {
            Ok(t) => t,
            Err(err) => {
                return HermesToolResult::err(
                    "miniapp_bump_version",
                    format!("Failed reading MiniApp project directory: {err}"),
                );
            }
        };
        if resolved_app_id.is_none() {
            resolved_app_id = tree.manifest().ok().map(|m| m.id);
        }

        // Auto-draft release notes from cloud baseline diff when user did not supply custom notes.
        let mut auto_drafted_notes = custom_release_notes.clone();
        if auto_drafted_notes.is_none() {
            if let (Some(bridge), Some(aid)) = (ctx.miniapp_studio_bridge.as_ref(), resolved_app_id.as_deref()) {
                if let Ok(cloud_tree_resp) = bridge.get_repo_tree(aid, None).await {
                    if let Ok(old_tree) = tree_from_proto_response(&cloud_tree_resp) {
                        let diff = compute_tree_diff(&old_tree, &tree);
                        if !diff.files.is_empty() && !diff.suggested_release_notes.trim().is_empty() {
                            auto_drafted_notes = Some(diff.suggested_release_notes);
                        }
                    }
                }
            }
        }

        let (prev_ver, new_ver, final_notes) = match tree.bump_version(
            harness_bump,
            explicit_version.as_deref(),
            auto_drafted_notes.as_deref(),
        ) {
            Ok(res) => res,
            Err(err) => return HermesToolResult::err("miniapp_bump_version", err.to_string()),
        };

        let Some(updated_manifest_bytes) = tree.files.get(MANIFEST_PATH) else {
            return HermesToolResult::err(
                "miniapp_bump_version",
                "Bumped revision tree is missing manifest.json",
            );
        };
        let manifest_path = verified_dir.join(MANIFEST_PATH);
        if let Err(err) = fs::write(&manifest_path, updated_manifest_bytes) {
            return HermesToolResult::err(
                "miniapp_bump_version",
                format!("Failed writing updated manifest.json: {err}"),
            );
        }

        let commit_msg = format!("chore: bump version to v{new_ver}");
        local_checkpoint = if verified_dir.join(".git").exists() {
            create_git_checkpoint(&verified_dir, &commit_msg)
                .ok()
                .flatten()
        } else {
            let _ = init_miniapp_git_repo(&verified_dir, &new_ver);
            list_git_checkpoints(&verified_dir, 1)
                .ok()
                .and_then(|v| v.into_iter().next())
        };

        local_dir_out = Some(verified_dir.to_string_lossy().to_string());
        local_prev_ver = Some(prev_ver);
        local_new_ver = Some(new_ver);
        local_notes = Some(final_notes);
    }

    let mut cloud_bump = None;
    if let Some(target_app_id) = app_id {
        let bridge = match require_bridge("miniapp_bump_version", ctx) {
            Ok(b) => b,
            Err(err_res) => return err_res,
        };
        let req = MiniAppBumpVersionRequest {
            expected_parent_rev_id,
            bump: proto_bump,
            explicit_version: explicit_version.or_else(|| local_new_ver.clone()),
            release_notes: custom_release_notes.or_else(|| local_notes.clone()),
        };
        match bridge.bump_repo_version(target_app_id, &req).await {
            Ok(resp) => cloud_bump = Some(resp),
            Err(err) => return HermesToolResult::err("miniapp_bump_version", err),
        }
    }

    let previous_version = cloud_bump
        .as_ref()
        .map(|c| c.previous_version.clone())
        .or(local_prev_ver)
        .unwrap_or_default();
    let new_version = cloud_bump
        .as_ref()
        .map(|c| c.new_version.clone())
        .or(local_new_ver)
        .unwrap_or_default();
    let release_notes = cloud_bump
        .as_ref()
        .map(|c| c.release_notes.clone())
        .or(local_notes)
        .unwrap_or_default();

    let payload = json!({
        "appId": resolved_app_id,
        "previousVersion": previous_version,
        "newVersion": new_version,
        "releaseNotes": release_notes,
        "projectDir": local_dir_out,
        "localCheckpoint": local_checkpoint,
        "cloudBump": cloud_bump,
    });
    let summary = format!(
        "Bumped MiniApp version from v{} -> v{} (cloud_rev={:?}, local_commit={:?}). Release notes: {}",
        previous_version,
        new_version,
        cloud_bump.as_ref().map(|c| c.revision.rev_id.as_str()),
        local_checkpoint.as_ref().map(|c| c.short_id.as_str()),
        release_notes
    );
    HermesToolResult::ok("miniapp_bump_version", summary, Some(payload))
}

// ---------------------------------------------------------------------------
// Tool 5: miniapp_manage_channels
// ---------------------------------------------------------------------------

async fn tool_manage_channels(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(app_id) = get_non_empty_str(&args, "app_id") else {
        return HermesToolResult::err(
            "miniapp_manage_channels",
            "Missing required parameter 'app_id'",
        );
    };
    let Some(channel_raw) = get_non_empty_str(&args, "channel") else {
        return HermesToolResult::err(
            "miniapp_manage_channels",
            "Missing required parameter 'channel' ('stable' or 'beta')",
        );
    };
    let channel = match MiniAppReleaseChannel::from_str(channel_raw) {
        Ok(ch) => ch,
        Err(err) => return HermesToolResult::err("miniapp_manage_channels", err),
    };
    let Some(version) = get_non_empty_str(&args, "version") else {
        return HermesToolResult::err(
            "miniapp_manage_channels",
            "Missing required parameter 'version'",
        );
    };
    if SemVer::parse(version).is_none() {
        return HermesToolResult::err(
            "miniapp_manage_channels",
            format!("Invalid SemVer version '{version}'"),
        );
    }
    let reason = get_non_empty_str(&args, "reason").map(ToOwned::to_owned);

    let bridge = match require_bridge("miniapp_manage_channels", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    let req = MiniAppChannelUpdateRequest {
        channel,
        version: version.to_string(),
        reason,
    };
    match bridge.update_app_channel(app_id, &req).await {
        Ok(resp) => {
            let payload = json!({
                "appId": resp.app_id,
                "channel": resp.channel,
                "activeVersion": resp.active_version,
                "previousVersion": resp.previous_version,
                "message": resp.message,
            });
            let summary = format!(
                "Updated '{}' channel '{}' to v{} (previous={:?}, zero-re-review switch). {}",
                resp.app_id,
                resp.channel.as_str(),
                resp.active_version,
                resp.previous_version,
                resp.message
            );
            HermesToolResult::ok("miniapp_manage_channels", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_manage_channels", err),
    }
}

// ---------------------------------------------------------------------------
// Tool 6: miniapp_fork_app
// ---------------------------------------------------------------------------

async fn tool_fork_app(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(app_id) = get_non_empty_str(&args, "app_id") else {
        return HermesToolResult::err("miniapp_fork_app", "Missing required parameter 'app_id'");
    };
    let Some(new_slug_raw) = get_non_empty_str(&args, "new_slug") else {
        return HermesToolResult::err("miniapp_fork_app", "Missing required parameter 'new_slug'");
    };
    let new_slug = new_slug_raw.to_ascii_lowercase();
    if !is_valid_app_slug(&new_slug) {
        return HermesToolResult::err(
            "miniapp_fork_app",
            format!(
                "Invalid new_slug '{new_slug_raw}'. Must match ^[a-z0-9][a-z0-9-]{{0,63}}$."
            ),
        );
    }

    let bridge = match require_bridge("miniapp_fork_app", ctx) {
        Ok(b) => b,
        Err(err_res) => return err_res,
    };

    let req = MiniAppForkRequest {
        new_slug: new_slug.clone(),
        new_name: get_non_empty_str(&args, "new_name").map(ToOwned::to_owned),
        description: get_non_empty_str(&args, "description").map(ToOwned::to_owned),
    };
    let pull_to_local = args
        .get("pull_to_local")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    match bridge.fork_store_app(app_id, &req).await {
        Ok(resp) => {
            let mut local_project_dir: Option<String> = None;
            let mut local_pull_error: Option<String> = None;

            if pull_to_local {
                match bridge
                    .get_repo_tree(&resp.new_app_id, Some(&resp.head_rev_id))
                    .await
                    .and_then(|tree_resp| tree_from_proto_response(&tree_resp))
                    .and_then(|tree| {
                        let root = resolve_studio_root()?;
                        unpack_tree_to_workspace(
                            &tree,
                            &root,
                            &resp.new_slug,
                            &format!("chore: fork from {} v{}", resp.forked_from.app_id, resp.forked_from.version),
                        )
                        .map_err(|e| e.to_string())
                    }) {
                    Ok(dir) => local_project_dir = Some(dir.to_string_lossy().to_string()),
                    Err(err) => local_pull_error = Some(err),
                }
            }

            let payload = json!({
                "newAppId": resp.new_app_id,
                "newSlug": resp.new_slug,
                "forkedFrom": resp.forked_from,
                "repo": resp.repo,
                "headRevId": resp.head_rev_id,
                "localProjectDir": local_project_dir,
                "localPullError": local_pull_error,
            });
            let summary = format!(
                "Forked '{}' (v{}) into new MiniApp '{}' (slug='{}', head_rev='{}'{}).",
                resp.forked_from.app_id,
                resp.forked_from.version,
                resp.new_app_id,
                resp.new_slug,
                resp.head_rev_id,
                local_project_dir
                    .as_deref()
                    .map(|d| format!(", unpacked_at='{d}'"))
                    .unwrap_or_default()
            );
            HermesToolResult::ok("miniapp_fork_app", summary, Some(payload))
        }
        Err(err) => HermesToolResult::err("miniapp_fork_app", err),
    }
}

// ---------------------------------------------------------------------------
// Tool 7: miniapp_github_sync
// ---------------------------------------------------------------------------

async fn tool_github_sync(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let app_id = get_non_empty_str(&args, "app_id");
    let raw_repo_url = get_non_empty_str(&args, "repository_url");
    let allow_remix = args.get("allow_remix").and_then(Value::as_bool);
    let raw_dir = get_non_empty_str(&args, "project_dir");
    let generate_workflow = args
        .get("generate_workflow")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let push = args.get("push").and_then(Value::as_bool).unwrap_or(false);
    let push_tags = args
        .get("push_tags")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if app_id.is_none() && !generate_workflow && !push {
        return HermesToolResult::err(
            "miniapp_github_sync",
            "Specify at least one operation: 'app_id' with 'repository_url'/'allow_remix', 'generate_workflow=true', or 'push=true'",
        );
    }

    let clean_repo_url = match raw_repo_url {
        Some(url) => match validate_github_https_repo_url(url) {
            Ok(valid) => Some(valid),
            Err(err) => return HermesToolResult::err("miniapp_github_sync", err.to_string()),
        },
        None => None,
    };

    let verified_dir = match raw_dir {
        Some(dir_raw) => match resolve_confined_studio_or_workspace_path(dir_raw, ctx) {
            Ok(p) if p.is_dir() => Some(p),
            Ok(p) => {
                return HermesToolResult::err(
                    "miniapp_github_sync",
                    format!(
                        "MiniApp project directory '{}' does not exist or is not a directory",
                        p.display()
                    ),
                );
            }
            Err(err) => return HermesToolResult::err("miniapp_github_sync", err),
        },
        None => None,
    };

    if push && (verified_dir.is_none() || clean_repo_url.is_none()) {
        return HermesToolResult::err(
            "miniapp_github_sync",
            "push=true requires both 'project_dir' and a valid public GitHub 'repository_url'",
        );
    }

    // 1. Update cloud repository GitHub & allowRemix metadata when requested.
    let mut repo_info = None;
    if let Some(target_app_id) = app_id {
        if clean_repo_url.is_some() || allow_remix.is_some() {
            let bridge = match require_bridge("miniapp_github_sync", ctx) {
                Ok(b) => b,
                Err(err_res) => return err_res,
            };
            let req = MiniAppGitHubLinkRequest {
                repository_url: clean_repo_url.clone(),
                allow_remix,
            };
            match bridge.update_repo_github_settings(target_app_id, &req).await {
                Ok(info) => repo_info = Some(info),
                Err(err) => return HermesToolResult::err("miniapp_github_sync", err),
            }
        }
    }

    // Best-effort keep local manifest.json listing.repositoryUrl / listing.allowRemix aligned.
    let mut local_manifest_updated = false;
    if let Some(ref dir) = verified_dir {
        if clean_repo_url.is_some() || allow_remix.is_some() {
            if let Err(err) =
                update_local_manifest_github_fields(dir, clean_repo_url.as_deref(), allow_remix)
            {
                return HermesToolResult::err("miniapp_github_sync", err);
            }
            local_manifest_updated = dir.join(MANIFEST_PATH).is_file();
        }
    }

    // 2. Optionally generate `.github/workflows/fabushi-publish.yml`.
    let mut workflow_path_out: Option<String> = None;
    let mut workflow_yaml_out: Option<String> = None;
    if generate_workflow {
        let local_id = verified_dir
            .as_deref()
            .and_then(read_local_manifest_identity);
        let resolved_app_id = app_id
            .map(ToOwned::to_owned)
            .or_else(|| repo_info.as_ref().map(|r| r.app_id.clone()))
            .or_else(|| local_id.as_ref().map(|(id, _)| id.clone()))
            .unwrap_or_else(|| "community.fabushi.miniapp".to_string());
        let resolved_slug = repo_info
            .as_ref()
            .map(|r| r.slug.clone())
            .or_else(|| local_id.as_ref().map(|(_, slug)| slug.clone()))
            .or_else(|| {
                verified_dir
                    .as_ref()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "miniapp".to_string());

        let yaml = generate_github_publish_workflow(&resolved_slug, &resolved_app_id);
        if let Some(ref dir) = verified_dir {
            match write_github_workflow_safely(dir, &yaml) {
                Ok(path) => workflow_path_out = Some(path.to_string_lossy().to_string()),
                Err(err) => return HermesToolResult::err("miniapp_github_sync", err),
            }
        }
        workflow_yaml_out = Some(yaml);
    }

    // 3. Optionally configure `origin` remote and push local project directory to GitHub.
    let mut push_output: Option<String> = None;
    if push {
        let dir = verified_dir.as_ref().expect("validated above");
        let url = clean_repo_url.as_deref().expect("validated above");
        if dir.join(".git").exists() && (workflow_path_out.is_some() || local_manifest_updated) {
            let _ = create_git_checkpoint(dir, "chore: sync Fabushi GitHub workflow & metadata");
        }
        match configure_and_push_github_remote(dir, url, push_tags) {
            Ok(out) => push_output = Some(out),
            Err(err) => {
                return HermesToolResult::err(
                    "miniapp_github_sync",
                    format!("GitHub remote push failed: {err}"),
                );
            }
        }
    }

    let payload = json!({
        "appId": app_id.or_else(|| repo_info.as_ref().map(|r| r.app_id.as_str())),
        "repositoryUrl": clean_repo_url.as_deref().or_else(|| repo_info.as_ref().and_then(|r| r.repository_url.as_deref())),
        "allowRemix": allow_remix.or_else(|| repo_info.as_ref().map(|r| r.allow_remix)),
        "repoInfo": repo_info,
        "localManifestUpdated": local_manifest_updated,
        "workflowPath": workflow_path_out,
        "workflowYaml": workflow_yaml_out,
        "pushed": push_output.is_some(),
        "pushOutput": push_output,
    });
    let summary = format!(
        "Synchronized GitHub settings (repo_url={:?}, allow_remix={:?}, workflow_generated={}, pushed={}).",
        clean_repo_url,
        allow_remix,
        workflow_yaml_out.is_some(),
        push_output.is_some()
    );
    HermesToolResult::ok("miniapp_github_sync", summary, Some(payload))
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

fn parse_semver_bump_kind(raw: &str) -> Option<(ProtoSemVerBumpKind, HarnessSemVerBumpKind)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "patch" => Some((ProtoSemVerBumpKind::Patch, HarnessSemVerBumpKind::Patch)),
        "minor" => Some((ProtoSemVerBumpKind::Minor, HarnessSemVerBumpKind::Minor)),
        "major" => Some((ProtoSemVerBumpKind::Major, HarnessSemVerBumpKind::Major)),
        _ => None,
    }
}

fn parse_commit_upserts(val: Option<&Value>) -> Result<Vec<MiniAppFileUpsertDto>, String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(format!("upserts[{idx}] must be an object"));
        };
        let Some(path) = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(format!("upserts[{idx}] is missing non-empty 'path'"));
        };
        let text_content = obj
            .get("text_content")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let base64_content = obj
            .get("base64_content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if text_content.is_none() && base64_content.is_none() {
            return Err(format!(
                "upserts[{idx}] ('{path}') must specify either 'text_content' or 'base64_content'"
            ));
        }
        if let Some(ref b64) = base64_content {
            base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("upserts[{idx}] ('{path}') has invalid base64_content: {e}"))?;
        }
        out.push(MiniAppFileUpsertDto {
            path: path.to_string(),
            text_content,
            base64_content,
        });
    }
    Ok(out)
}

fn tree_to_file_upserts(tree: &MiniAppRevisionTree) -> Vec<MiniAppFileUpsertDto> {
    tree.entries()
        .into_iter()
        .map(|entry| {
            if entry.is_binary {
                MiniAppFileUpsertDto {
                    path: entry.path,
                    text_content: None,
                    base64_content: Some(base64::engine::general_purpose::STANDARD.encode(&entry.bytes)),
                }
            } else {
                MiniAppFileUpsertDto {
                    path: entry.path,
                    text_content: Some(String::from_utf8_lossy(&entry.bytes).into_owned()),
                    base64_content: None,
                }
            }
        })
        .collect()
}

fn read_local_manifest_identity(project_dir: &Path) -> Option<(String, String)> {
    let raw = fs::read(project_dir.join(MANIFEST_PATH)).ok()?;
    let manifest: FabushiAppManifestV1 = serde_json::from_slice(&raw).ok()?;
    Some((manifest.id, manifest.slug))
}

fn update_local_manifest_github_fields(
    project_dir: &Path,
    repo_url: Option<&str>,
    allow_remix: Option<bool>,
) -> Result<(), String> {
    let manifest_path = project_dir.join(MANIFEST_PATH);
    if !manifest_path.is_file() {
        return Ok(());
    }
    let raw = fs::read(&manifest_path)
        .map_err(|e| format!("Failed reading '{}': {e}", manifest_path.display()))?;
    let mut manifest: FabushiAppManifestV1 = serde_json::from_slice(&raw)
        .map_err(|e| format!("Invalid manifest.json in '{}': {e}", project_dir.display()))?;
    let listing = manifest.listing.get_or_insert_with(Default::default);
    if let Some(url) = repo_url {
        listing.repository_url = Some(url.to_string());
    }
    if let Some(remix) = allow_remix {
        listing.allow_remix = remix;
    }
    validate_manifest(&manifest).map_err(|e| format!("Updated manifest failed validation: {e}"))?;
    let encoded = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("Failed serializing manifest.json: {e}"))?;
    fs::write(&manifest_path, encoded)
        .map_err(|e| format!("Failed writing '{}': {e}", manifest_path.display()))?;
    Ok(())
}

fn write_github_workflow_safely(project_dir: &Path, yaml: &str) -> Result<PathBuf, String> {
    let canon_root = fs::canonicalize(project_dir)
        .map_err(|e| format!("Failed canonicalizing '{}': {e}", project_dir.display()))?;
    let root_str = canon_root
        .to_str()
        .ok_or_else(|| "Project directory path is not valid UTF-8".to_string())?;

    let github_dir = canon_root.join(".github");
    let workflows_dir = github_dir.join("workflows");
    let workflow_path = workflows_dir.join("fabushi-publish.yml");

    for candidate in [&github_dir, &workflows_dir, &workflow_path] {
        if let Ok(meta) = fs::symlink_metadata(candidate) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "Refusing to follow symlink at '{}'",
                    candidate.display()
                ));
            }
        }
    }

    fs::create_dir_all(&workflows_dir).map_err(|e| {
        format!(
            "Failed creating workflow directory '{}': {e}",
            workflows_dir.display()
        )
    })?;

    let wf_str = workflow_path
        .to_str()
        .ok_or_else(|| "Workflow path is not valid UTF-8".to_string())?;
    let verified = browser_policy::verify_within_root(wf_str, root_str, false).ok_or_else(|| {
        format!(
            "Refusing to write GitHub workflow outside project root '{}'",
            canon_root.display()
        )
    })?;
    let final_path = PathBuf::from(verified);
    fs::write(&final_path, yaml)
        .map_err(|e| format!("Failed writing '{}': {e}", final_path.display()))?;
    Ok(final_path)
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use fabushi_harness::apps::{
        AppReviewAiCompletion, AppReviewAiDriver, OFFICIAL_REVIEW_RUBRIC_VERSION,
        ReviewProgressEvent, ReviewTokenUsage, ReviewerError, SubmissionDraft, SubmissionService,
    };
    use fabushi_harness::security::approval::ApprovalLedger;
    use fabushi_harness::storage::FabushiStateDb;
    use fabushi_harness::tools::catalog::ToolExposureTier;
    use gpui_telegram_proto::miniapp_package_contracts::{
        AppForkSourceSpec, AppTrustTier as ProtoAppTrustTier,
    };
    use gpui_telegram_proto::miniapp_repo_contracts::{
        MiniAppBumpVersionResponse, MiniAppChannelUpdateResponse, MiniAppCommitResponse,
        MiniAppDiffResponse, MiniAppFileChangeKind as ProtoFileChangeKind, MiniAppFileContentDto,
        MiniAppFileDiffDto, MiniAppForkResponse, MiniAppRepoInfoDto, MiniAppRevisionDto,
        MiniAppRevisionsResponse, MiniAppTreeEntryDto, MiniAppTreeResponse,
    };
    use gpui_telegram_proto::miniapp_submission_contracts::{
        ManageSubmissionStatusResponse, MyAppSubmissionsResponse, SubmitStoreAppRequest,
        SubmitStoreAppResponse,
    };
    use tempfile::TempDir;

    use crate::hermes::miniapp_studio_tools::{
        MINIAPP_STUDIO_TOOL_NAMES, MiniAppPreviewOutcome, MiniAppStudioHostBridge,
        ReviewQuotaProviderInfo, TEST_KEYS_DIR_OVERRIDE, TEST_STUDIO_ROOT_OVERRIDE,
        is_miniapp_studio_tool, miniapp_studio_tool_specs, review_consent_session_id,
    };
    use crate::hermes::toolsets::{
        HermesToolExecutor, active_progressive_scenes, all_builtin_tool_specs,
        build_progressive_tool_catalog, classify_tool_exposure_tier, find_tool_spec,
        snapshot_hydrated_tools,
    };

    struct MockCapturingReviewDriver {
        captured_prompts: Arc<Mutex<Vec<String>>>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl AppReviewAiDriver for MockCapturingReviewDriver {
        async fn complete_isolated_review(
            &self,
            _system_prompt: &str,
            user_prompt: &str,
        ) -> Result<AppReviewAiCompletion, ReviewerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.captured_prompts.lock() {
                guard.push(user_prompt.to_string());
            }
            let sha = user_prompt
                .lines()
                .find_map(|line| line.strip_prefix("contentSha256:"))
                .map(str::trim)
                .unwrap_or_default();
            let raw_text = json!({
                "decision": "approve",
                "rubricVersion": OFFICIAL_REVIEW_RUBRIC_VERSION,
                "contentSha256": sha,
                "dimensions": {
                    "securityMalware": 96,
                    "privacyPermissions": 95,
                    "contentLegalSafety": 95,
                    "functionalityRenderability": 94,
                    "metadataStoreQuality": 92,
                    "urlWebSafety": 96
                },
                "overallScore": 95,
                "blockingIssues": [],
                "warnings": [],
                "summary": "Diff-aware upgrade verified clean with no new risky capabilities.",
                "fixHints": []
            })
            .to_string();
            Ok(AppReviewAiCompletion {
                provider_name: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                raw_text,
                token_usage: ReviewTokenUsage {
                    input_tokens: 640,
                    output_tokens: 210,
                    total_tokens: 850,
                },
            })
        }
    }

    struct MockRepoStudioBridge {
        svc: Arc<SubmissionService>,
        driver: Arc<dyn AppReviewAiDriver>,
        auto_confirm_consent: AtomicBool,
        consent_requests: Arc<AtomicUsize>,
        repo_info: Arc<Mutex<MiniAppRepoInfoDto>>,
        revisions: Arc<Mutex<Vec<MiniAppRevisionDto>>>,
        trees: Arc<Mutex<std::collections::HashMap<String, MiniAppTreeResponse>>>,
        commits_received: Arc<Mutex<Vec<(String, MiniAppCommitRequest)>>>,
        reverts_received: Arc<Mutex<Vec<(String, MiniAppRevertRequest)>>>,
        bumps_received: Arc<Mutex<Vec<(String, MiniAppBumpVersionRequest)>>>,
        channel_updates_received: Arc<Mutex<Vec<(String, MiniAppChannelUpdateRequest)>>>,
        github_updates_received: Arc<Mutex<Vec<(String, MiniAppGitHubLinkRequest)>>>,
        forks_received: Arc<Mutex<Vec<(String, MiniAppForkRequest)>>>,
        submitted_requests: Arc<Mutex<Vec<SubmitStoreAppRequest>>>,
    }

    impl MockRepoStudioBridge {
        fn new(svc: Arc<SubmissionService>, driver: Arc<dyn AppReviewAiDriver>) -> Self {
            let repo = MiniAppRepoInfoDto {
                app_id: "community.fabushi-studio.zen-timer".to_string(),
                slug: "zen-timer".to_string(),
                owner_user_id: 42,
                default_branch: "main".to_string(),
                head_rev_id: Some("rev-001".to_string()),
                active_stable_version: Some("0.1.0".to_string()),
                active_beta_version: None,
                repository_url: None,
                allow_remix: false,
                forked_from: None,
                revision_count: 1,
                updated_at: "2026-12-08T03:00:00Z".to_string(),
            };
            let initial_rev = MiniAppRevisionDto {
                rev_id: "rev-001".to_string(),
                app_id: repo.app_id.clone(),
                parent_rev_id: None,
                branch: "main".to_string(),
                message: "chore: initial release v0.1.0".to_string(),
                author_kind: MiniAppRepoAuthorKind::User,
                tree_sha256: "a".repeat(64),
                file_count: 3,
                release_version: Some("0.1.0".to_string()),
                release_channel: Some(MiniAppReleaseChannel::Stable),
                created_at: "2026-12-08T03:00:00Z".to_string(),
            };
            Self {
                svc,
                driver,
                auto_confirm_consent: AtomicBool::new(true),
                consent_requests: Arc::new(AtomicUsize::new(0)),
                repo_info: Arc::new(Mutex::new(repo)),
                revisions: Arc::new(Mutex::new(vec![initial_rev])),
                trees: Arc::new(Mutex::new(std::collections::HashMap::new())),
                commits_received: Arc::new(Mutex::new(Vec::new())),
                reverts_received: Arc::new(Mutex::new(Vec::new())),
                bumps_received: Arc::new(Mutex::new(Vec::new())),
                channel_updates_received: Arc::new(Mutex::new(Vec::new())),
                github_updates_received: Arc::new(Mutex::new(Vec::new())),
                forks_received: Arc::new(Mutex::new(Vec::new())),
                submitted_requests: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn seed_tree_from_dir(&self, app_id: &str, rev_id: &str, dir: &Path) {
            let tree = MiniAppRevisionTree::from_directory(dir).expect("seed tree");
            let entries: Vec<MiniAppTreeEntryDto> = tree
                .entries()
                .into_iter()
                .map(|e| MiniAppTreeEntryDto {
                    path: e.path,
                    sha256: e.sha256,
                    size_bytes: e.bytes.len() as u64,
                    mime_type: e.mime_type,
                    is_binary: e.is_binary,
                })
                .collect();
            let files: Vec<MiniAppFileContentDto> = tree
                .entries()
                .into_iter()
                .map(|e| MiniAppFileContentDto {
                    path: e.path,
                    sha256: e.sha256,
                    size_bytes: e.bytes.len() as u64,
                    is_binary: e.is_binary,
                    text_content: (!e.is_binary)
                        .then(|| String::from_utf8_lossy(&e.bytes).into_owned()),
                    base64_content: e
                        .is_binary
                        .then(|| base64::engine::general_purpose::STANDARD.encode(&e.bytes)),
                })
                .collect();
            let resp = MiniAppTreeResponse {
                app_id: app_id.to_string(),
                rev_id: rev_id.to_string(),
                tree_sha256: tree.tree_sha256(),
                manifest_json: tree
                    .files
                    .get(MANIFEST_PATH)
                    .map(|b| String::from_utf8_lossy(b).into_owned()),
                entries,
                files,
            };
            if let Ok(mut guard) = self.trees.lock() {
                guard.insert(format!("{app_id}:{rev_id}"), resp.clone());
                guard.insert(format!("{app_id}:HEAD"), resp);
            }
            if let Ok(mut revs) = self.revisions.lock() {
                if let Some(r) = revs.iter_mut().find(|r| r.rev_id == rev_id) {
                    r.tree_sha256 = tree.tree_sha256();
                }
            }
        }
    }

    #[async_trait]
    impl MiniAppStudioHostBridge for MockRepoStudioBridge {
        fn current_user_id(&self) -> String {
            "user-42".to_string()
        }

        fn client_version(&self) -> String {
            "2.19.0-test".to_string()
        }

        fn submission_service(&self) -> Arc<SubmissionService> {
            Arc::clone(&self.svc)
        }

        fn review_provider_info(&self) -> ReviewQuotaProviderInfo {
            ReviewQuotaProviderInfo {
                provider_name: "anthropic".to_string(),
                model_id: "claude-sonnet-4".to_string(),
                ready: true,
                message: None,
            }
        }

        fn build_review_ai_driver(&self) -> Result<Arc<dyn AppReviewAiDriver>, String> {
            Ok(Arc::clone(&self.driver))
        }

        async fn request_user_review_consent(
            &self,
            draft: &SubmissionDraft,
            _provider: &ReviewQuotaProviderInfo,
        ) -> Result<bool, String> {
            self.consent_requests.fetch_add(1, Ordering::SeqCst);
            if !self.auto_confirm_consent.load(Ordering::SeqCst) {
                return Ok(false);
            }
            let consent_session = review_consent_session_id(&draft.draft_id);
            self.svc
                .confirm_review_consent(&consent_session, &draft.draft_id, &draft.content_sha256)
                .map_err(|e| e.to_string())?;
            Ok(true)
        }

        fn notify_review_progress(&self, _draft_id: &str, _event: &ReviewProgressEvent) {}

        async fn preview_install_fapp_project(
            &self,
            _project_dir: &str,
        ) -> Result<MiniAppPreviewOutcome, String> {
            Ok(MiniAppPreviewOutcome {
                app_id: "community.fabushi-studio.zen-timer".to_string(),
                slug: "zen-timer".to_string(),
                version: "0.1.0".to_string(),
                launch_url: "fabushi-app://community.fabushi-studio.zen-timer/ui/web/index.html"
                    .to_string(),
                opened_in_desktop: true,
                diagnostics: Vec::new(),
            })
        }

        async fn submit_to_official_store(
            &self,
            req: &SubmitStoreAppRequest,
        ) -> Result<SubmitStoreAppResponse, String> {
            if let Ok(mut guard) = self.submitted_requests.lock() {
                guard.push(req.clone());
            }
            Ok(SubmitStoreAppResponse {
                app_id: req.manifest.id.clone(),
                slug: req.manifest.slug.clone(),
                version: req.manifest.version.clone(),
                distribution_kind: req.distribution_kind,
                status: "published".to_string(),
                trust_tier: ProtoAppTrustTier::Community,
                content_sha256: req.preflight_report.content_sha256.clone(),
                review_score: req.review_attestation.verdict.overall_score,
                rubric_version: req.review_attestation.rubric_version.clone(),
                deep_link: format!("fabushi://apps/{}", req.manifest.slug),
                audit_id: "audit-repo-001".to_string(),
                published_at: "2026-12-08T03:30:00Z".to_string(),
                message: "Published upgrade".to_string(),
            })
        }

        async fn list_my_store_submissions(&self) -> Result<MyAppSubmissionsResponse, String> {
            Ok(MyAppSubmissionsResponse { items: Vec::new() })
        }

        async fn manage_store_submission(
            &self,
            app_id: &str,
            action: &str,
            _reason: Option<&str>,
        ) -> Result<ManageSubmissionStatusResponse, String> {
            Ok(ManageSubmissionStatusResponse {
                app_id: app_id.to_string(),
                status: action.to_string(),
                message: "ok".to_string(),
            })
        }

        async fn get_repo_info(&self, app_id: &str) -> Result<MiniAppRepoInfoDto, String> {
            let mut info = self.repo_info.lock().unwrap().clone();
            if info.app_id == app_id {
                Ok(info)
            } else {
                info.app_id = app_id.to_string();
                Ok(info)
            }
        }

        async fn list_repo_revisions(
            &self,
            app_id: &str,
        ) -> Result<MiniAppRevisionsResponse, String> {
            let revs = self.revisions.lock().unwrap().clone();
            let head = self.repo_info.lock().unwrap().head_rev_id.clone();
            Ok(MiniAppRevisionsResponse {
                app_id: app_id.to_string(),
                head_rev_id: head,
                revisions: revs,
            })
        }

        async fn get_repo_tree(
            &self,
            app_id: &str,
            rev_id: Option<&str>,
        ) -> Result<MiniAppTreeResponse, String> {
            let key = format!("{app_id}:{}", rev_id.unwrap_or("HEAD"));
            let guard = self.trees.lock().unwrap();
            guard
                .get(&key)
                .or_else(|| guard.get(&format!("{app_id}:HEAD")))
                .cloned()
                .ok_or_else(|| format!("Tree not found for {key}"))
        }

        async fn get_repo_diff(
            &self,
            app_id: &str,
            from_rev_id: Option<&str>,
            to_rev_id: Option<&str>,
        ) -> Result<MiniAppDiffResponse, String> {
            Ok(MiniAppDiffResponse {
                app_id: app_id.to_string(),
                from_rev_id: from_rev_id.map(ToOwned::to_owned).or_else(|| Some("rev-001".to_string())),
                to_rev_id: to_rev_id.unwrap_or("rev-002").to_string(),
                files: vec![MiniAppFileDiffDto {
                    path: "ui/web/index.html".to_string(),
                    kind: ProtoFileChangeKind::Modified,
                    old_sha256: Some("1".repeat(64)),
                    new_sha256: Some("2".repeat(64)),
                    is_binary: false,
                    unified_diff: Some("@@ -1 +1,2 @@\n-<h1>Zen</h1>\n+<h1>Zen v2</h1>\n+<p>Bell</p>".to_string()),
                    lines_added: 2,
                    lines_removed: 1,
                }],
                total_added: 2,
                total_removed: 1,
                added_capabilities: vec!["ui.haptics".to_string()],
                removed_capabilities: Vec::new(),
                added_hosts: Vec::new(),
                requires_permission_approval: true,
                suggested_release_notes: "Modified 1 file(s): ui/web/index.html (+2/-1 lines).".to_string(),
            })
        }

        async fn commit_repo_changes(
            &self,
            app_id: &str,
            req: &MiniAppCommitRequest,
        ) -> Result<MiniAppCommitResponse, String> {
            self.commits_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let mut info = self.repo_info.lock().unwrap();
            let parent = info.head_rev_id.clone();
            info.revision_count += 1;
            let rev_id = format!("rev-{:03}", info.revision_count);
            info.head_rev_id = Some(rev_id.clone());
            let revision = MiniAppRevisionDto {
                rev_id: rev_id.clone(),
                app_id: app_id.to_string(),
                parent_rev_id: parent,
                branch: req.branch.clone().unwrap_or_else(|| "main".to_string()),
                message: req.message.clone(),
                author_kind: req.author_kind,
                tree_sha256: "b".repeat(64),
                file_count: req.upserts.len() as u32,
                release_version: None,
                release_channel: None,
                created_at: "2026-12-08T03:10:00Z".to_string(),
            };
            self.revisions.lock().unwrap().insert(0, revision.clone());
            Ok(MiniAppCommitResponse {
                repo: info.clone(),
                revision,
                preview_url: format!("/api/v1/fabushi/apps/{app_id}/repo/preview.fapp?rev_id={rev_id}"),
            })
        }

        async fn revert_repo_revision(
            &self,
            app_id: &str,
            req: &MiniAppRevertRequest,
        ) -> Result<MiniAppCommitResponse, String> {
            self.reverts_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let mut info = self.repo_info.lock().unwrap();
            let parent = info.head_rev_id.clone();
            info.revision_count += 1;
            let rev_id = format!("rev-{:03}", info.revision_count);
            info.head_rev_id = Some(rev_id.clone());
            let revision = MiniAppRevisionDto {
                rev_id: rev_id.clone(),
                app_id: app_id.to_string(),
                parent_rev_id: parent,
                branch: "main".to_string(),
                message: req
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("revert: restore {}", req.target_rev_id)),
                author_kind: MiniAppRepoAuthorKind::Bot,
                tree_sha256: "a".repeat(64),
                file_count: 3,
                release_version: None,
                release_channel: None,
                created_at: "2026-12-08T03:15:00Z".to_string(),
            };
            self.revisions.lock().unwrap().insert(0, revision.clone());
            Ok(MiniAppCommitResponse {
                repo: info.clone(),
                revision,
                preview_url: format!("/api/v1/fabushi/apps/{app_id}/repo/preview.fapp?rev_id={rev_id}"),
            })
        }

        async fn bump_repo_version(
            &self,
            app_id: &str,
            req: &MiniAppBumpVersionRequest,
        ) -> Result<MiniAppBumpVersionResponse, String> {
            self.bumps_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let new_ver = req
                .explicit_version
                .clone()
                .unwrap_or_else(|| match req.bump {
                    ProtoSemVerBumpKind::Patch => "0.1.1".to_string(),
                    ProtoSemVerBumpKind::Minor => "0.2.0".to_string(),
                    ProtoSemVerBumpKind::Major => "1.0.0".to_string(),
                });
            let notes = req
                .release_notes
                .clone()
                .unwrap_or_else(|| format!("Release v{new_ver}"));
            let mut info = self.repo_info.lock().unwrap();
            let parent = info.head_rev_id.clone();
            info.revision_count += 1;
            let rev_id = format!("rev-{:03}", info.revision_count);
            info.head_rev_id = Some(rev_id.clone());
            let revision = MiniAppRevisionDto {
                rev_id,
                app_id: app_id.to_string(),
                parent_rev_id: parent,
                branch: "main".to_string(),
                message: format!("chore: bump version to v{new_ver}"),
                author_kind: MiniAppRepoAuthorKind::Bot,
                tree_sha256: "c".repeat(64),
                file_count: 3,
                release_version: Some(new_ver.clone()),
                release_channel: None,
                created_at: "2026-12-08T03:20:00Z".to_string(),
            };
            self.revisions.lock().unwrap().insert(0, revision.clone());
            Ok(MiniAppBumpVersionResponse {
                app_id: app_id.to_string(),
                previous_version: "0.1.0".to_string(),
                new_version: new_ver,
                release_notes: notes,
                revision,
            })
        }

        async fn update_app_channel(
            &self,
            app_id: &str,
            req: &MiniAppChannelUpdateRequest,
        ) -> Result<MiniAppChannelUpdateResponse, String> {
            self.channel_updates_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let mut info = self.repo_info.lock().unwrap();
            let previous = match req.channel {
                MiniAppReleaseChannel::Stable => {
                    let prev = info.active_stable_version.clone();
                    info.active_stable_version = Some(req.version.clone());
                    prev
                }
                MiniAppReleaseChannel::Beta => {
                    let prev = info.active_beta_version.clone();
                    info.active_beta_version = Some(req.version.clone());
                    prev
                }
            };
            Ok(MiniAppChannelUpdateResponse {
                app_id: app_id.to_string(),
                channel: req.channel,
                active_version: req.version.clone(),
                previous_version: previous,
                message: format!(
                    "Channel {} now points to verified v{}",
                    req.channel.as_str(),
                    req.version
                ),
            })
        }

        async fn update_repo_github_settings(
            &self,
            app_id: &str,
            req: &MiniAppGitHubLinkRequest,
        ) -> Result<MiniAppRepoInfoDto, String> {
            self.github_updates_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let mut info = self.repo_info.lock().unwrap();
            info.app_id = app_id.to_string();
            if let Some(ref url) = req.repository_url {
                info.repository_url = Some(url.clone());
            }
            if let Some(remix) = req.allow_remix {
                info.allow_remix = remix;
            }
            Ok(info.clone())
        }

        async fn fork_store_app(
            &self,
            app_id: &str,
            req: &MiniAppForkRequest,
        ) -> Result<MiniAppForkResponse, String> {
            self.forks_received
                .lock()
                .unwrap()
                .push((app_id.to_string(), req.clone()));
            let new_app_id = format!("community.fabushi-studio.{}", req.new_slug);
            let forked_from = AppForkSourceSpec {
                app_id: app_id.to_string(),
                version: "0.1.0".to_string(),
                author_name: Some("Original Author".to_string()),
            };
            let repo = MiniAppRepoInfoDto {
                app_id: new_app_id.clone(),
                slug: req.new_slug.clone(),
                owner_user_id: 42,
                default_branch: "main".to_string(),
                head_rev_id: Some("rev-fork-001".to_string()),
                active_stable_version: None,
                active_beta_version: None,
                repository_url: None,
                allow_remix: false,
                forked_from: Some(forked_from.clone()),
                revision_count: 1,
                updated_at: "2026-12-08T03:25:00Z".to_string(),
            };
            // Seed a minimal valid forked tree so pull_to_local works end-to-end.
            let manifest_json = json!({
                "schema": "fabushi.app/v1",
                "id": new_app_id,
                "slug": req.new_slug,
                "name": req.new_name.clone().unwrap_or_else(|| "Forked Zen Timer".to_string()),
                "version": "0.1.0",
                "description": req.description.clone().unwrap_or_else(|| "Remixed meditation timer MiniApp.".to_string()),
                "category": "productivity",
                "author": { "name": "Remixer" },
                "distributionKind": "fappBundle",
                "trustTier": "localDev",
                "entrypoints": { "web": "ui/web/index.html" }
            })
            .to_string();
            let tree_resp = MiniAppTreeResponse {
                app_id: new_app_id.clone(),
                rev_id: "rev-fork-001".to_string(),
                tree_sha256: "d".repeat(64),
                manifest_json: Some(manifest_json.clone()),
                entries: Vec::new(),
                files: vec![
                    MiniAppFileContentDto {
                        path: MANIFEST_PATH.to_string(),
                        sha256: "e".repeat(64),
                        size_bytes: manifest_json.len() as u64,
                        is_binary: false,
                        text_content: Some(manifest_json),
                        base64_content: None,
                    },
                    MiniAppFileContentDto {
                        path: "ui/web/index.html".to_string(),
                        sha256: "f".repeat(64),
                        size_bytes: 28,
                        is_binary: false,
                        text_content: Some("<!doctype html><h1>Fork</h1>".to_string()),
                        base64_content: None,
                    },
                ],
            };
            self.trees
                .lock()
                .unwrap()
                .insert(format!("{new_app_id}:rev-fork-001"), tree_resp);
            Ok(MiniAppForkResponse {
                new_app_id,
                new_slug: req.new_slug.clone(),
                forked_from,
                repo,
                head_rev_id: "rev-fork-001".to_string(),
            })
        }
    }

    fn make_test_env(
        tmp: &TempDir,
    ) -> (
        Arc<MockRepoStudioBridge>,
        Arc<Mutex<Vec<String>>>,
        Arc<AtomicUsize>,
        HermesToolContext,
    ) {
        let db = Arc::new(FabushiStateDb::open(tmp.path().join("state.db")).expect("db"));
        let approvals = Arc::new(ApprovalLedger::new());
        let svc = Arc::new(SubmissionService::new(db, approvals));
        let captured_prompts = Arc::new(Mutex::new(Vec::new()));
        let driver_calls = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(MockCapturingReviewDriver {
            captured_prompts: Arc::clone(&captured_prompts),
            calls: Arc::clone(&driver_calls),
        });
        let bridge = Arc::new(MockRepoStudioBridge::new(svc, driver));
        let ctx = HermesToolContext::new(tmp.path())
            .with_session("sess-repo-test", 1)
            .with_miniapp_studio_bridge(bridge.clone());
        (bridge, captured_prompts, driver_calls, ctx)
    }

    #[test]
    fn miniapp_repo_tools_registered_in_studio_scene_and_zero_trust_fields() {
        const FORBIDDEN_FIELDS: &[&str] = &[
            "decision",
            "verdict",
            "attestation",
            "attestationsignature",
            "signature",
            "overallscore",
            "dimensions",
            "approved",
            "approvenode",
            "autoapprove",
            "bypassreview",
            "skipreview",
            "allowedroots",
            "trusttier",
            "costcredits",
            "walletbalance",
            "activeturnowner",
            "usercontrolled",
            "rubricprompt",
            "publisherpublickey",
        ];

        assert_eq!(MINIAPP_REPO_TOOL_NAMES.len(), 7);
        assert_eq!(MINIAPP_STUDIO_TOOL_NAMES.len(), 19);
        assert_eq!(miniapp_repo_tool_specs().len(), 7);
        assert_eq!(miniapp_studio_tool_specs().len(), 19);

        for &name in MINIAPP_REPO_TOOL_NAMES {
            assert!(is_miniapp_repo_tool(name));
            assert!(is_miniapp_studio_tool(name));
            let spec = find_tool_spec(name).unwrap_or_else(|| panic!("missing spec {name}"));
            assert_eq!(spec.toolset, ToolsetId::Core);
            assert_eq!(
                classify_tool_exposure_tier(&spec),
                ToolExposureTier::DirectScene {
                    scene: "miniapp_studio".to_string()
                }
            );
            assert_eq!(
                spec.parameters_schema.get("additionalProperties"),
                Some(&Value::Bool(false)),
                "{name} must close additionalProperties"
            );
            let props = spec
                .parameters_schema
                .get("properties")
                .and_then(Value::as_object)
                .expect("properties");
            for key in props.keys() {
                let norm: String = key
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                assert!(
                    !FORBIDDEN_FIELDS.contains(&norm.as_str()),
                    "Repo tool '{name}' exposes forbidden trust/verdict field '{key}'"
                );
            }
        }

        // Verify progressive scene promotion includes all 7 new repo tools.
        let tmp = TempDir::new().expect("tempdir");
        let ctx = HermesToolContext::new(tmp.path()).with_session("sess-scene", 1);
        let all_specs = all_builtin_tool_specs();
        for prompt in [
            "回滚版本到 1.0.0",
            "Please fork app and update release channel",
            "帮我查看小程序版本历史并升版",
        ] {
            let scenes = active_progressive_scenes(prompt, &ctx);
            assert!(
                scenes.contains(&"miniapp_studio"),
                "Prompt '{prompt}' must trigger miniapp_studio scene"
            );
            let catalog = build_progressive_tool_catalog(&all_specs, &ctx);
            let payload = catalog.build_prompt_payload(&scenes, &snapshot_hydrated_tools(&ctx));
            let direct_names: Vec<&str> = payload
                .direct_schemas
                .iter()
                .map(|s| s.name.as_str())
                .collect();
            for &name in MINIAPP_REPO_TOOL_NAMES {
                assert!(
                    direct_names.contains(&name),
                    "Repo tool {name} must be promoted for '{prompt}'"
                );
            }
        }
    }

    #[tokio::test]
    async fn miniapp_repo_history_diff_checkpoint_and_bump_roundtrip() {
        let tmp = TempDir::new().expect("tempdir");
        let (bridge, _prompts, _calls, ctx) = make_test_env(&tmp);
        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        // Scaffold local project first (creates manifest + initial Git commit).
                        let scaf = HermesToolExecutor::execute(
                            "miniapp_scaffold_project",
                            json!({
                                "slug": "zen-timer",
                                "name": "Zen Timer",
                                "description": "Calm meditation and interval focus timer.",
                                "category": "productivity"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(scaf.success, "scaffold failed: {}", scaf.output);
                        let scaf_data = scaf.structured.unwrap();
                        let project_dir = scaf_data["projectDir"].as_str().unwrap().to_string();
                        let app_id = scaf_data["appId"].as_str().unwrap().to_string();
                        bridge.seed_tree_from_dir(&app_id, "rev-001", Path::new(&project_dir));

                        // 1. miniapp_repo_history (cloud + local + smuggled trust fields stripped).
                        let hist = HermesToolExecutor::execute(
                            "miniapp_repo_history",
                            json!({
                                "app_id": &app_id,
                                "project_dir": &project_dir,
                                "limit": 10,
                                "allowedRoots": ["/"],
                                "approveNode": true,
                                "userControlled": true
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(hist.success, "history failed: {}", hist.output);
                        let hist_data = hist.structured.unwrap();
                        assert_eq!(hist_data["headRevId"], "rev-001");
                        assert_eq!(hist_data["cloudRevisions"].as_array().unwrap().len(), 1);
                        let initial_local_commits =
                            hist_data["localCheckpoints"].as_array().unwrap().clone();

                        // Path confinement check on history.
                        let bad_path = HermesToolExecutor::execute(
                            "miniapp_repo_history",
                            json!({ "project_dir": "/etc" }),
                            &ctx,
                        )
                        .await;
                        assert!(!bad_path.success, "must reject paths outside studio/workspace");

                        // Modify local HTML + add a capability in manifest.json.
                        let html_path = Path::new(&project_dir).join("ui/web/index.html");
                        let orig_html = fs::read_to_string(&html_path).expect("read html");
                        fs::write(&html_path, format!("{orig_html}\n<!-- v2 bell -->\n"))
                            .expect("write html");
                        let manifest_path = Path::new(&project_dir).join(MANIFEST_PATH);
                        let mut manifest: FabushiAppManifestV1 =
                            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
                        manifest.capabilities.required.push("ui.haptics".to_string());
                        fs::write(
                            &manifest_path,
                            serde_json::to_vec_pretty(&manifest).unwrap(),
                        )
                        .unwrap();

                        // 2a. miniapp_repo_diff (local project_dir vs cloud rev-001).
                        let local_diff = HermesToolExecutor::execute(
                            "miniapp_repo_diff",
                            json!({
                                "app_id": &app_id,
                                "from_rev_id": "rev-001",
                                "project_dir": &project_dir
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(local_diff.success, "local diff failed: {}", local_diff.output);
                        let ld = local_diff.structured.unwrap();
                        assert_eq!(ld["mode"], "localVsBaseline");
                        assert_eq!(ld["requiresPermissionApproval"], true);
                        assert!(
                            ld["addedCapabilities"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|v| v == "ui.haptics")
                        );
                        assert!(!ld["suggestedReleaseNotes"].as_str().unwrap().is_empty());

                        // 2b. miniapp_repo_diff (cloud revision-to-revision).
                        let cloud_diff = HermesToolExecutor::execute(
                            "miniapp_repo_diff",
                            json!({
                                "app_id": &app_id,
                                "from_rev_id": "rev-001",
                                "to_rev_id": "rev-002"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(cloud_diff.success, "cloud diff failed: {}", cloud_diff.output);
                        let cd = cloud_diff.structured.unwrap();
                        assert_eq!(cd["mode"], "cloudRevisions");
                        assert_eq!(cd["totalAdded"], 2);
                        assert_eq!(cd["requiresPermissionApproval"], true);

                        // 3a. miniapp_repo_checkpoint (commit to cloud + local Git).
                        let commit_res = HermesToolExecutor::execute(
                            "miniapp_repo_checkpoint",
                            json!({
                                "action": "commit",
                                "app_id": &app_id,
                                "project_dir": &project_dir,
                                "expected_parent_rev_id": "rev-001",
                                "message": "feat: add bell chime and haptics",
                                "upserts": [
                                    { "path": "ui/web/index.html", "text_content": "<h1>Zen v2</h1>" }
                                ],
                                "deletes": ["ui/web/legacy.js"],
                                "costCredits": 0
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(commit_res.success, "commit failed: {}", commit_res.output);
                        let commit_data = commit_res.structured.unwrap();
                        assert_eq!(commit_data["cloudCommit"]["revision"]["revId"], "rev-002");
                        {
                            let received = bridge.commits_received.lock().unwrap();
                            assert_eq!(received.len(), 1);
                            assert_eq!(received[0].1.author_kind, MiniAppRepoAuthorKind::Bot);
                            assert_eq!(received[0].1.deletes, vec!["ui/web/legacy.js"]);
                        }

                        // 3b. miniapp_repo_checkpoint (non-destructive cloud revert).
                        let revert_cloud = HermesToolExecutor::execute(
                            "miniapp_repo_checkpoint",
                            json!({
                                "action": "revert",
                                "app_id": &app_id,
                                "target_rev_id": "rev-001",
                                "message": "revert: rollback broken edit"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(
                            revert_cloud.success,
                            "cloud revert failed: {}",
                            revert_cloud.output
                        );
                        assert_eq!(
                            revert_cloud.structured.unwrap()["cloudRevert"]["revision"]["revId"],
                            "rev-003"
                        );
                        assert_eq!(bridge.reverts_received.lock().unwrap().len(), 1);

                        // 3c. Local Git revert if git was available during scaffold.
                        if let Some(first_sha) = initial_local_commits
                            .first()
                            .and_then(|c| c.get("commitId"))
                            .and_then(Value::as_str)
                        {
                            let revert_local = HermesToolExecutor::execute(
                                "miniapp_repo_checkpoint",
                                json!({
                                    "action": "revert",
                                    "project_dir": &project_dir,
                                    "target_rev_id": first_sha
                                }),
                                &ctx,
                            )
                            .await;
                            assert!(
                                revert_local.success,
                                "local git revert failed: {}",
                                revert_local.output
                            );
                            let restored_html = fs::read_to_string(&html_path).unwrap();
                            assert!(
                                !restored_html.contains("v2 bell"),
                                "local revert must restore initial HTML"
                            );
                        }

                        // 4. miniapp_bump_version (local + cloud SemVer bump & notes).
                        let bump_res = HermesToolExecutor::execute(
                            "miniapp_bump_version",
                            json!({
                                "app_id": &app_id,
                                "project_dir": &project_dir,
                                "bump": "minor",
                                "release_notes": "Added bell sound and haptic feedback."
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(bump_res.success, "bump failed: {}", bump_res.output);
                        let bump_data = bump_res.structured.unwrap();
                        assert_eq!(bump_data["previousVersion"], "0.1.0");
                        assert_eq!(bump_data["newVersion"], "0.2.0");
                        assert_eq!(
                            bump_data["releaseNotes"],
                            "Added bell sound and haptic feedback."
                        );
                        assert_eq!(bridge.bumps_received.lock().unwrap().len(), 1);
                        let on_disk_manifest: FabushiAppManifestV1 =
                            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
                        assert_eq!(on_disk_manifest.version, "0.2.0");
                        assert_eq!(
                            on_disk_manifest
                                .listing
                                .as_ref()
                                .and_then(|l| l.release_notes.as_deref()),
                            Some("Added bell sound and haptic feedback.")
                        );

                        // Reject version regression locally.
                        let bad_bump = HermesToolExecutor::execute(
                            "miniapp_bump_version",
                            json!({
                                "project_dir": &project_dir,
                                "explicit_version": "0.1.5"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(!bad_bump.success, "version regression must fail closed");
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_channels_fork_and_github_sync_roundtrip() {
        let tmp = TempDir::new().expect("tempdir");
        let (bridge, _prompts, _calls, ctx) = make_test_env(&tmp);
        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        let scaf = HermesToolExecutor::execute(
                            "miniapp_scaffold_project",
                            json!({
                                "slug": "zen-timer",
                                "name": "Zen Timer",
                                "description": "Calm meditation and interval focus timer.",
                                "category": "productivity"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(scaf.success);
                        let scaf_data = scaf.structured.unwrap();
                        let project_dir = scaf_data["projectDir"].as_str().unwrap().to_string();
                        let app_id = scaf_data["appId"].as_str().unwrap().to_string();

                        // 5. miniapp_manage_channels: promote beta -> stable, then instant rollback.
                        let beta_res = HermesToolExecutor::execute(
                            "miniapp_manage_channels",
                            json!({
                                "app_id": &app_id,
                                "channel": "beta",
                                "version": "0.2.0",
                                "reason": "Open beta testing"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(beta_res.success, "beta promote failed: {}", beta_res.output);
                        assert_eq!(beta_res.structured.unwrap()["activeVersion"], "0.2.0");

                        let rollback_res = HermesToolExecutor::execute(
                            "miniapp_manage_channels",
                            json!({
                                "app_id": &app_id,
                                "channel": "stable",
                                "version": "0.1.0",
                                "reason": "Instant zero-re-review rollback"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(rollback_res.success, "rollback failed: {}", rollback_res.output);
                        assert_eq!(rollback_res.structured.unwrap()["activeVersion"], "0.1.0");
                        assert_eq!(bridge.channel_updates_received.lock().unwrap().len(), 2);

                        // Invalid SemVer / invalid channel rejected upfront.
                        let bad_ch = HermesToolExecutor::execute(
                            "miniapp_manage_channels",
                            json!({
                                "app_id": &app_id,
                                "channel": "canary",
                                "version": "0.1.0"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(!bad_ch.success);
                        let bad_ver = HermesToolExecutor::execute(
                            "miniapp_manage_channels",
                            json!({
                                "app_id": &app_id,
                                "channel": "stable",
                                "version": "not-a-semver"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(!bad_ver.success);

                        // 6. miniapp_fork_app with pull_to_local=true.
                        let fork_res = HermesToolExecutor::execute(
                            "miniapp_fork_app",
                            json!({
                                "app_id": &app_id,
                                "new_slug": "zen-timer-pro",
                                "new_name": "Zen Timer Pro",
                                "pull_to_local": true
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(fork_res.success, "fork failed: {}", fork_res.output);
                        let fd = fork_res.structured.unwrap();
                        assert_eq!(fd["newAppId"], "community.fabushi-studio.zen-timer-pro");
                        assert_eq!(fd["forkedFrom"]["appId"], app_id);
                        let pulled_dir = fd["localProjectDir"].as_str().expect("localProjectDir");
                        assert!(Path::new(pulled_dir).join(MANIFEST_PATH).is_file());
                        assert_eq!(bridge.forks_received.lock().unwrap().len(), 1);

                        // Invalid slug rejected upfront.
                        let bad_fork = HermesToolExecutor::execute(
                            "miniapp_fork_app",
                            json!({
                                "app_id": &app_id,
                                "new_slug": "../escape"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(!bad_fork.success);

                        // 7. miniapp_github_sync rejects SSRF / non-GitHub / credentialed URLs.
                        for bad_url in [
                            "http://127.0.0.1/org/repo",
                            "https://evil.example.com/org/repo",
                            "https://user:token@github.com/org/repo",
                        ] {
                            let bad_gh = HermesToolExecutor::execute(
                                "miniapp_github_sync",
                                json!({
                                    "app_id": &app_id,
                                    "repository_url": bad_url
                                }),
                                &ctx,
                            )
                            .await;
                            assert!(!bad_gh.success, "must reject unsafe GitHub URL {bad_url}");
                        }

                        // Valid GitHub link + allow_remix + workflow generation.
                        let gh_res = HermesToolExecutor::execute(
                            "miniapp_github_sync",
                            json!({
                                "app_id": &app_id,
                                "repository_url": "https://github.com/fabushi-labs/zen-timer",
                                "allow_remix": true,
                                "project_dir": &project_dir,
                                "generate_workflow": true
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(gh_res.success, "github sync failed: {}", gh_res.output);
                        let gd = gh_res.structured.unwrap();
                        assert_eq!(gd["allowRemix"], true);
                        assert_eq!(gd["repositoryUrl"], "https://github.com/fabushi-labs/zen-timer");
                        let wf_path = gd["workflowPath"].as_str().expect("workflowPath");
                        let wf_content = fs::read_to_string(wf_path).expect("read workflow");
                        assert!(wf_content.contains("fabushi app preflight"));
                        assert!(wf_content.contains("fabushi app publish"));
                        assert_eq!(bridge.github_updates_received.lock().unwrap().len(), 1);
                    })
                    .await;
            })
            .await;
    }

    #[tokio::test]
    async fn miniapp_upgrade_submission_uses_diff_aware_official_ai_review_and_channels() {
        let tmp = TempDir::new().expect("tempdir");
        let (bridge, captured_prompts, driver_calls, ctx) = make_test_env(&tmp);
        let studio_root = tmp.path().join("miniapp-studio");
        let keys_dir = tmp.path().join("keys");

        TEST_STUDIO_ROOT_OVERRIDE
            .scope(studio_root, async {
                TEST_KEYS_DIR_OVERRIDE
                    .scope(keys_dir, async {
                        // 1. Scaffold v0.1.0 and seed cloud repo baseline at rev-001.
                        let scaf = HermesToolExecutor::execute(
                            "miniapp_scaffold_project",
                            json!({
                                "slug": "zen-timer",
                                "name": "Zen Timer",
                                "description": "Calm meditation and interval focus timer.",
                                "category": "productivity"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(scaf.success);
                        let scaf_data = scaf.structured.unwrap();
                        let project_dir = scaf_data["projectDir"].as_str().unwrap().to_string();
                        let app_id = scaf_data["appId"].as_str().unwrap().to_string();
                        bridge.seed_tree_from_dir(&app_id, "rev-001", Path::new(&project_dir));

                        // 2. Make an upgrade edit and bump to v0.2.0.
                        let html_path = Path::new(&project_dir).join("ui/web/index.html");
                        let orig_html = fs::read_to_string(&html_path).unwrap();
                        fs::write(
                            &html_path,
                            format!("{orig_html}\n<section id=\"chime\">Chime</section>\n"),
                        )
                        .unwrap();
                        let bump = HermesToolExecutor::execute(
                            "miniapp_bump_version",
                            json!({
                                "project_dir": &project_dir,
                                "bump": "minor",
                                "release_notes": "Add meditation bell chime"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(bump.success, "bump failed: {}", bump.output);

                        // 3. Prepare upgrade submission with source_rev_id + beta channel.
                        let prep = HermesToolExecutor::execute(
                            "miniapp_prepare_submission",
                            json!({
                                "kind": "fappBundle",
                                "target": &project_dir,
                                "source_rev_id": "rev-002",
                                "channel": "beta"
                            }),
                            &ctx,
                        )
                        .await;
                        assert!(prep.success, "prepare failed: {}", prep.output);
                        let prep_data = prep.structured.unwrap();
                        let draft_id = prep_data["draftId"].as_str().unwrap().to_string();
                        assert_eq!(prep_data["sourceRevId"], "rev-002");
                        assert_eq!(prep_data["channel"], "beta");
                        assert_eq!(prep_data["upgradeDiffAvailable"], true);

                        // 4a. Declining explicit human consent MUST still spend 0 AI tokens!
                        bridge.auto_confirm_consent.store(false, Ordering::SeqCst);
                        let declined = HermesToolExecutor::execute(
                            "miniapp_request_official_review",
                            json!({ "draft_id": &draft_id }),
                            &ctx,
                        )
                        .await;
                        assert!(declined.success);
                        assert_eq!(declined.structured.unwrap()["approvedByUser"], false);
                        assert_eq!(driver_calls.load(Ordering::SeqCst), 0);

                        // 4b. Confirming explicit human consent triggers diff-aware Official AI Review!
                        bridge.auto_confirm_consent.store(true, Ordering::SeqCst);
                        let rev = HermesToolExecutor::execute(
                            "miniapp_request_official_review",
                            json!({ "draft_id": &draft_id }),
                            &ctx,
                        )
                        .await;
                        assert!(rev.success, "diff-aware review failed: {}", rev.output);
                        let rev_data = rev.structured.unwrap();
                        assert_eq!(rev_data["canPublish"], true);
                        assert_eq!(rev_data["reviewMode"], "diffAwareUpgrade");
                        assert_eq!(bridge.consent_requests.load(Ordering::SeqCst), 2);
                        assert_eq!(driver_calls.load(Ordering::SeqCst), 1);
                        let prompt = captured_prompts.lock().unwrap()[0].clone();
                        assert!(
                            prompt.contains("reviewMode: diffAwareUpgrade"),
                            "diff-aware prompt must be sent to isolated review driver"
                        );
                        assert!(prompt.contains("UNTRUSTED UPGRADE DIFFS:"));
                        assert!(prompt.contains("ui/web/index.html"));

                        // 5. Publish approved upgrade carries source_rev_id, channel, and upgrade_diff_summary!
                        let pub_res = HermesToolExecutor::execute(
                            "miniapp_publish_submission",
                            json!({ "draft_id": &draft_id }),
                            &ctx,
                        )
                        .await;
                        assert!(pub_res.success, "publish failed: {}", pub_res.output);
                        let pub_data = pub_res.structured.unwrap();
                        assert_eq!(pub_data["sourceRevId"], "rev-002");
                        assert_eq!(pub_data["channel"], "beta");

                        let submitted = bridge.submitted_requests.lock().unwrap();
                        assert_eq!(submitted.len(), 1);
                        assert_eq!(submitted[0].source_rev_id.as_deref(), Some("rev-002"));
                        assert_eq!(submitted[0].channel.as_deref(), Some("beta"));
                        let diff_summary = submitted[0]
                            .upgrade_diff_summary
                            .as_ref()
                            .expect("upgrade_diff_summary");
                        assert_eq!(diff_summary.previous_version, "0.1.0");
                        assert!(
                            diff_summary
                                .changed_files
                                .iter()
                                .any(|f| f == "ui/web/index.html")
                        );
                    })
                    .await;
            })
            .await;
    }
}
