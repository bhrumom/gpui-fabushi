#![forbid(unsafe_code)]

//! OpenCode Built-In Stdio JSON-RPC 2.0 LSP Diagnostics Manager & Fail-Soft Post-Edit
//! Auto-Formatter (`OC-F25`).
//!
//! - Auto-detects and spawns `rust-analyzer`, `typescript-language-server`, `pyright`, and `gopls`
//!   over stdio JSON-RPC 2.0 (`Content-Length` framing), speaking `initialize` / `initialized`,
//!   `textDocument/didOpen`, `textDocument/didChange`, and collecting `textDocument/publishDiagnostics`.
//! - Workspace-scopes and caps diagnostics (`MAX_DIAGNOSTICS_PER_FILE`) before injecting them into
//!   `write_file` / `edit` / `patch` tool results.
//! - Cleans up crashed or unresponsive language server child processes with bounded timeouts.
//! - Runs fail-soft post-edit auto-formatters (`rustfmt`, `prettier`, `biome`, `gofmt`, `ruff`,
//!   `clang-format`) via stdin->stdout, leaving the target file completely untouched whenever the
//!   binary is missing or exits non-zero.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

/// Maximum diagnostics injected per edited file to keep tool results concise and bounded.
pub const MAX_DIAGNOSTICS_PER_FILE: usize = 20;

/// Maximum characters retained per individual diagnostic message.
pub const MAX_DIAGNOSTIC_MESSAGE_CHARS: usize = 300;

/// Default timeout waiting for an LSP server to initialize or publish diagnostics.
pub const DEFAULT_LSP_TIMEOUT: Duration = Duration::from_millis(2_500);

/// Default timeout for a post-edit auto-formatter execution.
pub const DEFAULT_FORMATTER_TIMEOUT: Duration = Duration::from_secs(5);

// ============================================================================
// 1. Executable Auto-Detection Helper (PATH lookup, fail-soft)
// ============================================================================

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
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{binary}.{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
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

// ============================================================================
// 2. LSP Server Registry & Diagnostics Model
// ============================================================================

/// Built-in or custom language server specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerSpec {
    pub id: String,
    pub command: String,
    pub fallback_commands: Vec<String>,
    pub args: Vec<String>,
    pub language_id: String,
    pub extensions: Vec<String>,
    pub root_markers: Vec<String>,
}

impl LspServerSpec {
    pub fn matches_extension(&self, ext: &str) -> bool {
        let lower = ext.trim_start_matches('.').to_ascii_lowercase();
        self.extensions.iter().any(|e| e.eq_ignore_ascii_case(&lower))
    }

    pub fn resolve_binary(&self) -> Option<PathBuf> {
        if let Some(found) = find_executable_in_path(&self.command) {
            return Some(found);
        }
        for alt in &self.fallback_commands {
            if let Some(found) = find_executable_in_path(alt) {
                return Some(found);
            }
        }
        None
    }

    pub fn matches_workspace_root(&self, workspace_root: &Path) -> bool {
        if self.root_markers.is_empty() {
            return true;
        }
        self.root_markers
            .iter()
            .any(|marker| workspace_root.join(marker).exists())
    }
}

/// Returns the built-in OpenCode LSP server specifications covering Rust, TypeScript/JavaScript,
/// Python, and Go.
pub fn builtin_lsp_servers() -> Vec<LspServerSpec> {
    vec![
        LspServerSpec {
            id: "rust-analyzer".to_string(),
            command: "rust-analyzer".to_string(),
            fallback_commands: Vec::new(),
            args: Vec::new(),
            language_id: "rust".to_string(),
            extensions: vec!["rs".to_string()],
            root_markers: vec!["Cargo.toml".to_string()],
        },
        LspServerSpec {
            id: "typescript-language-server".to_string(),
            command: "typescript-language-server".to_string(),
            fallback_commands: Vec::new(),
            args: vec!["--stdio".to_string()],
            language_id: "typescript".to_string(),
            extensions: vec![
                "ts".to_string(),
                "tsx".to_string(),
                "js".to_string(),
                "jsx".to_string(),
                "mjs".to_string(),
                "cjs".to_string(),
            ],
            root_markers: vec!["tsconfig.json".to_string(), "package.json".to_string()],
        },
        LspServerSpec {
            id: "pyright".to_string(),
            command: "pyright-langserver".to_string(),
            fallback_commands: vec!["pyright".to_string()],
            args: vec!["--stdio".to_string()],
            language_id: "python".to_string(),
            extensions: vec!["py".to_string(), "pyi".to_string()],
            root_markers: vec![
                "pyproject.toml".to_string(),
                "pyrightconfig.json".to_string(),
                "setup.py".to_string(),
            ],
        },
        LspServerSpec {
            id: "gopls".to_string(),
            command: "gopls".to_string(),
            fallback_commands: Vec::new(),
            args: vec!["serve".to_string()],
            language_id: "go".to_string(),
            extensions: vec!["go".to_string()],
            root_markers: vec!["go.mod".to_string()],
        },
    ]
}

/// LSP diagnostic severity matching the Language Server Protocol specification (1..=4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LspDiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl LspDiagnosticSeverity {
    pub fn from_lsp_code(code: u64) -> Self {
        match code {
            1 => Self::Error,
            2 => Self::Warning,
            3 => Self::Information,
            _ => Self::Hint,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "info",
            Self::Hint => "hint",
        }
    }
}

/// Normalized diagnostic collected from `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub uri: String,
    pub path: PathBuf,
    pub line: u32,
    pub character: u32,
    pub severity: LspDiagnosticSeverity,
    pub code: Option<String>,
    pub source: Option<String>,
    pub message: String,
}

// ============================================================================
// 3. Stdio JSON-RPC 2.0 Framing & LspClient
// ============================================================================

/// Encodes a JSON-RPC 2.0 payload into an LSP `Content-Length` framed wire message.
pub fn encode_lsp_frame(payload: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    frame
}

/// Reads a single `Content-Length`-framed JSON-RPC 2.0 message from an async buffered reader.
pub async fn read_lsp_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();
    let mut saw_any_header = false;

    loop {
        header_line.clear();
        let read = reader.read_line(&mut header_line).await?;
        if read == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP headers",
            ));
        }
        saw_any_header = true;
        let trimmed = header_line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                let parsed = val.trim().parse::<usize>().map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Invalid LSP Content-Length header: {e}"),
                    )
                })?;
                if parsed > 32 * 1024 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "LSP Content-Length exceeds 32 MiB limit",
                    ));
                }
                content_length = Some(parsed);
            }
        }
    }

    let len = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "Missing LSP Content-Length header")
    })?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let val: Value = serde_json::from_slice(&body).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("Invalid LSP JSON body: {e}"))
    })?;
    Ok(Some(val))
}

/// Converts a filesystem path into a normalized `file://` URI used strictly on the local LSP wire.
pub fn path_to_file_uri(path: &Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy().replace('\\', "/");
    let encoded: String = raw
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect();
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Converts an LSP `file://` URI back into a local [`PathBuf`].
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let raw_path = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode_utf8(raw_path)?;
    Some(PathBuf::from(decoded))
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Live stdio JSON-RPC 2.0 LSP client owning a single language server child process.
pub struct LspClient {
    pub spec: LspServerSpec,
    pub workspace_root: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicI64,
    doc_versions: HashMap<PathBuf, i64>,
    diagnostics_by_uri: HashMap<String, Vec<LspDiagnostic>>,
    timeout: Duration,
}

impl LspClient {
    /// Spawns the language server process and completes the JSON-RPC `initialize` / `initialized`
    /// handshake within `timeout`. Cleans up the child process on any error or timeout.
    pub async fn spawn(
        spec: LspServerSpec,
        binary: &Path,
        workspace_root: PathBuf,
        timeout: Duration,
    ) -> io::Result<Self> {
        let canonical_root = fs::canonicalize(&workspace_root).unwrap_or(workspace_root);
        let mut cmd = Command::new(binary);
        cmd.args(&spec.args)
            .current_dir(&canonical_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "Failed to capture LSP stdin")
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "Failed to capture LSP stdout")
        })?;

        let mut client = Self {
            spec,
            workspace_root: canonical_root,
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: AtomicI64::new(1),
            doc_versions: HashMap::new(),
            diagnostics_by_uri: HashMap::new(),
            timeout,
        };

        if let Err(err) = client.initialize().await {
            client.shutdown().await;
            return Err(err);
        }

        Ok(client)
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn send_message(&mut self, msg: &Value) -> io::Result<()> {
        let frame = encode_lsp_frame(msg);
        tokio::time::timeout(self.timeout, self.stdin.write_all(&frame))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "LSP write timeout"))??;
        tokio::time::timeout(self.timeout, self.stdin.flush())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "LSP flush timeout"))??;
        Ok(())
    }

    async fn initialize(&mut self) -> io::Result<()> {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let root_uri = path_to_file_uri(&self.workspace_root);
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "capabilities": {
                    "textDocument": {
                        "publishDiagnostics": { "relatedInformation": false }
                    }
                }
            }
        });
        self.send_message(&init_req).await?;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "LSP initialize handshake timed out",
                ));
            }
            let frame = tokio::time::timeout(remaining, read_lsp_frame(&mut self.stdout))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "LSP initialize read timed out")
                })??;
            let Some(msg) = frame else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "LSP server exited during initialize",
                ));
            };
            self.ingest_notification_if_applicable(&msg);
            if msg.get("id").and_then(Value::as_i64) == Some(req_id) {
                break;
            }
        }

        let initialized_notif = json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        });
        self.send_message(&initialized_notif).await?;
        Ok(())
    }

    /// Sends `textDocument/didOpen` (first edit) or `textDocument/didChange` (subsequent edits),
    /// then listens up to `self.timeout` for `textDocument/publishDiagnostics` targeting `file_path`.
    pub async fn notify_and_collect_diagnostics(
        &mut self,
        file_path: &Path,
        content: &str,
        max_diagnostics: usize,
    ) -> io::Result<Vec<LspDiagnostic>> {
        let canonical_file = fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        if !canonical_file.starts_with(&self.workspace_root) {
            return Ok(Vec::new());
        }
        let uri = path_to_file_uri(&canonical_file);

        if let Some(version) = self.doc_versions.get_mut(&canonical_file) {
            *version += 1;
            let ver = *version;
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": {
                        "uri": uri,
                        "version": ver
                    },
                    "contentChanges": [{ "text": content }]
                }
            });
            self.send_message(&notif).await?;
        } else {
            self.doc_versions.insert(canonical_file.clone(), 1);
            let notif = json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": uri,
                        "languageId": self.spec.language_id,
                        "version": 1,
                        "text": content
                    }
                }
            });
            self.send_message(&notif).await?;
        }

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, read_lsp_frame(&mut self.stdout)).await {
                Ok(Ok(Some(msg))) => {
                    if let Some(pub_uri) = self.ingest_notification_if_applicable(&msg) {
                        if pub_uri == uri {
                            break;
                        }
                    }
                }
                Ok(Ok(None)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "LSP server process exited unexpectedly",
                    ));
                }
                Ok(Err(err)) => return Err(err),
                Err(_) => break,
            }
        }

        let diags = self
            .diagnostics_by_uri
            .get(&uri)
            .cloned()
            .unwrap_or_default();
        Ok(scope_and_cap_diagnostics(
            diags,
            &self.workspace_root,
            Some(&canonical_file),
            max_diagnostics,
        ))
    }

    fn ingest_notification_if_applicable(&mut self, msg: &Value) -> Option<String> {
        if msg.get("method").and_then(Value::as_str) != Some("textDocument/publishDiagnostics") {
            return None;
        }
        let params = msg.get("params")?;
        let uri = params.get("uri").and_then(Value::as_str)?.to_string();
        let path = file_uri_to_path(&uri)?;
        let canonical_path = fs::canonicalize(&path).unwrap_or(path);
        if !canonical_path.starts_with(&self.workspace_root) {
            return None;
        }
        let raw_list = params.get("diagnostics").and_then(Value::as_array)?;
        let mut parsed = Vec::with_capacity(raw_list.len());
        for item in raw_list {
            let message = item
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .chars()
                .take(MAX_DIAGNOSTIC_MESSAGE_CHARS)
                .collect::<String>();
            if message.is_empty() {
                continue;
            }
            let start = item.get("range").and_then(|r| r.get("start"));
            let line = start
                .and_then(|s| s.get("line"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let character = start
                .and_then(|s| s.get("character"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let severity = item
                .get("severity")
                .and_then(Value::as_u64)
                .map(LspDiagnosticSeverity::from_lsp_code)
                .unwrap_or(LspDiagnosticSeverity::Error);
            let code = item.get("code").map(|c| match c {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
            let source = item
                .get("source")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            parsed.push(LspDiagnostic {
                uri: uri.clone(),
                path: canonical_path.clone(),
                line: line.saturating_add(1),
                character: character.saturating_add(1),
                severity,
                code,
                source,
                message,
            });
        }
        self.diagnostics_by_uri.insert(uri.clone(), parsed);
        Some(uri)
    }

    /// Gracefully shuts down the LSP child process, force-killing if unresponsive so no zombie
    /// child or deadlock ever remains.
    pub async fn shutdown(&mut self) {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let shutdown_req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "shutdown",
            "params": null
        });
        let _ = self.send_message(&shutdown_req).await;
        let exit_notif = json!({
            "jsonrpc": "2.0",
            "method": "exit",
            "params": null
        });
        let _ = self.send_message(&exit_notif).await;

        if matches!(self.child.try_wait(), Ok(Some(_))) {
            return;
        }
        if tokio::time::timeout(Duration::from_millis(300), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

/// Filters diagnostics strictly to `workspace_root` (and optional `target_file`), sorts by severity
/// (Errors first), and caps output to `max_diagnostics`.
pub fn scope_and_cap_diagnostics(
    diagnostics: Vec<LspDiagnostic>,
    workspace_root: &Path,
    target_file: Option<&Path>,
    max_diagnostics: usize,
) -> Vec<LspDiagnostic> {
    let canonical_ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let canonical_target = target_file.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));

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

        let canonical_ws = fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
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
        self.extensions.iter().any(|e| e.eq_ignore_ascii_case(&lower))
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
