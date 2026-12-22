//! Model-free Lite Direct-Control Mode (`FabushiLiteModeService`).
//!
//! Enables external harnesses, benchmarks, and deterministic scripts to drive Fabushi's
//! `computer`, `browser`, and `terminal` controllers directly without an internal LLM loop:
//! - Strict static route allowlist (`LITE_ALLOWED_ROUTES`) rejecting path traversal, query
//!   injection (`?`, `#`, `%`, `\`, `//`, `.`, `..`), and malformed path parameters.
//! - Single active running session invariant (`start_session(id, force)` marks a prior running
//!   session `Interrupted { replaced_by }` ONLY when `force == true`).
//! - Automatic secret redaction + `4,000`-char request body truncation persisted in
//!   [`crate::storage::FabushiStateDb`] (`kv_state` prefix `lite_mode:v1:`), NEVER persisting
//!   response bodies.

use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use uuid::Uuid;

use super::safety_floor::redact_sensitive_text;
use crate::atomic_io::truncate_utf8_bytes;
use crate::storage::{FabushiStateDb, StorageError};

/// KV prefix inside `FabushiStateDb::kv_state` for Lite Mode sessions.
pub const LITE_MODE_KV_PREFIX: &str = "lite_mode:v1:";
/// Maximum characters retained per logged request body.
pub const LITE_MAX_LOGGED_BODY_CHARS: usize = 4_000;
/// Maximum recent requests retained per session record.
pub const LITE_MAX_RETAINED_REQUESTS: usize = 512;
/// Lite route catalog schema version.
pub const LITE_CATALOG_VERSION: u32 = 2;

/// Target controller group addressed by a Lite request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiteServiceKind {
    Computer,
    Browser,
    Terminal,
}

impl LiteServiceKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "computer" => Some(Self::Computer),
            "browser" => Some(Self::Browser),
            "terminal" => Some(Self::Terminal),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Computer => "computer",
            Self::Browser => "browser",
            Self::Terminal => "terminal",
        }
    }
}

/// Static route definition inside the Lite allowlist catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LiteRouteSpec {
    pub service: LiteServiceKind,
    pub method: &'static str,
    pub pattern: &'static str,
    pub route_name: &'static str,
    pub mutating: bool,
}

/// Canonical allowed Lite routes across Computer, Browser, and Terminal controllers.
pub const LITE_ALLOWED_ROUTES: &[LiteRouteSpec] = &[
    // Computer (read-only & mutating)
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/health/live", route_name: "computer.health_live", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/health/ready", route_name: "computer.health_ready", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/screenshot/", route_name: "computer.screenshot", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/screenshot/capabilities", route_name: "computer.screenshot_capabilities", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/screenshot/zoom", route_name: "computer.screenshot_zoom", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/artifacts/{artifact_id}", route_name: "computer.artifact", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/actions", route_name: "computer.actions", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/mouse/click", route_name: "computer.mouse_click", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/mouse/moveTo", route_name: "computer.mouse_move", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/mouse/drag", route_name: "computer.mouse_drag", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/mouse/scroll", route_name: "computer.mouse_scroll", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/keyboard/type", route_name: "computer.keyboard_type", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/keyboard/keyPress", route_name: "computer.keyboard_press", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/keyboard/hotkey", route_name: "computer.keyboard_hotkey", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "GET", pattern: "/accessibility/windows", route_name: "computer.ax_windows", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/accessibility/snapshot", route_name: "computer.ax_snapshot", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Computer, method: "POST", pattern: "/accessibility/action", route_name: "computer.ax_action", mutating: true },
    // Browser (backed strictly by Fabushi's sole `bot-browser` stack)
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "GET", pattern: "/health", route_name: "browser.health", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/session/initiate", route_name: "browser.session_initiate", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/session/cleanup", route_name: "browser.session_cleanup", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "GET", pattern: "/session/list", route_name: "browser.session_list", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/go_to_url", route_name: "browser.navigate", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/go_back", route_name: "browser.go_back", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/refresh", route_name: "browser.refresh", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/create_new_tab", route_name: "browser.new_tab", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/switch_tab", route_name: "browser.switch_tab", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/navigation/close_tab", route_name: "browser.close_tab", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/interaction/click_element", route_name: "browser.click_element", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/interaction/input_text", route_name: "browser.input_text", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/interaction/scroll", route_name: "browser.scroll", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/state/get_current_state", route_name: "browser.state", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/state/get_page_content", route_name: "browser.content", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Browser, method: "POST", pattern: "/download/get_all", route_name: "browser.downloads", mutating: false },
    // Terminal (backed by Fabushi's bounded native PTY engine)
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "GET", pattern: "/health", route_name: "terminal.health", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "GET", pattern: "/status", route_name: "terminal.status", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/command/execute", route_name: "terminal.execute", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/command/execute-async", route_name: "terminal.execute_async", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "GET", pattern: "/command/working-directory", route_name: "terminal.get_cwd", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/command/working-directory", route_name: "terminal.set_cwd", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "GET", pattern: "/operation/", route_name: "terminal.list_ops", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "GET", pattern: "/operation/{operation_id}", route_name: "terminal.get_op", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "DELETE", pattern: "/operation/{operation_id}", route_name: "terminal.cancel_op", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/file/read", route_name: "terminal.file_read", mutating: false },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/file/write", route_name: "terminal.file_write", mutating: true },
    LiteRouteSpec { service: LiteServiceKind::Terminal, method: "POST", pattern: "/file/exists", route_name: "terminal.file_exists", mutating: false },
];

/// Lifecycle status of a Lite session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiteSessionStatus {
    Running,
    Succeeded,
    Failed,
    Interrupted,
}

/// Logged Lite request metadata (redacted & truncated; response bodies are NEVER persisted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteRequestLogEntry {
    pub seq: u64,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub service: LiteServiceKind,
    pub method: String,
    pub path: String,
    pub route: String,
    pub mutating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Persisted Lite session record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiteSessionRecord {
    pub session_id: String,
    pub status: LiteSessionStatus,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
    pub total_requests: u64,
    pub error_count: u64,
    #[serde(default)]
    pub requests: Vec<LiteRequestLogEntry>,
}

/// Serializable Lite route catalog payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiteToolsCatalog {
    pub version: u32,
    pub route_count: usize,
    pub routes: Vec<LiteRouteSpec>,
}

/// Errors returned by [`FabushiLiteModeService`].
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LiteModeError {
    #[error("session_already_running: Lite session `{active_session_id}` is already running (pass force=true to interrupt and replace it)")]
    SessionAlreadyRunning { active_session_id: String },
    #[error("no_active_session: no running Lite session found")]
    NoActiveSession,
    #[error("session_not_found: Lite session `{session_id}` not found")]
    SessionNotFound { session_id: String },
    #[error("invalid_path: route path `{path}` contains forbidden characters or segments")]
    InvalidPath { path: String },
    #[error("unknown_route: {method} {service:?}:{path} is not in the allowed Lite route catalog")]
    UnknownRoute {
        service: LiteServiceKind,
        method: String,
        path: String,
    },
    #[error("storage_error: {0}")]
    Storage(String),
}

impl From<StorageError> for LiteModeError {
    fn from(err: StorageError) -> Self {
        Self::Storage(err.to_string())
    }
}

fn is_valid_lite_id_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Validates and matches `(service, method, path)` against [`LITE_ALLOWED_ROUTES`].
pub fn match_lite_route(
    service: LiteServiceKind,
    method: &str,
    path: &str,
) -> Result<LiteRouteSpec, LiteModeError> {
    if !path.starts_with('/')
        || path.contains("//")
        || path.contains('?')
        || path.contains('#')
        || path.contains('%')
        || path.contains('\\')
        || path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(LiteModeError::InvalidPath {
            path: path.to_string(),
        });
    }
    let path_parts: Vec<&str> = path.split('/').collect();
    if path_parts.iter().any(|&p| p == "." || p == "..") {
        return Err(LiteModeError::InvalidPath {
            path: path.to_string(),
        });
    }

    let method_upper = method.trim().to_ascii_uppercase();
    for spec in LITE_ALLOWED_ROUTES {
        if spec.service != service || spec.method != method_upper {
            continue;
        }
        let pat_parts: Vec<&str> = spec.pattern.split('/').collect();
        if pat_parts.len() != path_parts.len() {
            continue;
        }
        let mut matched = true;
        for (pat, actual) in pat_parts.iter().zip(path_parts.iter()) {
            if pat.starts_with('{') && pat.ends_with('}') {
                if !is_valid_lite_id_segment(actual) {
                    matched = false;
                    break;
                }
            } else if pat != actual {
                matched = false;
                break;
            }
        }
        if matched {
            return Ok(*spec);
        }
    }
    Err(LiteModeError::UnknownRoute {
        service,
        method: method_upper,
        path: path.to_string(),
    })
}

/// Redacts sensitive keys/tokens from a Lite request payload and caps at `4,000` chars.
pub fn redact_and_truncate_lite_body(body: Option<&Value>) -> Option<String> {
    let val = body?;
    let redacted_val = redact_json_keys(val);
    let raw = serde_json::to_string(&redacted_val).ok()?;
    let scrubbed = redact_sensitive_text(&raw, &[]);
    if scrubbed.chars().count() <= LITE_MAX_LOGGED_BODY_CHARS {
        Some(scrubbed)
    } else {
        let prefix = truncate_utf8_bytes(&scrubbed, LITE_MAX_LOGGED_BODY_CHARS);
        Some(format!("{prefix}..."))
    }
}

fn redact_json_keys(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower.contains("api_key")
                    || lower.contains("password")
                    || lower.contains("secret")
                    || lower.contains("authorization")
                    || lower.ends_with("_token")
                    || matches!(lower.as_str(), "token" | "cookie" | "set-cookie" | "headers")
                {
                    out.insert(k.clone(), Value::String("[redacted]".to_string()));
                } else {
                    out.insert(k.clone(), redact_json_keys(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json_keys).collect()),
        other => other.clone(),
    }
}

/// Durable model-free Lite session manager backed by [`FabushiStateDb`].
pub struct FabushiLiteModeService {
    state_db: Arc<FabushiStateDb>,
    lock: Mutex<()>,
}

impl FabushiLiteModeService {
    pub fn new(state_db: Arc<FabushiStateDb>) -> Self {
        Self {
            state_db,
            lock: Mutex::new(()),
        }
    }

    pub fn tools_catalog() -> LiteToolsCatalog {
        LiteToolsCatalog {
            version: LITE_CATALOG_VERSION,
            route_count: LITE_ALLOWED_ROUTES.len(),
            routes: LITE_ALLOWED_ROUTES.to_vec(),
        }
    }

    fn kv_key(session_id: &str) -> String {
        format!("{LITE_MODE_KV_PREFIX}{session_id}")
    }

    fn save(&self, rec: &LiteSessionRecord) -> Result<(), LiteModeError> {
        let raw = serde_json::to_string(rec).map_err(|e| LiteModeError::Storage(e.to_string()))?;
        self.state_db.kv_set(&Self::kv_key(&rec.session_id), &raw)?;
        Ok(())
    }

    fn load_all(&self) -> Result<Vec<LiteSessionRecord>, LiteModeError> {
        let rows = self.state_db.kv_list_prefix(LITE_MODE_KV_PREFIX)?;
        let mut out = Vec::with_capacity(rows.len());
        for (_, raw) in rows {
            if let Ok(rec) = serde_json::from_str::<LiteSessionRecord>(&raw) {
                out.push(rec);
            }
        }
        out.sort_by(|a, b| b.started_at_ms.cmp(&a.started_at_ms));
        Ok(out)
    }

    /// Starts a Lite session, enforcing the single-running-session invariant unless `force == true`.
    pub fn start_session(
        &self,
        session_id: Option<&str>,
        force: bool,
    ) -> Result<LiteSessionRecord, LiteModeError> {
        let _guard = self.lock.lock();
        let new_id = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("lite_{}", Uuid::new_v4().simple()));

        let now = Utc::now().timestamp_millis();
        for mut existing in self.load_all()? {
            if existing.status == LiteSessionStatus::Running {
                if !force {
                    return Err(LiteModeError::SessionAlreadyRunning {
                        active_session_id: existing.session_id,
                    });
                }
                existing.status = LiteSessionStatus::Interrupted;
                existing.ended_at_ms = Some(now);
                existing.replaced_by = Some(new_id.clone());
                self.save(&existing)?;
            }
        }

        let rec = LiteSessionRecord {
            session_id: new_id,
            status: LiteSessionStatus::Running,
            started_at_ms: now,
            ended_at_ms: None,
            replaced_by: None,
            total_requests: 0,
            error_count: 0,
            requests: Vec::new(),
        };
        self.save(&rec)?;
        Ok(rec)
    }

    /// Validates a Lite request against the route catalog and records its redacted audit row.
    pub fn record_request(
        &self,
        service: LiteServiceKind,
        method: &str,
        path: &str,
        body: Option<&Value>,
        status_code: Option<u16>,
        duration_ms: u64,
        error: Option<String>,
    ) -> Result<(LiteSessionRecord, LiteRequestLogEntry), LiteModeError> {
        let matched = match_lite_route(service, method, path)?;
        let _guard = self.lock.lock();
        let mut active = self
            .load_all()?
            .into_iter()
            .find(|s| s.status == LiteSessionStatus::Running)
            .ok_or(LiteModeError::NoActiveSession)?;

        let seq = active.total_requests.saturating_add(1);
        active.total_requests = seq;
        if error.is_some() || status_code.is_some_and(|c| c >= 400) {
            active.error_count = active.error_count.saturating_add(1);
        }
        let entry = LiteRequestLogEntry {
            seq,
            started_at_ms: Utc::now().timestamp_millis(),
            duration_ms,
            service,
            method: matched.method.to_string(),
            path: path.to_string(),
            route: matched.route_name.to_string(),
            mutating: matched.mutating,
            redacted_body: redact_and_truncate_lite_body(body),
            status_code,
            error,
        };
        if active.requests.len() >= LITE_MAX_RETAINED_REQUESTS {
            active.requests.remove(0);
        }
        active.requests.push(entry.clone());
        self.save(&active)?;
        Ok((active, entry))
    }

    /// Returns a Lite session (either specified `session_id` or the most recent active/ended session).
    pub fn session_status(
        &self,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<LiteSessionRecord, LiteModeError> {
        let _guard = self.lock.lock();
        let mut rec = if let Some(sid) = session_id {
            let raw = self
                .state_db
                .kv_get(&Self::kv_key(sid))?
                .ok_or_else(|| LiteModeError::SessionNotFound {
                    session_id: sid.to_string(),
                })?;
            serde_json::from_str::<LiteSessionRecord>(&raw)
                .map_err(|e| LiteModeError::Storage(e.to_string()))?
        } else {
            let all = self.load_all()?;
            all.iter()
                .find(|s| s.status == LiteSessionStatus::Running)
                .or_else(|| all.first())
                .cloned()
                .ok_or(LiteModeError::NoActiveSession)?
        };
        let keep = limit.clamp(1, 1_000);
        if rec.requests.len() > keep {
            let drop_n = rec.requests.len() - keep;
            rec.requests.drain(..drop_n);
        }
        Ok(rec)
    }

    /// Terminates the active running Lite session with `Succeeded`, `Failed`, or `Interrupted`.
    pub fn terminate_active_session(
        &self,
        final_status: LiteSessionStatus,
    ) -> Result<LiteSessionRecord, LiteModeError> {
        let _guard = self.lock.lock();
        let mut active = self
            .load_all()?
            .into_iter()
            .find(|s| s.status == LiteSessionStatus::Running)
            .ok_or(LiteModeError::NoActiveSession)?;
        active.status = if final_status == LiteSessionStatus::Running {
            LiteSessionStatus::Succeeded
        } else {
            final_status
        };
        active.ended_at_ms = Some(Utc::now().timestamp_millis());
        self.save(&active)?;
        Ok(active)
    }
}
