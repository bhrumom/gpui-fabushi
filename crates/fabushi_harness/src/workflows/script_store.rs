//! Managed internal script materialization, isolated workflow workdir setup,
//! and safe login-shell `PATH` resolution for zero-token `ShellScript` execution.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::atomic_io::write_file_atomic;

/// Prepared execution parameters for a `RunOp::ShellScript` step.
#[derive(Debug, Clone)]
pub struct PreparedScriptExec {
    pub program: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub script_path: Option<PathBuf>,
    pub hydrated_path: String,
}

/// Validates a path segment (`workflow_id` or `node_id`) against directory traversal or control bytes.
pub fn validate_managed_segment(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(format!("{label} must be 1..=128 characters"));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| {
            c.is_control()
                || !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        })
    {
        return Err(format!(
            "{label} `{trimmed}` contains invalid path characters (allowed: [a-zA-Z0-9._-])"
        ));
    }
    Ok(trimmed.to_string())
}

/// Returns the managed scripts directory `<workflows_root>/<workflow_id>/scripts`.
pub fn workflow_scripts_dir(workflows_root: &Path, workflow_id: &str) -> Result<PathBuf, String> {
    let safe_wf = validate_managed_segment("workflow_id", workflow_id)?;
    Ok(workflows_root.join(safe_wf).join("scripts"))
}

/// Returns and ensures the managed working directory `<workflows_root>/<workflow_id>/work`.
pub fn ensure_workflow_workdir(
    workflows_root: &Path,
    workflow_id: &str,
) -> Result<PathBuf, String> {
    let safe_wf = validate_managed_segment("workflow_id", workflow_id)?;
    let dir = workflows_root.join(safe_wf).join("work");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed creating workflow workdir `{}`: {e}", dir.display()))?;
    harden_dir_0700(&dir);
    Ok(dir)
}

/// Returns and ensures the screenshots directory `<workflows_root>/<workflow_id>/screenshots`.
pub fn ensure_workflow_screenshot_dir(
    workflows_root: &Path,
    workflow_id: &str,
) -> Result<PathBuf, String> {
    let safe_wf = validate_managed_segment("workflow_id", workflow_id)?;
    let dir = workflows_root.join(safe_wf).join("screenshots");
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "failed creating workflow screenshots dir `{}`: {e}",
            dir.display()
        )
    })?;
    harden_dir_0700(&dir);
    Ok(dir)
}

/// Atomically writes `inline_script` into `<workflows_root>/<workflow_id>/scripts/<node_id>.<ext>`
/// with owner-only `0600` permissions on Unix.
pub fn materialize_inline_script(
    workflows_root: &Path,
    workflow_id: &str,
    node_id: &str,
    interpreter: &str,
    inline_script: &str,
) -> Result<PathBuf, String> {
    let scripts_dir = workflow_scripts_dir(workflows_root, workflow_id)?;
    let safe_node = validate_managed_segment("node_id", node_id)?;
    std::fs::create_dir_all(&scripts_dir).map_err(|e| {
        format!(
            "failed creating managed scripts dir `{}`: {e}",
            scripts_dir.display()
        )
    })?;
    harden_dir_0700(&scripts_dir);

    let ext = interpreter_extension(interpreter);
    let script_path = scripts_dir.join(format!("{safe_node}.{ext}"));
    write_file_atomic(&script_path, inline_script.as_bytes(), true)
        .map_err(|e| format!("failed writing managed script `{}`: {e}", script_path.display()))?;
    Ok(script_path)
}

/// Resolves program, args, workdir, and safe hydrated `PATH` for a `ShellScript` op.
///
/// Guarantees:
/// - Inline scripts are atomically written into `<workflows_root>/<workflow_id>/scripts/` with `0600` perms.
/// - Working directory NEVER silently defaults to `/` (uses explicit `cwd`, or `<workflows_root>/<wf>/work`,
///   or a safe fallback under `std::env::temp_dir()/fabushi-workflow-work/<wf>`).
/// - Hydrates safe standard CLI paths (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, etc.)
///   so GUI-launched macOS `.app` bundles find `python3`/`node`/`bash` cleanly while preserving sandbox isolation.
#[allow(clippy::too_many_arguments)]
pub fn prepare_script_execution(
    workflows_root: Option<&Path>,
    workflow_id: &str,
    node_id: &str,
    program: &str,
    args: &[String],
    interpreter: Option<&str>,
    inline_script: Option<&str>,
    explicit_cwd: Option<&str>,
) -> Result<PreparedScriptExec, String> {
    let hydrated_path = build_safe_script_path();
    let effective_root = match workflows_root {
        Some(root) => root.to_path_buf(),
        None => std::env::temp_dir().join("fabushi-workflows-managed"),
    };

    let workdir = match explicit_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p == Path::new("/") {
                return Err("refusing to run workflow script with `/` as working directory".to_string());
            }
            p
        }
        None => ensure_workflow_workdir(&effective_root, workflow_id)?,
    };

    if let Some(code) = inline_script {
        let interp_raw = interpreter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let p = program.trim();
                (!p.is_empty()).then_some(p)
            })
            .unwrap_or("sh");
        let resolved_interp = resolve_program_in_path(interp_raw, &hydrated_path);
        let script_path = materialize_inline_script(
            &effective_root,
            workflow_id,
            node_id,
            interp_raw,
            code,
        )?;
        let mut final_args = Vec::with_capacity(args.len() + 1);
        final_args.push(script_path.to_string_lossy().to_string());
        final_args.extend(args.iter().cloned());
        return Ok(PreparedScriptExec {
            program: resolved_interp,
            args: final_args,
            workdir,
            script_path: Some(script_path),
            hydrated_path,
        });
    }

    let raw_prog = program.trim();
    if raw_prog.is_empty() {
        return Err("ShellScript requires either non-empty `program` or `inline_script`".to_string());
    }
    let resolved_prog = resolve_program_in_path(raw_prog, &hydrated_path);
    Ok(PreparedScriptExec {
        program: resolved_prog,
        args: args.to_vec(),
        workdir,
        script_path: None,
        hydrated_path,
    })
}

/// Removes the managed directory `<workflows_root>/<workflow_id>` when a workflow is deleted.
pub fn cleanup_workflow_dir(workflows_root: &Path, workflow_id: &str) {
    if let Ok(safe_wf) = validate_managed_segment("workflow_id", workflow_id) {
        let dir = workflows_root.join(safe_wf);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Builds a deduplicated, safe `PATH` containing existing `PATH` entries plus standard
/// macOS/Linux/user CLI locations (Homebrew, `/usr/local/bin`, `~/.local/bin`, `~/.pyenv/shims`,
/// NVM/Cargo bin) without ever invoking an untrusted shell or leaking secrets.
pub fn build_safe_script_path() -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push_if_new = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if let Some(current) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&current) {
            push_if_new(p);
        }
    }

    for candidate in [
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_dir() {
            push_if_new(p);
        }
    }

    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [".local/bin", ".pyenv/shims", ".cargo/bin", ".nvm/current/bin"] {
            let p = home.join(rel);
            if p.is_dir() {
                push_if_new(p);
            }
        }
    }

    std::env::join_paths(dirs)
        .map(|os| os.to_string_lossy().to_string())
        .unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string())
}

/// Resolves a bare executable name (e.g. `python3`, `node`, `sh`) against `hydrated_path`
/// so sandboxed spawns (`sandbox-exec` / `bwrap`) execute the concrete binary path directly.
pub fn resolve_program_in_path(program: &str, hydrated_path: &str) -> String {
    if program.contains('/') || program.contains('\\') {
        return program.to_string();
    }
    for dir in std::env::split_paths(hydrated_path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return candidate.to_string_lossy().to_string();
        }
    }
    program.to_string()
}

fn interpreter_extension(interpreter: &str) -> &'static str {
    let base = Path::new(interpreter)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(interpreter)
        .to_ascii_lowercase();
    match base.as_str() {
        "python" | "python3" | "python3.11" | "python3.12" | "python3.13" => "py",
        "node" | "nodejs" | "deno" | "bun" => "mjs",
        "bash" | "sh" | "zsh" | "dash" => "sh",
        "ruby" => "rb",
        _ => "script",
    }
}

fn harden_dir_0700(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}
