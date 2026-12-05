use super::*;

impl ShadowSnapshotEngine {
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

    pub(super) fn run_shadow_git(&self, args: &[&str]) -> Result<Vec<u8>, SnapshotError> {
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

    pub(super) fn list_tree_files_locked(&self, tree_id: &str) -> Result<BTreeSet<String>, SnapshotError> {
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

    pub(super) fn file_numstat_locked(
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

    pub(super) fn read_tree_blob_text_locked(&self, tree_id: &str, rel_path: &str) -> Option<String> {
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

pub(super) fn clear_ambient_git_env(cmd: &mut Command) {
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

pub(super) fn compute_shadow_dir(data_dir: &Path, project_id: &str, worktree: &Path) -> PathBuf {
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

pub(super) fn sanitize_relative_paths(paths: &[String]) -> Result<Vec<String>, SnapshotError> {
    let mut out = Vec::with_capacity(paths.len());
    for p in paths {
        out.push(sanitize_single_relative_path(p)?);
    }
    Ok(out)
}

pub(super) fn sanitize_single_relative_path(raw: &str) -> Result<String, SnapshotError> {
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

pub(super) fn is_safe_child_path(candidate: &Path, root: &Path) -> bool {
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

pub(super) fn parse_name_status_nul(raw: &[u8]) -> Vec<(FileChangeStatus, String)> {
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
