//! Pure-Rust 6-bin burst-velocity trending engine for `app.bsky.unspecced.{getTrends,getTrendingTopics}`.

use std::collections::{HashMap, HashSet};

use chrono::{TimeZone, Utc};

use atproto_core::syntax::{Datetime, Did};

/// Sliding 24-hour trending window in milliseconds.
pub const WINDOW_24H_MS: i64 = 86_400_000;

/// Number of 4-hour velocity bins spanning the 24-hour window.
pub const BIN_COUNT: usize = 6;

/// Span of each velocity bin in milliseconds (`4 hours`).
pub const BIN_SPAN_MS: i64 = WINDOW_24H_MS / (BIN_COUNT as i64);

/// Input post sample fed into [`TrendingEngine::compute`].
#[derive(Clone, Debug)]
pub struct TrendingPostSample {
    pub author_did: Did,
    pub tags: Vec<String>,
    pub engagement: u64,
    pub created_at_ms: i64,
}

/// Ranked trend output from the 6-bin burst-velocity engine.
#[derive(Clone, Debug, PartialEq)]
pub struct ComputedTrend {
    pub topic: String,
    pub display_name: String,
    pub post_count: u64,
    pub started_at: Datetime,
    pub velocity: f64,
    pub is_hot: bool,
    pub actors: Vec<Did>,
}

/// Stateless 6-bin burst-velocity trending calculator.
pub struct TrendingEngine;

impl TrendingEngine {
    /// Computes ranked trends over the trailing 24 hours ending at `now_ms`.
    pub fn compute(
        samples: &[TrendingPostSample],
        now_ms: i64,
        limit: usize,
    ) -> Vec<ComputedTrend> {
        let cutoff = now_ms.saturating_sub(WINDOW_24H_MS);
        let mut buckets: HashMap<String, TrendAccumulator> = HashMap::new();

        for sample in samples {
            if sample.created_at_ms < cutoff || sample.created_at_ms > now_ms + 60_000 {
                continue;
            }
            let age_ms = (now_ms - sample.created_at_ms).max(0);
            let age_bin = (age_ms / BIN_SPAN_MS).clamp(0, (BIN_COUNT as i64) - 1) as usize;
            // bins[5] = newest 0..4h, bins[0] = oldest 20..24h
            let bin_idx = (BIN_COUNT - 1).saturating_sub(age_bin);

            let mut seen_tags_in_post: HashSet<String> = HashSet::new();
            for raw_tag in &sample.tags {
                let norm = raw_tag.trim().trim_start_matches('#').to_ascii_lowercase();
                if norm.len() < 2 || !seen_tags_in_post.insert(norm.clone()) {
                    continue;
                }
                let display = raw_tag.trim().trim_start_matches('#').to_owned();
                let acc = buckets
                    .entry(norm.clone())
                    .or_insert_with(|| TrendAccumulator::new(norm, display, sample.created_at_ms));
                acc.bins[bin_idx] += 1;
                acc.posts_24h += 1;
                acc.total_engagement = acc.total_engagement.saturating_add(sample.engagement);
                acc.earliest_ms = acc.earliest_ms.min(sample.created_at_ms);
                if acc.unique_authors.insert(sample.author_did.clone()) && acc.ordered_actors.len() < 5
                {
                    acc.ordered_actors.push(sample.author_did.clone());
                }
            }
        }

        let mut ranked: Vec<ComputedTrend> = buckets
            .into_values()
            .map(|acc| acc.finalize())
            .collect();

        ranked.sort_by(|a, b| {
            b.velocity
                .total_cmp(&a.velocity)
                .then_with(|| b.post_count.cmp(&a.post_count))
                .then_with(|| a.topic.cmp(&b.topic))
        });
        ranked.truncate(limit);
        ranked
    }
}

struct TrendAccumulator {
    topic: String,
    display_name: String,
    bins: [u64; BIN_COUNT],
    posts_24h: u64,
    total_engagement: u64,
    earliest_ms: i64,
    unique_authors: HashSet<Did>,
    ordered_actors: Vec<Did>,
}

impl TrendAccumulator {
    fn new(topic: String, display_name: String, created_at_ms: i64) -> Self {
        Self {
            topic,
            display_name,
            bins: [0; BIN_COUNT],
            posts_24h: 0,
            total_engagement: 0,
            earliest_ms: created_at_ms,
            unique_authors: HashSet::new(),
            ordered_actors: Vec::new(),
        }
    }

    fn finalize(self) -> ComputedTrend {
        let older_sum = (self.bins[0] + self.bins[1] + self.bins[2] + self.bins[3]) as f64;
        let burst = 3.0 * (self.bins[5] as f64) + 1.5 * (self.bins[4] as f64) + 0.5 * older_sum;
        let author_factor = 1.0 + (1.0 + self.unique_authors.len() as f64).ln();
        let eng_factor = 1.0 + (1.0 + self.total_engagement as f64).ln() / 5.0;
        let velocity = (burst * author_factor * eng_factor * 100.0).round() / 100.0;
        let dt = Utc
            .timestamp_millis_opt(self.earliest_ms)
            .single()
            .unwrap_or_else(Utc::now);
        ComputedTrend {
            topic: self.topic,
            display_name: self.display_name,
            post_count: self.posts_24h,
            started_at: Datetime::from_utc(dt),
            velocity,
            is_hot: self.bins[5] > 0,
            actors: self.ordered_actors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burst_velocity_prefers_recent_multi_author_surge() {
        let now = 1_700_100_000_000i64;
        let a1 = Did::parse("did:plc:aaaa1111aaaa1111aaaa1111").unwrap();
        let a2 = Did::parse("did:plc:bbbb2222bbbb2222bbbb2222").unwrap();
        let samples = vec![
            TrendingPostSample {
                author_did: a1.clone(),
                tags: vec!["rust".to_owned()],
                engagement: 20,
                created_at_ms: now - 1_000,
            },
            TrendingPostSample {
                author_did: a2.clone(),
                tags: vec!["rust".to_owned()],
                engagement: 15,
                created_at_ms: now - 2_000,
            },
            TrendingPostSample {
                author_did: a1,
                tags: vec!["oldtopic".to_owned()],
                engagement: 2,
                created_at_ms: now - 22 * 3_600_000,
            },
        ];
        let trends = TrendingEngine::compute(&samples, now, 10);
        assert_eq!(trends.len(), 2);
        assert_eq!(trends[0].topic, "rust");
        assert!(trends[0].is_hot);
        assert!(trends[0].velocity > trends[1].velocity);
    }
}
