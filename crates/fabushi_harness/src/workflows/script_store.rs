//! Managed internal script materialization, PEP 723 inline Python metadata parsing,
//! isolated workflow workdir setup, and safe login-shell `PATH` resolution for zero-token
//! `ShellScript` execution.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_io::write_file_atomic;

const MAX_PEP723_SCAN_BYTES: u64 = 64 * 1024;

/// Parsed PEP 723 inline Python script metadata (`# /// script ... # ///`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Pep723Metadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_python: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// Prepared execution parameters for a `RunOp::ShellScript` step.
#[derive(Debug, Clone)]
pub struct PreparedScriptExec {
    pub program: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub script_path: Option<PathBuf>,
    pub hydrated_path: String,
    pub pep723: Option<Pep723Metadata>,
    pub used_uv: bool,
    pub pep723_note: Option<String>,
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

/// Parses a PEP 723 inline metadata block (`# /// script` ... `# ///`) from Python script source.
///
/// Returns `Ok(None)` when no block is present, `Ok(Some(meta))` when valid, or `Err(msg)` when
/// an opening `# /// script` fence is unclosed or malformed.
pub fn parse_pep723_metadata(source: &str) -> Result<Option<Pep723Metadata>, String> {
    let mut in_block = false;
    let mut found_block = false;
    let mut toml_lines: Vec<String> = Vec::new();

    for raw_line in source.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !in_block {
            if line.trim_end() == "# /// script" {
                if found_block {
                    return Err(
                        "multiple PEP 723 `# /// script` metadata blocks are forbidden".to_string(),
                    );
                }
                in_block = true;
                found_block = true;
            }
            continue;
        }
        if line.trim_end() == "# ///" {
            in_block = false;
            break;
        }
        if let Some(rest) = line.strip_prefix("# ") {
            toml_lines.push(rest.to_string());
        } else if line == "#" {
            toml_lines.push(String::new());
        } else {
            return Err(format!(
                "invalid PEP 723 line inside `# /// script` block (must start with `# ` or `#`): `{line}`"
            ));
        }
    }

    if in_block {
        return Err("unclosed PEP 723 `# /// script` block (missing `# ///`)".to_string());
    }
    if !found_block {
        return Ok(None);
    }

    let body = toml_lines.join("\n");
    parse_pep723_toml_body(&body).map(Some)
}

/// Resolves program, args, workdir, PEP 723 runner (`uv run --script` or `python3`),
/// and safe hydrated `PATH` for a `ShellScript` op.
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
    prepare_script_execution_with_path(
        workflows_root,
        workflow_id,
        node_id,
        program,
        args,
        interpreter,
        inline_script,
        explicit_cwd,
        &hydrated_path,
    )
}

/// Deterministic variant of [`prepare_script_execution`] accepting an explicit `hydrated_path`
/// (useful for unit testing `uv` vs `python3` fallback without mutating process environment).
#[allow(clippy::too_many_arguments)]
pub fn prepare_script_execution_with_path(
    workflows_root: Option<&Path>,
    workflow_id: &str,
    node_id: &str,
    program: &str,
    args: &[String],
    interpreter: Option<&str>,
    inline_script: Option<&str>,
    explicit_cwd: Option<&str>,
    hydrated_path: &str,
) -> Result<PreparedScriptExec, String> {
    let effective_root = match workflows_root {
        Some(root) => root.to_path_buf(),
        None => std::env::temp_dir().join("fabushi-workflows-managed"),
    };

    let workdir = match explicit_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(dir) => {
            let p = PathBuf::from(dir);
            if p == Path::new("/") {
                return Err(
                    "refusing to run workflow script with `/` as working directory".to_string(),
                );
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
        let resolved_interp = resolve_program_in_path(interp_raw, hydrated_path);
        let script_path = materialize_inline_script(
            &effective_root,
            workflow_id,
            node_id,
            interp_raw,
            code,
        )?;

        let pep723 = if is_python_interpreter(interp_raw) {
            parse_pep723_metadata(code)?
        } else {
            None
        };

        let (final_program, final_args, used_uv, pep723_note) = resolve_pep723_command(
            &resolved_interp,
            &script_path,
            args,
            pep723.as_ref(),
            hydrated_path,
        );

        return Ok(PreparedScriptExec {
            program: final_program,
            args: final_args,
            workdir,
            script_path: Some(script_path),
            hydrated_path: hydrated_path.to_string(),
            pep723,
            used_uv,
            pep723_note,
        });
    }

    let raw_prog = program.trim();
    if raw_prog.is_empty() {
        return Err("ShellScript requires either non-empty `program` or `inline_script`".to_string());
    }
    let resolved_prog = resolve_program_in_path(raw_prog, hydrated_path);

    if is_python_interpreter(raw_prog) {
        if let Some((script_file, trailing_args)) = find_external_python_script_arg(args, &workdir)
        {
            if let Some(source) = read_bounded_script_head(&script_file) {
                if let Some(meta) = parse_pep723_metadata(&source)? {
                    let (final_program, final_args, used_uv, pep723_note) =
                        resolve_pep723_command(
                            &resolved_prog,
                            &script_file,
                            trailing_args,
                            Some(&meta),
                            hydrated_path,
                        );
                    return Ok(PreparedScriptExec {
                        program: final_program,
                        args: final_args,
                        workdir,
                        script_path: Some(script_file),
                        hydrated_path: hydrated_path.to_string(),
                        pep723: Some(meta),
                        used_uv,
                        pep723_note,
                    });
                }
            }
        }
    }

    Ok(PreparedScriptExec {
        program: resolved_prog,
        args: args.to_vec(),
        workdir,
        script_path: None,
        hydrated_path: hydrated_path.to_string(),
        pep723: None,
        used_uv: false,
        pep723_note: None,
    })
}

fn resolve_pep723_command(
    resolved_interp: &str,
    script_path: &Path,
    extra_args: &[String],
    pep723: Option<&Pep723Metadata>,
    hydrated_path: &str,
) -> (String, Vec<String>, bool, Option<String>) {
    let script_str = script_path.to_string_lossy().to_string();
    if let Some(meta) = pep723 {
        if let Some(uv_bin) = find_executable_in_path("uv", hydrated_path) {
            let mut uv_args = Vec::with_capacity(extra_args.len() + 3);
            uv_args.push("run".to_string());
            uv_args.push("--script".to_string());
            uv_args.push(script_str);
            uv_args.extend(extra_args.iter().cloned());
            return (uv_bin, uv_args, true, None);
        }
        let req_py = meta.requires_python.as_deref().unwrap_or("unspecified");
        let deps = if meta.dependencies.is_empty() {
            "none".to_string()
        } else {
            meta.dependencies.join(", ")
        };
        let note = format!(
            "PEP 723 metadata detected (requires-python={req_py}, dependencies=[{deps}]), \
             but `uv` is not available on safe hydrated PATH; running via `{resolved_interp}` directly"
        );
        let mut py_args = Vec::with_capacity(extra_args.len() + 1);
        py_args.push(script_str);
        py_args.extend(extra_args.iter().cloned());
        return (resolved_interp.to_string(), py_args, false, Some(note));
    }

    let mut final_args = Vec::with_capacity(extra_args.len() + 1);
    final_args.push(script_str);
    final_args.extend(extra_args.iter().cloned());
    (resolved_interp.to_string(), final_args, false, None)
}

fn find_external_python_script_arg<'a>(
    args: &'a [String],
    workdir: &Path,
) -> Option<(PathBuf, &'a [String])> {
    let first = args.first()?;
    if first.starts_with('-') || !first.ends_with(".py") {
        return None;
    }
    let p = PathBuf::from(first);
    let candidate = if p.is_absolute() { p } else { workdir.join(p) };
    candidate.is_file().then_some((candidate, &args[1..]))
}

fn read_bounded_script_head(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    let _ = file.take(MAX_PEP723_SCAN_BYTES).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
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
/// macOS/Linux/user CLI locations (Homebrew, `/usr/local/bin`, `/opt/pipx/bin`, `/opt/pyenv/shims`,
/// `~/.local/bin`, `~/.pyenv/shims`, NVM/Cargo bin) without invoking an untrusted shell.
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
        "/opt/pipx/bin",
        "/opt/pyenv/shims",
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

/// Searches `hydrated_path` for an existing executable file matching `program`.
pub fn find_executable_in_path(program: &str, hydrated_path: &str) -> Option<String> {
    if program.contains('/') || program.contains('\\') {
        let p = Path::new(program);
        return p.is_file().then(|| program.to_string());
    }
    for dir in std::env::split_paths(hydrated_path) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

/// Resolves a bare executable name (e.g. `python3`, `node`, `sh`) against `hydrated_path`
/// so sandboxed spawns (`sandbox-exec` / `bwrap`) execute the concrete binary path directly.
pub fn resolve_program_in_path(program: &str, hydrated_path: &str) -> String {
    find_executable_in_path(program, hydrated_path).unwrap_or_else(|| program.to_string())
}

fn is_python_interpreter(interpreter: &str) -> bool {
    let base = Path::new(interpreter)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(interpreter)
        .to_ascii_lowercase();
    base == "python" || base == "python3" || base.starts_with("python3.")
}

fn interpreter_extension(interpreter: &str) -> &'static str {
    let base = Path::new(interpreter)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(interpreter)
        .to_ascii_lowercase();
    match base.as_str() {
        s if s == "python" || s == "python3" || s.starts_with("python3.") => "py",
        "node" | "nodejs" | "deno" | "bun" => "mjs",
        "bash" | "sh" | "zsh" | "dash" => "sh",
        "ruby" => "rb",
        _ => "script",
    }
}

fn parse_pep723_toml_body(body: &str) -> Result<Pep723Metadata, String> {
    let mut meta = Pep723Metadata::default();
    let lines: Vec<&str> = body.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let trimmed = strip_toml_inline_comment(lines[idx]).trim();
        idx += 1;
        if trimmed.is_empty() || trimmed.starts_with('[') {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(format!("invalid PEP 723 assignment `{trimmed}`"));
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        match key {
            "requires-python" => {
                let parsed = parse_toml_string(val).ok_or_else(|| {
                    format!("invalid PEP 723 `requires-python` string literal: `{val}`")
                })?;
                meta.requires_python = Some(parsed);
            }
            "dependencies" => {
                let mut acc = val.to_string();
                while !array_brackets_balanced(&acc) && idx < lines.len() {
                    let next = strip_toml_inline_comment(lines[idx]).trim();
                    idx += 1;
                    if !next.is_empty() {
                        acc.push(' ');
                        acc.push_str(next);
                    }
                }
                if !array_brackets_balanced(&acc) {
                    return Err("unclosed PEP 723 `dependencies` array".to_string());
                }
                meta.dependencies = parse_toml_string_array(&acc)?;
            }
            _ => {
                let mut acc = val.to_string();
                if acc.starts_with('[') {
                    while !array_brackets_balanced(&acc) && idx < lines.len() {
                        let next = strip_toml_inline_comment(lines[idx]).trim();
                        idx += 1;
                        if !next.is_empty() {
                            acc.push(' ');
                            acc.push_str(next);
                        }
                    }
                }
            }
        }
    }

    Ok(meta)
}

fn strip_toml_inline_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '#' && !in_double && !in_single {
            return &line[..i];
        }
    }
    line
}

fn array_brackets_balanced(raw: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut saw_open = false;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if !in_double && !in_single {
            if ch == '[' {
                saw_open = true;
                depth += 1;
            } else if ch == ']' {
                depth -= 1;
            }
        }
    }
    saw_open && depth == 0 && !in_double && !in_single
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next()? {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            } else {
                out.push(c);
            }
        }
        return Some(out);
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Some(s[1..s.len() - 1].to_string());
    }
    None
}

fn parse_toml_string_array(raw: &str) -> Result<Vec<String>, String> {
    let s = raw.trim();
    let inner = s
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(|| format!("PEP 723 `dependencies` must be a TOML string array, got `{s}`"))?;
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            current.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
        } else if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
        } else if ch == ',' && !in_double && !in_single {
            let token = current.trim();
            if !token.is_empty() {
                let parsed = parse_toml_string(token).ok_or_else(|| {
                    format!("invalid string item `{token}` in PEP 723 `dependencies`")
                })?;
                items.push(parsed);
            }
            current.clear();
        } else {
            current.push(ch);
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        let parsed = parse_toml_string(tail)
            .ok_or_else(|| format!("invalid string item `{tail}` in PEP 723 `dependencies`"))?;
        items.push(parsed);
    }
    Ok(items)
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

