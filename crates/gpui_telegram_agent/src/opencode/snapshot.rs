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

    /// Restores workspace files to `target_tree`. When `paths` is `Some`, ONLY those relative
    /// paths are restored/removed leaving all sibling files completely untouched (`T2-OCF20-05`).
    pub fn restore(
        &self,
        target_tree: &str,
        paths: Option<&[String]>,
    ) -> Result<RestoreReport, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(RestoreReport {
                noop: true,
                target_tree: None,
                restored_files: Vec::new(),
                removed_files: Vec::new(),
            });
        }
        let _guard = self.op_lock.lock();
        self.restore_locked(target_tree, paths)
    }

    fn restore_locked(
        &self,
        target_tree: &str,
        paths: Option<&[String]>,
    ) -> Result<RestoreReport, SnapshotError> {
        let current_tree = self.capture_locked()?;
        let target_files = self.list_tree_files_locked(target_tree)?;
        let current_files = self.list_tree_files_locked(&current_tree)?;

        let filter_set: Option<BTreeSet<String>> = match paths {
            Some(list) => Some(sanitize_relative_paths(list)?.into_iter().collect()),
            None => None,
        };

        let in_scope = |p: &String| match &filter_set {
            Some(set) => set.contains(p),
            None => true,
        };

        let files_to_restore: Vec<String> = target_files
            .iter()
            .filter(|p| in_scope(p))
            .cloned()
            .collect();
        let files_to_remove: Vec<String> = current_files
            .iter()
            .filter(|p| in_scope(p) && !target_files.contains(*p))
            .cloned()
            .collect();

        // Populate shadow index strictly from target_tree, then checkout only files_to_restore.
        self.run_shadow_git(&["read-tree", target_tree])?;
        if !files_to_restore.is_empty() {
            let mut args: Vec<&str> = vec!["checkout-index", "-f", "--"];
            for f in &files_to_restore {
                args.push(f.as_str());
            }
            self.run_shadow_git(&args)?;
        }

        let mut removed = Vec::new();
        for rel in &files_to_remove {
            let full = self.worktree.join(rel);
            if full.exists() && is_safe_child_path(&full, &self.worktree) {
                std::fs::remove_file(&full).map_err(|e| SnapshotError::IoError {
                    message: format!("Failed to remove '{}': {e}", full.display()),
                })?;
                removed.push(rel.clone());
            }
        }

        Ok(RestoreReport {
            noop: false,
            target_tree: Some(target_tree.to_string()),
            restored_files: files_to_restore,
            removed_files: removed,
        })
    }

    /// Restores a heterogeneous map of `path -> snapshot_tree_id` (`restore(Map<path, ID>)`).
    pub fn restore_file_map(
        &self,
        file_trees: &BTreeMap<String, String>,
    ) -> Result<RestoreReport, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(RestoreReport {
                noop: true,
                target_tree: None,
                restored_files: Vec::new(),
                removed_files: Vec::new(),
            });
        }
        let _guard = self.op_lock.lock();
        let mut restored_files = Vec::new();
        let mut removed_files = Vec::new();

        for (raw_path, tree_id) in file_trees {
            let rel = sanitize_single_relative_path(raw_path)?;
            let exists_in_tree = self
                .run_shadow_git(&["cat-file", "-e", &format!("{tree_id}:{rel}")])
                .is_ok();
            if exists_in_tree {
                self.run_shadow_git(&["checkout", tree_id, "--", &rel])?;
                restored_files.push(rel);
            } else {
                let full = self.worktree.join(&rel);
                if full.exists() && is_safe_child_path(&full, &self.worktree) {
                    std::fs::remove_file(&full).map_err(|e| SnapshotError::IoError {
                        message: format!("Failed to remove '{}': {e}", full.display()),
                    })?;
                    removed_files.push(rel);
                }
            }
        }

        Ok(RestoreReport {
            noop: false,
            target_tree: None,
            restored_files,
            removed_files,
        })
    }

    /// Stages a revert for `session_id`:
    /// 1. Captures current post-turn workspace state into `redo_tree` so [`Self::unrevert`] can redo.
    /// 2. When `apply_files == true`, restores `baseline_tree` (or selective `paths`).
    /// 3. Marks `queue_locked = true` (`Effect::Reverted`) until redo or [`Self::commit_revert`].
    pub fn stage_revert(
        &self,
        session_id: &str,
        message_id: Option<String>,
        baseline_tree: Option<&str>,
        apply_files: bool,
        paths: Option<Vec<String>>,
    ) -> Result<RevertOutcome, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(RevertOutcome {
                ok: true,
                status: "noop".to_string(),
                reverted: true,
                staged: true,
                noop: true,
                files_applied: false,
                baseline_tree: None,
                redo_tree: None,
                restored_files: Vec::new(),
                removed_files: Vec::new(),
                queue_edit_blocked: true,
                effect: "Reverted".to_string(),
            });
        }

        let resolved_baseline = match baseline_tree {
            Some(t) => Some(t.to_string()),
            None => self.ensure_session_baseline(session_id)?,
        };

        let _guard = self.op_lock.lock();
        let redo_tree = self.capture_locked()?;
        let report = if apply_files {
            if let Some(ref base) = resolved_baseline {
                self.restore_locked(base, paths.as_deref())?
            } else {
                RestoreReport {
                    noop: false,
                    target_tree: None,
                    restored_files: Vec::new(),
                    removed_files: Vec::new(),
                }
            }
        } else {
            RestoreReport {
                noop: false,
                target_tree: resolved_baseline.clone(),
                restored_files: Vec::new(),
                removed_files: Vec::new(),
            }
        };

        let staged_state = StagedRevertState {
            session_id: session_id.to_string(),
            message_id,
            baseline_tree: resolved_baseline.clone(),
            redo_tree: Some(redo_tree.clone()),
            paths,
            restored_files: report.restored_files.clone(),
            removed_files: report.removed_files.clone(),
            queue_locked: true,
            effect: "Reverted".to_string(),
            staged_at_ms: Utc::now().timestamp_millis(),
        };
        self.staged_reverts
            .lock()
            .insert(session_id.to_string(), staged_state);

        Ok(RevertOutcome {
            ok: true,
            status: "reverted".to_string(),
            reverted: true,
            staged: true,
            noop: false,
            files_applied: apply_files,
            baseline_tree: resolved_baseline,
            redo_tree: Some(redo_tree),
            restored_files: report.restored_files,
            removed_files: report.removed_files,
            queue_edit_blocked: true,
            effect: "Reverted".to_string(),
        })
    }

    /// Redoes a staged revert by restoring the saved `redo_tree` (post-turn file state) and
    /// clearing the staged revert queue lock.
    pub fn unrevert(&self, session_id: &str) -> Result<UnrevertOutcome, SnapshotError> {
        let staged = self
            .staged_reverts
            .lock()
            .remove(session_id)
            .ok_or_else(|| SnapshotError::NoStagedRevert {
                session_id: session_id.to_string(),
            })?;

        if !self.ensure_repo()? {
            return Ok(UnrevertOutcome {
                ok: true,
                status: "unreverted".to_string(),
                unreverted: true,
                noop: true,
                restored_tree: None,
                restored_files: Vec::new(),
                removed_files: Vec::new(),
            });
        }

        let _guard = self.op_lock.lock();
        let report = if let Some(ref redo) = staged.redo_tree {
            self.restore_locked(redo, staged.paths.as_deref())?
        } else {
            RestoreReport {
                noop: false,
                target_tree: None,
                restored_files: Vec::new(),
                removed_files: Vec::new(),
            }
        };

        Ok(UnrevertOutcome {
            ok: true,
            status: "unreverted".to_string(),
            unreverted: true,
            noop: false,
            restored_tree: staged.redo_tree,
            restored_files: report.restored_files,
            removed_files: report.removed_files,
        })
    }

    /// Commits a staged revert on the next user send, unlocking queue edit/reorder operations.
    pub fn commit_revert(&self, session_id: &str) -> Option<StagedRevertState> {
        self.staged_reverts.lock().remove(session_id)
    }

    /// Returns the active staged revert for `session_id` if queue edits are currently blocked.
    pub fn staged_revert(&self, session_id: &str) -> Option<StagedRevertState> {
        self.staged_reverts.lock().get(session_id).cloned()
    }

    /// Returns `true` when `session_id` has an active staged revert blocking queue edit/reorder.
    pub fn is_queue_edit_blocked(&self, session_id: &str) -> bool {
        self.staged_reverts
            .lock()
            .get(session_id)
            .is_some_and(|st| st.queue_locked)
    }

    /// Executes Take-Back after Stop before reply:
    /// - When `files == false` (the default safe take-back contract), **NEVER touches disk**
    ///   so concurrent user edits and untracked files remain 100% intact.
    /// - Returns the restored prompt draft text for composer hydration.
    pub fn take_back(
        &self,
        session_id: &str,
        message_id: Option<String>,
        prompt_text: impl Into<String>,
        files: bool,
    ) -> Result<TakeBackOutcome, SnapshotError> {
        let draft = prompt_text.into();
        let mut files_touched = false;
        if files {
            if let Some(base) = self.ensure_session_baseline(session_id)? {
                let report = self.restore(&base, None)?;
                files_touched =
                    !report.noop && (!report.restored_files.is_empty() || !report.removed_files.is_empty());
            }
        }
        Ok(TakeBackOutcome {
            ok: true,
            status: "taken_back".to_string(),
            session_id: session_id.to_string(),
            message_id,
            draft: draft.clone(),
            prompt: draft.clone(),
            restored_prompt: draft,
            files,
            files_touched,
        })
    }

    /// Packs loose shadow git objects (`git repack -adq`) when at least `min_interval_secs`
    /// has elapsed since the previous pack, serialized cleanly under `init_guard` + `op_lock`.
    pub fn pack_objects_if_due(&self, min_interval_secs: u64) -> Result<bool, SnapshotError> {
        if !self.ensure_repo()? {
            return Ok(false);
        }
        {
            let guard = self.init_guard.lock();
            if let Some(last) = guard.last_pack {
                if last.elapsed() < Duration::from_secs(min_interval_secs) {
                    return Ok(false);
                }
            }
        }
        let _op = self.op_lock.lock();
        self.run_shadow_git(&["repack", "-adq"])?;
        self.init_guard.lock().last_pack = Some(Instant::now());
        Ok(true)
    }

    fn run_shadow_git(&self, args: &[&str]) -> Result<Vec<u8>, SnapshotError> {
        let index_path = self.shadow_dir.join("index");
        let mut cmd = Command::new("git");
        clear_ambient_git_env(&mut cmd);
        cmd.env("GIT_DIR", &self.shadow_dir)
            .env("GIT_WORK_TREE", &self.worktree)
            .env("GIT_INDEX_FILE", &index_path)
            .current_dir(&self.worktree)
            .args(args);
        let output = cmd.output().map_err(|e| SnapshotError::IoError {
            message: format!("Failed to spawn git {:?}: {e}", args),
        })?;
        if !output.status.success() {
            return Err(SnapshotError::GitCommandFailed {
                cmd: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output.stdout)
    }

    fn list_tree_files_locked(&self, tree_id: &str) -> Result<BTreeSet<String>, SnapshotError> {
        let raw = self.run_shadow_git(&[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "-z",
            tree_id,
        ])?;
        Ok(raw
            .split(|b| *b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect())
    }

    fn file_numstat_locked(
        &self,
        from_tree: &str,
        to_tree: &str,
        rel_path: &str,
    ) -> Result<(usize, usize, bool), SnapshotError> {
        let raw = self.run_shadow_git(&[
            "-c",
            "core.quotepath=false",
            "diff",
            "--numstat",
            from_tree,
            to_tree,
            "--",
            rel_path,
        ])?;
        let line = String::from_utf8_lossy(&raw);
        let first = line.lines().next().unwrap_or("");
        let mut parts = first.split('\t');
        let add_s = parts.next().unwrap_or("0").trim();
        let del_s = parts.next().unwrap_or("0").trim();
        if add_s == "-" || del_s == "-" {
            return Ok((0, 0, true));
        }
        let additions = add_s.parse::<usize>().unwrap_or(0);
        let deletions = del_s.parse::<usize>().unwrap_or(0);
        Ok((additions, deletions, false))
    }

    fn read_tree_blob_text_locked(&self, tree_id: &str, rel_path: &str) -> Option<String> {
        let bytes = self
            .run_shadow_git(&["show", &format!("{tree_id}:{rel_path}")])
            .ok()?;
        if bytes.contains(&0) {
            return None;
        }
        Some(String::from_utf8_lossy(&bytes).to_string())
    }
}

/// Thread-safe registry caching one [`ShadowSnapshotEngine`] per `(project_id, worktree)`
/// so HTTP routes and agent tool hooks share shadow repos and staged-revert state cleanly.
#[derive(Debug)]
pub struct SnapshotEngineRegistry {
    data_dir: PathBuf,
    engines: Mutex<HashMap<PathBuf, Arc<ShadowSnapshotEngine>>>,
}

impl SnapshotEngineRegistry {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            engines: Mutex::new(HashMap::new()),
        }
    }

    pub fn engine_for_workspace(
        &self,
        project_id: &str,
        worktree: &Path,
    ) -> Arc<ShadowSnapshotEngine> {
        let canon = std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf());
        let mut map = self.engines.lock();
        map.entry(canon.clone())
            .or_insert_with(|| {
                Arc::new(ShadowSnapshotEngine::new(
                    self.data_dir.clone(),
                    project_id.to_string(),
                    canon,
                ))
            })
            .clone()
    }
}

fn clear_ambient_git_env(cmd: &mut Command) {
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
}

fn compute_shadow_dir(data_dir: &Path, project_id: &str, worktree: &Path) -> PathBuf {
    let safe_project: String = project_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let project_seg = if safe_project.is_empty() {
        "default".to_string()
    } else {
        safe_project
    };
    let digest = Sha256::digest(worktree.to_string_lossy().as_bytes());
    let mut hash = String::with_capacity(16);
    for b in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(&mut hash, "{b:02x}");
    }
    data_dir.join("snapshot").join(project_seg).join(hash)
}

fn sanitize_relative_paths(paths: &[String]) -> Result<Vec<String>, SnapshotError> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        out.push(sanitize_single_relative_path(p)?);
    }
    Ok(out)
}

fn sanitize_single_relative_path(raw: &str) -> Result<String, SnapshotError> {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    if stripped.is_empty() {
        return Err(SnapshotError::InvalidPath {
            path: raw.to_string(),
            reason: "Path must not be empty".to_string(),
        });
    }
    let path = Path::new(stripped);
    if path.is_absolute() {
        return Err(SnapshotError::InvalidPath {
            path: raw.to_string(),
            reason: "Absolute paths are not allowed in snapshot restore".to_string(),
        });
    }
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SnapshotError::InvalidPath {
                    path: raw.to_string(),
                    reason: "Path traversal components are forbidden".to_string(),
                });
            }
            Component::Normal(seg) if seg.to_string_lossy() == ".git" => {
                return Err(SnapshotError::InvalidPath {
                    path: raw.to_string(),
                    reason: "Refusing to mutate user .git metadata".to_string(),
                });
            }
            _ => {}
        }
    }
    Ok(stripped.to_string())
}

fn is_safe_child_path(candidate: &Path, root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if let Ok(canon_parent) = candidate
        .parent()
        .ok_or(())
        .and_then(|p| std::fs::canonicalize(p).map_err(|_| ()))
    {
        if !canon_parent.starts_with(&canon_root) {
            return false;
        }
    }
    !candidate
        .components()
        .any(|c| matches!(c, Component::Normal(s) if s.to_string_lossy() == ".git"))
}

fn parse_name_status_nul(raw: &[u8]) -> Vec<(FileChangeStatus, String)> {
    let tokens: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let code = String::from_utf8_lossy(tokens[i]);
        if code.starts_with('R') || code.starts_with('C') {
            if i + 2 < tokens.len() {
                let new_path = String::from_utf8_lossy(tokens[i + 2]).to_string();
                out.push((FileChangeStatus::Renamed, new_path));
                i += 3;
                continue;
            }
            break;
        }
        if i + 1 < tokens.len() {
            let status = match code.chars().next() {
                Some('A') => FileChangeStatus::Added,
                Some('D') => FileChangeStatus::Deleted,
                _ => FileChangeStatus::Modified,
            };
            let path = String::from_utf8_lossy(tokens[i + 1]).to_string();
            out.push((status, path));
            i += 2;
        } else {
            break;
        }
    }
    out
}
