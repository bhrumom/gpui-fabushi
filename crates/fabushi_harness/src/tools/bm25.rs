//! Inverted-index Okapi BM25 engine and zero-allocation ASCII/CJK tokenizer for
//! [`super::catalog::FabushiToolCatalog`].
//!
//! Replaces `O(D * Q)` full-catalog document scanning with an inverted posting-list
//! index (`term_id -> Vec<(doc_id, weighted_tf)>`) and `O(M + K log K)` top-K selection.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;

#[derive(Debug, Clone)]
struct IndexedDocMeta {
    doc_len: u32,
    is_meta: bool,
    term_ids: Vec<u32>,
}

/// Dense-ID inverted index supporting incremental insert, single/batch removal,
/// and `O(P + M + K log K)` Okapi BM25 top-K scoring.
#[derive(Debug, Clone, Default)]
pub(crate) struct Bm25InvertedIndex {
    docs: Vec<Option<IndexedDocMeta>>,
    active_docs: usize,
    total_doc_len: usize,
    term_to_id: HashMap<String, u32>,
    postings: Vec<Vec<(u32, u32)>>,
}

impl Bm25InvertedIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Indexes weighted text fields for `doc_id`.
    pub(crate) fn insert_doc<'a>(
        &mut self,
        doc_id: u32,
        is_meta: bool,
        weighted_fields: impl IntoIterator<Item = (&'a str, u32)>,
    ) {
        let mut local_tfs: HashMap<u32, u32> = HashMap::new();
        let mut doc_len = 0u32;

        // Avoid borrowing `self` across closure by interning into `term_to_id`/`postings`.
        let term_to_id = &mut self.term_to_id;
        let postings = &mut self.postings;

        for (text, weight) in weighted_fields {
            tokenize_each(text, |tok| {
                let tid = if let Some(&id) = term_to_id.get(tok) {
                    id
                } else {
                    let id = postings.len() as u32;
                    term_to_id.insert(tok.to_owned(), id);
                    postings.push(Vec::new());
                    id
                };
                *local_tfs.entry(tid).or_insert(0) += weight;
                doc_len = doc_len.saturating_add(weight);
            });
        }

        let mut term_ids = Vec::with_capacity(local_tfs.len());
        for (tid, tf) in local_tfs {
            self.postings[tid as usize].push((doc_id, tf));
            term_ids.push(tid);
        }

        let idx = doc_id as usize;
        if idx >= self.docs.len() {
            self.docs.resize(idx + 1, None);
        }
        self.docs[idx] = Some(IndexedDocMeta {
            doc_len,
            is_meta,
            term_ids,
        });
        self.active_docs += 1;
        self.total_doc_len += doc_len as usize;
    }

    /// Removes a single document from the inverted index.
    pub(crate) fn remove_doc(&mut self, doc_id: u32) {
        let idx = doc_id as usize;
        let Some(meta) = self.docs.get_mut(idx).and_then(Option::take) else {
            return;
        };
        self.active_docs = self.active_docs.saturating_sub(1);
        self.total_doc_len = self.total_doc_len.saturating_sub(meta.doc_len as usize);
        for tid in meta.term_ids {
            let list = &mut self.postings[tid as usize];
            if let Some(pos) = list.iter().position(|&(d, _)| d == doc_id) {
                list.swap_remove(pos);
            }
        }
    }

    /// Removes a batch of documents in linear time per affected posting list (`O(sum df)`),
    /// avoiding `O(K^2)` repeated removals when unregistering an entire MCP server.
    pub(crate) fn remove_docs_batch(&mut self, doc_ids: &[u32]) {
        if doc_ids.is_empty() {
            return;
        }
        if doc_ids.len() == 1 {
            self.remove_doc(doc_ids[0]);
            return;
        }
        let mut removed_set = HashSet::with_capacity(doc_ids.len());
        let mut touched_terms = HashSet::new();
        for &doc_id in doc_ids {
            let idx = doc_id as usize;
            if let Some(meta) = self.docs.get_mut(idx).and_then(Option::take) {
                self.active_docs = self.active_docs.saturating_sub(1);
                self.total_doc_len = self.total_doc_len.saturating_sub(meta.doc_len as usize);
                removed_set.insert(doc_id);
                touched_terms.extend(meta.term_ids);
            }
        }
        if removed_set.is_empty() {
            return;
        }
        for tid in touched_terms {
            self.postings[tid as usize].retain(|&(d, _)| !removed_set.contains(&d));
        }
    }

    /// Scores only documents appearing in posting lists for `query` and returns up to
    /// `limit` `(doc_id, score)` pairs ordered by `(score DESC, name ASC)`.
    pub(crate) fn search_top_k<'a, F>(
        &self,
        query: &str,
        limit: usize,
        name_of: F,
    ) -> Vec<(u32, f64)>
    where
        F: Fn(u32) -> &'a str,
    {
        if limit == 0 || self.active_docs == 0 {
            return Vec::new();
        }

        // Deduplicate query term IDs with zero per-token String allocations.
        let mut query_tids: Vec<u32> = Vec::with_capacity(8);
        tokenize_each(query, |tok| {
            if let Some(&tid) = self.term_to_id.get(tok) {
                if !self.postings[tid as usize].is_empty() {
                    query_tids.push(tid);
                }
            }
        });
        if query_tids.is_empty() {
            return Vec::new();
        }
        query_tids.sort_unstable();
        query_tids.dedup();

        let n_docs = self.active_docs as f64;
        let avg_dl = (self.total_doc_len as f64 / n_docs).max(1.0);
        let bm25_base = BM25_K1 * (1.0 - BM25_B);
        let bm25_slope = BM25_K1 * BM25_B / avg_dl;

        let mut candidates: Vec<(u32, f64)> = if query_tids.len() == 1 {
            // Single-term fast path: postings contain unique doc_ids, so no accumulator map needed.
            let list = &self.postings[query_tids[0] as usize];
            let df = list.len() as f64;
            let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
            let mut out = Vec::with_capacity(list.len());
            for &(doc_id, tf_raw) in list {
                let Some(meta) = self.docs[doc_id as usize].as_ref() else {
                    continue;
                };
                if meta.is_meta {
                    continue;
                }
                let tf = tf_raw as f64;
                let denom = tf + bm25_base + bm25_slope * (meta.doc_len as f64);
                let score = idf * ((tf * (BM25_K1 + 1.0)) / denom);
                if score > 0.0 {
                    out.push((doc_id, score));
                }
            }
            out
        } else {
            let est_postings: usize = query_tids
                .iter()
                .map(|&tid| self.postings[tid as usize].len())
                .sum();
            let mut accum: HashMap<u32, f64> =
                HashMap::with_capacity(est_postings.min(self.active_docs));
            for &tid in &query_tids {
                let list = &self.postings[tid as usize];
                let df = list.len() as f64;
                let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                for &(doc_id, tf_raw) in list {
                    let Some(meta) = self.docs[doc_id as usize].as_ref() else {
                        continue;
                    };
                    if meta.is_meta {
                        continue;
                    }
                    let tf = tf_raw as f64;
                    let denom = tf + bm25_base + bm25_slope * (meta.doc_len as f64);
                    let contrib = idf * ((tf * (BM25_K1 + 1.0)) / denom);
                    *accum.entry(doc_id).or_insert(0.0) += contrib;
                }
            }
            accum.into_iter().filter(|&(_, s)| s > 0.0).collect()
        };

        let cmp_hit = |a: &(u32, f64), b: &(u32, f64)| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| name_of(a.0).cmp(name_of(b.0)))
        };

        // O(M) selection + O(K log K) sort of only the top-K winners.
        if candidates.len() > limit {
            candidates.select_nth_unstable_by(limit, cmp_hit);
            candidates.truncate(limit);
        }
        candidates.sort_by(cmp_hit);
        candidates
    }
}

/// Streams lowercase ASCII tokens (splitting `snake_case`, `kebab-case`, `camelCase`)
/// and CJK unigrams/bigrams to `emit` without allocating per-token heap `String`s.
pub(crate) fn tokenize_each(text: &str, mut emit: impl FnMut(&str)) {
    let mut ascii_orig = String::new();
    let mut ascii_lower = String::new();
    let mut cjk_run: Vec<char> = Vec::new();
    let mut utf8_buf = [0u8; 8];

    let flush_ascii = |orig: &mut String, lower: &mut String, emit: &mut dyn FnMut(&str)| {
        if orig.is_empty() {
            return;
        }
        lower.clear();
        lower.push_str(orig);
        lower.make_ascii_lowercase();
        emit(lower.as_str());

        // Split camelCase segments directly on ASCII byte slices (zero heap allocation).
        let bytes = orig.as_bytes();
        let mut seg_start = 0usize;
        for i in 1..bytes.len() {
            if bytes[i].is_ascii_uppercase() && bytes[i - 1].is_ascii_lowercase() && i > seg_start {
                emit(&lower[seg_start..i]);
                seg_start = i;
            }
        }
        if seg_start > 0 && seg_start < bytes.len() {
            emit(&lower[seg_start..]);
        }
        orig.clear();
    };

    let flush_cjk = |run: &mut Vec<char>, buf: &mut [u8; 8], emit: &mut dyn FnMut(&str)| {
        if run.is_empty() {
            return;
        }
        for &c in run.iter() {
            let s = c.encode_utf8(&mut buf[..4]);
            emit(s);
        }
        for pair in run.windows(2) {
            let len0 = pair[0].encode_utf8(&mut buf[..4]).len();
            let len1 = pair[1].encode_utf8(&mut buf[len0..len0 + 4]).len();
            if let Ok(bigram) = std::str::from_utf8(&buf[..len0 + len1]) {
                emit(bigram);
            }
        }
        run.clear();
    };

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk(&mut cjk_run, &mut utf8_buf, &mut emit);
            ascii_orig.push(ch);
        } else if is_cjk(ch) {
            flush_ascii(&mut ascii_orig, &mut ascii_lower, &mut emit);
            cjk_run.push(ch);
        } else {
            flush_ascii(&mut ascii_orig, &mut ascii_lower, &mut emit);
            flush_cjk(&mut cjk_run, &mut utf8_buf, &mut emit);
        }
    }
    flush_ascii(&mut ascii_orig, &mut ascii_lower, &mut emit);
    flush_cjk(&mut cjk_run, &mut utf8_buf, &mut emit);
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}
