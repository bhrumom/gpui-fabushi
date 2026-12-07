#![forbid(unsafe_code)]

//! OpenCode Built-In Stdio JSON-RPC 2.0 LSP Diagnostics Manager (`OC-F25`).

pub use super::formatter::find_executable_in_path;

use super::{ext_matches, percent_decode, vec_strings};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify};

pub const MAX_DIAGNOSTICS_PER_FILE: usize = 20;
pub const MAX_DIAGNOSTIC_MESSAGE_CHARS: usize = 300;
pub const DEFAULT_LSP_TIMEOUT: Duration = Duration::from_millis(2_500);
pub const DEFAULT_LSP_IDLE_TTL: Duration = Duration::from_secs(180);

fn io_err(kind: io::ErrorKind, msg: impl Into<String>) -> io::Error {
    io::Error::new(kind, msg.into())
}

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
        ext_matches(&self.extensions, ext)
    }

    pub fn resolve_binary(&self) -> Option<PathBuf> {
        find_executable_in_path(&self.command).or_else(|| {
            self.fallback_commands
                .iter()
                .find_map(|alt| find_executable_in_path(alt))
        })
    }

    pub fn matches_workspace_root(&self, workspace_root: &Path) -> bool {
        self.root_markers.is_empty()
            || self
                .root_markers
                .iter()
                .any(|marker| workspace_root.join(marker).exists())
    }
}

pub fn builtin_lsp_servers() -> Vec<LspServerSpec> {
    let rows: &[(&str, &str, &[&str], &[&str], &str, &[&str], &[&str])] = &[
        ("rust-analyzer", "rust-analyzer", &[], &[], "rust", &["rs"], &["Cargo.toml"]),
        (
            "typescript-language-server",
            "typescript-language-server",
            &[],
            &["--stdio"],
            "typescript",
            &["ts", "tsx", "js", "jsx", "mjs", "cjs"],
            &["tsconfig.json", "package.json"],
        ),
        (
            "pyright",
            "pyright-langserver",
            &["pyright"],
            &["--stdio"],
            "python",
            &["py", "pyi"],
            &["pyproject.toml", "pyrightconfig.json", "setup.py"],
        ),
        ("gopls", "gopls", &[], &["serve"], "go", &["go"], &["go.mod"]),
    ];
    rows.iter()
        .map(|&(id, cmd, fb, args, lang, exts, roots)| LspServerSpec {
            id: id.to_string(),
            command: cmd.to_string(),
            fallback_commands: vec_strings(fb),
            args: vec_strings(args),
            language_id: lang.to_string(),
            extensions: vec_strings(exts),
            root_markers: vec_strings(roots),
        })
        .collect()
}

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

pub fn encode_lsp_frame(payload: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    frame
}

pub async fn read_lsp_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Value>> {
    let (mut content_length, mut saw_any_header) = (None, false);
    loop {
        let Some((raw_hdr, overflowed)) =
            crate::mcp::read_line_bounded_or_discard(reader, 8 * 1024).await?
        else {
            return if !saw_any_header {
                Ok(None)
            } else {
                Err(io_err(io::ErrorKind::UnexpectedEof, "EOF while reading LSP headers"))
            };
        };
        if overflowed {
            return Err(io_err(
                io::ErrorKind::InvalidData,
                "LSP header line exceeded 8 KiB limit",
            ));
        }
        saw_any_header = true;
        let header_line = String::from_utf8_lossy(&raw_hdr);
        let trimmed = header_line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                let parsed = val.trim().parse::<usize>().map_err(|e| {
                    io_err(
                        io::ErrorKind::InvalidData,
                        format!("Invalid LSP Content-Length header: {e}"),
                    )
                })?;
                if parsed > 32 * 1024 * 1024 {
                    return Err(io_err(
                        io::ErrorKind::InvalidData,
                        "LSP Content-Length exceeds 32 MiB limit",
                    ));
                }
                content_length = Some(parsed);
            }
        }
    }
    let len = content_length
        .ok_or_else(|| io_err(io::ErrorKind::InvalidData, "Missing LSP Content-Length header"))?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| io_err(io::ErrorKind::InvalidData, format!("Invalid LSP JSON body: {e}")))
}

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

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let raw_path = rest.strip_prefix("localhost").unwrap_or(rest);
    percent_decode(raw_path).map(PathBuf::from)
}

pub struct LspClient {
    pub spec: LspServerSpec,
    pub workspace_root: PathBuf,
    child: Child,
    child_pid: Option<u32>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicI64,
    doc_versions: HashMap<PathBuf, i64>,
    diagnostics_by_uri: HashMap<String, Vec<LspDiagnostic>>,
    timeout: Duration,
    last_used_at: Instant,
}

impl LspClient {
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
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        let mut child = cmd.spawn()?;
        let child_pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io_err(io::ErrorKind::BrokenPipe, "Failed to capture LSP stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io_err(io::ErrorKind::BrokenPipe, "Failed to capture LSP stdout"))?;
        let mut client = Self {
            spec,
            workspace_root: canonical_root,
            child,
            child_pid,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: AtomicI64::new(1),
            doc_versions: HashMap::new(),
            diagnostics_by_uri: HashMap::new(),
            timeout,
            last_used_at: Instant::now(),
        };
        if let Err(err) = client.initialize().await {
            client.shutdown().await;
            return Err(err);
        }
        Ok(client)
    }

    pub fn is_alive(&mut self) -> bool {
        match self.child.try_wait() {
            Ok(None) => true,
            _ => {
                self.child_pid = None;
                false
            }
        }
    }

    async fn send_message(&mut self, msg: &Value) -> io::Result<()> {
        let frame = encode_lsp_frame(msg);
        tokio::time::timeout(self.timeout, self.stdin.write_all(&frame))
            .await
            .map_err(|_| io_err(io::ErrorKind::TimedOut, "LSP write timeout"))??;
        tokio::time::timeout(self.timeout, self.stdin.flush())
            .await
            .map_err(|_| io_err(io::ErrorKind::TimedOut, "LSP flush timeout"))??;
        Ok(())
    }

    async fn initialize(&mut self) -> io::Result<()> {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.send_message(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": path_to_file_uri(&self.workspace_root),
                "capabilities": { "textDocument": { "publishDiagnostics": { "relatedInformation": false } } }
            }
        }))
        .await?;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(io_err(io::ErrorKind::TimedOut, "LSP initialize handshake timed out"));
            }
            let frame = tokio::time::timeout(remaining, read_lsp_frame(&mut self.stdout))
                .await
                .map_err(|_| io_err(io::ErrorKind::TimedOut, "LSP initialize read timed out"))??;
            let Some(msg) = frame else {
                return Err(io_err(io::ErrorKind::UnexpectedEof, "LSP server exited during initialize"));
            };
            self.ingest_notification_if_applicable(&msg);
            if msg.get("id").and_then(Value::as_i64) == Some(req_id) {
                break;
            }
        }
        self.send_message(&json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }))
            .await
    }

    pub async fn notify_and_collect_diagnostics(
        &mut self,
        file_path: &Path,
        content: &str,
        max_diagnostics: usize,
    ) -> io::Result<Vec<LspDiagnostic>> {
        self.last_used_at = Instant::now();
        let canonical_file =
            fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        if !canonical_file.starts_with(&self.workspace_root) {
            return Ok(Vec::new());
        }
        let uri = path_to_file_uri(&canonical_file);
        let notif = if let Some(version) = self.doc_versions.get_mut(&canonical_file) {
            *version += 1;
            json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didChange",
                "params": {
                    "textDocument": { "uri": uri, "version": *version },
                    "contentChanges": [{ "text": content }]
                }
            })
        } else {
            self.doc_versions.insert(canonical_file.clone(), 1);
            json!({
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
            })
        };
        self.send_message(&notif).await?;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, read_lsp_frame(&mut self.stdout)).await {
                Ok(Ok(Some(msg))) => {
                    if self.ingest_notification_if_applicable(&msg).as_deref() == Some(&uri) {
                        break;
                    }
                }
                Ok(Ok(None)) => {
                    return Err(io_err(io::ErrorKind::BrokenPipe, "LSP server process exited unexpectedly"));
                }
                Ok(Err(err)) => return Err(err),
                Err(_) => break,
            }
        }
        let diags = self.diagnostics_by_uri.get(&uri).cloned().unwrap_or_default();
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
            let message: String = item
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .chars()
                .take(MAX_DIAGNOSTIC_MESSAGE_CHARS)
                .collect();
            if message.is_empty() {
                continue;
            }
            let start = item.get("range").and_then(|r| r.get("start"));
            let line = start.and_then(|s| s.get("line")).and_then(Value::as_u64).unwrap_or(0) as u32;
            let character = start.and_then(|s| s.get("character")).and_then(Value::as_u64).unwrap_or(0) as u32;
            let severity = item
                .get("severity")
                .and_then(Value::as_u64)
                .map(LspDiagnosticSeverity::from_lsp_code)
                .unwrap_or(LspDiagnosticSeverity::Error);
            let code = item.get("code").map(|c| match c {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
            let source = item.get("source").and_then(Value::as_str).map(ToString::to_string);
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

    pub async fn shutdown(&mut self) {
        let req_id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .send_message(&json!({ "jsonrpc": "2.0", "id": req_id, "method": "shutdown", "params": null }))
            .await;
        let _ = self
            .send_message(&json!({ "jsonrpc": "2.0", "method": "exit", "params": null }))
            .await;
        if matches!(self.child.try_wait(), Ok(Some(_))) {
            self.child_pid = None;
            return;
        }
        if tokio::time::timeout(Duration::from_millis(300), self.child.wait())
            .await
            .is_err()
        {
            if let Some(pid) = self.child_pid {
                crate::mcp::stdio_pool::kill_process_group(pid, false);
            }
            if tokio::time::timeout(Duration::from_millis(120), self.child.wait())
                .await
                .is_err()
            {
                if let Some(pid) = self.child_pid {
                    crate::mcp::stdio_pool::kill_process_group(pid, true);
                }
                let _ = self.child.kill().await;
                let _ = self.child.wait().await;
            }
        }
        self.child_pid = None;
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if let Some(pid) = self.child_pid.take() {
            crate::mcp::stdio_pool::kill_process_group(pid, true);
        }
        let _ = self.child.start_kill();
    }
}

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
            if !p.starts_with(&canonical_ws) || canonical_target.as_ref().is_some_and(|t| &p != t) {
                return None;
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
        let code_part = d.code.as_deref().map(|c| format!("[{c}]")).unwrap_or_default();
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

    pub fn spec_for_file(&self, file_path: &Path) -> Option<&LspServerSpec> {
        let ext = file_path.extension()?.to_str()?;
        self.specs.iter().find(|s| s.matches_extension(ext))
    }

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
        if !guard.get_mut(&key).is_some_and(LspClient::is_alive) {
            if let Some(mut dead) = guard.remove(&key) {
                dead.shutdown().await;
            }
            match LspClient::spawn(spec.clone(), &binary, canonical_ws, self.timeout).await {
                Ok(client) => {
                    guard.insert(key.clone(), client);
                }
                Err(err) => {
                    if err.kind() != io::ErrorKind::NotFound {
                        tracing::debug!(server = %spec.id, error = %err, "LSP server failed to initialize (fail-soft)");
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
                tracing::debug!(server = %spec.id, error = %err, "LSP diagnostics failed; shutting down client (fail-soft)");
                if let Some(mut broken) = guard.remove(&key) {
                    broken.shutdown().await;
                }
                Vec::new()
            }
        }
    }

    pub async fn active_client_count(&self) -> usize {
        self.clients.lock().await.len()
    }

    pub async fn next_idle_deadline(&self, idle_ttl: Duration) -> Option<Instant> {
        if idle_ttl.is_zero() {
            return None;
        }
        self.clients
            .lock()
            .await
            .values()
            .map(|c| c.last_used_at + idle_ttl)
            .min()
    }

    pub async fn reap_idle_clients(&self, idle_ttl: Duration) -> usize {
        let expired: Vec<LspClient> = {
            let mut guard = self.clients.lock().await;
            let stale_keys: Vec<(String, PathBuf)> = guard
                .iter_mut()
                .filter_map(|(k, c)| {
                    (!c.is_alive() || (!idle_ttl.is_zero() && c.last_used_at.elapsed() >= idle_ttl))
                        .then(|| k.clone())
                })
                .collect();
            stale_keys
                .into_iter()
                .filter_map(|k| guard.remove(&k))
                .collect()
        };
        let count = expired.len();
        for mut client in expired {
            client.shutdown().await;
        }
        count
    }

    pub async fn shutdown_all(&self) {
        let clients: Vec<LspClient> = {
            let mut guard = self.clients.lock().await;
            guard.drain().map(|(_, c)| c).collect()
        };
        for mut client in clients {
            client.shutdown().await;
        }
    }
}

static SHARED_LSP_MANAGER: OnceLock<Arc<Mutex<LspManager>>> = OnceLock::new();
static SHARED_LSP_REAPER_NOTIFY: OnceLock<Arc<Notify>> = OnceLock::new();
static SHARED_LSP_REAPER_RUNNING: AtomicBool = AtomicBool::new(false);

fn shared_lsp_notify() -> Arc<Notify> {
    Arc::clone(SHARED_LSP_REAPER_NOTIFY.get_or_init(|| Arc::new(Notify::new())))
}

/// Returns the process-wide cached [`LspManager`] singleton used to amortize language-server
/// startup across edits while keeping [`LspManager::new`] available for isolated callers/tests.
pub fn shared_lsp_manager() -> Arc<Mutex<LspManager>> {
    Arc::clone(SHARED_LSP_MANAGER.get_or_init(|| Arc::new(Mutex::new(LspManager::new()))))
}

/// Collects fail-soft LSP diagnostics using the process-wide cached [`LspManager`] and schedules
/// a demand-driven exact-deadline idle reaper (180s TTL, zero idle wakeups when no servers run).
pub async fn cached_diagnostics_for_file(
    workspace_root: &Path,
    file_path: &Path,
    content: &str,
) -> Vec<LspDiagnostic> {
    let mgr_arc = shared_lsp_manager();
    let mgr = mgr_arc.lock().await.clone();
    let diags = mgr
        .diagnostics_for_file(workspace_root, file_path, content)
        .await;
    if mgr.active_client_count().await > 0 {
        ensure_shared_lsp_reaper(mgr);
    }
    diags
}

/// Gracefully shuts down all language servers cached in [`shared_lsp_manager`].
pub async fn shutdown_shared_lsp_clients() {
    if let Some(mgr_arc) = SHARED_LSP_MANAGER.get() {
        let mgr = mgr_arc.lock().await.clone();
        mgr.shutdown_all().await;
        shared_lsp_notify().notify_one();
    }
}

fn ensure_shared_lsp_reaper(mgr: LspManager) {
    let notify = shared_lsp_notify();
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if SHARED_LSP_REAPER_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        notify.notify_one();
        return;
    }
    handle.spawn(async move {
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let _ = mgr.reap_idle_clients(DEFAULT_LSP_IDLE_TTL).await;
            let Some(deadline) = mgr.next_idle_deadline(DEFAULT_LSP_IDLE_TTL).await else {
                SHARED_LSP_REAPER_RUNNING.store(false, Ordering::Release);
                if mgr.active_client_count().await > 0
                    && SHARED_LSP_REAPER_RUNNING
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    continue;
                }
                break;
            };
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                continue;
            }
            let target = tokio::time::Instant::now() + wait;
            tokio::select! {
                _ = &mut notified => {},
                _ = tokio::time::sleep_until(target) => {},
            }
        }
    });
}
