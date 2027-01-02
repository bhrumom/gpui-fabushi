//! Durable TaskSpace registry backed by `bot_browser::PageLedgerStore` and atomic JSON metadata,
//! with compact round-end status line rendering via `bot_browser::round_status`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use bot_browser::page_ledger::{FinishPlan, PageLedger, PageLedgerStore, PageOrigin};
use bot_browser::round_status::{
    RoundSpaceState, RoundSpaceStatus, RoundStatusPage, RoundStatusTracker,
};
use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use super::types::{
    BrowserRpcError, SpaceTabSummary, TaskSpaceRecord, TaskSpaceStatus, TaskSpaceSummary,
};
use crate::atomic_io::write_file_atomic;

const SPACES_INDEX_FILE: &str = "spaces_index.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedSpaceIndex {
    next_space_id: u64,
    active_space_id: Option<u64>,
    spaces: BTreeMap<u64, TaskSpaceRecord>,
}

/// Manages persistent TaskSpace lifecycle state atop immutable versioned [`PageLedgerStore`].
pub struct SpaceRegistry {
    index_path: PathBuf,
    ledger_store: Arc<PageLedgerStore>,
    state: RwLock<PersistedSpaceIndex>,
}

impl SpaceRegistry {
    pub fn open(data_dir: PathBuf, browser_instance_id: Option<String>) -> Self {
        let ledger_dir = data_dir.join("page_ledgers");
        let index_path = data_dir.join(SPACES_INDEX_FILE);
        let ledger_store = Arc::new(PageLedgerStore::new(ledger_dir, browser_instance_id));
        let loaded = std::fs::read_to_string(&index_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PersistedSpaceIndex>(&raw).ok())
            .unwrap_or_else(|| PersistedSpaceIndex {
                next_space_id: 1,
                active_space_id: None,
                spaces: BTreeMap::new(),
            });
        let mut init = loaded;
        if init.next_space_id == 0 {
            init.next_space_id = init
                .spaces
                .keys()
                .copied()
                .max()
                .unwrap_or(0)
                .saturating_add(1);
        }
        Self {
            index_path,
            ledger_store,
            state: RwLock::new(init),
        }
    }

    pub fn ledger_store(&self) -> &Arc<PageLedgerStore> {
        &self.ledger_store
    }

    fn persist_locked(&self, state: &PersistedSpaceIndex) -> Result<(), BrowserRpcError> {
        if let Some(parent) = self.index_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                BrowserRpcError::Internal(format!(
                    "failed creating browser_service dir '{}': {e}",
                    parent.display()
                ))
            })?;
        }
        let bytes = serde_json::to_vec_pretty(state).map_err(|e| {
            BrowserRpcError::Internal(format!("failed serializing TaskSpace index: {e}"))
        })?;
        write_file_atomic(&self.index_path, &bytes, true).map_err(|e| {
            BrowserRpcError::Internal(format!(
                "failed persisting TaskSpace index '{}': {e}",
                self.index_path.display()
            ))
        })?;
        Ok(())
    }

    fn summarize_record(&self, rec: &TaskSpaceRecord) -> TaskSpaceSummary {
        let ledger = self
            .ledger_store
            .read(rec.space_id)
            .unwrap_or_else(|_| PageLedger::empty(rec.space_id, None));
        let mut tabs = Vec::with_capacity(ledger.pages.len());
        for (label, entry) in &ledger.pages {
            let active = rec
                .active_tab_label
                .as_deref()
                .is_some_and(|a| a == label.as_str());
            let source = if entry.target_id.starts_with("chrome:") {
                "extension"
            } else {
                "cef"
            };
            tabs.push(SpaceTabSummary {
                label: label.clone(),
                target_id: entry.target_id.clone(),
                opened_by: match entry.opened_by {
                    PageOrigin::Agent => "agent".to_string(),
                    PageOrigin::Unknown => "user".to_string(),
                },
                url: None,
                title: None,
                active,
                source: source.to_string(),
            });
        }
        TaskSpaceSummary {
            space_id: format!("sp_{}", rec.space_id),
            numeric_id: rec.space_id,
            name: rec.name.clone(),
            status: rec.status,
            ownership: rec.ownership.clone(),
            user_control_pending: ledger.user_control_pending,
            active_tab_label: rec.active_tab_label.clone(),
            profile_id: rec.profile_id.clone(),
            tab_count: tabs.len(),
            tabs,
            kept_tabs: rec.kept_tabs,
            created_at_ms: rec.created_at_ms,
            updated_at_ms: rec.updated_at_ms,
        }
    }

    pub fn active_space_id(&self) -> Option<u64> {
        self.state.read().active_space_id
    }

    pub fn space_profile_id(&self, space_id: u64) -> Option<String> {
        self.state
            .read()
            .spaces
            .get(&space_id)
            .and_then(|r| r.profile_id.clone())
    }

    pub fn active_space_profile_id(&self) -> Option<String> {
        let g = self.state.read();
        let active = g.active_space_id?;
        g.spaces.get(&active).and_then(|r| r.profile_id.clone())
    }

    pub fn set_space_profile(
        &self,
        space_id: u64,
        profile_id: Option<String>,
    ) -> Result<TaskSpaceSummary, BrowserRpcError> {
        let clean = profile_id
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let now_ms = Utc::now().timestamp_millis();
        let rec = {
            let mut g = self.state.write();
            let entry = g.spaces.get_mut(&space_id).ok_or_else(|| {
                BrowserRpcError::NotFound(format!("TaskSpace 'sp_{space_id}' not found"))
            })?;
            entry.profile_id = clean;
            entry.updated_at_ms = now_ms;
            let cloned = entry.clone();
            self.persist_locked(&g)?;
            cloned
        };
        Ok(self.summarize_record(&rec))
    }

    pub fn clear_profile_bindings(&self, profile_id: &str) {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut g = self.state.write();
        let mut changed = false;
        for rec in g.spaces.values_mut() {
            if rec.profile_id.as_deref() == Some(trimmed) {
                rec.profile_id = None;
                rec.updated_at_ms = now_ms;
                changed = true;
            }
        }
        if changed {
            let _ = self.persist_locked(&g);
        }
    }

    pub fn get_space(&self, space_id: u64) -> Option<TaskSpaceSummary> {
        let rec = self.state.read().spaces.get(&space_id).cloned()?;
        Some(self.summarize_record(&rec))
    }

    pub fn list_spaces(&self) -> (Vec<TaskSpaceSummary>, Option<String>) {
        let (records, active_id) = {
            let g = self.state.read();
            (
                g.spaces.values().cloned().collect::<Vec<_>>(),
                g.active_space_id,
            )
        };
        let summaries = records
            .iter()
            .map(|r| self.summarize_record(r))
            .collect::<Vec<_>>();
        (summaries, active_id.map(|id| format!("sp_{id}")))
    }

    pub fn create_space(
        &self,
        name: Option<String>,
        initial_target_id: Option<&str>,
    ) -> Result<TaskSpaceSummary, BrowserRpcError> {
        self.create_space_with_profile(name, initial_target_id, None)
    }

    pub fn create_space_with_profile(
        &self,
        name: Option<String>,
        initial_target_id: Option<&str>,
        profile_id: Option<String>,
    ) -> Result<TaskSpaceSummary, BrowserRpcError> {
        let clean_profile = profile_id
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let now_ms = Utc::now().timestamp_millis();
        let (space_id, rec) = {
            let mut g = self.state.write();
            let id = g.next_space_id.max(1);
            g.next_space_id = id.saturating_add(1);
            let display_name = name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| format!("TaskSpace {id}"));
            let rec = TaskSpaceRecord {
                space_id: id,
                name: display_name,
                status: TaskSpaceStatus::Ready,
                ownership: "agent".to_string(),
                active_tab_label: initial_target_id.map(|_| "p1".to_string()),
                profile_id: clean_profile,
                kept_tabs: false,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            };
            g.spaces.insert(id, rec.clone());
            g.active_space_id = Some(id);
            self.persist_locked(&g)?;
            (id, rec)
        };

        let target = initial_target_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("space-{space_id}-p1"));
        self.ledger_store
            .initialize_created_space(space_id, &target)
            .map_err(|e| {
                BrowserRpcError::Internal(format!(
                    "failed initializing PageLedger for space {space_id}: {e}"
                ))
            })?;

        let mut updated = rec;
        updated.active_tab_label = Some("p1".to_string());
        {
            let mut g = self.state.write();
            g.spaces.insert(space_id, updated.clone());
            self.persist_locked(&g)?;
        }
        Ok(self.summarize_record(&updated))
    }

    pub fn claim_space(&self, space_id: u64) -> Result<TaskSpaceSummary, BrowserRpcError> {
        let now_ms = Utc::now().timestamp_millis();
        let rec = {
            let mut g = self.state.write();
            let entry = g.spaces.get_mut(&space_id).ok_or_else(|| {
                BrowserRpcError::NotFound(format!("TaskSpace 'sp_{space_id}' not found"))
            })?;
            if entry.status == TaskSpaceStatus::Closed {
                return Err(BrowserRpcError::Conflict(format!(
                    "TaskSpace 'sp_{space_id}' is already closed and cannot be claimed"
                )));
            }
            entry.status = TaskSpaceStatus::Ready;
            entry.ownership = "agent".to_string();
            entry.updated_at_ms = now_ms;
            let cloned = entry.clone();
            g.active_space_id = Some(space_id);
            self.persist_locked(&g)?;
            cloned
        };
        self.ledger_store
            .cancel_user_control(space_id)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger error: {e}")))?;
        Ok(self.summarize_record(&rec))
    }

    pub fn transition_to_user_control(
        &self,
        space_id: u64,
        ownership_label: &str,
    ) -> Result<TaskSpaceSummary, BrowserRpcError> {
        let now_ms = Utc::now().timestamp_millis();
        let rec = {
            let mut g = self.state.write();
            let entry = g.spaces.get_mut(&space_id).ok_or_else(|| {
                BrowserRpcError::NotFound(format!("TaskSpace 'sp_{space_id}' not found"))
            })?;
            if entry.status == TaskSpaceStatus::Closed {
                return Err(BrowserRpcError::Conflict(format!(
                    "TaskSpace 'sp_{space_id}' is already closed"
                )));
            }
            entry.status = TaskSpaceStatus::UserControl;
            entry.ownership = ownership_label.to_string();
            entry.updated_at_ms = now_ms;
            let cloned = entry.clone();
            self.persist_locked(&g)?;
            cloned
        };
        self.ledger_store
            .begin_user_control(space_id)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger error: {e}")))?;
        Ok(self.summarize_record(&rec))
    }

    pub fn finish_space(
        &self,
        space_id: u64,
        keep: bool,
    ) -> Result<(TaskSpaceSummary, FinishPlan), BrowserRpcError> {
        let now_ms = Utc::now().timestamp_millis();
        let ledger = self
            .ledger_store
            .read(space_id)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger read error: {e}")))?;
        let plan = ledger.plan_finish(keep);

        if !keep {
            for (label, entry) in &ledger.pages {
                if entry.opened_by == PageOrigin::Agent {
                    let _ = self.ledger_store.close_page(space_id, label);
                }
            }
        }

        let rec = {
            let mut g = self.state.write();
            let entry = g.spaces.get_mut(&space_id).ok_or_else(|| {
                BrowserRpcError::NotFound(format!("TaskSpace 'sp_{space_id}' not found"))
            })?;
            entry.status = if keep || !plan.preserved_user_targets.is_empty() {
                TaskSpaceStatus::Finished
            } else {
                TaskSpaceStatus::Closed
            };
            entry.ownership = "user".to_string();
            entry.kept_tabs = keep;
            entry.updated_at_ms = now_ms;
            let cloned = entry.clone();
            if g.active_space_id == Some(space_id) {
                g.active_space_id = None;
            }
            self.persist_locked(&g)?;
            cloned
        };
        Ok((self.summarize_record(&rec), plan))
    }

    pub fn add_tab(
        &self,
        space_id: u64,
        target_id: &str,
        opened_by: PageOrigin,
    ) -> Result<SpaceTabSummary, BrowserRpcError> {
        let managed = self
            .ledger_store
            .add_page(space_id, target_id, None, opened_by)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger add_page failed: {e}")))?;
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut g = self.state.write();
            if let Some(entry) = g.spaces.get_mut(&space_id) {
                entry.active_tab_label = Some(managed.label.clone());
                entry.updated_at_ms = now_ms;
                let _ = self.persist_locked(&g);
            }
        }
        Ok(SpaceTabSummary {
            label: managed.label,
            target_id: managed.target_id,
            opened_by: match managed.opened_by {
                PageOrigin::Agent => "agent".to_string(),
                PageOrigin::Unknown => "user".to_string(),
            },
            url: None,
            title: None,
            active: true,
            source: if target_id.starts_with("chrome:") {
                "extension".to_string()
            } else {
                "cef".to_string()
            },
        })
    }

    pub fn switch_tab(
        &self,
        space_id: u64,
        tab_selector: &str,
    ) -> Result<SpaceTabSummary, BrowserRpcError> {
        let ledger = self
            .ledger_store
            .read(space_id)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger read failed: {e}")))?;
        let found = ledger
            .pages
            .iter()
            .find(|(lbl, entry)| lbl.as_str() == tab_selector || entry.target_id == tab_selector)
            .map(|(lbl, entry)| (lbl.clone(), entry.clone()))
            .ok_or_else(|| {
                BrowserRpcError::NotFound(format!(
                    "tab '{tab_selector}' not found in TaskSpace 'sp_{space_id}'"
                ))
            })?;
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut g = self.state.write();
            if let Some(entry) = g.spaces.get_mut(&space_id) {
                entry.active_tab_label = Some(found.0.clone());
                entry.updated_at_ms = now_ms;
                g.active_space_id = Some(space_id);
                let _ = self.persist_locked(&g);
            }
        }
        Ok(SpaceTabSummary {
            label: found.0,
            target_id: found.1.target_id.clone(),
            opened_by: match found.1.opened_by {
                PageOrigin::Agent => "agent".to_string(),
                PageOrigin::Unknown => "user".to_string(),
            },
            url: None,
            title: None,
            active: true,
            source: if found.1.target_id.starts_with("chrome:") {
                "extension".to_string()
            } else {
                "cef".to_string()
            },
        })
    }

    pub fn close_tab(
        &self,
        space_id: u64,
        tab_selector: &str,
    ) -> Result<SpaceTabSummary, BrowserRpcError> {
        let ledger = self
            .ledger_store
            .read(space_id)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger read failed: {e}")))?;
        let (label, entry) = ledger
            .pages
            .iter()
            .find(|(lbl, e)| lbl.as_str() == tab_selector || e.target_id == tab_selector)
            .map(|(lbl, e)| (lbl.clone(), e.clone()))
            .ok_or_else(|| {
                BrowserRpcError::NotFound(format!(
                    "tab '{tab_selector}' not found in TaskSpace 'sp_{space_id}'"
                ))
            })?;
        if entry.opened_by == PageOrigin::Unknown {
            return Err(BrowserRpcError::PermissionDenied(format!(
                "refusing to close user-opened tab '{label}' in TaskSpace 'sp_{space_id}'"
            )));
        }
        let closed = self
            .ledger_store
            .close_page(space_id, &label)
            .map_err(|e| BrowserRpcError::Internal(format!("PageLedger close_page failed: {e}")))?;
        Ok(SpaceTabSummary {
            label: closed.label,
            target_id: closed.target_id,
            opened_by: "agent".to_string(),
            url: None,
            title: None,
            active: false,
            source: "cef".to_string(),
        })
    }

    /// Marks every non-closed TaskSpace as user-controlled during an emergency stop.
    pub fn emergency_stop_spaces(&self, only_space_id: Option<u64>) -> usize {
        let targets: Vec<u64> = {
            let g = self.state.read();
            g.spaces
                .values()
                .filter(|r| {
                    r.status != TaskSpaceStatus::Closed
                        && only_space_id.is_none_or(|id| id == r.space_id)
                })
                .map(|r| r.space_id)
                .collect()
        };
        let mut affected = 0usize;
        for sid in targets {
            if self.transition_to_user_control(sid, "user").is_ok() {
                affected += 1;
            }
        }
        affected
    }

    /// Resolves a deterministic session ID for `BotBrowserOrchestrator` given optional space/tab selectors.
    pub fn resolve_orchestrator_session_id(
        &self,
        space_id: Option<u64>,
        tab_id: Option<&str>,
    ) -> String {
        let effective_space_id = space_id.or_else(|| self.active_space_id());
        if let Some(sid) = effective_space_id {
            if let Some(tab) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Ok(ledger) = self.ledger_store.read(sid) {
                    if let Some(entry) = ledger.pages.get(tab) {
                        return entry.target_id.clone();
                    }
                    if let Some(entry) = ledger.pages.values().find(|e| e.target_id == tab) {
                        return entry.target_id.clone();
                    }
                }
                return if space_id.is_some() {
                    format!("space-{sid}-{tab}")
                } else {
                    tab.to_string()
                };
            }
            if let Some(rec) = self.state.read().spaces.get(&sid) {
                if let Some(ref lbl) = rec.active_tab_label {
                    if let Ok(ledger) = self.ledger_store.read(sid) {
                        if let Some(entry) = ledger.pages.get(lbl) {
                            return entry.target_id.clone();
                        }
                    }
                }
            }
            if let Ok(ledger) = self.ledger_store.read(sid) {
                if let Some(entry) = ledger.pages.values().next() {
                    return entry.target_id.clone();
                }
            }
            return format!("space-{sid}-p1");
        }
        if let Some(tab) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
            return tab.to_string();
        }
        "fabushi-browser-default".to_string()
    }

    /// Renders a compact ego-lite-grade round-end status line across all tracked spaces.
    pub fn format_round_status_line(&self, focus_space_id: Option<u64>) -> Option<String> {
        let (spaces, _) = self.list_spaces();
        if spaces.is_empty() {
            return None;
        }
        let mut tracker = RoundStatusTracker::new();
        for sp in &spaces {
            if let Some(focus) = focus_space_id {
                if sp.numeric_id != focus && sp.status == TaskSpaceStatus::Closed {
                    continue;
                }
            }
            tracker.touch_space(sp.numeric_id, sp.name.clone());
            let state = match sp.status {
                TaskSpaceStatus::Ready => RoundSpaceState::Ready,
                TaskSpaceStatus::UserControl => RoundSpaceState::UserControl,
                TaskSpaceStatus::Finished => RoundSpaceState::Finished,
                TaskSpaceStatus::Closed => RoundSpaceState::Closed,
            };
            let pages: Vec<RoundStatusPage> = sp
                .tabs
                .iter()
                .map(|t| RoundStatusPage {
                    label: t.label.clone(),
                    title: t
                        .title
                        .clone()
                        .or_else(|| t.url.clone())
                        .unwrap_or_else(|| t.target_id.clone()),
                    target_id: t.target_id.clone(),
                    opened_by: if t.opened_by == "agent" {
                        PageOrigin::Agent
                    } else {
                        PageOrigin::Unknown
                    },
                    created_in_task: false,
                })
                .collect();
            tracker.record_space_status(
                sp.numeric_id,
                RoundSpaceStatus {
                    state,
                    pages: Some(pages),
                    created_by_user: sp.ownership == "user",
                },
            );
        }
        tracker.format_line(&[])
    }
}
