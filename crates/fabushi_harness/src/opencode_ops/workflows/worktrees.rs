use super::*;

/// Metadata record for a managed isolated git worktree.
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

/// Errors produced by [`WorktreeManager`].
#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorktreeError {
    #[error("repository path is not a valid git repository: {0}")]
    InvalidRepo(String),
    #[error("invalid git branch name: {0}")]
    InvalidBranch(String),
    #[error("managed worktree not found: {0}")]
    NotFound(String),
    #[error(
        "worktree '{id}' has uncommitted changes ({dirty_files} item(s)); pass force=true to discard"
    )]
    DirtyWorktree { id: String, dirty_files: usize },
    #[error("git command failed: {0}")]
    GitCommandFailed(String),
}

/// Manages isolated git worktrees cleanly outside the primary checkout.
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

    /// Creates a new isolated git worktree for `repo_path` on `branch` (creating the branch if it
    /// does not already exist).
    pub fn create_worktree(
        &self,
        owner_id: &str,
        repo_path: &Path,
        branch: Option<&str>,
        base_ref: Option<&str>,
    ) -> Result<WorktreeRecord, WorktreeError> {
        let canonical_repo = resolve_git_toplevel(repo_path)?;
        let branch_name = match branch.map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => {
                validate_branch_name(b)?;
                b.to_string()
            }
            None => format!("oc-wt-{}", &Uuid::new_v4().simple().to_string()[..8]),
        };

        fs::create_dir_all(&self.worktrees_root).map_err(|e| {
            WorktreeError::GitCommandFailed(format!(
                "failed to create worktrees root '{}': {e}",
                self.worktrees_root.display()
            ))
        })?;

        let wt_id = format!("wt_{}", Uuid::new_v4().simple());
        let wt_path = self.worktrees_root.join(&wt_id);

        let branch_exists = git_branch_exists(&canonical_repo, &branch_name);
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&canonical_repo)
            .arg("worktree")
            .arg("add")
            .arg("-q");
        if branch_exists {
            cmd.arg(&wt_path).arg(&branch_name);
        } else {
            cmd.arg("-b").arg(&branch_name).arg(&wt_path);
            if let Some(base) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
                cmd.arg(base);
            }
        }

        let output = cmd
            .output()
            .map_err(|e| WorktreeError::GitCommandFailed(format!("spawn git failed: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(WorktreeError::GitCommandFailed(format!(
                "git worktree add failed: {stderr}"
            )));
        }

        let head_sha = git_stdout(&wt_path, &["rev-parse", "HEAD"]).unwrap_or_default();
        let canonical_wt = fs::canonicalize(&wt_path).unwrap_or(wt_path);

        let rec = WorktreeRecord {
            id: wt_id.clone(),
            worktree_id: wt_id.clone(),
            owner_id: owner_id.to_string(),
            repo_path: canonical_repo,
            path: canonical_wt,
            branch: branch_name,
            head_sha,
            created_at_ms: Utc::now().timestamp_millis(),
        };

        if let Ok(mut guard) = self.records.write() {
            guard.insert(wt_id, rec.clone());
        }
        Ok(rec)
    }

    /// Lists managed worktrees belonging to `owner_id`, optionally filtered by `repo_path` and a
    /// case-insensitive `branch_query` substring.
    pub fn list_worktrees(
        &self,
        owner_id: &str,
        repo_path_filter: Option<&Path>,
        branch_query: Option<&str>,
    ) -> Vec<WorktreeRecord> {
        let canonical_filter = repo_path_filter.and_then(|p| {
            resolve_git_toplevel(p)
                .ok()
                .or_else(|| fs::canonicalize(p).ok())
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
            .filter(|rec| {
                if let Some(ref filter_repo) = canonical_filter {
                    if &rec.repo_path != filter_repo {
                        return false;
                    }
                }
                if let Some(ref needle) = branch_needle {
                    if !rec.branch.to_ascii_lowercase().contains(needle) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();
        items.sort_by_key(|r| r.created_at_ms);
        items
    }

    /// Searches local git branches in `repo_path` matching `query` (case-insensitive substring).
    pub fn search_branches(
        &self,
        repo_path: &Path,
        query: Option<&str>,
    ) -> Result<Vec<String>, WorktreeError> {
        let canonical_repo = resolve_git_toplevel(repo_path)?;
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
            .filter(|b| match &needle {
                Some(q) => b.to_ascii_lowercase().contains(q),
                None => true,
            })
            .map(ToString::to_string)
            .collect();
        branches.sort();
        Ok(branches)
    }

    /// Removes a managed worktree.
    ///
    /// When `force == false`, inspects `git status --porcelain` inside the worktree and refuses
    /// with [`WorktreeError::DirtyWorktree`] (mapped to HTTP 409) if any uncommitted or untracked
    /// changes exist. When `force == true` or clean, removes only the worktree directory and never
    /// mutates the main repository checkout.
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
            let dirty_lines: Vec<&str> = porcelain
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            if !dirty_lines.is_empty() {
                return Err(WorktreeError::DirtyWorktree {
                    id: rec.id,
                    dirty_files: dirty_lines.len(),
                });
            }
        }

        if rec.path.exists() {
            let mut cmd = Command::new("git");
            cmd.arg("-C")
                .arg(&rec.repo_path)
                .arg("worktree")
                .arg("remove");
            if force {
                cmd.arg("--force");
            }
            cmd.arg(&rec.path);
            let output = cmd
                .output()
                .map_err(|e| WorktreeError::GitCommandFailed(format!("spawn git failed: {e}")))?;
            if !output.status.success() {
                if force {
                    let _ = fs::remove_dir_all(&rec.path);
                    let _ = Command::new("git")
                        .arg("-C")
                        .arg(&rec.repo_path)
                        .args(["worktree", "prune"])
                        .output();
                } else {
                    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    return Err(WorktreeError::GitCommandFailed(format!(
                        "git worktree remove failed: {stderr}"
                    )));
                }
            }
        }

        if rec.path.exists() {
            let _ = fs::remove_dir_all(&rec.path);
        }
        let _ = Command::new("git")
            .arg("-C")
            .arg(&rec.repo_path)
            .args(["worktree", "prune"])
            .output();

        if let Ok(mut guard) = self.records.write() {
            guard.remove(worktree_id);
        }
        Ok(rec)
    }
}

fn resolve_git_toplevel(repo_path: &Path) -> Result<PathBuf, WorktreeError> {
    if !repo_path.is_dir() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    let out = git_stdout(repo_path, &["rev-parse", "--show-toplevel"])
        .map_err(|_| WorktreeError::InvalidRepo(repo_path.display().to_string()))?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err(WorktreeError::InvalidRepo(repo_path.display().to_string()));
    }
    Ok(fs::canonicalize(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed)))
}

fn git_branch_exists(repo_path: &Path, branch: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(repo_path)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()
        .is_ok_and(|s| s.success())
}

fn git_stdout(cwd: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(|e| WorktreeError::GitCommandFailed(format!("failed to invoke git: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(WorktreeError::GitCommandFailed(stderr));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn validate_branch_name(branch: &str) -> Result<(), WorktreeError> {
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains(' ')
        || branch.contains('\\')
        || branch.contains('\0')
        || branch.ends_with(".lock")
        || branch.ends_with('/')
    {
        return Err(WorktreeError::InvalidBranch(branch.to_string()));
    }
    Ok(())
}
