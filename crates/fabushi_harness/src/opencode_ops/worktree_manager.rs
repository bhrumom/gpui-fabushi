#![forbid(unsafe_code)]

//! Managed Git Worktrees (`WorktreeManager`) delegating isolated worktree creation/removal
//! to canonical [`crate::workspace::WorkspaceManager`] with multi-tenant confinement guards.

use crate::workspace::{WorkspaceError, WorkspaceLeaseKind, WorkspaceManager};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub id: String,
    pub worktree_id: String,
    pub owner_id: String,
    pub repo_path: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub head_sha: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeError {
    #[error("repository path is not a valid git repository: {0}")]
    InvalidRepo(String),
    #[error("resolved git repository escapes confined workspace: {0}")]
    PathEscape(String),
    #[error("invalid git branch name: {0}")]
    InvalidBranch(String),
    #[error("invalid git base ref: {0}")]
    InvalidBaseRef(String),
    #[error("managed worktree not found: {0}")]
    NotFound(String),
    #[error(
        "worktree '{id}' has uncommitted changes ({dirty_files} item(s)); pass force=true to discard"
    )]
    DirtyWorktree { id: String, dirty_files: usize },
    #[error("git command failed: {0}")]
    GitCommandFailed(String),
}

impl From<WorkspaceError> for WorktreeError {
    fn from(err: WorkspaceError) -> Self {
        match err {
            WorkspaceError::InvalidWorkspaceDir { path }
            | WorkspaceError::NotAGitRepository { path } => {
                Self::InvalidRepo(path.display().to_string())
            }
            WorkspaceError::UnbornHead { repo_root } => {
                Self::InvalidRepo(repo_root.display().to_string())
            }
            WorkspaceError::InvalidBranchName { branch } => Self::InvalidBranch(branch),
            other => Self::GitCommandFailed(other.to_string()),
        }
    }
}

/// Manages isolated git worktrees cleanly outside the primary checkout via canonical
/// [`WorkspaceManager`] (cross-process locked + safe cleanup).
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    worktrees_root: PathBuf,
    records: Arc<RwLock<HashMap<String, WorktreeRecord>>>,
}

impl WorktreeManager {
    pub fn new(worktrees_root: impl Into<PathBuf>) -> Self {
        Self {
            worktrees_root: worktrees_root.into(),
            records: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn worktrees_root(&self) -> &Path {
        &self.worktrees_root
    }

    /// Creates a new isolated git worktree for `repo_path` via [`WorkspaceManager::acquire_git_worktree`].
    pub fn create_worktree(
        &self,
        owner_id: &str,
        repo_path: &Path,
        branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> Result<WorktreeRecord, WorktreeError> {
        self.create_worktree_inner(owner_id, repo_path, None, branch, base_ref)
    }

    /// Confined variant of [`Self::create_worktree`] for multi-tenant server routes: prevents
    /// upward parent-repo traversal and `.git` gitlink escapes outside `confine_root`.
    pub fn create_worktree_confined(
        &self,
        owner_id: &str,
        repo_path: &Path,
        confine_root: &Path,
        branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> Result<WorktreeRecord, WorktreeError> {
        self.create_worktree_inner(owner_id, repo_path, Some(confine_root), branch, base_ref)
    }

    fn create_worktree_inner(
        &self,
        owner_id: &str,
        repo_path: &Path,
        confine_root: Option<&Path>,
        branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> Result<WorktreeRecord, WorktreeError> {
        let canonical_repo = resolve_git_toplevel_inner(repo_path, confine_root)?;
        let branch_name = match branch.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => {
                validate_branch_name(b)?;
                b.to_string()
            }
            None => format!("oc-wt-{}", &Uuid::new_v4().simple().to_string()[..8]),
        };
        let validated_base_ref = match base_ref.map(str::trim).filter(|s| !s.is_empty()) {
            Some(base) => {
                validate_base_ref(base)?;
                Some(base.to_string())
            }
            None => None,
        };

        // If an explicit `base_ref` is provided and the target branch does not yet exist,
        // seed the local branch at `base_ref` so `WorkspaceManager::acquire_git_worktree`
        // checks it out under its dual repository lock without mutating main HEAD.
        let mut created_temp_branch = false;
        if let Some(ref base) = validated_base_ref {
            let exists = git_cmd(&canonical_repo, None)
                .args([
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch_name}"),
                ])
                .status()
                .is_ok_and(|s| s.success());
            if !exists {
                git_stdout(&canonical_repo, &["branch", "--", &branch_name, base])?;
                created_temp_branch = true;
            }
        }

        let wt_id = format!("wt_{}", Uuid::new_v4().simple());
        let lease = match WorkspaceManager::acquire_git_worktree(
            &canonical_repo,
            &self.worktrees_root,
            &wt_id,
            Some(&branch_name),
            false,
        ) {
            Ok(lease) => lease,
            Err(err) => {
                if created_temp_branch {
                    let _ = git_stdout(&canonical_repo, &["branch", "-D", "--", &branch_name]);
                }
                return Err(err.into());
            }
        };

        let (actual_repo, canonical_wt, actual_branch) = match lease.kind() {
            WorkspaceLeaseKind::GitWorktree {
                repo_root,
                worktree_path,
                branch,
            } => (repo_root.clone(), worktree_path.clone(), branch.clone()),
            _ => {
                return Err(WorktreeError::GitCommandFailed(
                    "WorkspaceManager did not return a GitWorktree lease".to_string(),
                ));
            }
        };

        let head_sha = git_stdout(&canonical_wt, &["rev-parse", "HEAD"]).unwrap_or_default();
        let rec = WorktreeRecord {
            id: wt_id.clone(),
            worktree_id: wt_id.clone(),
            owner_id: owner_id.to_string(),
            repo_path: actual_repo,
            path: canonical_wt,
            branch: actual_branch,
            head_sha,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        if let Ok(mut guard) = self.records.write() {
            guard.insert(wt_id, rec.clone());
        }
        Ok(rec)
    }

    pub fn list_worktrees(
        &self,
        owner_id: &str,
        repo_path_filter: Option<&Path>,
        branch_query: Option<&str>,
    ) -> Vec<WorktreeRecord> {
        self.list_worktrees_inner(owner_id, repo_path_filter, None, branch_query)
    }

    /// Confined variant of [`Self::list_worktrees`] preventing parent-repository discovery.
    pub fn list_worktrees_confined(
        &self,
        owner_id: &str,
        repo_path_filter: Option<&Path>,
        confine_root: &Path,
        branch_query: Option<&str>,
    ) -> Vec<WorktreeRecord> {
        self.list_worktrees_inner(owner_id, repo_path_filter, Some(confine_root), branch_query)
    }

    fn list_worktrees_inner(
        &self,
        owner_id: &str,
        repo_path_filter: Option<&Path>,
        confine_root: Option<&Path>,
        branch_query: Option<&str>,
    ) -> Vec<WorktreeRecord> {
        let canonical_filter = repo_path_filter.and_then(|p| {
            resolve_git_toplevel_inner(p, confine_root)
                .ok()
                .or_else(|| {
                    let canon = fs::canonicalize(p)
                        .ok()
                        .map(crate::workspace::normalize_git_path)?;
                    if let Some(root) = confine_root {
                        let canon_root = fs::canonicalize(root)
                            .ok()
                            .map(crate::workspace::normalize_git_path)?;
                        if !canon.starts_with(&canon_root) {
                            return None;
                        }
                    }
                    Some(canon)
                })
        });
        let branch_needle = branch_query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let Ok(guard) = self.records.read() else {
            return Vec::new();
        };
        let mut items: Vec<WorktreeRecord> = guard
            .values()
            .filter(|rec| rec.owner_id == owner_id)
            .filter(|rec| canonical_filter.as_ref().is_none_or(|f| &rec.repo_path == f))
            .filter(|rec| {
                branch_needle
                    .as_ref()
                    .is_none_or(|n| rec.branch.to_ascii_lowercase().contains(n))
            })
            .cloned()
            .collect();
        items.sort_by_key(|r| r.created_at_ms);
        items
    }

    pub fn search_branches(
        &self,
        repo_path: &Path,
        query: Option<&str>,
    ) -> Result<Vec<String>, WorktreeError> {
        self.search_branches_inner(repo_path, None, query)
    }

    /// Confined variant of [`Self::search_branches`] preventing host parent-repo branch leakage.
    pub fn search_branches_confined(
        &self,
        repo_path: &Path,
        confine_root: &Path,
        query: Option<&str>,
    ) -> Result<Vec<String>, WorktreeError> {
        self.search_branches_inner(repo_path, Some(confine_root), query)
    }

    fn search_branches_inner(
        &self,
        repo_path: &Path,
        confine_root: Option<&Path>,
        query: Option<&str>,
    ) -> Result<Vec<String>, WorktreeError> {
        let canonical_repo = resolve_git_toplevel_inner(repo_path, confine_root)?;
        let out = git_stdout(
            &canonical_repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )?;
        let needle = query
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let mut branches: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|b| {
                needle
                    .as_ref()
                    .is_none_or(|q| b.to_ascii_lowercase().contains(q))
            })
            .map(ToString::to_string)
            .collect();
        branches.sort();
        Ok(branches)
    }

    pub fn delete_worktree(
        &self,
        owner_id: &str,
        worktree_id: &str,
        force: bool,
    ) -> Result<WorktreeRecord, WorktreeError> {
        let rec = {
            let guard = self
                .records
                .read()
                .map_err(|_| WorktreeError::NotFound(worktree_id.to_string()))?;
            guard
                .get(worktree_id)
                .filter(|r| r.owner_id == owner_id)
                .cloned()
                .ok_or_else(|| WorktreeError::NotFound(worktree_id.to_string()))?
        };
        if rec.path.is_dir() && !force {
            let porcelain = git_stdout(&rec.path, &["status", "--porcelain"])?;
            let dirty_files = porcelain.lines().filter(|l| !l.trim().is_empty()).count();
            if dirty_files > 0 {
                return Err(WorktreeError::DirtyWorktree {
                    id: rec.id,
                    dirty_files,
                });
            }
        }
        WorkspaceManager::remove_git_worktree(
            &rec.repo_path,
            &self.worktrees_root,
            &rec.path,
            force,
        )?;
        if let Ok(mut guard) = self.records.write() {
            guard.remove(worktree_id);
        }
        Ok(rec)
    }
}

const GIT_ENV_SCRUB_KEYS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
];

fn git_cmd(cwd: &Path, ceiling: Option<&Path>) -> Command {
    let clean_cwd = crate::workspace::normalize_git_path(cwd.to_path_buf());
    let mut cmd = Command::new("git");
    for key in GIT_ENV_SCRUB_KEYS {
        cmd.env_remove(key);
    }
    if let Some(ceil) = ceiling {
        cmd.env("GIT_CEILING_DIRECTORIES", ceil);
    }
    cmd.arg("-C").arg(clean_cwd);
    cmd
}

fn resolve_git_toplevel_inner(
    repo_path: &Path,
    confine_root: Option<&Path>,
) -> Result<PathBuf, WorktreeError> {
    if !repo_path.is_dir() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    let canon_in = fs::canonicalize(repo_path)
        .map(crate::workspace::normalize_git_path)
        .map_err(|_| WorktreeError::InvalidRepo(repo_path.display().to_string()))?;
    let canon_confine = match confine_root {
        Some(root) => {
            let c = fs::canonicalize(root)
                .map(crate::workspace::normalize_git_path)
                .map_err(|_| WorktreeError::PathEscape(repo_path.display().to_string()))?;
            if !canon_in.starts_with(&c) {
                return Err(WorktreeError::PathEscape(canon_in.display().to_string()));
            }
            Some(c)
        }
        None => None,
    };
    let ceiling = canon_confine
        .as_ref()
        .and_then(|c| c.parent())
        .map(|p| crate::workspace::normalize_git_path(p.to_path_buf()));
    let output = git_cmd(&canon_in, ceiling.as_deref())
        .args(["rev-parse", "--show-toplevel", "--git-common-dir"])
        .output()
        .map_err(|_| WorktreeError::InvalidRepo(repo_path.display().to_string()))?;
    if !output.status.success() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(toplevel_raw) = lines.next() else {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    };
    let actual_root = crate::workspace::normalize_git_path(
        fs::canonicalize(toplevel_raw).unwrap_or_else(|_| PathBuf::from(toplevel_raw)),
    );
    if let Some(ref c) = canon_confine {
        let common_raw = lines.next().unwrap_or("");
        let common_path = {
            let p = PathBuf::from(common_raw);
            if p.is_relative() {
                canon_in.join(p)
            } else {
                p
            }
        };
        let actual_common = crate::workspace::normalize_git_path(
            fs::canonicalize(&common_path).unwrap_or(common_path),
        );
        if common_raw.is_empty() || !actual_root.starts_with(c) || !actual_common.starts_with(c) {
            return Err(WorktreeError::PathEscape(actual_root.display().to_string()));
        }
    }
    Ok(actual_root)
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = git_cmd(cwd, None)
        .args(args)
        .output()
        .map_err(|e| WorktreeError::GitCommandFailed(format!("failed to invoke git: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(WorktreeError::GitCommandFailed(stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

const MAX_GIT_REF_BYTES: usize = 200;

fn is_valid_git_ref(trimmed: &str) -> bool {
    !(trimmed.is_empty()
        || trimmed.len() > MAX_GIT_REF_BYTES
        || trimmed == "@"
        || trimmed.starts_with('-')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg.starts_with('.') || seg.ends_with(".lock")))
}

fn validate_branch_name(branch: &str) -> Result<(), WorktreeError> {
    if !is_valid_git_ref(branch) {
        return Err(WorktreeError::InvalidBranch(branch.to_string()));
    }
    Ok(())
}

fn validate_base_ref(base_ref: &str) -> Result<(), WorktreeError> {
    if !is_valid_git_ref(base_ref) {
        return Err(WorktreeError::InvalidBaseRef(base_ref.to_string()));
    }
    Ok(())
}
