#![cfg(test)]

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

/// Top-5 Corner #5 regression:
/// 1) `remove_git_worktree(..., force = false)` MUST NOT silently return `Ok(())` on dirty worktrees.
/// 2) `remove_git_worktree(..., force = true)` MUST NEVER delete the main repo or any directory
///    outside `<worktrees_root>/<repo_hash_12>/`.
#[test]
fn remove_git_worktree_propagates_dirty_error_and_refuses_deleting_main_repo_or_external_dir() {
    let repo = init_temp_git_repo();
    let wt_root = tempfile::tempdir().expect("wt root");
    let external = tempfile::tempdir().expect("external dir");
    let sentinel = external.path().join("important.txt");
    std::fs::write(&sentinel, "do not delete").expect("write sentinel");

    let lease = WorkspaceManager::acquire_git_worktree(
        repo.path(),
        wt_root.path(),
        "dirty-wt",
        None,
        false,
    )
    .expect("acquire");
    let wt_path = lease.working_dir().to_path_buf();
    std::fs::write(wt_path.join("untracked.txt"), "dirty").expect("dirty file");

    // 1. force == false MUST fail loudly instead of silently returning Ok(()).
    let dirty_err =
        WorkspaceManager::remove_git_worktree(repo.path(), wt_root.path(), &wt_path, false)
            .expect_err("dirty worktree removal without force must fail");
    assert!(matches!(dirty_err, WorkspaceError::GitCommandFailed { .. }));
    assert!(wt_path.exists());

    // 2. force == true targeting the main repo root MUST fail and leave main repo intact!
    let main_err =
        WorkspaceManager::remove_git_worktree(repo.path(), wt_root.path(), repo.path(), true)
            .expect_err("must refuse removing main repo");
    assert!(matches!(main_err, WorkspaceError::InvalidWorkspaceDir { .. }));
    assert!(repo.path().join("README.md").is_file());

    // 3. force == true targeting an unrelated external directory MUST fail and NOT delete it!
    let ext_err =
        WorkspaceManager::remove_git_worktree(repo.path(), wt_root.path(), external.path(), true)
            .expect_err("must refuse removing external directory outside worktrees container");
    assert!(matches!(ext_err, WorkspaceError::GitCommandFailed { .. }));
    assert!(sentinel.is_file(), "external directory must remain intact");

    // 4. force == true on the legitimate worktree succeeds cleanly.
    lease.release(true).expect("force release");
    assert!(!wt_path.exists());
}

#[test]
fn acquire_git_worktree_rejects_branch_mismatch_flag_injection_and_bounds_huge_slugs() {
    let repo = init_temp_git_repo();
    let wt_root = tempfile::tempdir().expect("wt root");

    // Reject git CLI flag injection and invalid git ref syntax.
    for bad_branch in [
        "-f",
        "--force",
        "--orphan",
        "@",
        "feat@{0}",
        "feat//double",
        "feat/.hidden",
        "feat/sub.lock/x",
        "feat~1",
        "feat^2",
        "feat:bad",
        "feat?bad",
        "feat*bad",
        "feat[0]",
        "feat\\bad",
        "bad.",
        ".leading",
    ] {
        let err = sanitize_branch_name(bad_branch).expect_err(&format!(
            "expected InvalidBranchName for `{bad_branch}`"
        ));
        assert!(matches!(err, WorkspaceError::InvalidBranchName { .. }));
    }

    // Reusing an existing slug with a conflicting explicit preferred_branch must fail loudly.
    let lease = WorkspaceManager::acquire_git_worktree(
        repo.path(),
        wt_root.path(),
        "reuse-slug",
        Some("feature/alpha"),
        false,
    )
    .expect("create feature/alpha");
    let mismatch = WorkspaceManager::acquire_git_worktree(
        repo.path(),
        wt_root.path(),
        "reuse-slug",
        Some("feature/beta"),
        false,
    )
    .expect_err("mismatched preferred_branch must fail");
    assert!(matches!(
        mismatch,
        WorkspaceError::BranchAlreadyCheckedOut { .. }
    ));
    lease.release(true).expect("cleanup");

    // Huge 400-byte slugs are deterministically bounded <= 64 bytes and distinct.
    let huge_a = format!("{}a", "x".repeat(400));
    let huge_b = format!("{}b", "x".repeat(400));
    let slug_a = sanitize_slug(&huge_a);
    let slug_b = sanitize_slug(&huge_b);
    assert!(slug_a.len() <= MAX_SLUG_BYTES);
    assert!(slug_b.len() <= MAX_SLUG_BYTES);
    assert_ne!(slug_a, slug_b);
}

#[cfg(unix)]
#[test]
fn cleanup_orphan_worktrees_unlinks_symlinks_without_deleting_external_target() {
    use std::os::unix::fs::symlink;

    let repo = init_temp_git_repo();
    let wt_root = tempfile::tempdir().expect("wt root");
    let external = tempfile::tempdir().expect("external dir");
    let sentinel = external.path().join("keep.txt");
    std::fs::write(&sentinel, "precious").expect("write sentinel");

    let canonical_repo =
        normalize_git_path(std::fs::canonicalize(repo.path()).expect("canon repo"));
    let container = wt_root.path().join(repo_hash_12(&canonical_repo));
    std::fs::create_dir_all(&container).expect("mkdir container");
    let evil_link = container.join("evil-symlink");
    symlink(external.path(), &evil_link).expect("create symlink");

    let report = WorkspaceManager::cleanup_orphan_worktrees(repo.path(), wt_root.path())
        .expect("cleanup orphans");
    assert_eq!(report.removed_orphan_dirs.len(), 1);
    assert!(std::fs::symlink_metadata(&evil_link).is_err());
    assert!(
        sentinel.is_file(),
        "cleanup must unlink symlink only and never delete target directory"
    );

    // Idle per-repo lock entry should be evicted once no thread holds it.
    assert!(
        !REPO_LOCKS.lock().contains_key(&canonical_repo),
        "idle REPO_LOCKS entry leaked after DualRepoLock release"
    );
}

#[test]
fn acquire_git_worktree_confined_blocks_parent_repo_walk_and_gitlink_escape() {
    let host_parent_git = init_temp_git_repo();
    std::fs::write(host_parent_git.path().join("SECRET_HOST.txt"), "top-secret").expect("secret");
    run_git_ok(host_parent_git.path(), &["add", "SECRET_HOST.txt"]).expect("add");
    run_git_ok(host_parent_git.path(), &["commit", "-m", "secret"]).expect("commit");

    let ws_dir = host_parent_git.path().join("server_runtime").join("u_1");
    let wt_root = host_parent_git.path().join("server_runtime").join("wt_root");
    std::fs::create_dir_all(&ws_dir).expect("mkdir ws_dir");
    std::fs::create_dir_all(&wt_root).expect("mkdir wt_root");

    // 1. Non-git ws_dir nested inside host_parent_git MUST fail with NotAGitRepository (no upward walk!).
    let parent_err = WorkspaceManager::acquire_git_worktree_confined(
        &ws_dir,
        &ws_dir,
        &wt_root,
        "escape-walk",
        Some("wt-escape"),
        false,
    )
    .expect_err("confined worktree must not walk upward to host_parent_git");
    assert!(
        matches!(parent_err, WorkspaceError::NotAGitRepository { .. }),
        "expected NotAGitRepository, got {parent_err:?}"
    );
    let host_wt_dir = host_parent_git.path().join(".git").join("worktrees");
    assert!(
        !host_wt_dir.exists() || std::fs::read_dir(&host_wt_dir).unwrap().count() == 0,
        "host_parent_git/.git/worktrees must remain untouched"
    );

    // 2. .git gitlink file inside ws_dir pointing to host_parent_git/.git MUST fail with PathEscape.
    let evil_gitlink_dir = ws_dir.join("evil_gitlink");
    std::fs::create_dir_all(&evil_gitlink_dir).expect("mkdir evil_gitlink");
    let host_git_dir = normalize_git_path(
        std::fs::canonicalize(host_parent_git.path().join(".git")).expect("canon host .git"),
    );
    std::fs::write(
        evil_gitlink_dir.join(".git"),
        format!("gitdir: {}\n", host_git_dir.display()),
    )
    .expect("write gitlink");
    let gitlink_err = WorkspaceManager::acquire_git_worktree_confined(
        &evil_gitlink_dir,
        &ws_dir,
        &wt_root,
        "escape-gitlink",
        Some("wt-gitlink"),
        false,
    )
    .expect_err("gitlink escaping confine_root must fail");
    assert!(
        matches!(gitlink_err, WorkspaceError::PathEscape { .. }),
        "expected PathEscape for gitlink escape, got {gitlink_err:?}"
    );

    // 3. Positive controls: confined child repo + subdir inside it succeed.
    let legit_repo = ws_dir.join("legit_repo");
    let legit_sub = legit_repo.join("sub");
    std::fs::create_dir_all(&legit_sub).expect("mkdir legit_sub");
    run_git_ok(&legit_repo, &["init"]).expect("git init");
    run_git_ok(&legit_repo, &["config", "user.email", "t@fabushi.local"]).expect("email");
    run_git_ok(&legit_repo, &["config", "user.name", "Test"]).expect("name");
    std::fs::write(legit_repo.join("INSIDE.txt"), "ok").expect("write");
    run_git_ok(&legit_repo, &["add", "INSIDE.txt"]).expect("add");
    run_git_ok(&legit_repo, &["commit", "-m", "init"]).expect("commit");

    let lease_root = WorkspaceManager::acquire_git_worktree_confined(
        &legit_repo,
        &ws_dir,
        &wt_root,
        "legit-root",
        Some("wt-legit-root"),
        false,
    )
    .expect("confined child repo should succeed");
    assert!(lease_root.working_dir().join("INSIDE.txt").is_file());
    assert!(!lease_root.working_dir().join("SECRET_HOST.txt").exists());
    lease_root.release(true).expect("release legit_root");

    let lease_sub = WorkspaceManager::acquire_git_worktree_confined(
        &legit_sub,
        &ws_dir,
        &wt_root,
        "legit-sub",
        Some("wt-legit-sub"),
        false,
    )
    .expect("confined child repo subdir should succeed");
    lease_sub.release(true).expect("release legit_sub");

    // 4. Positive control: ws_dir itself initialized as a git repo succeeds for ws_dir and ws_dir/nested.
    let self_repo_ws = host_parent_git.path().join("server_runtime").join("u_2");
    let self_nested = self_repo_ws.join("nested");
    std::fs::create_dir_all(&self_nested).expect("mkdir self_nested");
    run_git_ok(&self_repo_ws, &["init"]).expect("git init self");
    run_git_ok(&self_repo_ws, &["config", "user.email", "t@fabushi.local"]).expect("email");
    run_git_ok(&self_repo_ws, &["config", "user.name", "Test"]).expect("name");
    std::fs::write(self_repo_ws.join("SELF.txt"), "ok").expect("write self");
    run_git_ok(&self_repo_ws, &["add", "SELF.txt"]).expect("add self");
    run_git_ok(&self_repo_ws, &["commit", "-m", "init self"]).expect("commit self");

    let lease_self = WorkspaceManager::acquire_git_worktree_confined(
        &self_repo_ws,
        &self_repo_ws,
        &wt_root,
        "self-root",
        Some("wt-self-root"),
        false,
    )
    .expect("ws_dir itself as git repo should succeed");
    lease_self.release(true).expect("release self_root");

    let lease_self_nested = WorkspaceManager::acquire_git_worktree_confined(
        &self_nested,
        &self_repo_ws,
        &wt_root,
        "self-nested",
        Some("wt-self-nested"),
        false,
    )
    .expect("subdir inside ws_dir git repo should succeed");
    lease_self_nested.release(true).expect("release self_nested");
}

