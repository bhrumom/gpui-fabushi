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
        let _ = self.cleanup_inner();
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
        repo_root: &Path,
        worktrees_root: &Path,
        lease_slug: &str,
        preferred_branch: Option<&str>,
        auto_cleanup_on_drop: bool,
    ) -> Result<WorkspaceLease, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root =
            git_repo_root(&canonical_in).ok_or_else(|| WorkspaceError::NotAGitRepository {
                path: canonical_in.clone(),
            })?;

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

            let desired_branch = match preferred_branch.map(str::trim).filter(|s| !s.is_empty()) {
                Some(branch) => sanitize_branch_name(branch)?,
                None => format!("fabushi/{safe_slug}"),
            };

            // STRICT ORDER: Step 1 — prune stale metadata BEFORE listing worktrees.
            let _ = run_git_raw(&actual_root, &["worktree", "prune"]);

            // STRICT ORDER: Step 2 — list authoritative live worktrees.
            let existing = list_worktrees_unlocked(&actual_root)?;

            // STRICT ORDER: Step 3 — check reuse / conflict / add.
            if target_path.exists() {
                let canonical_target = normalize_git_path(
                    std::fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone()),
                );
                if let Some(entry) = existing.iter().find(|e| e.path == canonical_target) {
                    let current_branch = entry
                        .branch
                        .clone()
                        .or_else(|| current_branch_name(&canonical_target))
                        .unwrap_or(desired_branch);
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
                    &["worktree", "add", &target_str, &desired_branch],
                )?;
            } else {
                run_git_ok(
                    &actual_root,
                    &["worktree", "add", "-b", &desired_branch, &target_str],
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
    pub fn remove_git_worktree(
        repo_root: &Path,
        worktrees_root: &Path,
        worktree_path: &Path,
        force: bool,
    ) -> Result<(), WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root =
            git_repo_root(&canonical_in).ok_or_else(|| WorkspaceError::NotAGitRepository {
                path: canonical_in.clone(),
            })?;
        DualRepoLock::with_lock(&actual_root, worktrees_root, || {
            let normalized_worktree = normalize_git_path(worktree_path.to_path_buf());
            let path_str = normalized_worktree.to_string_lossy().into_owned();
            if normalized_worktree.exists() {
                let mut args = vec!["worktree", "remove"];
                if force {
                    args.push("--force");
                }
                args.push(&path_str);
                if run_git_ok(&actual_root, &args).is_err() && force {
                    // Fallback if directory was already detached from git metadata.
                    let _ = std::fs::remove_dir_all(&normalized_worktree);
                }
            }
            let _ = run_git_raw(&actual_root, &["worktree", "prune"]);
            Ok(())
        })
    }

    /// Lists all active worktrees registered on `repo_root`.
    pub fn list_worktrees(repo_root: &Path) -> Result<Vec<WorktreeEntry>, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root =
            git_repo_root(&canonical_in).ok_or_else(|| WorkspaceError::NotAGitRepository {
                path: canonical_in.clone(),
            })?;
        list_worktrees_unlocked(&actual_root)
    }

    /// Prunes stale git worktree metadata and removes any unregistered orphan directories
    /// left inside `<worktrees_root>/<repo_hash_12>/`.
    pub fn cleanup_orphan_worktrees(
        repo_root: &Path,
        worktrees_root: &Path,
    ) -> Result<OrphanCleanupReport, WorkspaceError> {
        let canonical_in = canonical_existing_dir(repo_root)?;
        let actual_root =
            git_repo_root(&canonical_in).ok_or_else(|| WorkspaceError::NotAGitRepository {
                path: canonical_in.clone(),
            })?;
        DualRepoLock::with_lock(&actual_root, worktrees_root, || {
            let pruned_metadata = run_git_raw(&actual_root, &["worktree", "prune"])?
                .status
                .success();
            let active_entries = list_worktrees_unlocked(&actual_root)?;
            let active_paths: HashSet<PathBuf> =
                active_entries.iter().map(|e| e.path.clone()).collect();

            let container_dir = worktrees_root.join(repo_hash_12(&actual_root));
            let mut removed_orphan_dirs = Vec::new();
            if container_dir.is_dir() {
                for entry in std::fs::read_dir(&container_dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    let canonical = normalize_git_path(
                        std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone()),
                    );
                    if !active_paths.contains(&canonical) {
                        if path.is_dir() {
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

/// Safe dual-level repository lock: in-process mutex + cross-process `fs2` exclusive file lock.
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
        let _mem_guard = mutex.lock();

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
        let _ = self.file.unlock();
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

fn git_repo_root(path: &Path) -> Option<PathBuf> {
    let out = run_git_ok(path, &["rev-parse", "--show-toplevel"]).ok()?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    std::fs::canonicalize(trimmed)
        .ok()
        .map(normalize_git_path)
        .or_else(|| Some(normalize_git_path(PathBuf::from(trimmed))))
}

fn current_branch_name(cwd: &Path) -> Option<String> {
    let out = run_git_ok(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let trimmed = out.trim();
    if trimmed.is_empty() || trimmed == "HEAD" {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn list_worktrees_unlocked(repo_root: &Path) -> Result<Vec<WorktreeEntry>, WorkspaceError> {
    let out = run_git_ok(repo_root, &["worktree", "list", "--porcelain"])?;
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;

    for raw_line in out.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(prev) = current.take() {
                entries.push(prev);
            }
            let p = PathBuf::from(path_str);
            let canonical = normalize_git_path(std::fs::canonicalize(&p).unwrap_or(p));
            current = Some(WorktreeEntry {
                path: canonical,
                head: None,
                branch: None,
                is_bare: false,
                is_prunable: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                entry.head = Some(head.to_string());
            } else if let Some(branch_ref) = line.strip_prefix("branch ") {
                let short = branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref);
                entry.branch = Some(short.to_string());
            } else if line == "bare" {
                entry.is_bare = true;
            } else if line.starts_with("prunable") {
                entry.is_prunable = true;
            }
        }
    }
    if let Some(entry) = current.take() {
        entries.push(entry);
    }
    Ok(entries)
}

fn run_git_raw(cwd: &Path, args: &[&str]) -> Result<std::process::Output, WorkspaceError> {
    let clean_cwd = normalize_git_path(cwd.to_path_buf());
    Command::new("git")
        .current_dir(&clean_cwd)
        .args(args)
        .output()
        .map_err(WorkspaceError::Io)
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
    let digest = Sha256::digest(canonical.to_string_lossy().as_bytes());
    hex::encode(digest)[..12].to_string()
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() || trimmed == ".." {
        "lease".to_string()
    } else {
        trimmed.replace("..", "-")
    }
}

fn sanitize_branch_name(raw: &str) -> Result<String, WorkspaceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.ends_with(".lock")
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(WorkspaceError::InvalidBranchName {
            branch: trimmed.to_string(),
        });
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    fn init_temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp repo");
        run_git_ok(dir.path(), &["init"]).expect("git init");
        run_git_ok(dir.path(), &["config", "user.email", "test@fabushi.local"]).expect("git email");
        run_git_ok(dir.path(), &["config", "user.name", "Fabushi Test"]).expect("git name");
        std::fs::write(dir.path().join("README.md"), "# Fabushi\n").expect("write readme");
        run_git_ok(dir.path(), &["add", "README.md"]).expect("git add");
        run_git_ok(dir.path(), &["commit", "-m", "initial commit"]).expect("git commit");
        dir
    }

    #[test]
    fn normalize_git_path_strips_windows_verbatim_and_unc_prefixes() {
        assert_eq!(
            normalize_git_path(PathBuf::from(r"\\?\C:\Users\runner\worktrees\task-alpha")),
            PathBuf::from(r"C:\Users\runner\worktrees\task-alpha")
        );
        assert_eq!(
            normalize_git_path(PathBuf::from(r"\\?\UNC\fileserver\share\repo\task-alpha")),
            PathBuf::from(r"\\fileserver\share\repo\task-alpha")
        );
        assert_eq!(
            normalize_git_path(PathBuf::from(r"\\?\unc\fileserver\share\repo")),
            PathBuf::from(r"\\fileserver\share\repo")
        );
        assert_eq!(
            normalize_git_path(PathBuf::from(r"C:\Users\runner\repo")),
            PathBuf::from(r"C:\Users\runner\repo")
        );
        assert_eq!(
            normalize_git_path(PathBuf::from("/tmp/fabushi/task-alpha")),
            PathBuf::from("/tmp/fabushi/task-alpha")
        );
    }

    #[test]
    fn read_only_and_temp_sandbox_leases_manage_lifecycle() {
        let dir = tempfile::tempdir().expect("dir");
        let ro = WorkspaceManager::acquire_read_only_inherit(dir.path()).expect("ro lease");
        assert!(ro.is_read_only());
        assert_eq!(
            ro.working_dir(),
            normalize_git_path(std::fs::canonicalize(dir.path()).expect("canon"))
        );
        ro.release(true).expect("release ro");
        assert!(dir.path().exists());

        let sandbox = WorkspaceManager::acquire_temp_sandbox("agent").expect("sandbox");
        let sandbox_path = sandbox.working_dir().to_path_buf();
        assert!(sandbox_path.is_dir());
        drop(sandbox);
        assert!(
            !sandbox_path.exists(),
            "temp sandbox must auto-cleanup on drop"
        );
    }

    #[test]
    fn prune_before_list_recovers_after_external_worktree_deletion() {
        let repo = init_temp_git_repo();
        let wt_root = tempfile::tempdir().expect("wt root");

        let lease1 = WorkspaceManager::acquire_git_worktree(
            repo.path(),
            wt_root.path(),
            "task-alpha",
            None,
            false,
        )
        .expect("create worktree");
        let wt_path = lease1.working_dir().to_path_buf();
        assert!(wt_path.join("README.md").is_file());

        // Simulate external directory deletion leaving stale git metadata behind.
        std::fs::remove_dir_all(&wt_path).expect("delete wt externally");

        // Re-acquiring the same slug/branch must succeed immediately because prune runs BEFORE list.
        let lease2 = WorkspaceManager::acquire_git_worktree(
            repo.path(),
            wt_root.path(),
            "task-alpha",
            None,
            false,
        )
        .expect("recreate after prune");
        assert_eq!(lease2.working_dir(), wt_path.as_path());
        lease2.release(true).expect("cleanup worktree");
        assert!(!wt_path.exists());
    }

    #[test]
    fn concurrent_worktree_acquisition_and_orphan_cleanup_succeed() {
        let repo = init_temp_git_repo();
        let wt_root = tempfile::tempdir().expect("wt root");

        let barrier = Arc::new(Barrier::new(6));
        let mut handles = Vec::new();
        for idx in 0..6 {
            let repo_path = repo.path().to_path_buf();
            let root_path = wt_root.path().to_path_buf();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                WorkspaceManager::acquire_git_worktree(
                    &repo_path,
                    &root_path,
                    &format!("worker-{idx}"),
                    None,
                    false,
                )
                .expect("concurrent worktree")
            }));
        }

        let leases: Vec<WorkspaceLease> = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .collect();
        assert_eq!(leases.len(), 6);

        // Plant an unregistered orphan directory inside the container.
        let canonical_repo =
            normalize_git_path(std::fs::canonicalize(repo.path()).expect("canon repo"));
        let orphan = wt_root
            .path()
            .join(repo_hash_12(&canonical_repo))
            .join("stale-orphan-dir");
        std::fs::create_dir_all(&orphan).expect("mkdir orphan");
        std::fs::write(orphan.join("junk.txt"), "orphan").expect("write junk");

        let report = WorkspaceManager::cleanup_orphan_worktrees(repo.path(), wt_root.path())
            .expect("cleanup orphans");
        assert!(report.pruned_metadata);
        assert_eq!(report.removed_orphan_dirs.len(), 1);
        assert!(!orphan.exists());
        // Main repo + 6 active worktrees = 7 active entries retained.
        assert_eq!(report.active_worktrees_retained, 7);

        for lease in leases {
            lease.release(true).expect("release");
        }
    }
}
