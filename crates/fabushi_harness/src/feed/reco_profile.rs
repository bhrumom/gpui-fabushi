//! Multi-horizon Douyin/TikTok-style User Interest Profile (`UserInterestProfile`).
//!
//! Tracks:
//! - Three 128-dim L2-normalized embedding horizons: short-term (12h half-life),
//!   long-term (21d half-life), and negative repulsion (14d half-life).
//! - Exponentially decayed topic affinities with multi-source provenance bitflags.
//! - Per-author and per-archetype affinities (with cold-start prior suppressing `operational_log`).
//! - Adaptive autonomous publishing threshold rising automatically on user dismissals/deletes.
//! - Prompt-ready & UI-ready [`UserRecommendationBrief`] synthesis.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::feed::reco_embed::{
    RECO_EMBED_DIM, blend_signed_ema_128, embed_text_128, exp_decay_factor,
    extract_interest_topics, is_nonzero_vec_128, normalize_topic_key,
};
pub use crate::feed::reco_signals::{
    ArchetypeAffinity, AuthorAffinity, SIGNAL_SRC_BOOKMARK, SIGNAL_SRC_BROWSER, SIGNAL_SRC_CHAT,
    SIGNAL_SRC_COMMENT, SIGNAL_SRC_COMMUNITY, SIGNAL_SRC_LIKE, SIGNAL_SRC_MEMORY,
    SIGNAL_SRC_MINIAPP, SIGNAL_SRC_NEGATIVE, SIGNAL_SRC_SHARE, SIGNAL_SRC_SKILL,
    SIGNAL_SRC_USER_POST, SIGNAL_SRC_WORKFLOW, TopicAffinity, UserContentSignal,
    UserContentSignalKind, UserRecommendationBrief,
};
use crate::feed::reco_signals::signal_weights;

pub const SHORT_TERM_HALF_LIFE_MS: i64 = 12 * 60 * 60 * 1_000;
pub const LONG_TERM_HALF_LIFE_MS: i64 = 21 * 24 * 60 * 60 * 1_000;
pub const NEGATIVE_HALF_LIFE_MS: i64 = 14 * 24 * 60 * 60 * 1_000;
pub const AUTHOR_HALF_LIFE_MS: i64 = 14 * 24 * 60 * 60 * 1_000;

const MAX_TRACKED_TOPICS: usize = 128;
const MAX_TRACKED_AUTHORS: usize = 64;
const MAX_MUTED_ITEMS: usize = 48;

const DEVOPS_DEBUG_TOPICS: &[&str] = &[
    "devops",
    "sre",
    "运维",
    "监控告警",
    "日志排查",
    "debugging",
    "故障排查",
    "系统运维",
];

/// Persistent multi-horizon per-user interest and negative preference model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserInterestProfile {
    pub short_term_vec: Vec<f32>,
    pub long_term_vec: Vec<f32>,
    pub negative_vec: Vec<f32>,
    pub topics: BTreeMap<String, TopicAffinity>,
    pub authors: BTreeMap<String, AuthorAffinity>,
    pub archetypes: BTreeMap<String, ArchetypeAffinity>,
    pub muted_topics: Vec<String>,
    pub muted_authors: Vec<String>,
    pub autonomous_dismiss_count_7d: u32,
    pub autonomous_positive_count_7d: u32,
    pub total_impressions: u64,
    pub total_engagements: u64,
    pub updated_at_ms: i64,
}

impl Default for UserInterestProfile {
    fn default() -> Self {
        Self::new(0)
    }
}

impl UserInterestProfile {
    pub fn new(now_ms: i64) -> Self {
        Self {
            short_term_vec: vec![0.0; RECO_EMBED_DIM],
            long_term_vec: vec![0.0; RECO_EMBED_DIM],
            negative_vec: vec![0.0; RECO_EMBED_DIM],
            topics: BTreeMap::new(),
            authors: BTreeMap::new(),
            archetypes: default_archetype_priors(now_ms),
            muted_topics: Vec::new(),
            muted_authors: Vec::new(),
            autonomous_dismiss_count_7d: 0,
            autonomous_positive_count_7d: 0,
            total_impressions: 0,
            total_engagements: 0,
            updated_at_ms: now_ms,
        }
    }

    pub fn short_term_array(&self) -> [f32; RECO_EMBED_DIM] {
        slice_to_array_128(&self.short_term_vec)
    }

    pub fn long_term_array(&self) -> [f32; RECO_EMBED_DIM] {
        slice_to_array_128(&self.long_term_vec)
    }

    pub fn negative_array(&self) -> [f32; RECO_EMBED_DIM] {
        slice_to_array_128(&self.negative_vec)
    }

    /// Online real-time ingestion of any positive, negative, passive, or multi-source signal.
    pub fn apply_content_signal(&mut self, sig: &UserContentSignal, now_ms: i64) {
        let ts = if sig.occurred_at_ms > 0 {
            sig.occurred_at_ms
        } else {
            now_ms
        };
        if self.archetypes.is_empty() {
            self.archetypes = default_archetype_priors(ts);
        }

        match sig.kind {
            UserContentSignalKind::MuteTopic => {
                for raw in &sig.topics {
                    if let Some(norm) = normalize_topic_key(raw) {
                        push_unique_bounded(&mut self.muted_topics, norm, MAX_MUTED_ITEMS);
                    }
                }
            }
            UserContentSignalKind::MuteAuthor => {
                if let Some(author) = sig.author_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    push_unique_bounded(&mut self.muted_authors, author.to_string(), MAX_MUTED_ITEMS);
                }
            }
            _ => {}
        }

        let (delta, short_ema, long_ema, neg_ema, is_impression) = signal_weights(sig);
        if is_impression {
            self.total_impressions = self.total_impressions.saturating_add(1);
        } else if delta.abs() > 0.01 {
            self.total_engagements = self.total_engagements.saturating_add(1);
        }

        if self.updated_at_ms > 0 && ts.saturating_sub(self.updated_at_ms) > 7 * 24 * 60 * 60 * 1_000 {
            self.autonomous_dismiss_count_7d /= 2;
            self.autonomous_positive_count_7d /= 2;
        }
        if sig.is_autonomous_post || sig.kind == UserContentSignalKind::DeleteAutonomous {
            match sig.kind {
                UserContentSignalKind::DeleteAutonomous
                | UserContentSignalKind::NotInterested
                | UserContentSignalKind::Hide
                | UserContentSignalKind::Dismiss => {
                    self.autonomous_dismiss_count_7d =
                        self.autonomous_dismiss_count_7d.saturating_add(1);
                }
                UserContentSignalKind::Like
                | UserContentSignalKind::Bookmark
                | UserContentSignalKind::Comment
                | UserContentSignalKind::Repost
                | UserContentSignalKind::Share
                | UserContentSignalKind::ShowMore
                | UserContentSignalKind::Discuss
                | UserContentSignalKind::Act => {
                    self.autonomous_positive_count_7d =
                        self.autonomous_positive_count_7d.saturating_add(1);
                }
                _ => {}
            }
        }

        let embed_input = build_signal_embed_text(sig);
        if !embed_input.is_empty() {
            let item_vec = embed_text_128(&embed_input);
            if is_nonzero_vec_128(&item_vec) {
                if short_ema.abs() > 1e-4 {
                    let cur = self.short_term_array();
                    self.short_term_vec = blend_signed_ema_128(&cur, &item_vec, short_ema).to_vec();
                }
                if long_ema.abs() > 1e-4 {
                    let cur = self.long_term_array();
                    self.long_term_vec = blend_signed_ema_128(&cur, &item_vec, long_ema).to_vec();
                }
                if neg_ema > 1e-4 {
                    let cur = self.negative_array();
                    self.negative_vec = blend_signed_ema_128(&cur, &item_vec, neg_ema).to_vec();
                }
            }
        }

        let extracted_topics = extract_interest_topics(&sig.text, &sig.topics, 8);
        let src_bit = sig.kind.source_bit();
        for topic in extracted_topics {
            let entry = self.topics.entry(topic).or_default();
            let elapsed = ts.saturating_sub(entry.last_event_ms).max(0);
            if entry.last_event_ms > 0 && elapsed > 0 {
                entry.short_pos *= exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS);
                entry.long_pos *= exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
                entry.neg_weight *= exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
            }
            if is_impression {
                entry.impressions = entry.impressions.saturating_add(1);
            } else if delta > 0.0 {
                entry.short_pos = (entry.short_pos + delta).min(20.0);
                entry.long_pos = (entry.long_pos + delta * 0.65).min(40.0);
                entry.pos_events = entry.pos_events.saturating_add(1);
            } else if delta < 0.0 {
                let mag = delta.abs();
                if matches!(sig.kind, UserContentSignalKind::Unlike | UserContentSignalKind::Unbookmark) {
                    entry.short_pos = (entry.short_pos - mag * 0.7).max(0.0);
                    entry.long_pos = (entry.long_pos - mag * 0.4).max(0.0);
                } else {
                    entry.neg_weight = (entry.neg_weight + mag).min(25.0);
                    entry.neg_events = entry.neg_events.saturating_add(1);
                }
            }
            entry.source_mask |= src_bit;
            entry.last_event_ms = ts.max(entry.last_event_ms);
        }

        if let Some(author) = sig.author_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let entry = self.authors.entry(author.to_string()).or_default();
            let elapsed = ts.saturating_sub(entry.last_event_ms).max(0);
            if entry.last_event_ms > 0 && elapsed > 0 {
                entry.score *= exp_decay_factor(elapsed, AUTHOR_HALF_LIFE_MS);
            }
            if is_impression {
                entry.impressions = entry.impressions.saturating_add(1);
            } else {
                entry.score = (entry.score + delta).clamp(-20.0, 30.0);
                if delta < 0.0
                    && !matches!(sig.kind, UserContentSignalKind::Unlike | UserContentSignalKind::Unbookmark)
                {
                    entry.neg_events = entry.neg_events.saturating_add(1);
                }
            }
            entry.last_event_ms = ts.max(entry.last_event_ms);
        }

        if let Some(arch) = sig.archetype.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let key = arch.to_ascii_lowercase();
            let entry = self.archetypes.entry(key).or_default();
            if !is_impression && delta.abs() > 0.01 {
                entry.score = (entry.score + delta * 0.12).clamp(-1.0, 1.0);
                if delta > 0.0 {
                    entry.pos_events = entry.pos_events.saturating_add(1);
                } else {
                    entry.neg_events = entry.neg_events.saturating_add(1);
                }
                entry.last_event_ms = ts.max(entry.last_event_ms);
            }
        }

        self.updated_at_ms = ts.max(self.updated_at_ms);
        self.prune_bounded(ts);
    }

    /// Returns `0.0..=1.0` indicating how well-populated this user profile is.
    pub fn profile_warmth(&self, now_ms: i64) -> f32 {
        let mut active_mass = 0.0f32;
        for aff in self.topics.values() {
            let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
            let pos = aff.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS)
                + aff.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
            let neg = aff.neg_weight * exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
            active_mass += pos + neg;
        }
        let vec_bonus = if is_nonzero_vec_128(&self.short_term_array())
            || is_nonzero_vec_128(&self.long_term_array())
        {
            0.12
        } else {
            0.0
        };
        let eng_component = ((self.total_engagements as f32) / 10.0).min(0.40);
        let mass_component = (active_mass / 10.0).min(0.55);
        (vec_bonus + eng_component + mass_component).clamp(0.0, 1.0)
    }

    /// Decayed net affinity score for `topic` in `[-1.0, 1.0]`.
    pub fn effective_topic_score(&self, topic: &str, now_ms: i64) -> f32 {
        let Some(key) = normalize_topic_key(topic) else {
            return 0.0;
        };
        if self.is_topic_muted(&key) {
            return -1.0;
        }
        let Some(aff) = self.topics.get(&key) else {
            return 0.0;
        };
        let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
        let s_pos = aff.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS);
        let l_pos = aff.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
        let neg = aff.neg_weight * exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
        let raw = (0.55 * s_pos + 0.45 * l_pos) - 1.35 * neg;
        (raw / 3.5).tanh().clamp(-1.0, 1.0)
    }

    /// Decayed positive-only topic strength in `[0.0, 1.0]`.
    pub fn effective_topic_pos_score(&self, topic: &str, now_ms: i64) -> f32 {
        let Some(key) = normalize_topic_key(topic) else {
            return 0.0;
        };
        let Some(aff) = self.topics.get(&key) else {
            return 0.0;
        };
        let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
        let s_pos = aff.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS);
        let l_pos = aff.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
        ((0.55 * s_pos + 0.45 * l_pos) / 3.0).tanh().clamp(0.0, 1.0)
    }

    /// Decayed negative-only topic repulsion in `[0.0, 1.0]`.
    pub fn effective_topic_neg_score(&self, topic: &str, now_ms: i64) -> f32 {
        let Some(key) = normalize_topic_key(topic) else {
            return 0.0;
        };
        if self.is_topic_muted(&key) {
            return 1.0;
        }
        let Some(aff) = self.topics.get(&key) else {
            return 0.0;
        };
        let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
        let neg = aff.neg_weight * exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
        (neg / 2.5).tanh().clamp(0.0, 1.0)
    }

    /// Decayed author affinity in `[-1.0, 1.0]`.
    pub fn effective_author_score(&self, author_id: &str, now_ms: i64) -> f32 {
        let trimmed = author_id.trim();
        if trimmed.is_empty() {
            return 0.0;
        }
        if self.is_author_muted(trimmed) {
            return -1.0;
        }
        let Some(aff) = self.authors.get(trimmed) else {
            return 0.0;
        };
        let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
        let decayed = aff.score * exp_decay_factor(elapsed, AUTHOR_HALF_LIFE_MS);
        (decayed / 5.0).tanh().clamp(-1.0, 1.0)
    }

    /// Archetype preference score in `[-1.0, 1.0]`.
    pub fn effective_archetype_score(&self, archetype: &str, _now_ms: i64) -> f32 {
        let key = archetype.trim().to_ascii_lowercase();
        self.archetypes
            .get(&key)
            .map(|a| a.score.clamp(-1.0, 1.0))
            .unwrap_or_else(|| default_archetype_prior(&key))
    }

    /// Adaptive autonomous publishing threshold (`0.56..=0.84`).
    pub fn adaptive_publish_threshold(&self, now_ms: i64) -> f32 {
        let warmth = self.profile_warmth(now_ms);
        let base = if warmth >= 0.30 {
            0.62
        } else {
            0.68 - 0.06 * (warmth / 0.30)
        };
        let dismiss_lift = (self.autonomous_dismiss_count_7d as f32) * 0.055;
        let positive_relief = (self.autonomous_positive_count_7d as f32) * 0.015;
        (base + dismiss_lift - positive_relief).clamp(0.56, 0.84)
    }

    pub fn is_topic_muted(&self, topic: &str) -> bool {
        let low = topic.trim().trim_start_matches('#').to_ascii_lowercase();
        !low.is_empty() && self.muted_topics.iter().any(|m| m.eq_ignore_ascii_case(&low))
    }

    pub fn is_author_muted(&self, author_id: &str) -> bool {
        let trimmed = author_id.trim();
        !trimmed.is_empty() && self.muted_authors.iter().any(|m| m == trimmed)
    }

    /// Returns `(max_devops_affinity, has_zero_negatives)` for explicit devops/debugging override checks.
    pub fn explicit_devops_debug_affinity(&self, now_ms: i64) -> (f32, bool) {
        let mut max_pos = 0.0f32;
        let mut zero_neg = true;
        for &k in DEVOPS_DEBUG_TOPICS {
            if let Some(aff) = self.topics.get(k) {
                if aff.neg_events > 0 || aff.neg_weight > 0.1 {
                    zero_neg = false;
                }
                let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
                let s = aff.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS);
                let l = aff.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
                let norm = ((0.55 * s + 0.45 * l) / 3.0).tanh();
                if norm > max_pos {
                    max_pos = norm;
                }
            }
        }
        (max_pos, zero_neg)
    }

    /// Builds a structured, prompt-ready & UI-ready summary of current user interests and avoidances.
    pub fn build_recommendation_brief(&self, now_ms: i64) -> UserRecommendationBrief {
        let mut short_list = Vec::new();
        let mut long_list = Vec::new();
        let mut avoid_list = Vec::new();

        for (topic, aff) in &self.topics {
            let elapsed = now_ms.saturating_sub(aff.last_event_ms).max(0);
            let s_pos = aff.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS);
            let l_pos = aff.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS);
            let neg = aff.neg_weight * exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
            if neg > 0.25 && neg >= (s_pos + l_pos) * 0.5 {
                avoid_list.push((topic.clone(), (neg / 2.5).tanh()));
                continue;
            }
            if s_pos > 0.15 {
                short_list.push((topic.clone(), (s_pos / 3.0).tanh()));
            }
            if l_pos > 0.15 {
                long_list.push((topic.clone(), (l_pos / 4.0).tanh()));
            }
        }

        short_list.sort_by(|a, b| b.1.total_cmp(&a.1));
        long_list.sort_by(|a, b| b.1.total_cmp(&a.1));
        avoid_list.sort_by(|a, b| b.1.total_cmp(&a.1));
        short_list.truncate(8);
        long_list.truncate(10);
        avoid_list.truncate(8);

        let mut preferred_archetypes: Vec<(String, f32)> = self
            .archetypes
            .iter()
            .filter(|(_, v)| v.score > 0.05)
            .map(|(k, v)| (k.clone(), v.score))
            .collect();
        preferred_archetypes.sort_by(|a, b| b.1.total_cmp(&a.1));
        preferred_archetypes.truncate(5);

        let profile_warmth = self.profile_warmth(now_ms);
        let adaptive_threshold = self.adaptive_publish_threshold(now_ms);
        let recent_feedback_tone = if self.autonomous_dismiss_count_7d >= 3 {
            "strict_high_bar (user recently dismissed/deleted multiple autonomous posts)".to_string()
        } else if self.autonomous_dismiss_count_7d > self.autonomous_positive_count_7d {
            "cautious (recent negative feedback outweighs positive)".to_string()
        } else if self.autonomous_positive_count_7d >= 2 {
            "receptive (user actively engaged with valuable insights)".to_string()
        } else {
            "neutral (cold-start or quiet — publish only high-value content)".to_string()
        };

        let mut summary_parts = Vec::new();
        if !short_list.is_empty() {
            let names: Vec<&str> = short_list.iter().take(6).map(|(k, _)| k.as_str()).collect();
            summary_parts.push(format!("Short-term focus (12h): {}", names.join(", ")));
        }
        if !long_list.is_empty() {
            let names: Vec<&str> = long_list.iter().take(8).map(|(k, _)| k.as_str()).collect();
            summary_parts.push(format!("Long-term interests: {}", names.join(", ")));
        }
        if !avoid_list.is_empty() || !self.muted_topics.is_empty() {
            let mut avoid_names: Vec<&str> =
                avoid_list.iter().take(6).map(|(k, _)| k.as_str()).collect();
            for m in self.muted_topics.iter().take(4) {
                if !avoid_names.contains(&m.as_str()) {
                    avoid_names.push(m.as_str());
                }
            }
            summary_parts.push(format!("Strongly avoid / muted: {}", avoid_names.join(", ")));
        }
        summary_parts.push(format!("Feedback bar: {recent_feedback_tone}"));

        UserRecommendationBrief {
            short_term_focuses: short_list,
            long_term_interests: long_list,
            avoid_topics: avoid_list,
            muted_topics: self.muted_topics.clone(),
            muted_authors: self.muted_authors.clone(),
            preferred_archetypes,
            recent_feedback_tone,
            profile_warmth,
            adaptive_threshold,
            prompt_summary: summary_parts.join(" | "),
        }
    }

    fn prune_bounded(&mut self, now_ms: i64) {
        if self.topics.len() > MAX_TRACKED_TOPICS {
            let mut scored: Vec<(String, f32)> = self
                .topics
                .iter()
                .map(|(k, v)| {
                    let elapsed = now_ms.saturating_sub(v.last_event_ms).max(0);
                    let mag = v.short_pos * exp_decay_factor(elapsed, SHORT_TERM_HALF_LIFE_MS)
                        + v.long_pos * exp_decay_factor(elapsed, LONG_TERM_HALF_LIFE_MS)
                        + v.neg_weight * exp_decay_factor(elapsed, NEGATIVE_HALF_LIFE_MS);
                    (k.clone(), mag)
                })
                .collect();
            scored.sort_by(|a, b| a.1.total_cmp(&b.1));
            let drop_n = self.topics.len() - MAX_TRACKED_TOPICS;
            for (k, _) in scored.into_iter().take(drop_n) {
                self.topics.remove(&k);
            }
        }
        if self.authors.len() > MAX_TRACKED_AUTHORS {
            let mut scored: Vec<(String, i64)> = self
                .authors
                .iter()
                .map(|(k, v)| (k.clone(), v.last_event_ms))
                .collect();
            scored.sort_by_key(|(_, ts)| *ts);
            let drop_n = self.authors.len() - MAX_TRACKED_AUTHORS;
            for (k, _) in scored.into_iter().take(drop_n) {
                self.authors.remove(&k);
            }
        }
    }
}

fn default_archetype_priors(now_ms: i64) -> BTreeMap<String, ArchetypeAffinity> {
    let pairs = [
        ("operational_log", -0.95f32),
        ("actionable_opportunity", 0.40),
        ("domain_insight", 0.35),
        ("trend_digest", 0.25),
        ("creative_inspiration", 0.25),
        ("workflow_outcome", 0.15),
        ("engineering_deep_dive", 0.05),
    ];
    let mut map = BTreeMap::new();
    for (k, score) in pairs {
        map.insert(
            k.to_string(),
            ArchetypeAffinity {
                score,
                pos_events: 0,
                neg_events: 0,
                last_event_ms: now_ms,
            },
        );
    }
    map
}

fn default_archetype_prior(key: &str) -> f32 {
    match key {
        "operational_log" => -0.95,
        "actionable_opportunity" => 0.40,
        "domain_insight" => 0.35,
        "trend_digest" => 0.25,
        "creative_inspiration" => 0.25,
        "workflow_outcome" => 0.15,
        "engineering_deep_dive" => 0.05,
        _ => 0.10,
    }
}

fn build_signal_embed_text(sig: &UserContentSignal) -> String {
    let mut out = String::new();
    if !sig.topics.is_empty() {
        out.push_str(&sig.topics.join(" "));
    }
    let trimmed = sig.text.trim();
    if !trimmed.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        let snippet: String = trimmed.chars().take(480).collect();
        out.push_str(&snippet);
    }
    out
}

fn push_unique_bounded(list: &mut Vec<String>, item: String, cap: usize) {
    if list.iter().any(|x| x.eq_ignore_ascii_case(&item)) {
        return;
    }
    list.push(item);
    if list.len() > cap {
        let drop_n = list.len() - cap;
        list.drain(0..drop_n);
    }
}

fn slice_to_array_128(slice: &[f32]) -> [f32; RECO_EMBED_DIM] {
    let mut arr = [0.0f32; RECO_EMBED_DIM];
    for (dst, &src) in arr.iter_mut().zip(slice.iter()) {
        *dst = if src.is_finite() { src } else { 0.0 };
    }
    arr
}
