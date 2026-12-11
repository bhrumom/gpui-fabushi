//! Unified 3-Tier Fabushi Memory subsystem (`FabushiMemoryService`).
//!
//! - **L1 Frozen Working Memory**: `MEMORY.md` & `USER.md` with hard line/byte caps,
//!   atomic temp+rename writes, and per-turn frozen snapshots preserving prompt cache stability.
//! - **L2 FTS5 / CJK Search & 14-Day Re-Add Guard**: rebuildable `fabushi_search_cache.db`
//!   (SQLite FTS5 + CJK bigram indexing) backed by [`crate::storage::FabushiStateDb`] metadata
//!   and a 14-day tombstoned Re-Add Guard preventing forgotten facts from silently reappearing.
//! - **L3 Cross-Session Transcript Search**: full-text CJK/ASCII search across prior sessions.

mod fts;
pub mod markdown_curation;
pub mod markdown_docs;
pub mod profile_export;
pub mod service;

pub use markdown_curation::{
    classify_memory_section, insert_markdown_memory_entry, normalize_memory_entry_key,
    parse_markdown_memory_entries, remove_markdown_memory_entry, replace_markdown_memory_entry,
    strip_html_comments_for_prompt, tidy_memory_markdown,
};
pub use markdown_docs::{
    BotMarkdownDocKind, MEMORY_DOC_MAX_CHARS, MemorySectionKind, SOUL_DOC_MAX_CHARS,
    TidyMemoryOutcome, about_bot_markdown_doc_note, default_memory_markdown_template,
    default_soul_markdown_template, ensure_memory_markdown_doc, ensure_soul_markdown_doc,
    format_muse_card_date, is_legacy_autogen_soul_stub, is_markdown_memory_doc,
};
pub use profile_export::MemoryFactSummary;
pub use service::{
    DEFAULT_L1_MEMORY_MAX_BYTES, DEFAULT_L1_MEMORY_MAX_LINES, DEFAULT_L1_USER_MAX_BYTES,
    DEFAULT_L1_USER_MAX_LINES, FabushiMemoryService, FrozenWorkingMemory, L1MemoryLimits,
    MemoryAddOutcome, MemoryError, MemorySearchHit, READD_GUARD_DAYS, TranscriptSearchHit,
};
