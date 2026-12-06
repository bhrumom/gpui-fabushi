//! Isolated workspace leases (`WorkspaceLease`) and concurrency-safe Git worktree manager.
//!
//! Fixes race conditions and stale-metadata failures by enforcing:
//! - In-process per-repository mutex + cross-process `fs2` exclusive file lock.
//! - Strict `git worktree prune -> git worktree list --porcelain -> check/add` sequencing.
//! - Explicit orphan worktree directory & stale metadata cleanup.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, LazyLock};

use fs2::FileExt;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

static REPO_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Errors produced by [`WorkspaceManager`] and [`WorkspaceLease`].
#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error("workspace path `{path}` does not exist or is not a directory")]
    InvalidWorkspaceDir { path: PathBuf },
    #[error("`{path}` is not inside a git repository")]
    NotAGitRepository { path: PathBuf },
    #[error("git repository `{repo_root}` has no commits yet (unborn HEAD)")]
    UnbornHead { repo_root: PathBuf },
    #[error("invalid git branch name `{branch}`")]
    InvalidBranchName { branch: String },
    #[error("branch `{branch}` is already checked out at `{existing_path}`")]
    BranchAlreadyCheckedOut {
        branch: String,
        existing_path: PathBuf,
    },
    #[error("target worktree path `{path}` exists on disk but is not registered in `{repo_root}`")]
    UnregisteredExistingPath { path: PathBuf, repo_root: PathBuf },
    #[error("failed to acquire cross-process lock `{lock_path}`: {reason}")]
    LockFailed { lock_path: PathBuf, reason: String },
    #[error("resolved git repository `{path}` escapes confined workspace `{confine_root}`")]
    PathEscape {
        path: PathBuf,
        confine_root: PathBuf,
    },
    #[error("git command `{command}` failed: {stderr}")]
    GitCommandFailed { command: String, stderr: String },
    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Active worktree entry parsed from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_bare: bool,
    pub is_prunable: bool,
}

/// Summary produced by [`WorkspaceManager::cleanup_orphan_worktrees`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrphanCleanupReport {
    pub pruned_metadata: bool,
    pub removed_orphan_dirs: Vec<PathBuf>,
    pub active_worktrees_retained: usize,
}

/// Isolation variant owned by a [`WorkspaceLease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceLeaseKind {
    /// Shares an existing directory strictly for read-only inspection.
    ReadOnlyInherit { root: PathBuf },
    /// Dedicated isolated git worktree on its own branch.
    GitWorktree {
        repo_root: PathBuf,
        worktree_path: PathBuf,
        branch: String,
    },
    /// Ephemeral scratch directory completely isolated from any repository.
    TempSandbox { temp_dir: PathBuf },
}

/// RAII lease representing an agent/subagent's isolated workspace.
#[derive(Debug)]
pub struct WorkspaceLease {
    lease_id: String,
    kind: WorkspaceLeaseKind,
    worktrees_root: Option<PathBuf>,
    auto_cleanup: bool,
    released: bool,
}

impl WorkspaceLease {
    pub fn lease_id(&self) -> &str {
        &self.lease_id
    }

    pub fn kind(&self) -> &WorkspaceLeaseKind {
        &self.kind
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self.kind, WorkspaceLeaseKind::ReadOnlyInherit { .. })
    }

    /// Returns the working directory path that tools/subagents should execute inside.
    pub fn working_dir(&self) -> &Path {
        match &self.kind {
            WorkspaceLeaseKind::ReadOnlyInherit { root } => root,
            WorkspaceLeaseKind::GitWorktree { worktree_path, .. } => worktree_path,
            WorkspaceLeaseKind::TempSandbox { temp_dir } => temp_dir,
        }
    }

    /// Explicitly releases the lease and performs cleanup for `TempSandbox` or `GitWorktree`
    /// when `cleanup` is `true`.
    pub fn release(mut self, cleanup: bool) -> Result<(), WorkspaceError> {
        self.released = true;
        if !cleanup {
            return Ok(());
        }
        self.cleanup_inner()
    }

    fn cleanup_inner(&self) -> Result<(), WorkspaceError> {
        match &self.kind {
            WorkspaceLeaseKind::ReadOnlyInherit { .. } => Ok(()),
            WorkspaceLeaseKind::TempSandbox { temp_dir } => {
                if temp_dir.exists() {
                    std::fs::remove_dir_all(temp_dir)?;
                }
                Ok(())
            }
            WorkspaceLeaseKind::GitWorktree {
                repo_root,
                worktree_path,
                ..
            } => {
                if let Some(root) = &self.worktrees_root {
                    WorkspaceManager::remove_git_worktree(repo_root, root, worktree_path, true)?;
                }
                Ok(())
            }
        }
    }
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        if self.released || !self.auto_cleanup {
            return;
        }
        self.released = true;
        if let Err(err) = self.cleanup_inner() {
            tracing::warn!(
                lease_id = %self.lease_id,
                error = %err,
                "failed auto-cleaning workspace lease on drop"
            );
        }
    }
}

/// Coordinator for read-only inherited workspaces, temporary sandboxes, and locked git worktrees.
#[derive(Debug, Default)]
pub struct WorkspaceManager;

impl WorkspaceManager {
    /// Acquires a read-only inherited workspace lease over an existing directory.
    pub fn acquire_read_only_inherit(root: &Path) -> Result<WorkspaceLease, WorkspaceError> {
        let canonical = canonical_existing_dir(root)?;
        Ok(WorkspaceLease {
            lease_id: format!("ws_{}", Uuid::new_v4().simple()),
            kind: WorkspaceLeaseKind::ReadOnlyInherit { root: canonical },
            worktrees_root: None,
            auto_cleanup: false,
            released: false,
        })
    }

    /// Acquires an isolated temporary sandbox directory (cleaned up automatically on drop).
    pub fn acquire_temp_sandbox(prefix: &str) -> Result<WorkspaceLease, WorkspaceError> {
        let safe_prefix = sanitize_slug(prefix);
        let temp_dir = tempfile::Builder::new()
            .prefix(&format!("fabushi-{safe_prefix}-"))
            .tempdir()?
            .keep();
        let canonical = normalize_git_path(std::fs::canonicalize(&temp_dir).unwrap_or(temp_dir));
        Ok(WorkspaceLease {
            lease_id: format!("ws_{}", Uuid::new_v4().simple()),
            kind: WorkspaceLeaseKind::TempSandbox {
                temp_dir: canonical,
            },
            worktrees_root: None,
            auto_cleanup: true,
            released: false,
        })
    }

    /// Acquires or reuses an isolated git worktree under `<worktrees_root>/<repo_hash_12>/<slug>`.
    ///
    /// Acquires both an in-process per-repo mutex and a cross-process `fs2` exclusive file lock,
    /// then strictly runs `git worktree prune` -> `git worktree list --porcelain` -> check/add.
    pub fn acquire_git_worktree(
        repo_root: &Path, worktrees_root: &Path, lease_slug: &str,
        preferred_branch: Option<&str>, auto_cleanup_on_drop: bool,
    ) -> Result<WorkspaceLease, WorkspaceError> {
        Self::acquire_git_worktree_inner(
            repo_root, None, worktrees_root, lease_slug, preferred_branch, auto_cleanup_on_drop,
        )
    }

    /// Confined variant of [`Self::acquire_git_worktree`] for multi-tenant server routes:
    /// prevents `git rev-parse` from walking upward above `confine_root` or following `.git`
    /// gitlinks outside `confine_root`.
    pub fn acquire_git_worktree_confined(
        repo_root: &Path, confine_root: &Path, worktrees_root: &Path, lease_slug: &str,
        preferred_branch: Option<&str>, auto_cleanup_on_drop: bool,
    ) -> Result<WorkspaceLease, WorkspaceError> {
        Self::acquire_git_worktree_inner(
            repo_root, Some(confine_root), worktrees_root, lease_slug, preferred_branch,
            auto_cleanup_on_drop,
        )
    }

    fn acquire_git_worktree_inner(
        repo_root: &Path, confine_root: Option<&Path>, worktrees_root: &Path, lease_slug: &str,
        preferred_branch: Option<&str>, auto_cleanup_on_drop: bool,
    ) -> Result<WorkspaceLease, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root = resolve_git_repo_root(&canonical_in, confine_root)?;

        DualRepoLock::with_lock(&actual_root, worktrees_root, || {
            // Ensure repository has an initial commit so worktree creation succeeds cleanly.
            if run_git_ok(&actual_root, &["rev-parse", "--verify", "HEAD"]).is_err() {
                return Err(WorkspaceError::UnbornHead {
                    repo_root: actual_root.clone(),
                });
            }

            let safe_slug = sanitize_slug(lease_slug);
            let hash_dir = repo_hash_12(&actual_root);
            let container_dir = worktrees_root.join(&hash_dir);
            std::fs::create_dir_all(&container_dir)?;
            let canonical_container =
                normalize_git_path(std::fs::canonicalize(&container_dir).unwrap_or(container_dir));
            let target_path = normalize_git_path(canonical_container.join(&safe_slug));

            let explicit_branch = preferred_branch.map(str::trim).filter(|s| !s.is_empty());
            let desired_branch = match explicit_branch {
                Some(branch) => sanitize_branch_name(branch)?,
                None => format!("fabushi/{safe_slug}"),
            };

            // STRICT ORDER: Step 1 — prune stale metadata BEFORE listing worktrees.
            run_git_ok(&actual_root, &["worktree", "prune"])?;

            // STRICT ORDER: Step 2 — list authoritative live worktrees.
            let existing = list_worktrees_unlocked(&actual_root)?;

            // STRICT ORDER: Step 3 — check reuse / conflict / add.
            if target_path.exists() {
                let canonical_target = normalize_git_path(
                    std::fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone()),
                );
                if let Some(entry) = existing.iter().find(|e| e.path == canonical_target) {
                    let actual_branch = entry
                        .branch
                        .clone()
                        .or_else(|| current_branch_name(&canonical_target));
                    if explicit_branch.is_some()
                        && actual_branch.as_deref() != Some(desired_branch.as_str())
                    {
                        return Err(WorkspaceError::BranchAlreadyCheckedOut {
                            branch: actual_branch.unwrap_or_else(|| "HEAD".to_string()),
                            existing_path: canonical_target,
                        });
                    }
                    let current_branch = actual_branch.unwrap_or_else(|| "HEAD".to_string());
                    return Ok(WorkspaceLease {
                        lease_id: format!("ws_{}", Uuid::new_v4().simple()),
                        kind: WorkspaceLeaseKind::GitWorktree {
                            repo_root: actual_root.clone(),
                            worktree_path: canonical_target,
                            branch: current_branch,
                        },
                        worktrees_root: Some(worktrees_root.to_path_buf()),
                        auto_cleanup: auto_cleanup_on_drop,
                        released: false,
                    });
                }
                return Err(WorkspaceError::UnregisteredExistingPath {
                    path: target_path,
                    repo_root: actual_root.clone(),
                });
            }

            let target_str = target_path.to_string_lossy().into_owned();
            let local_ref = format!("refs/heads/{desired_branch}");
            let branch_exists = run_git_raw(
                &actual_root,
                &["show-ref", "--verify", "--quiet", &local_ref],
            )?
            .status
            .success();

            if branch_exists {
                if let Some(checked_out) = existing
                    .iter()
                    .find(|e| e.branch.as_deref() == Some(desired_branch.as_str()))
                {
                    return Err(WorkspaceError::BranchAlreadyCheckedOut {
                        branch: desired_branch,
                        existing_path: checked_out.path.clone(),
                    });
                }
                run_git_ok(
                    &actual_root,
                    &["worktree", "add", "--", &target_str, &desired_branch],
                )?;
            } else {
                run_git_ok(
                    &actual_root,
                    &["worktree", "add", "-b", &desired_branch, "--", &target_str],
                )?;
            }

            let canonical_target =
                normalize_git_path(std::fs::canonicalize(&target_path).unwrap_or(target_path));
            Ok(WorkspaceLease {
                lease_id: format!("ws_{}", Uuid::new_v4().simple()),
                kind: WorkspaceLeaseKind::GitWorktree {
                    repo_root: actual_root.clone(),
                    worktree_path: canonical_target,
                    branch: desired_branch,
                },
                worktrees_root: Some(worktrees_root.to_path_buf()),
                auto_cleanup: auto_cleanup_on_drop,
                released: false,
            })
        })
    }

    /// Removes a registered git worktree safely under the dual repository lock.
    ///
    /// Never removes the main repository root or directories outside `<worktrees_root>/<repo_hash>/`,
    /// and never silently swallows `git worktree remove` failures when `force == false`.
    pub fn remove_git_worktree(
        repo_root: &Path,
        worktrees_root: &Path,
        worktree_path: &Path,
        force: bool,
    ) -> Result<(), WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root = resolve_git_repo_root(&canonical_in, None)?;
        DualRepoLock::with_lock(&actual_root, worktrees_root, || {
            let canonical_wt_root = normalize_git_path(
                std::fs::canonicalize(worktrees_root)
                    .unwrap_or_else(|_| worktrees_root.to_path_buf()),
            );
            let container_dir = normalize_git_path(canonical_wt_root.join(repo_hash_12(&actual_root)));
            let normalized_worktree = normalize_git_path(
                std::fs::canonicalize(worktree_path)
                    .unwrap_or_else(|_| worktree_path.to_path_buf()),
            );
            if normalized_worktree == actual_root {
                return Err(WorkspaceError::InvalidWorkspaceDir {
                    path: normalized_worktree,
                });
            }

            let path_str = normalized_worktree.to_string_lossy().into_owned();
            if normalized_worktree.exists() {
                let mut args = vec!["worktree", "remove"];
                if force {
                    args.push("--force");
                }
                args.push("--");
                args.push(&path_str);
                if let Err(git_err) = run_git_ok(&actual_root, &args) {
                    if !force {
                        return Err(git_err);
                    }
                    // Only permit fallback directory deletion strictly inside this repo's worktree container.
                    let strictly_in_container = normalized_worktree.starts_with(&container_dir)
                        && normalized_worktree != container_dir;
                    if !strictly_in_container {
                        return Err(git_err);
                    }
                    if let Err(io_err) = std::fs::remove_dir_all(&normalized_worktree) {
                        if io_err.kind() != std::io::ErrorKind::NotFound {
                            return Err(WorkspaceError::Io(io_err));
                        }
                    }
                }
            }
            run_git_ok(&actual_root, &["worktree", "prune"])?;
            Ok(())
        })
    }

    /// Lists all active worktrees registered on `repo_root`.
    pub fn list_worktrees(repo_root: &Path) -> Result<Vec<WorktreeEntry>, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root = resolve_git_repo_root(&canonical_in, None)?;
        list_worktrees_unlocked(&actual_root)
    }

    /// Prunes stale git worktree metadata and removes any unregistered orphan directories
    /// left inside `<worktrees_root>/<repo_hash_12>/`.
    pub fn cleanup_orphan_worktrees(
        repo_root: &Path,
        worktrees_root: &Path,
    ) -> Result<OrphanCleanupReport, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root = resolve_git_repo_root(&canonical_in, None)?;
        DualRepoLock::with_lock(&actual_root, worktrees_root, || {
            run_git_ok(&actual_root, &["worktree", "prune"])?;
            let pruned_metadata = true;
            let active_entries = list_worktrees_unlocked(&actual_root)?;
            let active_paths: HashSet<PathBuf> =
                active_entries.iter().map(|e| e.path.clone()).collect();

            let container_dir = worktrees_root.join(repo_hash_12(&actual_root));
            let mut removed_orphan_dirs = Vec::new();
            if container_dir.is_dir() {
                for entry in std::fs::read_dir(&container_dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    let file_type = entry.file_type()?;
                    if file_type.is_symlink() {
                        // Never follow symlinks inside worktree containers; unlink the symlink itself.
                        std::fs::remove_file(&path)?;
                        removed_orphan_dirs.push(normalize_git_path(path));
                        continue;
                    }
                    let canonical = normalize_git_path(
                        std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone()),
                    );
                    if !active_paths.contains(&canonical) {
                        if file_type.is_dir() {
                            std::fs::remove_dir_all(&path)?;
                        } else {
                            std::fs::remove_file(&path)?;
                        }
                        removed_orphan_dirs.push(canonical);
                    }
                }
            }

            Ok(OrphanCleanupReport {
                pruned_metadata,
                removed_orphan_dirs,
                active_worktrees_retained: active_entries.len(),
            })
        })
    }
}

/// Safe dual-level repository lock: in-process mutex (with idle-entry eviction) + cross-process `fs2` lock.
struct DualRepoLock {
    file: File,
}

impl DualRepoLock {
    fn with_lock<T, F>(repo_root: &Path, worktrees_root: &Path, f: F) -> Result<T, WorkspaceError>
    where
        F: FnOnce() -> Result<T, WorkspaceError>,
    {
        std::fs::create_dir_all(worktrees_root)?;
        let mutex = {
            let mut map = REPO_LOCKS.lock();
            Arc::clone(
                map.entry(repo_root.to_path_buf())
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        // Declared BEFORE `_mem_guard` so `_mem_guard` drops first, then idle entry is evicted.
        struct RepoLockEvict {
            key: PathBuf,
            gate: Arc<Mutex<()>>,
        }
        impl Drop for RepoLockEvict {
            fn drop(&mut self) {
                let mut map = REPO_LOCKS.lock();
                if map
                    .get(&self.key)
                    .is_some_and(|arc| Arc::ptr_eq(arc, &self.gate) && Arc::strong_count(arc) == 2)
                {
                    map.remove(&self.key);
                }
            }
        }
        let _evict = RepoLockEvict {
            key: repo_root.to_path_buf(),
            gate: mutex,
        };
        let _mem_guard = _evict.gate.lock();

        let lock_path = worktrees_root.join(format!("{}.lock", repo_hash_12(repo_root)));
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| WorkspaceError::LockFailed {
                lock_path: lock_path.clone(),
                reason: e.to_string(),
            })?;
        file.lock_exclusive()
            .map_err(|e| WorkspaceError::LockFailed {
                lock_path: lock_path.clone(),
                reason: e.to_string(),
            })?;
        let _file_guard = DualRepoLock { file };
        f()
    }
}

impl Drop for DualRepoLock {
    fn drop(&mut self) {
        if let Err(err) = self.file.unlock() {
            tracing::warn!(error = %err, "failed unlocking worktree repository lock file");
        }
    }
}

/// Strips Windows verbatim path prefixes (`\\?\` and `\\?\UNC\`) returned by
/// `std::fs::canonicalize` so paths are accepted by `git.exe` (which otherwise fails with
/// `fatal: could not create leading directories of '//?/C:/...': Invalid argument`).
fn normalize_git_path_str(raw: &str) -> String {
    if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        format!(r"\\{}", &raw[8..])
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

pub(crate) fn normalize_git_path(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(raw) if raw.starts_with(r"\\?\") => PathBuf::from(normalize_git_path_str(raw)),
        _ => path,
    }
}

fn canonical_existing_dir(path: &Path) -> Result<PathBuf, WorkspaceError> {
    if !path.is_dir() {
        return Err(WorkspaceError::InvalidWorkspaceDir {
            path: path.to_path_buf(),
        });
    }
    std::fs::canonicalize(path)
        .map(normalize_git_path)
        .map_err(|_| WorkspaceError::InvalidWorkspaceDir {
            path: path.to_path_buf(),
        })
}

fn resolve_git_repo_root(
    canonical_in: &Path, confine_root: Option<&Path>,
) -> Result<PathBuf, WorkspaceError> {
    let canon_confine = match confine_root {
        Some(root) => {
            let c = canonical_existing_dir(root)?;
            if !canonical_in.starts_with(&c) {
                return Err(WorkspaceError::PathEscape { path: canonical_in.to_path_buf(), confine_root: c });
            }
            Some(c)
        }
        None => None,
    };
    let ceiling = canon_confine
        .as_ref()
        .and_then(|c| c.parent())
        .map(|p| normalize_git_path(p.to_path_buf()));
    let out = run_git_raw_with_ceiling(
        canonical_in, ceiling.as_deref(), &["rev-parse", "--show-toplevel", "--git-common-dir"],
    )?;
    if !out.status.success() {
        return Err(WorkspaceError::NotAGitRepository { path: canonical_in.to_path_buf() });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(toplevel_raw) = lines.next() else {
        return Err(WorkspaceError::NotAGitRepository { path: canonical_in.to_path_buf() });
    };
    let actual_root = normalize_git_path(
        std::fs::canonicalize(toplevel_raw).unwrap_or_else(|_| PathBuf::from(toplevel_raw)),
    );
    if let Some(ref c) = canon_confine {
        let common_raw = lines.next().unwrap_or("");
        let p = PathBuf::from(common_raw);
        let common_path = if p.is_relative() { canonical_in.join(p) } else { p };
        let actual_common =
            normalize_git_path(std::fs::canonicalize(&common_path).unwrap_or(common_path));
        if common_raw.is_empty() || !actual_root.starts_with(c) || !actual_common.starts_with(c) {
            return Err(WorkspaceError::PathEscape { path: actual_root, confine_root: c.clone() });
        }
    }
    Ok(actual_root)
}

fn current_branch_name(cwd: &Path) -> Option<String> {
    let out = run_git_ok(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed == "HEAD" { None } else { Some(trimmed.to_string()) }
}

fn list_worktrees_unlocked(repo_root: &Path) -> Result<Vec<WorktreeEntry>, WorkspaceError> {
    let out = run_git_ok(repo_root, &["worktree", "list", "--porcelain"])?;
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for raw_line in out.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() { entries.push(entry); }
            continue;
        }
        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(prev) = current.take() { entries.push(prev); }
            let p = PathBuf::from(path_str);
            let canonical = normalize_git_path(std::fs::canonicalize(&p).unwrap_or(p));
            current = Some(WorktreeEntry {
                path: canonical, head: None, branch: None, is_bare: false, is_prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                entry.head = Some(head.to_string());
            } else if let Some(branch_ref) = line.strip_prefix("branch ") {
                entry.branch = Some(branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref).to_string());
            } else if line == "bare" {
                entry.is_bare = true;
            } else if line.starts_with("prunable") {
                entry.is_prunable = true;
            }
        }
    }
    if let Some(entry) = current.take() { entries.push(entry); }
    Ok(entries)
}

const GIT_ENV_SCRUB_KEYS: &[&str] = &[
    "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_CEILING_DIRECTORIES",
];

fn run_git_raw_with_ceiling(
    cwd: &Path, ceiling: Option<&Path>, args: &[&str],
) -> Result<std::process::Output, WorkspaceError> {
    let clean_cwd = normalize_git_path(cwd.to_path_buf());
    let mut cmd = Command::new("git");
    for key in GIT_ENV_SCRUB_KEYS { cmd.env_remove(key); }
    if let Some(ceil) = ceiling { cmd.env("GIT_CEILING_DIRECTORIES", ceil); }
    cmd.current_dir(&clean_cwd).args(args).output().map_err(WorkspaceError::Io)
}

fn run_git_raw(cwd: &Path, args: &[&str]) -> Result<std::process::Output, WorkspaceError> {
    run_git_raw_with_ceiling(cwd, None, args)
}

fn run_git_ok(cwd: &Path, args: &[&str]) -> Result<String, WorkspaceError> {
    let out = run_git_raw(cwd, args)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(WorkspaceError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

fn repo_hash_12(repo_root: &Path) -> String {
    let canonical = normalize_git_path(
        std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf()),
    );
    hex::encode(Sha256::digest(canonical.to_string_lossy().as_bytes()))[..12].to_string()
}

const MAX_SLUG_BYTES: usize = 64;
const MAX_BRANCH_NAME_BYTES: usize = 200;

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SLUG_BYTES));
    for ch in raw.chars() {
        out.push(if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') { ch } else { '-' });
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '-');
    let cleaned = if trimmed.is_empty() || trimmed == ".." {
        "lease".to_string()
    } else {
        let mut s = trimmed.to_string();
        while s.contains("..") { s = s.replace("..", "-"); }
        let s = s.trim_matches(|c| c == '.' || c == '-');
        if s.is_empty() { "lease".to_string() } else { s.to_string() }
    };
    if cleaned.len() <= MAX_SLUG_BYTES {
        cleaned
    } else {
        let digest = hex::encode(Sha256::digest(raw.as_bytes()));
        let prefix = cleaned[..MAX_SLUG_BYTES - 13].trim_end_matches(|c| c == '.' || c == '-');
        format!("{}-{}", if prefix.is_empty() { "lease" } else { prefix }, &digest[..12])
    }
}

fn sanitize_branch_name(raw: &str) -> Result<String, WorkspaceError> {
    let trimmed = raw.trim();
    let invalid = trimmed.is_empty()
        || trimmed.len() > MAX_BRANCH_NAME_BYTES
        || trimmed == "@"
        || trimmed.starts_with(['-', '.', '/'])
        || trimmed.ends_with(['.', '/'])
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        || trimmed.split('/').any(|seg| seg.is_empty() || seg.starts_with('.') || seg.ends_with(".lock"));
    if invalid {
        return Err(WorkspaceError::InvalidBranchName { branch: trimmed.to_string() });
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
#[path = "security/workspace_tests.rs"]
mod tests;
