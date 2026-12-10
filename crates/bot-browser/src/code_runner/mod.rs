//! Sandboxed Code-Mode Browser Runner (`BrowserCodeRunner`).
//!
//! Lets AI agents execute a multi-step JavaScript snippet in ONE round (loops, `if/else`,
//! `Promise.all` across pages, JSON/data transforms, `console.log` buffered output sink) with an
//! ergonomic `TaskSpace` + `Page` API while keeping ZERO direct CDP, network, or filesystem
//! credentials inside the Node.js subprocess. Every browser operation crosses a bounded NDJSON
//! stdio RPC boundary into Rust, where `BrowserSessionBackend`, `BrowserRunGuard`,
//! `browser-policy`, `HardStopQuarantine`, `HostFactsCollector`, `RoundStatusTracker`, and
//! `BrowserActionTrace` execute authoritatively.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::BrowserSessionBackend;
use crate::browser_run::{ActionReceipt, BrowserRunGuard, HardStopReceipt};
use crate::host_facts::{BrowserHostFacts, HostFactsCollector};
use crate::page_ledger::PageOrigin;
use crate::round_status::{RoundSpaceState, RoundSpaceStatus, RoundStatusPage};
use crate::sandbox::SessionSandbox;
use crate::script_app::BrowserActionTrace;
use crate::types::{BotBrowserError, BrowserSnapshot, PopupEvent};

mod bridge;
mod dispatch;
mod page_ops;
mod params;
mod runtime_js;
mod space_ops;

/// Default wall-clock timeout for one `BrowserCodeRunner` execution (30s).
pub const DEFAULT_CODE_RUNNER_TIMEOUT_MS: u64 = 30_000;
/// Maximum allowed wall-clock timeout for one `BrowserCodeRunner` execution (120s).
pub const MAX_CODE_RUNNER_TIMEOUT_MS: u64 = 120_000;
/// Maximum UTF-8 byte length accepted for an input JS snippet (256 KiB).
pub const MAX_CODE_RUNNER_SCRIPT_BYTES: usize = 256 * 1024;
/// Maximum number of host RPC calls permitted in one script execution.
pub const MAX_CODE_RUNNER_RPC_CALLS: usize = 250;
/// Maximum buffered output bytes collected from `console.*` in one round (512 KiB).
pub const MAX_CODE_RUNNER_OUTPUT_BYTES: usize = 512 * 1024;
/// Maximum single NDJSON frame size read from the Node.js runner stdout (4 MiB).
pub(crate) const MAX_CODE_RUNNER_RPC_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Untrusted-safe request payload for executing a sandboxed browser JS snippet.
///
/// Security boundary: contains NO binary paths, filesystem roots, origin policies, or approval
/// overrides — all security configuration is owned exclusively by the Rust host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserCodeRequest {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub record_trace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rpc_calls: Option<usize>,
}

/// Structured outcome of executing one [`BrowserCodeRequest`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BrowserCodeResult {
    pub ok: bool,
    pub duration_ms: u64,
    pub rpc_calls: usize,
    /// Buffered `console.log`/`info`/`warn`/`error` lines. Always empty when `hard_stop.is_some()`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_lines: Vec<String>,
    /// Combined round output text (buffered logs + unhandled notices + round status line, OR only
    /// the canonical hard-stop guidance when quarantined).
    #[serde(default)]
    pub output: String,
    /// JSON-serializable return value of the snippet, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_value: Option<Value>,
    /// Compact single-line round-end TaskSpace status summary (e.g. `[1 "default" ready: p1 "Home"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_status_line: Option<String>,
    /// Present when any browser call triggered a mandatory hard stop (Login/Payment/CAPTCHA/
    /// DomainApproval/UserControl/PermissionPrompt/DialogBlocked), quarantining all partial logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop: Option<HardStopReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<ActionReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_snapshot: Option<BrowserSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_screenshot_png_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_trace: Option<BrowserActionTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_facts: Option<BrowserHostFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary of one TaskSpace exposed to sandboxed Code-Mode scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeRunnerTaskSpaceInfo {
    pub space_id: u64,
    pub name: String,
    pub ownership: String,
    pub state: RoundSpaceState,
    #[serde(default)]
    pub created_by_user: bool,
    #[serde(default)]
    pub pages: Vec<RoundStatusPage>,
}

/// Summary of one open page/tab inside a TaskSpace returned by `task.pages()` / `task.tabs()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeRunnerTabSummary {
    pub label: String,
    pub title: String,
    pub target_id: String,
    pub opened_by: PageOrigin,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub created_in_task: bool,
}

/// Tracks active Node.js code-runner subprocess PIDs so orchestrator close/drop immediately
/// terminates any lingering child process groups without leaking zombies.
#[derive(Debug, Default)]
pub struct CodeRunnerProcessTracker {
    pids: Mutex<HashSet<u32>>,
}

impl CodeRunnerProcessTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, pid: u32) {
        self.pids.lock().insert(pid);
    }

    pub fn unregister(&self, pid: u32) {
        self.pids.lock().remove(&pid);
    }

    pub fn active_count(&self) -> usize {
        self.pids.lock().len()
    }

    /// Sends immediate termination signals to all tracked child process groups.
    pub fn kill_all(&self) {
        let pids: Vec<u32> = {
            let mut guard = self.pids.lock();
            guard.drain().collect()
        };
        for pid in pids {
            bridge::kill_process_group_pid(pid);
        }
    }
}

/// Host abstraction plugging multi-space/multi-tab TaskSpace management (Desktop, Daemon,
/// Orchestrator, Server, or [`SingleBackendCodeHost`]) into [`BrowserCodeRunner`].
#[async_trait]
pub trait BrowserCodeHost: Send + Sync {
    async fn default_space(
        &self,
        preferred_space_id: Option<u64>,
        preferred_space_name: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn list_task_spaces(&self) -> Result<Vec<CodeRunnerTaskSpaceInfo>, BotBrowserError>;

    async fn create_task_space(
        &self,
        name: &str,
        profile_id: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn use_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn claim_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn take_over_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn list_pages(&self, space_id: u64) -> Result<Vec<CodeRunnerTabSummary>, BotBrowserError>;

    async fn new_page(
        &self,
        space_id: u64,
        initial_url: Option<&str>,
    ) -> Result<CodeRunnerTabSummary, BotBrowserError>;

    async fn close_page(&self, space_id: u64, label: &str) -> Result<(), BotBrowserError>;

    async fn hand_off_space(
        &self,
        space_id: u64,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn finish_space(
        &self,
        space_id: u64,
        keep: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError>;

    async fn resolve_page_backend(
        &self,
        space_id: u64,
        label: &str,
    ) -> Result<Arc<dyn BrowserSessionBackend>, BotBrowserError>;

    fn sandbox_for_page(&self, _space_id: u64, _label: &str) -> Option<Arc<SessionSandbox>> {
        None
    }

    fn host_facts(&self) -> Option<Arc<HostFactsCollector>> {
        None
    }

    async fn register_popup_page(
        &self,
        _space_id: u64,
        _opener_label: &str,
        _popup: &PopupEvent,
    ) -> Result<Option<CodeRunnerTabSummary>, BotBrowserError> {
        Ok(None)
    }

    async fn refresh_space_status(
        &self,
        space_id: u64,
    ) -> Result<RoundSpaceStatus, BotBrowserError> {
        let spaces = self.list_task_spaces().await?;
        let Some(info) = spaces.into_iter().find(|s| s.space_id == space_id) else {
            return Ok(RoundSpaceStatus {
                state: RoundSpaceState::Closed,
                pages: None,
                created_by_user: false,
            });
        };
        let pages = if matches!(info.state, RoundSpaceState::Ready | RoundSpaceState::Finished) {
            let tabs = self.list_pages(space_id).await.unwrap_or_default();
            Some(
                tabs.into_iter()
                    .map(|t| RoundStatusPage {
                        label: t.label,
                        title: t.title,
                        target_id: t.target_id,
                        opened_by: t.opened_by,
                        created_in_task: t.created_in_task,
                    })
                    .collect(),
            )
        } else {
            None
        };
        Ok(RoundSpaceStatus {
            state: info.state,
            pages,
            created_by_user: info.created_by_user,
        })
    }
}

#[derive(Debug, Clone)]
struct InMemoryPageEntry {
    label: String,
    target_id: String,
    opened_by: PageOrigin,
    created_in_task: bool,
}

#[derive(Debug, Clone)]
struct InMemorySpaceEntry {
    space_id: u64,
    name: String,
    ownership: String,
    state: RoundSpaceState,
    created_by_user: bool,
    next_page_num: u64,
    pages: Vec<InMemoryPageEntry>,
}

/// Default [`BrowserCodeHost`] wrapping a single [`BrowserSessionBackend`] with logical TaskSpace
/// and page tracking so [`BrowserCodeRunner`] works seamlessly against any backend.
pub struct SingleBackendCodeHost {
    backend: Arc<dyn BrowserSessionBackend>,
    sandbox: Option<Arc<SessionSandbox>>,
    host_facts: Option<Arc<HostFactsCollector>>,
    spaces: Mutex<BTreeMap<u64, InMemorySpaceEntry>>,
    next_space_id: Mutex<u64>,
}

impl SingleBackendCodeHost {
    pub fn new(backend: Arc<dyn BrowserSessionBackend>) -> Self {
        let mut spaces = BTreeMap::new();
        spaces.insert(
            1,
            InMemorySpaceEntry {
                space_id: 1,
                name: "default".to_string(),
                ownership: "agent".to_string(),
                state: RoundSpaceState::Ready,
                created_by_user: false,
                next_page_num: 2,
                pages: vec![InMemoryPageEntry {
                    label: "p1".to_string(),
                    target_id: "t1".to_string(),
                    opened_by: PageOrigin::Agent,
                    created_in_task: true,
                }],
            },
        );
        Self {
            backend,
            sandbox: None,
            host_facts: None,
            spaces: Mutex::new(spaces),
            next_space_id: Mutex::new(2),
        }
    }

    pub fn with_sandbox(mut self, sandbox: Arc<SessionSandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    pub fn with_host_facts(mut self, host_facts: Arc<HostFactsCollector>) -> Self {
        self.host_facts = Some(host_facts);
        self
    }

    fn space_info_snapshot(&self, entry: &InMemorySpaceEntry, title: &str) -> CodeRunnerTaskSpaceInfo {
        let pages = entry
            .pages
            .iter()
            .map(|p| RoundStatusPage {
                label: p.label.clone(),
                title: title.to_string(),
                target_id: p.target_id.clone(),
                opened_by: p.opened_by,
                created_in_task: p.created_in_task,
            })
            .collect();
        CodeRunnerTaskSpaceInfo {
            space_id: entry.space_id,
            name: entry.name.clone(),
            ownership: entry.ownership.clone(),
            state: entry.state,
            created_by_user: entry.created_by_user,
            pages,
        }
    }

    fn find_space_id_locked(spaces: &BTreeMap<u64, InMemorySpaceEntry>, name_or_id: &Value) -> Option<u64> {
        if let Some(id) = name_or_id.as_u64() {
            return spaces.contains_key(&id).then_some(id);
        }
        if let Some(raw) = name_or_id.as_str() {
            let trimmed = raw.trim();
            if let Ok(id) = trimmed.parse::<u64>() {
                if spaces.contains_key(&id) {
                    return Some(id);
                }
            }
            return spaces
                .values()
                .find(|s| s.name.eq_ignore_ascii_case(trimmed))
                .map(|s| s.space_id);
        }
        None
    }
}

#[async_trait]
impl BrowserCodeHost for SingleBackendCodeHost {
    async fn default_space(
        &self,
        preferred_space_id: Option<u64>,
        preferred_space_name: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let title = self.backend.page_title().await.unwrap_or_default();
        let mut spaces = self.spaces.lock();
        let id = preferred_space_id.unwrap_or(1);
        let entry = spaces.entry(id).or_insert_with(|| InMemorySpaceEntry {
            space_id: id,
            name: preferred_space_name.unwrap_or("default").to_string(),
            ownership: "agent".to_string(),
            state: RoundSpaceState::Ready,
            created_by_user: false,
            next_page_num: 2,
            pages: vec![InMemoryPageEntry {
                label: "p1".to_string(),
                target_id: format!("t{id}_1"),
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            }],
        });
        if let Some(name) = preferred_space_name.filter(|s| !s.trim().is_empty()) {
            entry.name = name.trim().to_string();
        }
        Ok(self.space_info_snapshot(entry, &title))
    }

    async fn list_task_spaces(&self) -> Result<Vec<CodeRunnerTaskSpaceInfo>, BotBrowserError> {
        let title = self.backend.page_title().await.unwrap_or_default();
        let spaces = self.spaces.lock();
        Ok(spaces
            .values()
            .map(|e| self.space_info_snapshot(e, &title))
            .collect())
    }

    async fn create_task_space(
        &self,
        name: &str,
        _profile_id: Option<&str>,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(BotBrowserError::ScriptValidation(
                "createTaskSpace requires a non-empty space name".to_string(),
            ));
        }
        let title = self.backend.page_title().await.unwrap_or_default();
        let mut spaces = self.spaces.lock();
        if spaces
            .values()
            .any(|s| s.name.eq_ignore_ascii_case(trimmed) && s.state != RoundSpaceState::Closed)
        {
            return Err(BotBrowserError::ScriptValidation(format!(
                "task space name '{trimmed}' is already in use; call useTaskSpace('{trimmed}') instead"
            )));
        }
        let mut next_id = self.next_space_id.lock();
        let space_id = *next_id;
        *next_id += 1;
        let entry = InMemorySpaceEntry {
            space_id,
            name: trimmed.to_string(),
            ownership: "agent".to_string(),
            state: RoundSpaceState::Ready,
            created_by_user: false,
            next_page_num: 2,
            pages: vec![InMemoryPageEntry {
                label: "p1".to_string(),
                target_id: format!("t{space_id}_1"),
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            }],
        };
        let info = self.space_info_snapshot(&entry, &title);
        spaces.insert(space_id, entry);
        Ok(info)
    }

    async fn use_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let title = self.backend.page_title().await.unwrap_or_default();
        let spaces = self.spaces.lock();
        let Some(id) = Self::find_space_id_locked(&spaces, name_or_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "task space not found: {name_or_id}"
            )));
        };
        let entry = &spaces[&id];
        if entry.state != RoundSpaceState::Ready {
            return Err(BotBrowserError::ControlCancelled(format!(
                "task space '{}' ({id}) is in state '{}' and cannot be operated directly; claim or take over first",
                entry.name,
                entry.state.as_str()
            )));
        }
        Ok(self.space_info_snapshot(entry, &title))
    }

    async fn claim_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let title = self.backend.page_title().await.unwrap_or_default();
        let mut spaces = self.spaces.lock();
        let Some(id) = Self::find_space_id_locked(&spaces, name_or_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "task space not found: {name_or_id}"
            )));
        };
        let entry = spaces.get_mut(&id).expect("space exists");
        entry.ownership = "agent".to_string();
        entry.state = RoundSpaceState::Ready;
        Ok(self.space_info_snapshot(entry, &title))
    }

    async fn take_over_task_space(
        &self,
        name_or_id: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        self.claim_task_space(name_or_id).await
    }

    async fn list_pages(&self, space_id: u64) -> Result<Vec<CodeRunnerTabSummary>, BotBrowserError> {
        let url = self.backend.current_url().await.unwrap_or_default();
        let title = self.backend.page_title().await.unwrap_or_default();
        let spaces = self.spaces.lock();
        let Some(entry) = spaces.get(&space_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "unknown task space id {space_id}"
            )));
        };
        Ok(entry
            .pages
            .iter()
            .enumerate()
            .map(|(i, p)| CodeRunnerTabSummary {
                label: p.label.clone(),
                title: title.clone(),
                target_id: p.target_id.clone(),
                opened_by: p.opened_by,
                url: url.clone(),
                active: i == 0,
                created_in_task: p.created_in_task,
            })
            .collect())
    }

    async fn new_page(
        &self,
        space_id: u64,
        initial_url: Option<&str>,
    ) -> Result<CodeRunnerTabSummary, BotBrowserError> {
        let created = {
            let mut spaces = self.spaces.lock();
            let Some(entry) = spaces.get_mut(&space_id) else {
                return Err(BotBrowserError::ScriptReplay(format!(
                    "unknown task space id {space_id}"
                )));
            };
            let n = entry.next_page_num;
            entry.next_page_num += 1;
            let page = InMemoryPageEntry {
                label: format!("p{n}"),
                target_id: format!("t{space_id}_{n}"),
                opened_by: PageOrigin::Agent,
                created_in_task: true,
            };
            entry.pages.push(page.clone());
            page
        };
        if let Some(url) = initial_url.filter(|u| !u.trim().is_empty()) {
            let _ = self.backend.navigate(url).await?;
        }
        let url = self.backend.current_url().await.unwrap_or_default();
        let title = self.backend.page_title().await.unwrap_or_default();
        Ok(CodeRunnerTabSummary {
            label: created.label,
            title,
            target_id: created.target_id,
            opened_by: created.opened_by,
            url,
            active: true,
            created_in_task: true,
        })
    }

    async fn close_page(&self, space_id: u64, label: &str) -> Result<(), BotBrowserError> {
        let mut spaces = self.spaces.lock();
        let Some(entry) = spaces.get_mut(&space_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "unknown task space id {space_id}"
            )));
        };
        let before = entry.pages.len();
        entry.pages.retain(|p| p.label != label);
        if entry.pages.len() == before {
            return Err(BotBrowserError::ScriptReplay(format!(
                "page '{label}' not found in space {space_id}"
            )));
        }
        Ok(())
    }

    async fn hand_off_space(
        &self,
        space_id: u64,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let mut spaces = self.spaces.lock();
        let Some(entry) = spaces.get_mut(&space_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "unknown task space id {space_id}"
            )));
        };
        entry.ownership = "user".to_string();
        entry.state = RoundSpaceState::UserControl;
        Ok(CodeRunnerTaskSpaceInfo {
            space_id: entry.space_id,
            name: entry.name.clone(),
            ownership: entry.ownership.clone(),
            state: entry.state,
            created_by_user: entry.created_by_user,
            pages: Vec::new(),
        })
    }

    async fn finish_space(
        &self,
        space_id: u64,
        keep: &Value,
    ) -> Result<CodeRunnerTaskSpaceInfo, BotBrowserError> {
        let title = self.backend.page_title().await.unwrap_or_default();
        let keep_all = keep.as_str().is_some_and(|s| s.eq_ignore_ascii_case("all"));
        let keep_labels: HashSet<String> = keep
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut spaces = self.spaces.lock();
        let Some(entry) = spaces.get_mut(&space_id) else {
            return Err(BotBrowserError::ScriptReplay(format!(
                "unknown task space id {space_id}"
            )));
        };
        if !keep_all {
            entry
                .pages
                .retain(|p| p.opened_by != PageOrigin::Agent || keep_labels.contains(&p.label));
        }
        if entry.pages.is_empty() {
            entry.state = RoundSpaceState::Closed;
            entry.ownership = "closed".to_string();
        } else {
            entry.state = RoundSpaceState::Finished;
            entry.ownership = "user".to_string();
        }
        Ok(self.space_info_snapshot(entry, &title))
    }

    async fn resolve_page_backend(
        &self,
        _space_id: u64,
        _label: &str,
    ) -> Result<Arc<dyn BrowserSessionBackend>, BotBrowserError> {
        Ok(Arc::clone(&self.backend))
    }

    fn sandbox_for_page(&self, _space_id: u64, _label: &str) -> Option<Arc<SessionSandbox>> {
        self.sandbox.clone()
    }

    fn host_facts(&self) -> Option<Arc<HostFactsCollector>> {
        self.host_facts.clone()
    }
}

/// Sandboxed Code-Mode browser script execution engine.
#[derive(Debug, Default, Clone)]
pub struct BrowserCodeRunner {
    node_binary: Option<PathBuf>,
    process_tracker: Option<Arc<CodeRunnerProcessTracker>>,
    sandbox: Option<Arc<SessionSandbox>>,
    host_facts: Option<Arc<HostFactsCollector>>,
}

impl BrowserCodeRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures an explicit `node` executable path (Rust host configuration only).
    pub fn with_node_binary(mut self, path: impl Into<PathBuf>) -> Self {
        self.node_binary = Some(path.into());
        self
    }

    /// Binds a [`CodeRunnerProcessTracker`] so orchestrator close/drop terminates in-flight runs.
    pub fn with_process_tracker(mut self, tracker: Arc<CodeRunnerProcessTracker>) -> Self {
        self.process_tracker = Some(tracker);
        self
    }

    /// Binds an isolated [`SessionSandbox`] for `setInputFiles` / `setFileChooserFiles`.
    pub fn with_sandbox(mut self, sandbox: Arc<SessionSandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// Binds a [`HostFactsCollector`] included in [`BrowserCodeResult::host_facts`].
    pub fn with_host_facts(mut self, host_facts: Arc<HostFactsCollector>) -> Self {
        self.host_facts = Some(host_facts);
        self
    }

    /// Executes a sandboxed JS snippet directly against a borrowed [`BrowserSessionBackend`].
    pub async fn execute(
        &self,
        backend: &dyn BrowserSessionBackend,
        request: &BrowserCodeRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserCodeResult, BotBrowserError> {
        bridge::run_code_on_borrowed_backend(self, backend, request, guard).await
    }

    /// Executes a sandboxed JS snippet against a multi-space / multi-tab [`BrowserCodeHost`].
    pub async fn execute_with_host(
        &self,
        host: &dyn BrowserCodeHost,
        request: &BrowserCodeRequest,
        guard: &dyn BrowserRunGuard,
    ) -> Result<BrowserCodeResult, BotBrowserError> {
        bridge::run_code_on_host(self, host, request, guard).await
    }
}
