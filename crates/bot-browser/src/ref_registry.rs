//! Stable monotonic public element reference registry across browser snapshots.
//!
//! Maps browser node identity `(frame_id, backend_node_id, document_id)` to monotonic public ref
//! IDs (`el_1`, `el_2`, ...) that remain stable across repeated snapshots of the same document
//! while failing closed with [`BotBrowserError::StaleRef`] whenever a document navigates or a
//! prior snapshot ref has been invalidated.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::types::BotBrowserError;

const MAX_INVALIDATED_REFS_PER_TARGET: usize = 10_000;

/// Provenance of a snapshot node's owning frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameProvenance {
    #[default]
    Page,
    Frame,
    Unknown,
}

/// Input descriptor for registering a single element into [`PageRefRegistry`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotRefInput {
    pub raw_ref_id: Option<String>,
    pub backend_node_id: i64,
    pub frame_id: Option<String>,
    pub session_id: Option<String>,
    pub frame_provenance: FrameProvenance,
    pub document_id: Option<String>,
    pub role: Option<String>,
    pub name: Option<String>,
    pub stable_locator: Option<String>,
}

/// Persisted element reference record inside [`PageRefState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPageRef {
    pub ref_id: String,
    pub backend_node_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub frame_provenance: FrameProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable_locator: Option<String>,
    #[serde(default)]
    pub snapshot_rev: u64,
    pub active: bool,
}

/// Serializable state for one browser tab/target's reference table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRefState {
    pub next_ref: u64,
    #[serde(default)]
    pub snapshot_rev: u64,
    #[serde(default)]
    pub refs: Vec<StoredPageRef>,
}

impl Default for PageRefState {
    fn default() -> Self {
        Self {
            next_ref: 1,
            snapshot_rev: 0,
            refs: Vec::new(),
        }
    }
}

/// Parses an optional `@rev=<N>` suffix from a public ref string and normalizes the ref ID
/// (`@el_1`, `@e1`, `e1`, `1`, `el_1`, `el_1@rev=3` -> `("el_1", Some(3))`).
pub fn parse_ref_id_and_rev(raw: &str) -> (String, Option<u64>) {
    let trimmed = raw.trim();
    if let Some((base, rev_part)) = trimmed.split_once("@rev=") {
        let rev = rev_part.trim().parse::<u64>().ok();
        return (normalize_public_ref_id(base), rev);
    }
    (normalize_public_ref_id(trimmed), None)
}

/// Normalizes public element reference shorthands (`@el_5`, `@e5`, `e5`, `5`, `el_5`) to `el_5`.
pub fn normalize_public_ref_id(raw: &str) -> String {
    let base = raw.split("@rev=").next().unwrap_or(raw).trim();
    let stripped = base.strip_prefix('@').unwrap_or(base).trim();
    if let Some(num) = stripped.strip_prefix("el_") {
        if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
            return format!("el_{num}");
        }
    }
    if let Some(num) = stripped
        .strip_prefix('e')
        .or_else(|| stripped.strip_prefix('E'))
    {
        if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
            return format!("el_{num}");
        }
    }
    if !stripped.is_empty() && stripped.bytes().all(|b| b.is_ascii_digit()) {
        return format!("el_{stripped}");
    }
    stripped.to_string()
}

fn parse_numeric_ref_id(ref_id: &str) -> Option<u64> {
    let num = ref_id.strip_prefix("el_")?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    num.parse::<u64>().ok().filter(|&n| n >= 1)
}

/// Validates a deserialized [`PageRefState`], rejecting corrupt or inconsistent mappings instead
/// of silently guessing native node IDs.
pub fn validate_page_ref_state(state: &PageRefState) -> Result<(), BotBrowserError> {
    if state.next_ref < 1 {
        return Err(BotBrowserError::Storage(
            "Invalid persisted Page refs (next_ref < 1); take a fresh snapshot".to_string(),
        ));
    }
    let mut seen_ids: HashSet<&str> = HashSet::with_capacity(state.refs.len());
    for entry in &state.refs {
        let Some(num) = parse_numeric_ref_id(&entry.ref_id) else {
            return Err(BotBrowserError::Storage(format!(
                "Invalid persisted Page ref id '{}'; take a fresh snapshot",
                entry.ref_id
            )));
        };
        if num >= state.next_ref {
            return Err(BotBrowserError::Storage(format!(
                "Persisted Page ref '{}' exceeds next_ref {}; take a fresh snapshot",
                entry.ref_id, state.next_ref
            )));
        }
        if !seen_ids.insert(entry.ref_id.as_str()) {
            return Err(BotBrowserError::Storage(format!(
                "Duplicate persisted Page ref '{}'; take a fresh snapshot",
                entry.ref_id
            )));
        }
        if entry.backend_node_id <= 0 {
            return Err(BotBrowserError::Storage(format!(
                "Invalid backend_node_id {} for Page ref '{}'; take a fresh snapshot",
                entry.backend_node_id, entry.ref_id
            )));
        }
    }
    Ok(())
}

type NodeIdentityKey = (Option<String>, i64, Option<String>);

fn node_identity_key(
    frame_id: Option<&str>,
    backend_node_id: i64,
    document_id: Option<&str>,
) -> NodeIdentityKey {
    (
        frame_id.map(ToString::to_string),
        backend_node_id,
        document_id.map(ToString::to_string),
    )
}

/// Computes the document identity fingerprint for a ref given a frame -> document ID table.
pub fn page_ref_document_id(
    frame_provenance: FrameProvenance,
    frame_id: Option<&str>,
    frame_docs: &HashMap<String, String>,
) -> Option<String> {
    if frame_provenance == FrameProvenance::Unknown {
        let mut pairs: Vec<(&String, &String)> = frame_docs.iter().collect();
        pairs.sort_by(|(a, _), (b, _)| a.cmp(b));
        return serde_json::to_string(&pairs).ok();
    }
    let key = frame_id.unwrap_or("");
    frame_docs.get(key).cloned()
}

/// Per-target registry keeping stable monotonic public refs (`el_1`, `el_2`, ...) across
/// snapshots and failing closed with [`BotBrowserError::StaleRef`] on invalidated refs.
#[derive(Debug, Clone, Default)]
pub struct PageRefRegistry {
    states: HashMap<String, PageRefState>,
}

impl PageRefRegistry {
    pub fn new() -> Self {
        Self {
            states: HashMap::new(),
        }
    }

    pub fn current_rev(&self, target_id: &str) -> u64 {
        self.states
            .get(target_id)
            .map_or(0, |st| st.snapshot_rev)
    }

    /// Replaces the active ref set for `target_id` with a fresh full/viewport snapshot.
    /// Previously active nodes absent from `inputs` become invalidated (never reused for other
    /// nodes) so stale clicks fail closed with [`BotBrowserError::StaleRef`].
    pub fn replace(
        &mut self,
        target_id: &str,
        inputs: &[SnapshotRefInput],
    ) -> (u64, HashMap<String, String>) {
        self.register(target_id, inputs, true)
    }

    /// Merges a subtree/incremental snapshot into `target_id`, preserving previously active refs.
    pub fn merge(
        &mut self,
        target_id: &str,
        inputs: &[SnapshotRefInput],
    ) -> (u64, HashMap<String, String>) {
        self.register(target_id, inputs, false)
    }

    fn register(
        &mut self,
        target_id: &str,
        inputs: &[SnapshotRefInput],
        replace: bool,
    ) -> (u64, HashMap<String, String>) {
        let state = self.states.entry(target_id.to_string()).or_default();
        state.snapshot_rev = state.snapshot_rev.saturating_add(1);
        let new_rev = state.snapshot_rev;

        if replace {
            for entry in &mut state.refs {
                entry.active = false;
            }
        }

        let mut index_by_identity: HashMap<NodeIdentityKey, usize> = HashMap::new();
        let mut index_by_id: HashMap<String, usize> = HashMap::new();
        for (idx, entry) in state.refs.iter().enumerate() {
            index_by_id.insert(entry.ref_id.clone(), idx);
            if entry.frame_provenance != FrameProvenance::Unknown {
                let key = node_identity_key(
                    entry.frame_id.as_deref(),
                    entry.backend_node_id,
                    entry.document_id.as_deref(),
                );
                index_by_identity.insert(key, idx);
            }
        }

        let mut raw_to_public: HashMap<String, String> = HashMap::new();

        for input in inputs {
            if input.backend_node_id <= 0 {
                continue;
            }
            let identity = node_identity_key(
                input.frame_id.as_deref(),
                input.backend_node_id,
                input.document_id.as_deref(),
            );

            let reused_idx = if input.frame_provenance == FrameProvenance::Unknown {
                None
            } else {
                index_by_identity.get(&identity).copied()
            };

            let public_ref_id = if let Some(idx) = reused_idx {
                let existing = &mut state.refs[idx];
                existing.active = true;
                existing.snapshot_rev = new_rev;
                existing.session_id = input
                    .session_id
                    .clone()
                    .or_else(|| existing.session_id.clone());
                existing.role = input.role.clone().or_else(|| existing.role.clone());
                existing.name = input.name.clone().or_else(|| existing.name.clone());
                existing.stable_locator = input
                    .stable_locator
                    .clone()
                    .or_else(|| existing.stable_locator.clone());
                existing.frame_provenance = input.frame_provenance;
                existing.ref_id.clone()
            } else {
                let candidate_num = state.next_ref;
                state.next_ref = state.next_ref.saturating_add(1);
                let ref_id = format!("el_{candidate_num}");
                let new_idx = state.refs.len();
                state.refs.push(StoredPageRef {
                    ref_id: ref_id.clone(),
                    backend_node_id: input.backend_node_id,
                    frame_id: input.frame_id.clone(),
                    session_id: input.session_id.clone(),
                    frame_provenance: input.frame_provenance,
                    document_id: input.document_id.clone(),
                    role: input.role.clone(),
                    name: input.name.clone(),
                    stable_locator: input.stable_locator.clone(),
                    snapshot_rev: new_rev,
                    active: true,
                });
                index_by_id.insert(ref_id.clone(), new_idx);
                if input.frame_provenance != FrameProvenance::Unknown {
                    index_by_identity.insert(identity, new_idx);
                }
                ref_id
            };

            if let Some(raw_id) = input.raw_ref_id.as_deref().filter(|s| !s.is_empty()) {
                raw_to_public.insert(raw_id.to_string(), public_ref_id);
            }
        }

        prune_excess_invalidated(state);
        (new_rev, raw_to_public)
    }

    /// Allocates a fresh monotonic public ref ID (`el_N`) on `target_id` without inserting a
    /// `backend_node_id <= 0` record, preventing ref ID collisions between AX-backed nodes and
    /// DOM-only nodes inside the same snapshot.
    pub fn allocate_ephemeral_ref(&mut self, target_id: &str) -> String {
        let state = self.states.entry(target_id.to_string()).or_default();
        let candidate_num = state.next_ref.max(1);
        state.next_ref = candidate_num.saturating_add(1);
        format!("el_{candidate_num}")
    }

    /// Advances `target_id`'s tracked `snapshot_rev` to at least `min_rev` so `PageRefRegistry`,
    /// `BrowserSnapshot.snapshot_rev`, and `window.__fabushiSnapshot.rev` stay strictly aligned.
    pub fn sync_snapshot_rev(&mut self, target_id: &str, min_rev: u64) -> u64 {
        let state = self.states.entry(target_id.to_string()).or_default();
        if min_rev > state.snapshot_rev {
            state.snapshot_rev = min_rev;
        }
        state.snapshot_rev
    }

    /// Marks every ref on `target_id` as invalidated (e.g. after full-page navigation or reload)
    /// and advances `snapshot_rev`.
    pub fn invalidate_all(&mut self, target_id: &str) {
        if let Some(state) = self.states.get_mut(target_id) {
            let mut changed = false;
            for entry in &mut state.refs {
                if entry.active {
                    entry.active = false;
                    changed = true;
                }
            }
            if changed {
                state.snapshot_rev = state.snapshot_rev.saturating_add(1);
            }
            prune_excess_invalidated(state);
        }
    }

    /// Invalidates all refs belonging to frames whose document identity changed compared to
    /// `frame_docs`.
    pub fn invalidate_changed_documents(
        &mut self,
        target_id: &str,
        frame_docs: &HashMap<String, String>,
    ) {
        let Some(state) = self.states.get_mut(target_id) else {
            return;
        };
        let mut invalidated_any = false;
        for entry in &mut state.refs {
            if !entry.active {
                continue;
            }
            let current_doc = page_ref_document_id(
                entry.frame_provenance,
                entry.frame_id.as_deref(),
                frame_docs,
            );
            if entry.document_id.is_none() || entry.document_id != current_doc {
                entry.active = false;
                invalidated_any = true;
            }
        }
        if invalidated_any {
            state.snapshot_rev = state.snapshot_rev.saturating_add(1);
        }
        prune_excess_invalidated(state);
    }

    /// Returns `true` when `ref_id` was previously issued for `target_id` and is now invalidated.
    pub fn is_invalidated(&self, target_id: &str, ref_id: &str) -> bool {
        let (norm, _) = parse_ref_id_and_rev(ref_id);
        self.states
            .get(target_id)
            .is_some_and(|st| st.refs.iter().any(|r| r.ref_id == norm && !r.active))
    }

    /// Returns the active [`StoredPageRef`] for `ref_id`, if present and active.
    pub fn get_active(&self, target_id: &str, ref_id: &str) -> Option<&StoredPageRef> {
        let (norm, _) = parse_ref_id_and_rev(ref_id);
        self.states
            .get(target_id)
            .and_then(|st| st.refs.iter().find(|r| r.ref_id == norm && r.active))
    }

    /// Resolves `raw_ref` (which may optionally include `@rev=N`), returning:
    /// - `Err(BotBrowserError::StaleRef { .. })` if the expected snapshot rev mismatches OR if the
    ///   ref has been invalidated;
    /// - `Ok(Some(entry))` if the ref is registered and currently active;
    /// - `Ok(None)` if no ref table entry exists yet (allowing DOM-only fallback refs).
    pub fn resolve_ref(
        &self,
        target_id: &str,
        raw_ref: &str,
    ) -> Result<Option<&StoredPageRef>, BotBrowserError> {
        let (norm, expected_rev) = parse_ref_id_and_rev(raw_ref);
        let Some(state) = self.states.get(target_id) else {
            return Ok(None);
        };
        if let Some(exp) = expected_rev {
            if state.snapshot_rev > 0 && exp != state.snapshot_rev {
                return Err(BotBrowserError::StaleRef {
                    ref_id: norm,
                    expected_rev: exp,
                    current_rev: state.snapshot_rev,
                });
            }
        }
        if let Some(entry) = state.refs.iter().find(|r| r.ref_id == norm) {
            if !entry.active {
                return Err(BotBrowserError::StaleRef {
                    ref_id: norm,
                    expected_rev: expected_rev.unwrap_or(entry.snapshot_rev),
                    current_rev: state.snapshot_rev,
                });
            }
            return Ok(Some(entry));
        }
        Ok(None)
    }

    /// Exports a clone of `target_id`'s [`PageRefState`] for persistence in [`crate::PageLedgerStore`].
    pub fn export_state(&self, target_id: &str) -> Option<PageRefState> {
        self.states.get(target_id).cloned()
    }

    /// Validates and restores a previously exported [`PageRefState`] for `target_id`.
    pub fn restore(
        &mut self,
        target_id: &str,
        state: PageRefState,
    ) -> Result<(), BotBrowserError> {
        validate_page_ref_state(&state)?;
        let mut cloned = state;
        prune_excess_invalidated(&mut cloned);
        self.states.insert(target_id.to_string(), cloned);
        Ok(())
    }

    /// Clears all state for `target_id`.
    pub fn clear(&mut self, target_id: &str) {
        self.states.remove(target_id);
    }
}

fn prune_excess_invalidated(state: &mut PageRefState) {
    let mut inactive_count = state.refs.iter().filter(|r| !r.active).count();
    if inactive_count <= MAX_INVALIDATED_REFS_PER_TARGET {
        return;
    }
    state.refs.retain(|entry| {
        if !entry.active && inactive_count > MAX_INVALIDATED_REFS_PER_TARGET {
            inactive_count -= 1;
            false
        } else {
            true
        }
    });
}
