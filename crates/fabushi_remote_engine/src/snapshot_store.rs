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
            next_seq: AtomicU64::new(1),
            lru_cap_per_pid: lru_cap_per_pid.max(1),
            inner: RwLock::new(SnapshotStoreInner::default()),
        }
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
        removed
    }

    /// Clears all stored snapshots across every session (e.g. on global kill-switch).
    pub fn clear_all(&self) -> usize {
        let mut guard = self.inner.write();
        let removed: usize = guard.buckets.values().map(VecDeque::len).sum();
        guard.buckets.clear();
        guard.session_touched_ms.clear();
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
