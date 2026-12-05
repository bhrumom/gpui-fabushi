use super::*;

pub fn scope_and_cap_diagnostics(
    diagnostics: Vec<LspDiagnostic>,
    workspace_root: &Path,
    target_file: Option<&Path>,
    max_diagnostics: usize,
) -> Vec<LspDiagnostic> {
    let canonical_ws =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let canonical_target =
        target_file.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));

    let mut filtered: Vec<LspDiagnostic> = diagnostics
        .into_iter()
        .filter_map(|mut d| {
            let p = fs::canonicalize(&d.path).unwrap_or_else(|_| d.path.clone());
            if !p.starts_with(&canonical_ws) {
                return None;
            }
            if let Some(ref target) = canonical_target {
                if &p != target {
                    return None;
                }
            }
            d.path = p;
            Some(d)
        })
        .collect();

    filtered.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.character.cmp(&b.character))
    });
    filtered.truncate(max_diagnostics.max(1));
    filtered
}

/// Formats collected LSP diagnostics for direct injection into `write_file`/`edit`/`patch` results.
pub fn format_diagnostics_for_tool_result(
    file_path: &Path,
    diagnostics: &[LspDiagnostic],
) -> Option<String> {
    if diagnostics.is_empty() {
        return None;
    }
    let mut lines = Vec::with_capacity(diagnostics.len() + 2);
    lines.push(format!(
        "<lsp-diagnostics file=\"{}\" count=\"{}\">",
        file_path.display(),
        diagnostics.len()
    ));
    for d in diagnostics.iter().take(MAX_DIAGNOSTICS_PER_FILE) {
        let code_part = d
            .code
            .as_deref()
            .map(|c| format!("[{c}]"))
            .unwrap_or_default();
        lines.push(format!(
            "  {}:{}:{} {}{}: {}",
            d.path.display(),
            d.line,
            d.character,
            d.severity.label(),
            code_part,
            d.message
        ));
    }
    lines.push("</lsp-diagnostics>".to_string());
    Some(lines.join("\n"))
}

/// Workspace-scoped manager pooling stdio JSON-RPC LSP clients per `(server_id, workspace_root)`.
#[derive(Clone)]
pub struct LspManager {
    specs: Vec<LspServerSpec>,
    clients: Arc<Mutex<HashMap<(String, PathBuf), LspClient>>>,
    timeout: Duration,
    max_diagnostics: usize,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            specs: builtin_lsp_servers(),
            clients: Arc::new(Mutex::new(HashMap::new())),
            timeout: DEFAULT_LSP_TIMEOUT,
            max_diagnostics: MAX_DIAGNOSTICS_PER_FILE,
        }
    }

    pub fn with_specs(mut self, specs: Vec<LspServerSpec>) -> Self {
        self.specs = specs;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn specs(&self) -> &[LspServerSpec] {
        &self.specs
    }

    /// Finds the matching server specification for `file_path` by extension.
    pub fn spec_for_file(&self, file_path: &Path) -> Option<&LspServerSpec> {
        let ext = file_path.extension()?.to_str()?;
        self.specs.iter().find(|s| s.matches_extension(ext))
    }

    /// Fail-soft diagnostics query after a file write/edit/patch.
    ///
    /// - Returns `Ok(Vec::new())` when no language server matches or the server binary is missing.
    /// - Cleans up and evicts crashed/unresponsive servers so subsequent turns never deadlock.
    pub async fn diagnostics_for_file(
        &self,
        workspace_root: &Path,
        file_path: &Path,
        content: &str,
    ) -> Vec<LspDiagnostic> {
        let Some(spec) = self.spec_for_file(file_path).cloned() else {
            return Vec::new();
        };
        if !spec.matches_workspace_root(workspace_root) {
            return Vec::new();
        }
        let Some(binary) = spec.resolve_binary() else {
            return Vec::new();
        };

        let canonical_ws =
            fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
        let key = (spec.id.clone(), canonical_ws.clone());

        let mut guard = self.clients.lock().await;
        let alive = match guard.get_mut(&key) {
            Some(client) => client.is_alive(),
            None => false,
        };
        let need_spawn = if alive {
            false
        } else {
            if let Some(mut dead_client) = guard.remove(&key) {
                dead_client.shutdown().await;
            }
            true
        };

        if need_spawn {
            match LspClient::spawn(spec.clone(), &binary, canonical_ws, self.timeout).await {
                Ok(client) => {
                    guard.insert(key.clone(), client);
                }
                Err(err) => {
                    if err.kind() != io::ErrorKind::NotFound {
                        tracing::debug!(
                            server = %spec.id,
                            error = %err,
                            "LSP server failed to initialize (fail-soft)"
                        );
                    }
                    return Vec::new();
                }
            }
        }

        let Some(client) = guard.get_mut(&key) else {
            return Vec::new();
        };

        match client
            .notify_and_collect_diagnostics(file_path, content, self.max_diagnostics)
            .await
        {
            Ok(diags) => diags,
            Err(err) => {
                tracing::debug!(
                    server = %spec.id,
                    error = %err,
                    "LSP diagnostics collection failed; shutting down client (fail-soft)"
                );
                if let Some(mut broken) = guard.remove(&key) {
                    broken.shutdown().await;
                }
                Vec::new()
            }
        }
    }

    pub async fn shutdown_all(&self) {
        let mut guard = self.clients.lock().await;
        for (_, mut client) in guard.drain() {
            client.shutdown().await;
        }
    }
}

// ============================================================================
// 4. Fail-Soft Post-Edit Auto-Formatter Registry
// ============================================================================

/// Specification for a post-edit stdin->stdout auto-formatter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatterSpec {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub extensions: Vec<String>,
}

impl FormatterSpec {
    pub fn matches_extension(&self, ext: &str) -> bool {
        let lower = ext.trim_start_matches('.').to_ascii_lowercase();
        self.extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&lower))
    }

    pub fn is_available(&self) -> bool {
        find_executable_in_path(&self.command).is_some()
    }
}

/// Returns the built-in post-edit formatters (`rustfmt`, `prettier`, `biome`, `gofmt`, `ruff`,
/// `clang-format`).
pub fn builtin_formatters() -> Vec<FormatterSpec> {
    vec![
        FormatterSpec {
            id: "rustfmt".to_string(),
            command: "rustfmt".to_string(),
            args: vec!["--edition".to_string(), "2021".to_string()],
            extensions: vec!["rs".to_string()],
        },
        FormatterSpec {
            id: "biome".to_string(),
            command: "biome".to_string(),
            args: vec![
                "format".to_string(),
                "--stdin-file-path".to_string(),
                "{file}".to_string(),
            ],
            extensions: vec![
                "ts".to_string(),
                "tsx".to_string(),
                "js".to_string(),
                "jsx".to_string(),
                "json".to_string(),
            ],
        },
        FormatterSpec {
            id: "prettier".to_string(),
            command: "prettier".to_string(),
            args: vec!["--stdin-filepath".to_string(), "{file}".to_string()],
            extensions: vec![
                "ts".to_string(),
                "tsx".to_string(),
                "js".to_string(),
                "jsx".to_string(),
                "json".to_string(),
                "css".to_string(),
                "html".to_string(),
                "md".to_string(),
            ],
        },
        FormatterSpec {
            id: "gofmt".to_string(),
            command: "gofmt".to_string(),
            args: Vec::new(),
            extensions: vec!["go".to_string()],
        },
        FormatterSpec {
            id: "ruff".to_string(),
            command: "ruff".to_string(),
            args: vec![
                "format".to_string(),
                "--stdin-filename".to_string(),
                "{file}".to_string(),
                "-".to_string(),
            ],
            extensions: vec!["py".to_string(), "pyi".to_string()],
        },
        FormatterSpec {
            id: "clang-format".to_string(),
            command: "clang-format".to_string(),
            args: vec!["--assume-filename={file}".to_string()],
            extensions: vec![
                "c".to_string(),
                "h".to_string(),
                "cc".to_string(),
                "cpp".to_string(),
                "hpp".to_string(),
            ],
        },
    ]
}

/// Outcome of running [`AutoFormatter::format_file`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FormatOutcome {
    Formatted { formatter: String, changed: bool },
    Skipped { reason: String },
    FailedSoft { formatter: String, reason: String },
}

/// Fail-soft post-edit auto-formatter executing registered formatters via stdin->stdout.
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

    /// Resolves the first available formatter matching `file_path`'s extension.
    pub fn resolve_for_file(&self, file_path: &Path) -> Option<(&FormatterSpec, PathBuf)> {
        if !self.enabled {
            return None;
        }
        let ext = file_path.extension()?.to_str()?;
        for spec in &self.specs {
            if spec.matches_extension(ext) {
                if let Some(bin) = find_executable_in_path(&spec.command) {
                    return Some((spec, bin));
                }
            }
        }
        None
    }

    /// Formats `file_path` in-place ONLY when an available formatter succeeds (`status.success()`)
    /// and produces valid output. Missing binaries, timeouts, or non-zero exits fail soft while
    /// leaving `file_path` completely untouched.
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

        let original = match fs::read(file_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                return FormatOutcome::FailedSoft {
                    formatter: spec.id.clone(),
                    reason: format!("unable to read target file: {err}"),
                };
            }
        };

        let file_str = file_path.to_string_lossy();
        let resolved_args: Vec<String> = spec
            .args
            .iter()
            .map(|a| a.replace("{file}", &file_str))
            .collect();

        let mut cmd = Command::new(&binary);
        cmd.args(&resolved_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return FormatOutcome::Skipped {
                    reason: format!("formatter '{}' not found", spec.command),
                };
            }
            Err(err) => {
                return FormatOutcome::FailedSoft {
                    formatter: spec.id.clone(),
                    reason: format!("spawn failed: {err}"),
                };
            }
        };

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&original).await;
            let _ = stdin.shutdown().await;
        }

        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(err)) => {
                return FormatOutcome::FailedSoft {
                    formatter: spec.id.clone(),
                    reason: format!("formatter wait error: {err}"),
                };
            }
            Err(_) => {
                return FormatOutcome::FailedSoft {
                    formatter: spec.id.clone(),
                    reason: "formatter timed out".to_string(),
                };
            }
        };

        if !output.status.success() {
            return FormatOutcome::FailedSoft {
                formatter: spec.id.clone(),
                reason: format!(
                    "formatter exited with non-zero status {:?}; original file preserved",
                    output.status.code()
                ),
            };
        }

        // Guard against a buggy formatter outputting empty bytes for a non-empty file.
        if output.stdout.is_empty() && !original.is_empty() {
            return FormatOutcome::FailedSoft {
                formatter: spec.id.clone(),
                reason: "formatter returned empty stdout for non-empty file; original preserved"
                    .to_string(),
            };
        }

        if output.stdout == original {
            return FormatOutcome::Formatted {
                formatter: spec.id.clone(),
                changed: false,
            };
        }

        if let Err(err) = fs::write(file_path, &output.stdout) {
            return FormatOutcome::FailedSoft {
                formatter: spec.id.clone(),
                reason: format!("failed to persist formatted output: {err}"),
            };
        }

        FormatOutcome::Formatted {
            formatter: spec.id.clone(),
            changed: true,
        }
    }
}

/// Convenience helper invoking [`AutoFormatter::default().format_file`] fail-soft.
pub async fn auto_format_file_fail_soft(file_path: &Path) -> FormatOutcome {
    AutoFormatter::new().format_file(file_path).await
}
