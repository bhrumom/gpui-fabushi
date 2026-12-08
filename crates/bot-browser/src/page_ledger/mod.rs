//! Immutable versioned TaskSpace page ledger (`PageLedgerStore`).
//!
//! Tracks permanent monotonic page labels (`p1`, `p2`, ...), page provenance (`Agent` vs
//! `Unknown`), `retained_targets`, `user_control_pending` boundaries, and persisted
//! [`PageRefState`] per tab so user-opened tabs are never closed by `finish(keep)`.
//!
//! Every write creates a new immutable numbered file (`space-<id>@<instance>.<seq>.json`) with
//! `create_new(true)` (`O_EXCL`) and `0o600` permissions (never truncating or renaming over an
//! open file) and best-effort removes superseded versions.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::ref_registry::PageRefState;


mod store;
pub use store::PageLedgerStore;

/// Provenance of a browser tab observed in a TaskSpace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageOrigin {
    Agent,
    #[default]
    Unknown,
}

/// Durable ledger record for one managed page inside a TaskSpace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLedgerEntry {
    pub target_id: String,
    pub opened_by: PageOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<PageRefState>,
}

/// Resolved managed page paired with its permanent label (`p1`, `p2`, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedPage {
    pub label: String,
    pub target_id: String,
    pub opened_by: PageOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refs: Option<PageRefState>,
}

impl ManagedPage {
    pub(super) fn from_entry(label: String, entry: PageLedgerEntry) -> Self {
        Self {
            label,
            target_id: entry.target_id,
            opened_by: entry.opened_by,
            refs: entry.refs,
        }
    }
}

/// Complete durable state of a TaskSpace's managed and unmanaged browser tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLedger {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_instance_id: Option<String>,
    pub space_id: u64,
    pub next_label: u64,
    #[serde(default)]
    pub used_labels: Vec<String>,
    #[serde(default)]
    pub released_labels: Vec<String>,
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub user_control_pending: bool,
    #[serde(default)]
    pub unmanaged_targets: BTreeMap<String, PageOrigin>,
    #[serde(default)]
    pub retained_targets: Vec<String>,
    #[serde(default)]
    pub pages: BTreeMap<String, PageLedgerEntry>,
}

/// Options controlling how [`PageLedgerStore::reconcile`] classifies newly discovered live tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileOptions {
    pub auto_adopt_new: bool,
    pub after_user_control: bool,
}

/// Safe teardown plan computed by [`PageLedger::plan_finish`] ensuring user-owned tabs are
/// preserved untouched while agent-owned tabs are either closed or retained for the user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishPlan {
    pub close_targets: Vec<String>,
    pub retain_targets: Vec<String>,
    pub preserved_user_targets: Vec<String>,
}

impl PageLedger {
    pub fn empty(space_id: u64, browser_instance_id: Option<String>) -> Self {
        Self {
            browser_instance_id,
            space_id,
            next_label: 1,
            used_labels: Vec::new(),
            released_labels: Vec::new(),
            initialized: false,
            user_control_pending: false,
            unmanaged_targets: BTreeMap::new(),
            retained_targets: Vec::new(),
            pages: BTreeMap::new(),
        }
    }

    /// Computes which targets may be closed vs retained when finishing a TaskSpace.
    ///
    /// Guarantees:
    /// - Any unmanaged target with `PageOrigin::Unknown` (user-opened tab) is ALWAYS preserved and
    ///   never scheduled for close.
    /// - Any managed page with `opened_by == PageOrigin::Unknown` (adopted user tab) is NEVER
    ///   scheduled for close.
    /// - When `keep_agent_tabs` is `true`, agent-opened tabs are placed in `retain_targets` so the
    ///   user can inspect results after the task finishes.
    pub fn plan_finish(&self, keep_agent_tabs: bool) -> FinishPlan {
        let mut plan = FinishPlan::default();
        let mut seen: HashSet<String> = HashSet::new();

        for entry in self.pages.values() {
            if !seen.insert(entry.target_id.clone()) {
                continue;
            }
            match entry.opened_by {
                PageOrigin::Agent => {
                    if keep_agent_tabs {
                        plan.retain_targets.push(entry.target_id.clone());
                    } else {
                        plan.close_targets.push(entry.target_id.clone());
                    }
                }
                PageOrigin::Unknown => {
                    plan.preserved_user_targets.push(entry.target_id.clone());
                }
            }
        }

        for (target_id, origin) in &self.unmanaged_targets {
            if !seen.insert(target_id.clone()) {
                continue;
            }
            match origin {
                PageOrigin::Unknown => plan.preserved_user_targets.push(target_id.clone()),
                PageOrigin::Agent => {
                    if keep_agent_tabs {
                        plan.retain_targets.push(target_id.clone());
                    } else {
                        plan.close_targets.push(target_id.clone());
                    }
                }
            }
        }

        for retained in &self.retained_targets {
            if seen.insert(retained.clone()) {
                plan.retain_targets.push(retained.clone());
            }
        }

        plan
    }
}

