use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Hard ceiling (16 MiB) for single-call `read_file` to prevent OOM on huge files/logs.
pub(crate) const MAX_READ_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum backtracking steps allowed per line in `MiniRegex` to prevent ReDoS CPU stalls.
pub(crate) const MAX_REGEX_BACKTRACK_STEPS: usize = 50_000;

fn read_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, String> {
    let meta =
        fs::metadata(path).map_err(|e| format!("Failed to stat '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Path '{}' is not a regular file", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "File '{}' is too large ({} bytes, limit {} bytes / {} MiB); refusing to read entire file into memory",
            path.display(),
            meta.len(),
            max_bytes,
            max_bytes / (1024 * 1024)
        ));
    }
    let file =
        fs::File::open(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(256 * 1024));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "File '{}' exceeded maximum read size limit ({} bytes / {} MiB)",
            path.display(),
            max_bytes,
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(bytes)
}

/// Atomically writes `bytes` to `target` by creating a sibling temporary file in the same
/// directory, flushing & syncing it to disk, preserving existing file permissions when present,
/// and atomically renaming it over `target`.
pub(crate) fn atomic_write_file(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let existing_perms = fs::metadata(target).ok().map(|m| m.permissions());
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
        format!(
            "Failed to create temporary sibling file in '{}': {e}",
            parent.display()
        )
    })?;
    tmp.write_all(bytes).map_err(|e| {
        format!(
            "Failed writing temporary file for '{}': {e}",
            target.display()
        )
    })?;
    tmp.as_file().sync_all().map_err(|e| {
        format!(
            "Failed syncing temporary file for '{}': {e}",
            target.display()
        )
    })?;
    if let Some(perms) = existing_perms {
        if let Err(e) = fs::set_permissions(tmp.path(), perms) {
            tracing::warn!(
                path = %target.display(),
                error = %e,
                "Failed to restore original permissions on atomic write temp file"
            );
        }
    }
    tmp.persist(target).map_err(|e| {
        format!(
            "Failed atomically renaming into '{}': {}",
            target.display(),
            e.error
        )
    })?;
    Ok(())
}

use super::security::scan_content_for_injection;
use super::toolsets::{HermesToolContext, HermesToolResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSnapshotEntry {
    pub path: PathBuf,
    pub existed_before: bool,
    pub original_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpoint {
    pub session_id: String,
    pub turn_index: u64,
    pub entries: Vec<FileSnapshotEntry>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointSummary {
    pub session_id: String,
    pub turn_index: u64,
    pub file_count: usize,
    pub files: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub session_id: String,
    pub turn_index: u64,
    pub restored_files: Vec<String>,
    pub deleted_files: Vec<String>,
}

/// Automatically snapshots file contents (or marks non-existent newly created files)
/// before `write_file` / `patch` edits so `/rollback` / `rollback_turn` can atomically revert.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct FileCheckpointManager {
    checkpoints: HashMap<String, Vec<TurnCheckpoint>>,
}

impl FileCheckpointManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Captures the pre-edit snapshot for `path` on `(session_id, turn_index)`.
    /// Subsequent edits to the same file within the same turn keep the original pre-turn state.
    pub fn snapshot_before_edit(
        &mut self,
        session_id: &str,
        turn_index: u64,
        path: &Path,
    ) -> Result<Option<Vec<u8>>, String> {
        let turns = self.checkpoints.entry(session_id.to_string()).or_default();
        let turn_pos = match turns.iter().position(|t| t.turn_index == turn_index) {
            Some(pos) => pos,
            None => {
                turns.push(TurnCheckpoint {
                    session_id: session_id.to_string(),
                    turn_index,
                    entries: Vec::new(),
                    created_at: Utc::now(),
                });
                turns.len() - 1
            }
        };
        let turn_cp = &mut turns[turn_pos];

        if let Some(existing) = turn_cp.entries.iter().find(|e| e.path == path) {
            return Ok(existing.original_bytes.clone());
        }

        let (existed_before, original_bytes) = if path.exists() {
            let bytes = fs::read(path)
                .map_err(|e| format!("Failed to snapshot '{}': {e}", path.display()))?;
            (true, Some(bytes))
        } else {
            (false, None)
        };

        turn_cp.entries.push(FileSnapshotEntry {
            path: path.to_path_buf(),
            existed_before,
            original_bytes: original_bytes.clone(),
        });

        Ok(original_bytes)
    }

    /// Atomically restores modified files and deletes newly created files for `turn_index`
    /// (or the most recent checkpointed turn if `turn_index` is `None`).
    pub fn rollback_turn(
        &mut self,
        session_id: &str,
        turn_index: Option<u64>,
    ) -> Result<RollbackReport, String> {
        let turns = self
            .checkpoints
            .get_mut(session_id)
            .ok_or_else(|| format!("No file checkpoints recorded for session '{session_id}'"))?;

        if turns.is_empty() {
            return Err(format!(
                "No file checkpoints remaining to roll back for session '{session_id}'"
            ));
        }

        let pos = match turn_index {
            Some(idx) => turns
                .iter()
                .rposition(|t| t.turn_index == idx)
                .ok_or_else(|| format!("No checkpoint found for turn {idx}"))?,
            None => turns.len() - 1,
        };

        let turn_cp = turns.remove(pos);
        let mut restored_files = Vec::new();
        let mut deleted_files = Vec::new();

        for entry in turn_cp.entries.into_iter().rev() {
            if entry.existed_before {
                if let Some(parent) = entry.path.parent() {
                    if !parent.as_os_str().is_empty() {
                        fs::create_dir_all(parent).map_err(|e| {
                            format!(
                                "Failed to recreate parent directory '{}' during rollback: {e}",
                                parent.display()
                            )
                        })?;
                    }
                }
                let bytes = entry.original_bytes.unwrap_or_default();
                fs::write(&entry.path, &bytes)
                    .map_err(|e| format!("Failed to restore '{}': {e}", entry.path.display()))?;
                restored_files.push(entry.path.display().to_string());
            } else {
                if entry.path.exists() {
                    fs::remove_file(&entry.path).map_err(|e| {
                        format!(
                            "Failed to remove created file '{}': {e}",
                            entry.path.display()
                        )
                    })?;
                }
                deleted_files.push(entry.path.display().to_string());
            }
        }

        Ok(RollbackReport {
            session_id: session_id.to_string(),
            turn_index: turn_cp.turn_index,
            restored_files,
            deleted_files,
        })
    }

    pub fn list_checkpoints(&self, session_id: &str) -> Vec<TurnCheckpointSummary> {
        self.checkpoints
            .get(session_id)
            .map(|turns| {
                turns
                    .iter()
                    .map(|t| TurnCheckpointSummary {
                        session_id: t.session_id.clone(),
                        turn_index: t.turn_index,
                        file_count: t.entries.len(),
                        files: t
                            .entries
                            .iter()
                            .map(|e| e.path.display().to_string())
                            .collect(),
                        created_at: t.created_at,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

impl TodoStatus {
    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "in_progress" | "active" => Some(Self::InProgress),
            "completed" | "done" => Some(Self::Completed),
            "cancelled" | "canceled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
    pub priority: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub step_number: usize,
    pub description: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanSpec {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub steps: Vec<PlanStep>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct TodoStore {
    pub by_session: HashMap<String, Vec<TodoItem>>,
    pub plans_by_session: HashMap<String, Vec<PlanSpec>>,
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }
}

pub async fn execute_file_tool(
    name: &str,
    args: Value,
    ctx: &HermesToolContext,
) -> HermesToolResult {
    match name {
        "read_file" => tool_read_file(args, ctx),
        "write_file" => tool_write_file(args, ctx).await,
        "patch" => tool_patch(args, ctx).await,
        "search_files" => tool_search_files(args, ctx),
        "list_dir" => tool_list_dir(args, ctx),
        "workspace_rollback" => tool_workspace_rollback(args, ctx),
        "todo_write" => tool_todo_write(args, ctx),
        "todo_read" => tool_todo_read(ctx),
        "plan_create" => tool_plan_create(args, ctx),
        _ => HermesToolResult::err(name, format!("Unknown file/workspace tool '{name}'")),
    }
}

fn validate_ctx_path(raw: &str, ctx: &HermesToolContext) -> Result<PathBuf, String> {
    let sec = ctx
        .security
        .read()
        .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
    sec.validate_path(Path::new(raw))
}

fn validate_ctx_read_path(raw: &str, ctx: &HermesToolContext) -> Result<PathBuf, String> {
    let sec = ctx
        .security
        .read()
        .map_err(|_| "SecurityEngine lock poisoned".to_string())?;
    sec.validate_read_path(Path::new(raw))
}

async fn check_external_write_approval(
    tool_name: &str,
    resolved: &Path,
    ctx: &HermesToolContext,
) -> Result<Option<HermesToolResult>, String> {
    let needs_approval = ctx
        .security
        .read()
        .map(|sec| sec.requires_approval_for_write_path(resolved))
        .unwrap_or(false);
    if !needs_approval {
        return Ok(None);
    }
    let path_str = resolved.display().to_string();
    let detailed = super::security::DetailedRiskAssessment {
        assessment: super::security::RiskAssessment::Caution,
        rule_id: Some("caution_external_file_write".to_string()),
        category: Some("filesystem".to_string()),
        reason: Some(format!(
            "Write outside workspace roots requires user approval: {path_str}"
        )),
    };
    let parent_dir = resolved.parent().map(|p| p.display().to_string());
    super::approval_gate::require_live_tool_approval(
        tool_name,
        &path_str,
        &detailed,
        parent_dir.as_deref(),
        ctx,
    )
    .await
}

fn is_probably_binary(bytes: &[u8]) -> bool {
    let sample_len = bytes.len().min(8192);
    let sample = &bytes[..sample_len];
    if sample.contains(&0u8) {
        return true;
    }
    std::str::from_utf8(bytes).is_err()
}

fn tool_read_file(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_path) = args.get("path").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("read_file", "Missing required 'path' parameter");
    };
    let resolved = match validate_ctx_read_path(raw_path, ctx) {
        Ok(p) => p,
        Err(e) => return HermesToolResult::err("read_file", e),
    };
    let bytes = match read_file_bounded(&resolved, MAX_READ_FILE_BYTES) {
        Ok(b) => b,
        Err(e) => return HermesToolResult::err("read_file", e),
    };
    if is_probably_binary(&bytes) {
        return HermesToolResult::ok(
            "read_file",
            format!(
                "[Binary file '{}' ({} bytes) — textual display skipped]",
                resolved.display(),
                bytes.len()
            ),
            Some(json!({
                "path": resolved.display().to_string(),
                "binary": true,
                "byte_len": bytes.len(),
            })),
        );
    }

    let raw_text = String::from_utf8_lossy(&bytes).into_owned();
    let scan = scan_content_for_injection(&raw_text);
    let is_env_file = resolved
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == ".env" || n.starts_with(".env."));
    let display_text = if is_env_file || scan.secrets_detected > 0 {
        scan.sanitized_text.clone()
    } else {
        raw_text
    };

    let all_lines: Vec<&str> = display_text.lines().collect();
    let total_lines = all_lines.len();
    let start_line = args
        .get("start_line")
        .or_else(|| args.get("offset"))
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1) as usize;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(400)
        .max(1) as usize;
    let raw_end_line = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    if let Some(raw_end) = raw_end_line {
        if raw_end < start_line {
            return HermesToolResult::err(
                "read_file",
                format!(
                    "Invalid line range: end_line ({raw_end}) cannot be less than start_line ({start_line})"
                ),
            );
        }
    }
    let end_line = raw_end_line
        .map(|v| v.min(total_lines))
        .unwrap_or_else(|| (start_line.saturating_add(limit).saturating_sub(1)).min(total_lines));
    let with_line_numbers = args
        .get("with_line_numbers")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let mut out = String::new();
    let non_secret_injections: Vec<_> = scan
        .findings
        .iter()
        .filter(|f| f.rule_id != "secret_exposure")
        .collect();
    if !non_secret_injections.is_empty() {
        out.push_str(&format!(
            "[SECURITY NOTICE: {} potential prompt-injection pattern(s) detected in file content]\n",
            non_secret_injections.len()
        ));
    }

    if start_line <= total_lines && total_lines > 0 {
        let slice = &all_lines[(start_line - 1)..end_line.max(start_line - 1)];
        for (idx, line) in slice.iter().enumerate() {
            let line_no = start_line + idx;
            if with_line_numbers {
                out.push_str(&format!("{line_no:>5} | {line}\n"));
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    HermesToolResult::ok(
        "read_file",
        out,
        Some(json!({
            "path": resolved.display().to_string(),
            "total_lines": total_lines,
            "start_line": start_line,
            "end_line": end_line,
            "secrets_redacted": scan.secrets_detected,
            "injection_flagged": !non_secret_injections.is_empty(),
        })),
    )
}

async fn snapshot_and_record(resolved: &Path, ctx: &HermesToolContext) -> Result<(), String> {
    let orig = {
        let mut mgr = ctx
            .checkpoints
            .lock()
            .map_err(|_| "FileCheckpointManager lock poisoned".to_string())?;
        mgr.snapshot_before_edit(&ctx.session_id, ctx.turn_index, resolved)?
    };
    if let Some(bridge) = &ctx.state_bridge {
        let path_str = resolved.display().to_string();
        let _ = bridge
            .record_checkpoint(&ctx.session_id, ctx.turn_index, &path_str, orig.as_deref())
            .await;
    }
    Ok(())
}

async fn tool_write_file(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_path) = args.get("path").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("write_file", "Missing required 'path' parameter");
    };
    let Some(content) = args.get("content").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("write_file", "Missing required 'content' parameter");
    };
    let append = args
        .get("append")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let resolved = match validate_ctx_path(raw_path, ctx) {
        Ok(p) => p,
        Err(e) => return HermesToolResult::err("write_file", e),
    };
    match check_external_write_approval("write_file", &resolved, ctx).await {
        Ok(Some(prompt_res)) => return prompt_res,
        Ok(None) => {}
        Err(denied) => return HermesToolResult::err("write_file", denied),
    }

    if let Err(e) = snapshot_and_record(&resolved, ctx).await {
        return HermesToolResult::err("write_file", e);
    }

    if let Some(parent) = resolved.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return HermesToolResult::err(
                "write_file",
                format!("Failed to create parent directories: {e}"),
            );
        }
    }

    let final_bytes = if append && resolved.exists() {
        let mut existing = match read_file_bounded(&resolved, MAX_READ_FILE_BYTES) {
            Ok(b) => b,
            Err(e) => return HermesToolResult::err("write_file", e),
        };
        existing.extend_from_slice(content.as_bytes());
        existing
    } else {
        content.as_bytes().to_vec()
    };

    if let Err(e) = atomic_write_file(&resolved, &final_bytes) {
        return HermesToolResult::err("write_file", e);
    }

    let allow_format = args
        .get("auto_format")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let post = run_opencode_post_edit_hooks(&resolved, ctx, allow_format).await;
    let mut output_msg = format!(
        "Wrote {} bytes to '{}' (turn {} checkpoint recorded)",
        final_bytes.len(),
        resolved.display(),
        ctx.turn_index
    );
    if let Some(ref diag_block) = post.diagnostics_block {
        output_msg.push('\n');
        output_msg.push_str(diag_block);
    }

    HermesToolResult::ok(
        "write_file",
        output_msg,
        Some(json!({
            "path": resolved.display().to_string(),
            "bytes_written": final_bytes.len(),
            "turn_index": ctx.turn_index,
            "diagnostics": post.diagnostics,
            "formatter": post.format_outcome,
            "snapshot_tree": post.snapshot_tree,
        })),
    )
}

const SHARED_LSP_IDLE_TTL_MS: u64 = 180_000;
const MAX_CACHED_SNAPSHOT_ENGINES: usize = 32;

static SHARED_LSP_MANAGER: OnceLock<Arc<tokio::sync::Mutex<crate::opencode::lsp::LspManager>>> =
    OnceLock::new();
static SHARED_LSP_LAST_USED_MS: AtomicU64 = AtomicU64::new(0);
static SHARED_LSP_REAPER_ACTIVE: AtomicBool = AtomicBool::new(false);

type SnapshotEngineCache =
    Mutex<HashMap<PathBuf, Arc<crate::opencode::snapshot::ShadowSnapshotEngine>>>;
static SHARED_SNAPSHOT_ENGINES: OnceLock<SnapshotEngineCache> = OnceLock::new();

fn shared_lsp_manager() -> Arc<tokio::sync::Mutex<crate::opencode::lsp::LspManager>> {
    Arc::clone(
        SHARED_LSP_MANAGER
            .get_or_init(|| Arc::new(tokio::sync::Mutex::new(crate::opencode::lsp::LspManager::new()))),
    )
}

fn current_unix_ms() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

/// Explicitly shuts down all cached stdio LSP servers managed by the file post-edit hook.
pub async fn shutdown_shared_lsp_manager() {
    if let Some(mgr_arc) = SHARED_LSP_MANAGER.get() {
        let mgr = mgr_arc.lock().await;
        mgr.shutdown_all().await;
    }
    SHARED_LSP_LAST_USED_MS.store(0, Ordering::Relaxed);
}

fn spawn_shared_lsp_idle_reaper() {
    if SHARED_LSP_REAPER_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        SHARED_LSP_REAPER_ACTIVE.store(false, Ordering::Release);
        return;
    };
    handle.spawn(async move {
        struct ReaperActiveGuard;
        impl Drop for ReaperActiveGuard {
            fn drop(&mut self) {
                SHARED_LSP_REAPER_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _guard = ReaperActiveGuard;
        loop {
            let last_ms = SHARED_LSP_LAST_USED_MS.load(Ordering::Acquire);
            if last_ms == 0 {
                break;
            }
            let now_ms = current_unix_ms();
            let elapsed = now_ms.saturating_sub(last_ms);
            if elapsed < SHARED_LSP_IDLE_TTL_MS {
                let remaining = SHARED_LSP_IDLE_TTL_MS.saturating_sub(elapsed);
                tokio::time::sleep(std::time::Duration::from_millis(remaining.max(100))).await;
                continue;
            }
            if let Some(mgr_arc) = SHARED_LSP_MANAGER.get() {
                let mgr = mgr_arc.lock().await;
                let recheck_last = SHARED_LSP_LAST_USED_MS.load(Ordering::Acquire);
                if recheck_last > 0
                    && current_unix_ms().saturating_sub(recheck_last) >= SHARED_LSP_IDLE_TTL_MS
                {
                    mgr.shutdown_all().await;
                    SHARED_LSP_LAST_USED_MS.store(0, Ordering::Release);
                    break;
                }
            } else {
                break;
            }
        }
    });
}

fn shared_snapshot_engine(
    workspace_root: &Path,
) -> Arc<crate::opencode::snapshot::ShadowSnapshotEngine> {
    let canon = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let cache = SHARED_SNAPSHOT_ENGINES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut guard) = cache.lock() {
        if let Some(existing) = guard.get(&canon) {
            return Arc::clone(existing);
        }
        if guard.len() >= MAX_CACHED_SNAPSHOT_ENGINES {
            if let Some(evict_key) = guard.keys().next().cloned() {
                guard.remove(&evict_key);
            }
        }
        let shadow_root = std::env::temp_dir().join("fabushi_opencode_snapshots");
        let engine = Arc::new(crate::opencode::snapshot::ShadowSnapshotEngine::new(
            shadow_root,
            "hermes_tools",
            &canon,
        ));
        guard.insert(canon, Arc::clone(&engine));
        return engine;
    }
    let shadow_root = std::env::temp_dir().join("fabushi_opencode_snapshots");
    Arc::new(crate::opencode::snapshot::ShadowSnapshotEngine::new(
        shadow_root,
        "hermes_tools",
        &canon,
    ))
}

struct PostEditHookOutput {
    format_outcome: crate::opencode::formatter::FormatOutcome,
    diagnostics: Vec<crate::opencode::lsp::LspDiagnostic>,
    diagnostics_block: Option<String>,
    snapshot_tree: Option<String>,
}

/// Runs OpenCode post-edit hooks (`OC-F20` shadow snapshot capture, `OC-F25` fail-soft
/// auto-formatter & stdio JSON-RPC LSP diagnostics injection) after `write_file` / `patch`.
async fn run_opencode_post_edit_hooks(
    resolved: &Path,
    ctx: &HermesToolContext,
    allow_format: bool,
) -> PostEditHookOutput {
    let format_outcome = if allow_format {
        crate::opencode::formatter::AutoFormatter::new()
            .format_file(resolved)
            .await
    } else {
        crate::opencode::formatter::FormatOutcome::Skipped {
            reason: "auto_format disabled for edit".to_string(),
        }
    };

    let diagnostics = {
        let mgr_arc = shared_lsp_manager();
        let now_ms = current_unix_ms();
        let prev_ms = SHARED_LSP_LAST_USED_MS.load(Ordering::Acquire);
        let mgr = mgr_arc.lock().await;
        if prev_ms > 0 && now_ms.saturating_sub(prev_ms) >= SHARED_LSP_IDLE_TTL_MS {
            mgr.shutdown_all().await;
        }
        if mgr
            .spec_for_file(resolved)
            .is_some_and(|spec| spec.matches_workspace_root(&ctx.workspace_root))
        {
            SHARED_LSP_LAST_USED_MS.store(now_ms, Ordering::Release);
            let content_after = tokio::fs::read_to_string(resolved)
                .await
                .unwrap_or_default();
            let diags = mgr
                .diagnostics_for_file(&ctx.workspace_root, resolved, &content_after)
                .await;
            SHARED_LSP_LAST_USED_MS.store(current_unix_ms(), Ordering::Release);
            drop(mgr);
            spawn_shared_lsp_idle_reaper();
            diags
        } else {
            Vec::new()
        }
    };
    let diagnostics_block =
        crate::opencode::lsp::format_diagnostics_for_tool_result(resolved, &diagnostics);

    let ws_root = ctx.workspace_root.clone();
    let snapshot_tree = tokio::task::spawn_blocking(move || {
        let snapshot_engine = shared_snapshot_engine(&ws_root);
        snapshot_engine.capture().ok().and_then(|cap| cap.tree_id)
    })
    .await
    .ok()
    .flatten();

    PostEditHookOutput {
        format_outcome,
        diagnostics,
        diagnostics_block,
        snapshot_tree,
    }
}

async fn tool_patch(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(raw_path) = args.get("path").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("patch", "Missing required 'path' parameter");
    };
    let resolved = match validate_ctx_path(raw_path, ctx) {
        Ok(p) => p,
        Err(e) => return HermesToolResult::err("patch", e),
    };
    match check_external_write_approval("patch", &resolved, ctx).await {
        Ok(Some(prompt_res)) => return prompt_res,
        Ok(None) => {}
        Err(denied) => return HermesToolResult::err("patch", denied),
    }
    let original = match fs::read_to_string(&resolved) {
        Ok(s) => s,
        Err(e) => {
            return HermesToolResult::err(
                "patch",
                format!("Failed to read '{}' for patching: {e}", resolved.display()),
            );
        }
    };

    let replace_all = args
        .get("replace_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let (patched, strategy_used, hunks_applied) =
        if let Some(v4a_text) = args.get("patch").and_then(|v| v.as_str()) {
            match apply_v4a_or_unified_patch(&original, v4a_text) {
                Ok((out, count)) => (out, "v4a_hunk".to_string(), count),
                Err(e) => return HermesToolResult::err("patch", e),
            }
        } else if let Some(edits) = args.get("edits").and_then(|v| v.as_array()) {
            let mut cur = original.clone();
            let mut applied = 0usize;
            let mut last_strat = "exact".to_string();
            for edit in edits {
                let old_t = edit
                    .get("old_text")
                    .or_else(|| edit.get("search"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let new_t = edit
                    .get("new_text")
                    .or_else(|| edit.get("replace"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match apply_fuzzy_search_replace(&cur, old_t, new_t, replace_all) {
                    Ok((next, strat)) => {
                        cur = next;
                        last_strat = strat;
                        applied += 1;
                    }
                    Err(e) => return HermesToolResult::err("patch", e),
                }
            }
            (cur, last_strat, applied)
        } else {
            let old_text = args
                .get("old_text")
                .or_else(|| args.get("search"))
                .and_then(|v| v.as_str());
            let new_text = args
                .get("new_text")
                .or_else(|| args.get("replace"))
                .and_then(|v| v.as_str());
            let (Some(old_t), Some(new_t)) = (old_text, new_text) else {
                return HermesToolResult::err(
                    "patch",
                    "Provide either ('old_text', 'new_text'), 'edits', or 'patch' hunks",
                );
            };
            match apply_fuzzy_search_replace(&original, old_t, new_t, replace_all) {
                Ok((out, strat)) => (out, strat, 1),
                Err(e) => return HermesToolResult::err("patch", e),
            }
        };

    if let Err(e) = snapshot_and_record(&resolved, ctx).await {
        return HermesToolResult::err("patch", e);
    }

    if let Err(e) = atomic_write_file(&resolved, patched.as_bytes()) {
        return HermesToolResult::err("patch", e);
    }

    let allow_format = args
        .get("auto_format")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let post = run_opencode_post_edit_hooks(&resolved, ctx, allow_format).await;
    let mut output_msg = format!(
        "Patched '{}' ({hunks_applied} hunk(s), strategy={strategy_used})",
        resolved.display()
    );
    if let Some(ref diag_block) = post.diagnostics_block {
        output_msg.push('\n');
        output_msg.push_str(diag_block);
    }

    HermesToolResult::ok(
        "patch",
        output_msg,
        Some(json!({
            "path": resolved.display().to_string(),
            "strategy": strategy_used,
            "hunks_applied": hunks_applied,
            "turn_index": ctx.turn_index,
            "diagnostics": post.diagnostics,
            "formatter": post.format_outcome,
            "snapshot_tree": post.snapshot_tree,
        })),
    )
}

/// 4-pass Hermes/V4A fuzzy search-and-replace:
/// 1) Exact match
/// 2) Line-trimmed match
/// 3) Normalized internal whitespace match
/// 4) Unicode punctuation normalization match
pub fn apply_fuzzy_search_replace(
    content: &str,
    search: &str,
    replace: &str,
    replace_all: bool,
) -> Result<(String, String), String> {
    if search.is_empty() {
        return Err("Search block cannot be empty".into());
    }

    // Pass 1: Exact substring match
    let exact_matches = content.match_indices(search).count();
    if exact_matches == 1 || (exact_matches > 1 && replace_all) {
        let updated = if replace_all {
            content.replace(search, replace)
        } else {
            content.replacen(search, replace, 1)
        };
        return Ok((updated, "exact".into()));
    } else if exact_matches > 1 && !replace_all {
        return Err(format!(
            "Ambiguous patch: found {exact_matches} exact matches; provide more context or set replace_all=true"
        ));
    }

    // Line-oriented fuzzy passes
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_nl = content.ends_with('\n');
    let content_lines: Vec<&str> = content.lines().collect();
    let search_lines: Vec<&str> = search.lines().collect();
    if search_lines.is_empty() || search_lines.len() > content_lines.len() {
        return Err("Patch target block not found in file".into());
    }

    for (strat_name, pass) in FuzzyPass::ALL {
        let match_starts = find_non_overlapping_fuzzy_matches(&content_lines, &search_lines, pass);

        if match_starts.len() > 1 && !replace_all {
            return Err(format!(
                "Ambiguous fuzzy patch ({strat_name}): matched {} locations",
                match_starts.len()
            ));
        }

        if !match_starts.is_empty() {
            let replace_lines: Vec<&str> = replace.lines().collect();
            let mut result_lines: Vec<String> = Vec::with_capacity(content_lines.len());
            let window = search_lines.len();
            let mut cur = 0;
            for start in match_starts {
                while cur < start {
                    result_lines.push(content_lines[cur].to_string());
                    cur += 1;
                }
                // Preserve base indentation of the first matched line if replace block lacks it
                let matched_indent: String = content_lines[start]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect();
                let search_first_indent: String = search_lines[0]
                    .chars()
                    .take_while(|c| c.is_whitespace())
                    .collect();

                for (r_idx, r_line) in replace_lines.iter().enumerate() {
                    if r_idx == 0
                        && search_first_indent.is_empty()
                        && !matched_indent.is_empty()
                        && !r_line.starts_with(&matched_indent)
                    {
                        result_lines.push(format!("{matched_indent}{}", r_line.trim_start()));
                    } else {
                        result_lines.push((*r_line).to_string());
                    }
                }
                cur = start + window;
            }
            while cur < content_lines.len() {
                result_lines.push(content_lines[cur].to_string());
                cur += 1;
            }
            let mut out = result_lines.join(newline);
            if had_trailing_nl && !out.ends_with('\n') {
                out.push_str(newline);
            }
            return Ok((out, strat_name.into()));
        }
    }

    Err("Patch search block did not match any region in the target file (even after fuzzy whitespace/unicode passes)".into())
}

#[derive(Clone, Copy)]
enum FuzzyPass {
    LineTrimmed,
    WhitespaceNormalized,
    UnicodeNormalized,
}

impl FuzzyPass {
    const ALL: [(&'static str, Self); 3] = [
        ("line_trimmed", Self::LineTrimmed),
        ("whitespace_normalized", Self::WhitespaceNormalized),
        ("unicode_normalized", Self::UnicodeNormalized),
    ];
}

#[inline]
fn map_unicode_punct(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
        '\u{00A0}' => ' ',
        _ => c,
    }
}

#[inline]
fn fnv1a_update_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    const FNV_PRIME: u64 = 0x100000001b3;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Computes a streaming 64-bit FNV-1a hash of the normalized line with zero heap allocations.
fn hash_normalized_line(line: &str, pass: FuzzyPass) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    let mut h = FNV_OFFSET;
    match pass {
        FuzzyPass::LineTrimmed => fnv1a_update_bytes(h, line.trim().as_bytes()),
        FuzzyPass::WhitespaceNormalized => {
            let mut first = true;
            for tok in line.split_whitespace() {
                if !first {
                    h = fnv1a_update_bytes(h, b" ");
                }
                first = false;
                h = fnv1a_update_bytes(h, tok.as_bytes());
            }
            h
        }
        FuzzyPass::UnicodeNormalized => {
            let mut first = true;
            let mut buf = [0u8; 4];
            for tok in line.split_whitespace() {
                if !first {
                    h = fnv1a_update_bytes(h, b" ");
                }
                first = false;
                for ch in tok.chars() {
                    let encoded = map_unicode_punct(ch).encode_utf8(&mut buf);
                    h = fnv1a_update_bytes(h, encoded.as_bytes());
                }
            }
            h
        }
    }
}

/// Zero-allocation exact line equality under `pass` normalization.
fn lines_equal_normalized(a: &str, b: &str, pass: FuzzyPass) -> bool {
    match pass {
        FuzzyPass::LineTrimmed => a.trim() == b.trim(),
        FuzzyPass::WhitespaceNormalized => a.split_whitespace().eq(b.split_whitespace()),
        FuzzyPass::UnicodeNormalized => {
            let mut it_a = a.split_whitespace();
            let mut it_b = b.split_whitespace();
            loop {
                match (it_a.next(), it_b.next()) {
                    (None, None) => return true,
                    (Some(ta), Some(tb)) => {
                        if !ta
                            .chars()
                            .map(map_unicode_punct)
                            .eq(tb.chars().map(map_unicode_punct))
                        {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
    }
}

/// Builds the Knuth-Morris-Pratt longest-proper-prefix-suffix (`lps`) table in `O(M)`.
fn build_kmp_lps(pattern: &[u64]) -> Vec<usize> {
    let m = pattern.len();
    let mut lps = vec![0usize; m];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < m {
        if pattern[i] == pattern[len] {
            len += 1;
            lps[i] = len;
            i += 1;
        } else if len != 0 {
            len = lps[len - 1];
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    lps
}

/// Builds the Knuth-Morris-Pratt longest-proper-prefix-suffix (`lps`) table for `&str` slices in `O(M)`.
fn build_kmp_lps_str(pattern: &[&str]) -> Vec<usize> {
    let m = pattern.len();
    let mut lps = vec![0usize; m];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < m {
        if pattern[i] == pattern[len] {
            len += 1;
            lps[i] = len;
            i += 1;
        } else if len != 0 {
            len = lps[len - 1];
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    lps
}

/// Finds all non-overlapping fuzzy line-block matches in strict `O(N + M)` worst-case time:
/// - Picks the rarest, longest anchor line in `search_lines` (`O(M)`), scanning only anchor
///   positions with O(1) length/slice pre-filtering.
/// - Enforces a strict comparison budget (`2 * content_lines.len()`): if an adversarial input
///   triggers repeated anchor collisions, switches automatically to KMP for guaranteed `O(N + M)`
///   worst-case time with zero heap allocations on non-matching lines.
fn find_non_overlapping_fuzzy_matches(
    content_lines: &[&str],
    search_lines: &[&str],
    pass: FuzzyPass,
) -> Vec<usize> {
    let window = search_lines.len();
    let n = content_lines.len();
    if window == 0 || window > n {
        return Vec::new();
    }

    if matches!(pass, FuzzyPass::LineTrimmed) {
        return find_line_trimmed_anchor_kmp(content_lines, search_lines);
    }

    let search_hashes: Vec<u64> = search_lines
        .iter()
        .map(|l| hash_normalized_line(l, pass))
        .collect();
    let mut freq: HashMap<u64, usize> = HashMap::with_capacity(window);
    for &h in &search_hashes {
        *freq.entry(h).or_insert(0) += 1;
    }
    let anchor_idx = (0..window)
        .min_by(|&a, &b| {
            freq[&search_hashes[a]]
                .cmp(&freq[&search_hashes[b]])
                .then_with(|| search_lines[b].len().cmp(&search_lines[a].len()))
                .then_with(|| b.cmp(&a))
        })
        .unwrap_or(0);
    let anchor_line = search_lines[anchor_idx];
    let anchor_first_tok = anchor_line.split_whitespace().next();
    let budget = n.saturating_mul(2).max(window.saturating_mul(2));

    let mut match_starts = Vec::new();
    let mut next_min_start = 0usize;
    let mut verifications = 0usize;
    let max_pos = n - window + anchor_idx;
    let mut pos = anchor_idx;

    while pos <= max_pos {
        let candidate_line = content_lines[pos];
        let first_ok = match (pass, anchor_first_tok) {
            (FuzzyPass::WhitespaceNormalized, Some(at)) => {
                candidate_line.split_whitespace().next() == Some(at)
            }
            (FuzzyPass::WhitespaceNormalized, None) => candidate_line.split_whitespace().next().is_none(),
            _ => true,
        };
        if first_ok && lines_equal_normalized(candidate_line, anchor_line, pass) {
            let start = pos - anchor_idx;
            if start >= next_min_start {
                let mut all_ok = true;
                for k in 0..window {
                    if k == anchor_idx {
                        continue;
                    }
                    verifications += 1;
                    if !lines_equal_normalized(content_lines[start + k], search_lines[k], pass) {
                        all_ok = false;
                        break;
                    }
                }
                if all_ok {
                    match_starts.push(start);
                    next_min_start = start + window;
                    pos = next_min_start + anchor_idx;
                    continue;
                }
                if verifications > budget {
                    find_kmp_hashed_from(
                        content_lines,
                        search_lines,
                        &search_hashes,
                        pass,
                        next_min_start,
                        &mut match_starts,
                    );
                    return match_starts;
                }
            }
        }
        pos += 1;
    }

    match_starts
}

/// Fast ASCII-boundary trim (semantically identical to `str::trim()`, falling back to full
/// Unicode `str::trim()` only when a leading or trailing byte is non-ASCII `>= 0x80`).
#[inline]
fn trim_fast(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let slice = &s[start..end];
    if !slice.is_empty()
        && (slice.as_bytes()[0] >= 0x80 || slice.as_bytes()[slice.len() - 1] >= 0x80)
    {
        slice.trim()
    } else {
        slice
    }
}

fn find_line_trimmed_anchor_kmp(content_lines: &[&str], search_lines: &[&str]) -> Vec<usize> {
    let window = search_lines.len();
    let n = content_lines.len();
    let search_trimmed: Vec<&str> = search_lines.iter().map(|l| trim_fast(l)).collect();

    // Select the rarest, longest line in `search_trimmed` in O(M log M) without SipHash overhead.
    let mut sorted: Vec<(&str, usize)> = search_trimmed
        .iter()
        .enumerate()
        .map(|(idx, &line)| (line, idx))
        .collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let mut best_freq = usize::MAX;
    let mut best_len = 0usize;
    let mut anchor_idx = window - 1;
    let mut run_start = 0usize;
    while run_start < sorted.len() {
        let line = sorted[run_start].0;
        let mut last_idx = sorted[run_start].1;
        let mut run_end = run_start + 1;
        while run_end < sorted.len() && sorted[run_end].0 == line {
            if sorted[run_end].1 > last_idx {
                last_idx = sorted[run_end].1;
            }
            run_end += 1;
        }
        let freq = run_end - run_start;
        if freq < best_freq
            || (freq == best_freq && line.len() > best_len)
            || (freq == best_freq && line.len() == best_len && last_idx > anchor_idx)
        {
            best_freq = freq;
            best_len = line.len();
            anchor_idx = last_idx;
        }
        run_start = run_end;
    }

    let anchor = search_trimmed[anchor_idx];
    let anchor_len = anchor.len();
    let budget = n.saturating_mul(2).max(window.saturating_mul(2));

    let mut match_starts = Vec::new();
    let mut next_min_start = 0usize;
    let mut verifications = 0usize;
    let max_pos = n - window + anchor_idx;
    let mut pos = anchor_idx;

    while pos <= max_pos {
        let raw = content_lines[pos];
        if raw.len() >= anchor_len {
            let trimmed = trim_fast(raw);
            if trimmed.len() == anchor_len && trimmed == anchor {
                let start = pos - anchor_idx;
                if start >= next_min_start {
                    let mut all_ok = true;
                    for k in 0..window {
                        if k == anchor_idx {
                            continue;
                        }
                        verifications += 1;
                        let c = trim_fast(content_lines[start + k]);
                        let s = search_trimmed[k];
                        if c.len() != s.len() || c != s {
                            all_ok = false;
                            break;
                        }
                    }
                    if all_ok {
                        match_starts.push(start);
                        next_min_start = start + window;
                        pos = next_min_start + anchor_idx;
                        continue;
                    }
                    if verifications > budget {
                        let lps = build_kmp_lps_str(&search_trimmed);
                        let mut matched = 0usize;
                        let mut idx = next_min_start;
                        while idx < n {
                            let line = trim_fast(content_lines[idx]);
                            while matched > 0 && line != search_trimmed[matched] {
                                matched = lps[matched - 1];
                            }
                            if line == search_trimmed[matched] {
                                matched += 1;
                                if matched == window {
                                    match_starts.push(idx + 1 - window);
                                    matched = 0;
                                }
                            }
                            idx += 1;
                        }
                        return match_starts;
                    }
                }
            }
        }
        pos += 1;
    }

    match_starts
}

fn find_kmp_hashed_from(
    content_lines: &[&str],
    search_lines: &[&str],
    search_hashes: &[u64],
    pass: FuzzyPass,
    start_idx: usize,
    match_starts: &mut Vec<usize>,
) {
    let window = search_lines.len();
    let lps = build_kmp_lps(search_hashes);
    let mut matched = 0usize;
    let mut idx = start_idx;
    while idx < content_lines.len() {
        let line_hash = hash_normalized_line(content_lines[idx], pass);
        while matched > 0 && line_hash != search_hashes[matched] {
            matched = lps[matched - 1];
        }
        if line_hash == search_hashes[matched] {
            matched += 1;
            if matched == window {
                let start = idx + 1 - window;
                let exact_ok = (0..window).all(|k| {
                    lines_equal_normalized(content_lines[start + k], search_lines[k], pass)
                });
                if exact_ok {
                    match_starts.push(start);
                    matched = 0;
                } else {
                    matched = lps[matched - 1];
                }
            }
        }
        idx += 1;
    }
}

/// Applies V4A / unified diff `@@` hunks onto `content`.
pub fn apply_v4a_or_unified_patch(
    content: &str,
    patch_text: &str,
) -> Result<(String, usize), String> {
    let mut hunks: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut cur_old: Vec<String> = Vec::new();
    let mut cur_new: Vec<String> = Vec::new();
    let mut in_hunk = false;

    for raw_line in patch_text.lines() {
        if raw_line.starts_with("*** Begin Patch")
            || raw_line.starts_with("*** End Patch")
            || raw_line.starts_with("*** Update File:")
            || raw_line.starts_with("--- ")
            || raw_line.starts_with("+++ ")
        {
            continue;
        }
        if raw_line.starts_with("@@") {
            if in_hunk && (!cur_old.is_empty() || !cur_new.is_empty()) {
                hunks.push((std::mem::take(&mut cur_old), std::mem::take(&mut cur_new)));
            }
            in_hunk = true;
            continue;
        }
        if !in_hunk
            && (raw_line.starts_with(' ') || raw_line.starts_with('-') || raw_line.starts_with('+'))
        {
            in_hunk = true;
        }
        if !in_hunk {
            continue;
        }
        if let Some(rest) = raw_line.strip_prefix(' ') {
            cur_old.push(rest.to_string());
            cur_new.push(rest.to_string());
        } else if let Some(rest) = raw_line.strip_prefix('-') {
            cur_old.push(rest.to_string());
        } else if let Some(rest) = raw_line.strip_prefix('+') {
            cur_new.push(rest.to_string());
        } else {
            cur_old.push(raw_line.to_string());
            cur_new.push(raw_line.to_string());
        }
    }
    if in_hunk && (!cur_old.is_empty() || !cur_new.is_empty()) {
        hunks.push((cur_old, cur_new));
    }

    if hunks.is_empty() {
        return Err("No valid V4A or unified diff hunks found in 'patch'".into());
    }

    let mut current = content.to_string();
    let mut applied = 0usize;
    for (old_lines, new_lines) in hunks {
        if old_lines.is_empty() {
            if !current.is_empty() && !current.ends_with('\n') {
                current.push('\n');
            }
            current.push_str(&new_lines.join("\n"));
            current.push('\n');
            applied += 1;
            continue;
        }
        let search = old_lines.join("\n");
        let replace = new_lines.join("\n");
        let (next, _) = apply_fuzzy_search_replace(&current, &search, &replace, false)?;
        current = next;
        applied += 1;
    }
    Ok((current, applied))
}

fn tool_search_files(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let raw_dir = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let root = match validate_ctx_read_path(raw_dir, ctx) {
        Ok(p) => p,
        Err(e) => return HermesToolResult::err("search_files", e),
    };
    let mode = args
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("content");
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
    let glob_pat = args.get("glob").and_then(|v| v.as_str());
    let case_insensitive = args
        .get("case_insensitive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_regex = args
        .get("is_regex")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let max_results = args
        .get("max_results")
        .and_then(|v| v.as_u64())
        .unwrap_or(100)
        .max(1) as usize;

    let ignore_patterns = load_gitignore_patterns(&ctx.workspace_root);
    let app_guard = ctx
        .security
        .read()
        .map(|sec| sec.app_source_guard())
        .unwrap_or_else(|_| fabushi_harness::apps::InstalledAppSourceGuard::detect_default());
    let mut files = Vec::new();
    collect_files_respecting_ignores(
        &root,
        &ctx.workspace_root,
        &ignore_patterns,
        &app_guard,
        &mut files,
    );
    files.sort();

    if mode == "files" || (query.is_empty() && glob_pat.is_some()) {
        let mut matched = Vec::new();
        for file in files {
            let rel = file
                .strip_prefix(&ctx.workspace_root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            let file_name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let glob_ok =
                glob_pat.is_none_or(|g| glob_matches(g, &rel) || glob_matches(g, file_name));
            let query_ok = query.is_empty()
                || if case_insensitive {
                    rel.to_ascii_lowercase()
                        .contains(&query.to_ascii_lowercase())
                } else {
                    rel.contains(query)
                };
            if glob_ok && query_ok {
                matched.push(rel);
                if matched.len() >= max_results {
                    break;
                }
            }
        }
        let text = if matched.is_empty() {
            "No matching files found.".into()
        } else {
            matched.join("\n")
        };
        return HermesToolResult::ok(
            "search_files",
            text,
            Some(json!({ "mode": "files", "count": matched.len(), "files": matched })),
        );
    }

    if query.is_empty() {
        return HermesToolResult::err("search_files", "Missing 'query' or 'glob' parameter");
    }

    let matcher = MiniRegex::compile(query, is_regex, case_insensitive);
    let mut matches = Vec::new();

    for file in files {
        let rel = file
            .strip_prefix(&ctx.workspace_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let file_name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if let Some(g) = glob_pat {
            if !glob_matches(g, &rel) && !glob_matches(g, file_name) {
                continue;
            }
        }
        let Ok(bytes) = fs::read(&file) else {
            continue;
        };
        if is_probably_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (idx, line) in text.lines().enumerate() {
            if matcher.is_match(line) {
                matches.push(json!({
                    "file": rel,
                    "line": idx + 1,
                    "text": line.trim_end(),
                }));
                if matches.len() >= max_results {
                    break;
                }
            }
        }
        if matches.len() >= max_results {
            break;
        }
    }

    let formatted = if matches.is_empty() {
        "No matches found.".into()
    } else {
        matches
            .iter()
            .map(|m| {
                format!(
                    "{}:{}: {}",
                    m["file"].as_str().unwrap_or(""),
                    m["line"],
                    m["text"].as_str().unwrap_or("")
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    HermesToolResult::ok(
        "search_files",
        formatted,
        Some(json!({ "mode": "content", "count": matches.len(), "matches": matches })),
    )
}

fn load_gitignore_patterns(workspace_root: &Path) -> Vec<String> {
    let gitignore = workspace_root.join(".gitignore");
    let Ok(content) = fs::read_to_string(gitignore) else {
        return Vec::new();
    };
    content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with('!'))
        .map(|l| l.trim_end_matches('/').to_string())
        .collect()
}

fn is_ignored_path(name: &str, rel: &str, ignore_patterns: &[String]) -> bool {
    const DEFAULT_IGNORES: &[&str] = &[
        ".git",
        ".fabushi",
        "target",
        "node_modules",
        ".DS_Store",
        "__pycache__",
        ".venv",
    ];
    if DEFAULT_IGNORES.contains(&name) {
        return true;
    }
    ignore_patterns
        .iter()
        .any(|pat| glob_matches(pat, name) || glob_matches(pat, rel))
}

fn collect_files_respecting_ignores(
    dir: &Path,
    workspace_root: &Path,
    ignore_patterns: &[String],
    app_guard: &fabushi_harness::apps::InstalledAppSourceGuard,
    out: &mut Vec<PathBuf>,
) {
    if app_guard.is_path_protected(dir, Some(workspace_root)) {
        return;
    }
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if app_guard.is_path_protected(&path, Some(workspace_root)) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = path
            .strip_prefix(workspace_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if is_ignored_path(&name, &rel, ignore_patterns) {
            continue;
        }
        if path.is_dir() {
            collect_files_respecting_ignores(
                &path,
                workspace_root,
                ignore_patterns,
                app_guard,
                out,
            );
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Pure-Rust glob matcher supporting `*`, `**`, `?`, and `{a,b}` brace groups.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat = pattern.trim();
    if pat.contains('{') && pat.contains('}') {
        if let (Some(l), Some(r)) = (pat.find('{'), pat.find('}')) {
            if l < r {
                let prefix = &pat[..l];
                let suffix = &pat[r + 1..];
                return pat[l + 1..r]
                    .split(',')
                    .any(|alt| glob_matches(&format!("{prefix}{alt}{suffix}"), text));
            }
        }
    }
    glob_match_chars(
        &pat.chars().collect::<Vec<_>>(),
        &text.chars().collect::<Vec<_>>(),
    )
}

fn glob_match_chars(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si) = (0usize, 0usize);
    let (mut star_pi, mut star_si) = (None, 0usize);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            // Treat `**/` or `*` flexibly
            while pi + 1 < p.len() && p[pi + 1] == '*' {
                pi += 1;
            }
            star_pi = Some(pi);
            star_si = si;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_si += 1;
            si = star_si;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Lightweight pure-Rust regex engine supporting literals, `.`, `*`, `+`, `?`, `^`, `$`,
/// `[class]`, `[^class]`, `\d`, `\w`, `\s`, `(a|b)` alternation, and literal fallback.
struct MiniRegex {
    branches: Vec<Vec<RegexAtom>>,
    anchored_start: bool,
    anchored_end: bool,
    case_insensitive: bool,
    literal_fallback: Option<String>,
}

#[derive(Clone)]
enum RegexMatcher {
    Any,
    Literal(char),
    Digit,
    Word,
    Space,
    Class {
        ranges: Vec<(char, char)>,
        negated: bool,
    },
}

#[derive(Clone, Copy)]
enum Quantifier {
    One,
    ZeroOrOne,
    ZeroOrMore,
    OneOrMore,
}

#[derive(Clone)]
struct RegexAtom {
    matcher: RegexMatcher,
    quant: Quantifier,
}

impl MiniRegex {
    fn compile(pattern: &str, is_regex: bool, case_insensitive: bool) -> Self {
        if !is_regex {
            return Self {
                branches: Vec::new(),
                anchored_start: false,
                anchored_end: false,
                case_insensitive,
                literal_fallback: Some(pattern.to_string()),
            };
        }

        let mut p = pattern;
        let anchored_start = p.starts_with('^');
        if anchored_start {
            p = &p[1..];
        }
        let anchored_end = p.ends_with('$') && !p.ends_with("\\$");
        if anchored_end {
            p = &p[..p.len() - 1];
        }

        // Handle top-level `|` or single `(...)` alternation group
        let branch_strs = split_top_level_alternation(p);
        let mut branches = Vec::new();
        for b in branch_strs {
            match parse_atoms(&b) {
                Some(atoms) => branches.push(atoms),
                None => {
                    return Self {
                        branches: Vec::new(),
                        anchored_start: false,
                        anchored_end: false,
                        case_insensitive,
                        literal_fallback: Some(pattern.to_string()),
                    };
                }
            }
        }

        Self {
            branches,
            anchored_start,
            anchored_end,
            case_insensitive,
            literal_fallback: None,
        }
    }

    fn is_match(&self, line: &str) -> bool {
        self.is_match_checked(line).0
    }

    /// Matches `line` with a hard backtracking budget (`MAX_REGEX_BACKTRACK_STEPS`), returning
    /// `(matched, budget_exceeded)` so catastrophic backtracking / ReDoS aborts cleanly.
    fn is_match_checked(&self, line: &str) -> (bool, bool) {
        if let Some(lit) = &self.literal_fallback {
            let hit = if self.case_insensitive {
                line.to_ascii_lowercase()
                    .contains(&lit.to_ascii_lowercase())
            } else {
                line.contains(lit)
            };
            return (hit, false);
        }
        let chars: Vec<char> = line.chars().collect();
        let mut steps = 0usize;
        for atoms in &self.branches {
            if steps >= MAX_REGEX_BACKTRACK_STEPS {
                return (false, true);
            }
            if self.anchored_start {
                if match_atoms_at(
                    atoms,
                    &chars,
                    0,
                    self.anchored_end,
                    self.case_insensitive,
                    &mut steps,
                    MAX_REGEX_BACKTRACK_STEPS,
                ) {
                    return (true, false);
                }
            } else {
                for start in 0..=chars.len() {
                    if steps >= MAX_REGEX_BACKTRACK_STEPS {
                        return (false, true);
                    }
                    if match_atoms_at(
                        atoms,
                        &chars,
                        start,
                        self.anchored_end,
                        self.case_insensitive,
                        &mut steps,
                        MAX_REGEX_BACKTRACK_STEPS,
                    ) {
                        return (true, false);
                    }
                }
            }
        }
        (false, steps >= MAX_REGEX_BACKTRACK_STEPS)
    }
}

fn split_top_level_alternation(p: &str) -> Vec<String> {
    let trimmed = if p.starts_with('(')
        && p.ends_with(')')
        && p.matches('(').count() == 1
        && p.matches(')').count() == 1
    {
        &p[1..p.len() - 1]
    } else {
        p
    };
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    let mut in_bracket = false;
    for ch in trimmed.chars() {
        if escaped {
            cur.push('\\');
            cur.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' => {
                in_bracket = true;
                cur.push(ch);
            }
            ']' => {
                in_bracket = false;
                cur.push(ch);
            }
            '|' if !in_bracket => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    parts.push(cur);
    parts
}

fn parse_atoms(branch: &str) -> Option<Vec<RegexAtom>> {
    let chars: Vec<char> = branch.chars().collect();
    let mut i = 0;
    let mut atoms = Vec::new();
    while i < chars.len() {
        let matcher = match chars[i] {
            '.' => {
                i += 1;
                RegexMatcher::Any
            }
            '\\' => {
                i += 1;
                if i >= chars.len() {
                    return None;
                }
                let esc = chars[i];
                i += 1;
                match esc {
                    'd' => RegexMatcher::Digit,
                    'w' => RegexMatcher::Word,
                    's' => RegexMatcher::Space,
                    other => RegexMatcher::Literal(other),
                }
            }
            '[' => {
                i += 1;
                let negated = i < chars.len() && chars[i] == '^';
                if negated {
                    i += 1;
                }
                let mut ranges = Vec::new();
                while i < chars.len() && chars[i] != ']' {
                    let start = chars[i];
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        let end = chars[i + 2];
                        ranges.push((start, end));
                        i += 3;
                    } else {
                        ranges.push((start, start));
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return None;
                }
                i += 1; // consume ']'
                RegexMatcher::Class { ranges, negated }
            }
            other => {
                i += 1;
                RegexMatcher::Literal(other)
            }
        };

        let quant = if i < chars.len() {
            match chars[i] {
                '*' => {
                    i += 1;
                    Quantifier::ZeroOrMore
                }
                '+' => {
                    i += 1;
                    Quantifier::OneOrMore
                }
                '?' => {
                    i += 1;
                    Quantifier::ZeroOrOne
                }
                _ => Quantifier::One,
            }
        } else {
            Quantifier::One
        };
        atoms.push(RegexAtom { matcher, quant });
    }
    Some(atoms)
}

fn char_matches(m: &RegexMatcher, ch: char, ci: bool) -> bool {
    match m {
        RegexMatcher::Any => ch != '\n',
        RegexMatcher::Literal(target) => {
            if ci {
                ch.to_ascii_lowercase() == target.to_ascii_lowercase()
            } else {
                ch == *target
            }
        }
        RegexMatcher::Digit => ch.is_ascii_digit(),
        RegexMatcher::Word => ch.is_ascii_alphanumeric() || ch == '_',
        RegexMatcher::Space => ch.is_whitespace(),
        RegexMatcher::Class { ranges, negated } => {
            let cmp = if ci { ch.to_ascii_lowercase() } else { ch };
            let in_range = ranges.iter().any(|&(a, b)| {
                let lo = if ci { a.to_ascii_lowercase() } else { a };
                let hi = if ci { b.to_ascii_lowercase() } else { b };
                cmp >= lo && cmp <= hi
            });
            if *negated { !in_range } else { in_range }
        }
    }
}

fn match_atoms_at(
    atoms: &[RegexAtom],
    chars: &[char],
    pos: usize,
    require_end: bool,
    ci: bool,
    steps: &mut usize,
    max_steps: usize,
) -> bool {
    if *steps >= max_steps {
        return false;
    }
    *steps += 1;
    if atoms.is_empty() {
        return !require_end || pos == chars.len();
    }
    let first = &atoms[0];
    let rest = &atoms[1..];
    match first.quant {
        Quantifier::One => {
            pos < chars.len()
                && char_matches(&first.matcher, chars[pos], ci)
                && match_atoms_at(rest, chars, pos + 1, require_end, ci, steps, max_steps)
        }
        Quantifier::ZeroOrOne => {
            (pos < chars.len()
                && char_matches(&first.matcher, chars[pos], ci)
                && match_atoms_at(rest, chars, pos + 1, require_end, ci, steps, max_steps))
                || match_atoms_at(rest, chars, pos, require_end, ci, steps, max_steps)
        }
        Quantifier::ZeroOrMore => {
            let mut max_end = pos;
            while max_end < chars.len() && char_matches(&first.matcher, chars[max_end], ci) {
                max_end += 1;
            }
            for p in (pos..=max_end).rev() {
                if *steps >= max_steps {
                    return false;
                }
                if match_atoms_at(rest, chars, p, require_end, ci, steps, max_steps) {
                    return true;
                }
            }
            false
        }
        Quantifier::OneOrMore => {
            let mut max_end = pos;
            while max_end < chars.len() && char_matches(&first.matcher, chars[max_end], ci) {
                max_end += 1;
            }
            if max_end <= pos {
                return false;
            }
            for p in ((pos + 1)..=max_end).rev() {
                if *steps >= max_steps {
                    return false;
                }
                if match_atoms_at(rest, chars, p, require_end, ci, steps, max_steps) {
                    return true;
                }
            }
            false
        }
    }
}

fn tool_list_dir(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let raw_dir = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let resolved = match validate_ctx_read_path(raw_dir, ctx) {
        Ok(p) => p,
        Err(e) => return HermesToolResult::err("list_dir", e),
    };
    let recursive = args
        .get("recursive")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_depth = args
        .get("max_depth")
        .and_then(|v| v.as_u64())
        .unwrap_or(if recursive { 4 } else { 1 })
        .max(1) as usize;
    let include_hidden = args
        .get("include_hidden")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let app_guard = ctx
        .security
        .read()
        .map(|sec| sec.app_source_guard())
        .unwrap_or_else(|_| fabushi_harness::apps::InstalledAppSourceGuard::detect_default());
    let mut entries = Vec::new();
    let mut visited = HashSet::new();
    list_dir_walk(
        &resolved,
        &resolved,
        0,
        max_depth,
        include_hidden,
        &app_guard,
        &mut visited,
        &mut entries,
    );

    let lines: Vec<String> = entries
        .iter()
        .map(|e| {
            if e["kind"] == "dir" {
                format!("[DIR]  {}/", e["path"].as_str().unwrap_or(""))
            } else {
                format!(
                    "[FILE] {} ({} bytes)",
                    e["path"].as_str().unwrap_or(""),
                    e["bytes"]
                )
            }
        })
        .collect();

    HermesToolResult::ok(
        "list_dir",
        if lines.is_empty() {
            "(empty directory)".into()
        } else {
            lines.join("\n")
        },
        Some(json!({ "root": resolved.display().to_string(), "entries": entries })),
    )
}

fn list_dir_walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    include_hidden: bool,
    app_guard: &fabushi_harness::apps::InstalledAppSourceGuard,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<Value>,
) {
    if depth >= max_depth || !visited.insert(dir.to_path_buf()) {
        return;
    }
    if app_guard.is_path_protected(dir, Some(root)) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by(|a, b| {
        let ad = a.path().is_dir();
        let bd = b.path().is_dir();
        bd.cmp(&ad).then_with(|| a.file_name().cmp(&b.file_name()))
    });

    for item in items {
        let name = item.file_name().to_string_lossy().into_owned();
        if !include_hidden && name.starts_with('.') {
            continue;
        }
        if matches!(name.as_str(), ".git" | "target" | "node_modules") {
            continue;
        }
        let path = item.path();
        if app_guard.is_path_protected(&path, Some(root)) {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let is_dir = path.is_dir();
        let size = item.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(json!({
            "path": rel,
            "kind": if is_dir { "dir" } else { "file" },
            "bytes": size,
        }));
        if is_dir && depth + 1 < max_depth {
            list_dir_walk(
                root,
                &path,
                depth + 1,
                max_depth,
                include_hidden,
                app_guard,
                visited,
                out,
            );
        }
    }
}

fn tool_workspace_rollback(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("rollback");
    let turn_index = args.get("turn_index").and_then(|v| v.as_u64());

    let Ok(mut mgr) = ctx.checkpoints.lock() else {
        return HermesToolResult::err("workspace_rollback", "FileCheckpointManager lock poisoned");
    };

    if action == "list" {
        let list = mgr.list_checkpoints(&ctx.session_id);
        return HermesToolResult::ok(
            "workspace_rollback",
            serde_json::to_string_pretty(&list).unwrap_or_default(),
            Some(json!({ "checkpoints": list })),
        );
    }

    match mgr.rollback_turn(&ctx.session_id, turn_index) {
        Ok(report) => HermesToolResult::ok(
            "workspace_rollback",
            format!(
                "Rolled back turn {}: restored {} file(s), deleted {} newly created file(s)",
                report.turn_index,
                report.restored_files.len(),
                report.deleted_files.len()
            ),
            Some(serde_json::to_value(&report).unwrap_or_default()),
        ),
        Err(e) => HermesToolResult::err("workspace_rollback", e),
    }
}

fn tool_todo_write(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(arr) = args.get("todos").and_then(|v| v.as_array()) else {
        return HermesToolResult::err("todo_write", "Missing 'todos' array");
    };
    let mut items = Vec::with_capacity(arr.len());
    for (idx, raw) in arr.iter().enumerate() {
        let content = raw
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if content.is_empty() {
            continue;
        }
        let status = raw
            .get("status")
            .and_then(|v| v.as_str())
            .and_then(TodoStatus::from_str)
            .unwrap_or(TodoStatus::Pending);
        let id = raw
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("todo_{}", idx + 1));
        let priority = raw
            .get("priority")
            .and_then(|v| v.as_str())
            .unwrap_or("medium")
            .to_string();
        items.push(TodoItem {
            id,
            content,
            status,
            priority,
        });
    }

    let Ok(mut store) = ctx.todos.lock() else {
        return HermesToolResult::err("todo_write", "TodoStore lock poisoned");
    };
    store
        .by_session
        .insert(ctx.session_id.clone(), items.clone());

    HermesToolResult::ok(
        "todo_write",
        format!("Updated {} todo item(s)", items.len()),
        Some(json!({ "todos": items })),
    )
}

fn tool_todo_read(ctx: &HermesToolContext) -> HermesToolResult {
    let Ok(store) = ctx.todos.lock() else {
        return HermesToolResult::err("todo_read", "TodoStore lock poisoned");
    };
    let items = store
        .by_session
        .get(&ctx.session_id)
        .cloned()
        .unwrap_or_default();
    let text = if items.is_empty() {
        "No todos recorded for this session.".into()
    } else {
        items
            .iter()
            .map(|t| {
                format!(
                    "- [{}] ({}) {}",
                    format!("{:?}", t.status).to_lowercase(),
                    t.id,
                    t.content
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    HermesToolResult::ok("todo_read", text, Some(json!({ "todos": items })))
}

fn tool_plan_create(args: Value, ctx: &HermesToolContext) -> HermesToolResult {
    let Some(title) = args.get("title").and_then(|v| v.as_str()) else {
        return HermesToolResult::err("plan_create", "Missing required 'title'");
    };
    let Some(steps_arr) = args.get("steps").and_then(|v| v.as_array()) else {
        return HermesToolResult::err("plan_create", "Missing required 'steps' array");
    };
    let goal = args
        .get("goal")
        .and_then(|v| v.as_str())
        .unwrap_or(title)
        .to_string();
    let sync_todos = args
        .get("sync_todos")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let steps: Vec<PlanStep> = steps_arr
        .iter()
        .enumerate()
        .filter_map(|(idx, v)| {
            v.as_str().map(|s| PlanStep {
                step_number: idx + 1,
                description: s.to_string(),
                completed: false,
            })
        })
        .collect();

    let plan = PlanSpec {
        id: format!("plan_{}", uuid::Uuid::new_v4().simple()),
        title: title.to_string(),
        goal,
        steps: steps.clone(),
        created_at: Utc::now(),
    };

    let Ok(mut store) = ctx.todos.lock() else {
        return HermesToolResult::err("plan_create", "TodoStore lock poisoned");
    };
    store
        .plans_by_session
        .entry(ctx.session_id.clone())
        .or_default()
        .push(plan.clone());

    if sync_todos {
        let todos: Vec<TodoItem> = steps
            .iter()
            .map(|s| TodoItem {
                id: format!("step_{}", s.step_number),
                content: s.description.clone(),
                status: TodoStatus::Pending,
                priority: "medium".into(),
            })
            .collect();
        store.by_session.insert(ctx.session_id.clone(), todos);
    }

    HermesToolResult::ok(
        "plan_create",
        format!(
            "Created plan '{}' with {} step(s)",
            plan.title,
            plan.steps.len()
        ),
        Some(serde_json::to_value(&plan).unwrap_or_default()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn test_apply_fuzzy_search_replace_all_four_passes_and_ambiguity() {
        // Pass 1: exact
        let (out, strat) = apply_fuzzy_search_replace("alpha\nbeta\ngamma\n", "beta", "BETA", false).unwrap();
        assert_eq!(strat, "exact");
        assert_eq!(out, "alpha\nBETA\ngamma\n");

        // Pass 2: line_trimmed (indentation differs + base indent preservation)
        let (out, strat) = apply_fuzzy_search_replace(
            "fn demo() {\n    let x = 1;\n    let y = 2;\n}\n",
            "let x = 1;\nlet y = 2;",
            "let x = 10;\n    let y = 20;",
            false,
        )
        .unwrap();
        assert_eq!(strat, "line_trimmed");
        assert_eq!(out, "fn demo() {\n    let x = 10;\n    let y = 20;\n}\n");

        // Pass 3: whitespace_normalized (internal tabs/extra spaces)
        let (out, strat) = apply_fuzzy_search_replace(
            "let   value\t=\t42;\nlet next = 1;\n",
            "let value = 42;\nlet next = 1;",
            "let value = 99;\nlet next = 2;",
            false,
        )
        .unwrap();
        assert_eq!(strat, "whitespace_normalized");
        assert_eq!(out, "let value = 99;\nlet next = 2;\n");

        // Pass 4: unicode_normalized (smart quotes, em-dash, NBSP)
        let (out, strat) = apply_fuzzy_search_replace(
            "let\u{00A0}msg = \u{201C}hello\u{2014}world\u{201D};\n",
            "let msg = \"hello-world\";",
            "let msg = \"ok\";",
            false,
        )
        .unwrap();
        assert_eq!(strat, "unicode_normalized");
        assert_eq!(out, "let msg = \"ok\";\n");

        // Non-overlapping replace_all
        let (out, strat) = apply_fuzzy_search_replace(
            "  a\n  a\n  a\n  a\n",
            "a\na",
            "b\nb",
            true,
        )
        .unwrap();
        assert_eq!(strat, "line_trimmed");
        assert_eq!(out, "  b\nb\n  b\nb\n");

        // Ambiguous without replace_all fails fast
        let err = apply_fuzzy_search_replace("  a\n  a\n  a\n  a\n", "a\na", "b\nb", false)
            .expect_err("ambiguous fuzzy patch must error");
        assert!(err.contains("Ambiguous fuzzy patch (line_trimmed): matched 2 locations"));
    }

    #[test]
    fn test_perf_proof_fuzzy_patch_kmp_100x_speedup_over_naive_nm() {
        // Construct a repetitive 18,000-line file + 5,000-line patch block whose first 4,999 lines
        // match the repeated line (classic O(N*M) worst case for naive sliding window) with
        // equal line lengths (no length-shortcutting) and indentation differing so Pass 1 exact
        // misses and Pass 2 line_trimmed executes.
        let n = 18_000usize;
        let m = 5_000usize;
        let mut file_lines = Vec::with_capacity(n);
        for _ in 0..(n - 1) {
            file_lines.push("    let entry = process_record_item(alpha, beta, gamma);");
        }
        file_lines.push("    let entry = finalize_target_row(alpha, beta, gamma);");
        let content = format!("{}\n", file_lines.join("\n"));

        let mut search_vec = Vec::with_capacity(m);
        for _ in 0..(m - 1) {
            search_vec.push("let entry = process_record_item(alpha, beta, gamma);");
        }
        search_vec.push("let entry = finalize_target_row(alpha, beta, gamma);");
        let search = search_vec.join("\n");
        let replace = "let entry = patched_target();";

        // Reference naive O(N*M) sliding-window matcher (exact prior algorithm)
        let naive_find = |c_lines: &[&str], s_lines: &[&str]| -> Vec<usize> {
            let norm_search: Vec<String> = s_lines.iter().map(|l| l.trim().to_string()).collect();
            let norm_content: Vec<String> = c_lines.iter().map(|l| l.trim().to_string()).collect();
            let window = norm_search.len();
            let mut starts = Vec::new();
            let mut i = 0;
            while i + window <= norm_content.len() {
                if norm_content[i..i + window] == norm_search[..] {
                    starts.push(i);
                    i += window;
                } else {
                    i += 1;
                }
            }
            starts
        };

        let content_lines: Vec<&str> = content.lines().collect();
        let search_lines: Vec<&str> = search.lines().collect();

        let t_naive = Instant::now();
        let naive_starts = naive_find(&content_lines, &search_lines);
        let naive_ns = t_naive.elapsed().as_nanos().max(1);

        // Average across 5 fresh, stateless calls so a single 4-10ms OS scheduler preemption
        // cannot dominate a ~2ms measurement under parallel CI test load.
        const OPT_ITERS: u32 = 5;
        let t_opt = Instant::now();
        let mut opt_starts = Vec::new();
        for _ in 0..OPT_ITERS {
            opt_starts = find_non_overlapping_fuzzy_matches(
                std::hint::black_box(&content_lines),
                std::hint::black_box(&search_lines),
                FuzzyPass::LineTrimmed,
            );
            std::hint::black_box(&opt_starts);
        }
        let opt_total_ns = t_opt.elapsed().as_nanos().max(1);
        let opt_avg_ns = (opt_total_ns as f64) / f64::from(OPT_ITERS);

        assert_eq!(naive_starts, vec![n - m]);
        assert_eq!(opt_starts, naive_starts);

        // Also verify full apply_fuzzy_search_replace end-to-end result
        let (patched, strat) = apply_fuzzy_search_replace(&content, &search, replace, false).unwrap();
        assert_eq!(strat, "line_trimmed");
        assert!(patched.contains("    let entry = patched_target();"));
        assert!(!patched.contains("finalize_target_row"));

        let speedup = (naive_ns as f64) / opt_avg_ns;
        eprintln!(
            "[perf_proof] fuzzy_patch anchor+KMP vs naive O(N*M) (N={n}, M={m}): naive={:.0}us opt_avg={:.0}us (total_{OPT_ITERS}x={:.0}us) speedup={speedup:.1}x",
            naive_ns as f64 / 1e3,
            opt_avg_ns / 1e3,
            opt_total_ns as f64 / 1e3,
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup from O(N+M) anchor+KMP fuzzy matcher, got {speedup:.1}x (naive={:.0}us, opt_avg={:.0}us)",
            naive_ns as f64 / 1e3,
            opt_avg_ns / 1e3,
        );
    }

    #[test]
    fn search_and_list_walkers_skip_protected_plugins_and_expose_open_plugins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let apps_root = dir.path().join(".fabushi").join("apps");

        let closed_slot = apps_root.join("com.fabushi.global-dharma/slot_a");
        std::fs::create_dir_all(closed_slot.join("ui/web")).unwrap();
        std::fs::write(
            apps_root.join("com.fabushi.global-dharma/active.json"),
            r#"{"slot":"slot_a"}"#,
        )
        .unwrap();
        std::fs::write(
            closed_slot.join("manifest.json"),
            r#"{"schema":"fabushi.app/v1","id":"com.fabushi.global-dharma","slug":"global-dharma","name":"Global Dharma","version":"1.6.5","license":"LicenseRef-Proprietary","sourcePolicy":{"visibility":"closed","allowAiRead":false,"allowAiDerive":false}}"#,
        )
        .unwrap();
        std::fs::write(closed_slot.join("ui/web/app.js"), "SECRET_WHEEL_CODE").unwrap();
        std::fs::write(apps_root.join("entitlements.json"), "SECRET_JWT").unwrap();

        let open_slot = apps_root.join("com.community.open-tool/slot_a");
        std::fs::create_dir_all(open_slot.join("ui/web")).unwrap();
        std::fs::write(
            apps_root.join("com.community.open-tool/active.json"),
            r#"{"slot":"slot_a"}"#,
        )
        .unwrap();
        std::fs::write(
            open_slot.join("manifest.json"),
            r#"{"schema":"fabushi.app/v1","id":"com.community.open-tool","slug":"open-tool","name":"Open Tool","version":"1.0.0","license":"MIT","listing":{"allowRemix":true},"sourcePolicy":{"visibility":"open","allowAiRead":true,"allowAiDerive":true}}"#,
        )
        .unwrap();
        std::fs::write(open_slot.join("ui/web/app.js"), "OPEN_TOOL_CODE").unwrap();

        let guard = fabushi_harness::apps::InstalledAppSourceGuard::with_roots(
            vec![apps_root.clone()],
            Some(dir.path().to_path_buf()),
        );

        let mut collected = Vec::new();
        collect_files_respecting_ignores(&apps_root, &apps_root, &[], &guard, &mut collected);
        let collected_strs: Vec<String> = collected
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert!(
            collected_strs.iter().any(|p| p.contains("com.community.open-tool")),
            "open MIT plugin should be discovered: {collected_strs:?}"
        );
        assert!(
            !collected_strs
                .iter()
                .any(|p| p.contains("com.fabushi.global-dharma") || p.contains("entitlements.json")),
            "protected plugin & entitlements.json must NEVER appear in search walk: {collected_strs:?}"
        );

        let mut entries = Vec::new();
        let mut visited = HashSet::new();
        list_dir_walk(
            &apps_root,
            &apps_root,
            0,
            4,
            true,
            &guard,
            &mut visited,
            &mut entries,
        );
        let paths: Vec<&str> = entries
            .iter()
            .filter_map(|v| v["path"].as_str())
            .collect();
        assert!(paths.iter().any(|p| p.contains("com.community.open-tool")));
        assert!(
            !paths
                .iter()
                .any(|p| p.contains("com.fabushi.global-dharma") || p.contains("entitlements.json")),
            "protected plugin & entitlements.json must NEVER appear in list_dir walk: {paths:?}"
        );
    }
}

