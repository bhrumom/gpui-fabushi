//! Pure-Rust ranking, 64-dim SHA-256 text embedding, Wilson lower bound, and prefix-consistent MMR math.

use std::collections::HashMap;
use std::f64::consts::LN_2;

use sha2::{Digest, Sha256};

/// Dimensionality of signed random-projection semantic text embeddings.
pub const EMBEDDING_DIMS: usize = 64;

/// Sliding window size for per-author and per-topic diversity caps during MMR reranking.
pub const CAP_WINDOW: usize = 25;

/// Deterministic 64-bit FNV-1a hash.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Deterministic SplitMix64 uniform floating-point number in `[0.0, 1.0)`.
pub fn splitmix64_unit(mut x: u64) -> f64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    ((z >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
}

/// Returns `true` if `c` falls within CJK Unified Ideographs, Kana, or Hangul blocks.
pub fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

#[inline]
fn project_feature_parts(
    vec: &mut [f32; EMBEDDING_DIMS],
    prefix: &[u8],
    part_a: &[u8],
    part_b: &[u8],
    weight: f32,
) {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    hasher.update(part_a);
    if !part_b.is_empty() {
        hasher.update(part_b);
    }
    let digest = hasher.finalize();
    let bucket = ((u16::from(digest[0]) | (u16::from(digest[1]) << 8)) as usize)
        & (EMBEDDING_DIMS - 1);
    let sign = if digest[2] & 1 == 0 {
        1.0_f32
    } else {
        -1.0_f32
    };
    vec[bucket] += sign * weight;
}

/// Computes an L2-normalized 64-dimensional SHA-256 signed random projection embedding for `text`.
///
/// Streams prefix and feature bytes directly into SHA-256 with zero per-feature heap allocations.
pub fn embed_text_64(text: &str) -> [f32; EMBEDDING_DIMS] {
    let normalized = text.trim().to_lowercase();
    let mut vec = [0.0_f32; EMBEDDING_DIMS];
    if normalized.is_empty() {
        return vec;
    }

    for token in normalized
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
    {
        project_feature_parts(&mut vec, b"tok:", token.as_bytes(), b"", 1.0);
        if token.is_ascii() && token.len() >= 3 {
            for win in token.as_bytes().windows(3) {
                project_feature_parts(&mut vec, b"tri:", win, b"", 0.5);
            }
        }
    }

    // Two zero-allocation UTF-8 passes preserve exact unigram-before-bigram accumulation order.
    let mut cur_buf = [0u8; 4];
    let mut has_cjk = false;
    for c in normalized.chars() {
        if is_cjk_char(c) {
            has_cjk = true;
            let cur_bytes = c.encode_utf8(&mut cur_buf).as_bytes();
            project_feature_parts(&mut vec, b"cjk1:", cur_bytes, b"", 0.6);
        }
    }
    if has_cjk {
        let mut prev_buf = [0u8; 4];
        let mut prev_len: usize = 0;
        for c in normalized.chars() {
            if !is_cjk_char(c) {
                continue;
            }
            let cur_bytes = c.encode_utf8(&mut cur_buf).as_bytes();
            if prev_len > 0 {
                project_feature_parts(&mut vec, b"cjk2:", &prev_buf[..prev_len], cur_bytes, 1.2);
            }
            prev_len = cur_bytes.len();
            prev_buf[..prev_len].copy_from_slice(cur_bytes);
        }
    }

    l2_normalize(&mut vec);
    vec
}

fn l2_normalize(vec: &mut [f32; EMBEDDING_DIMS]) {
    let mut norm_sq = 0.0_f64;
    for &v in vec.iter() {
        if !v.is_finite() {
            vec.fill(0.0);
            return;
        }
        let fv = f64::from(v);
        norm_sq += fv * fv;
    }
    let norm = norm_sq.sqrt();
    if norm > 0.0 && norm.is_finite() {
        for v in vec.iter_mut() {
            *v = (f64::from(*v) / norm) as f32;
        }
    } else {
        vec.fill(0.0);
    }
}

/// Encodes a 64-dim embedding into 256 little-endian bytes for SQLite `BLOB` storage.
pub fn encode_embedding_bytes(vec: &[f32; EMBEDDING_DIMS]) -> Vec<u8> {
    let mut out = Vec::with_capacity(EMBEDDING_DIMS * 4);
    for &v in vec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Decodes 256 little-endian bytes back into a 64-dim embedding (zero vector on invalid length).
pub fn decode_embedding_bytes(bytes: &[u8]) -> [f32; EMBEDDING_DIMS] {
    let mut out = [0.0_f32; EMBEDDING_DIMS];
    if bytes.len() != EMBEDDING_DIMS * 4 {
        return out;
    }
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        out[idx] = if val.is_finite() { val } else { 0.0 };
    }
    out
}

/// NaN-safe cosine similarity in `[-1.0, 1.0]` between two 64-dim embeddings.
pub fn cosine_similarity_64(a: &[f32; EMBEDDING_DIMS], b: &[f32; EMBEDDING_DIMS]) -> f64 {
    let mut dot = 0.0_f64;
    let mut na = 0.0_f64;
    let mut nb = 0.0_f64;
    for i in 0..EMBEDDING_DIMS {
        if !a[i].is_finite() || !b[i].is_finite() {
            return 0.0;
        }
        let fa = f64::from(a[i]);
        let fb = f64::from(b[i]);
        dot += fa * fb;
        na += fa * fa;
        nb += fb * fb;
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 0.0 || !denom.is_finite() {
        return 0.0;
    }
    (dot / denom).clamp(-1.0, 1.0)
}

/// Blends `item` into `base` via EMA `(1 - alpha) * base + alpha * item` and re-normalizes.
pub fn blend_interest_vector(
    base: &[f32; EMBEDDING_DIMS],
    item: &[f32; EMBEDDING_DIMS],
    alpha: f64,
) -> [f32; EMBEDDING_DIMS] {
    let a = if alpha.is_finite() {
        alpha.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let mut out = [0.0_f32; EMBEDDING_DIMS];
    let keep = 1.0 - a.abs();
    for i in 0..EMBEDDING_DIMS {
        let bv = if base[i].is_finite() {
            f64::from(base[i])
        } else {
            0.0
        };
        let iv = if item[i].is_finite() {
            f64::from(item[i])
        } else {
            0.0
        };
        out[i] = (keep * bv + a * iv) as f32;
    }
    l2_normalize(&mut out);
    out
}

/// Maps `app.bsky.feed.defs#interaction*` / `#requestMore` / `#requestLess` events to `(delta, is_seen)`.
pub fn interaction_affinity_delta(event: &str) -> (f64, bool) {
    let suffix = event.rsplit('#').next().unwrap_or(event);
    match suffix {
        "interactionSeen" => (0.0, true),
        "requestMore" => (3.0, false),
        "requestLess" => (-4.0, false),
        "interactionLike" => (1.0, false),
        "interactionRepost" | "interactionQuote" | "interactionReply" => (2.5, false),
        "interactionClickthroughItem"
        | "interactionClickthroughAuthor"
        | "interactionClickthroughReposter"
        | "interactionClickthroughEmbed" => (0.5, false),
        _ => (0.0, false),
    }
}

/// Wilson score lower bound for binomial confidence interval (default `z = 1.96` for 95% CI).
pub fn wilson_lower_bound(upvotes: i64, downvotes: i64, z: f64) -> f64 {
    let up = upvotes.max(0) as f64;
    let down = downvotes.max(0) as f64;
    let n = up + down;
    if n <= 0.0 || !z.is_finite() || z < 0.0 {
        return 0.0;
    }
    let phat = up / n;
    let z2 = z * z;
    let numer = phat + z2 / (2.0 * n) - z * ((phat * (1.0 - phat) + z2 / (4.0 * n)) / n).sqrt();
    let denom = 1.0 + z2 / n;
    let res = numer / denom;
    if res.is_finite() { res.max(0.0) } else { 0.0 }
}

/// Bluesky Discover engagement gravity: `(likes*1.0 + reposts*2.0 + replies*1.5 + quotes*2.2) / (age_hours + 2.0)^1.5`.
pub fn discover_engagement_gravity(
    likes: u64,
    reposts: u64,
    replies: u64,
    quotes: u64,
    age_hours: f64,
) -> f64 {
    let age = if age_hours.is_finite() {
        age_hours.max(0.0)
    } else {
        0.0
    };
    let weighted =
        likes as f64 + 2.0 * reposts as f64 + 1.5 * replies as f64 + 2.2 * quotes as f64;
    weighted / (age + 2.0).powf(1.5)
}

/// Exponential recency decay with configurable half-life in hours.
pub fn exponential_recency(age_hours: f64, half_life_hours: f64) -> f64 {
    if !age_hours.is_finite() || !half_life_hours.is_finite() || half_life_hours <= 0.0 {
        return 0.0;
    }
    (-LN_2 * age_hours.max(0.0) / half_life_hours).exp()
}

/// Configuration for greedy prefix-consistent Maximal Marginal Relevance (MMR) reranking.
#[derive(Clone, Debug)]
pub struct MmrConfig {
    pub mmr_lambda: f64,
    pub max_per_author_per_page: usize,
    pub max_per_topic_per_page: usize,
    pub no_consecutive_same_author: bool,
    pub target_bot_ratio: f64,
    pub exploration_ratio: f64,
}

impl Default for MmrConfig {
    fn default() -> Self {
        Self {
            mmr_lambda: 0.78,
            max_per_author_per_page: 2,
            max_per_topic_per_page: 6,
            no_consecutive_same_author: true,
            target_bot_ratio: 0.50,
            exploration_ratio: 0.15,
        }
    }
}

/// Scored candidate item fed into [`rerank_with_mmr`].
#[derive(Clone, Debug)]
pub struct MmrCandidate {
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub topic_key: String,
    pub is_bot: bool,
    pub is_out_of_network: bool,
    pub base_score: f64,
    pub created_at_ms: i64,
    pub embedding: [f32; EMBEDDING_DIMS],
    pub feed_context: Option<String>,
}

#[inline]
fn sanitize_score(v: f64) -> f64 {
    if v.is_finite() { v } else { f64::NEG_INFINITY }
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

const NONE_IDX: usize = usize::MAX;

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

/// Prefix-consistent greedy MMR reranker with 5-stage progressive cap relaxation.
///
/// Guarantees that requesting `limit = k` returns the exact prefix of requesting `limit = k + m`,
/// enabling deterministic zero-overlap pagination across pages.
///
/// Uses intrusive active lists, incremental O(1) sliding-window caps, precomputed vector norms,
/// and exact upper-bound branch-and-bound pruning to eliminate O(K·N·W) rescans while preserving
/// exact mathematical equivalence to the exhaustive greedy selection.
pub fn rerank_with_mmr(
    mut candidates: Vec<MmrCandidate>,
    limit: usize,
    viewer_seed: u64,
    cfg: &MmrConfig,
) -> Vec<MmrCandidate> {
    if limit == 0 || candidates.is_empty() {
        return Vec::new();
    }

    candidates.sort_by(|a, b| {
        sanitize_score(b.base_score)
            .total_cmp(&sanitize_score(a.base_score))
            .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
            .then_with(|| a.uri.cmp(&b.uri))
    });

    let n = candidates.len();
    let lambda = cfg.mmr_lambda.clamp(0.0, 1.0);
    let one_minus_lambda = 1.0 - lambda;
    let stride = ((1.0 / cfg.exploration_ratio.clamp(0.01, 1.0)).round() as usize).max(3);
    let target = limit.min(n);

    // Intern authors and topics to compact integer IDs for O(1) array-indexed sliding-window counts.
    let mut author_intern: HashMap<&str, usize> = HashMap::new();
    let mut topic_intern: HashMap<&str, usize> = HashMap::new();
    let mut author_ids = Vec::with_capacity(n);
    let mut topic_ids = Vec::with_capacity(n);
    let mut scores = Vec::with_capacity(n);
    let mut prepared_vecs = Vec::with_capacity(n);
    let mut remaining_bots: usize = 0;
    let mut remaining_humans: usize = 0;

    for cand in &candidates {
        let next_a = author_intern.len();
        let aid = *author_intern.entry(cand.author_did.as_str()).or_insert(next_a);
        author_ids.push(aid);

        let tid = if cand.topic_key.is_empty() {
            0
        } else {
            let next_t = topic_intern.len() + 1;
            *topic_intern.entry(cand.topic_key.as_str()).or_insert(next_t)
        };
        topic_ids.push(tid);

        scores.push(sanitize_score(cand.base_score));
        prepared_vecs.push(PreparedVec64::from_f32(&cand.embedding));
        if cand.is_bot {
            remaining_bots += 1;
        } else {
            remaining_humans += 1;
        }
    }

    let num_authors = author_intern.len();
    let num_topics = topic_intern.len() + 1;
    drop(author_intern);
    drop(topic_intern);

    let mut author_counts = vec![0usize; num_authors];
    let mut topic_counts = vec![0usize; num_topics];
    let mut tie_cache = vec![f64::NAN; n];

    let mut active_all = IntrusiveList::from_indices(n, 0..n);
    let mut active_oon = IntrusiveList::from_indices(
        n,
        (0..n).filter(|&i| candidates[i].is_out_of_network),
    );

    let mut selected_indices: Vec<usize> = Vec::with_capacity(target);
    let mut bot_count: usize = 0;

    for slot_idx in 0..target {
        let want_exploration = slot_idx > 0 && (slot_idx + 1).is_multiple_of(stride);
        let last_author = selected_indices.last().map(|&idx| author_ids[idx]);
        let has_both_kinds = remaining_bots > 0 && remaining_humans > 0;
        let current_bot_ratio = if selected_indices.is_empty() {
            cfg.target_bot_ratio
        } else {
            bot_count as f64 / selected_indices.len() as f64
        };
        let delta = if has_both_kinds {
            ((cfg.target_bot_ratio - current_bot_ratio) * 0.18).clamp(-0.12, 0.12)
        } else {
            0.0
        };
        let max_nudge = delta.abs();

        let win_start = selected_indices.len().saturating_sub(CAP_WINDOW);
        let window = &selected_indices[win_start..];

        let mut chosen_idx: Option<usize> = None;
        let start_stage = if want_exploration { 0 } else { 1 };

        for stage in start_stage..=4 {
            let mut best: Option<(usize, f64, f64)> = None;
            let mut cursor = if stage == 0 {
                active_oon.head
            } else {
                active_all.head
            };

            while cursor != NONE_IDX {
                let idx = cursor;
                cursor = if stage == 0 {
                    active_oon.next[idx]
                } else {
                    active_all.next[idx]
                };

                // Exact branch-and-bound: candidates are sorted descending by `scores[idx]`,
                // `max_sim >= 0.0`, `1.0 - lambda >= 0.0`, and `balance_nudge <= max_nudge`.
                // Once the global upper bound falls strictly below `b_mmr - 1e-11`, no later
                // candidate in the active list can beat or tie `best`.
                let base = scores[idx];
                if let Some((_, b_mmr, _)) = best
                    && lambda.is_finite()
                    && b_mmr.is_finite()
                    && (lambda * base + max_nudge) < b_mmr - 1e-11
                {
                    break;
                }

                let aid = author_ids[idx];
                if stage <= 3 && cfg.no_consecutive_same_author && last_author == Some(aid) {
                    continue;
                }
                if stage <= 2 && author_counts[aid] >= cfg.max_per_author_per_page {
                    continue;
                }
                let tid = topic_ids[idx];
                if stage <= 1 && tid != 0 && topic_counts[tid] >= cfg.max_per_topic_per_page {
                    continue;
                }

                let balance_nudge = if candidates[idx].is_bot { delta } else { -delta };
                let upper_without_sim = lambda * base + balance_nudge;

                if let Some((_, b_mmr, _)) = best
                    && upper_without_sim.is_finite()
                    && b_mmr.is_finite()
                    && upper_without_sim < b_mmr - 1e-11
                {
                    continue;
                }

                let mut max_sim = 0.0_f64;
                let mut pruned_by_sim = false;
                let cand_vec = &prepared_vecs[idx];
                for &picked_idx in window {
                    let sim = cand_vec.cosine_sim(&prepared_vecs[picked_idx]).max(0.0);
                    if sim > max_sim {
                        max_sim = sim;
                        if let Some((_, b_mmr, _)) = best
                            && upper_without_sim.is_finite()
                            && b_mmr.is_finite()
                            && (upper_without_sim - one_minus_lambda * max_sim) < b_mmr - 1e-11
                        {
                            pruned_by_sim = true;
                            break;
                        }
                    }
                }
                if pruned_by_sim {
                    continue;
                }

                let mmr = upper_without_sim - one_minus_lambda * max_sim;

                let replace = match best {
                    None => true,
                    Some((b_idx, b_mmr, b_tie)) => {
                        if (mmr - b_mmr).abs() > 1e-12 {
                            mmr > b_mmr
                        } else {
                            let tie = cached_tie(&mut tie_cache, idx, &candidates[idx].uri, viewer_seed);
                            if (tie - b_tie).abs() > 1e-12 {
                                tie > b_tie
                            } else {
                                candidates[idx].uri < candidates[b_idx].uri
                            }
                        }
                    }
                };
                if replace {
                    let tie = cached_tie(&mut tie_cache, idx, &candidates[idx].uri, viewer_seed);
                    best = Some((idx, mmr, tie));
                }
            }

            if let Some((idx, _, _)) = best {
                chosen_idx = Some(idx);
                break;
            }
        }

        if let Some(idx) = chosen_idx {
            active_all.unlink(idx);
            if candidates[idx].is_out_of_network {
                active_oon.unlink(idx);
            }
            if candidates[idx].is_bot {
                bot_count += 1;
                remaining_bots -= 1;
            } else {
                remaining_humans -= 1;
            }
            if selected_indices.len() >= CAP_WINDOW {
                let evicted = selected_indices[selected_indices.len() - CAP_WINDOW];
                author_counts[author_ids[evicted]] -= 1;
                let ev_tid = topic_ids[evicted];
                if ev_tid != 0 {
                    topic_counts[ev_tid] -= 1;
                }
            }
            author_counts[author_ids[idx]] += 1;
            let tid = topic_ids[idx];
            if tid != 0 {
                topic_counts[tid] += 1;
            }
            selected_indices.push(idx);
        } else {
            break;
        }
    }

    let mut slots: Vec<Option<MmrCandidate>> = candidates.into_iter().map(Some).collect();
    let mut selected = Vec::with_capacity(selected_indices.len());
    for idx in selected_indices {
        if let Some(cand) = slots[idx].take() {
            selected.push(cand);
        }
    }
    selected
}

#[inline]
fn cached_tie(cache: &mut [f64], idx: usize, uri: &str, viewer_seed: u64) -> f64 {
    let existing = cache[idx];
    if !existing.is_nan() {
        return existing;
    }
    let val = splitmix64_unit(fnv1a_64(uri.as_bytes()) ^ viewer_seed);
    cache[idx] = val;
    val
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn naive_embed_text_64(text: &str) -> [f32; EMBEDDING_DIMS] {
        fn project(vec: &mut [f32; EMBEDDING_DIMS], feature: &str, weight: f32) {
            let digest = Sha256::digest(feature.as_bytes());
            let bucket =
                ((u16::from(digest[0]) | (u16::from(digest[1]) << 8)) as usize) % EMBEDDING_DIMS;
            let sign = if digest[2] & 1 == 0 { 1.0_f32 } else { -1.0_f32 };
            vec[bucket] += sign * weight;
        }
        let normalized = text.trim().to_lowercase();
        let mut vec = [0.0_f32; EMBEDDING_DIMS];
        if normalized.is_empty() {
            return vec;
        }
        for token in normalized
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|t| !t.is_empty())
        {
            project(&mut vec, &format!("tok:{token}"), 1.0);
            if token.is_ascii() && token.len() >= 3 {
                for win in token.as_bytes().windows(3) {
                    if let Ok(tri) = std::str::from_utf8(win) {
                        project(&mut vec, &format!("tri:{tri}"), 0.5);
                    }
                }
            }
        }
        let cjk_chars: Vec<char> = normalized.chars().filter(|&c| is_cjk_char(c)).collect();
        for &c in &cjk_chars {
            project(&mut vec, &format!("cjk1:{c}"), 0.6);
        }
        for win in cjk_chars.windows(2) {
            project(&mut vec, &format!("cjk2:{}{}", win[0], win[1]), 1.2);
        }
        l2_normalize(&mut vec);
        vec
    }

    fn naive_rerank_with_mmr(
        mut candidates: Vec<MmrCandidate>,
        limit: usize,
        viewer_seed: u64,
        cfg: &MmrConfig,
    ) -> Vec<MmrCandidate> {
        if limit == 0 || candidates.is_empty() {
            return Vec::new();
        }
        candidates.sort_by(|a, b| {
            sanitize_score(b.base_score)
                .total_cmp(&sanitize_score(a.base_score))
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
                .then_with(|| a.uri.cmp(&b.uri))
        });
        let lambda = cfg.mmr_lambda.clamp(0.0, 1.0);
        let stride = ((1.0 / cfg.exploration_ratio.clamp(0.01, 1.0)).round() as usize).max(3);
        let target = limit.min(candidates.len());
        let mut selected: Vec<MmrCandidate> = Vec::with_capacity(target);
        let mut used = vec![false; candidates.len()];
        let mut bot_count: usize = 0;

        for slot_idx in 0..target {
            let want_exploration = slot_idx > 0 && (slot_idx + 1).is_multiple_of(stride);
            let win_start = selected.len().saturating_sub(CAP_WINDOW);
            let mut author_counts: HashMap<&str, usize> = HashMap::new();
            let mut topic_counts: HashMap<&str, usize> = HashMap::new();
            for picked in &selected[win_start..] {
                *author_counts.entry(picked.author_did.as_str()).or_insert(0) += 1;
                if !picked.topic_key.is_empty() {
                    *topic_counts.entry(picked.topic_key.as_str()).or_insert(0) += 1;
                }
            }
            let last_author = selected.last().map(|s| s.author_did.as_str());
            let has_remaining_bot = candidates
                .iter()
                .enumerate()
                .any(|(i, c)| !used[i] && c.is_bot);
            let has_remaining_human = candidates
                .iter()
                .enumerate()
                .any(|(i, c)| !used[i] && !c.is_bot);
            let current_bot_ratio = if selected.is_empty() {
                cfg.target_bot_ratio
            } else {
                bot_count as f64 / selected.len() as f64
            };
            let mut chosen_idx: Option<usize> = None;
            let start_stage = if want_exploration { 0 } else { 1 };
            for stage in start_stage..=4 {
                let mut best: Option<(usize, f64, f64)> = None;
                for (idx, cand) in candidates.iter().enumerate() {
                    if used[idx] {
                        continue;
                    }
                    if stage == 0 && !cand.is_out_of_network {
                        continue;
                    }
                    if stage <= 3
                        && cfg.no_consecutive_same_author
                        && last_author == Some(cand.author_did.as_str())
                    {
                        continue;
                    }
                    if stage <= 2 {
                        let ac = author_counts.get(cand.author_did.as_str()).copied().unwrap_or(0);
                        if ac >= cfg.max_per_author_per_page {
                            continue;
                        }
                    }
                    if stage <= 1 && !cand.topic_key.is_empty() {
                        let tc = topic_counts.get(cand.topic_key.as_str()).copied().unwrap_or(0);
                        if tc >= cfg.max_per_topic_per_page {
                            continue;
                        }
                    }
                    let mut max_sim = 0.0_f64;
                    for picked in &selected[win_start..] {
                        let sim = cosine_similarity_64(&cand.embedding, &picked.embedding).max(0.0);
                        if sim > max_sim {
                            max_sim = sim;
                        }
                    }
                    let balance_nudge = if has_remaining_bot && has_remaining_human {
                        let delta =
                            ((cfg.target_bot_ratio - current_bot_ratio) * 0.18).clamp(-0.12, 0.12);
                        if cand.is_bot { delta } else { -delta }
                    } else {
                        0.0
                    };
                    let mmr = lambda * sanitize_score(cand.base_score)
                        - (1.0 - lambda) * max_sim
                        + balance_nudge;
                    let tie = splitmix64_unit(fnv1a_64(cand.uri.as_bytes()) ^ viewer_seed);
                    let replace = match best {
                        None => true,
                        Some((b_idx, b_mmr, b_tie)) => {
                            if (mmr - b_mmr).abs() > 1e-12 {
                                mmr > b_mmr
                            } else if (tie - b_tie).abs() > 1e-12 {
                                tie > b_tie
                            } else {
                                cand.uri < candidates[b_idx].uri
                            }
                        }
                    };
                    if replace {
                        best = Some((idx, mmr, tie));
                    }
                }
                if let Some((idx, _, _)) = best {
                    chosen_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = chosen_idx {
                used[idx] = true;
                if candidates[idx].is_bot {
                    bot_count += 1;
                }
                selected.push(candidates[idx].clone());
            } else {
                break;
            }
        }
        selected
    }

    fn make_synthetic_candidates(n: usize) -> Vec<MmrCandidate> {
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let mut emb = [0.0_f32; EMBEDDING_DIMS];
            let h = fnv1a_64(&i.to_le_bytes());
            for d in 0..EMBEDDING_DIMS {
                let u = splitmix64_unit(h.wrapping_add((d as u64).wrapping_mul(0x9e37_79b9)));
                emb[d] = (u as f32) * 2.0 - 1.0;
            }
            l2_normalize(&mut emb);
            let decay = 100.0 / (1.0 + (i as f64) * 0.08);
            let jitter = splitmix64_unit(h ^ 0x55aa) * 0.4;
            out.push(MmrCandidate {
                uri: format!("at://did:plc:user{:05}/app.bsky.feed.post/p{:06}", i % 120, i),
                cid: format!("bafy{:08}", i),
                author_did: format!("did:plc:user{:05}", i % 120),
                topic_key: if i % 7 == 0 {
                    String::new()
                } else {
                    format!("topic_{}", i % 24)
                },
                is_bot: i % 3 == 0,
                is_out_of_network: i % 4 == 0,
                base_score: decay + jitter,
                created_at_ms: 1_760_000_000_000 - (i as i64) * 1_000,
                embedding: emb,
                feed_context: None,
            });
        }
        out
    }

    #[test]
    fn embed_text_64_matches_naive_bit_for_bit() {
        let samples = [
            "",
            "   ",
            "Rust async allocator & SQLite WAL!",
            "推荐算法优化 Rust systems 2026 日本語テスト 한국어",
            "a bb ccc dddd eeeee_fffff",
            "单",
            "双字",
        ];
        for s in samples {
            let fast = embed_text_64(s);
            let orig = naive_embed_text_64(s);
            for (i, (a, b)) in fast.iter().zip(orig.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "dim {i} diverged for sample {s:?}: fast={a} orig={b}"
                );
            }
        }
    }

    #[test]
    fn rerank_with_mmr_exact_equivalence_across_edge_cases() {
        let cfg = MmrConfig::default();
        let mut cands = make_synthetic_candidates(180);
        // Inject ties, NaN, and heavy author/topic congestion to exercise all 5 relaxation stages.
        cands[5].base_score = f64::NAN;
        cands[6].base_score = f64::INFINITY;
        for c in &mut cands[10..20] {
            c.base_score = 42.0;
            c.author_did = "did:plc:congested".to_owned();
            c.topic_key = "congested_topic".to_owned();
        }
        let fast = rerank_with_mmr(cands.clone(), 120, 0xdead_beef, &cfg);
        let orig = naive_rerank_with_mmr(cands, 120, 0xdead_beef, &cfg);
        let fast_uris: Vec<&str> = fast.iter().map(|c| c.uri.as_str()).collect();
        let orig_uris: Vec<&str> = orig.iter().map(|c| c.uri.as_str()).collect();
        assert_eq!(fast_uris, orig_uris, "optimized MMR must match naive bit-for-bit");
    }

    #[test]
    fn perf_proof_rerank_with_mmr_at_least_100x_faster() {
        let cfg = MmrConfig::default();
        let cands = make_synthetic_candidates(4_000);
        let limit = 300;
        let seed = 0x1234_5678_9abc_def0;

        let t_orig = Instant::now();
        let orig = naive_rerank_with_mmr(cands.clone(), limit, seed, &cfg);
        let orig_ns = t_orig.elapsed().as_nanos().max(1);

        let t_fast = Instant::now();
        let fast = rerank_with_mmr(cands, limit, seed, &cfg);
        let fast_ns = t_fast.elapsed().as_nanos().max(1);

        let fast_uris: Vec<&str> = fast.iter().map(|c| c.uri.as_str()).collect();
        let orig_uris: Vec<&str> = orig.iter().map(|c| c.uri.as_str()).collect();
        assert_eq!(fast_uris, orig_uris, "exact mathematical equivalence required");

        let speedup = (orig_ns as f64) / (fast_ns as f64);
        eprintln!(
            "[bsky_feedgen perf proof] math::rerank_with_mmr (N=4000, K=300): naive={:.2}ms vs fast={:.2}ms -> {:.1}x speedup",
            orig_ns as f64 / 1e6,
            fast_ns as f64 / 1e6,
            speedup,
        );
        assert!(
            speedup >= 100.0,
            "expected >=100x algorithmic speedup on rerank_with_mmr, got {speedup:.1}x (orig={:.2}ms, fast={:.2}ms)",
            orig_ns as f64 / 1e6,
            fast_ns as f64 / 1e6,
        );
    }
}
