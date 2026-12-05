//! Content-addressed shadow `.git` snapshot engine under `<data>/snapshot/<project>/<hash>`
//! capturing file and shell mutations without touching the user's `.git` index or `HEAD`,
//! plus Staged Revert, Unrevert (Redo), Take-Back (`files: false`), and per-session tracking (`OC-F20`).

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;

/// Default minimum interval between locked shadow object repacks (10 minutes).
pub const DEFAULT_PACK_INTERVAL_SECS: u64 = 600;

/// Git's well-known empty tree object hash.
pub const EMPTY_GIT_TREE_ID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Typed errors emitted by the shadow git snapshot engine.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SnapshotError {
    #[error("Git snapshot command '{cmd}' failed: {stderr}")]
    GitCommandFailed { cmd: String, stderr: String },

    #[error("Invalid snapshot path '{path}': {reason}")]
    InvalidPath { path: String, reason: String },

    #[error("No staged revert found for session '{session_id}'")]
    NoStagedRevert { session_id: String },

    #[error("I/O error during snapshot operation: {message}")]
    IoError { message: String },
}

/// Active mode of a [`ShadowSnapshotEngine`]: full shadow git tracking or clean non-git `Noop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode {
    ShadowGit,
    Noop,
}

/// Result of capturing a workspace snapshot into the shadow git object store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCapture {
    pub tree_id: Option<String>,
    pub mode: SnapshotMode,
    pub noop: bool,
    pub captured_at_ms: i64,
}

impl SnapshotCapture {
    pub fn noop() -> Self {
        Self {
            tree_id: None,
            mode: SnapshotMode::Noop,
            noop: true,
            captured_at_ms: Utc::now().timestamp_millis(),
        }
    }
}

/// Classification of a file change in a structured snapshot diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// Structured diff entry for a single mutated workspace file (`FileDiff.Info`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffInfo {
    pub path: String,
    pub file: String,
    pub status: FileChangeStatus,
    pub additions: usize,
    pub deletions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    pub patch: String,
    pub binary: bool,
}

/// Summary returned by [`ShadowSnapshotEngine::restore`] and [`ShadowSnapshotEngine::restore_file_map`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub noop: bool,
    pub target_tree: Option<String>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

/// Persisted staged-revert record allowing `unrevert` redo and blocking queue edit/reorder
/// (`Effect::Reverted`) until redo or next-send commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedRevertState {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub baseline_tree: Option<String>,
    pub redo_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub queue_locked: bool,
    pub effect: String,
    pub staged_at_ms: i64,
}

/// Result returned by [`ShadowSnapshotEngine::stage_revert`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertOutcome {
    pub ok: bool,
    pub status: String,
    pub reverted: bool,
    pub staged: bool,
    pub noop: bool,
    pub files_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redo_tree: Option<String>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
    pub queue_edit_blocked: bool,
    pub effect: String,
}

/// Result returned by [`ShadowSnapshotEngine::unrevert`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnrevertOutcome {
    pub ok: bool,
    pub status: String,
    pub unreverted: bool,
    pub noop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored_tree: Option<String>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

/// Result returned by [`ShadowSnapshotEngine::take_back`].
/// When `files == false`, disk is guaranteed untouched (`files_touched == false`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeBackOutcome {
    pub ok: bool,
    pub status: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub draft: String,
    pub prompt: String,
    pub restored_prompt: String,
    pub files: bool,
    pub files_touched: bool,
}

#[derive(Debug, Default)]
struct RepoInitState {
    initialized: bool,
    last_pack: Option<Instant>,
}

/// Content-addressed shadow git snapshot engine isolated under `<data>/snapshot/<project>/<hash>`.
///
/// Uses `parking_lot::Mutex` (never poisons on panic or dropped/cancelled caller futures) and
/// runs every git operation strictly with `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_INDEX_FILE`
/// pointed at the shadow repo so the user's `.git` index and `HEAD` are never mutated.
#[derive(Debug)]
pub struct ShadowSnapshotEngine {
    data_dir: PathBuf,
    project_id: String,
    worktree: PathBuf,
    shadow_dir: PathBuf,
    init_guard: Mutex<RepoInitState>,
    op_lock: Mutex<()>,
    staged_reverts: Mutex<HashMap<String, StagedRevertState>>,
    session_baselines: Mutex<HashMap<String, String>>,
}

impl ShadowSnapshotEngine {
    /// Creates a shadow snapshot engine for `(project_id, worktree)` storing git objects under
    /// `<data_dir>/snapshot/<sanitized_project_id>/<worktree_hash>`.
    pub fn new(
        data_dir: impl Into<PathBuf>,
        project_id: impl Into<String>,
        worktree: impl Into<PathBuf>,
    ) -> Self {
        let data_dir = data_dir.into();
        let project_id = project_id.into();
        let raw_worktree = worktree.into();
        let worktree = std::fs::canonicalize(&raw_worktree).unwrap_or(raw_worktree);
        let shadow_dir = compute_shadow_dir(&data_dir, &project_id, &worktree);
        Self {
            data_dir,
            project_id,
            worktree,
            shadow_dir,
            init_guard: Mutex::new(RepoInitState::default()),
            op_lock: Mutex::new(()),
            staged_reverts: Mutex::new(HashMap::new()),
            session_baselines: Mutex::new(HashMap::new()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    pub fn shadow_dir(&self) -> &Path {
        &self.shadow_dir
    }

    /// Returns `true` when `worktree` is inside a real git repository or git worktree.
    /// Non-git directories return `false` and degrade cleanly to [`SnapshotMode::Noop`].
    pub fn is_git_worktree(&self) -> bool {
        if !self.worktree.is_dir() {
            return false;
        }
        if self.worktree.join(".git").exists() {
            return true;
        }
        let mut cmd = Command::new("git");
        clear_ambient_git_env(&mut cmd);
        cmd.arg("-C")
            .arg(&self.worktree)
            .args(["rev-parse", "--is-inside-work-tree"]);
        match cmd.output() {
            Ok(out) => {
                out.status.success()
                    && String::from_utf8_lossy(&out.stdout).trim() == "true"
            }
            Err(_) => false,
        }
    }

    /// Ensures the isolated shadow bare repository exists. Cancellation-safe and non-poisoning:
    /// if a prior initialization attempt fails or is dropped mid-flight, subsequent callers
    /// cleanly retry `init_repo`. Returns `Ok(false)` for non-git directories (`SnapshotMode::Noop`).
    pub fn ensure_repo(&self) -> Result<bool, SnapshotError> {
        if !self.is_git_worktree() {
            return Ok(false);
        }
        let mut guard = self.init_guard.lock();
        if guard.initialized
            && self.shadow_dir.join("HEAD").is_file()
            && self.shadow_dir.join("objects").is_dir()
        {
            return Ok(true);
        }
        self.init_repo_unlocked()?;
        guard.initialized = true;
        Ok(true)
    }

    fn init_repo_unlocked(&self) -> Result<(), SnapshotError> {
        std::fs::create_dir_all(&self.shadow_dir).map_err(|e| SnapshotError::IoError {
            message: format!(
                "Failed to create shadow snapshot dir '{}': {e}",
                self.shadow_dir.display()
            ),
        })?;

        if !(self.shadow_dir.join("HEAD").is_file() && self.shadow_dir.join("objects").is_dir()) {
            let mut init_cmd = Command::new("git");
            clear_ambient_git_env(&mut init_cmd);
            init_cmd
                .arg("init")
                .arg("--bare")
                .arg("--quiet")
                .arg(&self.shadow_dir);
            let out = init_cmd.output().map_err(|e| SnapshotError::IoError {
                message: format!("Failed to spawn git init --bare: {e}"),
            })?;
            if !out.status.success() {
                return Err(SnapshotError::GitCommandFailed {
                    cmd: "git init --bare".to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
        }

        for (key, val) in [
            ("core.autocrlf", "false"),
            ("core.quotepath", "false"),
            ("gc.auto", "0"),
        ] {
            let _ = self.run_shadow_git(&["config", key, val]);
        }
        Ok(())
    }

    /// Captures all current tracked & untracked workspace files into an immutable content-addressed
    /// git tree object inside `shadow_dir` via `git add -A` + `git write-tree`.
    /// Never modifies `<worktree>/.git/index` or `<worktree>/.git/HEAD`.
    pub fn capture(&self) -> Result<SnapshotCapture, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(SnapshotCapture::noop());
        }
        let _guard = self.op_lock.lock();
        let tree_id = self.capture_locked()?;
        Ok(SnapshotCapture {
            tree_id: Some(tree_id),
            mode: SnapshotMode::ShadowGit,
            noop: false,
            captured_at_ms: Utc::now().timestamp_millis(),
        })
    }

    fn capture_locked(&self) -> Result<String, SnapshotError> {
        // Clear shadow index first so deleted files are never retained from prior snapshots.
        self.run_shadow_git(&["read-tree", "--empty"])?;
        self.run_shadow_git(&["-c", "core.autocrlf=false", "add", "-A"])?;
        let out = self.run_shadow_git(&["write-tree"])?;
        let tree_id = String::from_utf8_lossy(&out).trim().to_string();
        if tree_id.len() < 40 {
            return Err(SnapshotError::GitCommandFailed {
                cmd: "git write-tree".to_string(),
                stderr: format!("Unexpected empty or short tree hash: '{tree_id}'"),
            });
        }
        Ok(tree_id)
    }

    /// Records an explicit baseline snapshot for `session_id` (e.g., at turn start).
    pub fn record_session_baseline(
        &self,
        session_id: impl Into<String>,
    ) -> Result<SnapshotCapture, SnapshotError> {
        let cap = self.capture()?;
        if let Some(tree) = &cap.tree_id {
            self.session_baselines
                .lock()
                .insert(session_id.into(), tree.clone());
        }
        Ok(cap)
    }

    /// Returns the baseline tree recorded for `session_id`, or if none was recorded yet,
    /// reads the repository's `HEAD` tree into the shadow store read-only (never touching
    /// user `.git/index` or `.git/HEAD`) and caches it as the session baseline.
    pub fn ensure_session_baseline(&self, session_id: &str) -> Result<Option<String>, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(None);
        }
        if let Some(existing) = self.session_baselines.lock().get(session_id).cloned() {
            return Ok(Some(existing));
        }
        let _guard = self.op_lock.lock();
        let tree_id = match self.import_worktree_head_tree_readonly_locked() {
            Ok(Some(head_tree)) => head_tree,
            Ok(None) | Err(_) => self.capture_locked()?,
        };
        self.session_baselines
            .lock()
            .insert(session_id.to_string(), tree_id.clone());
        Ok(Some(tree_id))
    }

    fn import_worktree_head_tree_readonly_locked(&self) -> Result<Option<String>, SnapshotError> {
        // Verify HEAD exists read-only on user repo without mutating anything.
        let mut rev = Command::new("git");
        clear_ambient_git_env(&mut rev);
        rev.arg("-C")
            .arg(&self.worktree)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"]);
        let Ok(rev_out) = rev.output() else {
            return Ok(None);
        };
        if !rev_out.status.success() {
            return Ok(None);
        }

        // Fetch HEAD commit objects strictly into shadow_dir (read-only against user worktree).
        let mut fetch = Command::new("git");
        clear_ambient_git_env(&mut fetch);
        fetch
            .env("GIT_DIR", &self.shadow_dir)
            .args(["fetch", "--no-tags", "--quiet"])
            .arg(&self.worktree)
            .arg("HEAD");
        let fetch_out = fetch.output().map_err(|e| SnapshotError::IoError {
            message: format!("Failed to fetch HEAD into shadow repo: {e}"),
        })?;
        if !fetch_out.status.success() {
            return Ok(None);
        }

        let tree_bytes = self.run_shadow_git(&["rev-parse", "--verify", "FETCH_HEAD^{tree}"])?;
        let tree_id = String::from_utf8_lossy(&tree_bytes).trim().to_string();
        if tree_id.len() >= 40 {
            Ok(Some(tree_id))
        } else {
            Ok(None)
        }
    }

    /// Lists all file paths changed between `from_tree` and `to_tree` (capturing current
    /// workspace state if `to_tree` is `None`).
    pub fn files(
        &self,
        from_tree: &str,
        to_tree: Option<&str>,
    ) -> Result<Vec<String>, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(Vec::new());
        }
        let _guard = self.op_lock.lock();
        let target_to = match to_tree {
            Some(t) => t.to_string(),
            None => self.capture_locked()?,
        };
        let raw = self.run_shadow_git(&[
            "-c",
            "core.quotepath=false",
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            from_tree,
            &target_to,
        ])?;
        let mut paths: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect();
        paths.sort();
        Ok(paths)
    }

    /// Computes structured [`FileDiffInfo`] entries between `from_tree` and `to_tree`
    /// (capturing current workspace state if `to_tree` is `None`), optionally filtered to `paths`.
    pub fn diff(
        &self,
        from_tree: &str,
        to_tree: Option<&str>,
        context_lines: usize,
        paths: Option<&[String]>,
    ) -> Result<Vec<FileDiffInfo>, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(Vec::new());
        }
        let _guard = self.op_lock.lock();
        let target_to = match to_tree {
            Some(t) => t.to_string(),
            None => self.capture_locked()?,
        };
        let sanitized_filter = match paths {
            Some(list) => Some(sanitize_relative_paths(list)?),
            None => None,
        };

        let mut args: Vec<String> = vec![
            "-c".into(),
            "core.quotepath=false".into(),
            "diff-tree".into(),
            "--no-commit-id".into(),
            "-r".into(),
            "--name-status".into(),
            "-z".into(),
            from_tree.into(),
            target_to.clone(),
        ];
        if let Some(ref filter) = sanitized_filter {
            if !filter.is_empty() {
                args.push("--".into());
                args.extend(filter.iter().cloned());
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let raw = self.run_shadow_git(&arg_refs)?;

        let status_entries = parse_name_status_nul(&raw);
        let mut results = Vec::with_capacity(status_entries.len());
        let unified_flag = format!("-U{context_lines}");

        for (status, rel_path) in status_entries {
            let (additions, deletions, binary) =
                self.file_numstat_locked(from_tree, &target_to, &rel_path)?;
            let before = if status == FileChangeStatus::Added || binary {
                None
            } else {
                self.read_tree_blob_text_locked(from_tree, &rel_path)
            };
            let after = if status == FileChangeStatus::Deleted || binary {
                None
            } else {
                self.read_tree_blob_text_locked(&target_to, &rel_path)
            };
            let patch_bytes = self.run_shadow_git(&[
                "-c",
                "core.quotepath=false",
                "diff",
                &unified_flag,
                from_tree,
                &target_to,
                "--",
                &rel_path,
            ])?;
            let patch = String::from_utf8_lossy(&patch_bytes).to_string();

            results.push(FileDiffInfo {
                path: rel_path.clone(),
                file: rel_path,
                status,
                additions,
                deletions,
                before,
                after,
                patch,
                binary,
            });
        }
        Ok(results)
    }
}

mod ops;
pub use ops::SnapshotEngineRegistry;
use ops::{clear_ambient_git_env, compute_shadow_dir, parse_name_status_nul, sanitize_relative_paths};
