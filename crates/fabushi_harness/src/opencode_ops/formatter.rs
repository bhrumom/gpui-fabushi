#![forbid(unsafe_code)]

//! Fail-Soft Post-Edit Auto-Formatter Registry (`OC-F25`).

use super::{ext_matches, vec_strings};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Default timeout for a post-edit auto-formatter execution.
pub const DEFAULT_FORMATTER_TIMEOUT: Duration = Duration::from_secs(5);

/// Searches `PATH` (or accepts an explicit path) for an executable binary, returning `None`
/// fail-soft if absent.
pub fn find_executable_in_path(binary: &str) -> Option<PathBuf> {
    let candidate = Path::new(binary);
    if candidate.components().count() > 1 {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(binary);
        if is_executable_file(&full) {
            return Some(full);
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let with_ext = dir.join(format!("{binary}.{ext}"));
            if is_executable_file(&with_ext) {
                return Some(with_ext);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatterSpec {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub extensions: Vec<String>,
}

impl FormatterSpec {
    pub fn matches_extension(&self, ext: &str) -> bool {
        ext_matches(&self.extensions, ext)
    }

    pub fn is_available(&self) -> bool {
        find_executable_in_path(&self.command).is_some()
    }
}

pub fn builtin_formatters() -> Vec<FormatterSpec> {
    let rows: &[(&str, &[&str], &[&str])] = &[
        ("rustfmt", &["--edition", "2021"], &["rs"]),
        ("biome", &["format", "--stdin-file-path", "{file}"], &["ts", "tsx", "js", "jsx", "json"]),
        ("prettier", &["--stdin-filepath", "{file}"], &["ts", "tsx", "js", "jsx", "json", "css", "html", "md"]),
        ("gofmt", &[], &["go"]),
        ("ruff", &["format", "--stdin-filename", "{file}", "-"], &["py", "pyi"]),
        ("clang-format", &["--assume-filename={file}"], &["c", "h", "cc", "cpp", "hpp"]),
    ];
    rows.iter()
        .map(|&(name, args, exts)| FormatterSpec {
            id: name.to_string(),
            command: name.to_string(),
            args: vec_strings(args),
            extensions: vec_strings(exts),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormatOutcome {
    Formatted { formatter: String, changed: bool },
    Skipped { reason: String },
    FailedSoft { formatter: String, reason: String },
}

#[derive(Debug, Clone)]
pub struct AutoFormatter {
    pub specs: Vec<FormatterSpec>,
    pub timeout: Duration,
    pub enabled: bool,
}

impl Default for AutoFormatter {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoFormatter {
    pub fn new() -> Self {
        Self {
            specs: builtin_formatters(),
            timeout: DEFAULT_FORMATTER_TIMEOUT,
            enabled: true,
        }
    }

    pub fn with_specs(mut self, specs: Vec<FormatterSpec>) -> Self {
        self.specs = specs;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn resolve_for_file(&self, file_path: &Path) -> Option<(&FormatterSpec, PathBuf)> {
        if !self.enabled {
            return None;
        }
        let ext = file_path.extension()?.to_str()?;
        self.specs
            .iter()
            .filter(|s| s.matches_extension(ext))
            .find_map(|s| find_executable_in_path(&s.command).map(|bin| (s, bin)))
    }

    pub async fn format_file(&self, file_path: &Path) -> FormatOutcome {
        if !self.enabled {
            return FormatOutcome::Skipped {
                reason: "auto-formatter disabled".to_string(),
            };
        }
        let Some((spec, binary)) = self.resolve_for_file(file_path) else {
            return FormatOutcome::Skipped {
                reason: "no available formatter binary for extension".to_string(),
            };
        };
        let fail = |reason: String| FormatOutcome::FailedSoft {
            formatter: spec.id.clone(),
            reason,
        };
        let original = match fs::read(file_path) {
            Ok(bytes) => bytes,
            Err(err) => return fail(format!("unable to read target file: {err}")),
        };
        let file_str = file_path.to_string_lossy();
        let resolved_args: Vec<String> = spec
            .args
            .iter()
            .map(|a| a.replace("{file}", &file_str))
            .collect();
        let mut child = match Command::new(&binary)
            .args(&resolved_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(c) => c,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return FormatOutcome::Skipped {
                    reason: format!("formatter '{}' not found", spec.command),
                };
            }
            Err(err) => return fail(format!("spawn failed: {err}")),
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&original).await;
            let _ = stdin.shutdown().await;
        }
        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(err)) => return fail(format!("formatter wait error: {err}")),
            Err(_) => return fail("formatter timed out".to_string()),
        };
        if !output.status.success() {
            return fail(format!(
                "formatter exited with non-zero status {:?}; original file preserved",
                output.status.code()
            ));
        }
        if output.stdout.is_empty() && !original.is_empty() {
            return fail(
                "formatter returned empty stdout for non-empty file; original preserved".to_string(),
            );
        }
        if output.stdout == original {
            return FormatOutcome::Formatted {
                formatter: spec.id.clone(),
                changed: false,
            };
        }
        if let Err(err) = fs::write(file_path, &output.stdout) {
            return fail(format!("failed to persist formatted output: {err}"));
        }
        FormatOutcome::Formatted {
            formatter: spec.id.clone(),
            changed: true,
        }
    }
}

pub async fn auto_format_file_fail_soft(file_path: &Path) -> FormatOutcome {
    AutoFormatter::new().format_file(file_path).await
}
