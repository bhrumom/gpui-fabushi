//! Profile signal export helpers bridging Layer-1 [`FabushiMemoryService`] L1/L2 memory
//! directly into [`crate::feed::reco_profile::UserInterestProfile`].

use serde::{Deserialize, Serialize};

use crate::feed::reco_embed::extract_interest_topics;
use crate::feed::reco_profile::{UserContentSignal, UserContentSignalKind};
use crate::memory::service::{FabushiMemoryService, MemoryError};

const KV_FACT_PREFIX: &str = "memory:fact:";

/// Lightweight projection of a persisted L2 memory fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFactSummary {
    pub fact_id: String,
    pub scope: String,
    pub content: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct StoredFactRow {
    fact_id: String,
    scope: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
}

impl FabushiMemoryService {
    /// Lists up to `limit` stored L2 memory facts from [`crate::storage::FabushiStateDb`].
    pub fn list_recent_facts(&self, limit: usize) -> Result<Vec<MemoryFactSummary>, MemoryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let rows = self.state_db().kv_list_prefix(KV_FACT_PREFIX)?;
        let mut out = Vec::with_capacity(rows.len().min(limit));
        for (_, raw) in rows.into_iter().rev() {
            if out.len() >= limit {
                break;
            }
            if let Ok(parsed) = serde_json::from_str::<StoredFactRow>(&raw) {
                let content = parsed.content.trim();
                if content.is_empty() {
                    continue;
                }
                out.push(MemoryFactSummary {
                    fact_id: parsed.fact_id,
                    scope: parsed.scope,
                    content: content.to_string(),
                    tags: parsed.tags,
                });
            }
        }
        Ok(out)
    }

    /// Exports normalized [`UserContentSignal`]s from L1 (`USER.md`, `MEMORY.md`) and L2 facts
    /// so [`crate::feed::FabushiFeedService`] can enrich [`crate::feed::UserInterestProfile`].
    pub fn export_profile_signals(
        &self,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<UserContentSignal>, MemoryError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut signals = Vec::new();

        if let Ok(frozen) = self.capture_frozen_snapshot() {
            for (weight, raw_doc) in [(1.25f32, frozen.user_md), (0.95f32, frozen.memory_md)] {
                for line in raw_doc.lines() {
                    if signals.len() >= limit {
                        return Ok(signals);
                    }
                    let cleaned = line
                        .trim()
                        .trim_start_matches(|c| matches!(c, '-' | '*' | '#' | ' '))
                        .trim();
                    if cleaned.chars().count() < 6 {
                        continue;
                    }
                    let topics = extract_interest_topics(cleaned, &[], 5);
                    if topics.is_empty() {
                        continue;
                    }
                    signals.push(UserContentSignal {
                        kind: UserContentSignalKind::MemoryFact,
                        post_id: None,
                        author_id: None,
                        archetype: None,
                        text: cleaned.to_string(),
                        topics,
                        weight_override: Some(weight),
                        is_autonomous_post: false,
                        occurred_at_ms: now_ms,
                    });
                }
            }
        }

        let remaining = limit.saturating_sub(signals.len());
        if remaining > 0 {
            for fact in self.list_recent_facts(remaining)? {
                let topics = extract_interest_topics(&fact.content, &fact.tags, 6);
                if topics.is_empty() {
                    continue;
                }
                signals.push(UserContentSignal {
                    kind: UserContentSignalKind::MemoryFact,
                    post_id: None,
                    author_id: None,
                    archetype: None,
                    text: fact.content,
                    topics,
                    weight_override: Some(1.0),
                    is_autonomous_post: false,
                    occurred_at_ms: now_ms,
                });
            }
        }

        Ok(signals)
    }
}
