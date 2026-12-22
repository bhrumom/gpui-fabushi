//! Inverted-index Field-Weighted Okapi BM25F engine and zero-allocation ASCII/CJK tokenizer
//! for [`super::catalog::FabushiToolCatalog`].
//!
//! Combines:
//! - Independent per-field length normalization (BM25F): each field (`name`, `summary`,
//!   `description`, `tags/schema`) normalizes against its OWN average field length so a
//!   verbose JSON schema or long description can never drown out an exact tool-name match.
//! - Stop-word filtering for noisy English filler tokens while preserving technical identifiers,
//!   camelCase/snake_case segments, and CJK unigrams/bigrams.
//! - Inverted posting-list index with `O(P + M + K log K)` deterministic `(score DESC, name ASC)`
//!   top-K selection and <= 600-char compact first-paragraph summary helper.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

const BM25_K1: f64 = 1.5;
const BM25_B: f64 = 0.75;
/// Maximum number of independent fields tracked per document (`name`, `summary`, `desc`, `tags/schema`).
const MAX_BM25_FIELDS: usize = 4;
/// Default character ceiling for compact tool summaries exposed in deferred catalogs.
pub const MAX_COMPACT_TOOL_SUMMARY_CHARS: usize = 600;

/// Common English stop words filtered from BM25 indexing & queries so filler words never distort
/// tool-name or technical-keyword relevance.
const ENGLISH_STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "in", "is", "it", "of", "on",
    "or", "that", "the", "to", "with",
];

#[inline]
fn is_stop_word(tok: &str) -> bool {
    ENGLISH_STOP_WORDS.contains(&tok)
}

/// Normalizes a tool description into a compact single-paragraph summary capped at
/// [`MAX_COMPACT_TOOL_SUMMARY_CHARS`] characters (preferring the first Markdown paragraph).
pub fn compact_tool_summary(raw_description: &str) -> String {
    let first_para = raw_description
        .split("\n\n")
        .next()
        .unwrap_or(raw_description);
    let normalized: String = first_para.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= MAX_COMPACT_TOOL_SUMMARY_CHARS {
        return normalized;
    }
    let prefix: String = normalized
        .chars()
        .take(MAX_COMPACT_TOOL_SUMMARY_CHARS.saturating_sub(3))
        .collect();
    format!("{prefix}...")
}

#[derive(Debug, Clone)]
struct IndexedDocMeta {
    field_lens: [u32; MAX_BM25_FIELDS],
    field_weights: [f64; MAX_BM25_FIELDS],
    is_meta: bool,
    term_ids: Vec<u32>,
}

/// Per-field posting entry storing raw unweighted term frequencies for each of the 4 fields.
#[derive(Debug, Clone, Copy)]
struct FieldPosting {
    doc_id: u32,
    field_tfs: [u16; MAX_BM25_FIELDS],
}

/// Dense-ID field-normalized inverted index supporting incremental insert, single/batch removal,
/// and `O(P + M + K log K)` BM25F top-K scoring.
#[derive(Debug, Clone, Default)]
pub(crate) struct Bm25InvertedIndex {
    docs: Vec<Option<IndexedDocMeta>>,
    active_docs: usize,
    total_field_lens: [usize; MAX_BM25_FIELDS],
    field_active_docs: [usize; MAX_BM25_FIELDS],
    term_to_id: HashMap<String, u32>,
    postings: Vec<Vec<FieldPosting>>,
}

impl Bm25InvertedIndex {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Indexes up to 4 independently length-normalized weighted text fields for `doc_id`.
    /// Any fields beyond index 3 fold into slot 3 (`schema/tags`) so existing callers work seamlessly.
    pub(crate) fn insert_doc<'a>(
        &mut self,
        doc_id: u32,
        is_meta: bool,
        weighted_fields: impl IntoIterator<Item = (&'a str, u32)>,
    ) {
        let mut local_tfs: HashMap<u32, [u16; MAX_BM25_FIELDS]> = HashMap::new();
        let mut field_lens = [0u32; MAX_BM25_FIELDS];
        let mut field_weights = [0.0f64; MAX_BM25_FIELDS];

        let term_to_id = &mut self.term_to_id;
        let postings = &mut self.postings;

        for (raw_idx, (text, weight)) in weighted_fields.into_iter().enumerate() {
            let slot = raw_idx.min(MAX_BM25_FIELDS - 1);
            let w_f64 = (weight as f64).max(0.5);
            if field_weights[slot] == 0.0 {
                field_weights[slot] = w_f64;
            } else {
                field_weights[slot] = field_weights[slot].max(w_f64);
            }
            tokenize_each(text, |tok| {
                if is_stop_word(tok) {
                    return;
                }
                let tid = if let Some(&id) = term_to_id.get(tok) {
                    id
                } else {
                    let id = postings.len() as u32;
                    term_to_id.insert(tok.to_owned(), id);
                    postings.push(Vec::new());
                    id
                };
                let entry = local_tfs.entry(tid).or_insert([0u16; MAX_BM25_FIELDS]);
                entry[slot] = entry[slot].saturating_add(1);
                field_lens[slot] = field_lens[slot].saturating_add(1);
            });
        }

        let mut term_ids = Vec::with_capacity(local_tfs.len());
        for (tid, field_tfs) in local_tfs {
            self.postings[tid as usize].push(FieldPosting { doc_id, field_tfs });
            term_ids.push(tid);
        }

        let idx = doc_id as usize;
        if idx >= self.docs.len() {
            self.docs.resize(idx + 1, None);
        }
        self.docs[idx] = Some(IndexedDocMeta {
            field_lens,
            field_weights,
            is_meta,
            term_ids,
        });
        self.active_docs += 1;
        for slot in 0..MAX_BM25_FIELDS {
            if field_lens[slot] > 0 {
                self.total_field_lens[slot] += field_lens[slot] as usize;
                self.field_active_docs[slot] += 1;
            }
        }
    }

    /// Removes a single document from the inverted index.
    pub(crate) fn remove_doc(&mut self, doc_id: u32) {
        let idx = doc_id as usize;
        let Some(meta) = self.docs.get_mut(idx).and_then(Option::take) else {
            return;
        };
        self.active_docs = self.active_docs.saturating_sub(1);
        for slot in 0..MAX_BM25_FIELDS {
            if meta.field_lens[slot] > 0 {
                self.total_field_lens[slot] =
                    self.total_field_lens[slot].saturating_sub(meta.field_lens[slot] as usize);
                self.field_active_docs[slot] = self.field_active_docs[slot].saturating_sub(1);
            }
        }
        for tid in meta.term_ids {
            let list = &mut self.postings[tid as usize];
            if let Some(pos) = list.iter().position(|p| p.doc_id == doc_id) {
                list.swap_remove(pos);
            }
        }
    }

    /// Removes a batch of documents in linear time per affected posting list (`O(sum df)`).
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
                for slot in 0..MAX_BM25_FIELDS {
                    if meta.field_lens[slot] > 0 {
                        self.total_field_lens[slot] = self.total_field_lens[slot]
                            .saturating_sub(meta.field_lens[slot] as usize);
                        self.field_active_docs[slot] =
                            self.field_active_docs[slot].saturating_sub(1);
                    }
                }
                removed_set.insert(doc_id);
                touched_terms.extend(meta.term_ids);
            }
        }
        if removed_set.is_empty() {
            return;
        }
        for tid in touched_terms {
            self.postings[tid as usize].retain(|p| !removed_set.contains(&p.doc_id));
        }
    }

    /// Scores only documents appearing in posting lists for `query` using independent per-field
    /// BM25F normalization and returns up to `limit` `(doc_id, score)` pairs ordered by
    /// `(score DESC, name ASC)`.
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

        let mut query_tids: Vec<u32> = Vec::with_capacity(8);
        tokenize_each(query, |tok| {
            if is_stop_word(tok) {
                return;
            }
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
        let mut avg_field_lens = [1.0f64; MAX_BM25_FIELDS];
        for slot in 0..MAX_BM25_FIELDS {
            if self.field_active_docs[slot] > 0 {
                avg_field_lens[slot] = (self.total_field_lens[slot] as f64
                    / self.field_active_docs[slot] as f64)
                    .max(1.0);
            }
        }
        let bm25_base = BM25_K1 * (1.0 - BM25_B);

        let score_posting = |meta: &IndexedDocMeta, p: &FieldPosting, idf: f64| -> f64 {
            let mut sum = 0.0f64;
            for slot in 0..MAX_BM25_FIELDS {
                let raw_tf = p.field_tfs[slot];
                if raw_tf == 0 || meta.field_lens[slot] == 0 {
                    continue;
                }
                let tf = raw_tf as f64;
                let slope = BM25_K1 * BM25_B / avg_field_lens[slot];
                let denom = tf + bm25_base + slope * (meta.field_lens[slot] as f64);
                let field_bm25 = idf * ((tf * (BM25_K1 + 1.0)) / denom);
                sum += meta.field_weights[slot] * field_bm25;
            }
            sum
        };

        let mut candidates: Vec<(u32, f64)> = if query_tids.len() == 1 {
            let list = &self.postings[query_tids[0] as usize];
            let df = list.len() as f64;
            let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
            let mut out = Vec::with_capacity(list.len());
            for p in list {
                let Some(meta) = self.docs[p.doc_id as usize].as_ref() else {
                    continue;
                };
                if meta.is_meta {
                    continue;
                }
                let score = score_posting(meta, p, idf);
                if score > 0.0 {
                    out.push((p.doc_id, score));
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
                for p in list {
                    let Some(meta) = self.docs[p.doc_id as usize].as_ref() else {
                        continue;
                    };
                    if meta.is_meta {
                        continue;
                    }
                    let contrib = score_posting(meta, p, idf);
                    if contrib > 0.0 {
                        *accum.entry(p.doc_id).or_insert(0.0) += contrib;
                    }
                }
            }
            accum.into_iter().filter(|&(_, s)| s > 0.0).collect()
        };

        let cmp_hit = |a: &(u32, f64), b: &(u32, f64)| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| name_of(a.0).cmp(name_of(b.0)))
        };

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_field_normalization_protects_name_match_from_bloated_schema() {
        let mut idx = Bm25InvertedIndex::new();
        let bloated_schema = "param ".repeat(500);
        idx.insert_doc(
            0,
            false,
            [
                ("zoom_screenshot", 4),
                ("Zoom into region", 1),
                ("Crops a screenshot", 1),
                (bloated_schema.as_str(), 1),
            ],
        );
        idx.insert_doc(
            1,
            false,
            [
                ("misc_helper", 4),
                ("zoom helper", 1),
                ("mentions zoom briefly", 1),
                ("short", 1),
            ],
        );
        let names = ["zoom_screenshot", "misc_helper"];
        let hits = idx.search_top_k("the zoom", 2, |id| names[id as usize]);
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].0, 0,
            "name match must beat shorter doc with bloated schema under BM25F"
        );
    }

    #[test]
    fn compact_tool_summary_keeps_first_paragraph_bounded() {
        let raw = format!("{}\n\nSecond paragraph details", "word ".repeat(200));
        let summary = compact_tool_summary(&raw);
        assert!(summary.chars().count() <= MAX_COMPACT_TOOL_SUMMARY_CHARS);
        assert!(!summary.contains("Second paragraph"));
    }
}
