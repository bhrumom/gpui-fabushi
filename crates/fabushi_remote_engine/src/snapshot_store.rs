//! Session-scoped accessibility snapshot store with monotonic token minting,
//! per-(session, pid) LRU eviction, strict multi-session isolation, and frame drift validation.

use crate::error::{EngineResult, RemoteEngineError};
use parking_lot::RwLock;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum retained live snapshots per `(session_id, pid)` bucket.
pub const LRU_CAP_PER_PID: usize = 8;

/// Maximum distinct sessions tracked simultaneously before evicting the stalest session.
pub const MAX_TRACKED_SESSIONS: usize = 256;

/// Formats a monotonic snapshot sequence number as `s<8-digit-hex>` (e.g. `s00000001`).
pub fn format_snapshot_id(seq: u64) -> String {
    format!("s{seq:08x}")
}

/// Formats an element token as `s<hex8>:<idx>`.
pub fn format_element_token(snapshot_id: &str, index: usize) -> String {
    format!("{snapshot_id}:{index}")
}

/// Parses an element token `s<hex8>:<idx>` into `(snapshot_id, index)`.
pub fn parse_element_token(token: &str) -> EngineResult<(&str, usize)> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(
            "element_token must not be empty".to_string(),
        ));
    }
    let Some((snap_id, idx_str)) = trimmed.split_once(':') else {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "invalid element_token '{trimmed}': expected format 's<8-hex>:<index>'"
        )));
    };
    let hex_part = snap_id.strip_prefix('s').ok_or_else(|| {
        RemoteEngineError::InvalidArgument(format!(
            "invalid element_token '{trimmed}': snapshot_id must start with 's'"
        ))
    })?;
    if hex_part.len() < 8 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "invalid element_token '{trimmed}': snapshot_id must be 's' followed by >=8 hex digits"
        )));
    }
    let index: usize = idx_str.parse().map_err(|_| {
        RemoteEngineError::InvalidArgument(format!(
            "invalid element_token '{trimmed}': element index '{idx_str}' is not a valid integer"
        ))
    })?;
    Ok((snap_id, index))
}

/// Recursively strips any caller-supplied internal underscore-prefixed keys (`_*`) from a JSON value.
/// Returns the sanitized value and the list of stripped key paths.
pub fn strip_internal_underscore_args(value: &serde_json::Value) -> (serde_json::Value, Vec<String>) {
    let mut stripped = Vec::new();
    let sanitized = strip_underscore_recursive(value, "", &mut stripped);
    (sanitized, stripped)
}

/// Rejects any JSON object containing caller-supplied internal underscore-prefixed keys (`_*`).
pub fn reject_internal_underscore_args(value: &serde_json::Value) -> EngineResult<()> {
    let (_, stripped) = strip_internal_underscore_args(value);
    if !stripped.is_empty() {
        return Err(RemoteEngineError::InvalidArgument(format!(
            "caller-supplied internal underscore arguments are forbidden: {}",
            stripped.join(", ")
        )));
    }
    Ok(())
}

fn strip_underscore_recursive(
    value: &serde_json::Value,
    prefix: &str,
    stripped: &mut Vec<String>,
) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                if k.starts_with('_') {
                    stripped.push(path);
                    continue;
                }
                out.insert(k.clone(), strip_underscore_recursive(v, &path, stripped));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (idx, item) in items.iter().enumerate() {
                let path = format!("{prefix}[{idx}]");
                out.push(strip_underscore_recursive(item, &path, stripped));
            }
            serde_json::Value::Array(out)
        }
        other => other.clone(),
    }
}

/// Input element record supplied when registering a captured window snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SnapshotElementInput {
    pub element_id: String,
    pub ax_path: String,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub enabled: Option<bool>,
    pub selected: Option<bool>,
    pub focused: Option<bool>,
    pub bounds: Option<[i32; 4]>,
    pub actions: Vec<String>,
    pub custom_actions: Vec<String>,
}

/// Flat indexed element record stored inside a window snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotElementRecord {
    pub token: String,
    pub index: usize,
    pub element_id: String,
    pub ax_path: String,
    pub pid: u32,
    pub window_id: u64,
    pub role: String,
    pub name: Option<String>,
    pub value: Option<String>,
    pub enabled: Option<bool>,
    pub selected: Option<bool>,
    pub focused: Option<bool>,
    pub bounds: Option<[i32; 4]>,
    pub actions: Vec<String>,
    pub custom_actions: Vec<String>,
}

/// Complete session-scoped snapshot for one window capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredWindowSnapshot {
    pub snapshot_id: String,
    pub session_id: String,
    pub pid: u32,
    pub window_id: u64,
    pub frame_id: u64,
    pub scale_factor_x100: u32,
    pub bounds: [i32; 4],
    pub captured_at_ms: i64,
    pub elements: Vec<SnapshotElementRecord>,
}

/// Request payload for inserting a newly captured window snapshot into [`SnapshotStore`].
#[derive(Debug, Clone)]
pub struct SnapshotInsertRequest {
    pub session_id: String,
    pub pid: u32,
    pub window_id: u64,
    pub frame_id: Option<u64>,
    pub scale_factor_x100: u32,
    pub bounds: [i32; 4],
    pub elements: Vec<SnapshotElementInput>,
}

#[derive(Debug, Default)]
struct SnapshotStoreInner {
    /// Keyed by `(session_id, pid)` -> LRU queue of snapshots (oldest front, newest back).
    buckets: HashMap<(String, u32), VecDeque<StoredWindowSnapshot>>,
    /// Session last-touched timestamp (ms) for bounded session GC.
    session_touched_ms: HashMap<String, i64>,
}

impl SnapshotStoreInner {
    fn list_session_snapshot_ids(&self, session_id: &str) -> Vec<String> {
        let mut items: Vec<String> = self
            .buckets
            .iter()
            .filter(|((sid, _), _)| sid == session_id)
            .flat_map(|(_, queue)| queue.iter().map(|snap| snap.snapshot_id.clone()))
            .collect();
        // Monotonic snapshot_id descending (newest first).
        items.sort_by(|a, b| b.cmp(a));
        items
    }

    fn evict_stalest_session_if_needed(&mut self, incoming_session: &str) {
        if self.session_touched_ms.contains_key(incoming_session)
            || self.session_touched_ms.len() < MAX_TRACKED_SESSIONS
        {
            return;
        }
        if let Some((oldest_sid, _)) = self
            .session_touched_ms
            .iter()
            .min_by(|a, b| a.1.cmp(b.1).then_with(|| a.0.cmp(b.0)))
            .map(|(k, v)| (k.clone(), *v))
        {
            self.session_touched_ms.remove(&oldest_sid);
            self.buckets.retain(|(sid, _), _| sid != &oldest_sid);
        }
    }
}

/// Session-scoped LRU store for accessibility window snapshots and element tokens.
#[derive(Debug)]
pub struct SnapshotStore {
    service_instance_id: String,
    next_seq: AtomicU64,
    lru_cap_per_pid: usize,
    inner: RwLock<SnapshotStoreInner>,
}

impl Default for SnapshotStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotStore {
    pub fn new() -> Self {
        Self::with_lru_cap(LRU_CAP_PER_PID)
    }

    pub fn with_lru_cap(lru_cap_per_pid: usize) -> Self {
        Self {
            service_instance_id: format!("svc_{}", uuid::Uuid::new_v4().simple()),
            next_seq: AtomicU64::new(1),
            lru_cap_per_pid: lru_cap_per_pid.max(1),
            inner: RwLock::new(SnapshotStoreInner::default()),
        }
    }

    /// Returns the process-local instance ID minted on startup (restarts invalidate stale IDs).
    pub fn service_instance_id(&self) -> &str {
        &self.service_instance_id
    }

    /// Rejects stale pre-restart handles with canonical `wrong_service_instance` error.
    pub fn verify_service_instance(&self, presented_instance_id: &str) -> EngineResult<()> {
        if presented_instance_id.trim() != self.service_instance_id {
            return Err(RemoteEngineError::InvalidArgument(format!(
                "wrong_service_instance: expected `{}`, received `{}`",
                self.service_instance_id, presented_instance_id
            )));
        }
        Ok(())
    }

    pub fn lru_cap_per_pid(&self) -> usize {
        self.lru_cap_per_pid
    }

    /// Registers a newly captured window snapshot for `(session_id, pid, window_id)`.
    ///
    /// Multi-session isolation invariant (RFC #4722):
    /// - Retires ONLY the calling `session_id`'s prior snapshot for the same `(pid, window_id)`.
    /// - Never modifies or invalidates any other session's snapshots or tokens.
    /// - Enforces `lru_cap_per_pid` within the `(session_id, pid)` bucket.
    pub fn insert_snapshot(&self, req: SnapshotInsertRequest) -> EngineResult<StoredWindowSnapshot> {
        let session_id = req.session_id.trim();
        if session_id.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id must not be empty when storing a window snapshot".to_string(),
            ));
        }
        if req.window_id == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "window_id must be non-zero when storing a window snapshot".to_string(),
            ));
        }

        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let snapshot_id = format_snapshot_id(seq);
        let frame_id = req.frame_id.filter(|&id| id > 0).unwrap_or(seq);
        let captured_at_ms = chrono::Utc::now().timestamp_millis();

        let elements: Vec<SnapshotElementRecord> = req
            .elements
            .into_iter()
            .enumerate()
            .map(|(index, item)| SnapshotElementRecord {
                token: format_element_token(&snapshot_id, index),
                index,
                element_id: item.element_id,
                ax_path: item.ax_path,
                pid: req.pid,
                window_id: req.window_id,
                role: item.role,
                name: item.name,
                value: item.value,
                enabled: item.enabled,
                selected: item.selected,
                focused: item.focused,
                bounds: item.bounds,
                actions: item.actions,
                custom_actions: item.custom_actions,
            })
            .collect();

        let snapshot = StoredWindowSnapshot {
            snapshot_id,
            session_id: session_id.to_string(),
            pid: req.pid,
            window_id: req.window_id,
            frame_id,
            scale_factor_x100: req.scale_factor_x100.max(100),
            bounds: req.bounds,
            captured_at_ms,
            elements,
        };

        let mut guard = self.inner.write();
        guard.evict_stalest_session_if_needed(session_id);
        guard
            .session_touched_ms
            .insert(session_id.to_string(), captured_at_ms);

        let bucket = guard
            .buckets
            .entry((session_id.to_string(), req.pid))
            .or_default();

        // Retire ONLY this session's previous snapshot for the same window_id.
        bucket.retain(|existing| existing.window_id != req.window_id);

        // Enforce per-(session_id, pid) LRU capacity.
        while bucket.len() >= self.lru_cap_per_pid {
            bucket.pop_front();
        }
        bucket.push_back(snapshot.clone());

        Ok(snapshot)
    }

    /// Resolves `token` strictly within `session_id`'s own snapshot namespace.
    ///
    /// On match, promotes the matched snapshot to most-recently-used in its `(session_id, pid)` bucket.
    /// On stale/retired/unknown/cross-session token, returns `RemoteEngineError::StaleElementToken`
    /// listing ONLY `session_id`'s own active snapshot IDs.
    pub fn resolve_token(
        &self,
        session_id: &str,
        token: &str,
    ) -> EngineResult<SnapshotElementRecord> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id must not be empty when resolving element_token".to_string(),
            ));
        }
        let (snap_id, idx) = parse_element_token(token)?;
        let now_ms = chrono::Utc::now().timestamp_millis();

        let mut guard = self.inner.write();
        let mut found_bucket_key: Option<(String, u32)> = None;
        let mut found_pos: Option<usize> = None;

        for (key, queue) in &guard.buckets {
            if key.0 != sid {
                continue;
            }
            if let Some(pos) = queue.iter().position(|s| s.snapshot_id == snap_id) {
                found_bucket_key = Some(key.clone());
                found_pos = Some(pos);
                break;
            }
        }

        if let (Some(key), Some(pos)) = (found_bucket_key, found_pos) {
            let mut resolved: Option<SnapshotElementRecord> = None;
            if let Some(queue) = guard.buckets.get_mut(&key) {
                if let Some(snap) = queue.remove(pos) {
                    resolved = snap.elements.get(idx).cloned();
                    queue.push_back(snap);
                }
            }
            guard.session_touched_ms.insert(sid.to_string(), now_ms);
            if let Some(record) = resolved {
                return Ok(record);
            }
            let current_snapshots = guard.list_session_snapshot_ids(sid);
            return Err(RemoteEngineError::StaleElementToken {
                token: token.to_string(),
                current_snapshots,
                message: format!(
                    "element index {idx} does not exist in snapshot '{snap_id}' for session '{sid}'"
                ),
            });
        }

        let current_snapshots = guard.list_session_snapshot_ids(sid);
        Err(RemoteEngineError::StaleElementToken {
            token: token.to_string(),
            current_snapshots,
            message: format!(
                "snapshot '{snap_id}' is retired, evicted, or not owned by session '{sid}'; capture a fresh window_state"
            ),
        })
    }

    /// Returns the snapshot metadata containing `token` if owned by `session_id`.
    pub fn snapshot_for_token(
        &self,
        session_id: &str,
        token: &str,
    ) -> EngineResult<StoredWindowSnapshot> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id must not be empty".to_string(),
            ));
        }
        let (snap_id, _) = parse_element_token(token)?;
        let guard = self.inner.read();
        for ((bucket_sid, _), queue) in &guard.buckets {
            if bucket_sid != sid {
                continue;
            }
            if let Some(snap) = queue.iter().find(|s| s.snapshot_id == snap_id) {
                return Ok(snap.clone());
            }
        }
        let current_snapshots = guard.list_session_snapshot_ids(sid);
        Err(RemoteEngineError::StaleElementToken {
            token: token.to_string(),
            current_snapshots,
            message: format!(
                "snapshot '{snap_id}' is retired, evicted, or not owned by session '{sid}'"
            ),
        })
    }

    /// Validates that `session_id`'s latest captured snapshot for `window_id` still matches
    /// `expected_frame_id` before executing a pixel or window-targeted action.
    pub fn validate_frame(
        &self,
        session_id: &str,
        window_id: u64,
        expected_frame_id: u64,
    ) -> EngineResult<StoredWindowSnapshot> {
        let sid = session_id.trim();
        if sid.is_empty() || window_id == 0 || expected_frame_id == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id, window_id, and expected_frame_id must be non-empty/non-zero"
                    .to_string(),
            ));
        }

        let guard = self.inner.read();
        let mut latest_match: Option<&StoredWindowSnapshot> = None;
        for ((bucket_sid, _), queue) in &guard.buckets {
            if bucket_sid != sid {
                continue;
            }
            for snap in queue.iter().rev() {
                if snap.window_id == window_id {
                    match latest_match {
                        Some(prev) if prev.snapshot_id > snap.snapshot_id => {}
                        _ => latest_match = Some(snap),
                    }
                    break;
                }
            }
        }

        match latest_match {
            Some(snap) if snap.frame_id == expected_frame_id => Ok(snap.clone()),
            Some(snap) => Err(RemoteEngineError::FrameMismatch {
                expected: expected_frame_id,
                actual: Some(snap.frame_id),
                message: format!(
                    "window {window_id} drifted to frame {} since expected frame {expected_frame_id} in session '{sid}'",
                    snap.frame_id
                ),
            }),
            None => Err(RemoteEngineError::FrameMismatch {
                expected: expected_frame_id,
                actual: None,
                message: format!(
                    "no active snapshot found for window {window_id} in session '{sid}' to verify frame {expected_frame_id}"
                ),
            }),
        }
    }

    /// Lists all currently live snapshot IDs owned by `session_id` (newest first).
    pub fn list_session_snapshots(&self, session_id: &str) -> Vec<String> {
        self.inner.read().list_session_snapshot_ids(session_id.trim())
    }

    /// Returns the active snapshot for `(session_id, pid, window_id)`, if any.
    pub fn latest_snapshot_for_window(
        &self,
        session_id: &str,
        pid: u32,
        window_id: u64,
    ) -> Option<StoredWindowSnapshot> {
        let guard = self.inner.read();
        guard
            .buckets
            .get(&(session_id.trim().to_string(), pid))
            .and_then(|queue| queue.iter().rev().find(|s| s.window_id == window_id).cloned())
    }

    /// Looks up a snapshot by explicit `snapshot_id` owned by `session_id`.
    pub fn snapshot_by_id(
        &self,
        session_id: &str,
        snapshot_id: &str,
    ) -> Option<StoredWindowSnapshot> {
        let sid = session_id.trim();
        let target_id = snapshot_id.trim();
        if sid.is_empty() || target_id.is_empty() {
            return None;
        }
        let guard = self.inner.read();
        for ((bucket_sid, _), queue) in &guard.buckets {
            if bucket_sid != sid {
                continue;
            }
            if let Some(snap) = queue.iter().find(|s| s.snapshot_id == target_id) {
                return Some(snap.clone());
            }
        }
        None
    }

    /// Associates deterministic Set-of-Marks (`GroundingMark`) records with a stored snapshot so
    /// subsequent actions can target `som_id` directly without guessing coordinates.
    pub fn store_som_marks(
        &self,
        session_id: &str,
        snapshot_id: &str,
        marks: Vec<crate::grounding::GroundingMark>,
    ) {
        let sid = session_id.trim().to_string();
        let snap_id = snapshot_id.trim().to_string();
        if sid.is_empty() || snap_id.is_empty() {
            return;
        }
        let mut map = som_marks_registry().write();
        map.insert((sid, snap_id), marks);
        // Bound map size to prevent unbounded growth across long-lived daemons.
        if map.len() > MAX_TRACKED_SESSIONS * 2 {
            let active_keys: std::collections::HashSet<(String, String)> = {
                let guard = self.inner.read();
                guard
                    .buckets
                    .iter()
                    .flat_map(|((s, _), q)| q.iter().map(move |snap| (s.clone(), snap.snapshot_id.clone())))
                    .collect()
            };
            map.retain(|k, _| active_keys.contains(k));
        }
    }

    /// Resolves a 1-based `som_id` against the latest snapshot for `(session_id, pid, window_id)`
    /// (or against an explicit `snapshot_id` when supplied).
    pub fn resolve_som_mark(
        &self,
        session_id: &str,
        pid: u32,
        window_id: u64,
        som_id: u32,
    ) -> EngineResult<(StoredWindowSnapshot, crate::grounding::GroundingMark)> {
        if som_id == 0 {
            return Err(RemoteEngineError::InvalidArgument(
                "som_id must be >= 1 (1-based Set-of-Marks index)".to_string(),
            ));
        }
        let sid = session_id.trim();
        let snap = self
            .latest_snapshot_for_window(sid, pid, window_id)
            .ok_or_else(|| {
                RemoteEngineError::NotFound(format!(
                    "no active window snapshot for (pid={pid}, window_id={window_id}) in session '{sid}'; call get_window_state(capture_mode='som') first"
                ))
            })?;
        let map = som_marks_registry().read();
        let marks = map.get(&(sid.to_string(), snap.snapshot_id.clone())).ok_or_else(|| {
            RemoteEngineError::NotFound(format!(
                "snapshot '{}' has no Set-of-Marks grounding table; re-run get_window_state with capture_mode='som'",
                snap.snapshot_id
            ))
        })?;
        let mark = marks
            .iter()
            .find(|m| m.mark_id == som_id)
            .cloned()
            .ok_or_else(|| {
                RemoteEngineError::NotFound(format!(
                    "som_id #{som_id} not found in snapshot '{}' (available marks: 1..={})",
                    snap.snapshot_id,
                    marks.len()
                ))
            })?;
        Ok((snap, mark))
    }

    /// Clears all snapshots belonging to `session_id` (e.g. upon session disconnect).
    pub fn clear_session(&self, session_id: &str) -> usize {
        let sid = session_id.trim();
        let mut guard = self.inner.write();
        guard.session_touched_ms.remove(sid);
        let mut removed = 0usize;
        guard.buckets.retain(|(bucket_sid, _), queue| {
            if bucket_sid == sid {
                removed += queue.len();
                false
            } else {
                true
            }
        });
        drop(guard);
        som_marks_registry().write().retain(|(s, _), _| s != sid);
        removed
    }

    /// Clears all stored snapshots across every session (e.g. on global kill-switch).
    pub fn clear_all(&self) -> usize {
        let mut guard = self.inner.write();
        let removed: usize = guard.buckets.values().map(VecDeque::len).sum();
        guard.buckets.clear();
        guard.session_touched_ms.clear();
        drop(guard);
        som_marks_registry().write().clear();
        removed
    }

    /// Returns the number of live snapshots currently stored in `(session_id, pid)`.
    pub fn bucket_len(&self, session_id: &str, pid: u32) -> usize {
        self.inner
            .read()
            .buckets
            .get(&(session_id.trim().to_string(), pid))
            .map_or(0, VecDeque::len)
    }
}

fn som_marks_registry(
) -> &'static RwLock<HashMap<(String, String), Vec<crate::grounding::GroundingMark>>> {
    static MARKS: std::sync::OnceLock<
        RwLock<HashMap<(String, String), Vec<crate::grounding::GroundingMark>>>,
    > = std::sync::OnceLock::new();
    MARKS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Default maximum accessibility rows formatted in compact markdown view.
pub const DEFAULT_MARKDOWN_MAX_ELEMENTS: usize = 250;
/// Maximum static display-only observation rows retained per snapshot.
pub const MAX_OBSERVATION_ROWS: usize = 500;

/// Compact tree projection result containing markdown rows, separate read-only static
/// display `observations`, matched counts, and truncation status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedAxTree {
    pub tree_markdown: String,
    pub observations: Vec<String>,
    pub total_elements: usize,
    pub returned_elements: usize,
    pub truncated: bool,
}

fn is_static_observation_role(role: &str, actions: &[String]) -> bool {
    if !actions.is_empty() {
        return false;
    }
    let low = role.trim().to_ascii_lowercase();
    low.contains("statictext")
        || low.contains("static_text")
        || low.contains("label")
        || low == "text"
        || low.contains("heading")
}

fn parse_query_terms(query: Option<&str>) -> Vec<String> {
    query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| {
            q.split('|')
                .map(|part| part.trim().to_ascii_lowercase())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn node_matches_terms(node: &gpui_telegram_proto::AccessibilityNodeDto, terms: &[String]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let role = node.role.to_ascii_lowercase();
    let name = node.name.as_deref().unwrap_or("").to_ascii_lowercase();
    let value = node.value.as_deref().unwrap_or("").to_ascii_lowercase();
    terms
        .iter()
        .any(|t| role.contains(t) || name.contains(t) || value.contains(t))
}

fn format_ax_row(
    idx: usize,
    depth: usize,
    node: &gpui_telegram_proto::AccessibilityNodeDto,
) -> String {
    let indent = "  ".repeat(depth.min(8));
    let mut line = format!("{indent}[{idx}] {}", node.role);
    if let Some(name) = node.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        line.push_str(&format!(" \"{}\"", name.replace(['\n', '\r'], " ")));
    }
    if let Some(val) = node.value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let preview: String = val.replace(['\n', '\r'], " ").chars().take(80).collect();
        line.push_str(&format!(" val=\"{preview}\""));
    }
    if node.focused == Some(true) {
        line.push_str(" [focused]");
    }
    if node.selected == Some(true) {
        line.push_str(" [selected]");
    }
    if node.enabled == Some(false) {
        line.push_str(" [disabled]");
    }
    if !node.actions.is_empty() {
        line.push_str(&format!(" ({})", node.actions.join(",")));
    }
    line
}

/// Projects an accessibility tree into compact Markdown rows with ancestor-preserving
/// case-insensitive substring / `a|b` OR query filtering, while separating display-only
/// static text into `observations`.
pub fn project_ax_tree_markdown(
    root: &gpui_telegram_proto::AccessibilityNodeDto,
    query: Option<&str>,
    max_elements: usize,
) -> ProjectedAxTree {
    let terms = parse_query_terms(query);
    let cap = max_elements.clamp(1, 2000);
    let mut rows: Vec<(usize, usize, String)> = Vec::new();
    let mut observations: Vec<String> = Vec::new();
    let mut next_idx = 0usize;

    fn visit(
        node: &gpui_telegram_proto::AccessibilityNodeDto,
        depth: usize,
        terms: &[String],
        next_idx: &mut usize,
        rows: &mut Vec<(usize, usize, String)>,
        observations: &mut Vec<String>,
    ) -> bool {
        let my_idx = *next_idx;
        *next_idx += 1;

        let self_match = node_matches_terms(node, terms);
        if is_static_observation_role(&node.role, &node.actions)
            && self_match
            && observations.len() < MAX_OBSERVATION_ROWS
        {
            let text = node
                .value
                .as_deref()
                .or(node.name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(t) = text {
                observations.push(format!("{}: {}", node.role, t.replace(['\n', '\r'], " ")));
            }
        }

        let insert_pos = rows.len();
        let mut child_matched = false;
        for child in &node.children {
            if visit(child, depth + 1, terms, next_idx, rows, observations) {
                child_matched = true;
            }
        }
        if self_match || child_matched {
            rows.insert(insert_pos, (my_idx, depth, format_ax_row(my_idx, depth, node)));
            true
        } else {
            false
        }
    }

    let _ = visit(root, 0, &terms, &mut next_idx, &mut rows, &mut observations);
    let total_elements = next_idx;
    let truncated = rows.len() > cap;
    let returned_elements = rows.len().min(cap);
    let mut markdown = if !terms.is_empty() && rows.is_empty() {
        format!(
            "0 of {total_elements} elements match query \"{}\"",
            query.unwrap_or("").trim()
        )
    } else {
        rows.into_iter()
            .take(cap)
            .map(|(_, _, line)| line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    if truncated {
        markdown.push_str(&format!(
            "\n... Tree truncated at max_elements={cap} (total={total_elements}); narrow with query or max_depth"
        ));
    }

    ProjectedAxTree {
        tree_markdown: markdown,
        observations,
        total_elements,
        returned_elements,
        truncated,
    }
}

/// Computes a compact incremental `+` / `~` / `-` diff between a previous stored snapshot
/// and the current stored snapshot for `since: "latest" | "<snapshot_id>"`.
pub fn compute_ax_diff_markdown(
    prev: &StoredWindowSnapshot,
    curr: &StoredWindowSnapshot,
) -> String {
    let summarize = |e: &SnapshotElementRecord| -> String {
        let mut s = format!("[{}] {}", e.index, e.role);
        if let Some(name) = e.name.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            s.push_str(&format!(" \"{}\"", name.replace(['\n', '\r'], " ")));
        }
        if let Some(val) = e.value.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            let preview: String = val.replace(['\n', '\r'], " ").chars().take(64).collect();
            s.push_str(&format!(" val=\"{preview}\""));
        }
        if e.focused == Some(true) {
            s.push_str(" [focused]");
        }
        if e.selected == Some(true) {
            s.push_str(" [selected]");
        }
        s
    };

    let prev_by_key: HashMap<(&str, &str), &SnapshotElementRecord> = prev
        .elements
        .iter()
        .map(|e| ((e.ax_path.as_str(), e.role.as_str()), e))
        .collect();
    let curr_by_key: HashMap<(&str, &str), &SnapshotElementRecord> = curr
        .elements
        .iter()
        .map(|e| ((e.ax_path.as_str(), e.role.as_str()), e))
        .collect();

    let mut lines: Vec<String> = Vec::new();
    for e in &curr.elements {
        let key = (e.ax_path.as_str(), e.role.as_str());
        match prev_by_key.get(&key) {
            None => lines.push(format!("+ {}", summarize(e))),
            Some(old) => {
                if old.name != e.name
                    || old.value != e.value
                    || old.enabled != e.enabled
                    || old.selected != e.selected
                    || old.focused != e.focused
                    || old.bounds != e.bounds
                {
                    lines.push(format!("~ {}", summarize(e)));
                }
            }
        }
    }
    for old in &prev.elements {
        let key = (old.ax_path.as_str(), old.role.as_str());
        if !curr_by_key.contains_key(&key) {
            lines.push(format!("- {}", summarize(old)));
        }
    }

    if lines.is_empty() {
        let focused = curr
            .elements
            .iter()
            .find(|e| e.focused == Some(true))
            .map(|e| format!("; focused element is {}", summarize(e)))
            .unwrap_or_default();
        format!("no change since {}{}", prev.snapshot_id, focused)
    } else {
        format!(
            "diff since {} -> {} ({} changes):\n{}",
            prev.snapshot_id,
            curr.snapshot_id,
            lines.len(),
            lines.join("\n")
        )
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use gpui_telegram_proto::AccessibilityNodeDto;

    #[test]
    fn query_filter_preserves_ancestors_and_extracts_static_observations() {
        let tree = AccessibilityNodeDto {
            element_id: "root".into(),
            role: "AXWindow".into(),
            name: Some("WeChat".into()),
            value: None,
            bounds: Some([0, 0, 900, 700]),
            actions: vec!["focus".into()],
            children: vec![
                AccessibilityNodeDto {
                    element_id: "n1".into(),
                    role: "AXStaticText".into(),
                    name: Some("Online".into()),
                    value: Some("Connected to Muse".into()),
                    bounds: Some([10, 10, 120, 20]),
                    actions: Vec::new(),
                    children: Vec::new(),
                    element_token: Some("s00000001:1".into()),
                    ..Default::default()
                },
                AccessibilityNodeDto {
                    element_id: "n2".into(),
                    role: "AXGroup".into(),
                    name: Some("Toolbar".into()),
                    actions: Vec::new(),
                    children: vec![AccessibilityNodeDto {
                        element_id: "n3".into(),
                        role: "AXButton".into(),
                        name: Some("Send".into()),
                        actions: vec!["press".into()],
                        element_token: Some("s00000001:3".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            element_token: Some("s00000001:0".into()),
            ..Default::default()
        };

        let proj = project_ax_tree_markdown(&tree, Some("send|connected"), 50);
        assert!(proj.tree_markdown.contains("[0] AXWindow \"WeChat\""));
        assert!(proj.tree_markdown.contains("[2] AXGroup \"Toolbar\""));
        assert!(proj.tree_markdown.contains("[3] AXButton \"Send\""));
        assert_eq!(proj.observations, vec!["AXStaticText: Connected to Muse"]);
    }

    #[test]
    fn ax_diff_reports_added_changed_and_removed_rows() {
        let store = SnapshotStore::new();
        let s1 = store
            .insert_snapshot(SnapshotInsertRequest {
                session_id: "diff-s".into(),
                pid: 77,
                window_id: 88,
                frame_id: Some(1),
                scale_factor_x100: 200,
                bounds: [0, 0, 800, 600],
                elements: vec![
                    SnapshotElementInput {
                        element_id: "a".into(),
                        ax_path: "0/0".into(),
                        role: "AXTextField".into(),
                        name: Some("Message".into()),
                        value: Some("hi".into()),
                        ..Default::default()
                    },
                    SnapshotElementInput {
                        element_id: "b".into(),
                        ax_path: "0/1".into(),
                        role: "AXButton".into(),
                        name: Some("Cancel".into()),
                        ..Default::default()
                    },
                ],
            })
            .expect("insert s1");
        let s2 = store
            .insert_snapshot(SnapshotInsertRequest {
                session_id: "diff-s".into(),
                pid: 77,
                window_id: 88,
                frame_id: Some(2),
                scale_factor_x100: 200,
                bounds: [0, 0, 800, 600],
                elements: vec![
                    SnapshotElementInput {
                        element_id: "a".into(),
                        ax_path: "0/0".into(),
                        role: "AXTextField".into(),
                        name: Some("Message".into()),
                        value: Some("hello world".into()),
                        ..Default::default()
                    },
                    SnapshotElementInput {
                        element_id: "c".into(),
                        ax_path: "0/2".into(),
                        role: "AXButton".into(),
                        name: Some("Send".into()),
                        ..Default::default()
                    },
                ],
            })
            .expect("insert s2");
        let diff = compute_ax_diff_markdown(&s1, &s2);
        assert!(diff.contains("~ [0] AXTextField \"Message\" val=\"hello world\""));
        assert!(diff.contains("+ [1] AXButton \"Send\""));
        assert!(diff.contains("- [1] AXButton \"Cancel\""));
    }
}
