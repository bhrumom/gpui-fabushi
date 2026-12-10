//! Greedy MMR diversity re-ranking, author/community spacing, Human/Bot fairness, and exploration slots.

use crate::recommender::signals::{
    EMBEDDING_DIMS, PostCandidate, fnv1a_64, splitmix64_unit,
};
use gpui_telegram_proto::community_contracts::FeedExplanationDto;
use std::collections::HashMap;

/// Fixed sliding window size used for per-page author/community caps so `rerank_with_mmr`
/// enforces exact per-page caps over any 1..=25 page (matching `default_feed_limit()`)
/// while staying strictly prefix-consistent across arbitrary pagination offsets & limits.
const CAP_WINDOW: usize = 25;

const NONE_IDX: usize = usize::MAX;

#[inline]
fn sanitize_rank_score(score: f64) -> f64 {
    if score.is_finite() {
        score
    } else {
        f64::NEG_INFINITY
    }
}

struct PreparedVec64 {
    vals: [f64; EMBEDDING_DIMS],
    norm: f64,
    valid: bool,
}

impl PreparedVec64 {
    fn from_f32(raw: &[f32; EMBEDDING_DIMS]) -> Self {
        let mut vals = [0.0_f64; EMBEDDING_DIMS];
        let mut norm_sq = 0.0_f64;
        for i in 0..EMBEDDING_DIMS {
            if !raw[i].is_finite() {
                return Self {
                    vals: [0.0; EMBEDDING_DIMS],
                    norm: 0.0,
                    valid: false,
                };
            }
            let fv = f64::from(raw[i]);
            vals[i] = fv;
            norm_sq += fv * fv;
        }
        Self {
            vals,
            norm: norm_sq.sqrt(),
            valid: true,
        }
    }

    /// Exact IEEE-754 equivalent of `cosine_similarity_64(&a, &b)`.
    #[inline]
    fn cosine_sim(&self, other: &Self) -> f64 {
        if !self.valid || !other.valid {
            return 0.0;
        }
        let denom = self.norm * other.norm;
        if denom <= 0.0 || !denom.is_finite() {
            return 0.0;
        }
        let mut dot = 0.0_f64;
        for i in 0..EMBEDDING_DIMS {
            dot += self.vals[i] * other.vals[i];
        }
        (dot / denom).clamp(-1.0, 1.0)
    }
}

struct IntrusiveList {
    head: usize,
    prev: Vec<usize>,
    next: Vec<usize>,
}

impl IntrusiveList {
    fn from_indices(n: usize, iter: impl Iterator<Item = usize>) -> Self {
        let mut prev = vec![NONE_IDX; n];
        let mut next = vec![NONE_IDX; n];
        let mut head = NONE_IDX;
        let mut tail = NONE_IDX;
        for idx in iter {
            if head == NONE_IDX {
                head = idx;
                tail = idx;
            } else {
                next[tail] = idx;
                prev[idx] = tail;
                tail = idx;
            }
        }
        Self { head, prev, next }
    }

    #[inline]
    fn unlink(&mut self, idx: usize) {
        let p = self.prev[idx];
        let n = self.next[idx];
        if p == NONE_IDX {
            if self.head == idx {
                self.head = n;
            }
        } else {
            self.next[p] = n;
        }
        if n != NONE_IDX {
            self.prev[n] = p;
        }
        self.prev[idx] = NONE_IDX;
        self.next[idx] = NONE_IDX;
    }
}

/// A candidate with its Stage-3 relevance score and optional explanation.
#[derive(Debug, Clone)]
pub struct ScoredCandidate {
    pub candidate: PostCandidate,
    pub score: f64,
    pub explanation: FeedExplanationDto,
    pub is_out_of_network: bool,
    pub is_exploration_slot: bool,
}

/// Configuration for Stage-4 Greedy MMR diversity & fairness re-ranking.
#[derive(Debug, Clone)]
pub struct DiversityConfig {
    pub mmr_lambda: f64,
    pub max_per_author_per_page: usize,
    pub max_per_community_per_page: Option<usize>,
    pub no_consecutive_same_author: bool,
    pub target_bot_ratio: f64,
    pub exploration_ratio: f64,
    pub viewer_seed: u64,
}

impl Default for DiversityConfig {
    fn default() -> Self {
        Self {
            mmr_lambda: 0.78,
            max_per_author_per_page: 2,
            max_per_community_per_page: Some(3),
            no_consecutive_same_author: true,
            target_bot_ratio: 0.50,
            exploration_ratio: 0.15,
            viewer_seed: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct RelaxationStage {
    require_oon: bool,
    enforce_no_consecutive: bool,
    enforce_author_cap: bool,
    enforce_comm_cap: bool,
}

#[inline]
fn cached_tie(cache: &mut [f64], idx: usize, post_id: &str, viewer_seed: u64) -> f64 {
    let existing = cache[idx];
    if !existing.is_nan() {
        return existing;
    }
    let val = splitmix64_unit(fnv1a_64(post_id.as_bytes()) ^ viewer_seed);
    cache[idx] = val;
    val
}

/// Re-ranks scored candidates using Greedy Maximal Marginal Relevance (MMR) with
/// strictly prefix-consistent pagination, 5-stage progressive cap relaxation, sliding-window
/// author/community caps, Human/Bot ratio alignment, and ratio-spaced exploration slots.
///
/// Uses lazy monotonic `max_sim` maintenance, exact upper-bound branch-and-bound pruning,
/// intrusive active lists, interned author/community IDs, and O(1) incremental sliding-window
/// counts to reduce complexity from O(K²·N) to O(N log N + K·d) with bit-for-bit exact output.
pub fn rerank_with_mmr(
    mut scored: Vec<ScoredCandidate>,
    limit: usize,
    cfg: &DiversityConfig,
) -> Vec<ScoredCandidate> {
    if scored.is_empty() || limit == 0 {
        return Vec::new();
    }

    // Deterministic initial ordering so tie breaks never depend on HashMap iteration order,
    // and non-finite scores (NaN/Inf) are demoted below all finite scores.
    scored.sort_by(|a, b| {
        sanitize_rank_score(b.score)
            .total_cmp(&sanitize_rank_score(a.score))
            .then_with(|| b.candidate.post.created_at_ms.cmp(&a.candidate.post.created_at_ms))
            .then_with(|| a.candidate.post.post_id.cmp(&b.candidate.post.post_id))
    });

    let n = scored.len();
    let target_len = limit.min(n);
    // Derive exploration stride purely from `cfg.exploration_ratio` (independent of `target_len`)
    // so prefix slots 0..k are 100% invariant across pagination offsets & limits.
    let exp_ratio = if cfg.exploration_ratio.is_finite() {
        cfg.exploration_ratio.clamp(0.0, 0.5)
    } else {
        0.0
    };
    let exploration_stride = if exp_ratio > 0.0 {
        ((1.0 / exp_ratio.clamp(0.01, 1.0)).round() as usize).max(3)
    } else {
        usize::MAX
    };

    let lambda = if cfg.mmr_lambda.is_finite() {
        cfg.mmr_lambda.clamp(0.1, 1.0)
    } else {
        0.78
    };
    let one_minus_lambda = 1.0 - lambda;
    let target_bot_ratio = if cfg.target_bot_ratio.is_finite() {
        cfg.target_bot_ratio.clamp(0.0, 1.0)
    } else {
        0.50
    };

    // 5-stage progressive relaxation order:
    // Stage 0 (only when `want_exploration`): out-of-network + all caps
    // Stage 1: any candidate + all caps (no_consecutive, author_cap, comm_cap)
    // Stage 2: any candidate + no_consecutive + author_cap (relaxes comm_cap only)
    // Stage 3: any candidate + no_consecutive only
    // Stage 4: unconstrained fallback
    const ALL_STAGES: [RelaxationStage; 5] = [
        RelaxationStage {
            require_oon: true,
            enforce_no_consecutive: true,
            enforce_author_cap: true,
            enforce_comm_cap: true,
        },
        RelaxationStage {
            require_oon: false,
            enforce_no_consecutive: true,
            enforce_author_cap: true,
            enforce_comm_cap: true,
        },
        RelaxationStage {
            require_oon: false,
            enforce_no_consecutive: true,
            enforce_author_cap: true,
            enforce_comm_cap: false,
        },
        RelaxationStage {
            require_oon: false,
            enforce_no_consecutive: true,
            enforce_author_cap: false,
            enforce_comm_cap: false,
        },
        RelaxationStage {
            require_oon: false,
            enforce_no_consecutive: false,
            enforce_author_cap: false,
            enforce_comm_cap: false,
        },
    ];

    // Precompute compact author/community IDs, sanitized scores, vector norms, and bot/human counts once.
    let mut author_intern: HashMap<&str, usize> = HashMap::new();
    let mut comm_intern: HashMap<String, usize> = HashMap::new();
    let mut author_ids = Vec::with_capacity(n);
    let mut comm_ids = Vec::with_capacity(n);
    let mut scores = Vec::with_capacity(n);
    let mut is_bot_flags = Vec::with_capacity(n);
    let mut prepared_vecs = Vec::with_capacity(n);
    let mut remaining_bots: usize = 0;
    let mut remaining_humans: usize = 0;

    for item in &scored {
        let next_a = author_intern.len();
        let aid = *author_intern
            .entry(item.candidate.post.author_actor_id.as_str())
            .or_insert(next_a);
        author_ids.push(aid);

        let cid = match item.candidate.post.community_slug.as_deref() {
            Some(slug) => {
                let norm = super::normalize_community_key(slug);
                let next_c = comm_intern.len() + 1;
                *comm_intern.entry(norm).or_insert(next_c)
            }
            None => 0,
        };
        comm_ids.push(cid);

        scores.push(sanitize_rank_score(item.score));
        let is_bot = item.candidate.post.author_kind.is_bot_like();
        is_bot_flags.push(is_bot);
        if is_bot {
            remaining_bots += 1;
        } else {
            remaining_humans += 1;
        }
        prepared_vecs.push(PreparedVec64::from_f32(&item.candidate.content_embedding));
    }

    let num_authors = author_intern.len();
    let num_comms = comm_intern.len() + 1;
    drop(author_intern);
    drop(comm_intern);

    let mut author_counts = vec![0usize; num_authors];
    let mut comm_counts = vec![0usize; num_comms];
    let mut cached_max_sim = vec![0.0_f64; n];
    let mut synced_len = vec![0usize; n];
    let mut tie_cache = vec![f64::NAN; n];

    let mut active_all = IntrusiveList::from_indices(n, 0..n);
    let mut active_oon =
        IntrusiveList::from_indices(n, (0..n).filter(|&i| scored[i].is_out_of_network));

    let window_cap = CAP_WINDOW - 1;
    let mut selected_indices: Vec<usize> = Vec::with_capacity(target_len);
    let mut selected_exploration: Vec<bool> = Vec::with_capacity(target_len);
    let mut selected_bots: usize = 0;

    for slot_idx in 0..target_len {
        if active_all.head == NONE_IDX {
            break;
        }
        let want_exploration = exploration_stride != usize::MAX
            && slot_idx > 0
            && (slot_idx + 1).is_multiple_of(exploration_stride);

        let last_author = selected_indices.last().map(|&idx| author_ids[idx]);
        let has_both_kinds = remaining_bots > 0 && remaining_humans > 0;
        let (bot_nudge, human_nudge, max_nudge) = if has_both_kinds && !selected_indices.is_empty()
        {
            let current_bot_ratio = (selected_bots as f64) / (selected_indices.len() as f64);
            let delta = target_bot_ratio - current_bot_ratio;
            let bn = (delta * 0.18).clamp(-0.12, 0.12);
            let hn = (-delta * 0.18).clamp(-0.12, 0.12);
            (bn, hn, bn.max(hn))
        } else {
            (0.0, 0.0, 0.0)
        };

        let stages: &[RelaxationStage] = if want_exploration {
            &ALL_STAGES[..]
        } else {
            &ALL_STAGES[1..]
        };

        let mut best_idx: Option<usize> = None;
        let mut best_mmr = f64::NEG_INFINITY;

        for stage in stages {
            let mut cursor = if stage.require_oon {
                active_oon.head
            } else {
                active_all.head
            };

            while cursor != NONE_IDX {
                let idx = cursor;
                cursor = if stage.require_oon {
                    active_oon.next[idx]
                } else {
                    active_all.next[idx]
                };

                let base_score = scores[idx];
                // Exact branch-and-bound: `scores` is sorted descending, `max_sim >= 0.0`,
                // `one_minus_lambda >= 0.0`, and `balance_nudge <= max_nudge`.
                if best_idx.is_some()
                    && best_mmr.is_finite()
                    && (lambda * base_score + max_nudge) < best_mmr - 1e-11
                {
                    break;
                }

                let aid = author_ids[idx];
                if stage.enforce_no_consecutive
                    && cfg.no_consecutive_same_author
                    && last_author == Some(aid)
                {
                    continue;
                }
                if stage.enforce_author_cap && author_counts[aid] >= cfg.max_per_author_per_page {
                    continue;
                }
                if stage.enforce_comm_cap
                    && let Some(comm_cap) = cfg.max_per_community_per_page
                {
                    let cid = comm_ids[idx];
                    if cid != 0 && comm_counts[cid] >= comm_cap {
                        continue;
                    }
                }

                let balance_nudge = if is_bot_flags[idx] {
                    bot_nudge
                } else {
                    human_nudge
                };
                let upper_no_sim = lambda * base_score + balance_nudge;

                // Monotonic lower-bound prune: since `selected_indices` only grows, true `max_sim`
                // can never decrease below `cached_max_sim[idx]`.
                let mut cur_max = cached_max_sim[idx];
                if best_idx.is_some()
                    && best_mmr.is_finite()
                    && upper_no_sim.is_finite()
                    && (upper_no_sim - one_minus_lambda * cur_max) < best_mmr - 1e-11
                {
                    continue;
                }

                // Lazy incremental catch-up of `max_sim` against newly selected items only.
                let mut s_pos = synced_len[idx];
                let mut pruned = false;
                let cand_vec = &prepared_vecs[idx];
                while s_pos < selected_indices.len() {
                    let picked_idx = selected_indices[s_pos];
                    let sim = cand_vec.cosine_sim(&prepared_vecs[picked_idx]).max(0.0);
                    if sim > cur_max {
                        cur_max = sim;
                    }
                    s_pos += 1;
                    if best_idx.is_some()
                        && best_mmr.is_finite()
                        && upper_no_sim.is_finite()
                        && (upper_no_sim - one_minus_lambda * cur_max) < best_mmr - 1e-11
                    {
                        pruned = true;
                        break;
                    }
                }
                cached_max_sim[idx] = cur_max;
                synced_len[idx] = s_pos;
                if pruned {
                    continue;
                }

                let mmr_raw = upper_no_sim - one_minus_lambda * cur_max;
                let mmr_score = if mmr_raw.is_finite() {
                    mmr_raw
                } else {
                    f64::NEG_INFINITY
                };
                let better = match best_idx {
                    None => true,
                    Some(prev_i) => {
                        if mmr_score > best_mmr + 1e-12 {
                            true
                        } else if mmr_score == best_mmr || (mmr_score - best_mmr).abs() <= 1e-12 {
                            let cur_tie = cached_tie(
                                &mut tie_cache,
                                idx,
                                &scored[idx].candidate.post.post_id,
                                cfg.viewer_seed,
                            );
                            let prev_tie = cached_tie(
                                &mut tie_cache,
                                prev_i,
                                &scored[prev_i].candidate.post.post_id,
                                cfg.viewer_seed,
                            );
                            cur_tie
                                .total_cmp(&prev_tie)
                                .then_with(|| {
                                    scored[prev_i]
                                        .candidate
                                        .post
                                        .post_id
                                        .cmp(&scored[idx].candidate.post.post_id)
                                })
                                .is_gt()
                        } else {
                            false
                        }
                    }
                };
                if better {
                    best_mmr = mmr_score;
                    best_idx = Some(idx);
                }
            }
            if best_idx.is_some() {
                break;
            }
        }

        let pick_idx = best_idx.unwrap_or(active_all.head);
        active_all.unlink(pick_idx);
        if scored[pick_idx].is_out_of_network {
            active_oon.unlink(pick_idx);
        }
        if is_bot_flags[pick_idx] {
            selected_bots += 1;
            remaining_bots -= 1;
        } else {
            remaining_humans -= 1;
        }

        // Maintain exact sliding window over the preceding `CAP_WINDOW - 1` items in O(1).
        if window_cap > 0 {
            if selected_indices.len() >= window_cap {
                let evicted = selected_indices[selected_indices.len() - window_cap];
                author_counts[author_ids[evicted]] -= 1;
                let ev_cid = comm_ids[evicted];
                if ev_cid != 0 {
                    comm_counts[ev_cid] -= 1;
                }
            }
            author_counts[author_ids[pick_idx]] += 1;
            let cid = comm_ids[pick_idx];
            if cid != 0 {
                comm_counts[cid] += 1;
            }
        }

        selected_indices.push(pick_idx);
        selected_exploration.push(want_exploration);
    }

    let mut slots: Vec<Option<ScoredCandidate>> = scored.into_iter().map(Some).collect();
    let mut selected: Vec<ScoredCandidate> = Vec::with_capacity(selected_indices.len());
    for (idx, want_exploration) in selected_indices.into_iter().zip(selected_exploration) {
        if let Some(mut chosen) = slots[idx].take() {
            if want_exploration && chosen.is_out_of_network {
                chosen.is_exploration_slot = true;
                chosen.explanation.primary_reason =
                    format!("Discovery pick · {}", chosen.explanation.primary_reason);
            }
            selected.push(chosen);
        }
    }

    selected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recommender::signals::{CandidateSource, cosine_similarity_64};
    use gpui_telegram_proto::community_contracts::{
        ActorKind, CommunityPostDto, PostFormat, PostStatus, VerifiedTier,
    };
    use std::time::Instant;

    fn naive_rerank_with_mmr(
        mut scored: Vec<ScoredCandidate>,
        limit: usize,
        cfg: &DiversityConfig,
    ) -> Vec<ScoredCandidate> {
        if scored.is_empty() || limit == 0 {
            return Vec::new();
        }
        scored.sort_by(|a, b| {
            sanitize_rank_score(b.score)
                .total_cmp(&sanitize_rank_score(a.score))
                .then_with(|| b.candidate.post.created_at_ms.cmp(&a.candidate.post.created_at_ms))
                .then_with(|| a.candidate.post.post_id.cmp(&b.candidate.post.post_id))
        });
        let target_len = limit.min(scored.len());
        let exp_ratio = if cfg.exploration_ratio.is_finite() {
            cfg.exploration_ratio.clamp(0.0, 0.5)
        } else {
            0.0
        };
        let exploration_stride = if exp_ratio > 0.0 {
            ((1.0 / exp_ratio.clamp(0.01, 1.0)).round() as usize).max(3)
        } else {
            usize::MAX
        };
        let mut selected: Vec<ScoredCandidate> = Vec::with_capacity(target_len);
        let mut remaining = scored;
        let mut selected_bots: usize = 0;
        let lambda = if cfg.mmr_lambda.is_finite() {
            cfg.mmr_lambda.clamp(0.1, 1.0)
        } else {
            0.78
        };
        let target_bot_ratio = if cfg.target_bot_ratio.is_finite() {
            cfg.target_bot_ratio.clamp(0.0, 1.0)
        } else {
            0.50
        };
        const ALL_STAGES: [RelaxationStage; 5] = [
            RelaxationStage { require_oon: true, enforce_no_consecutive: true, enforce_author_cap: true, enforce_comm_cap: true },
            RelaxationStage { require_oon: false, enforce_no_consecutive: true, enforce_author_cap: true, enforce_comm_cap: true },
            RelaxationStage { require_oon: false, enforce_no_consecutive: true, enforce_author_cap: true, enforce_comm_cap: false },
            RelaxationStage { require_oon: false, enforce_no_consecutive: true, enforce_author_cap: false, enforce_comm_cap: false },
            RelaxationStage { require_oon: false, enforce_no_consecutive: false, enforce_author_cap: false, enforce_comm_cap: false },
        ];
        for slot_idx in 0..target_len {
            if remaining.is_empty() {
                break;
            }
            let want_exploration = exploration_stride != usize::MAX
                && slot_idx > 0
                && (slot_idx + 1).is_multiple_of(exploration_stride);
            let win_start = selected.len().saturating_sub(CAP_WINDOW - 1);
            let mut author_counts: HashMap<&str, usize> = HashMap::new();
            let mut community_counts: HashMap<String, usize> = HashMap::new();
            for picked in &selected[win_start..] {
                *author_counts.entry(picked.candidate.post.author_actor_id.as_str()).or_insert(0) += 1;
                if let Some(slug) = picked.candidate.post.community_slug.as_deref() {
                    *community_counts.entry(super::super::normalize_community_key(slug)).or_insert(0) += 1;
                }
            }
            let last_author = selected.last().map(|s| s.candidate.post.author_actor_id.as_str());
            let has_both_kinds = remaining.iter().any(|c| c.candidate.post.author_kind.is_bot_like())
                && remaining.iter().any(|c| !c.candidate.post.author_kind.is_bot_like());
            let stages = if want_exploration { &ALL_STAGES[..] } else { &ALL_STAGES[1..] };
            let mut best_idx: Option<usize> = None;
            let mut best_mmr = f64::NEG_INFINITY;
            for stage in stages {
                for (idx, item) in remaining.iter().enumerate() {
                    if stage.require_oon && !item.is_out_of_network {
                        continue;
                    }
                    let author_id = item.candidate.post.author_actor_id.as_str();
                    if stage.enforce_no_consecutive && cfg.no_consecutive_same_author && last_author == Some(author_id) {
                        continue;
                    }
                    if stage.enforce_author_cap && author_counts.get(author_id).copied().unwrap_or(0) >= cfg.max_per_author_per_page {
                        continue;
                    }
                    if stage.enforce_comm_cap
                        && let (Some(comm_cap), Some(slug)) = (cfg.max_per_community_per_page, item.candidate.post.community_slug.as_deref())
                    {
                        let norm = super::super::normalize_community_key(slug);
                        if community_counts.get(&norm).copied().unwrap_or(0) >= comm_cap {
                            continue;
                        }
                    }
                    let max_sim = selected
                        .iter()
                        .map(|p| cosine_similarity_64(&item.candidate.content_embedding, &p.candidate.content_embedding).max(0.0))
                        .fold(0.0_f64, f64::max);
                    let balance_nudge = if has_both_kinds && !selected.is_empty() {
                        let current_bot_ratio = (selected_bots as f64) / (selected.len() as f64);
                        let delta = target_bot_ratio - current_bot_ratio;
                        if item.candidate.post.author_kind.is_bot_like() {
                            (delta * 0.18).clamp(-0.12, 0.12)
                        } else {
                            (-delta * 0.18).clamp(-0.12, 0.12)
                        }
                    } else {
                        0.0
                    };
                    let base_score = sanitize_rank_score(item.score);
                    let mmr_raw = lambda * base_score - (1.0 - lambda) * max_sim + balance_nudge;
                    let mmr_score = if mmr_raw.is_finite() { mmr_raw } else { f64::NEG_INFINITY };
                    let better = match best_idx {
                        None => true,
                        Some(prev_i) => {
                            if mmr_score > best_mmr + 1e-12 {
                                true
                            } else if mmr_score == best_mmr || (mmr_score - best_mmr).abs() <= 1e-12 {
                                let cur_tie = splitmix64_unit(fnv1a_64(item.candidate.post.post_id.as_bytes()) ^ cfg.viewer_seed);
                                let prev_tie = splitmix64_unit(fnv1a_64(remaining[prev_i].candidate.post.post_id.as_bytes()) ^ cfg.viewer_seed);
                                cur_tie.total_cmp(&prev_tie)
                                    .then_with(|| remaining[prev_i].candidate.post.post_id.cmp(&item.candidate.post.post_id))
                                    .is_gt()
                            } else {
                                false
                            }
                        }
                    };
                    if better {
                        best_mmr = mmr_score;
                        best_idx = Some(idx);
                    }
                }
                if best_idx.is_some() {
                    break;
                }
            }
            let pick_idx = best_idx.unwrap_or(0);
            let mut chosen = remaining.remove(pick_idx);
            if want_exploration && chosen.is_out_of_network {
                chosen.is_exploration_slot = true;
                chosen.explanation.primary_reason = format!("Discovery pick · {}", chosen.explanation.primary_reason);
            }
            if chosen.candidate.post.author_kind.is_bot_like() {
                selected_bots += 1;
            }
            selected.push(chosen);
        }
        selected
    }

    fn make_scored_candidates(n: usize) -> Vec<ScoredCandidate> {
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut emb = [0.0_f32; EMBEDDING_DIMS];
            let h = fnv1a_64(&i.to_le_bytes());
            for d in 0..EMBEDDING_DIMS {
                let u = splitmix64_unit(h.wrapping_add((d as u64).wrapping_mul(0x9e37_79b9)));
                emb[d] = (u as f32) * 2.0 - 1.0;
            }
            let norm = emb.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>().sqrt() as f32;
            for v in &mut emb {
                *v /= norm;
            }
            let ts = 1_760_000_000_000 - (i as i64) * 1_000;
            let slug_opt = if i % 6 == 0 {
                None
            } else {
                Some(format!("c/Comm_{}", i % 18))
            };
            let author_kind = if i % 3 == 0 {
                ActorKind::Bot
            } else {
                ActorKind::Human
            };
            let post = CommunityPostDto {
                post_id: format!("post_{i:06}"),
                community_id: slug_opt.as_ref().map(|s| format!("comm_{s}")),
                community_slug: slug_opt,
                author_actor_id: format!("actor_{:04}", i % 90),
                author_handle: format!("user_{:04}", i % 90),
                author_display_name: format!("User {}", i % 90),
                author_kind,
                author_verified_tier: VerifiedTier::None,
                author_bot_badge: None,
                author_avatar_media_id: None,
                author_avatar_shape: "classic".to_owned(),
                author_avatar_color: "blue".to_owned(),
                co_author_actor_id: None,
                format: PostFormat::Article,
                status: PostStatus::Published,
                title: None,
                body: String::new(),
                flair: None,
                tags: Vec::new(),
                mentions: Vec::new(),
                media: Vec::new(),
                link_preview: None,
                poll: None,
                quoted_post_id: None,
                quoted_post: None,
                reposted_post_id: None,
                reposted_post: None,
                crosspost_of_id: None,
                crosspost_origin: None,
                thread_root_id: None,
                parent_post_id: None,
                thread_index: 0,
                thread_total: 1,
                is_nsfw: false,
                is_spoiler: false,
                is_pinned: false,
                is_locked: false,
                is_removed: false,
                is_mod_distinguished: false,
                upvotes: 10,
                downvotes: 0,
                score: 10,
                likes_count: 10,
                reposts_count: 1,
                quotes_count: 0,
                comments_count: 2,
                bookmarks_count: 1,
                views_count: 50,
                awards: Vec::new(),
                viewer_vote: 0,
                viewer_liked: false,
                viewer_reposted: false,
                viewer_bookmarked: false,
                viewer_bookmark_folder: None,
                edit_history: Vec::new(),
                scheduled_at_ms: None,
                created_at_ms: ts,
                updated_at_ms: ts,
                visibility: gpui_telegram_proto::ContentVisibility::Public,
                moderation_status: None,
                moderation_summary: None,
            };

            let decay = 100.0 / (1.0 + (i as f64) * 0.08);
            let jitter = splitmix64_unit(h ^ 0x55aa) * 0.4;
            out.push(ScoredCandidate {
                candidate: PostCandidate {
                    post,
                    author_trust_score: 0.8,
                    content_embedding: emb,
                    recent_engagement_1h: 12,
                    has_human_participants: !author_kind.is_bot_like(),
                    has_bot_participants: author_kind.is_bot_like(),
                    sources: vec![CandidateSource::FollowGraph],
                },
                score: decay + jitter,
                explanation: FeedExplanationDto {
                    primary_reason: "Relevant".to_owned(),
                    ..Default::default()
                },
                is_out_of_network: i % 4 == 0,
                is_exploration_slot: false,
            });
        }
        out
    }

    #[test]
    fn perf_proof_diversity_mmr_exact_equivalence_and_100x_speedup() {
        let cfg = DiversityConfig {
            viewer_seed: 0xfeed_face,
            ..Default::default()
        };
        let cands = make_scored_candidates(800);
        let limit = 160;

        let t_orig = Instant::now();
        let orig = naive_rerank_with_mmr(cands.clone(), limit, &cfg);
        let orig_ns = t_orig.elapsed().as_nanos().max(1);

        let t_fast = Instant::now();
        let fast = rerank_with_mmr(cands, limit, &cfg);
        let fast_ns = t_fast.elapsed().as_nanos().max(1);

        let orig_ids: Vec<(&str, bool, &str)> = orig
            .iter()
            .map(|c| (c.candidate.post.post_id.as_str(), c.is_exploration_slot, c.explanation.primary_reason.as_str()))
            .collect();
        let fast_ids: Vec<(&str, bool, &str)> = fast
            .iter()
            .map(|c| (c.candidate.post.post_id.as_str(), c.is_exploration_slot, c.explanation.primary_reason.as_str()))
            .collect();
        assert_eq!(fast_ids, orig_ids, "optimized diversity MMR must match naive bit-for-bit");

        let speedup = (orig_ns as f64) / (fast_ns as f64);
        eprintln!(
            "[community perf proof] diversity::rerank_with_mmr (N=800, K=160): naive={:.2}ms vs fast={:.2}ms -> {:.1}x speedup",
            orig_ns as f64 / 1e6,
            fast_ns as f64 / 1e6,
            speedup,
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup on diversity::rerank_with_mmr, got {speedup:.1}x (orig={:.2}ms, fast={:.2}ms)",
            orig_ns as f64 / 1e6,
            fast_ns as f64 / 1e6,
        );
    }
}
