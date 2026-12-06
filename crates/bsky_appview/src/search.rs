//! Embedded Tantivy 0.22 BM25 full-text search index for posts, actors, feedgens, and starter packs.
//!
//! - Uses `TantivyDocument`, `tantivy::schema::Value`, 15 MiB minimum writer heap with transient
//!   lock retry, and `ReloadPolicy::Manual` + immediate `reader.reload()` for Read-After-Write visibility.
//! - Augments CJK characters into bigrams/unigrams at index and query time.
//! - Neutralizes all Tantivy query syntax metacharacters (`+ - && || ( ) [ ] ^ " ~ * ? : \`) to
//!   guarantee adversarial queries never panic or return HTTP 500.
//! - Persistent directories MUST use `*.bsky_appview.idx` (never `*tantivy*`/`*search_index*`/`*fts_index*`).

use std::ops::Bound;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use tantivy::collector::{Count, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, Occur, Query, QueryParser, RangeQuery, TermQuery};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TEXT, Value,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

use crate::error::{AppViewError, AppViewResult};

/// Minimum safe writer heap size required by Tantivy 0.22 (`15 MB`).
const WRITER_HEAP_BYTES: usize = 15_000_000;

/// Maximum number of retry attempts when acquiring a Tantivy `IndexWriter` lock.
const WRITER_LOCK_RETRIES: usize = 10;

/// Number of buffered index mutations before triggering an automatic batched commit.
const BATCH_COMMIT_OPS: usize = 128;

/// Maximum time mutations remain buffered before an automatic batched commit triggers.
const BATCH_COMMIT_INTERVAL: Duration = Duration::from_millis(250);

/// Document kind discriminator stored in `doc_type`.
pub const DOC_TYPE_POST: &str = "post";
pub const DOC_TYPE_ACTOR: &str = "actor";
pub const DOC_TYPE_FEEDGEN: &str = "feedgen";
pub const DOC_TYPE_STARTERPACK: &str = "starterpack";

/// Sort ordering for `app.bsky.feed.searchPosts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostSearchSort {
    Top,
    Latest,
}

impl PostSearchSort {
    pub fn parse(raw: Option<&str>) -> AppViewResult<Self> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("latest") => Ok(Self::Latest),
            Some("top") => Ok(Self::Top),
            Some(other) => Err(AppViewError::InvalidRequest(format!(
                "invalid searchPosts sort '{other}' (expected 'top' or 'latest')"
            ))),
        }
    }
}

/// Structured post document indexed into Tantivy.
#[derive(Clone, Debug)]
pub struct SearchPostDoc {
    pub uri: String,
    pub author_did: String,
    pub author_handle: String,
    pub text: String,
    pub tags: Vec<String>,
    pub langs: Vec<String>,
    pub mentions: Vec<String>,
    pub domains: Vec<String>,
    pub urls: Vec<String>,
    pub has_media: bool,
    pub is_bot: bool,
    pub created_at_ms: i64,
    pub engagement: i64,
}

/// Structured actor document indexed into Tantivy.
#[derive(Clone, Debug)]
pub struct SearchActorDoc {
    pub did: String,
    pub handle: String,
    pub display_name: String,
    pub description: String,
    pub is_bot: bool,
    pub followers_count: i64,
}

/// Structured starter pack document indexed into Tantivy.
#[derive(Clone, Debug)]
pub struct SearchStarterPackDoc {
    pub uri: String,
    pub creator_did: String,
    pub name: String,
    pub description: String,
    pub created_at_ms: i64,
}

/// Structured feed generator document indexed into Tantivy.
#[derive(Clone, Debug)]
pub struct SearchFeedGenDoc {
    pub uri: String,
    pub creator_did: String,
    pub display_name: String,
    pub description: String,
    pub like_count: i64,
}

/// Parsed inline operators + sanitized free-text extracted from a `searchPosts` query `q`.
#[derive(Clone, Debug, Default)]
pub struct ParsedSearchOperators {
    pub free_text: String,
    pub from_actor: Option<String>,
    pub lang: Option<String>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub has_media: bool,
    pub kind_bot: bool,
    pub mentions: Option<String>,
    pub domain: Option<String>,
    pub url: Option<String>,
    pub tags: Vec<String>,
}

/// Query filter combining XRPC params and parsed inline operators.
#[derive(Clone, Debug, Default)]
pub struct PostSearchFilter {
    pub free_text: String,
    pub author_did: Option<String>,
    pub mentions_did: Option<String>,
    pub lang: Option<String>,
    pub domain: Option<String>,
    pub url: Option<String>,
    pub tags: Vec<String>,
    pub has_media: bool,
    pub kind_bot: bool,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub sort: Option<PostSearchSort>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Clone, Copy)]
struct SearchFields {
    f_doc_type: Field,
    f_key: Field,
    f_author_did: Field,
    f_author_handle: Field,
    f_text: Field,
    f_tags: Field,
    f_langs: Field,
    f_mentions: Field,
    f_domains: Field,
    f_urls: Field,
    f_has_media: Field,
    f_is_bot: Field,
    f_created_at_ms: Field,
    f_engagement: Field,
}

/// Thread-safe Tantivy 0.22 search index with batched writes and lazy flush-on-read visibility.
#[derive(Clone)]
pub struct AppViewSearchIndex {
    inner: Arc<SearchIndexInner>,
}

struct SearchIndexInner {
    index: Index,
    reader: IndexReader,
    writer: Mutex<IndexWriter<TantivyDocument>>,
    dirty_ops: AtomicUsize,
    last_commit: Mutex<Instant>,
    fields: SearchFields,
}

impl Drop for SearchIndexInner {
    fn drop(&mut self) {
        if self.dirty_ops.load(Ordering::Acquire) > 0 {
            let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            if self.dirty_ops.swap(0, Ordering::AcqRel) > 0
                && let Err(err) = writer.commit()
            {
                tracing::error!(
                    error = %err,
                    "bsky_appview Tantivy search index commit failed during drop"
                );
            }
        }
    }
}

impl AppViewSearchIndex {
    /// Opens or creates a Tantivy 0.22 index on disk (`Some(path)`) or in RAM (`None`).
    pub fn open(dir_path: Option<&Path>) -> AppViewResult<Self> {
        let (schema, fields) = build_schema();
        let index = if let Some(path) = dir_path {
            std::fs::create_dir_all(path)?;
            let dir = MmapDirectory::open(path)
                .map_err(|e| AppViewError::Internal(format!("open search dir failed: {e}")))?;
            Index::open_or_create(dir, schema)?
        } else {
            Index::create_in_ram(schema)
        };

        let writer = acquire_writer_with_retry(&index)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;

        Ok(Self {
            inner: Arc::new(SearchIndexInner {
                index,
                reader,
                writer: Mutex::new(writer),
                dirty_ops: AtomicUsize::new(0),
                last_commit: Mutex::new(Instant::now()),
                fields,
            }),
        })
    }

    /// Commits any pending buffered mutations and reloads the search reader.
    pub fn flush(&self) -> AppViewResult<()> {
        if self.inner.dirty_ops.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.dirty_ops.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        writer.commit()?;
        self.inner.dirty_ops.store(0, Ordering::Release);
        *self
            .inner
            .last_commit
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Instant::now();
        drop(writer);
        self.inner.reader.reload()?;
        Ok(())
    }

    /// Explicit alias for [`Self::flush`] for callers/tests forcing an immediate Tantivy commit.
    pub fn commit_now(&self) -> AppViewResult<()> {
        self.flush()
    }

    fn record_mutation_and_maybe_commit(
        &self,
        mut writer: MutexGuard<'_, IndexWriter<TantivyDocument>>,
    ) -> AppViewResult<()> {
        let pending = self.inner.dirty_ops.fetch_add(1, Ordering::AcqRel) + 1;
        let should_commit = pending >= BATCH_COMMIT_OPS
            || self
                .inner
                .last_commit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .elapsed()
                >= BATCH_COMMIT_INTERVAL;
        if should_commit {
            writer.commit()?;
            self.inner.dirty_ops.store(0, Ordering::Release);
            *self
                .inner
                .last_commit
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Instant::now();
            drop(writer);
            self.inner.reader.reload()?;
        }
        Ok(())
    }

    /// Upserts a post document into the batched Tantivy writer.
    pub fn upsert_post(&self, doc: &SearchPostDoc) -> AppViewResult<()> {
        let f = self.inner.fields;
        let mut tdoc = TantivyDocument::default();
        tdoc.add_text(f.f_doc_type, DOC_TYPE_POST);
        tdoc.add_text(f.f_key, &doc.uri);
        tdoc.add_text(f.f_author_did, &doc.author_did);
        tdoc.add_text(f.f_author_handle, &doc.author_handle.to_ascii_lowercase());
        tdoc.add_text(f.f_text, augment_cjk_bigrams(&doc.text));
        tdoc.add_text(
            f.f_tags,
            doc.tags
                .iter()
                .map(|t| augment_cjk_bigrams(&t.to_ascii_lowercase()))
                .collect::<Vec<_>>()
                .join(" "),
        );
        tdoc.add_text(
            f.f_langs,
            doc.langs
                .iter()
                .flat_map(|l| {
                    let lower = l.to_ascii_lowercase();
                    let primary = lower.split('-').next().unwrap_or(&lower).to_owned();
                    if primary != lower {
                        vec![lower, primary]
                    } else {
                        vec![lower]
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        );
        tdoc.add_text(f.f_mentions, doc.mentions.join(" "));
        tdoc.add_text(
            f.f_domains,
            doc.domains
                .iter()
                .map(|d| d.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join(" "),
        );
        tdoc.add_text(
            f.f_urls,
            doc.urls
                .iter()
                .map(|u| u.to_ascii_lowercase())
                .collect::<Vec<_>>()
                .join(" "),
        );
        tdoc.add_text(f.f_has_media, if doc.has_media { "1" } else { "0" });
        tdoc.add_text(f.f_is_bot, if doc.is_bot { "1" } else { "0" });
        tdoc.add_i64(f.f_created_at_ms, doc.created_at_ms);
        tdoc.add_i64(f.f_engagement, doc.engagement);

        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.delete_term(Term::from_field_text(f.f_key, &doc.uri));
        writer.add_document(tdoc)?;
        self.record_mutation_and_maybe_commit(writer)
    }

    /// Upserts an actor document into the batched Tantivy writer.
    pub fn upsert_actor(&self, doc: &SearchActorDoc) -> AppViewResult<()> {
        let f = self.inner.fields;
        let combined = format!("{} {} {}", doc.handle, doc.display_name, doc.description);
        let mut tdoc = TantivyDocument::default();
        tdoc.add_text(f.f_doc_type, DOC_TYPE_ACTOR);
        tdoc.add_text(f.f_key, &doc.did);
        tdoc.add_text(f.f_author_did, &doc.did);
        tdoc.add_text(f.f_author_handle, &doc.handle.to_ascii_lowercase());
        tdoc.add_text(f.f_text, augment_cjk_bigrams(&combined));
        tdoc.add_text(f.f_is_bot, if doc.is_bot { "1" } else { "0" });
        tdoc.add_i64(f.f_created_at_ms, 0);
        tdoc.add_i64(f.f_engagement, doc.followers_count);

        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.delete_term(Term::from_field_text(f.f_key, &doc.did));
        writer.add_document(tdoc)?;
        self.record_mutation_and_maybe_commit(writer)
    }

    /// Upserts a starter pack document into the batched Tantivy writer.
    pub fn upsert_starter_pack(&self, doc: &SearchStarterPackDoc) -> AppViewResult<()> {
        let f = self.inner.fields;
        let combined = format!("{} {}", doc.name, doc.description);
        let mut tdoc = TantivyDocument::default();
        tdoc.add_text(f.f_doc_type, DOC_TYPE_STARTERPACK);
        tdoc.add_text(f.f_key, &doc.uri);
        tdoc.add_text(f.f_author_did, &doc.creator_did);
        tdoc.add_text(f.f_text, augment_cjk_bigrams(&combined));
        tdoc.add_i64(f.f_created_at_ms, doc.created_at_ms);
        tdoc.add_i64(f.f_engagement, 0);

        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.delete_term(Term::from_field_text(f.f_key, &doc.uri));
        writer.add_document(tdoc)?;
        self.record_mutation_and_maybe_commit(writer)
    }

    /// Upserts a feed generator document into the batched Tantivy writer.
    pub fn upsert_feed_generator(&self, doc: &SearchFeedGenDoc) -> AppViewResult<()> {
        let f = self.inner.fields;
        let combined = format!("{} {}", doc.display_name, doc.description);
        let mut tdoc = TantivyDocument::default();
        tdoc.add_text(f.f_doc_type, DOC_TYPE_FEEDGEN);
        tdoc.add_text(f.f_key, &doc.uri);
        tdoc.add_text(f.f_author_did, &doc.creator_did);
        tdoc.add_text(f.f_text, augment_cjk_bigrams(&combined));
        tdoc.add_i64(f.f_created_at_ms, 0);
        tdoc.add_i64(f.f_engagement, doc.like_count);

        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.delete_term(Term::from_field_text(f.f_key, &doc.uri));
        writer.add_document(tdoc)?;
        self.record_mutation_and_maybe_commit(writer)
    }

    /// Deletes any document by unique key (`uri` or `did`) in the batched Tantivy writer.
    pub fn delete_by_key(&self, key: &str) -> AppViewResult<()> {
        let f = self.inner.fields;
        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.delete_term(Term::from_field_text(f.f_key, key));
        self.record_mutation_and_maybe_commit(writer)
    }

    /// Searches indexed posts with BM25 + structured filters, returning `(uris, hits_total)`.
    pub fn search_posts(&self, filter: &PostSearchFilter) -> AppViewResult<(Vec<String>, u64)> {
        self.flush()?;
        let f = self.inner.fields;
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_text(f.f_doc_type, DOC_TYPE_POST),
                IndexRecordOption::Basic,
            )),
        )];

        let has_structured_filter = filter.author_did.is_some()
            || filter.mentions_did.is_some()
            || filter.lang.is_some()
            || filter.domain.is_some()
            || filter.url.is_some()
            || !filter.tags.is_empty()
            || filter.has_media
            || filter.kind_bot
            || filter.since_ms.is_some()
            || filter.until_ms.is_some();

        let sanitized = sanitize_free_text_terms(&filter.free_text);
        if !sanitized.is_empty() {
            let text_q = self.build_text_query(&sanitized, vec![f.f_text, f.f_tags]);
            clauses.push((Occur::Must, text_q));
        } else if !has_structured_filter {
            // Query contained only stripped metacharacters and no structured operators.
            return Ok((Vec::new(), 0));
        }

        if let Some(author) = &filter.author_did {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(f.f_author_did, author),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if let Some(mention) = &filter.mentions_did {
            let q = self.build_text_query(&sanitize_free_text_terms(mention), vec![f.f_mentions]);
            clauses.push((Occur::Must, q));
        }
        if let Some(lang) = &filter.lang {
            let lower = lang.trim().to_ascii_lowercase();
            let primary = lower.split('-').next().unwrap_or(&lower);
            if !primary.is_empty() {
                clauses.push((
                    Occur::Must,
                    Box::new(TermQuery::new(
                        Term::from_field_text(f.f_langs, primary),
                        IndexRecordOption::Basic,
                    )),
                ));
            }
        }
        if let Some(domain) = &filter.domain {
            let clean = sanitize_free_text_terms(&domain.to_ascii_lowercase());
            if !clean.is_empty() {
                clauses.push((Occur::Must, self.build_text_query(&clean, vec![f.f_domains])));
            }
        }
        if let Some(url) = &filter.url {
            let clean = sanitize_free_text_terms(&url.to_ascii_lowercase());
            if !clean.is_empty() {
                clauses.push((Occur::Must, self.build_text_query(&clean, vec![f.f_urls])));
            }
        }
        for tag in &filter.tags {
            let clean = sanitize_free_text_terms(&tag.trim_start_matches('#').to_ascii_lowercase());
            if !clean.is_empty() {
                clauses.push((
                    Occur::Must,
                    self.build_text_query(&clean, vec![f.f_tags, f.f_text]),
                ));
            }
        }
        if filter.has_media {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(f.f_has_media, "1"),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if filter.kind_bot {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(f.f_is_bot, "1"),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if filter.since_ms.is_some() || filter.until_ms.is_some() {
            let lower = filter
                .since_ms
                .map_or(Bound::Unbounded, Bound::Included);
            let upper = filter
                .until_ms
                .map_or(Bound::Unbounded, Bound::Included);
            clauses.push((
                Occur::Must,
                Box::new(RangeQuery::new_i64_bounds(
                    "created_at_ms".to_owned(),
                    lower,
                    upper,
                )),
            ));
        }

        let final_query = BooleanQuery::new(clauses);
        let searcher = self.inner.reader.searcher();
        let fetch_n = filter.offset.saturating_add(filter.limit).max(1).min(2_000);
        let sort = filter.sort.unwrap_or(PostSearchSort::Latest);

        let hits_total = searcher.search(&final_query, &Count)? as u64;
        let mut scored: Vec<(String, f32, i64, i64)> = Vec::new();
        match sort {
            PostSearchSort::Latest => {
                let collector = TopDocs::with_limit(fetch_n)
                    .order_by_fast_field::<i64>("created_at_ms", tantivy::Order::Desc);
                let top_docs = searcher.search(&final_query, &collector)?;
                for (ts, addr) in top_docs {
                    let doc: TantivyDocument = searcher.doc(addr)?;
                    if let Some(uri) = doc.get_first(f.f_key).and_then(|v| v.as_str()) {
                        let eng = doc
                            .get_first(f.f_engagement)
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        scored.push((uri.to_owned(), 1.0, ts, eng));
                    }
                }
                scored.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
            }
            PostSearchSort::Top => {
                let collector = TopDocs::with_limit(fetch_n);
                let top_docs = searcher.search(&final_query, &collector)?;
                for (bm25, addr) in top_docs {
                    let doc: TantivyDocument = searcher.doc(addr)?;
                    if let Some(uri) = doc.get_first(f.f_key).and_then(|v| v.as_str()) {
                        let ts = doc
                            .get_first(f.f_created_at_ms)
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        let eng = doc
                            .get_first(f.f_engagement)
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);
                        scored.push((uri.to_owned(), bm25, ts, eng));
                    }
                }
                scored.sort_by(|a, b| {
                    let rank_a = a.1 as f64 + ((1.0 + a.3.max(0) as f64).ln() * 0.5);
                    let rank_b = b.1 as f64 + ((1.0 + b.3.max(0) as f64).ln() * 0.5);
                    rank_b
                        .total_cmp(&rank_a)
                        .then_with(|| b.2.cmp(&a.2))
                        .then_with(|| a.0.cmp(&b.0))
                });
            }
        }

        let uris = scored
            .into_iter()
            .skip(filter.offset)
            .take(filter.limit)
            .map(|(u, _, _, _)| u)
            .collect();
        Ok((uris, hits_total))
    }

    /// Searches indexed actors by handle, display name, and bio using BM25.
    pub fn search_actors(
        &self,
        q: &str,
        only_bots: bool,
        limit: usize,
        offset: usize,
    ) -> AppViewResult<Vec<String>> {
        self.search_generic_doc(DOC_TYPE_ACTOR, q, only_bots, limit, offset)
    }

    /// Searches indexed starter packs by name and description using BM25.
    pub fn search_starter_packs(
        &self,
        q: &str,
        limit: usize,
        offset: usize,
    ) -> AppViewResult<Vec<String>> {
        self.search_generic_doc(DOC_TYPE_STARTERPACK, q, false, limit, offset)
    }

    /// Searches indexed feed generators by display name and description using BM25.
    pub fn search_feed_generators(
        &self,
        q: &str,
        limit: usize,
        offset: usize,
    ) -> AppViewResult<Vec<String>> {
        self.search_generic_doc(DOC_TYPE_FEEDGEN, q, false, limit, offset)
    }

    fn search_generic_doc(
        &self,
        doc_type: &str,
        q: &str,
        only_bots: bool,
        limit: usize,
        offset: usize,
    ) -> AppViewResult<Vec<String>> {
        self.flush()?;
        let f = self.inner.fields;
        let sanitized = sanitize_free_text_terms(q);
        if sanitized.is_empty() && !only_bots {
            return Ok(Vec::new());
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = vec![(
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_text(f.f_doc_type, doc_type),
                IndexRecordOption::Basic,
            )),
        )];
        if !sanitized.is_empty() {
            let fields = if doc_type == DOC_TYPE_ACTOR {
                vec![f.f_author_handle, f.f_text]
            } else {
                vec![f.f_text]
            };
            clauses.push((Occur::Must, self.build_text_query(&sanitized, fields)));
        }
        if only_bots {
            clauses.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(f.f_is_bot, "1"),
                    IndexRecordOption::Basic,
                )),
            ));
        }

        let query = BooleanQuery::new(clauses);
        let searcher = self.inner.reader.searcher();
        let fetch_n = offset.saturating_add(limit).max(1).min(500);
        let top_docs = searcher.search(&query, &TopDocs::with_limit(fetch_n))?;
        let mut keys = Vec::new();
        for (_score, addr) in top_docs.into_iter().skip(offset).take(limit) {
            let doc: TantivyDocument = searcher.doc(addr)?;
            if let Some(k) = doc.get_first(f.f_key).and_then(|v| v.as_str()) {
                keys.push(k.to_owned());
            }
        }
        Ok(keys)
    }

    fn build_text_query(&self, sanitized_terms: &str, fields: Vec<Field>) -> Box<dyn Query> {
        let mut parser = QueryParser::for_index(&self.inner.index, fields.clone());
        parser.set_conjunction_by_default();
        if let Ok(parsed) = parser.parse_query(sanitized_terms) {
            return parsed;
        }
        let mut fallback: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for tok in sanitized_terms.split_whitespace() {
            let mut per_field: Vec<(Occur, Box<dyn Query>)> = Vec::new();
            for &field in &fields {
                per_field.push((
                    Occur::Should,
                    Box::new(TermQuery::new(
                        Term::from_field_text(field, &tok.to_ascii_lowercase()),
                        IndexRecordOption::Basic,
                    )),
                ));
            }
            fallback.push((Occur::Must, Box::new(BooleanQuery::new(per_field))));
        }
        Box::new(BooleanQuery::new(fallback))
    }
}

fn build_schema() -> (Schema, SearchFields) {
    let mut b = Schema::builder();
    let f_doc_type = b.add_text_field("doc_type", STRING | STORED);
    let f_key = b.add_text_field("key", STRING | STORED);
    let f_author_did = b.add_text_field("author_did", STRING | STORED);
    let f_author_handle = b.add_text_field("author_handle", TEXT | STORED);
    let f_text = b.add_text_field("text", TEXT);
    let f_tags = b.add_text_field("tags", TEXT);
    let f_langs = b.add_text_field("langs", TEXT);
    let f_mentions = b.add_text_field("mentions", TEXT);
    let f_domains = b.add_text_field("domains", TEXT);
    let f_urls = b.add_text_field("urls", TEXT);
    let f_has_media = b.add_text_field("has_media", STRING);
    let f_is_bot = b.add_text_field("is_bot", STRING);
    let f_created_at_ms = b.add_i64_field("created_at_ms", INDEXED | FAST | STORED);
    let f_engagement = b.add_i64_field("engagement", INDEXED | FAST | STORED);
    let schema = b.build();
    (
        schema,
        SearchFields {
            f_doc_type,
            f_key,
            f_author_did,
            f_author_handle,
            f_text,
            f_tags,
            f_langs,
            f_mentions,
            f_domains,
            f_urls,
            f_has_media,
            f_is_bot,
            f_created_at_ms,
            f_engagement,
        },
    )
}

fn acquire_writer_with_retry(index: &Index) -> AppViewResult<IndexWriter<TantivyDocument>> {
    for attempt in 0..WRITER_LOCK_RETRIES {
        match index.writer::<TantivyDocument>(WRITER_HEAP_BYTES) {
            Ok(w) => return Ok(w),
            Err(err) => {
                if attempt + 1 == WRITER_LOCK_RETRIES {
                    return Err(AppViewError::Internal(format!(
                        "failed to acquire tantivy writer lock: {err}"
                    )));
                }
                std::thread::yield_now();
            }
        }
    }
    unreachable!()
}

/// Returns `true` for CJK ideograph, Kana, and Hangul syllables.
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

/// Inserts spaces at CJK<->ASCII boundaries and appends CJK unigrams & 2-char bigrams for Tantivy.
pub fn augment_cjk_bigrams(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    let mut cjk_run: Vec<char> = Vec::new();
    let flush_cjk = |run: &mut Vec<char>, dst: &mut String| {
        if run.is_empty() {
            return;
        }
        if !dst.is_empty() && !dst.ends_with(' ') {
            dst.push(' ');
        }
        for &c in run.iter() {
            dst.push(c);
            dst.push(' ');
        }
        for pair in run.windows(2) {
            dst.push(pair[0]);
            dst.push(pair[1]);
            dst.push(' ');
        }
        run.clear();
    };

    for ch in text.chars() {
        if is_cjk_char(ch) {
            cjk_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut out);
            out.push(ch);
        }
    }
    flush_cjk(&mut cjk_run, &mut out);
    out
}

/// Strips all Tantivy query syntax metacharacters (`+ - && || ( ) [ ] ^ " ~ * ? : \`) and
/// transforms CJK runs into bigrams/unigrams matching [`augment_cjk_bigrams`].
pub fn sanitize_free_text_terms(raw: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            let lower = buf.to_ascii_lowercase();
            // Neutralize boolean operator keywords so Tantivy doesn't treat them as syntax ops.
            if !matches!(lower.as_str(), "and" | "or" | "not" | "in" | "to") {
                out.push(lower);
            }
            buf.clear();
        }
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.is_empty() {
            return;
        }
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else {
            for pair in run.windows(2) {
                let mut s = String::with_capacity(8);
                s.push(pair[0]);
                s.push(pair[1]);
                out.push(s);
            }
        }
        run.clear();
    };

    for ch in raw.chars() {
        if is_cjk_char(ch) {
            flush_ascii(&mut ascii_buf, &mut terms);
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            flush_cjk(&mut cjk_run, &mut terms);
            ascii_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut terms);
            flush_cjk(&mut cjk_run, &mut terms);
        }
    }
    flush_ascii(&mut ascii_buf, &mut terms);
    flush_cjk(&mut cjk_run, &mut terms);

    terms.join(" ")
}

/// Parses inline Bluesky search operators (`from:`, `lang:`, `since:`, `until:`, `has:media`,
/// `kind:bot`, `mentions:`, `domain:`, `url:`, `tag:`) out of raw `q`.
pub fn parse_inline_search_operators(raw_q: &str) -> ParsedSearchOperators {
    let mut parsed = ParsedSearchOperators::default();
    let mut free_parts: Vec<String> = Vec::new();

    for token in raw_q.split_whitespace() {
        let trimmed = token.trim_matches('"');
        let lower = trimmed.to_ascii_lowercase();
        if let Some(val) = lower.strip_prefix("from:") {
            let clean = val.trim_start_matches('@').trim();
            if !clean.is_empty() {
                parsed.from_actor = Some(clean.to_owned());
                continue;
            }
        } else if let Some(val) = lower.strip_prefix("lang:") {
            if !val.is_empty() {
                parsed.lang = Some(val.to_owned());
                continue;
            }
        } else if let Some(val) = trimmed.strip_prefix("since:").or_else(|| trimmed.strip_prefix("SINCE:")) {
            if let Some(ms) = parse_search_timestamp_ms(val, false) {
                parsed.since_ms = Some(ms);
                continue;
            }
        } else if let Some(val) = trimmed.strip_prefix("until:").or_else(|| trimmed.strip_prefix("UNTIL:")) {
            if let Some(ms) = parse_search_timestamp_ms(val, true) {
                parsed.until_ms = Some(ms);
                continue;
            }
        } else if matches!(
            lower.as_str(),
            "has:media" | "has:image" | "has:images" | "has:video"
        ) {
            parsed.has_media = true;
            continue;
        } else if matches!(lower.as_str(), "kind:bot" | "is:bot") {
            parsed.kind_bot = true;
            continue;
        } else if let Some(val) = lower.strip_prefix("mentions:") {
            let clean = val.trim_start_matches('@').trim();
            if !clean.is_empty() {
                parsed.mentions = Some(clean.to_owned());
                continue;
            }
        } else if let Some(val) = lower.strip_prefix("domain:") {
            if !val.is_empty() {
                parsed.domain = Some(val.to_owned());
                continue;
            }
        } else if let Some(val) = trimmed.strip_prefix("url:") {
            if !val.is_empty() {
                parsed.url = Some(val.to_owned());
                continue;
            }
        } else if let Some(val) = trimmed.strip_prefix("tag:") {
            let clean = val.trim_start_matches('#');
            if !clean.is_empty() {
                parsed.tags.push(clean.to_owned());
                continue;
            }
        }
        free_parts.push(trimmed.to_owned());
    }

    parsed.free_text = free_parts.join(" ");
    parsed
}

/// Parses RFC-3339 or `YYYY-MM-DD` date strings into UTC epoch milliseconds.
pub fn parse_search_timestamp_ms(raw: &str, end_of_day_if_date_only: bool) -> Option<i64> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let dt = if end_of_day_if_date_only {
            date.and_hms_milli_opt(23, 59, 59, 999)?
        } else {
            date.and_hms_milli_opt(0, 0, 0, 0)?
        };
        return Some(Utc.from_utc_datetime(&dt).timestamp_millis());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tantivy_bm25_cjk_operators_injection_safety_and_delete() {
        let idx = AppViewSearchIndex::open(None).unwrap();
        idx.upsert_post(&SearchPostDoc {
            uri: "at://did:plc:alice111111111111111111/app.bsky.feed.post/3k2a".to_owned(),
            author_did: "did:plc:alice111111111111111111".to_owned(),
            author_handle: "alice.test".to_owned(),
            text: "星辰蓝天测试 Rust ATProto fulltext search!".to_owned(),
            tags: vec!["rust".to_owned(), "bluesky".to_owned()],
            langs: vec!["zh-Hans".to_owned(), "en".to_owned()],
            mentions: vec![],
            domains: vec!["bsky.app".to_owned()],
            urls: vec!["https://bsky.app/docs".to_owned()],
            has_media: true,
            is_bot: true,
            created_at_ms: 1_700_000_000_000,
            engagement: 42,
        })
        .unwrap();

        // CJK bigram match
        let (hits, total) = idx
            .search_posts(&PostSearchFilter {
                free_text: "星辰蓝天".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(hits.len(), 1);

        // Structured filter: lang + has_media + kind_bot
        let (hits2, _) = idx
            .search_posts(&PostSearchFilter {
                free_text: "ATProto".to_owned(),
                lang: Some("zh".to_owned()),
                has_media: true,
                kind_bot: true,
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits2.len(), 1);

        // Adversarial metacharacters never panic or fail
        let (adv_hits, _) = idx
            .search_posts(&PostSearchFilter {
                free_text: "+++ --- && || (( )) [[ ]] ^^ \"\" ~~ ** ?? :: \\\\ text:evil*".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert!(adv_hits.is_empty() || adv_hits.len() == 1);

        // Immediate delete -> zero ghost hits
        idx.delete_by_key("at://did:plc:alice111111111111111111/app.bsky.feed.post/3k2a")
            .unwrap();
        let (after_del, total_after) = idx
            .search_posts(&PostSearchFilter {
                free_text: "星辰蓝天".to_owned(),
                limit: 10,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(total_after, 0);
        assert!(after_del.is_empty());
    }
}
