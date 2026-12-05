//! Host-enforced line-per-fact Markdown memory governance engine for Orca Bots.
//!
//! Pure-Rust leaf implementation covering:
//! 1. Code-fence-aware `MEMORY.md` fact parser & structural diff/patch primitives.
//! 2. Host provenance stamping (` · from:`), separator defusing, anti-amnesia restoration,
//!    `forget_memory_fact`, and `apply_memory_undo`.
//! 3. Typed memory line kinds (`Rule`, `Prefers`, `Decided`, `Lesson`, `Fact`) &
//!    protected owner-rule detection (refusing external ` · from:` sources).
//! 4. Deterministic monthly closed-work journal formatting & idempotent append.
//! 5. Tool-less Tidy-Up draft parser & 16-code validator + undo snapshot builder.
//! 6. 14-day Re-Add Guard (exact 68 stopwords, stemmer, Jaccard >= 0.8, CJK-safe
//!    owner keyword coverage < 0.5, quote/paste stripping).

use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use thiserror::Error;

use crate::bot_types::BotAgentId;
use crate::{
    BOT_MEMORY_INDEX_LINE_CAP, BotErrorCode, TIDY_UP_MAX_FILED, TIDY_UP_MAX_NEW_FACTS,
    TIDY_UP_TARGET_FACTS,
};

// ---------------------------------------------------------------------------
// 0. Canonical Memory Constants & Shared History Types
// ---------------------------------------------------------------------------

/// Canonical provenance delimiter appended by the host (U+00B7 middle dot).
pub const BOT_MEMORY_SOURCE_SEPARATOR: &str = " \u{00b7} from: ";

/// Starter prose line in a seeded `MEMORY.md` (ignored by fact parser).
pub const BOT_MEMORY_SEED_INTRO: &str =
    "One line per fact, newest first. Longer notes go in memory/<topic>.md.";

/// Reserved topic stem for host-managed `memory/archive.md`.
pub const BOT_MEMORY_ARCHIVE_TOPIC: &str = "archive";

/// Default retention window for memory history rows (90 days).
pub const BOT_MEMORY_HISTORY_DAYS: u64 = 90;

/// Local wake window for autonomous Tidy-Up (3:00 AM .. 8:00 AM local).
pub const TIDY_UP_HOURS_FROM: u8 = 3;
pub const TIDY_UP_HOURS_UNTIL: u8 = 8;

/// Hard wall-clock limit per Tidy-Up run (10 minutes).
pub const TIDY_UP_RUN_LIMIT_MS: u64 = 10 * 60 * 1000;

/// Maximum non-fact prose lines (excluding headings/blank/seed) allowed for ops-mode Tidy-Up.
pub const TIDY_UP_MAX_PROSE_LINES: usize = 5;

/// Strict topic slug maximum length (`^[a-z0-9][a-z0-9-]{0,39}$`).
pub const TIDY_UP_TOPIC_MAX_LEN: usize = 40;

/// 14-day Re-Add Guard window in milliseconds (`14 * 86_400_000`), unified with `crate::READD_GUARD_MS`.
pub use crate::READD_GUARD_MS;

/// Minimum Jaccard keyword similarity to treat a re-added line as matching a removed line.
pub const READD_WORD_SIMILARITY_THRESHOLD: f64 = 0.8;

/// Minimum share of a line's keywords present in owner-typed turn text to permit re-add.
pub const READD_OWNER_COVERAGE_THRESHOLD: f64 = 0.5;

/// Agents permitted to execute tool-less Tidy-Up runs.
pub const TIDY_UP_SUPPORTED_AGENTS: &[BotAgentId] = &[BotAgentId::Claude, BotAgentId::Codex];

/// Error returned by `forget_memory_fact` and `apply_memory_undo`.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{code}: {message}")]
pub struct BotMemoryError {
    pub code: BotErrorCode,
    pub message: String,
}

impl BotMemoryError {
    pub fn new(code: BotErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Author metadata recorded for a memory history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BotMemoryAuthor {
    Chat {
        session_id: String,
        source: Option<String>,
    },
    Kept {
        session_id: String,
    },
    Owner,
    Bot {
        session_id: String,
    },
    Undo {
        of: String,
    },
    TidyUp,
}

/// One undoable/auditable memory change stored outside the bot home folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryHistoryRow {
    pub id: String,
    pub at_ms: i64,
    pub by: BotMemoryAuthor,
    pub change: BotMemoryChange,
    pub undoable: bool,
}

// ---------------------------------------------------------------------------
// 1. Code-Fence-Aware Parser & Diff/Patch Primitives
// ---------------------------------------------------------------------------

/// A single parsed fact line from `MEMORY.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryFact {
    pub line: usize,
    pub key: String,
    pub date: Option<String>,
    pub kind: Option<BotMemoryKind>,
    pub scope: Option<String>,
    pub text: String,
    pub body: String,
    pub source: Option<String>,
    pub is_list_line: bool,
    pub prefix: String,
}

/// Parsed `"Slack, Dana <https://...>"` provenance label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemorySourceLink {
    pub text: String,
    pub url: Option<String>,
}

/// Lines loaded into a live session preamble + overflow line count past `cap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedMemoryLines {
    pub lines: Vec<String>,
    pub omitted: usize,
}

/// One fact line plus the preceding non-blank line (`None` = top of file) used as anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryLine {
    pub line: String,
    pub after: Option<String>,
}

/// Structural fact-level diff between two versions of `MEMORY.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMemoryChange {
    pub added: Vec<BotMemoryLine>,
    pub removed: Vec<BotMemoryLine>,
}

impl BotMemoryChange {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

pub(crate) fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Validates a strict `YYYY-MM-DD` Gregorian calendar date.
pub fn is_valid_iso_date(date: &str) -> bool {
    let b = date.as_bytes();
    b.len() == 10
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok()
}

/// Returns the current UTC calendar date formatted as `YYYY-MM-DD`.
pub fn utc_today_iso_date() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

pub(crate) fn split_lines(text: &str) -> (Vec<&str>, &'static str) {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    (lines, eol)
}

pub(crate) fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_ws = false;
    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

/// Counts physical lines in `MEMORY.md` after trimming trailing whitespace.
pub fn count_bot_memory_lines(text: &str) -> usize {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return 0;
    }
    split_lines(trimmed).0.len()
}

/// Returns up to `cap` leading lines from `MEMORY.md` plus how many lines were omitted.
pub fn loaded_bot_memory_lines(text: &str, cap: usize) -> LoadedMemoryLines {
    let trimmed = text.trim_end();
    if trimmed.is_empty() {
        return LoadedMemoryLines {
            lines: Vec::new(),
            omitted: 0,
        };
    }
    let (all, _) = split_lines(trimmed);
    let total = all.len();
    let take = total.min(cap);
    LoadedMemoryLines {
        lines: all[..take].iter().map(|s| (*s).to_string()).collect(),
        omitted: total.saturating_sub(cap),
    }
}

fn detect_fence(raw: &str) -> Option<(char, usize)> {
    let trimmed = raw.trim_start();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let mut count = 1usize;
    let mut rest_offset = first.len_utf8();
    for ch in chars {
        if ch == first {
            count += 1;
            rest_offset += ch.len_utf8();
        } else {
            break;
        }
    }
    if count < 3 {
        return None;
    }
    // CommonMark §4.5: backtick code fence info strings cannot contain any backtick.
    if first == '`' && trimmed[rest_offset..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_atx_heading(plain: &str) -> bool {
    let hashes = plain.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return false;
    }
    match plain[hashes..].chars().next() {
        None => true,
        Some(ch) => ch.is_whitespace(),
    }
}

fn is_hr_or_separator(plain: &str) -> bool {
    !plain.is_empty()
        && plain
            .chars()
            .all(|c| matches!(c, ' ' | '\t' | '*' | '_' | '=' | ':' | '-'))
}

fn is_markdown_list_line(raw: &str) -> bool {
    parse_list_marker(raw).is_some()
}

fn parse_list_marker(raw: &str) -> Option<usize> {
    let ws_len = raw.len() - raw.trim_start().len();
    let rest = &raw[ws_len..];
    let first = rest.as_bytes().first().copied()?;
    if first != b'-' && first != b'*' {
        return None;
    }
    let after_bullet = &rest[1..];
    let mut chars = after_bullet.chars();
    let next = chars.next()?;
    if !next.is_whitespace() {
        return None;
    }
    let after_ws = after_bullet.trim_start();
    Some(raw.len() - after_ws.len())
}

enum DatePrefix<'a> {
    Matched(&'a str, &'a str),
    DateOnly,
    None,
}

fn parse_date_prefix(body: &str) -> DatePrefix<'_> {
    if body.len() < 10 || !body.is_char_boundary(10) || !is_valid_iso_date(&body[..10]) {
        return DatePrefix::None;
    }
    let date = &body[..10];
    let after = &body[10..];
    let after_ws1 = after.trim_start();
    if after_ws1.is_empty() {
        return DatePrefix::DateOnly;
    }
    if let Some(first_ch) = after_ws1.chars().next()
        && matches!(first_ch, ':' | '-' | '\u{2013}' | '\u{2014}')
    {
        let rest = after_ws1[first_ch.len_utf8()..].trim();
        return if rest.is_empty() {
            DatePrefix::DateOnly
        } else {
            DatePrefix::Matched(date, rest)
        };
    }
    if after_ws1.len() < after.len() {
        let rest = after_ws1.trim();
        return if rest.is_empty() {
            DatePrefix::DateOnly
        } else {
            DatePrefix::Matched(date, rest)
        };
    }
    DatePrefix::None
}

pub(crate) fn fact_parts(raw: &str, line_idx: usize) -> Option<BotMemoryFact> {
    let plain = raw.trim();
    if plain.is_empty()
        || plain == BOT_MEMORY_SEED_INTRO
        || detect_fence(raw).is_some()
        || is_atx_heading(plain)
        || plain.starts_with('|')
        || plain.starts_with("<!--")
        || is_hr_or_separator(plain)
    {
        return None;
    }

    let (is_list_line, prefix, body_raw) = if let Some(body_start) = parse_list_marker(raw) {
        (true, &raw[..body_start], raw[body_start..].trim())
    } else {
        let leading = raw.len() - raw.trim_start().len();
        (false, &raw[..leading], plain)
    };
    if body_raw.is_empty() {
        return None;
    }

    let (date, rest) = match parse_date_prefix(body_raw) {
        DatePrefix::Matched(d, r) => (Some(d.to_string()), r),
        DatePrefix::DateOnly => return None,
        DatePrefix::None => (None, body_raw),
    };

    let (text_slice, source) = if let Some(at) = rest.rfind(BOT_MEMORY_SOURCE_SEPARATOR)
        && at > 0
    {
        let left = rest[..at].trim();
        let right = rest[at + BOT_MEMORY_SOURCE_SEPARATOR.len()..].trim();
        (left, (!right.is_empty()).then(|| right.to_string()))
    } else {
        (rest.trim(), None)
    };
    if text_slice.is_empty() {
        return None;
    }

    let parsed_kind = parse_memory_line_kind(text_slice);
    let key = one_line(text_slice);
    if key.is_empty() {
        return None;
    }

    Some(BotMemoryFact {
        line: line_idx,
        key,
        date,
        kind: parsed_kind.kind,
        scope: parsed_kind.scope,
        text: text_slice.to_string(),
        body: parsed_kind.body,
        source,
        is_list_line,
        prefix: prefix.to_string(),
    })
}

fn line_facts(lines: &[&str]) -> (Vec<Option<BotMemoryFact>>, bool) {
    let mut out = Vec::with_capacity(lines.len());
    let mut open_fence: Option<(char, usize)> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let fence = detect_fence(raw);
        let closes = open_fence.is_some_and(|(open_ch, open_len)| {
            fence.is_some_and(|(ch, len)| {
                ch == open_ch && len >= open_len && raw.trim().chars().all(|c| c == open_ch)
            })
        });
        if fence.is_some() && (open_fence.is_none() || closes) {
            open_fence = if open_fence.is_none() { fence } else { None };
            out.push(None);
        } else if open_fence.is_some() {
            out.push(None);
        } else {
            out.push(fact_parts(raw, idx));
        }
    }
    (out, open_fence.is_some())
}

/// If `text` ends inside an open Markdown code fence, returns the matching closing fence
/// line (e.g. ```` "```" ```` or `"~~~~"`). Otherwise returns `None`.
pub fn unclosed_fence_closer(text: &str) -> Option<String> {
    let (lines, _) = split_lines(text);
    let mut open_fence: Option<(char, usize)> = None;
    for raw in lines {
        let fence = detect_fence(raw);
        let closes = open_fence.is_some_and(|(open_ch, open_len)| {
            fence.is_some_and(|(ch, len)| {
                ch == open_ch && len >= open_len && raw.trim().chars().all(|c| c == open_ch)
            })
        });
        if fence.is_some() && (open_fence.is_none() || closes) {
            open_fence = if open_fence.is_none() { fence } else { None };
        }
    }
    open_fence.map(|(ch, len)| std::iter::repeat_n(ch, len).collect())
}

fn fence_open_after_each_line(lines: &[String]) -> Vec<bool> {
    let mut open_after = Vec::with_capacity(lines.len());
    let mut open_fence: Option<(char, usize)> = None;
    for raw in lines {
        let fence = detect_fence(raw);
        let closes = open_fence.is_some_and(|(open_ch, open_len)| {
            fence.is_some_and(|(ch, len)| {
                ch == open_ch && len >= open_len && raw.trim().chars().all(|c| c == open_ch)
            })
        });
        if fence.is_some() && (open_fence.is_none() || closes) {
            open_fence = if open_fence.is_none() { fence } else { None };
        }
        open_after.push(open_fence.is_some());
    }
    open_after
}

/// Parses all real fact lines in `md`, strictly ignoring Markdown fenced code blocks,
/// headings, tables, HTML comments, HRs, blank lines, and `BOT_MEMORY_SEED_INTRO`.
pub fn parse_memory_facts(md: &str) -> Vec<BotMemoryFact> {
    let (lines, _) = split_lines(md);
    let (facts, _) = line_facts(&lines);
    facts.into_iter().flatten().collect()
}

/// Returns the set of normalized fact keys present outside code fences in `md`.
pub fn bot_memory_fact_keys(md: &str) -> HashSet<String> {
    parse_memory_facts(md).into_iter().map(|f| f.key).collect()
}

/// Returns the normalized fact key for a single raw line (or `None` if non-fact).
pub fn raw_fact_key(raw_line: &str) -> Option<String> {
    fact_parts(raw_line, 0).map(|f| f.key)
}

/// Alias of `raw_fact_key` for preamble delta-tracker interoperability.
pub fn bot_memory_line_key(raw_line: &str) -> Option<String> {
    raw_fact_key(raw_line)
}

/// Parses `"Slack, Dana <https://...>"` into label text + optional HTTPS URL.
pub fn bot_memory_source_link(source: &str) -> BotMemorySourceLink {
    let trimmed = source.trim();
    if let Some(open) = trimmed.rfind('<')
        && trimmed.ends_with('>')
        && open + 1 < trimmed.len() - 1
    {
        let inside = &trimmed[open + 1..trimmed.len() - 1];
        if (inside.starts_with("https://") || inside.starts_with("http://"))
            && !inside.chars().any(|c| c.is_whitespace() || c == '<' || c == '>')
        {
            let label = trimmed[..open].trim();
            return BotMemorySourceLink {
                text: label.to_string(),
                url: Some(inside.to_string()),
            };
        }
    }
    BotMemorySourceLink {
        text: trimmed.to_string(),
        url: None,
    }
}

/// Computes the structural fact-level diff from `before_md` to `after_md`.
pub fn bot_memory_change(before_md: &str, after_md: &str) -> BotMemoryChange {
    let (before_lines, _) = split_lines(before_md);
    let (before_facts, _) = line_facts(&before_lines);
    let (after_lines, _) = split_lines(after_md);
    let (after_facts, _) = line_facts(&after_lines);

    let before_keys: HashSet<&str> = before_facts
        .iter()
        .flatten()
        .map(|f| f.key.as_str())
        .collect();
    let after_keys: HashSet<&str> = after_facts
        .iter()
        .flatten()
        .map(|f| f.key.as_str())
        .collect();

    let mut added = Vec::new();
    let mut seen_added = HashSet::new();
    let mut last_non_blank: Option<String> = None;
    for (idx, raw) in after_lines.iter().enumerate() {
        if let Some(fact) = &after_facts[idx]
            && !before_keys.contains(fact.key.as_str())
            && seen_added.insert(fact.key.clone())
        {
            added.push(BotMemoryLine {
                line: (*raw).to_string(),
                after: last_non_blank.clone(),
            });
        }
        if !raw.trim().is_empty() {
            last_non_blank = Some((*raw).to_string());
        }
    }

    let mut removed = Vec::new();
    let mut seen_removed = HashSet::new();
    let mut last_non_blank_before: Option<String> = None;
    for (idx, raw) in before_lines.iter().enumerate() {
        if let Some(fact) = &before_facts[idx]
            && !after_keys.contains(fact.key.as_str())
            && seen_removed.insert(fact.key.clone())
        {
            removed.push(BotMemoryLine {
                line: (*raw).to_string(),
                after: last_non_blank_before.clone(),
            });
        }
        if !raw.trim().is_empty() {
            last_non_blank_before = Some((*raw).to_string());
        }
    }

    BotMemoryChange { added, removed }
}

fn insert_line_at_anchor(lines: &mut Vec<String>, entry: &BotMemoryLine) {
    match entry.after.as_deref() {
        None => lines.insert(0, entry.line.clone()),
        Some(anchor) => {
            let in_fence_after = fence_open_after_each_line(lines);
            let anchor_trimmed = anchor.trim();
            let pos = (0..lines.len())
                .rev()
                .find(|&i| {
                    !in_fence_after[i]
                        && (lines[i] == anchor || lines[i].trim() == anchor_trimmed)
                })
                .or_else(|| {
                    (0..lines.len())
                        .rev()
                        .find(|&i| !in_fence_after[i] && !lines[i].trim().is_empty())
                });
            match pos {
                Some(idx) => {
                    let mut insert_at = idx + 1;
                    if lines[idx].trim_start().starts_with('#')
                        && insert_at < lines.len()
                        && lines[insert_at].trim().is_empty()
                    {
                        insert_at += 1;
                    }
                    lines.insert(insert_at, entry.line.clone());
                }
                None => lines.insert(0, entry.line.clone()),
            }
        }
    }
}

/// Applies `change` onto `text`, preserving EOL style, removing lines matching `removed`
/// keys (outside code fences), and inserting each `added` line once at its anchor.
pub fn apply_bot_memory_change(text: &str, change: &BotMemoryChange) -> String {
    let (raw_lines, eol) = split_lines(text);
    let (facts, _) = line_facts(&raw_lines);
    let remove_keys: HashSet<String> = change
        .removed
        .iter()
        .filter_map(|l| raw_fact_key(&l.line))
        .collect();

    let mut lines: Vec<String> = Vec::with_capacity(raw_lines.len() + change.added.len());
    for (idx, raw) in raw_lines.iter().enumerate() {
        if let Some(fact) = &facts[idx]
            && remove_keys.contains(&fact.key)
        {
            continue;
        }
        lines.push((*raw).to_string());
    }

    let mut present_keys: HashSet<String> = {
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let (f, _) = line_facts(&refs);
        f.into_iter().flatten().map(|fact| fact.key).collect()
    };

    for entry in &change.added {
        let Some(key) = raw_fact_key(&entry.line) else {
            continue;
        };
        if !present_keys.insert(key) {
            continue;
        }
        insert_line_at_anchor(&mut lines, entry);
    }

    lines.join(eol)
}

/// Merges two `BotMemoryChange` values deduplicating by `raw_fact_key`.
pub fn merge_bot_memory_changes(a: &BotMemoryChange, b: &BotMemoryChange) -> BotMemoryChange {
    let mut added = Vec::new();
    let mut seen_added = HashSet::new();
    for item in a.added.iter().chain(b.added.iter()) {
        if let Some(k) = raw_fact_key(&item.line)
            && seen_added.insert(k)
        {
            added.push(item.clone());
        }
    }
    let mut removed = Vec::new();
    let mut seen_removed = HashSet::new();
    for item in a.removed.iter().chain(b.removed.iter()) {
        if let Some(k) = raw_fact_key(&item.line)
            && seen_removed.insert(k)
        {
            removed.push(item.clone());
        }
    }
    BotMemoryChange { added, removed }
}

fn non_fact_signature(md: &str) -> Vec<String> {
    let (lines, _) = split_lines(md);
    let mut open_fence: Option<(char, usize)> = None;
    let mut sig = Vec::new();
    for raw in lines {
        let fence = detect_fence(raw);
        let closes = open_fence.is_some_and(|(open_ch, open_len)| {
            fence.is_some_and(|(ch, len)| {
                ch == open_ch && len >= open_len && raw.trim().chars().all(|c| c == open_ch)
            })
        });
        if fence.is_some() && (open_fence.is_none() || closes) {
            open_fence = if open_fence.is_none() { fence } else { None };
            sig.push(raw.to_string());
        } else if open_fence.is_some() {
            sig.push(raw.to_string());
        } else if fact_parts(raw, 0).is_none() && !raw.trim().is_empty() {
            sig.push(raw.trim().to_string());
        }
    }
    sig
}

/// Returns `true` iff every structural non-fact line (headings, fenced code blocks,
/// tables, HTML comments, HRs) is unchanged between `before_md` and `after_md`.
pub fn only_bot_memory_facts_changed(before_md: &str, after_md: &str) -> bool {
    non_fact_signature(before_md) == non_fact_signature(after_md)
}

// ---------------------------------------------------------------------------
// 2. Host-Enforced Provenance, Deletion Protection, Forget & Undo
// ---------------------------------------------------------------------------

fn starts_with_from_colon(s: &str) -> bool {
    if s.len() < 5 || !s.is_char_boundary(4) || !s[..4].eq_ignore_ascii_case("from") {
        return false;
    }
    s[4..].trim_start().starts_with(':')
}

/// Defuses any forged middot provenance separator (`· from:`, `·  FROM:`, `· from :`)
/// inside fact body text while preserving benign middots (`A · B`, `Tidied memory · 3 changes`).
pub fn defuse_source_separators(text: &str) -> String {
    let mut parts = text.split('\u{00b7}');
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mut out = String::from(first);
    for piece in parts {
        let trimmed = piece.trim_start();
        if starts_with_from_colon(trimmed) {
            let trimmed_len = out.trim_end().len();
            out.truncate(trimmed_len);
            if out.is_empty() {
                out.push_str("- ");
            } else {
                out.push_str(" - ");
            }
            out.push_str(trimmed);
        } else {
            out.push('\u{00b7}');
            out.push_str(piece);
        }
    }
    out
}

fn sanitize_turn_source(raw: Option<&str>) -> Option<String> {
    let s = raw?;
    let cleaned = one_line(&s.replace('\u{00b7}', "-"));
    (!cleaned.is_empty()).then_some(cleaned)
}

fn format_fact_line(
    prefix: &str,
    date: Option<&str>,
    text: &str,
    source: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(prefix);
    if let Some(d) = date {
        out.push_str(d);
        out.push(' ');
    }
    out.push_str(text);
    if let Some(src) = source {
        out.push_str(BOT_MEMORY_SOURCE_SEPARATOR);
        out.push_str(src);
    }
    out
}

/// Output of host-enforced provenance stamping and anti-amnesia restoration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagMemoryChangesResult {
    pub markdown: String,
    pub restored: Vec<BotMemoryLine>,
    pub change: BotMemoryChange,
    pub tagged_lines: usize,
}

/// Enforces host provenance on newly added/rewritten facts, prevents provenance laundering
/// and un-fencing bypasses, and restores silently deleted facts when `allow_deletions == false`.
pub fn tag_memory_changes(
    before_md: &str,
    after_md: &str,
    turn_source: Option<&str>,
    allow_deletions: bool,
) -> TagMemoryChangesResult {
    let clean_turn_source = sanitize_turn_source(turn_source);
    let effective_allow_deletions = allow_deletions && clean_turn_source.is_none();

    let (working, mut restored) = if !effective_allow_deletions {
        let lost = bot_memory_change(before_md, after_md).removed;
        if lost.is_empty() {
            (after_md.to_string(), Vec::new())
        } else {
            let patched = apply_bot_memory_change(
                after_md,
                &BotMemoryChange {
                    added: lost.clone(),
                    removed: Vec::new(),
                },
            );
            (patched, lost)
        }
    } else {
        (after_md.to_string(), Vec::new())
    };

    let (before_lines, _) = split_lines(before_md);
    let (before_facts, _) = line_facts(&before_lines);
    let mut earlier: HashMap<&str, usize> = HashMap::new();
    let mut known: HashMap<String, Option<String>> = HashMap::new();
    let mut owner_order: Vec<String> = Vec::new();
    let mut best_owner_before: HashMap<String, (bool, BotMemoryLine)> = HashMap::new();
    let mut last_non_blank_before: Option<String> = None;
    for (idx, raw) in before_lines.iter().enumerate() {
        if let Some(fact) = &before_facts[idx] {
            *earlier.entry(*raw).or_insert(0) += 1;
            known
                .entry(fact.key.clone())
                .and_modify(|existing| {
                    if existing.is_some() && fact.source.is_none() {
                        *existing = None;
                    }
                })
                .or_insert_with(|| fact.source.clone());
            if fact.source.is_none() {
                let protected = is_protected_owner_line(raw);
                let candidate = BotMemoryLine {
                    line: (*raw).to_string(),
                    after: last_non_blank_before.clone(),
                };
                best_owner_before
                    .entry(fact.key.clone())
                    .and_modify(|(best_protected, best_line)| {
                        if protected && !*best_protected {
                            *best_protected = true;
                            *best_line = candidate.clone();
                        }
                    })
                    .or_insert_with(|| {
                        owner_order.push(fact.key.clone());
                        (protected, candidate)
                    });
            }
        }
        if !raw.trim().is_empty() {
            last_non_blank_before = Some((*raw).to_string());
        }
    }

    let (work_lines, eol) = split_lines(&working);
    let (work_facts, _) = line_facts(&work_lines);
    let mut out_lines = Vec::with_capacity(work_lines.len());
    let mut tagged_lines = 0usize;

    for (idx, raw) in work_lines.iter().enumerate() {
        if let Some(fact) = &work_facts[idx] {
            if let Some(count) = earlier.get_mut(*raw)
                && *count > 0
            {
                *count -= 1;
                out_lines.push((*raw).to_string());
                continue;
            }
            let clean_text = one_line(&defuse_source_separators(&fact.text));
            if clean_text.is_empty() {
                out_lines.push((*raw).to_string());
                continue;
            }
            let resolved_source = if let Some(existing_src) = known
                .get(&fact.key)
                .or_else(|| known.get(&clean_text))
            {
                existing_src.as_deref()
            } else {
                clean_turn_source.as_deref()
            };
            out_lines.push(format_fact_line(
                &fact.prefix,
                fact.date.as_deref(),
                &clean_text,
                resolved_source,
            ));
            tagged_lines += 1;
        } else {
            out_lines.push((*raw).to_string());
        }
    }

    if !effective_allow_deletions && !owner_order.is_empty() {
        let out_owner_keys: HashSet<String> = {
            let refs: Vec<&str> = out_lines.iter().map(String::as_str).collect();
            let (out_facts, _) = line_facts(&refs);
            out_facts
                .into_iter()
                .flatten()
                .filter(|f| f.source.is_none())
                .map(|f| f.key)
                .collect()
        };
        for key in &owner_order {
            if !out_owner_keys.contains(key)
                && let Some((_, owner_entry)) = best_owner_before.get(key)
            {
                insert_line_at_anchor(&mut out_lines, owner_entry);
                restored.push(owner_entry.clone());
            }
        }
    }

    let markdown = out_lines.join(eol);
    let change = bot_memory_change(before_md, &markdown);
    TagMemoryChangesResult {
        markdown,
        restored,
        change,
        tagged_lines,
    }
}

fn redact_change_for_history(change: &BotMemoryChange) -> (BotMemoryChange, bool) {
    let has_secret = change
        .added
        .iter()
        .chain(change.removed.iter())
        .any(|l| looks_secret_line(&l.line) || l.after.as_deref().is_some_and(looks_secret_line));
    if !has_secret {
        return (change.clone(), true);
    }
    let scrub = |items: &[BotMemoryLine]| -> Vec<BotMemoryLine> {
        items
            .iter()
            .map(|l| BotMemoryLine {
                line: if looks_secret_line(&l.line) {
                    "[redacted secret line]".to_string()
                } else {
                    l.line.clone()
                },
                after: l.after.as_ref().map(|a| {
                    if looks_secret_line(a) {
                        "[redacted secret line]".to_string()
                    } else {
                        a.clone()
                    }
                }),
            })
            .collect()
    };
    (
        BotMemoryChange {
            added: scrub(&change.added),
            removed: scrub(&change.removed),
        },
        false,
    )
}

/// Result of explicitly forgetting a matching fact from `MEMORY.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetMemoryResult {
    pub markdown: String,
    pub dropped: usize,
    pub change: BotMemoryChange,
    pub history_entry: BotMemoryHistoryRow,
}

/// Removes a fact matching `query` via 3-tier matching (exact key -> case-insensitive
/// exact key/body -> unambiguous case-insensitive substring) and emits a history row.
pub fn forget_memory_fact(
    md: &str,
    query: &str,
    row_id: impl Into<String>,
    at_ms: i64,
    by: BotMemoryAuthor,
) -> Result<ForgetMemoryResult, BotMemoryError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(BotMemoryError::new(
            BotErrorCode::InvalidArgument,
            "fact query cannot be empty",
        ));
    }

    let stripped_q = q
        .strip_prefix("- ")
        .or_else(|| q.strip_prefix("* "))
        .unwrap_or(q)
        .trim();
    let probe = format!("- {stripped_q}");
    let wanted_key = fact_parts(&probe, 0)
        .map(|f| f.key)
        .unwrap_or_else(|| one_line(stripped_q));
    let wanted_lower = wanted_key.to_lowercase();

    let (lines, eol) = split_lines(md);
    let (facts, _) = line_facts(&lines);

    let mut matched_indices: Vec<usize> = facts
        .iter()
        .enumerate()
        .filter_map(|(i, f)| f.as_ref().filter(|fact| fact.key == wanted_key).map(|_| i))
        .collect();

    if matched_indices.is_empty() {
        let tier2_matches: Vec<(usize, &str)> = facts
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.as_ref()
                    .filter(|fact| {
                        fact.key.to_lowercase() == wanted_lower
                            || one_line(&fact.body).to_lowercase() == wanted_lower
                    })
                    .map(|fact| (i, fact.key.as_str()))
            })
            .collect();
        let distinct_keys: HashSet<&str> = tier2_matches.iter().map(|(_, k)| *k).collect();
        if distinct_keys.len() > 1 {
            return Err(BotMemoryError::new(
                BotErrorCode::InvalidArgument,
                format!(
                    "ambiguous fact query matched {} distinct facts",
                    distinct_keys.len()
                ),
            ));
        }
        matched_indices = tier2_matches.into_iter().map(|(i, _)| i).collect();
    }

    if matched_indices.is_empty() {
        let sub_matches: Vec<(usize, &str)> = facts
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                f.as_ref()
                    .filter(|fact| fact.key.to_lowercase().contains(&wanted_lower))
                    .map(|fact| (i, fact.key.as_str()))
            })
            .collect();
        let distinct_keys: HashSet<&str> = sub_matches.iter().map(|(_, k)| *k).collect();
        if distinct_keys.len() > 1 {
            return Err(BotMemoryError::new(
                BotErrorCode::InvalidArgument,
                format!(
                    "ambiguous fact query matched {} distinct facts",
                    distinct_keys.len()
                ),
            ));
        }
        matched_indices = sub_matches.into_iter().map(|(i, _)| i).collect();
    }

    if matched_indices.is_empty() {
        return Err(BotMemoryError::new(
            BotErrorCode::InvalidArgument,
            "no matching fact found in MEMORY.md",
        ));
    }

    let drop_set: HashSet<usize> = matched_indices.iter().copied().collect();
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, raw)| (!drop_set.contains(&i)).then_some(*raw))
        .collect();
    let next_md = kept.join(eol);
    let change = bot_memory_change(md, &next_md);
    let (hist_change, undoable) = redact_change_for_history(&change);
    let history_entry = BotMemoryHistoryRow {
        id: row_id.into(),
        at_ms,
        by,
        change: hist_change,
        undoable,
    };

    Ok(ForgetMemoryResult {
        markdown: next_md,
        dropped: matched_indices.len(),
        change,
        history_entry,
    })
}

/// Result of undoing a prior `BotMemoryHistoryRow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUndoResult {
    pub markdown: String,
    pub change: BotMemoryChange,
    pub history_entry: BotMemoryHistoryRow,
}

/// Pure undo of `target_row_id` against `history_newest_first`.
///
/// Drops added facts still live & untouched by newer rows, and re-adds removed facts
/// unless the target row was superseded by later edits.
pub fn apply_memory_undo(
    current_md: &str,
    history_newest_first: &[BotMemoryHistoryRow],
    target_row_id: &str,
    undo_row_id: impl Into<String>,
    at_ms: i64,
) -> Result<MemoryUndoResult, BotMemoryError> {
    let Some(target_idx) = history_newest_first
        .iter()
        .position(|r| r.id == target_row_id)
    else {
        return Err(BotMemoryError::new(
            BotErrorCode::NotFound,
            format!("memory history entry '{target_row_id}' not found"),
        ));
    };
    let row = &history_newest_first[target_idx];
    if !row.undoable {
        return Err(BotMemoryError::new(
            BotErrorCode::InvalidArgument,
            "redacted or non-undoable memory history entry cannot be undone",
        ));
    }

    let mut later_keys: HashSet<String> = HashSet::new();
    for newer in &history_newest_first[..target_idx] {
        for item in newer.change.added.iter().chain(newer.change.removed.iter()) {
            if let Some(k) = raw_fact_key(&item.line) {
                later_keys.insert(k);
            }
        }
    }

    let live_keys = bot_memory_fact_keys(current_md);
    let live: Vec<BotMemoryLine> = row
        .change
        .added
        .iter()
        .filter(|l| {
            raw_fact_key(&l.line)
                .is_some_and(|k| live_keys.contains(&k) && !later_keys.contains(&k))
        })
        .cloned()
        .collect();

    let superseded = live.len() < row.change.added.len();
    let to_readd: Vec<BotMemoryLine> = if superseded {
        Vec::new()
    } else {
        row.change
            .removed
            .iter()
            .filter(|l| {
                raw_fact_key(&l.line)
                    .is_some_and(|k| !later_keys.contains(&k) && !live_keys.contains(&k))
            })
            .cloned()
            .collect()
    };

    let undo_change = BotMemoryChange {
        added: to_readd,
        removed: live,
    };
    let next_md = apply_bot_memory_change(current_md, &undo_change);
    let actual_change = bot_memory_change(current_md, &next_md);
    let (hist_change, undoable) = redact_change_for_history(&actual_change);
    let history_entry = BotMemoryHistoryRow {
        id: undo_row_id.into(),
        at_ms,
        by: BotMemoryAuthor::Undo {
            of: target_row_id.to_string(),
        },
        change: hist_change,
        undoable,
    };

    Ok(MemoryUndoResult {
        markdown: next_md,
        change: actual_change,
        history_entry,
    })
}

// ---------------------------------------------------------------------------
// 3. Typed Memory Line Kinds & Protected Owner Rules
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMemoryKind {
    Rule,
    Prefers,
    Decided,
    Lesson,
    Fact,
}

impl BotMemoryKind {
    pub const ALL: [Self; 5] = [
        Self::Rule,
        Self::Prefers,
        Self::Decided,
        Self::Lesson,
        Self::Fact,
    ];

    pub const fn prefix_word(self) -> &'static str {
        match self {
            Self::Rule => "Rule",
            Self::Prefers => "Prefers",
            Self::Decided => "Decided",
            Self::Lesson => "Lesson",
            Self::Fact => "Fact",
        }
    }

    pub const fn is_owner_kind(self) -> bool {
        matches!(self, Self::Rule | Self::Prefers | Self::Decided)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedLineKind {
    pub kind: Option<BotMemoryKind>,
    pub scope: Option<String>,
    pub body: String,
}

/// Parses `<Rule|Prefers|Decided|Lesson|Fact>[(scope)]: <body>` case-insensitively.
pub fn parse_memory_line_kind(text: &str) -> ParsedLineKind {
    let trimmed = text.trim();
    let fallback = || ParsedLineKind {
        kind: None,
        scope: None,
        body: trimmed.to_string(),
    };
    let kinds: [(&str, BotMemoryKind); 5] = [
        ("rule", BotMemoryKind::Rule),
        ("prefers", BotMemoryKind::Prefers),
        ("decided", BotMemoryKind::Decided),
        ("lesson", BotMemoryKind::Lesson),
        ("fact", BotMemoryKind::Fact),
    ];

    let mut matched_kind = None;
    let mut rest = "";
    for (kw, kind) in kinds {
        if trimmed.len() >= kw.len()
            && trimmed.is_char_boundary(kw.len())
            && trimmed[..kw.len()].eq_ignore_ascii_case(kw)
        {
            let after = &trimmed[kw.len()..];
            if after.chars().next().is_none_or(|c| !c.is_ascii_alphanumeric()) {
                matched_kind = Some(kind);
                rest = after;
                break;
            }
        }
    }
    let Some(kind) = matched_kind else {
        return fallback();
    };

    let mut cursor = rest.trim_start();
    let mut scope = None;
    if let Some(after_open) = cursor.strip_prefix('(') {
        let Some(close_idx) = after_open.find(')') else {
            return fallback();
        };
        let inner = &after_open[..close_idx];
        if inner.contains('(') || !(1..=40).contains(&inner.chars().count()) {
            return fallback();
        }
        let s = inner.trim();
        scope = (!s.is_empty()).then(|| s.to_string());
        cursor = after_open[close_idx + 1..].trim_start();
    }

    let Some(after_colon) = cursor.strip_prefix(':') else {
        return fallback();
    };
    ParsedLineKind {
        kind: Some(kind),
        scope,
        body: after_colon.trim().to_string(),
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn find_word_phrase(haystack: &str, phrase: &str) -> Option<usize> {
    let mut offset = 0;
    while offset <= haystack.len() {
        let rel = haystack[offset..].find(phrase)?;
        let pos = offset + rel;
        let end = pos + phrase.len();
        let left_ok = haystack[..pos].chars().next_back().is_none_or(|c| !is_word_char(c));
        let right_ok = haystack[end..].chars().next().is_none_or(|c| !is_word_char(c));
        if left_ok && right_ok {
            return Some(pos);
        }
        let step = haystack[pos..].chars().next().map_or(1, char::len_utf8);
        offset = pos + step;
    }
    None
}

fn normalize_rule_text(text: &str) -> String {
    one_line(text).replace('\u{2019}', "'").to_lowercase()
}

pub fn has_owner_rule_marks(text: &str) -> bool {
    let norm = normalize_rule_text(text);
    const MARKS: [&str; 10] = [
        "owner rule",
        "from now on",
        "going forward",
        "for all future",
        "instead of",
        "owner said",
        "owner says",
        "owner wants",
        "owner prefers",
        "owner decided",
    ];
    if MARKS.iter().any(|m| find_word_phrase(&norm, m).is_some()) {
        return true;
    }
    for clause in norm.split(['.', ';']) {
        if let Some(use_pos) = find_word_phrase(clause, "use") {
            let after_use = &clause[use_pos + 3..];
            if find_word_phrase(after_use, "instead").is_some() {
                return true;
            }
        }
    }
    false
}

pub fn has_standing_words(text: &str) -> bool {
    let norm = normalize_rule_text(text);
    const WORDS: [&str; 10] = [
        "always",
        "never",
        "from now on",
        "don't",
        "dont",
        "do not",
        "stop",
        "must",
        "only",
        "instead of",
    ];
    if WORDS.iter().any(|w| find_word_phrase(&norm, w).is_some()) {
        return true;
    }
    // Pattern: \buse \S+ instead\b
    let mut offset = 0;
    while let Some(pos) = find_word_phrase(&norm[offset..], "use") {
        let abs = offset + pos;
        let rest = &norm[abs + 3..];
        if let Some(after_sp1) = rest.strip_prefix(' ') {
            let tok_len = after_sp1
                .find(char::is_whitespace)
                .unwrap_or(after_sp1.len());
            if tok_len > 0 {
                let after_tok = &after_sp1[tok_len..];
                if let Some(after_sp2) = after_tok.strip_prefix(' ')
                    && after_sp2.starts_with("instead")
                    && after_sp2["instead".len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| !is_word_char(c))
                {
                    return true;
                }
            }
        }
        offset = abs + 3;
    }
    false
}

fn skip_up_to_two_emphasis(s: &str) -> &str {
    let mut cur = s;
    for _ in 0..2 {
        if let Some(rest) = cur.strip_prefix('*').or_else(|| cur.strip_prefix('_')) {
            cur = rest;
        } else {
            break;
        }
    }
    cur
}

fn matches_rule_opening_at(slice: &str) -> bool {
    let mut cur = skip_up_to_two_emphasis(slice);
    if cur.len() >= 6
        && cur.is_char_boundary(6)
        && cur[..6].eq_ignore_ascii_case("please")
    {
        let after_please = skip_up_to_two_emphasis(&cur[6..]);
        let after_ws = after_please.trim_start();
        if after_ws.len() < after_please.len() {
            cur = skip_up_to_two_emphasis(after_ws);
        }
    }
    const OPENERS: [&str; 10] = [
        "from now on",
        "do not",
        "don\u{2019}t",
        "always",
        "never",
        "don't",
        "dont",
        "must",
        "only",
        "stop",
    ];
    for opener in OPENERS {
        if cur.len() >= opener.len()
            && cur.is_char_boundary(opener.len())
            && cur[..opener.len()].eq_ignore_ascii_case(opener)
        {
            let next = cur[opener.len()..].chars().next();
            if next.is_none_or(|c| !c.is_ascii_alphanumeric()) {
                return true;
            }
        }
    }
    false
}

/// Clause-opening imperative rule detector (linear-time Rust equivalent of upstream `RULE_OPENING`).
pub fn has_rule_opening(text: &str) -> bool {
    let collapsed = one_line(text);
    let cleaned = match parse_date_prefix(&collapsed) {
        DatePrefix::Matched(_, rest) => rest,
        DatePrefix::DateOnly => return false,
        DatePrefix::None => collapsed.as_str(),
    };
    if matches_rule_opening_at(cleaned) {
        return true;
    }
    let mut prev_ws = false;
    for (idx, ch) in cleaned.char_indices() {
        let after_idx = idx + ch.len_utf8();
        if matches!(
            ch,
            ':' | ';' | '.' | '!' | '?' | ',' | '(' | '\u{2013}' | '\u{2014}'
        ) {
            let candidate = cleaned[after_idx..].trim_start();
            if matches_rule_opening_at(candidate) {
                return true;
            }
        } else if ch == '-' && prev_ws {
            let after_dash = &cleaned[after_idx..];
            let candidate = after_dash.trim_start();
            if candidate.len() < after_dash.len() && matches_rule_opening_at(candidate) {
                return true;
            }
        }
        prev_ws = ch.is_whitespace();
    }
    false
}

pub fn is_owner_rule_line(text: &str) -> bool {
    let norm = one_line(text);
    parse_memory_line_kind(&norm)
        .kind
        .is_some_and(BotMemoryKind::is_owner_kind)
        || has_owner_rule_marks(&norm)
        || has_rule_opening(&norm)
}

/// Returns `true` iff `line` is a protected owner-authored rule or preference.
///
/// **CRITICAL SECURITY INVARIANT**: Any line carrying an external provenance suffix
/// (` · from: <source>`) NEVER receives owner-rule protection.
pub fn is_protected_owner_line(line: &str) -> bool {
    let Some(parts) = fact_parts(line, 0) else {
        return false;
    };
    if parts.source.is_some() {
        return false;
    }
    let norm = one_line(&parts.text);
    let parsed = parse_memory_line_kind(&norm);
    is_owner_rule_line(&norm) || (parsed.kind.is_none() && has_standing_words(&norm))
}

// ---------------------------------------------------------------------------
// 4. Deterministic Monthly Closed-Work Journal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalCloseStatus {
    Done,
    Canceled,
}

impl JournalCloseStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Canceled => "canceled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalAsker {
    pub source_name: String,
    pub user_id: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JournalCloseAttribution {
    Owner,
    ExternalPeople(Vec<JournalAsker>),
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntryInput {
    pub date: String,
    pub item_number: u64,
    pub status: JournalCloseStatus,
    pub title: String,
    pub prs: Vec<String>,
    pub attribution: JournalCloseAttribution,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalAppendResult {
    pub markdown: String,
    pub added_count: usize,
    pub changed: bool,
}

/// Sanitizes journal text: replaces runs of `[`, `]`, `` ` ``, `"`, control chars, and whitespace
/// with single `' '`, trims, and caps at 120 Unicode scalar chars.
pub fn clean_bot_work_text(text: &str) -> String {
    let mut out = String::new();
    let mut in_sep = true;
    for ch in text.chars() {
        if matches!(ch, '[' | ']' | '`' | '"') || ch.is_whitespace() || ch.is_control() {
            if !in_sep {
                out.push(' ');
                in_sep = true;
            }
        } else {
            out.push(ch);
            in_sep = false;
        }
    }
    let trimmed = out.trim();
    trimmed.chars().take(120).collect()
}

pub fn format_journal_close_label(attr: &JournalCloseAttribution) -> Option<String> {
    match attr {
        JournalCloseAttribution::Owner => None,
        JournalCloseAttribution::Unknown => {
            Some("asker unknown, not known to be your owner".to_string())
        }
        JournalCloseAttribution::ExternalPeople(askers) => {
            let mut people = Vec::new();
            let mut seen = HashSet::new();
            for asker in askers {
                let src = clean_bot_work_text(&asker.source_name.replace('|', "/"));
                let name_clean = asker
                    .name
                    .as_deref()
                    .map(|n| clean_bot_work_text(&n.replace('|', "/")))
                    .filter(|s| !s.is_empty());
                let display = match name_clean {
                    Some(n) => n,
                    None => {
                        let uid = clean_bot_work_text(&asker.user_id.replace('|', "/"));
                        format!("{src} user {uid}")
                    }
                };
                let label = format!("{display} via {src}");
                if seen.insert(label.clone()) {
                    people.push(label);
                }
            }
            if people.is_empty() {
                Some("asker unknown, not known to be your owner".to_string())
            } else {
                Some(format!("for {}, not your owner", people.join(", ")))
            }
        }
    }
}

fn pr_number_of(pr_ref: &str) -> Option<&str> {
    let (_, num) = pr_ref.rsplit_once('#')?;
    (!num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())).then_some(num)
}

fn sanitize_journal_pr_ref(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c == '|' {
                '/'
            } else if c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = one_line(&sanitized);
    collapsed
        .strip_prefix("pr:")
        .unwrap_or(&collapsed)
        .trim()
        .to_string()
}

/// Renders one or more deterministic monthly journal lines for a closed Bot Item.
pub fn format_monthly_journal_lines(entry: &JournalEntryInput) -> Vec<String> {
    let title = clean_bot_work_text(&entry.title.replace('|', "/"));
    let tail = format_journal_close_label(&entry.attribution)
        .map(|label| format!(" | {label}"))
        .unwrap_or_default();

    let mut prs = Vec::new();
    let mut seen_prs = HashSet::new();
    for raw in &entry.prs {
        let cleaned = sanitize_journal_pr_ref(raw);
        if !cleaned.is_empty() && seen_prs.insert(cleaned.clone()) {
            prs.push(cleaned);
        }
    }

    if prs.is_empty() {
        return vec![format!(
            "- {} | item #{} | {} | {}{}",
            entry.date,
            entry.item_number,
            entry.status.as_str(),
            title,
            tail
        )];
    }

    let mut num_counts: HashMap<&str, usize> = HashMap::new();
    for pr in &prs {
        if let Some(num) = pr_number_of(pr) {
            *num_counts.entry(num).or_insert(0) += 1;
        }
    }

    prs.iter()
        .map(|pr| {
            let pr_label = match pr_number_of(pr) {
                Some(num) if num_counts.get(num).copied().unwrap_or(0) == 1 => {
                    format!("PR #{num}")
                }
                _ => format!("PR {pr}"),
            };
            format!(
                "- {} | item #{} | {} | {} | {}{}",
                entry.date,
                entry.item_number,
                entry.status.as_str(),
                pr_label,
                title,
                tail
            )
        })
        .collect()
}

/// Convenience wrapper returning the primary journal line for an item close.
pub fn format_monthly_journal_line(entry: &JournalEntryInput) -> String {
    format_monthly_journal_lines(entry)
        .into_iter()
        .next()
        .unwrap_or_default()
}

/// Extracts idempotency key `"YYYY-MM-DD | item #<n>"` from a journal line.
pub fn journal_close_key(line: &str) -> Option<String> {
    let parts: Vec<&str> = line.trim().split(" | ").collect();
    if parts.len() < 2 {
        return None;
    }
    let date = parts[0].strip_prefix("- ")?.trim();
    let item = parts[1].trim();
    if !item.starts_with("item #") || !is_valid_iso_date(date) {
        return None;
    }
    Some(format!("{date} | {item}"))
}

/// Extracts `"YYYY-MM"` from a leading `"- YYYY-MM-DD"` journal line.
pub fn journal_month_of_line(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix("- ")?;
    if rest.len() >= 10 && rest.is_char_boundary(10) && is_valid_iso_date(&rest[..10]) {
        Some(&rest[..7])
    } else {
        None
    }
}

/// Appends one journal line idempotently (no-op if `YYYY-MM-DD | item #<n>` already present).
pub fn append_journal_entry_idempotent(
    existing_md: Option<&str>,
    month: &str,
    entry_line: &str,
) -> JournalAppendResult {
    append_journal_lines_idempotent(existing_md, month, &[entry_line.to_string()])
}

/// Appends a batch of journal lines idempotently (permits multiple PR lines for ONE new
/// close in a single batch while making any subsequent append for that key a no-op).
pub fn append_journal_lines_idempotent(
    existing_md: Option<&str>,
    month: &str,
    new_lines: &[String],
) -> JournalAppendResult {
    let existing = existing_md.unwrap_or("");
    let existing_keys: HashSet<String> = existing
        .lines()
        .filter_map(journal_close_key)
        .collect();

    let mut fresh = Vec::new();
    let mut seen_exact = HashSet::new();
    for line in new_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(key) = journal_close_key(trimmed)
            && existing_keys.contains(&key)
        {
            continue;
        }
        if seen_exact.insert(trimmed.to_string()) {
            fresh.push(trimmed.to_string());
        }
    }

    if fresh.is_empty() {
        return JournalAppendResult {
            markdown: existing.to_string(),
            added_count: 0,
            changed: false,
        };
    }

    let prefix = if existing.trim().is_empty() {
        format!("# Journal {month}\n")
    } else {
        format!("{}\n", existing.trim_end())
    };
    let markdown = format!("{prefix}{}\n", fresh.join("\n"));
    JournalAppendResult {
        markdown,
        added_count: fresh.len(),
        changed: true,
    }
}

// ---------------------------------------------------------------------------
// 5. TidyUpDraft Parser & 16-Code Validator
// ---------------------------------------------------------------------------

/// All 16 coded errors enforced by the `orca_core` Tidy-Up validator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidyUpErrorCode {
    NotListLines,
    BadTopic,
    TooLong,
    TooManyRemoved,
    TooManyAdded,
    TooManyFiled,
    NotCopied,
    ProtectedLineModified,
    ProtectedLineRemoved,
    DuplicateFact,
    EmptyDraft,
    InvalidFormat,
    Changed,
    TimedOut,
    UnsupportedAgent,
    InvalidTopicContent,
}

impl TidyUpErrorCode {
    pub const ALL: [Self; 16] = [
        Self::NotListLines,
        Self::BadTopic,
        Self::TooLong,
        Self::TooManyRemoved,
        Self::TooManyAdded,
        Self::TooManyFiled,
        Self::NotCopied,
        Self::ProtectedLineModified,
        Self::ProtectedLineRemoved,
        Self::DuplicateFact,
        Self::EmptyDraft,
        Self::InvalidFormat,
        Self::Changed,
        Self::TimedOut,
        Self::UnsupportedAgent,
        Self::InvalidTopicContent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotListLines => "not_list_lines",
            Self::BadTopic => "bad_topic",
            Self::TooLong => "too_long",
            Self::TooManyRemoved => "too_many_removed",
            Self::TooManyAdded => "too_many_added",
            Self::TooManyFiled => "too_many_filed",
            Self::NotCopied => "not_copied",
            Self::ProtectedLineModified => "protected_line_modified",
            Self::ProtectedLineRemoved => "protected_line_removed",
            Self::DuplicateFact => "duplicate_fact",
            Self::EmptyDraft => "empty_draft",
            Self::InvalidFormat => "invalid_format",
            Self::Changed => "changed",
            Self::TimedOut => "timed_out",
            Self::UnsupportedAgent => "unsupported_agent",
            Self::InvalidTopicContent => "invalid_topic_content",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{code:?}: {message}")]
pub struct TidyUpError {
    pub code: TidyUpErrorCode,
    pub message: String,
}

impl TidyUpError {
    pub fn new(code: TidyUpErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyUpDraft {
    pub index: String,
    pub topics: BTreeMap<String, Vec<String>>,
    pub replaced: Vec<String>,
    #[serde(default)]
    pub merged: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidyUpValidationContext<'a> {
    pub before_md: &'a str,
    pub expected_before_sha256: Option<String>,
    pub agent: BotAgentId,
    pub elapsed_ms: u64,
    pub today: &'a str,
    pub now_ms: i64,
    pub chats_reviewed: usize,
    pub history_row_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyUpFiledTopic {
    pub topic: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotTidyUpSummary {
    pub at_ms: i64,
    pub took_ms: u64,
    pub chats: usize,
    pub row_id: Option<String>,
    pub learned: Vec<String>,
    pub replaced: Vec<String>,
    pub filed: Vec<TidyUpFiledTopic>,
    pub moved: usize,
    pub merged: usize,
}

impl BotTidyUpSummary {
    pub fn change_count(&self) -> usize {
        self.learned.len()
            + self.replaced.len()
            + self.filed.iter().map(|f| f.count).sum::<usize>()
            + self.moved
            + self.merged
    }

    pub fn note_text(&self) -> String {
        format!("Tidied memory \u{00b7} {} changes", self.change_count())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyUpUndoSnapshot {
    pub before_memory_md: String,
    pub before_sha256: String,
    pub history_row: BotMemoryHistoryRow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TidyUpPlan {
    pub before_sha256: String,
    pub resulting_memory_md: String,
    pub change: BotMemoryChange,
    pub kept: BTreeMap<String, String>,
    pub topic_writes: BTreeMap<String, Vec<String>>,
    pub archive_lines: Vec<String>,
    pub filed_keys: BTreeSet<String>,
    pub replaced_keys: BTreeSet<String>,
    pub merged_keys: BTreeSet<String>,
    pub undo_snapshot: TidyUpUndoSnapshot,
    pub summary: BotTidyUpSummary,
    pub note_text: String,
}

/// Validates a Tidy-Up topic slug (`^[a-z0-9][a-z0-9-]{0,39}$`, excluding `"archive"`).
pub fn is_valid_tidy_up_topic_slug(topic: &str) -> bool {
    let bytes = topic.as_bytes();
    if topic == BOT_MEMORY_ARCHIVE_TOPIC || bytes.is_empty() || bytes.len() > TIDY_UP_TOPIC_MAX_LEN
    {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

enum TidyBlockKind {
    MemoryIndex,
    Replaced,
    Merged,
    Topic(String),
}

fn classify_tidy_block_name(name: &str) -> Option<TidyBlockKind> {
    if name == "MEMORY.md" {
        return Some(TidyBlockKind::MemoryIndex);
    }
    if name == "REPLACED" {
        return Some(TidyBlockKind::Replaced);
    }
    if name == "MERGED" {
        return Some(TidyBlockKind::Merged);
    }
    if let Some(rest) = name.strip_prefix("memory/")
        && let Some(topic) = rest.strip_suffix(".md")
        && !topic.is_empty()
    {
        return Some(TidyBlockKind::Topic(topic.to_string()));
    }
    None
}

/// Strict parser for tool-less Tidy-Up replies (`BEGIN MEMORY.md` / `REPLACED` /
/// `MERGED` / `memory/<topic>.md` blocks). Later blocks of the same name win.
pub fn parse_tidy_up_reply(reply: &str) -> Result<TidyUpDraft, TidyUpError> {
    if reply.trim().is_empty() {
        return Err(TidyUpError::new(
            TidyUpErrorCode::EmptyDraft,
            "tidy-up reply is empty",
        ));
    }

    let mut draft = TidyUpDraft::default();
    let mut saw_index = false;
    let mut open: Option<(String, Vec<String>)> = None;

    for raw in reply.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        let trimmed = raw.trim();
        if let Some(name) = trimmed.strip_prefix("BEGIN ") {
            let block_name = name.trim();
            if open.is_some() {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidFormat,
                    format!("nested BEGIN {block_name} while block is still open"),
                ));
            }
            if classify_tidy_block_name(block_name).is_none() {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidFormat,
                    format!("unknown tidy-up block '{block_name}'"),
                ));
            }
            open = Some((block_name.to_string(), Vec::new()));
            continue;
        }
        if let Some(name) = trimmed.strip_prefix("END ") {
            let block_name = name.trim();
            let Some((open_name, lines)) = open.take() else {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidFormat,
                    format!("orphan END {block_name} with no matching BEGIN"),
                ));
            };
            if open_name != block_name {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidFormat,
                    format!("mismatched END {block_name} for BEGIN {open_name}"),
                ));
            }
            match classify_tidy_block_name(&open_name) {
                Some(TidyBlockKind::MemoryIndex) => {
                    draft.index = lines.join("\n");
                    saw_index = true;
                }
                Some(TidyBlockKind::Replaced) => {
                    draft.replaced = lines
                        .into_iter()
                        .map(|l| l.trim_end().to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                }
                Some(TidyBlockKind::Merged) => {
                    draft.merged = lines
                        .into_iter()
                        .map(|l| l.trim_end().to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                }
                Some(TidyBlockKind::Topic(topic)) => {
                    let clean_lines = lines
                        .into_iter()
                        .map(|l| l.trim_end().to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect();
                    draft.topics.insert(topic, clean_lines);
                }
                None => {}
            }
            continue;
        }
        if let Some((_, ref mut lines)) = open {
            lines.push(raw.to_string());
        }
    }

    if let Some((unclosed, _)) = open {
        return Err(TidyUpError::new(
            TidyUpErrorCode::InvalidFormat,
            format!("unclosed BEGIN {unclosed} block"),
        ));
    }
    if !saw_index || draft.index.trim().is_empty() {
        return Err(TidyUpError::new(
            TidyUpErrorCode::EmptyDraft,
            "missing or empty MEMORY.md block",
        ));
    }
    Ok(draft)
}

fn has_disallowed_control_char(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

fn validate_tidy_index_syntax(index: &str) -> Result<(), TidyUpError> {
    if index.trim().is_empty() {
        return Err(TidyUpError::new(
            TidyUpErrorCode::EmptyDraft,
            "draft MEMORY.md is empty",
        ));
    }
    if has_disallowed_control_char(index) {
        return Err(TidyUpError::new(
            TidyUpErrorCode::InvalidFormat,
            "draft MEMORY.md contains disallowed control characters",
        ));
    }

    let (lines, _) = split_lines(index);
    let mut open_fence: Option<(char, usize)> = None;
    for raw in &lines {
        let fence = detect_fence(raw);
        let closes = open_fence.is_some_and(|(open_ch, open_len)| {
            fence.is_some_and(|(ch, len)| {
                ch == open_ch && len >= open_len && raw.trim().chars().all(|c| c == open_ch)
            })
        });
        if fence.is_some() && (open_fence.is_none() || closes) {
            open_fence = if open_fence.is_none() { fence } else { None };
            continue;
        }
        if open_fence.is_some() {
            continue;
        }
        let plain = raw.trim();
        if plain.is_empty()
            || plain == BOT_MEMORY_SEED_INTRO
            || is_atx_heading(plain)
            || plain.starts_with("<!--")
            || is_hr_or_separator(plain)
        {
            continue;
        }
        if !is_markdown_list_line(raw) {
            return Err(TidyUpError::new(
                TidyUpErrorCode::NotListLines,
                format!("non-list line in draft MEMORY.md: {plain}"),
            ));
        }
    }
    if open_fence.is_some() {
        return Err(TidyUpError::new(
            TidyUpErrorCode::InvalidFormat,
            "unclosed code fence in draft MEMORY.md",
        ));
    }

    let mut seen_keys = HashSet::new();
    for fact in parse_memory_facts(index) {
        if !seen_keys.insert(fact.key.clone()) {
            return Err(TidyUpError::new(
                TidyUpErrorCode::DuplicateFact,
                format!("duplicate fact in draft MEMORY.md: {}", fact.key),
            ));
        }
    }
    Ok(())
}

type ValidatedTidyTopics = (BTreeMap<String, Vec<String>>, BTreeSet<String>);

fn validate_tidy_topics(
    before_md: &str,
    topics: &BTreeMap<String, Vec<String>>,
    allow_new_topic_lines: bool,
) -> Result<ValidatedTidyTopics, TidyUpError> {
    let (before_lines, _) = split_lines(before_md);
    let (before_facts, _) = line_facts(&before_lines);
    let mut before_line_by_key: HashMap<String, String> = HashMap::new();
    for (idx, raw) in before_lines.iter().enumerate() {
        if let Some(fact) = &before_facts[idx] {
            before_line_by_key
                .entry(fact.key.clone())
                .or_insert_with(|| raw.trim().to_string());
        }
    }

    let mut topic_writes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut filed_keys: BTreeSet<String> = BTreeSet::new();
    let mut total_filed = 0usize;

    for (topic, lines) in topics {
        if !is_valid_tidy_up_topic_slug(topic) {
            return Err(TidyUpError::new(
                TidyUpErrorCode::BadTopic,
                format!("invalid tidy-up topic slug '{topic}'"),
            ));
        }
        if lines.is_empty() {
            return Err(TidyUpError::new(
                TidyUpErrorCode::InvalidTopicContent,
                format!("topic '{topic}' has no content lines"),
            ));
        }
        let mut validated = Vec::with_capacity(lines.len());
        let mut fact_count = 0usize;
        for (i, raw) in lines.iter().enumerate() {
            if has_disallowed_control_char(raw) || detect_fence(raw).is_some() {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidTopicContent,
                    format!("topic '{topic}' contains invalid control char or fence"),
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidTopicContent,
                    format!("topic '{topic}' contains blank line"),
                ));
            }
            if i == 0 && trimmed.starts_with('#') {
                let Some(title) = trimmed.strip_prefix("# ") else {
                    return Err(TidyUpError::new(
                        TidyUpErrorCode::InvalidTopicContent,
                        format!("topic '{topic}' heading must be '# <title>'"),
                    ));
                };
                if title.trim().is_empty() {
                    return Err(TidyUpError::new(
                        TidyUpErrorCode::InvalidTopicContent,
                        format!("topic '{topic}' heading title is empty"),
                    ));
                }
                validated.push(trimmed.to_string());
                continue;
            }
            if !is_markdown_list_line(raw) {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidTopicContent,
                    format!("topic '{topic}' line must be a Markdown list item: {trimmed}"),
                ));
            }
            let Some(fact) = fact_parts(raw, i) else {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::InvalidTopicContent,
                    format!("topic '{topic}' line is not a valid fact: {trimmed}"),
                ));
            };
            if let Some(verbatim) = before_line_by_key.get(&fact.key) {
                validated.push(verbatim.clone());
                filed_keys.insert(fact.key);
                fact_count += 1;
            } else if allow_new_topic_lines {
                if looks_secret_line(raw) {
                    continue;
                }
                let clean_text = one_line(&defuse_source_separators(&fact.text));
                if clean_text.is_empty() {
                    continue;
                }
                let sanitized =
                    format_fact_line(&fact.prefix, fact.date.as_deref(), &clean_text, None);
                if looks_secret_line(&sanitized) {
                    continue;
                }
                validated.push(sanitized);
                filed_keys.insert(fact.key);
                fact_count += 1;
            } else {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::NotCopied,
                    format!("topic '{topic}' line was not copied verbatim from MEMORY.md"),
                ));
            }
        }
        if fact_count == 0 {
            return Err(TidyUpError::new(
                TidyUpErrorCode::InvalidTopicContent,
                format!("topic '{topic}' must contain at least one fact line"),
            ));
        }
        total_filed += fact_count;
        topic_writes.insert(topic.clone(), validated);
    }

    if total_filed > TIDY_UP_MAX_FILED {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TooManyFiled,
            format!("filed {total_filed} facts, exceeding cap {TIDY_UP_MAX_FILED}"),
        ));
    }

    Ok((topic_writes, filed_keys))
}

fn sanitize_tidy_up_index(before_md: &str, draft_index: &str) -> String {
    let before_keys = bot_memory_fact_keys(before_md);
    let (lines, eol) = split_lines(draft_index);
    let (facts, _) = line_facts(&lines);
    let mut kept = Vec::with_capacity(lines.len());
    for (i, raw) in lines.iter().enumerate() {
        if let Some(fact) = &facts[i]
            && !before_keys.contains(&fact.key)
        {
            if looks_secret_line(raw) {
                continue;
            }
            // Tidy-Up is strictly owner-derived: strip any trailing forged ` · from:`
            // provenance and defuse inner provenance separators on all newly added lines.
            let clean_text = one_line(&defuse_source_separators(&fact.text));
            if clean_text.is_empty() {
                continue;
            }
            let sanitized =
                format_fact_line(&fact.prefix, fact.date.as_deref(), &clean_text, None);
            if looks_secret_line(&sanitized) {
                continue;
            }
            kept.push(sanitized);
            continue;
        }
        kept.push((*raw).to_string());
    }
    kept.join(eol)
}

fn validate_protected_owner_lines(
    before_md: &str,
    cleaned_index: &str,
    replaced_keys: &BTreeSet<String>,
    merged_keys: &BTreeSet<String>,
) -> Result<(), TidyUpError> {
    let (before_lines, _) = split_lines(before_md);
    let before_facts = parse_memory_facts(before_md);
    let draft_facts = parse_memory_facts(cleaned_index);
    let draft_by_key: HashMap<&str, &BotMemoryFact> =
        draft_facts.iter().map(|f| (f.key.as_str(), f)).collect();
    let prelim_diff = bot_memory_change(before_md, cleaned_index);
    let added_facts: Vec<BotMemoryFact> = prelim_diff
        .added
        .iter()
        .filter_map(|l| fact_parts(&l.line, 0))
        .collect();

    for p in &before_facts {
        if !is_protected_owner_line(before_lines[p.line]) {
            continue;
        }
        if let Some(q) = draft_by_key.get(p.key.as_str()) {
            if q.date != p.date || q.source != p.source {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::ProtectedLineModified,
                    format!("protected owner line metadata modified: {}", p.key),
                ));
            }
        } else {
            let p_kw = key_words(&p.text);
            let looks_modified = replaced_keys.contains(&p.key)
                || merged_keys.contains(&p.key)
                || added_facts.iter().any(|a| {
                    word_similarity(&p_kw, &key_words(&a.text)) >= 0.4
                        || owner_keyword_coverage(&p.text, &a.text) >= 0.5
                });
            if looks_modified {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::ProtectedLineModified,
                    format!("protected owner line was modified or replaced: {}", p.key),
                ));
            }
            return Err(TidyUpError::new(
                TidyUpErrorCode::ProtectedLineRemoved,
                format!("protected owner line was removed: {}", p.key),
            ));
        }
    }
    Ok(())
}

fn fact_dedup_priority(raw: &str, fact: &BotMemoryFact) -> u8 {
    if is_protected_owner_line(raw) {
        2
    } else if fact.source.is_none() {
        1
    } else {
        0
    }
}

fn dedup_before_memory(md: &str) -> (String, usize) {
    let (lines, eol) = split_lines(md);
    let (facts, _) = line_facts(&lines);
    let mut best_for_key: HashMap<&str, (usize, u8)> = HashMap::new();
    for (idx, raw) in lines.iter().enumerate() {
        if let Some(fact) = &facts[idx] {
            let prio = fact_dedup_priority(raw, fact);
            best_for_key
                .entry(fact.key.as_str())
                .and_modify(|(best_idx, best_prio)| {
                    if prio > *best_prio {
                        *best_idx = idx;
                        *best_prio = prio;
                    }
                })
                .or_insert((idx, prio));
        }
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut dropped = 0usize;
    for (idx, raw) in lines.iter().enumerate() {
        if let Some(fact) = &facts[idx]
            && best_for_key
                .get(fact.key.as_str())
                .is_some_and(|(best_idx, _)| *best_idx != idx)
        {
            dropped += 1;
            continue;
        }
        out.push(*raw);
    }
    (out.join(eol), dropped)
}

fn is_topic_pointer_line(line: &str) -> bool {
    let mut rest = line;
    while let Some(pos) = rest.find("memory/") {
        let after = &rest[pos + "memory/".len()..];
        if let Some(end) = after.find(".md")
            && is_valid_tidy_up_topic_slug(&after[..end])
        {
            return true;
        }
        rest = after;
    }
    false
}

/// Validates a `TidyUpDraft` in deterministic order enforcing ALL 16 `TidyUpErrorCode` variants
/// and builds a complete `TidyUpPlan` with archive lines, undo snapshot, and status summary.
pub fn validate_tidy_up_draft(
    ctx: &TidyUpValidationContext<'_>,
    draft: &TidyUpDraft,
) -> Result<TidyUpPlan, TidyUpError> {
    validate_tidy_up_draft_with_options(ctx, draft, false)
}

/// Validates a `TidyUpDraft` with explicit control over whether structured topic filings may
/// introduce newly learned topic lines (`allow_new_topic_lines = true`) or must strictly copy
/// lines verbatim from `MEMORY.md` (`allow_new_topic_lines = false`).
pub fn validate_tidy_up_draft_with_options(
    ctx: &TidyUpValidationContext<'_>,
    draft: &TidyUpDraft,
    allow_new_topic_lines: bool,
) -> Result<TidyUpPlan, TidyUpError> {
    if !TIDY_UP_SUPPORTED_AGENTS.contains(&ctx.agent) {
        return Err(TidyUpError::new(
            TidyUpErrorCode::UnsupportedAgent,
            format!("agent '{}' does not support tidy-up", ctx.agent.as_str()),
        ));
    }
    if ctx.elapsed_ms > TIDY_UP_RUN_LIMIT_MS {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TimedOut,
            format!(
                "tidy-up exceeded wall-clock limit ({} ms > {} ms)",
                ctx.elapsed_ms, TIDY_UP_RUN_LIMIT_MS
            ),
        ));
    }
    let actual_hash = sha256_hex(ctx.before_md);
    if let Some(ref exp) = ctx.expected_before_sha256
        && exp != &actual_hash
    {
        return Err(TidyUpError::new(
            TidyUpErrorCode::Changed,
            "MEMORY.md changed while tidy-up was running",
        ));
    }

    validate_tidy_index_syntax(&draft.index)?;
    let (deduped_before, dup_merged_count) = dedup_before_memory(ctx.before_md);
    let (topic_writes, filed_keys) =
        validate_tidy_topics(&deduped_before, &draft.topics, allow_new_topic_lines)?;

    let cleaned_index = sanitize_tidy_up_index(ctx.before_md, &draft.index);
    let replaced_keys: BTreeSet<String> = draft
        .replaced
        .iter()
        .filter_map(|l| raw_fact_key(l))
        .collect();
    let merged_keys: BTreeSet<String> = draft
        .merged
        .iter()
        .filter_map(|l| raw_fact_key(l))
        .collect();

    validate_protected_owner_lines(&deduped_before, &cleaned_index, &replaced_keys, &merged_keys)?;

    let before_undated_keys: HashSet<String> = parse_memory_facts(ctx.before_md)
        .into_iter()
        .filter(|f| f.date.is_none())
        .map(|f| f.key)
        .collect();

    let mut change = bot_memory_change(&deduped_before, &cleaned_index);
    change.removed.retain(|l| {
        raw_fact_key(&l.line).is_none_or(|k| !before_undated_keys.contains(&k))
    });

    let has_added_replacements = !change.added.is_empty();
    let archived_count = change
        .removed
        .iter()
        .filter(|l| {
            raw_fact_key(&l.line).is_none_or(|k| {
                if filed_keys.contains(&k) {
                    return false;
                }
                if has_added_replacements
                    && (replaced_keys.contains(&k) || merged_keys.contains(&k))
                {
                    return false;
                }
                true
            })
        })
        .count();
    let before_fact_count = parse_memory_facts(&deduped_before).len();
    let max_archived = before_fact_count
        .div_ceil(5)
        .max(before_fact_count.saturating_sub(TIDY_UP_TARGET_FACTS));
    if archived_count > max_archived {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TooManyRemoved,
            format!("removing {archived_count} unfiled facts exceeds limit {max_archived}"),
        ));
    }
    if change.added.len() > change.removed.len() + TIDY_UP_MAX_NEW_FACTS {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TooManyAdded,
            format!(
                "adding {} facts exceeds removed ({}) + {}",
                change.added.len(),
                change.removed.len(),
                TIDY_UP_MAX_NEW_FACTS
            ),
        ));
    }

    let resulting_memory_md = apply_bot_memory_change(&deduped_before, &change);
    let before_lines = count_bot_memory_lines(ctx.before_md);
    let after_lines = count_bot_memory_lines(&resulting_memory_md);
    let draft_lines = count_bot_memory_lines(&cleaned_index);
    if (after_lines > BOT_MEMORY_INDEX_LINE_CAP && after_lines >= before_lines)
        || (draft_lines > BOT_MEMORY_INDEX_LINE_CAP && draft_lines >= before_lines)
    {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TooLong,
            format!(
                "resulting MEMORY.md has {after_lines} lines (before: {before_lines}, cap: {BOT_MEMORY_INDEX_LINE_CAP})"
            ),
        ));
    }

    Ok(build_tidy_up_plan(
        ctx,
        actual_hash,
        resulting_memory_md,
        change,
        topic_writes,
        filed_keys,
        replaced_keys,
        merged_keys,
        dup_merged_count,
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_tidy_up_plan(
    ctx: &TidyUpValidationContext<'_>,
    before_sha256: String,
    resulting_memory_md: String,
    change: BotMemoryChange,
    topic_writes: BTreeMap<String, Vec<String>>,
    filed_keys: BTreeSet<String>,
    replaced_keys: BTreeSet<String>,
    merged_keys: BTreeSet<String>,
    dup_merged_count: usize,
) -> TidyUpPlan {
    let (res_lines, _) = split_lines(&resulting_memory_md);
    let (res_facts, _) = line_facts(&res_lines);
    let mut kept = BTreeMap::new();
    for (idx, raw) in res_lines.iter().enumerate() {
        if let Some(fact) = &res_facts[idx] {
            kept.insert(fact.key.clone(), raw.trim().to_string());
        }
    }

    let mut archive_lines = Vec::new();
    let mut summary_replaced = Vec::new();
    let mut moved_count = 0usize;
    let mut explicit_merged_count = 0usize;

    for removed in &change.removed {
        let key = raw_fact_key(&removed.line);
        if key.as_ref().is_some_and(|k| filed_keys.contains(k)) {
            continue;
        }
        if key.as_ref().is_some_and(|k| merged_keys.contains(k)) {
            archive_lines.push(format!(
                "{} \u{00b7} merged {}",
                removed.line.trim_end(),
                ctx.today
            ));
            explicit_merged_count += 1;
        } else if key.as_ref().is_some_and(|k| replaced_keys.contains(k)) {
            if let Some(fact) = fact_parts(&removed.line, 0) {
                let date_prefix = fact
                    .date
                    .as_deref()
                    .map(|d| format!("{d} "))
                    .unwrap_or_default();
                archive_lines.push(format!(
                    "- {date_prefix}~~{}~~ \u{00b7} replaced {}",
                    fact.text, ctx.today
                ));
            } else {
                archive_lines.push(format!(
                    "- ~~{}~~ \u{00b7} replaced {}",
                    removed.line.trim(),
                    ctx.today
                ));
            }
            summary_replaced.push(removed.line.trim().to_string());
        } else {
            archive_lines.push(format!(
                "{} \u{00b7} moved {}",
                removed.line.trim_end(),
                ctx.today
            ));
            moved_count += 1;
        }
    }

    let learned: Vec<String> = change
        .added
        .iter()
        .filter(|l| !is_topic_pointer_line(&l.line))
        .map(|l| l.line.trim().to_string())
        .collect();

    let filed: Vec<TidyUpFiledTopic> = topic_writes
        .iter()
        .map(|(topic, lines)| {
            let count = lines
                .iter()
                .filter(|l| !l.trim_start().starts_with("# "))
                .count();
            TidyUpFiledTopic {
                topic: topic.clone(),
                count,
            }
        })
        .collect();

    let (hist_change, undoable) = redact_change_for_history(&change);
    let history_row = BotMemoryHistoryRow {
        id: ctx.history_row_id.clone(),
        at_ms: ctx.now_ms,
        by: BotMemoryAuthor::TidyUp,
        change: hist_change,
        undoable,
    };

    let summary = BotTidyUpSummary {
        at_ms: ctx.now_ms,
        took_ms: ctx.elapsed_ms,
        chats: ctx.chats_reviewed,
        row_id: (!ctx.history_row_id.is_empty()).then(|| ctx.history_row_id.clone()),
        learned,
        replaced: summary_replaced,
        filed,
        moved: moved_count,
        merged: dup_merged_count + explicit_merged_count,
    };
    let note_text = summary.note_text();
    let undo_snapshot = TidyUpUndoSnapshot {
        before_memory_md: ctx.before_md.to_string(),
        before_sha256: before_sha256.clone(),
        history_row,
    };

    TidyUpPlan {
        before_sha256,
        resulting_memory_md,
        change,
        kept,
        topic_writes,
        archive_lines,
        filed_keys,
        replaced_keys,
        merged_keys,
        undo_snapshot,
        summary,
        note_text,
    }
}

/// Validates a `TidyUpPlan` against the latest live `MEMORY.md` immediately before commit.
pub fn validate_tidy_up_against_live(
    plan: &TidyUpPlan,
    live_md: &str,
) -> Result<String, TidyUpError> {
    type FactMeta<'a> = (Option<&'a str>, Option<&'a str>);
    type FactMetaCounts<'a> = HashMap<&'a str, HashMap<FactMeta<'a>, usize>>;

    let before_facts = parse_memory_facts(&plan.undo_snapshot.before_memory_md);
    let mut before_meta_counts: FactMetaCounts<'_> = HashMap::new();
    for fact in &before_facts {
        *before_meta_counts
            .entry(fact.key.as_str())
            .or_default()
            .entry((fact.date.as_deref(), fact.source.as_deref()))
            .or_insert(0) += 1;
    }

    let (live_lines, _) = split_lines(live_md);
    let (live_facts, _) = line_facts(&live_lines);
    let mut protected_live_keys: HashSet<&str> = HashSet::new();
    let mut live_meta_counts: FactMetaCounts<'_> = HashMap::new();
    for (idx, fact_opt) in live_facts.iter().enumerate() {
        if let Some(fact) = fact_opt {
            if is_protected_owner_line(live_lines[idx]) {
                protected_live_keys.insert(fact.key.as_str());
            }
            *live_meta_counts
                .entry(fact.key.as_str())
                .or_default()
                .entry((fact.date.as_deref(), fact.source.as_deref()))
                .or_insert(0) += 1;
        }
    }

    for removed in &plan.change.removed {
        let Some(planned_fact) = fact_parts(&removed.line, 0) else {
            continue;
        };
        let key = planned_fact.key.as_str();
        if protected_live_keys.contains(key) {
            return Err(TidyUpError::new(
                TidyUpErrorCode::Changed,
                format!("fact '{key}' became a protected owner rule in live MEMORY.md"),
            ));
        }
        let Some(live_counts) = live_meta_counts.get(key) else {
            return Err(TidyUpError::new(
                TidyUpErrorCode::Changed,
                format!("fact '{key}' was already removed from live MEMORY.md"),
            ));
        };
        let planned_meta = (planned_fact.date.as_deref(), planned_fact.source.as_deref());
        if !live_counts.contains_key(&planned_meta) {
            return Err(TidyUpError::new(
                TidyUpErrorCode::Changed,
                format!("fact '{key}' changed provenance or date in live MEMORY.md"),
            ));
        }
        let before_counts = before_meta_counts.get(key);
        for (meta, &live_n) in live_counts {
            let before_n = before_counts
                .and_then(|m| m.get(meta))
                .copied()
                .unwrap_or(0);
            if live_n > before_n {
                return Err(TidyUpError::new(
                    TidyUpErrorCode::Changed,
                    format!("fact '{key}' gained a newer or changed copy in live MEMORY.md"),
                ));
            }
        }
    }

    let (deduped_live, _) = dedup_before_memory(live_md);
    let updated = apply_bot_memory_change(&deduped_live, &plan.change);
    let before_lines = count_bot_memory_lines(live_md);
    let after_lines = count_bot_memory_lines(&updated);
    if after_lines > BOT_MEMORY_INDEX_LINE_CAP && after_lines >= before_lines {
        return Err(TidyUpError::new(
            TidyUpErrorCode::TooLong,
            format!("live MEMORY.md after tidy-up exceeds cap ({after_lines} lines)"),
        ));
    }
    Ok(updated)
}

/// Renders updated `memory/<topic>.md` (or `memory/archive.md`), deduplicating existing lines.
/// Returns `None` if there are no new lines to append.
pub fn format_tidy_up_topic_file(
    topic: &str,
    existing: Option<&str>,
    new_lines: &[String],
) -> Option<String> {
    let existing_text = existing.unwrap_or("");
    let existing_set: HashSet<String> = existing_text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    let mut fresh = Vec::new();
    let mut seen_new = HashSet::new();
    for (idx, line) in new_lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.starts_with("# ") && !existing_text.trim().is_empty() {
            continue;
        }
        if !existing_set.contains(trimmed) && seen_new.insert(trimmed.to_string()) {
            fresh.push(trimmed.to_string());
        }
    }
    if fresh.is_empty() {
        return None;
    }

    if existing_text.trim().is_empty() {
        if fresh[0].starts_with("# ") {
            let title = &fresh[0];
            let body = &fresh[1..];
            if body.is_empty() {
                return None;
            }
            return Some(format!("{title}\n\n{}\n", body.join("\n")));
        }
        let heading = if topic == BOT_MEMORY_ARCHIVE_TOPIC {
            "# Archive".to_string()
        } else {
            format!("# {topic}")
        };
        return Some(format!("{heading}\n\n{}\n", fresh.join("\n")));
    }

    Some(format!("{}\n{}\n", existing_text.trim_end(), fresh.join("\n")))
}

// ---------------------------------------------------------------------------
// 6. 14-Day Re-Add Guard & Secret Line Guard
// ---------------------------------------------------------------------------

/// A line removed by Tidy-Up together with the timestamp when Tidy-Up removed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentlyRemovedTidyUpLine {
    pub line: String,
    pub removed_at_ms: i64,
}

/// A newly added line intercepted by the 14-day Re-Add Guard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaddInterceptedLine {
    pub original_line: String,
    pub archive_line: String,
}

/// Pure output of `evaluate_readd_guard`.
///
/// CALLER ORDERING INVARIANT (`orca_bots` M2): write `intercepted_for_archive` into
/// `memory/archive.md` FIRST; ONLY after archiving succeeds may those lines be removed
/// from `MEMORY.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReaddGuardResult {
    pub kept_in_memory: Vec<String>,
    pub intercepted_for_archive: Vec<ReaddInterceptedLine>,
}

/// Exact 68 English stopwords matching upstream `bot-memory-line-words.ts`.
pub const READD_STOPWORDS: [&str; 68] = [
    "a", "an", "the", "and", "or", "but", "of", "to", "in", "on", "at", "for", "by", "with",
    "from", "as", "is", "are", "was", "were", "be", "been", "being", "it", "its", "this", "that",
    "these", "those", "then", "than", "so", "if", "into", "over", "under", "via", "per", "their",
    "they", "them", "our", "we", "you", "your", "i", "he", "she", "his", "her", "has", "have",
    "had", "also", "just", "there", "here", "which", "who", "what", "when", "where", "how", "all",
    "any", "each", "every", "one",
];

/// Extracts lowercased Unicode word tokens starting with alphanumeric followed by
/// alphanumeric or `'`, `_`, `-`.
pub fn line_words(text: &str) -> Vec<String> {
    let norm = text.replace('\u{2019}', "'").to_lowercase();
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in norm.chars() {
        if current.is_empty() {
            if ch.is_alphanumeric() {
                current.push(ch);
            }
        } else if ch.is_alphanumeric() || matches!(ch, '\'' | '_' | '-') {
            current.push(ch);
        } else {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Lightweight suffix stemmer matching upstream `["'s", "ing", "ed", "es", "s"]` order.
pub fn stem_word(word: &str) -> String {
    const SUFFIXES: [&str; 5] = ["'s", "ing", "ed", "es", "s"];
    for suffix in SUFFIXES {
        if let Some(prefix) = word.strip_suffix(suffix)
            && !prefix.is_empty()
        {
            return prefix.to_string();
        }
    }
    word.to_string()
}

fn fact_text_of(line: &str) -> String {
    fact_parts(line, 0)
        .map(|f| f.text)
        .unwrap_or_else(|| line.trim().to_string())
}

/// Computes the set of stemmed, stopword-filtered keywords for `text`.
pub fn key_words(text: &str) -> HashSet<String> {
    line_words(text)
        .into_iter()
        .filter(|w| !READD_STOPWORDS.contains(&w.as_str()))
        .map(|w| stem_word(&w))
        .collect()
}

/// Jaccard similarity between two keyword sets (`0.0` if either set is empty).
pub fn word_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let shared = a.iter().filter(|w| b.contains(*w)).count();
    let union = a.len() + b.len() - shared;
    if union == 0 {
        0.0
    } else {
        shared as f64 / union as f64
    }
}

fn find_opening_tag_end(rest: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in rest.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(idx),
                _ => {}
            }
        }
    }
    None
}

fn strip_pasted_content_spans(text: &str) -> String {
    const OPEN: &str = "<pasted_content";
    const CLOSE: &str = "</pasted_content>";
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while cursor < text.len() {
        let Some(rel_open) = lower[cursor..].find(OPEN) else {
            out.push_str(&text[cursor..]);
            break;
        };
        let open_pos = cursor + rel_open;
        let after_tag = open_pos + OPEN.len();
        let valid_tag = lower
            .as_bytes()
            .get(after_tag)
            .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace());
        if !valid_tag {
            out.push_str(&text[cursor..after_tag]);
            cursor = after_tag;
            continue;
        }
        out.push_str(&text[cursor..open_pos]);
        out.push('\u{2063}');
        let Some(rel_gt) = find_opening_tag_end(&lower[after_tag..]) else {
            // Unclosed opening tag: fail closed to end of string.
            break;
        };

        let mut scan = after_tag + rel_gt + 1;
        let mut depth = 1usize;
        while depth > 0 && scan < text.len() {
            let next_open = lower[scan..].find(OPEN).map(|r| scan + r);
            let next_close = lower[scan..].find(CLOSE).map(|r| scan + r);
            match (next_open, next_close) {
                (_, None) => {
                    // Unclosed pasted tag (outer or nested): fail closed to end of string.
                    scan = text.len();
                    break;
                }
                (Some(o), Some(c)) if o < c => {
                    let o_after = o + OPEN.len();
                    let o_valid = lower
                        .as_bytes()
                        .get(o_after)
                        .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace());
                    if o_valid {
                        if let Some(gt) = find_opening_tag_end(&lower[o_after..]) {
                            depth += 1;
                            scan = o_after + gt + 1;
                        } else {
                            scan = text.len();
                            break;
                        }
                    } else {
                        scan = o_after;
                    }
                }
                (_, Some(c)) => {
                    depth -= 1;
                    scan = c + CLOSE.len();
                }
            }
        }
        cursor = scan;
    }
    out
}

/// Strips `<pasted_content ...>...</pasted_content>` blocks and `> quoted` lines so only
/// genuinely owner-typed prose segments count toward Re-Add Guard owner coverage.
pub fn owner_typed_segments(owner_turn_text: &str) -> Vec<String> {
    let without_pastes = strip_pasted_content_spans(owner_turn_text);
    let mut segments = Vec::new();
    for line in without_pastes
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
    {
        if line
            .trim_start_matches(|c: char| c.is_whitespace() || c == '\u{2063}')
            .starts_with('>')
        {
            continue;
        }
        for (seg_idx, seg) in line.split('\u{2063}').enumerate() {
            if seg_idx > 0 && seg.trim_start().starts_with('>') {
                break;
            }
            let cleaned = one_line(seg);
            if !cleaned.is_empty() {
                segments.push(cleaned);
            }
        }
    }
    segments
}

/// Computes the fraction of `line`'s keywords covered by `owner_text`.
/// Preserves CJK / non-ASCII substring matching for spaceless scripts.
pub fn owner_keyword_coverage(line: &str, owner_text: &str) -> f64 {
    let fact_text = fact_text_of(line);
    let wanted = key_words(&fact_text);
    if wanted.is_empty() {
        let whole = one_line(&fact_text).to_lowercase();
        let owner_norm = one_line(owner_text).to_lowercase();
        return if !whole.is_empty() && owner_norm.contains(&whole) {
            1.0
        } else {
            0.0
        };
    }
    let have = key_words(owner_text);
    let owner_lower = owner_text.to_lowercase();
    let covered = wanted
        .iter()
        .filter(|w| {
            have.contains(*w)
                || (w.chars().any(|c| (c as u32) > 127) && owner_lower.contains(w.as_str()))
        })
        .count();
    covered as f64 / wanted.len() as f64
}

/// Extracts lines removed by Tidy-Up within `[now_ms - READD_GUARD_MS, now_ms]`.
pub fn recently_removed_from_history(
    history: &[BotMemoryHistoryRow],
    now_ms: i64,
) -> Vec<RecentlyRemovedTidyUpLine> {
    let cutoff = now_ms.saturating_sub(crate::READD_GUARD_MS as i64);
    let mut out = Vec::new();
    for row in history {
        if row.by != BotMemoryAuthor::TidyUp {
            continue;
        }
        if row.at_ms < cutoff || row.at_ms > now_ms {
            continue;
        }
        for removed in &row.change.removed {
            out.push(RecentlyRemovedTidyUpLine {
                line: removed.line.clone(),
                removed_at_ms: row.at_ms,
            });
        }
    }
    out
}

fn plain_readd_key(line: &str) -> String {
    let text = fact_text_of(line);
    let words = line_words(&text);
    if words.is_empty() {
        one_line(&text).to_lowercase()
    } else {
        words.join(" ")
    }
}

/// Evaluates newly added memory lines against the 14-day Re-Add Guard.
pub fn evaluate_readd_guard(
    newly_added_lines: &[String],
    recently_removed_by_tidy_up: &[RecentlyRemovedTidyUpLine],
    owner_turn_text: &str,
    now_ms: i64,
    today: &str,
) -> ReaddGuardResult {
    let cutoff = now_ms.saturating_sub(crate::READD_GUARD_MS as i64);
    let active: Vec<&RecentlyRemovedTidyUpLine> = recently_removed_by_tidy_up
        .iter()
        .filter(|e| e.removed_at_ms >= cutoff && e.removed_at_ms <= now_ms)
        .collect();

    if active.is_empty() {
        return ReaddGuardResult {
            kept_in_memory: newly_added_lines.to_vec(),
            intercepted_for_archive: Vec::new(),
        };
    }

    let mut removed_plain_set: HashSet<String> = HashSet::new();
    let mut removed_kw_sets: Vec<HashSet<String>> = Vec::with_capacity(active.len());
    for entry in active {
        let p = plain_readd_key(&entry.line);
        if !p.is_empty() {
            removed_plain_set.insert(p);
        }
        removed_kw_sets.push(key_words(&fact_text_of(&entry.line)));
    }

    let cleaned_owner = owner_typed_segments(owner_turn_text).join("\n");
    let mut kept_in_memory = Vec::new();
    let mut intercepted_for_archive = Vec::new();

    for line in newly_added_lines {
        let plain_line = plain_readd_key(line);
        let mine = key_words(&fact_text_of(line));
        let exact_match = !plain_line.is_empty() && removed_plain_set.contains(&plain_line);
        let sim_match = removed_kw_sets
            .iter()
            .any(|old| word_similarity(old, &mine) >= READD_WORD_SIMILARITY_THRESHOLD);
        let owner_asked =
            owner_keyword_coverage(line, &cleaned_owner) >= READD_OWNER_COVERAGE_THRESHOLD;

        if (exact_match || sim_match) && !owner_asked {
            intercepted_for_archive.push(ReaddInterceptedLine {
                original_line: line.clone(),
                archive_line: format!("{} \u{00b7} kept out {}", line.trim_end(), today),
            });
        } else {
            kept_in_memory.push(line.clone());
        }
    }

    ReaddGuardResult {
        kept_in_memory,
        intercepted_for_archive,
    }
}

/// Formats the updated `memory/archive.md` content for intercepted Re-Add Guard lines.
pub fn format_readd_archive_update(
    existing_archive_md: Option<&str>,
    result: &ReaddGuardResult,
) -> Option<String> {
    if result.intercepted_for_archive.is_empty() {
        return None;
    }
    let lines: Vec<String> = result
        .intercepted_for_archive
        .iter()
        .map(|i| i.archive_line.clone())
        .collect();
    format_tidy_up_topic_file(BOT_MEMORY_ARCHIVE_TOPIC, existing_archive_md, &lines)
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')
}

fn is_jwt_b64url_segment(seg: &str) -> bool {
    seg.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn has_jwt_shape(token: &str) -> bool {
    if !token.contains('.') {
        return false;
    }
    let parts: Vec<&str> = token.split('.').collect();
    parts.windows(3).any(|w| {
        let p1 = w[0].trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let (p2, p3) = (w[1], w[2]);
        p1.starts_with("eyJ")
            && p1.len() >= 10
            && p2.starts_with("eyJ")
            && p2.len() >= 10
            && p3.len() >= 8
            && is_jwt_b64url_segment(p1)
            && is_jwt_b64url_segment(p2)
            && is_jwt_b64url_segment(p3)
    })
}

fn matches_secret_token(raw: &str) -> bool {
    let t = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    if t.starts_with("sk-ant-") && t.len() >= 15 {
        return true;
    }
    if t.starts_with("sk-") && t.len() >= 16 {
        return true;
    }
    if t.len() >= 14
        && t.starts_with("xox")
        && matches!(t.as_bytes()[3], b'a' | b'b' | b'p' | b'r' | b's')
        && t.as_bytes()[4] == b'-'
    {
        return true;
    }
    if (t.starts_with("xapp-") && t.len() >= 14)
        || (t.starts_with("github_pat_") && t.len() >= 20)
        || (t.starts_with("tvly-") && t.len() >= 13)
        || (t.starts_with("AIza") && t.len() >= 24)
    {
        return true;
    }
    if t.len() >= 16
        && t.starts_with("gh")
        && matches!(t.as_bytes()[2], b'o' | b'p' | b's' | b'u')
        && t.as_bytes()[3] == b'_'
    {
        return true;
    }
    if t.len() >= 16
        && t.starts_with("AKIA")
        && t.as_bytes()[4..16]
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }
    let t_jwt = raw
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
        .trim_end_matches(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')));
    has_jwt_shape(t_jwt)
}

fn find_secret_key_phrase(haystack: &str, phrase: &str) -> Option<usize> {
    let mut offset = 0;
    while offset <= haystack.len() {
        let rel = haystack[offset..].find(phrase)?;
        let pos = offset + rel;
        let end = pos + phrase.len();
        let left_ok = haystack[..pos]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .trim_start_matches('_')
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return Some(pos);
        }
        let step = haystack[pos..].chars().next().map_or(1, char::len_utf8);
        offset = pos + step;
    }
    None
}

/// Linear-time heuristic secret detector used by `forget_memory_fact` and `validate_tidy_up_draft`.
pub fn looks_secret_line(line: &str) -> bool {
    if line
        .split_once("-----BEGIN ")
        .is_some_and(|(_, rest)| rest.contains("-----"))
    {
        return true;
    }

    let tokens: Vec<&str> = line
        .split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'))
        .filter(|t| !t.is_empty())
        .collect();

    for (idx, tok) in tokens.iter().enumerate() {
        if matches_secret_token(tok)
            || tok
                .split(|c: char| {
                    !c.is_ascii() || !is_token_char(c as u8) || matches!(c, '=' | '/' | '+')
                })
                .any(|sub| matches_secret_token(sub) || sub.split('.').any(matches_secret_token))
        {
            return true;
        }
        if tok
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .rsplit(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .is_some_and(|tail| tail.eq_ignore_ascii_case("bearer"))
            && let Some(next) = tokens.get(idx + 1)
            && next.len() >= 12
        {
            return true;
        }
    }

    let lower = line.to_lowercase();
    const KEYS: [&str; 11] = [
        "password",
        "passwd",
        "api_key",
        "api-key",
        "api key",
        "secret",
        "token",
        "private_key",
        "private-key",
        "credential",
        "authorization",
    ];
    for key in KEYS {
        let mut offset = 0;
        while let Some(pos) = find_secret_key_phrase(&lower[offset..], key) {
            let abs = offset + pos;
            let after = &lower[abs + key.len()..];
            let trimmed_ws =
                after.trim_start_matches(|c: char| c.is_whitespace() && c != '\n' && c != '\r');
            let trimmed_kv = after.trim_start_matches(|c: char| {
                (c.is_whitespace() && c != '\n' && c != '\r')
                    || matches!(c, '"' | '\'' | '`' | '*' | '_' | '\u{201d}' | '\u{2019}')
            });
            let value_part = trimmed_kv
                .strip_prefix(':')
                .or_else(|| trimmed_kv.strip_prefix('\u{ff1a}'))
                .or_else(|| trimmed_kv.strip_prefix('='))
                .or_else(|| {
                    after
                        .strip_prefix(" is ")
                        .or_else(|| trimmed_ws.strip_prefix("is "))
                });
            if let Some(val) = value_part
                && !val.trim().is_empty()
            {
                return true;
            }
            offset = abs + key.len();
        }
    }
    false
}
