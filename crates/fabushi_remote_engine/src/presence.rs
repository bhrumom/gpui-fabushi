//! Multiplayer cursor presence hub tracking active human and AI agent cursors
//! with automatic idle expiration (15s for AI agents, 60s for humans).

use crate::error::{EngineResult, RemoteEngineError};
use gpui_telegram_proto::AgentCursorPresenceDto;
use parking_lot::RwLock;
use std::collections::HashMap;

/// Default idle expiration window for AI agent cursors (15 seconds).
pub const AGENT_CURSOR_TTL_MS: i64 = 15_000;

/// Default idle expiration window for human user cursors (60 seconds).
pub const HUMAN_CURSOR_TTL_MS: i64 = 60_000;

/// Tracks active remote human and AI agent cursors over a shared desktop viewport.
#[derive(Debug)]
pub struct CursorPresenceHub {
    entries: RwLock<HashMap<String, AgentCursorPresenceDto>>,
    agent_ttl_ms: i64,
    human_ttl_ms: i64,
}

impl Default for CursorPresenceHub {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorPresenceHub {
    pub fn new() -> Self {
        Self::with_ttls(AGENT_CURSOR_TTL_MS, HUMAN_CURSOR_TTL_MS)
    }

    pub fn with_ttls(agent_ttl_ms: i64, human_ttl_ms: i64) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            agent_ttl_ms: agent_ttl_ms.max(1),
            human_ttl_ms: human_ttl_ms.max(1),
        }
    }

    pub fn agent_ttl_ms(&self) -> i64 {
        self.agent_ttl_ms
    }

    pub fn human_ttl_ms(&self) -> i64 {
        self.human_ttl_ms
    }

    /// Upserts a cursor presence entry using the current wall-clock timestamp (or `cursor.updated_at_ms`
    /// if already populated) and prunes expired cursors.
    pub fn update(
        &self,
        cursor: AgentCursorPresenceDto,
    ) -> EngineResult<AgentCursorPresenceDto> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.update_at(cursor, now_ms)
    }

    /// Deterministic timestamp variant of [`Self::update`] for testing TTL expiry without sleeping.
    pub fn update_at(
        &self,
        mut cursor: AgentCursorPresenceDto,
        now_ms: i64,
    ) -> EngineResult<AgentCursorPresenceDto> {
        let sid = cursor.session_id.trim().to_string();
        if sid.is_empty() {
            return Err(RemoteEngineError::InvalidArgument(
                "session_id must not be empty when updating cursor presence".to_string(),
            ));
        }
        cursor.session_id = sid.clone();
        if cursor.label.trim().is_empty() {
            cursor.label = if cursor.is_human {
                "Human".to_string()
            } else {
                "Agent".to_string()
            };
        }
        cursor.nx = if cursor.nx.is_finite() {
            cursor.nx.clamp(0.0, 1.0)
        } else {
            0.0
        };
        cursor.ny = if cursor.ny.is_finite() {
            cursor.ny.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if cursor.shape.trim().is_empty() {
            cursor.shape = "arrow".to_string();
        }
        if cursor.updated_at_ms <= 0 {
            cursor.updated_at_ms = now_ms;
        }

        let prune_ref = now_ms.max(cursor.updated_at_ms);
        let mut guard = self.entries.write();
        guard.insert(sid, cursor.clone());
        self.retain_active(&mut guard, prune_ref);
        Ok(cursor)
    }

    /// Explicitly removes a session's cursor from active presence.
    pub fn leave(&self, session_id: &str) -> bool {
        self.entries.write().remove(session_id.trim()).is_some()
    }

    /// Prunes expired cursors relative to `now_ms`, returning the count removed.
    pub fn prune_expired_at(&self, now_ms: i64) -> usize {
        let mut guard = self.entries.write();
        let before = guard.len();
        self.retain_active(&mut guard, now_ms);
        before.saturating_sub(guard.len())
    }

    /// Returns all currently active (non-expired) cursors sorted deterministically by `session_id`.
    pub fn snapshot_active(&self) -> Vec<AgentCursorPresenceDto> {
        self.snapshot_active_at(chrono::Utc::now().timestamp_millis())
    }

    /// Deterministic timestamp variant of [`Self::snapshot_active`].
    pub fn snapshot_active_at(&self, now_ms: i64) -> Vec<AgentCursorPresenceDto> {
        let mut guard = self.entries.write();
        self.retain_active(&mut guard, now_ms);
        let mut list: Vec<AgentCursorPresenceDto> = guard.values().cloned().collect();
        list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        list
    }

    /// Clears all tracked cursors.
    pub fn clear(&self) {
        self.entries.write().clear();
    }

    fn retain_active(&self, map: &mut HashMap<String, AgentCursorPresenceDto>, now_ms: i64) {
        let agent_ttl = self.agent_ttl_ms;
        let human_ttl = self.human_ttl_ms;
        map.retain(|_, entry| {
            let ttl = if entry.is_human { human_ttl } else { agent_ttl };
            now_ms.saturating_sub(entry.updated_at_ms) <= ttl
        });
    }
}
