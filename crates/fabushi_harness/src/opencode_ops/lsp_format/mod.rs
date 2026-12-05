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
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader};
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
        self.extensions
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&lower))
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
        let Some((raw_hdr, overflowed)) =
            crate::mcp::read_line_bounded_or_discard(reader, 8 * 1024).await?
        else {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP headers",
            ));
        };
        if overflowed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LSP header line exceeded 8 KiB limit",
            ));
        }
        header_line = String::from_utf8_lossy(&raw_hdr).into_owned();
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
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Missing LSP Content-Length header",
        )
    })?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let val: Value = serde_json::from_slice(&body).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid LSP JSON body: {e}"),
        )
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
        let canonical_file =
            fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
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

mod manager_fmt;
pub use manager_fmt::*;
