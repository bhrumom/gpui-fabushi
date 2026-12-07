//! Content-addressed shadow `.git` snapshot engine under `<data>/snapshot/<project>/<hash>`
//! capturing file and shell mutations without touching the user's `.git` index or `HEAD`,
//! plus Staged Revert, Unrevert (Redo), Take-Back (`files: false`), and per-session tracking (`OC-F20`).

use super::sha256_hex;
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock, Weak};
use thiserror::Error;

pub const DEFAULT_PACK_INTERVAL_SECS: u64 = 600;
pub const EMPTY_GIT_TREE_ID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

static INITIALIZED_SHADOW_REPOS: OnceLock<Mutex<HashSet<(PathBuf, PathBuf)>>> = OnceLock::new();
static SHADOW_DIR_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();

fn initialized_shadow_repos() -> &'static Mutex<HashSet<(PathBuf, PathBuf)>> {
    INITIALIZED_SHADOW_REPOS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn shared_op_lock_for(shadow_dir: &Path) -> Arc<Mutex<()>> {
    let mut map = SHADOW_DIR_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock();
    if let Some(existing) = map.get(shadow_dir).and_then(Weak::upgrade) {
        return existing;
    }
    if map.len() >= 256 {
        map.retain(|_, weak| weak.strong_count() > 0);
    }
    let lock = Arc::new(Mutex::new(()));
    map.insert(shadow_dir.to_path_buf(), Arc::downgrade(&lock));
    lock
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotMode { ShadowGit, Noop }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCapture {
    pub tree_id: Option<String>,
    pub mode: SnapshotMode,
    pub noop: bool,
    pub captured_at_ms: i64,
}

impl SnapshotCapture {
    pub fn noop() -> Self {
        Self { tree_id: None, mode: SnapshotMode::Noop, noop: true, captured_at_ms: Utc::now().timestamp_millis() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus { Added, Modified, Deleted, Renamed }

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    pub noop: bool,
    pub target_tree: Option<String>,
    pub restored_files: Vec<String>,
    pub removed_files: Vec<String>,
}

impl RestoreReport {
    fn empty(noop: bool, target_tree: Option<String>) -> Self {
        Self { noop, target_tree, restored_files: Vec::new(), removed_files: Vec::new() }
    }
}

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

#[derive(Debug)]
pub struct ShadowSnapshotEngine {
    data_dir: PathBuf,
    project_id: String,
    worktree: PathBuf,
    shadow_dir: PathBuf,
    init_guard: Mutex<bool>,
    op_lock: Arc<Mutex<()>>,
    staged_reverts: Mutex<HashMap<String, StagedRevertState>>,
    session_baselines: Mutex<HashMap<String, String>>,
}

impl ShadowSnapshotEngine {
    pub fn new(
        data_dir: impl Into<PathBuf>,
        project_id: impl Into<String>,
        worktree: impl Into<PathBuf>,
    ) -> Self {
        let (data_dir, project_id) = (data_dir.into(), project_id.into());
        let worktree = canonical_worktree(&worktree.into());
        let shadow_dir = compute_shadow_dir(&data_dir, &project_id, &worktree);
        let op_lock = shared_op_lock_for(&shadow_dir);
        Self {
            data_dir,
            project_id,
            worktree,
            shadow_dir,
            init_guard: Mutex::new(false),
            op_lock,
            staged_reverts: Mutex::new(HashMap::new()),
            session_baselines: Mutex::new(HashMap::new()),
        }
    }

    pub fn data_dir(&self) -> &Path { &self.data_dir }
    pub fn project_id(&self) -> &str { &self.project_id }
    pub fn worktree(&self) -> &Path { &self.worktree }
    pub fn shadow_dir(&self) -> &Path { &self.shadow_dir }

    pub fn is_git_worktree(&self) -> bool {
        if !self.worktree.is_dir() { return false; }
        if self.worktree.join(".git").exists() { return true; }
        clean_git_cmd()
            .arg("-C")
            .arg(&self.worktree)
            .args(["rev-parse", "--is-inside-work-tree"])
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
    }

    pub fn ensure_repo(&self) -> Result<bool, SnapshotError> {
        if !self.is_git_worktree() { return Ok(false); }
        let repo_ready = self.shadow_dir.join("HEAD").is_file()
            && self.shadow_dir.join("objects").is_dir();
        let cache_key = (self.worktree.clone(), self.shadow_dir.clone());
        if repo_ready && initialized_shadow_repos().lock().contains(&cache_key) {
            *self.init_guard.lock() = true;
            return Ok(true);
        }
        let mut initialized = self.init_guard.lock();
        if *initialized && repo_ready {
            initialized_shadow_repos().lock().insert(cache_key);
            return Ok(true);
        }
        std::fs::create_dir_all(&self.shadow_dir).map_err(|e| SnapshotError::IoError {
            message: format!("Failed to create shadow snapshot dir '{}': {e}", self.shadow_dir.display()),
        })?;
        if !(self.shadow_dir.join("HEAD").is_file() && self.shadow_dir.join("objects").is_dir()) {
            let out = clean_git_cmd()
                .args(["init", "--bare", "--quiet"])
                .arg(&self.shadow_dir)
                .output()
                .map_err(|e| SnapshotError::IoError { message: format!("Failed to spawn git init --bare: {e}") })?;
            if !out.status.success() {
                return Err(SnapshotError::GitCommandFailed {
                    cmd: "git init --bare".to_string(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
        }
        for (k, v) in [("core.autocrlf", "false"), ("core.quotepath", "false"), ("gc.auto", "0")] {
            let _ = self.run_shadow_git(&["config", k, v]);
        }
        *initialized = true;
        let mut cache = initialized_shadow_repos().lock();
        if cache.len() >= 1024 {
            cache.clear();
        }
        cache.insert(cache_key);
        Ok(true)
    }

    pub fn capture(&self) -> Result<SnapshotCapture, SnapshotError> {
        if !self.ensure_repo()? { return Ok(SnapshotCapture::noop()); }
        let _guard = self.op_lock.lock();
        Ok(SnapshotCapture {
            tree_id: Some(self.capture_locked()?),
            mode: SnapshotMode::ShadowGit,
            noop: false,
            captured_at_ms: Utc::now().timestamp_millis(),
        })
    }

    /// Runs [`Self::capture`] on Tokio's blocking pool so async callers never stall runtime workers.
    pub async fn capture_async(self) -> Result<SnapshotCapture, SnapshotError> {
        tokio::task::spawn_blocking(move || self.capture())
            .await
            .map_err(|e| SnapshotError::IoError {
                message: format!("Shadow snapshot blocking task failed: {e}"),
            })?
    }

    /// Runs [`Self::capture`] on Tokio's blocking pool for an `Arc<ShadowSnapshotEngine>`.
    pub async fn capture_in_blocking(self: &Arc<Self>) -> Result<SnapshotCapture, SnapshotError> {
        let engine = Arc::clone(self);
        tokio::task::spawn_blocking(move || engine.capture())
            .await
            .map_err(|e| SnapshotError::IoError {
                message: format!("Shadow snapshot blocking task failed: {e}"),
            })?
    }

    fn capture_locked(&self) -> Result<String, SnapshotError> {
        // Preserve Git's index stat cache by running `git add -A` incrementally without clearing
        // the index first; `git add -A` still captures added, modified, and deleted files accurately.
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

    pub fn ensure_session_baseline(&self, session_id: &str) -> Result<Option<String>, SnapshotError> {
        if !self.ensure_repo()? { return Ok(None); }
        if let Some(existing) = self.session_baselines.lock().get(session_id).cloned() {
            return Ok(Some(existing));
        }
        let _guard = self.op_lock.lock();
        let tree_id = match self.import_worktree_head_tree_readonly_locked() {
            Ok(Some(head_tree)) => head_tree,
            Ok(None) | Err(_) => self.capture_locked()?,
        };
        self.session_baselines.lock().insert(session_id.to_string(), tree_id.clone());
        Ok(Some(tree_id))
    }

    fn import_worktree_head_tree_readonly_locked(&self) -> Result<Option<String>, SnapshotError> {
        let has_head = clean_git_cmd()
            .arg("-C")
            .arg(&self.worktree)
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !has_head { return Ok(None); }
        let fetch_out = clean_git_cmd()
            .env("GIT_DIR", &self.shadow_dir)
            .args(["fetch", "--no-tags", "--quiet"])
            .arg(&self.worktree)
            .arg("HEAD")
            .output()
            .map_err(|e| SnapshotError::IoError { message: format!("Failed to fetch HEAD into shadow repo: {e}") })?;
        if !fetch_out.status.success() { return Ok(None); }
        let tree_bytes = self.run_shadow_git(&["rev-parse", "--verify", "FETCH_HEAD^{tree}"])?;
        let tree_id = String::from_utf8_lossy(&tree_bytes).trim().to_string();
        Ok((tree_id.len() >= 40).then_some(tree_id))
    }

    pub fn files(&self, from_tree: &str, to_tree: Option<&str>) -> Result<Vec<String>, SnapshotError> {
        if !self.ensure_repo()? { return Ok(Vec::new()); }
        let _guard = self.op_lock.lock();
        let target_to = self.resolve_to_tree_locked(to_tree)?;
        let raw = self.run_shadow_git(&[
            "-c", "core.quotepath=false", "diff-tree", "--no-commit-id", "--name-only", "-r", "-z", from_tree, &target_to,
        ])?;
        let mut paths = split_nul_strings(&raw);
        paths.sort();
        Ok(paths)
    }

    pub fn diff(
        &self,
        from_tree: &str,
        to_tree: Option<&str>,
        context_lines: usize,
        paths: Option<&[String]>,
    ) -> Result<Vec<FileDiffInfo>, SnapshotError> {
        if !self.ensure_repo()? { return Ok(Vec::new()); }
        let _guard = self.op_lock.lock();
        let target_to = self.resolve_to_tree_locked(to_tree)?;
        let sanitized_filter = paths.map(sanitize_relative_paths).transpose()?;
        let mut args: Vec<String> = vec![
            "-c".into(), "core.quotepath=false".into(), "diff-tree".into(),
            "--no-commit-id".into(), "-r".into(), "--name-status".into(), "-z".into(),
            from_tree.into(), target_to.clone(),
        ];
        if let Some(ref filter) = sanitized_filter {
            if !filter.is_empty() {
                args.push("--".into());
                args.extend(filter.iter().cloned());
            }
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let status_entries = parse_name_status_nul(&self.run_shadow_git(&arg_refs)?);
        let unified_flag = format!("-U{context_lines}");
        let mut results = Vec::with_capacity(status_entries.len());

        for (status, rel_path) in status_entries {
            let (additions, deletions, binary) = self.file_numstat_locked(from_tree, &target_to, &rel_path)?;
            let before = (status != FileChangeStatus::Added && !binary)
                .then(|| self.read_tree_blob_text_locked(from_tree, &rel_path))
                .flatten();
            let after = (status != FileChangeStatus::Deleted && !binary)
                .then(|| self.read_tree_blob_text_locked(&target_to, &rel_path))
                .flatten();
            let patch = String::from_utf8_lossy(&self.run_shadow_git(&[
                "-c", "core.quotepath=false", "diff", &unified_flag, from_tree, &target_to, "--", &rel_path,
            ])?)
            .to_string();
            results.push(FileDiffInfo {
                path: rel_path.clone(), file: rel_path, status, additions, deletions, before, after, patch, binary,
            });
        }
        Ok(results)
    }

    pub fn restore(&self, target_tree: &str, paths: Option<&[String]>) -> Result<RestoreReport, SnapshotError> {
        if !self.ensure_repo()? { return Ok(RestoreReport::empty(true, None)); }
        let _guard = self.op_lock.lock();
        self.restore_locked(target_tree, paths)
    }

    fn restore_locked(&self, target_tree: &str, paths: Option<&[String]>) -> Result<RestoreReport, SnapshotError> {
        let current_tree = self.capture_locked()?;
        let target_files = self.list_tree_files_locked(target_tree)?;
        let current_files = self.list_tree_files_locked(&current_tree)?;
        let filter_set: Option<BTreeSet<String>> = paths
            .map(|l| sanitize_relative_paths(l).map(|v| v.into_iter().collect()))
            .transpose()?;
        let in_scope = |p: &String| filter_set.as_ref().is_none_or(|set| set.contains(p));
        let files_to_restore: Vec<String> = target_files.iter().filter(|p| in_scope(p)).cloned().collect();
        let files_to_remove: Vec<String> = current_files
            .iter()
            .filter(|p| in_scope(p) && !target_files.contains(*p))
            .cloned()
            .collect();

        self.run_shadow_git(&["read-tree", target_tree])?;
        if !files_to_restore.is_empty() {
            let mut args: Vec<&str> = vec!["checkout-index", "-f", "--"];
            args.extend(files_to_restore.iter().map(String::as_str));
            self.run_shadow_git(&args)?;
        }
        let mut removed = Vec::new();
        for rel in &files_to_remove {
            if self.remove_safe_worktree_file(rel)? { removed.push(rel.clone()); }
        }
        Ok(RestoreReport {
            noop: false, target_tree: Some(target_tree.to_string()), restored_files: files_to_restore, removed_files: removed,
        })
    }

    pub fn restore_file_map(&self, file_trees: &BTreeMap<String, String>) -> Result<RestoreReport, SnapshotError> {
        if !self.ensure_repo()? { return Ok(RestoreReport::empty(true, None)); }
        let _guard = self.op_lock.lock();
        let (mut restored_files, mut removed_files) = (Vec::new(), Vec::new());
        for (raw_path, tree_id) in file_trees {
            let rel = sanitize_single_relative_path(raw_path)?;
            if self.run_shadow_git(&["cat-file", "-e", &format!("{tree_id}:{rel}")]).is_ok() {
                self.run_shadow_git(&["checkout", tree_id, "--", &rel])?;
                restored_files.push(rel);
            } else if self.remove_safe_worktree_file(&rel)? {
                removed_files.push(rel);
            }
        }
        Ok(RestoreReport { noop: false, target_tree: None, restored_files, removed_files })
    }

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
                ok: true, status: "noop".into(), reverted: true, staged: true, noop: true,
                files_applied: false, baseline_tree: None, redo_tree: None,
                restored_files: Vec::new(), removed_files: Vec::new(),
                queue_edit_blocked: true, effect: "Reverted".into(),
            });
        }
        let resolved_baseline = match baseline_tree {
            Some(t) => Some(t.to_string()),
            None => self.ensure_session_baseline(session_id)?,
        };
        let _guard = self.op_lock.lock();
        let redo_tree = self.capture_locked()?;
        let report = match (apply_files, resolved_baseline.as_deref()) {
            (true, Some(base)) => self.restore_locked(base, paths.as_deref())?,
            _ => RestoreReport::empty(false, resolved_baseline.clone()),
        };
        self.staged_reverts.lock().insert(
            session_id.to_string(),
            StagedRevertState {
                session_id: session_id.to_string(), message_id, baseline_tree: resolved_baseline.clone(),
                redo_tree: Some(redo_tree.clone()), paths,
                restored_files: report.restored_files.clone(), removed_files: report.removed_files.clone(),
                queue_locked: true, effect: "Reverted".into(), staged_at_ms: Utc::now().timestamp_millis(),
            },
        );
        Ok(RevertOutcome {
            ok: true, status: "reverted".into(), reverted: true, staged: true, noop: false,
            files_applied: apply_files, baseline_tree: resolved_baseline, redo_tree: Some(redo_tree),
            restored_files: report.restored_files, removed_files: report.removed_files,
            queue_edit_blocked: true, effect: "Reverted".into(),
        })
    }

    pub fn unrevert(&self, session_id: &str) -> Result<UnrevertOutcome, SnapshotError> {
        let staged = self.staged_reverts.lock().remove(session_id).ok_or_else(|| {
            SnapshotError::NoStagedRevert { session_id: session_id.to_string() }
        })?;
        if !self.ensure_repo()? {
            return Ok(UnrevertOutcome {
                ok: true, status: "unreverted".into(), unreverted: true, noop: true,
                restored_tree: None, restored_files: Vec::new(), removed_files: Vec::new(),
            });
        }
        let _guard = self.op_lock.lock();
        let report = match staged.redo_tree.as_deref() {
            Some(redo) => self.restore_locked(redo, staged.paths.as_deref())?,
            None => RestoreReport::empty(false, None),
        };
        Ok(UnrevertOutcome {
            ok: true, status: "unreverted".into(), unreverted: true, noop: false,
            restored_tree: staged.redo_tree, restored_files: report.restored_files, removed_files: report.removed_files,
        })
    }

    pub fn commit_revert(&self, session_id: &str) -> Option<StagedRevertState> {
        self.staged_reverts.lock().remove(session_id)
    }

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
                files_touched = !report.noop && (!report.restored_files.is_empty() || !report.removed_files.is_empty());
            }
        }
        Ok(TakeBackOutcome {
            ok: true, status: "taken_back".into(), session_id: session_id.to_string(), message_id,
            draft: draft.clone(), prompt: draft.clone(), restored_prompt: draft, files, files_touched,
        })
    }

    fn resolve_to_tree_locked(&self, to_tree: Option<&str>) -> Result<String, SnapshotError> {
        match to_tree { Some(t) => Ok(t.to_string()), None => self.capture_locked() }
    }

    fn remove_safe_worktree_file(&self, rel: &str) -> Result<bool, SnapshotError> {
        let full = self.worktree.join(rel);
        if full.exists() && is_safe_child_path(&full, &self.worktree) {
            std::fs::remove_file(&full).map_err(|e| SnapshotError::IoError {
                message: format!("Failed to remove '{}': {e}", full.display()),
            })?;
            return Ok(true);
        }
        Ok(false)
    }

    fn run_shadow_git(&self, args: &[&str]) -> Result<Vec<u8>, SnapshotError> {
        let output = clean_git_cmd()
            .env("GIT_DIR", &self.shadow_dir)
            .env("GIT_WORK_TREE", &self.worktree)
            .env("GIT_INDEX_FILE", self.shadow_dir.join("index"))
            .current_dir(&self.worktree)
            .args(args)
            .output()
            .map_err(|e| SnapshotError::IoError { message: format!("Failed to spawn git {args:?}: {e}") })?;
        if !output.status.success() {
            return Err(SnapshotError::GitCommandFailed {
                cmd: format!("git {}", args.join(" ")),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output.stdout)
    }

    fn list_tree_files_locked(&self, tree_id: &str) -> Result<BTreeSet<String>, SnapshotError> {
        let raw = self.run_shadow_git(&["-c", "core.quotepath=false", "ls-tree", "-r", "--name-only", "-z", tree_id])?;
        Ok(split_nul_strings(&raw).into_iter().collect())
    }

    fn file_numstat_locked(&self, from_tree: &str, to_tree: &str, rel_path: &str) -> Result<(usize, usize, bool), SnapshotError> {
        let raw = self.run_shadow_git(&["-c", "core.quotepath=false", "diff", "--numstat", from_tree, to_tree, "--", rel_path])?;
        let line = String::from_utf8_lossy(&raw);
        let mut parts = line.lines().next().unwrap_or("").split('\t');
        let (add_s, del_s) = (parts.next().unwrap_or("0").trim(), parts.next().unwrap_or("0").trim());
        if add_s == "-" || del_s == "-" { return Ok((0, 0, true)); }
        Ok((add_s.parse().unwrap_or(0), del_s.parse().unwrap_or(0), false))
    }

    fn read_tree_blob_text_locked(&self, tree_id: &str, rel_path: &str) -> Option<String> {
        let bytes = self.run_shadow_git(&["show", &format!("{tree_id}:{rel_path}")]).ok()?;
        (!bytes.contains(&0)).then(|| String::from_utf8_lossy(&bytes).to_string())
    }
}

#[derive(Debug)]
pub struct SnapshotEngineRegistry {
    data_dir: PathBuf,
    engines: Mutex<HashMap<PathBuf, Arc<ShadowSnapshotEngine>>>,
}

impl SnapshotEngineRegistry {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self { data_dir: data_dir.into(), engines: Mutex::new(HashMap::new()) }
    }

    pub fn engine_for_workspace(&self, project_id: &str, worktree: &Path) -> Arc<ShadowSnapshotEngine> {
        let canon = canonical_worktree(worktree);
        let mut map = self.engines.lock();
        map.entry(canon.clone())
            .or_insert_with(|| Arc::new(ShadowSnapshotEngine::new(self.data_dir.clone(), project_id.to_string(), canon)))
            .clone()
    }
}

fn canonical_worktree(worktree: &Path) -> PathBuf {
    crate::workspace::normalize_git_path(
        std::fs::canonicalize(worktree).unwrap_or_else(|_| worktree.to_path_buf()),
    )
}

fn clean_git_cmd() -> Command {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"] {
        cmd.env_remove(var);
    }
    cmd
}

fn split_nul_strings(raw: &[u8]) -> Vec<String> {
    raw.split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect()
}

fn compute_shadow_dir(data_dir: &Path, project_id: &str, worktree: &Path) -> PathBuf {
    let safe: String = project_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    let project_seg = if safe.is_empty() { "default" } else { safe.as_str() };
    let hash = &sha256_hex(worktree.to_string_lossy().as_bytes())[..16];
    data_dir.join("snapshot").join(project_seg).join(hash)
}

fn sanitize_relative_paths(paths: &[String]) -> Result<Vec<String>, SnapshotError> {
    paths.iter().map(|p| sanitize_single_relative_path(p)).collect()
}

fn sanitize_single_relative_path(raw: &str) -> Result<String, SnapshotError> {
    let normalized = raw.trim().replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    let invalid = |reason: &str| SnapshotError::InvalidPath { path: raw.to_string(), reason: reason.to_string() };
    if stripped.is_empty() { return Err(invalid("Path must not be empty")); }
    let path = Path::new(stripped);
    if path.is_absolute() { return Err(invalid("Absolute paths are not allowed in snapshot restore")); }
    for comp in path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(invalid("Path traversal components are forbidden"));
            }
            Component::Normal(seg) if seg.to_string_lossy() == ".git" => {
                return Err(invalid("Refusing to mutate user .git metadata"));
            }
            _ => {}
        }
    }
    Ok(stripped.to_string())
}

fn is_safe_child_path(candidate: &Path, root: &Path) -> bool {
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if let Some(Ok(canon_parent)) = candidate.parent().map(std::fs::canonicalize) {
        if !canon_parent.starts_with(&canon_root) { return false; }
    }
    !candidate.components().any(|c| matches!(c, Component::Normal(s) if s.to_string_lossy() == ".git"))
}

fn parse_name_status_nul(raw: &[u8]) -> Vec<(FileChangeStatus, String)> {
    let tokens: Vec<&[u8]> = raw.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
    let (mut out, mut i) = (Vec::new(), 0usize);
    while i < tokens.len() {
        let code = String::from_utf8_lossy(tokens[i]);
        if code.starts_with('R') || code.starts_with('C') {
            if i + 2 < tokens.len() {
                out.push((FileChangeStatus::Renamed, String::from_utf8_lossy(tokens[i + 2]).to_string()));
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
            out.push((status, String::from_utf8_lossy(tokens[i + 1]).to_string()));
            i += 2;
        } else {
            break;
        }
    }
    out
}
