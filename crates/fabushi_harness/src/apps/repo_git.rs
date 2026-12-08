//! Local Git Checkpoints, Workspace Pull/Unpack, and GitHub Sync helpers
//! (`fabushi_harness::apps::repo_git`).
//!
//! Designed for Desktop and CLI hosts. Every `git` subprocess runs with a minimal environment
//! allowlist, `GIT_TERMINAL_PROMPT=0`, Unix `process_group(0)` isolation, bounded stdout/stderr
//! pipe readers, and strict execution timeouts. Missing `git` binaries degrade gracefully
//! (`Ok(None)`) on init/checkpoint calls so pure-Rust revision workflows never break.

use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::manifest::{SemVer, is_valid_app_slug, validate_safe_archive_rel_path};
use super::package::is_excluded_package_entry;
use super::repo::{MiniAppRevisionTree, RepoError};
use crate::atomic_io::write_file_atomic;
use crate::workspace::normalize_git_path;

/// Default `.gitignore` written into scaffolded or pulled MiniApp workspaces.
pub const MINIAPP_DEFAULT_GITIGNORE: &str = "\
.DS_Store
Thumbs.db
*.fapp
.staged/
node_modules/
target/
__pycache__/
.vscode/
.idea/
";

const LOCAL_GIT_TIMEOUT: Duration = Duration::from_secs(15);
const REMOTE_GIT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_GIT_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(10);

const LOCAL_SAFE_ENV_KEYS: &[&str] = &[
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
];

const REMOTE_EXTRA_ENV_KEYS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    "SSH_AUTH_SOCK",
    "GIT_ASKPASS",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// A single local Git checkpoint commit in a MiniApp project repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCheckpointEntry {
    pub commit_id: String,
    pub short_id: String,
    pub message: String,
    pub author_name: String,
    pub timestamp_rfc3339: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

struct GitCmdOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

/// Initializes a local Git repository for a MiniApp workspace, writes `.gitignore` if absent,
/// configures local repository author metadata when unset, and creates the initial checkpoint
/// commit `chore: initial scaffold (v{initial_version})`.
///
/// Returns `Ok(None)` gracefully if the `git` binary is not present on `PATH`.
pub fn init_miniapp_git_repo(
    project_dir: &Path,
    initial_version: &str,
) -> Result<Option<String>, RepoError> {
    ensure_existing_dir(project_dir)?;
    ensure_default_gitignore(project_dir)?;

    if !is_git_available(project_dir) {
        return Ok(None);
    }

    init_git_dir_if_needed(project_dir)?;
    ensure_local_git_identity(project_dir)?;

    run_git_local_ok(project_dir, &["add", "-A"])?;
    let has_head = run_git_local(project_dir, &["rev-parse", "--verify", "HEAD"])?.success;
    let status = run_git_local_ok(project_dir, &["status", "--porcelain"])?;
    if !has_head || !status.trim().is_empty() {
        let ver = initial_version.trim();
        let msg = if ver.is_empty() {
            "chore: initial scaffold".to_string()
        } else {
            format!("chore: initial scaffold (v{ver})")
        };
        let mut commit_args = vec!["commit", "-m", &msg];
        if !has_head && status.trim().is_empty() {
            commit_args.push("--allow-empty");
        }
        run_git_local_ok(project_dir, &commit_args)?;
    }

    let head = run_git_local_ok(project_dir, &["rev-parse", "HEAD"])?;
    Ok(Some(head.trim().to_string()))
}

/// Stages all non-ignored files in `project_dir`, commits if dirty, and returns the latest
/// [`GitCheckpointEntry`] (`HEAD`). Returns `Ok(None)` if `git` is unavailable or repo has no commits.
pub fn create_git_checkpoint(
    project_dir: &Path,
    message: &str,
) -> Result<Option<GitCheckpointEntry>, RepoError> {
    ensure_existing_dir(project_dir)?;
    if !is_git_available(project_dir) {
        return Ok(None);
    }
    ensure_local_git_identity(project_dir)?;
    run_git_local_ok(project_dir, &["add", "-A"])?;

    let status = run_git_local_ok(project_dir, &["status", "--porcelain"])?;
    if !status.trim().is_empty() {
        let clean_msg = sanitize_commit_message(message, "chore: miniapp checkpoint");
        run_git_local_ok(project_dir, &["commit", "-m", &clean_msg])?;
    }

    let entries = list_git_checkpoints(project_dir, 1)?;
    Ok(entries.into_iter().next())
}

/// Lists up to `limit` recent Git checkpoint commits in `project_dir`, newest first.
pub fn list_git_checkpoints(
    project_dir: &Path,
    limit: usize,
) -> Result<Vec<GitCheckpointEntry>, RepoError> {
    ensure_existing_dir(project_dir)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let has_head = run_git_local(project_dir, &["rev-parse", "--verify", "HEAD"])?.success;
    if !has_head {
        return Ok(Vec::new());
    }
    let limit_arg = limit.to_string();
    let out = run_git_local_ok(
        project_dir,
        &[
            "log",
            "-n",
            &limit_arg,
            "--format=%H%x1f%h%x1f%an%x1f%aI%x1f%D%x1f%s%x1e",
        ],
    )?;
    let mut checkpoints = Vec::new();
    for raw_record in out.split('\x1e') {
        let record = raw_record.trim();
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(6, '\x1f');
        let Some(commit_id) = fields.next() else { continue };
        let Some(short_id) = fields.next() else { continue };
        let Some(author_name) = fields.next() else { continue };
        let Some(timestamp_rfc3339) = fields.next() else { continue };
        let Some(decorations) = fields.next() else { continue };
        let Some(message) = fields.next() else { continue };
        checkpoints.push(GitCheckpointEntry {
            commit_id: commit_id.trim().to_string(),
            short_id: short_id.trim().to_string(),
            message: message.trim().to_string(),
            author_name: author_name.trim().to_string(),
            timestamp_rfc3339: timestamp_rfc3339.trim().to_string(),
            tags: parse_git_tag_decorations(decorations),
        });
    }
    Ok(checkpoints)
}

/// Safely restores the working tree to match `target_commit` and records it as a NEW forward
/// checkpoint commit so prior Git history is never destroyed.
pub fn revert_git_to_checkpoint(
    project_dir: &Path,
    target_commit: &str,
) -> Result<GitCheckpointEntry, RepoError> {
    ensure_existing_dir(project_dir)?;
    let clean_ref = validate_git_commit_ref(target_commit)?;
    let commit_spec = format!("{clean_ref}^{{commit}}");
    let resolved = run_git_local_ok(
        project_dir,
        &["rev-parse", "--verify", "--end-of-options", &commit_spec],
    )?;
    let resolved_sha = resolved.trim().to_string();
    let short_sha = resolved_sha.get(..7).unwrap_or(&resolved_sha).to_string();

    ensure_local_git_identity(project_dir)?;
    run_git_local_ok(project_dir, &["rm", "-rf", "--quiet", "--ignore-unmatch", "--", "."])?;
    let target_files = run_git_local_ok(
        project_dir,
        &["ls-tree", "-r", "--name-only", &resolved_sha],
    )?;
    if !target_files.trim().is_empty() {
        run_git_local_ok(project_dir, &["checkout", &resolved_sha, "--", "."])?;
    }

    let msg = format!("revert: restore checkpoint {short_sha}");
    run_git_local_ok(project_dir, &["commit", "--allow-empty", "-m", &msg])?;
    list_git_checkpoints(project_dir, 1)?
        .into_iter()
        .next()
        .ok_or_else(|| RepoError::GitCommandFailed {
            command: "git log -n 1".to_string(),
            stderr: "revert commit succeeded but HEAD could not be read".to_string(),
        })
}

/// Creates a lightweight or annotated Git tag `v{version}` on the current `HEAD` commit.
pub fn tag_git_release(
    project_dir: &Path,
    version: &str,
    release_notes: Option<&str>,
) -> Result<String, RepoError> {
    ensure_existing_dir(project_dir)?;
    let clean_ver = version.trim().strip_prefix('v').unwrap_or(version.trim());
    if SemVer::parse(clean_ver).is_none() {
        return Err(RepoError::InvalidSemVer(version.to_string()));
    }
    let tag_name = format!("v{clean_ver}");
    if let Some(notes) = release_notes.map(str::trim).filter(|s| !s.is_empty()) {
        ensure_local_git_identity(project_dir)?;
        run_git_local_ok(project_dir, &["tag", "-a", &tag_name, "-m", notes])?;
    } else {
        run_git_local_ok(project_dir, &["tag", &tag_name])?;
    }
    Ok(tag_name)
}

/// Safely unpacks a [`MiniAppRevisionTree`] into `workspace_root/<slug>` (for `fabushi app pull`
/// or Desktop cross-machine restore), enforcing `browser_policy::verify_within_root` confinement,
/// writing files atomically, initializing Git if absent, and creating a checkpoint commit.
pub fn unpack_tree_to_workspace(
    tree: &MiniAppRevisionTree,
    workspace_root: &Path,
    slug: &str,
    commit_message: &str,
) -> Result<PathBuf, RepoError> {
    let clean_slug = slug.trim().to_ascii_lowercase();
    if !is_valid_app_slug(&clean_slug) {
        return Err(RepoError::InvalidPath {
            path: slug.to_string(),
            reason: "invalid MiniApp slug for workspace directory".to_string(),
        });
    }

    fs::create_dir_all(workspace_root)?;
    let canonical_root = normalize_git_path(fs::canonicalize(workspace_root)?);
    let root_str = canonical_root.to_str().ok_or_else(|| {
        RepoError::WorkspaceConfinement("workspace_root is not valid UTF-8".to_string())
    })?;
    let candidate = canonical_root.join(&clean_slug);
    let candidate_str = candidate.to_str().ok_or_else(|| {
        RepoError::WorkspaceConfinement("target workspace path is not valid UTF-8".to_string())
    })?;
    let verified_str =
        browser_policy::verify_within_root(candidate_str, root_str, false).ok_or_else(|| {
            RepoError::WorkspaceConfinement(format!(
                "refusing to unpack MiniApp outside workspace root `{root_str}`"
            ))
        })?;
    let project_dir = PathBuf::from(verified_str);
    fs::create_dir_all(&project_dir)?;
    let canonical_project = normalize_git_path(fs::canonicalize(&project_dir)?);
    let project_root_str = canonical_project.to_str().ok_or_else(|| {
        RepoError::WorkspaceConfinement("project_dir is not valid UTF-8".to_string())
    })?;

    let desired_paths: BTreeSet<String> = tree.files.keys().cloned().collect();
    prune_stale_workspace_files(&canonical_project, &canonical_project, &desired_paths)?;

    for (rel_path, bytes) in &tree.files {
        let clean = validate_safe_archive_rel_path(rel_path).map_err(|reason| {
            RepoError::InvalidPath {
                path: rel_path.clone(),
                reason,
            }
        })?;
        if clean.split('/').any(is_excluded_package_entry) {
            return Err(RepoError::InvalidPath {
                path: clean,
                reason: "refusing to unpack VCS/excluded path into workspace".to_string(),
            });
        }
        let dest = canonical_project.join(&clean);
        let dest_str = dest.to_str().ok_or_else(|| {
            RepoError::WorkspaceConfinement("destination file path is not valid UTF-8".to_string())
        })?;
        if browser_policy::verify_within_root(dest_str, project_root_str, false).is_none() {
            return Err(RepoError::WorkspaceConfinement(format!(
                "file `{clean}` escapes workspace root `{project_root_str}`"
            )));
        }
        if let Ok(meta) = fs::symlink_metadata(&dest) {
            if meta.file_type().is_symlink() {
                return Err(RepoError::WorkspaceConfinement(format!(
                    "refusing to overwrite symlink at `{clean}`"
                )));
            }
        }
        write_file_atomic(&dest, bytes, false)?;
    }

    ensure_default_gitignore(&canonical_project)?;
    if is_git_available(&canonical_project) {
        init_git_dir_if_needed(&canonical_project)?;
        let msg = sanitize_commit_message(commit_message, "chore: pull MiniApp revision");
        let _ = create_git_checkpoint(&canonical_project, &msg)?;
    }

    Ok(canonical_project)
}

/// Generates a GitHub Actions workflow YAML (`.github/workflows/fabushi-publish.yml`) that runs
/// `fabushi app preflight` and `fabushi app publish` on every `v*` release tag push.
pub fn generate_github_publish_workflow(slug: &str, app_id: &str) -> String {
    let safe_slug: String = slug
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let safe_app_id: String = app_id
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect();
    let display_slug = if safe_slug.is_empty() { "miniapp" } else { &safe_slug };
    let display_app_id = if safe_app_id.is_empty() {
        "community.fabushi.miniapp"
    } else {
        &safe_app_id
    };

    format!(
        r#"name: Publish Fabushi MiniApp ({display_slug})

on:
  push:
    tags:
      - "v*"
  workflow_dispatch:

permissions:
  contents: read

env:
  FABUSHI_APP_ID: "{display_app_id}"
  FABUSHI_APP_SLUG: "{display_slug}"

jobs:
  preflight-and-publish:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout repository
        uses: actions/checkout@v4

      - name: Run Fabushi Stage-1 Preflight
        run: fabushi app preflight .

      - name: Publish signed MiniApp to Fabushi Store
        env:
          FABUSHI_API_URL: ${{{{ secrets.FABUSHI_API_URL }}}}
          FABUSHI_API_TOKEN: ${{{{ secrets.FABUSHI_API_TOKEN }}}}
          FABUSHI_DEV_SIGNING_KEY: ${{{{ secrets.FABUSHI_DEV_SIGNING_KEY }}}}
        run: fabushi app publish . --channel stable
"#
    )
}

/// Strictly validates that `raw` is a public `https://github.com/<owner>/<repo>` URL with no
/// credentials, query, fragment, whitespace, or control characters.
pub fn validate_github_https_repo_url(raw: &str) -> Result<String, RepoError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(RepoError::InvalidRemoteUrl(raw.to_string()));
    }
    if !trimmed.starts_with("https://")
        || browser_policy::is_http_with_credentials(trimmed)
        || !browser_policy::is_public_http_url(trimmed)
    {
        return Err(RepoError::InvalidRemoteUrl(raw.to_string()));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| RepoError::InvalidRemoteUrl(raw.to_string()))?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port().is_some()
    {
        return Err(RepoError::InvalidRemoteUrl(raw.to_string()));
    }
    let Some(host) = parsed.host_str() else {
        return Err(RepoError::InvalidRemoteUrl(raw.to_string()));
    };
    if !host.eq_ignore_ascii_case("github.com") {
        return Err(RepoError::InvalidRemoteUrl(format!(
            "remote host `{host}` must be `github.com`"
        )));
    }
    let segments: Vec<&str> = parsed
        .path()
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() != 2
        || segments.iter().any(|s| {
            *s == "."
                || *s == ".."
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
    {
        return Err(RepoError::InvalidRemoteUrl(format!(
            "expected https://github.com/<owner>/<repo>, got `{trimmed}`"
        )));
    }
    Ok(format!("https://github.com/{}/{}", segments[0], segments[1]))
}

/// Validates an HTTPS `github.com` remote URL, binds `origin` in `project_dir`, and pushes the
/// current branch (plus tags when `push_tags` is `true`) with a bounded execution timeout.
pub fn configure_and_push_github_remote(
    project_dir: &Path,
    repo_url: &str,
    push_tags: bool,
) -> Result<String, RepoError> {
    ensure_existing_dir(project_dir)?;
    let clean_url = validate_github_https_repo_url(repo_url)?;
    let has_origin = run_git_local(project_dir, &["remote", "get-url", "origin"])?.success;
    if has_origin {
        run_git_local_ok(project_dir, &["remote", "set-url", "origin", &clean_url])?;
    } else {
        run_git_local_ok(project_dir, &["remote", "add", "origin", &clean_url])?;
    }

    let branch = run_git_local_ok(project_dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let branch_name = branch.trim();
    if branch_name.is_empty() || branch_name == "HEAD" {
        return Err(RepoError::InvalidCommitRef(
            "cannot push detached HEAD; checkout a named branch first".to_string(),
        ));
    }
    let clean_branch = validate_git_commit_ref(branch_name)?;

    run_git_remote_ok(project_dir, &["push", "-u", "origin", "--", &clean_branch])?;
    if push_tags {
        run_git_remote_ok(project_dir, &["push", "origin", "--tags"])?;
    }
    Ok(clean_url)
}

fn ensure_existing_dir(dir: &Path) -> Result<(), RepoError> {
    if !dir.is_dir() {
        return Err(RepoError::InvalidPath {
            path: dir.display().to_string(),
            reason: "directory does not exist".to_string(),
        });
    }
    Ok(())
}

fn ensure_default_gitignore(project_dir: &Path) -> Result<(), RepoError> {
    let gitignore_path = project_dir.join(".gitignore");
    if !gitignore_path.exists() {
        write_file_atomic(&gitignore_path, MINIAPP_DEFAULT_GITIGNORE.as_bytes(), false)?;
    }
    Ok(())
}

fn init_git_dir_if_needed(project_dir: &Path) -> Result<(), RepoError> {
    if project_dir.join(".git").exists() {
        return Ok(());
    }
    let init_main = run_git_local(project_dir, &["init", "-b", "main"])?;
    if !init_main.success {
        run_git_local_ok(project_dir, &["init"])?;
    }
    Ok(())
}

fn ensure_local_git_identity(project_dir: &Path) -> Result<(), RepoError> {
    let has_name = run_git_local(project_dir, &["config", "--local", "user.name"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    if !has_name {
        run_git_local_ok(project_dir, &["config", "--local", "user.name", "Fabushi Studio"])?;
    }
    let has_email = run_git_local(project_dir, &["config", "--local", "user.email"])
        .map(|o| o.success && !o.stdout.trim().is_empty())
        .unwrap_or(false);
    if !has_email {
        run_git_local_ok(
            project_dir,
            &["config", "--local", "user.email", "studio@fabushi.local"],
        )?;
    }
    let _ = run_git_local(project_dir, &["config", "--local", "commit.gpgsign", "false"]);
    Ok(())
}

fn is_git_available(cwd: &Path) -> bool {
    matches!(
        run_git_bounded(cwd, &["--version"], LOCAL_GIT_TIMEOUT, false),
        Ok(out) if out.success
    )
}

fn run_git_local(cwd: &Path, args: &[&str]) -> Result<GitCmdOutput, RepoError> {
    run_git_bounded(cwd, args, LOCAL_GIT_TIMEOUT, false)
}

fn run_git_local_ok(cwd: &Path, args: &[&str]) -> Result<String, RepoError> {
    let out = run_git_local(cwd, args)?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(RepoError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: out.stderr.trim().to_string(),
        })
    }
}

fn run_git_remote_ok(cwd: &Path, args: &[&str]) -> Result<String, RepoError> {
    let out = run_git_bounded(cwd, args, REMOTE_GIT_TIMEOUT, true)?;
    if out.success {
        Ok(out.stdout)
    } else {
        Err(RepoError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: out.stderr.trim().to_string(),
        })
    }
}

fn run_git_bounded(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    allow_network_auth: bool,
) -> Result<GitCmdOutput, RepoError> {
    let clean_cwd = normalize_git_path(cwd.to_path_buf());
    let mut cmd = Command::new("git");
    cmd.env_clear();
    for key in LOCAL_SAFE_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if let Some(ceiling) = clean_cwd.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    if allow_network_auth {
        for key in REMOTE_EXTRA_ENV_KEYS {
            if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }
    } else {
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        #[cfg(unix)]
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null");
        #[cfg(windows)]
        cmd.env("GIT_CONFIG_GLOBAL", "NUL");
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    cmd.current_dir(&clean_cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == ErrorKind::NotFound {
            RepoError::GitUnavailable("`git` executable not found on PATH".to_string())
        } else {
            RepoError::Io(err)
        }
    })?;

    let child_pid = child.id();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_handle = thread::spawn(move || read_bounded_pipe(stdout_pipe));
    let stderr_handle = thread::spawn(move || read_bounded_pipe(stderr_pipe));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if Instant::now() >= deadline => {
                crate::mcp::stdio_pool::kill_process_group(child_pid, true);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            None => thread::sleep(POLL_INTERVAL),
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    let Some(exit_status) = status else {
        return Err(RepoError::GitCommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: format!("timed out after {}s", timeout.as_secs()),
        });
    };

    Ok(GitCmdOutput {
        success: exit_status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn read_bounded_pipe<R: Read>(pipe: Option<R>) -> Vec<u8> {
    let Some(mut reader) = pipe else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < MAX_GIT_OUTPUT_BYTES {
                    let keep = (MAX_GIT_OUTPUT_BYTES - out.len()).min(n);
                    out.extend_from_slice(&chunk[..keep]);
                }
            }
            Err(_) => break,
        }
    }
    out
}

fn parse_git_tag_decorations(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if let Some(tag) = trimmed.strip_prefix("tag: ") {
            let clean = tag.trim();
            if !clean.is_empty() {
                tags.push(clean.to_string());
            }
        }
    }
    tags
}

fn validate_git_commit_ref(raw: &str) -> Result<String, RepoError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | ':' | '?' | '*' | '['))
    {
        return Err(RepoError::InvalidCommitRef(raw.to_string()));
    }
    Ok(trimmed.to_string())
}

fn sanitize_commit_message(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(240)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        fallback.to_string()
    } else {
        clean.to_string()
    }
}

fn prune_stale_workspace_files(
    root: &Path,
    dir: &Path,
    desired_paths: &BTreeSet<String>,
) -> Result<(), RepoError> {
    let entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Err(RepoError::WorkspaceConfinement(format!(
                "refusing to traverse symlink `{}` during workspace unpack",
                path.display()
            )));
        }
        if let Some(name) = entry.file_name().to_str() {
            if is_excluded_package_entry(name) || name == ".gitignore" {
                continue;
            }
        }
        if meta.is_dir() {
            prune_stale_workspace_files(root, &path, desired_paths)?;
            if fs::read_dir(&path)?.next().is_none() {
                let _ = fs::remove_dir(&path);
            }
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).map_err(|e| RepoError::InvalidPath {
                path: path.display().to_string(),
                reason: e.to_string(),
            })?;
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if !desired_paths.contains(&rel_str) {
                fs::remove_file(&path)?;
            }
        }
    }
    Ok(())
}
